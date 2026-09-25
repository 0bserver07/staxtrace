//! Port of `python-legacy: etl/marts/tool.py` — the
//! `(day, project_id, provider, tool_name)` rollup with 1/N attribution.
//!
//! One billable event is one assistant `messages` row; that row's `tools_json`
//! carries every tool the turn invoked, and the mart fans the event out across
//! the message's **distinct** tool names. Cost and all four token columns are
//! split `1/N` over those distinct names (`N` = distinct count), mirroring the
//! legacy `stats.aggregator._ToolCostCollector`, so a turn that called `Read`
//! three times contributes one `Read` bucket's worth of cost and three to
//! `calls_total`.
//!
//! # Float accumulation order is part of the answer
//!
//! `bucket["cost_usd"] += cost_share` runs once per event in `ORDER BY e.id`,
//! and float addition is not associative — accumulating the same shares in a
//! different order gives a different `f64`. The window query keeps its
//! `ORDER BY e.id` and the bucket map here is insertion-ordered over the same
//! row sequence, so the additions land in Python's order. A `HashMap` iterated
//! for the insert would be fine (each bucket sums independently), but the
//! *within-bucket* order is the one that cannot move.
//!
//! # `session_count`'s real cost
//!
//! `COUNT(DISTINCT session_id)` is not additive across windows, and it cannot
//! be reconstructed from the window alone — a session that used the tool in an
//! earlier window would be invisible. So the recompute scans every event of
//! each touched `(day, project_id, provider)` triple, re-parsing `tools_json`.
//! Python documents this as option (d), chosen over a presence table; the cost
//! is `O(groups touched × events-per-day-of-those-groups)` and `len(keys)` does
//! not bound it.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;

use super::{MartBuilder, lookup, max_event_id};

/// Per-`(day, project, provider, tool_name)` cost + token rollup.
pub struct ToolMartBuilder;

/// The additive measures accumulated per bucket.
#[derive(Default, Clone, Copy)]
struct Bucket {
    event_count: i64,
    calls_total: i64,
    cost_usd: f64,
    tokens_in: f64,
    tokens_out: f64,
    cache_read: f64,
    cache_create: f64,
}

type Key = (String, i64, String, String);

#[derive(Debug, PartialEq)]
struct WindowRow {
    message_id: Option<i64>,
    day: String,
    project_id: i64,
    provider: String,
    cost_usd: f64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_create_tokens: i64,
    tools_json: Option<String>,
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

        let rows = fetch_window(conn, since_event_id, max_id)?;

        // Insertion-ordered bucket map: a Vec holds the buckets in first-seen
        // order and the HashMap indexes into it. Python's dict gives both for
        // free; this is the same structure spelled out.
        let mut order: Vec<Key> = Vec::new();
        let mut buckets: HashMap<Key, Bucket> = HashMap::new();

        for r in &rows {
            let tool_counts = parse_tool_names(r.tools_json.as_deref());
            if tool_counts.is_empty() {
                continue;
            }
            #[allow(clippy::cast_precision_loss)]
            let n = tool_counts.len() as f64;
            let cost_share = r.cost_usd / n;
            #[allow(clippy::cast_precision_loss)]
            let in_share = r.input_tokens as f64 / n;
            #[allow(clippy::cast_precision_loss)]
            let out_share = r.output_tokens as f64 / n;
            #[allow(clippy::cast_precision_loss)]
            let cache_read_share = r.cache_read_tokens as f64 / n;
            #[allow(clippy::cast_precision_loss)]
            let cache_create_share = r.cache_create_tokens as f64 / n;

            for (tool_name, occurrences) in &tool_counts {
                let key = (
                    r.day.clone(),
                    r.project_id,
                    r.provider.clone(),
                    tool_name.clone(),
                );
                if !buckets.contains_key(&key) {
                    order.push(key.clone());
                    buckets.insert(key.clone(), Bucket::default());
                }
                let bucket = buckets.get_mut(&key).expect("just inserted");
                bucket.event_count += 1;
                bucket.calls_total += occurrences;
                bucket.cost_usd += cost_share;
                bucket.tokens_in += in_share;
                bucket.tokens_out += out_share;
                bucket.cache_read += cache_read_share;
                bucket.cache_create += cache_create_share;
            }
        }

        if !order.is_empty() {
            let mut stmt = conn.prepare(
                r"
                INSERT INTO tool_mart (
                    day, project_id, provider, tool_name,
                    event_count, calls_total, cost_usd, tokens_in, tokens_out,
                    cache_read, cache_create,
                    session_count
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0)
                ON CONFLICT (day, project_id, provider, tool_name) DO UPDATE SET
                    event_count  = event_count  + excluded.event_count,
                    calls_total  = calls_total  + excluded.calls_total,
                    cost_usd     = cost_usd     + excluded.cost_usd,
                    tokens_in    = tokens_in    + excluded.tokens_in,
                    tokens_out   = tokens_out   + excluded.tokens_out,
                    cache_read   = cache_read   + excluded.cache_read,
                    cache_create = cache_create + excluded.cache_create
                ",
            )?;
            for key in &order {
                let v = &buckets[key];
                stmt.execute(rusqlite::params![
                    key.0,
                    key.1,
                    key.2,
                    key.3,
                    v.event_count,
                    v.calls_total,
                    v.cost_usd,
                    // Python: `int(v["tokens_in"])` — truncation toward zero,
                    // which is what `as i64` does for a finite non-negative f64.
                    trunc_i64(v.tokens_in),
                    trunc_i64(v.tokens_out),
                    trunc_i64(v.cache_read),
                    trunc_i64(v.cache_create),
                ])?;
            }
            drop(stmt);

            recompute_session_counts(conn, &order)?;
        }

        Ok(max_id)
    }

    fn rebuild_from_scratch(&self, conn: &Connection) -> Result<()> {
        conn.execute("DELETE FROM tool_mart", [])?;
        self.refresh(conn, 0)?;
        Ok(())
    }
}

/// Python's `int(f)` for the non-negative accumulators here: truncate toward zero.
#[allow(clippy::cast_possible_truncation)]
fn trunc_i64(v: f64) -> i64 {
    v as i64
}

/// `tool._fetch_window` — event rows in `(since, max]` with their message's
/// `tools_json`.
///
/// Python `LEFT JOIN`ed the `messages` view, which SQLite answers by copying
/// the whole view to a temp b-tree (see [`super::lookup`]); the events are read
/// on their own, in the same `ORDER BY e.id`, and `tools_json` is fetched by id.
/// An event whose source message was deleted keeps `None`, as the join's `NULL`
/// did, and contributes nothing.
fn fetch_window(conn: &Connection, since_event_id: i64, max_id: i64) -> Result<Vec<WindowRow>> {
    let mut stmt = conn.prepare(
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
               e.cache_create_tokens AS cache_create_tokens
          FROM usage_events e
         WHERE e.id > ? AND e.id <= ?
         ORDER BY e.id
        ",
    )?;
    let mut rows = stmt
        .query_map(rusqlite::params![since_event_id, max_id], |r| {
            Ok(WindowRow {
                message_id: r.get::<_, Option<i64>>("message_id")?,
                day: r.get::<_, Option<String>>("day")?.unwrap_or_default(),
                project_id: r.get::<_, Option<i64>>("project_id")?.unwrap_or_default(),
                provider: r.get::<_, Option<String>>("provider")?.unwrap_or_default(),
                // `float(r["cost_usd"] or 0.0)` / `int(r["…"] or 0)`
                cost_usd: r.get::<_, Option<f64>>("cost_usd")?.unwrap_or(0.0),
                input_tokens: r.get::<_, Option<i64>>("input_tokens")?.unwrap_or(0),
                output_tokens: r.get::<_, Option<i64>>("output_tokens")?.unwrap_or(0),
                cache_read_tokens: r.get::<_, Option<i64>>("cache_read_tokens")?.unwrap_or(0),
                cache_create_tokens: r.get::<_, Option<i64>>("cache_create_tokens")?.unwrap_or(0),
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

/// `tool._recompute_session_counts` — the true DISTINCT for the touched keys.
///
/// Keys are deduped to their `(day, project_id, provider)` groups first, so the
/// per-group `tools_json` reparse happens once rather than once per tool name.
fn recompute_session_counts(conn: &Connection, keys: &[Key]) -> Result<()> {
    let mut group_order: Vec<(String, i64, String)> = Vec::new();
    let mut group_tools: HashMap<(String, i64, String), HashSet<String>> = HashMap::new();
    for k in keys {
        let g = (k.0.clone(), k.1, k.2.clone());
        if let Some(set) = group_tools.get_mut(&g) {
            set.insert(k.3.clone());
        } else {
            group_order.push(g.clone());
            group_tools.insert(g, HashSet::from([k.3.clone()]));
        }
    }

    // Events only; their `tools_json` comes by id. Joining the view here
    // copied every message to a temp b-tree once per touched group.
    let mut scan = conn.prepare(
        r"
        SELECT e.session_id, e.source_message_fk
          FROM usage_events e
         WHERE e.day = ? AND e.project_id = ? AND e.provider = ?
        ",
    )?;
    let mut update = conn.prepare(
        r"
        UPDATE tool_mart
           SET session_count = ?
         WHERE day = ? AND project_id = ?
           AND provider = ? AND tool_name = ?
        ",
    )?;

    for g in &group_order {
        let wanted = &group_tools[g];
        let events: Vec<(String, Option<i64>)> = scan
            .query_map(rusqlite::params![g.0, g.1, g.2], |r| {
                Ok((
                    // `str(row["session_id"] or "")`
                    r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    r.get::<_, Option<i64>>(1)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut tools = tools_json_by_id(conn, events.iter().filter_map(|e| e.1))?;
        let rows = events
            .into_iter()
            .map(|(sid, id)| (sid, id.and_then(|id| tools.remove(&id)).flatten()));

        let mut per_tool_order: Vec<String> = Vec::new();
        let mut per_tool_sessions: HashMap<String, HashSet<String>> = HashMap::new();
        for (sid, tools_json) in rows {
            let tools = parse_tool_names(tools_json.as_deref());
            if tools.is_empty() {
                continue;
            }
            for (t, _) in tools {
                if wanted.contains(&t) {
                    if let Some(set) = per_tool_sessions.get_mut(&t) {
                        set.insert(sid.clone());
                    } else {
                        per_tool_order.push(t.clone());
                        per_tool_sessions.insert(t, HashSet::from([sid.clone()]));
                    }
                }
            }
        }

        for t in &per_tool_order {
            #[allow(clippy::cast_possible_wrap)]
            let n = per_tool_sessions[t].len() as i64;
            update.execute(rusqlite::params![n, g.0, g.1, g.2, t])?;
        }
    }
    Ok(())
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
        let rows = fetch_window(&c, 0, 5).unwrap();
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
