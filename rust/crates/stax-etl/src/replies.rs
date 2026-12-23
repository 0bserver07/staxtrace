//! A reply of the model is one request, and is paid for once.
//!
//! Claude Code logs a reply as one line per block (some text, a tool call) and
//! repeats the token count of the whole request on every line. A session that is
//! resumed or forked into a new file repeats the lines as well. Anthropic's rule
//! is to count each message id once.
//!
//! So an event counts what its line adds to its reply: the first line all of it,
//! the next ones nothing. Early versions logged the first lines before the reply
//! was finished, with fewer output tokens, and there the last line counts the
//! rest. Whatever order the lines are read in, the events of a reply add up to
//! the largest count any of its lines has, and to one call.

use anyhow::Result;
use rusqlite::{Connection, Result as SqlResult, params};
use serde::Deserialize;
use serde_json::Value;

use crate::marts::lookup::messages_by_id;
use crate::marts::watermark::{get_watermark, set_watermark};
use crate::marts::{in_one_commit, max_event_id};
use crate::normalize::{NormalizeContext, UsageEvent};
use crate::pricing::Tokens;

/// What a line of Claude Code's log says about its reply that `messages` has no
/// column for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    /// The id the vendor gave it. `None` on a line that is part of none.
    pub id: Option<String>,
    /// How many of the tokens written to the cache stay there for an hour.
    pub cache_create_1h: i64,
}

impl Reply {
    /// The reply that `line` is part of.
    #[must_use]
    pub fn of(line: &str) -> Self {
        #[derive(Deserialize)]
        struct Line {
            message: Message,
        }
        #[derive(Deserialize)]
        struct Message {
            id: Option<String>,
            #[serde(default)]
            usage: Value,
        }
        let Ok(Line { message }) = serde_json::from_str(line) else {
            return Self::default();
        };
        Self {
            id: message.id.filter(|id| !id.is_empty()),
            cache_create_1h: kept_for_an_hour(&message.usage),
        }
    }
}

/// How many tokens a reply's `usage` says are kept in the cache for an hour.
pub(crate) fn kept_for_an_hour(usage: &Value) -> i64 {
    usage["cache_creation"]["ephemeral_1h_input_tokens"]
        .as_i64()
        .unwrap_or_default()
}

/// `event`, less what the stored events of its reply count already.
pub(crate) fn uncounted(
    conn: &Connection,
    ctx: &NormalizeContext,
    mut event: UsageEvent,
) -> SqlResult<UsageEvent> {
    if let Some(reply) = &event.reply_id {
        let used = Tokens::new(
            event.input_tokens,
            event.output_tokens,
            event.cache_create_tokens,
            event.cache_read_tokens,
        )
        .with_1h(event.cache_create_1h_tokens);
        let (lines, counted) = counted(conn, reply)?;
        event.calls = i64::from(lines == 0);
        let rest = less(used, counted);
        if rest != used {
            event.input_tokens = rest.input;
            event.output_tokens = rest.output;
            event.cache_create_tokens = rest.cache_creation;
            event.cache_create_1h_tokens = rest.cache_creation_1h;
            event.cache_read_tokens = rest.cache_read;
            event.cost_usd = ctx
                .engine()
                .request_cost(&rest, &event.model, &event.speed, &event.ts)
                .total_cost;
        }
    }
    Ok(event)
}

/// How many events of a reply are stored, and what they count together.
fn counted(conn: &Connection, reply: &str) -> SqlResult<(i64, Tokens)> {
    conn.prepare_cached(
        "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0), \
                COALESCE(SUM(cache_create_tokens), 0), COALESCE(SUM(cache_read_tokens), 0), \
                COALESCE(SUM(cache_create_1h_tokens), 0) \
           FROM usage_events WHERE reply_id = ?",
    )?
    .query_row([reply], |row| {
        let tokens = Tokens::new(row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?);
        Ok((row.get(0)?, tokens.with_1h(row.get(5)?)))
    })
}

fn less(used: Tokens, counted: Tokens) -> Tokens {
    let rest = |used: i64, counted: i64| (used - counted).max(0);
    Tokens::new(
        rest(used.input, counted.input),
        rest(used.output, counted.output),
        rest(used.cache_creation, counted.cache_creation),
        rest(used.cache_read, counted.cache_read),
    )
    .with_1h(rest(used.cache_creation_1h, counted.cache_creation_1h))
}

/// The row of `mart_watermark` with the last event [`recount`] has looked at.
const RECOUNTED: &str = "replies";

/// Events looked at per commit. Their lines are read as well.
const CHUNK: usize = 2_000;

/// What one [`recount`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Recount {
    /// Events that counted tokens another event of their reply counts too.
    pub events: u64,
    /// The dollars that took away.
    pub less_usd: f64,
    /// The dollars that cache writes for an hour cost more than was counted.
    pub more_usd: f64,
}

/// Count every reply once whose events were written by a build that counted it
/// once per line, and what it wrote to the cache for an hour at its own price.
/// The summaries follow with [`crate::marts::watermark::recount_if_off`].
///
/// Events are looked at once: the next call begins after the last one. A stop
/// leaves some replies put right, and the next call does the others.
///
/// # Errors
/// Any SQLite error. Chunks already committed stay.
pub fn recount(
    conn: &Connection,
    ctx: &NormalizeContext,
    now: &str,
    keep_going: &dyn Fn() -> bool,
) -> Result<Recount> {
    let mut report = Recount::default();
    let newest = max_event_id(conn)?;
    let mut after = get_watermark(conn, RECOUNTED)?;
    while keep_going() {
        let events = without_reply(conn, after)?;
        let Some(last) = events.last() else {
            set_watermark(conn, RECOUNTED, newest, now)?;
            break;
        };
        after = last.id;
        let messages = events.iter().filter_map(|event| event.message_id);
        let replies = messages_by_id(conn, "raw_json", messages, |row| {
            let line = row.get_ref("raw_json")?;
            Ok(line.as_str().map(Reply::of).unwrap_or_default())
        })?;
        in_one_commit(conn, || {
            for event in &events {
                if let Some(reply) = event.message_id.and_then(|id| replies.get(&id)) {
                    put_right(conn, ctx, event, reply, &mut report)?;
                }
            }
            set_watermark(conn, RECOUNTED, after, now)
        })?;
        // Best-effort: PASSIVE never blocks, and a busy reader only defers it.
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
    }
    Ok(report)
}

/// Let one event count what [`uncounted`] would have left of it.
fn put_right(
    conn: &Connection,
    ctx: &NormalizeContext,
    event: &Stored,
    reply: &Reply,
    report: &mut Recount,
) -> Result<()> {
    let used = event.used.with_1h(reply.cache_create_1h);
    let (lines, counted) = match &reply.id {
        Some(id) => counted(conn, id)?,
        None => Default::default(),
    };
    let rest = less(used, counted);
    let price = |tokens: &Tokens| {
        ctx.engine()
            .request_cost(tokens, &event.model, &event.speed, &event.ts)
            .total_cost
    };
    let mut cost_usd = event.cost_usd;
    if rest != used {
        cost_usd = price(&rest.with_1h(0));
        report.events += 1;
        report.less_usd += event.cost_usd - cost_usd;
    }
    if rest.cache_creation_1h > 0 {
        let more = price(&rest) - price(&rest.with_1h(0));
        cost_usd += more;
        report.more_usd += more;
    }
    conn.prepare_cached(
        "UPDATE usage_events SET reply_id = ?, calls = ?, input_tokens = ?, output_tokens = ?, \
                cache_create_tokens = ?, cache_create_1h_tokens = ?, cache_read_tokens = ?, \
                cost_usd = ? WHERE id = ?",
    )?
    .execute(params![
        reply.id,
        i64::from(lines == 0),
        rest.input,
        rest.output,
        rest.cache_creation,
        rest.cache_creation_1h,
        rest.cache_read,
        cost_usd,
        event.id
    ])?;
    Ok(())
}

struct Stored {
    id: i64,
    message_id: Option<i64>,
    model: String,
    speed: String,
    ts: String,
    used: Tokens,
    cost_usd: f64,
}

/// The next of Claude Code's events that no reply is known for. The `+` keeps
/// SQLite from finding them by agent, which would sort all of them every time.
fn without_reply(conn: &Connection, after: i64) -> Result<Vec<Stored>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, source_message_fk, model, speed, ts, input_tokens, output_tokens, \
                cache_create_tokens, cache_read_tokens, cost_usd \
           FROM usage_events \
          WHERE id > ? AND +provider = 'claude' AND +reply_id IS NULL ORDER BY id LIMIT {CHUNK}"
    ))?;
    let rows = stmt.query_map([after], |row| {
        Ok(Stored {
            id: row.get(0)?,
            message_id: row.get(1)?,
            model: row.get(2)?,
            speed: row.get(3)?,
            ts: row.get(4)?,
            used: Tokens::new(row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?),
            cost_usd: row.get(9)?,
        })
    })?;
    Ok(rows.collect::<SqlResult<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::{self, FixedClock, testdb};
    use stax_adapters::base::Record;

    const MODEL: &str = "claude-sonnet-4-5-20250929";

    /// One line of a reply: the tokens of the whole request, and what the block
    /// on this line calls.
    fn line(seq: i64, reply: &str, output: i64, tools: &[&str]) -> Record {
        Record {
            input_tokens: 10,
            output_tokens: output,
            cache_create_tokens: 1_000,
            cache_read_tokens: 20_000,
            tools: tools.iter().map(ToString::to_string).collect(),
            raw: serde_json::json!({
                "type": "assistant",
                "message": {"id": reply, "role": "assistant", "model": MODEL,
                            "usage": {"input_tokens": 10, "output_tokens": output,
                                      "cache_creation_input_tokens": 1_000,
                                      "cache_read_input_tokens": 20_000,
                                      "cache_creation": {"ephemeral_5m_input_tokens": 400,
                                                         "ephemeral_1h_input_tokens": 600}}},
            }),
            ..testdb::billable_record(seq)
        }
    }

    /// Read `lines` as the file of `session`, on from `since`.
    fn read(conn: &Connection, session: &str, since: i64, lines: Vec<Record>) {
        let adapter = testdb::FakeAdapter::new("claude", lines);
        let file = testdb::session_ref("claude", "-a-proj", session, 1_700_000_000.0, 2_048);
        let clock = FixedClock::new(1_700_000_100.0, "2026-07-31T00:00:00+00:00");
        ingest::ingest_file(conn, &adapter, &file, since, &testdb::ctx(), &clock).unwrap();
    }

    /// Output, input, cache writes, those for an hour, cache reads, and whether
    /// it cost anything, of every event.
    fn events(conn: &Connection) -> Vec<(i64, i64, i64, i64, i64, bool)> {
        conn.prepare(
            "SELECT output_tokens, input_tokens, cache_create_tokens, cache_create_1h_tokens, \
                    cache_read_tokens, cost_usd > 0 FROM usage_events ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| r.try_into())
        .unwrap()
        .collect::<SqlResult<_>>()
        .unwrap()
    }

    const WHOLE: (i64, i64, i64, i64, i64, bool) = (100, 10, 1_000, 600, 20_000, true);
    const NOTHING: (i64, i64, i64, i64, i64, bool) = (0, 0, 0, 0, 0, false);

    /// Every sum the summaries hold, and the tools and commands.
    fn sums(conn: &Connection) -> Vec<String> {
        [
            "SELECT 'daily ' || day || ' ' || project_id || ' ' || model || ' ' || message_count \
                 || ' ' || input_tokens || ' ' || output_tokens || ' ' || cache_read || ' ' \
                 || cache_create || ' ' || ROUND(cost_usd, 9) FROM daily_mart",
            "SELECT 'session ' || session_id || ' ' || message_count || ' ' || output_tokens \
                 || ' ' || ROUND(cost_usd, 9) FROM session_mart",
            "SELECT 'project ' || project_id || ' ' || total_messages || ' ' || total_input_tokens \
                 || ' ' || total_output_tokens || ' ' || total_cache_read || ' ' \
                 || total_cache_create || ' ' || ROUND(total_cost_usd, 9) FROM project_mart",
            "SELECT 'provider ' || day || ' ' || message_count || ' ' || ROUND(cost_usd, 9) \
                 FROM provider_day_mart",
            "SELECT 'model ' || day || ' ' || model || ' ' || output_tokens || ' ' \
                 || ROUND(cost_usd, 9) FROM model_day_mart",
            "SELECT 'tool ' || day || ' ' || tool_name || ' ' || event_count || ' ' || calls_total \
                 || ' ' || tokens_out || ' ' || ROUND(cost_usd, 9) FROM tool_mart",
        ]
        .iter()
        .flat_map(|sql| {
            let mut stmt = conn.prepare(sql).unwrap();
            let rows = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            let mut rows = rows.collect::<SqlResult<Vec<_>>>().unwrap();
            rows.sort();
            rows
        })
        .collect()
    }

    #[test]
    fn a_reply_on_several_lines_is_counted_once() {
        let conn = testdb::store();
        read(
            &conn,
            "s1",
            0,
            vec![
                line(1, "msg_a", 100, &[]),
                line(2, "msg_a", 100, &["Read"]),
                line(3, "msg_a", 100, &["Read", "Edit"]),
                line(4, "msg_b", 100, &[]),
            ],
        );
        assert_eq!(events(&conn), [WHOLE, NOTHING, NOTHING, WHOLE]);
    }

    #[test]
    fn the_statistics_cost_what_the_events_do() {
        let conn = testdb::store();
        let lines = vec![
            line(1, "msg_a", 3, &[]),
            line(2, "msg_a", 100, &["Read"]),
            line(3, "msg_b", 100, &[]),
        ];
        read(&conn, "s1", 0, lines);
        let ctx = testdb::ctx();
        let stats = crate::stats::dataset::project_stats(&conn, &[1], 0, ctx.engine()).unwrap();
        let paid: f64 = conn
            .query_row("SELECT SUM(cost_usd) FROM usage_events", [], |r| r.get(0))
            .unwrap();
        let shown = stats["overview"]["total_cost"].as_f64().unwrap();
        assert!((shown - paid).abs() < 1e-9, "{shown} is not {paid}");
    }

    #[test]
    fn a_line_that_comes_later_or_in_another_file_adds_nothing() {
        let conn = testdb::store();
        read(&conn, "s1", 0, vec![line(1, "msg_a", 100, &[])]);
        read(&conn, "s1", 1, vec![line(2, "msg_a", 100, &["Bash"])]);
        read(
            &conn,
            "a-fork-of-s1",
            0,
            vec![line(1, "msg_a", 100, &[]), line(2, "msg_c", 100, &[])],
        );
        assert_eq!(events(&conn), [WHOLE, NOTHING, NOTHING, WHOLE]);
    }

    #[test]
    fn output_that_grew_from_line_to_line_adds_up_to_the_last_count() {
        let conn = testdb::store();
        read(
            &conn,
            "s1",
            0,
            vec![
                line(1, "msg_a", 3, &[]),
                line(2, "msg_a", 100, &["Bash"]),
                line(3, "msg_a", 40, &[]),
            ],
        );
        assert_eq!(
            events(&conn),
            [
                (3, 10, 1_000, 600, 20_000, true),
                (97, 0, 0, 0, 0, true),
                NOTHING
            ]
        );
        let whole = testdb::ctx()
            .engine()
            .compute_cost(
                &Tokens::new(10, 100, 1_000, 20_000).with_1h(600),
                MODEL,
                "standard",
                "2026-04-25",
            )
            .total_cost;
        let paid: f64 = conn
            .query_row("SELECT SUM(cost_usd) FROM usage_events", [], |r| r.get(0))
            .unwrap();
        assert!((paid - whole).abs() < 1e-12, "{paid} is not {whole}");
    }

    #[test]
    fn a_line_without_an_id_counts_what_it_says() {
        let conn = testdb::store();
        let mut plain = line(1, "", 100, &[]);
        read(&conn, "s1", 0, vec![plain.clone()]);
        plain.seq = 2;
        plain.raw = serde_json::json!({"type": "assistant"});
        read(&conn, "s1", 1, vec![plain]);
        assert_eq!(events(&conn), [WHOLE, (100, 10, 1_000, 0, 20_000, true)]);
        for nothing in [
            "not a line",
            r#"{"message":"text"}"#,
            r#"{"message":{"id":""}}"#,
        ] {
            assert_eq!(Reply::of(nothing), Reply::default());
        }
        assert_eq!(
            Reply::of(r#"{"message":{"id":"msg_a"}}"#).id.as_deref(),
            Some("msg_a")
        );
    }

    /// The tools of a reply are on other lines than its cost, which is still split
    /// over them.
    #[test]
    fn the_tools_of_all_its_lines_share_the_cost_of_a_reply() {
        let conn = testdb::store();
        read(
            &conn,
            "s1",
            0,
            vec![
                line(1, "msg_a", 100, &[]),
                line(2, "msg_a", 100, &["Read"]),
                line(3, "msg_a", 100, &["Edit"]),
                line(4, "msg_a", 100, &["Read"]),
            ],
        );
        let tools: Vec<(String, i64, i64, i64, f64)> = conn
            .prepare(
                "SELECT tool_name, event_count, calls_total, tokens_out, \
                        cost_usd / (SELECT SUM(cost_usd) FROM usage_events) \
                   FROM tool_mart ORDER BY tool_name",
            )
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<SqlResult<_>>()
            .unwrap();
        assert_eq!(
            tools,
            [
                ("Edit".to_owned(), 1, 1, 50, 0.5),
                ("Read".to_owned(), 1, 2, 50, 0.5)
            ]
        );
    }

    /// A store of an earlier build ends up as one this build wrote.
    #[test]
    fn an_old_store_is_put_right_once() {
        let lines = || {
            vec![
                line(1, "msg_a", 3, &[]),
                line(2, "msg_a", 100, &["Bash"]),
                line(3, "msg_b", 100, &["Read"]),
                line(4, "msg_b", 100, &["Edit"]),
            ]
        };
        let new = testdb::store();
        read(&new, "s1", 0, lines());
        read(&new, "a-fork-of-s1", 0, lines());

        let old = testdb::store();
        read(&old, "s1", 0, lines());
        read(&old, "a-fork-of-s1", 0, lines());
        let engine = testdb::ctx();
        for id in 1..=8 {
            let output = if id % 4 == 1 { 3 } else { 100 };
            let used = Tokens::new(10, output, 1_000, 20_000);
            let cost = engine
                .engine()
                .compute_cost(&used, MODEL, "standard", "2026-04-25")
                .total_cost;
            old.execute(
                "UPDATE usage_events SET reply_id = NULL, calls = 1, input_tokens = 10, output_tokens = ?, \
                        cache_create_tokens = 1000, cache_read_tokens = 20000, cost_usd = ?, \
                        cache_create_1h_tokens = 0 \
                  WHERE id = ?",
                params![output, cost, id],
            )
            .unwrap();
        }
        crate::marts::watermark::rebuild_all_marts(&old, "t").unwrap();
        assert_ne!(sums(&old), sums(&new));

        let stopped = recount(&old, &engine, "t", &|| false).unwrap();
        assert_eq!(stopped, Recount::default());
        let done = recount(&old, &engine, "t", &|| true).unwrap();
        assert_eq!(done.events, 6, "all but the first line of each reply");
        assert!(done.less_usd > 0.0);
        // 600 tokens of each of the two replies, at $6 a million and not $3.75.
        assert!((done.more_usd - 0.0027).abs() < 1e-12, "{done:?}");
        assert_eq!(events(&old), events(&new));
        crate::marts::watermark::recount_if_off(&old).unwrap();
        assert_eq!(sums(&old), sums(&new));

        let again = recount(&old, &engine, "t", &|| true).unwrap();
        assert_eq!(again, Recount::default());
    }
}
