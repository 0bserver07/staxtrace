//! Port of `python-legacy: etl/marts/tool.py` — the
//! `(day, project_id, provider, tool_name)` rollup with 1/N attribution.
//!
//! The unit is a reply of the model. Its cost and all four token columns are
//! split `1/N` over the **distinct** tools it called, so a reply that called
//! `Read` three times contributes one `Read` bucket's worth of cost and three to
//! `calls_total`. `event_count` is the number of replies that called the tool.
//!
//! Most agents log a reply as one message with all of its tools. Claude Code logs
//! one per block, with the cost on the first ([`crate::replies`]), so the events
//! of a reply are put together here before its cost is split.
//!
//! # Float accumulation order is part of the answer
//!
//! `bucket["cost_usd"] += cost_share` runs once per reply in `ORDER BY e.id`,
//! and float addition is not associative — accumulating the same shares in a
//! different order gives a different `f64`. The window query keeps its
//! `ORDER BY e.id` and the bucket map here is insertion-ordered over the same
//! row sequence, so the additions land in Python's order. A `HashMap` iterated
//! for the insert would be fine (each bucket sums independently), but the
//! *within-bucket* order is the one that cannot move.
//!
//! # A refresh reads whole days, not the window
//!
//! `session_count` cannot be worked out from a window alone: a session that used
//! the tool in an earlier one would be missed. So a refresh reads every event of
//! each touched `(day, project_id, provider)`, and the rows are replaced from
//! that read, for the reason [`super::replace_keys`] gives. It reads them a day at
//! a time: a recount covers the whole store, which is too much to hold at once.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;

use super::{MartBuilder, in_one_commit, lookup, max_event_id};

/// Per-`(day, project, provider, tool_name)` cost + token rollup.
pub struct ToolMartBuilder;

/// One row's measures, while its day is being counted.
#[derive(Default)]
struct Bucket<'a> {
    sessions: HashSet<&'a str>,
    event_count: i64,
    calls_total: i64,
    cost_usd: f64,
    tokens_in: f64,
    tokens_out: f64,
    cache_read: f64,
    cache_create: f64,
}

type Key = (String, i64, String, String);

/// A row of the mart as it is written.
struct ToolRow {
    key: Key,
    session_count: i64,
    event_count: i64,
    calls_total: i64,
    cost_usd: f64,
    /// Input, output, cache read, cache create.
    tokens: [i64; 4],
}

#[derive(Debug, PartialEq)]
struct WindowRow {
    message_id: Option<i64>,
    day: String,
    project_id: i64,
    provider: String,
    session_id: String,
    cost_usd: f64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_create_tokens: i64,
    reply_id: Option<String>,
    tools_json: Option<String>,
}

/// What one reply of the model used, and the tools it called.
struct Reply<'a> {
    first: &'a WindowRow,
    cost_usd: f64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_create_tokens: i64,
    tools: Vec<Use<'a>>,
}

/// One tool of a reply.
struct Use<'a> {
    name: String,
    sessions: Vec<&'a str>,
    calls: i64,
}

/// The events of each reply together, in the order of their first ones.
fn by_reply(rows: &[WindowRow]) -> Vec<Reply<'_>> {
    let mut replies: Vec<Reply<'_>> = Vec::new();
    let mut known: HashMap<(&str, &str, i64, &str), usize> = HashMap::new();
    for row in rows {
        let next = replies.len();
        let at = row.reply_id.as_deref().map_or(next, |reply| {
            *known
                .entry((reply, &row.day, row.project_id, &row.provider))
                .or_insert(next)
        });
        if at == next {
            replies.push(Reply {
                first: row,
                cost_usd: 0.0,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_create_tokens: 0,
                tools: Vec::new(),
            });
        }
        let reply = &mut replies[at];
        reply.cost_usd += row.cost_usd;
        reply.input_tokens += row.input_tokens;
        reply.output_tokens += row.output_tokens;
        reply.cache_read_tokens += row.cache_read_tokens;
        reply.cache_create_tokens += row.cache_create_tokens;
        for (name, calls) in parse_tool_names(row.tools_json.as_deref()) {
            if let Some(tool) = reply.tools.iter_mut().find(|tool| tool.name == name) {
                tool.sessions.push(&row.session_id);
                tool.calls += calls;
            } else {
                reply.tools.push(Use {
                    name,
                    sessions: vec![&row.session_id],
                    calls,
                });
            }
        }
    }
    replies
}

impl MartBuilder for ToolMartBuilder {
    fn name(&self) -> &'static str {
        "tool"
    }

    fn refresh(&self, conn: &Connection, since_event_id: i64) -> Result<i64> {
        let max_id = max_event_id(conn)?;
        if max_id <= since_event_id {
            return Ok(since_event_id);
        }

        let mut rows = Vec::new();
        for day in days(conn, since_event_id, max_id)? {
            rows.extend(count(&fetch_day(conn, &day, since_event_id, max_id)?));
        }

        in_one_commit(conn, || {
            if since_event_id == 0 {
                conn.execute("DELETE FROM tool_mart", [])?;
            }
            let mut stmt = conn.prepare(
                r"
                INSERT OR REPLACE INTO tool_mart (
                    day, project_id, provider, tool_name,
                    event_count, calls_total, cost_usd, tokens_in, tokens_out,
                    cache_read, cache_create, session_count
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                ",
            )?;
            for row in &rows {
                stmt.execute(rusqlite::params![
                    row.key.0,
                    row.key.1,
                    row.key.2,
                    row.key.3,
                    row.event_count,
                    row.calls_total,
                    row.cost_usd,
                    row.tokens[0],
                    row.tokens[1],
                    row.tokens[2],
                    row.tokens[3],
                    row.session_count,
                ])?;
            }
            Ok(())
        })?;

        Ok(max_id)
    }
}

/// The mart's rows for the events of a day.
fn count(events: &[WindowRow]) -> Vec<ToolRow> {
    // Insertion-ordered bucket map: a Vec holds the buckets in first-seen
    // order and the HashMap indexes into it. Python's dict gives both for
    // free; this is the same structure spelled out.
    let mut order: Vec<Key> = Vec::new();
    let mut buckets: HashMap<Key, Bucket<'_>> = HashMap::new();

    for r in &by_reply(events) {
        #[allow(clippy::cast_precision_loss)]
        let n = r.tools.len() as f64;
        let cost_share = r.cost_usd / n;
        #[allow(clippy::cast_precision_loss)]
        let in_share = r.input_tokens as f64 / n;
        #[allow(clippy::cast_precision_loss)]
        let out_share = r.output_tokens as f64 / n;
        #[allow(clippy::cast_precision_loss)]
        let cache_read_share = r.cache_read_tokens as f64 / n;
        #[allow(clippy::cast_precision_loss)]
        let cache_create_share = r.cache_create_tokens as f64 / n;

        for tool in &r.tools {
            let key = (
                r.first.day.clone(),
                r.first.project_id,
                r.first.provider.clone(),
                tool.name.clone(),
            );
            if !buckets.contains_key(&key) {
                order.push(key.clone());
                buckets.insert(key.clone(), Bucket::default());
            }
            let bucket = buckets.get_mut(&key).expect("just inserted");
            bucket.sessions.extend(&tool.sessions);
            bucket.event_count += 1;
            bucket.calls_total += tool.calls;
            bucket.cost_usd += cost_share;
            bucket.tokens_in += in_share;
            bucket.tokens_out += out_share;
            bucket.cache_read += cache_read_share;
            bucket.cache_create += cache_create_share;
        }
    }

    order
        .into_iter()
        .map(|key| {
            let v = &buckets[&key];
            ToolRow {
                #[allow(clippy::cast_possible_wrap)]
                session_count: v.sessions.len() as i64,
                event_count: v.event_count,
                calls_total: v.calls_total,
                cost_usd: v.cost_usd,
                // Python: `int(v["tokens_in"])` — truncation toward zero,
                // which is what `as i64` does for a finite non-negative f64.
                tokens: [v.tokens_in, v.tokens_out, v.cache_read, v.cache_create].map(trunc_i64),
                key,
            }
        })
        .collect()
}

/// Python's `int(f)` for the non-negative accumulators here: truncate toward zero.
#[allow(clippy::cast_possible_truncation)]
fn trunc_i64(v: f64) -> i64 {
    v as i64
}

/// The days with an event in `(since, max]`.
fn days(conn: &Connection, since_event_id: i64, max_id: i64) -> Result<Vec<String>> {
    let days = conn
        .prepare("SELECT DISTINCT day FROM usage_events WHERE id > ? AND id <= ? ORDER BY day")?
        .query_map([since_event_id, max_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(days)
}

/// Every event of each `(project, provider)` that has one of `day` in `(since,
/// max]`, with its message's `tools_json`.
///
/// Python `LEFT JOIN`ed the `messages` view, which SQLite answers by copying
/// the whole view to a temp b-tree (see [`super::lookup`]); the events are read
/// on their own, in the same `ORDER BY e.id`, and `tools_json` is fetched by id.
/// An event whose source message was deleted keeps `None`, as the join's `NULL`
/// did, and contributes nothing.
fn fetch_day(
    conn: &Connection,
    day: &str,
    since_event_id: i64,
    max_id: i64,
) -> Result<Vec<WindowRow>> {
    let mut stmt = conn.prepare_cached(
        r"
        SELECT e.id                  AS event_id,
               e.source_message_fk   AS message_id,
               e.day                 AS day,
               e.project_id          AS project_id,
               e.provider            AS provider,
               e.session_id          AS session_id,
               e.cost_usd            AS cost_usd,
               e.input_tokens        AS input_tokens,
               e.output_tokens       AS output_tokens,
               e.cache_read_tokens   AS cache_read_tokens,
               e.cache_create_tokens AS cache_create_tokens,
               e.reply_id            AS reply_id
          FROM usage_events e
         WHERE e.day = ?1
           AND (e.project_id, e.provider) IN (
               SELECT project_id, provider
                 FROM usage_events
                WHERE day = ?1 AND id > ?2 AND id <= ?3)
         ORDER BY e.id
        ",
    )?;
    let mut rows = stmt
        .query_map(rusqlite::params![day, since_event_id, max_id], |r| {
            Ok(WindowRow {
                message_id: r.get::<_, Option<i64>>("message_id")?,
                day: r.get::<_, Option<String>>("day")?.unwrap_or_default(),
                project_id: r.get::<_, Option<i64>>("project_id")?.unwrap_or_default(),
                provider: r.get::<_, Option<String>>("provider")?.unwrap_or_default(),
                // `str(row["session_id"] or "")`
                session_id: r
                    .get::<_, Option<String>>("session_id")?
                    .unwrap_or_default(),
                // `float(r["cost_usd"] or 0.0)` / `int(r["…"] or 0)`
                cost_usd: r.get::<_, Option<f64>>("cost_usd")?.unwrap_or(0.0),
                input_tokens: r.get::<_, Option<i64>>("input_tokens")?.unwrap_or(0),
                output_tokens: r.get::<_, Option<i64>>("output_tokens")?.unwrap_or(0),
                cache_read_tokens: r.get::<_, Option<i64>>("cache_read_tokens")?.unwrap_or(0),
                cache_create_tokens: r.get::<_, Option<i64>>("cache_create_tokens")?.unwrap_or(0),
                reply_id: r.get("reply_id")?,
                tools_json: None,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut tools = tools_json_by_id(conn, rows.iter().filter_map(|r| r.message_id))?;
    for row in &mut rows {
        // `uniq_events_msg`: one event per message, so the entry can move.
        row.tools_json = row.message_id.and_then(|id| tools.remove(&id)).flatten();
    }
    Ok(rows)
}

/// `tools_json` for each message id that has a row.
fn tools_json_by_id(
    conn: &Connection,
    ids: impl IntoIterator<Item = i64>,
) -> Result<HashMap<i64, Option<String>>> {
    lookup::messages_by_id(conn, "tools_json", ids, |r| {
        r.get::<_, Option<String>>("tools_json")
    })
}

/// `tool._parse_tool_names` — `{tool_name: occurrence_count}`, first-seen order.
///
/// The writer stores `json.dumps(list(rec.tools))`, so the value is a JSON array
/// of strings. Distinct names are the 1/N attribution unit; total occurrences
/// are `calls_total`. Malformed JSON, non-arrays, empty arrays and non-string
/// entries all contribute nothing — the same defensive parse the aggregator has.
#[must_use]
pub fn parse_tool_names(tools_json: Option<&str>) -> Vec<(String, i64)> {
    let Some(parsed) = super::json::loads(tools_json) else {
        return Vec::new();
    };
    let Value::Array(items) = parsed else {
        return Vec::new();
    };
    // `Counter` is insertion-ordered on first occurrence.
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, i64> = HashMap::new();
    for entry in items {
        if let Value::String(s) = entry
            && !s.is_empty()
        {
            if let Some(n) = counts.get_mut(&s) {
                *n += 1;
            } else {
                order.push(s.clone());
                counts.insert(s, 1);
            }
        }
    }
    order.into_iter().map(|k| (k.clone(), counts[&k])).collect()
}

#[cfg(test)]
mod tests {
    use super::super::lookup::tests::{part_message, partitioned, plan, touches_the_whole_view};
    use super::super::testdb;
    use super::*;

    #[test]
    fn the_window_reads_the_joined_rows_without_the_join() {
        let c = partitioned();
        testdb::project(&c, 1, "p", "claude");
        testdb::session(&c, 1, 1, "s1");
        part_message(
            &c,
            "messages_202608",
            10,
            1,
            1,
            "2026-08-31T23:00:00Z",
            "assistant",
            "",
            r#"["Read","Edit"]"#,
            "{}",
        );
        part_message(
            &c,
            "messages_202609",
            11,
            1,
            2,
            "2026-09-01T01:00:00Z",
            "assistant",
            "",
            r#"["Bash"]"#,
            "{}",
        );
        part_message(
            &c,
            "messages_unknown",
            12,
            1,
            3,
            "",
            "assistant",
            "",
            "[]",
            "{}",
        );
        for (id, msg) in [
            (1, Some(10)),
            (2, None),
            (3, Some(11)),
            (4, Some(999)),
            (5, Some(12)),
        ] {
            testdb::event(
                &c,
                id,
                msg,
                1,
                "s1",
                "claude",
                "m",
                "2026-09-01",
                (3, 2, 1, 0),
                0.25,
            );
        }
        let legacy: Vec<(i64, Option<String>)> = c
            .prepare(
                "SELECT e.id, m.tools_json FROM usage_events e \
                 LEFT JOIN messages m ON m.id = e.source_message_fk \
                 WHERE e.id > ? AND e.id <= ? ORDER BY e.id",
            )
            .unwrap()
            .query_map([0, 5], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let rows = fetch_day(&c, "2026-09-01", 0, 5).unwrap();
        let got: Vec<Option<String>> = rows.iter().map(|r| r.tools_json.clone()).collect();
        let want: Vec<Option<String>> = legacy.into_iter().map(|(_, t)| t).collect();
        assert_eq!(got, want);
        assert_eq!(rows.iter().map(|r| r.cost_usd).sum::<f64>(), 1.25);

        // The group recompute reads the same way: one session per tool.
        ToolMartBuilder.refresh(&c, 0).unwrap();
        let sessions: i64 = c
            .query_row("SELECT MAX(session_count) FROM tool_mart", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sessions, 1);
        let by_id = plan(&c, "SELECT id, tools_json FROM messages WHERE id IN (?, ?)");
        assert!(!touches_the_whole_view(&by_id), "{by_id:#?}");
    }

    #[test]
    fn a_window_counts_its_own_days_and_agents_again_and_no_others() {
        let c = testdb::conn();
        seed(&c);
        testdb::project(&c, 2, "q", "codex");
        testdb::session(&c, 2, 2, "s2");
        for (id, project, agent, day) in [
            (1, 1, "claude", "2026-01-01"),
            (2, 2, "codex", "2026-01-01"),
            (3, 1, "claude", "2026-01-02"),
            (4, 1, "claude", "2026-01-01"),
        ] {
            let at = format!("{day}T00:00:00Z");
            let tools = r#"["Read"]"#;
            testdb::message(&c, id, project, id, &at, "assistant", "", tools, "{}");
            let (session, used) = (format!("s{project}"), (1, 1, 0, 0));
            testdb::event(
                &c,
                id,
                Some(id),
                project,
                &session,
                agent,
                "m",
                day,
                used,
                1.0,
            );
        }
        let rows = || -> Vec<(String, i64, i64)> {
            c.prepare("SELECT day, project_id, event_count FROM tool_mart ORDER BY 1, 2")
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let day = |day: &str, project, events| (day.to_owned(), project, events);
        ToolMartBuilder.refresh(&c, 0).unwrap();
        let all = [
            day("2026-01-01", 1, 2),
            day("2026-01-01", 2, 1),
            day("2026-01-02", 1, 1),
        ];
        assert_eq!(rows(), all);

        c.execute("UPDATE tool_mart SET event_count = 9", [])
            .unwrap();
        ToolMartBuilder.refresh(&c, 3).unwrap();
        let first_day_of_claude = [
            day("2026-01-01", 1, 2),
            day("2026-01-01", 2, 9),
            day("2026-01-02", 1, 9),
        ];
        assert_eq!(rows(), first_day_of_claude);
    }

    fn seed(c: &Connection) {
        testdb::project(c, 1, "p", "claude");
        testdb::session(c, 1, 1, "s1");
    }

    #[test]
    fn tool_names_count_occurrences_and_keep_first_seen_order() {
        assert_eq!(
            parse_tool_names(Some(r#"["Read","Edit","Read"]"#)),
            vec![("Read".to_string(), 2), ("Edit".to_string(), 1)]
        );
        assert!(parse_tool_names(Some("[]")).is_empty());
        assert!(parse_tool_names(Some("not json")).is_empty());
        assert!(parse_tool_names(Some(r#"{"a":1}"#)).is_empty());
        assert!(parse_tool_names(None).is_empty());
        // non-string and empty-string entries drop out
        assert_eq!(
            parse_tool_names(Some(r#"["Read", 5, "", null, "Read"]"#)),
            vec![("Read".to_string(), 2)]
        );
    }

    #[test]
    fn cost_splits_one_over_distinct_names_not_over_calls() {
        let c = testdb::conn();
        seed(&c);
        testdb::message(
            &c,
            1,
            1,
            0,
            "2026-01-01T00:00:00Z",
            "assistant",
            "",
            r#"["Read","Read","Edit"]"#,
            "{}",
        );
        testdb::event(
            &c,
            1,
            Some(1),
            1,
            "s1",
            "claude",
            "m",
            "2026-01-01",
            (10, 20, 4, 8),
            1.0,
        );
        ToolMartBuilder.refresh(&c, 0).unwrap();

        let mut stmt = c
            .prepare(
                "SELECT tool_name, event_count, calls_total, cost_usd, tokens_in, tokens_out, \
                 cache_read, cache_create, session_count FROM tool_mart ORDER BY tool_name",
            )
            .unwrap();
        type Row = (String, i64, i64, f64, i64, i64, i64, i64, i64);
        let rows: Vec<Row> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect();

        assert_eq!(rows.len(), 2);
        // Edit: 1 event, 1 call, half the cost and half of every token column.
        assert_eq!(rows[0].0, "Edit");
        assert_eq!((rows[0].1, rows[0].2), (1, 1));
        assert!((rows[0].3 - 0.5).abs() < 1e-12);
        assert_eq!((rows[0].4, rows[0].5, rows[0].6, rows[0].7), (5, 10, 2, 4));
        // Read: 1 event (distinct), 2 calls, the SAME half — repeats never
        // double the cost.
        assert_eq!(rows[1].0, "Read");
        assert_eq!((rows[1].1, rows[1].2), (1, 2));
        assert!((rows[1].3 - 0.5).abs() < 1e-12);
        assert_eq!(rows[1].8, 1);
    }

    #[test]
    fn session_count_is_recomputed_from_the_full_day_not_the_window() {
        // The undercount option (b) was rejected for exactly this shape: the
        // session that used `Read` in window 1 must still be counted in
        // window 2's recompute.
        let c = testdb::conn();
        seed(&c);
        testdb::session(&c, 2, 1, "s2");
        testdb::message(
            &c,
            1,
            1,
            0,
            "2026-01-01T00:00:00Z",
            "assistant",
            "",
            r#"["Read"]"#,
            "{}",
        );
        testdb::event(
            &c,
            1,
            Some(1),
            1,
            "s1",
            "claude",
            "m",
            "2026-01-01",
            (1, 1, 0, 0),
            0.0,
        );
        ToolMartBuilder.refresh(&c, 0).unwrap();

        testdb::message(
            &c,
            2,
            2,
            0,
            "2026-01-01T00:00:00Z",
            "assistant",
            "",
            r#"["Read"]"#,
            "{}",
        );
        testdb::event(
            &c,
            2,
            Some(2),
            1,
            "s2",
            "claude",
            "m",
            "2026-01-01",
            (1, 1, 0, 0),
            0.0,
        );
        ToolMartBuilder.refresh(&c, 1).unwrap();

        let (ec, sc): (i64, i64) = c
            .query_row(
                "SELECT event_count, session_count FROM tool_mart",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((ec, sc), (2, 2));
    }

    #[test]
    fn events_whose_message_has_no_tools_contribute_nothing() {
        let c = testdb::conn();
        seed(&c);
        testdb::message(
            &c,
            1,
            1,
            0,
            "2026-01-01T00:00:00Z",
            "assistant",
            "",
            "[]",
            "{}",
        );
        testdb::event(
            &c,
            1,
            Some(1),
            1,
            "s1",
            "claude",
            "m",
            "2026-01-01",
            (1, 1, 0, 0),
            9.0,
        );
        // …and an event whose source message vanished entirely.
        testdb::event(
            &c,
            2,
            Some(999),
            1,
            "s1",
            "claude",
            "m",
            "2026-01-01",
            (1, 1, 0, 0),
            9.0,
        );
        assert_eq!(ToolMartBuilder.refresh(&c, 0).unwrap(), 2);
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM tool_mart", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn token_columns_truncate_toward_zero_like_pythons_int() {
        let c = testdb::conn();
        seed(&c);
        // 3 distinct tools, 10 input tokens → 3.333… each, stored as 3.
        testdb::message(
            &c,
            1,
            1,
            0,
            "2026-01-01T00:00:00Z",
            "assistant",
            "",
            r#"["A","B","C"]"#,
            "{}",
        );
        testdb::event(
            &c,
            1,
            Some(1),
            1,
            "s1",
            "claude",
            "m",
            "2026-01-01",
            (10, 10, 0, 0),
            0.0,
        );
        ToolMartBuilder.refresh(&c, 0).unwrap();
        let tin: i64 = c
            .query_row(
                "SELECT tokens_in FROM tool_mart WHERE tool_name='A'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tin, 3);
    }
}
