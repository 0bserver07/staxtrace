//! Price the events that were stored before the rate card knew their model.
//!
//! An event is priced once, when it is written. A model the rate card does not
//! list is stamped `cost_source = 'unknown'` at `$0`, and nothing looked at that
//! row again: adding the model to `models.toml` priced new events only, and the
//! earlier ones kept `$0` until `etl backfill --force` wiped and rebuilt every
//! derived table.
//!
//! This pass finds those rows, prices each at the rate in effect on its own
//! date, and adds the difference to every mart that has already counted it. A
//! mart's cost column is a sum over events, so adding the difference gives what
//! a rebuild would. Token and message counts do not depend on price and are left
//! alone.
//!
//! It never re-prices an event that already has a price.

use anyhow::Result;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};

use crate::marts::command::SessionPrompts;
use crate::marts::tool::parse_tool_names;
use crate::marts::watermark::get_watermark;
use crate::normalize::base::{CostArgs, CostSource};
use crate::normalize::{self, NormalizeContext};

/// Events priced per transaction. Small enough that another writer never waits
/// long for the lock.
const CHUNK: usize = 5_000;

/// WAL checkpoint cadence, so a large store does not grow a large WAL.
const CHECKPOINT_EVERY_CHUNKS: u64 = 5;

/// What one [`reprice_unknown`] call did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RepriceReport {
    /// Events that had no price and now do.
    pub events: u64,
    /// Dollars those events add.
    pub added_usd: f64,
}

/// One event waiting for a price, as `usage_events` holds it.
struct Unpriced {
    id: i64,
    message_id: Option<i64>,
    provider: String,
    project_id: i64,
    session_id: String,
    ts: String,
    day: String,
    model: String,
    speed: String,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_create_tokens: i64,
    cost_usd: f64,
}

/// An [`Unpriced`] event with its price and the two attributions that live in
/// `messages` rather than on the event.
struct Priced {
    event: Unpriced,
    cost_usd: f64,
    tools: Vec<String>,
    command: String,
}

/// Price every `unknown` event whose model is on `ctx`'s rate card.
///
/// Each chunk commits on its own: the events and the marts move together, so
/// stopping at any point leaves totals that agree, and the next call carries on.
/// `keep_going` is asked between chunks.
///
/// # Errors
/// Any SQLite error. Chunks already committed stay.
pub fn reprice_unknown(
    conn: &Connection,
    ctx: &NormalizeContext,
    keep_going: &dyn Fn() -> bool,
) -> Result<RepriceReport> {
    let mut report = RepriceReport::default();
    let models = models_now_known(conn, ctx)?;
    if models.is_empty() {
        return Ok(report);
    }

    let placeholders = vec!["?"; models.len()].join(",");
    // `+model` keeps the planner off the (model, day) index. Through it, every
    // chunk would sort all the remaining candidates to find the next 5,000.
    let sql = format!(
        "SELECT id, source_message_fk, provider, project_id, session_id, ts, day, model, speed, \
                input_tokens, output_tokens, cache_read_tokens, cache_create_tokens, cost_usd \
           FROM usage_events \
          WHERE id > ? AND cost_source = 'unknown' AND +model IN ({placeholders}) \
          ORDER BY id LIMIT {CHUNK}"
    );

    let mut last_id = 0_i64;
    let mut chunks = 0_u64;
    while keep_going() {
        let chunk = fetch_chunk(conn, &sql, last_id, &models)?;
        let Some(last) = chunk.last() else {
            break;
        };
        last_id = last.id;

        // Every read happens before the write lock is taken.
        let mut prompts = SessionPrompts::default();
        let mut priced = Vec::with_capacity(chunk.len());
        for event in chunk {
            if let Some(row) = price(conn, ctx, &mut prompts, event)? {
                priced.push(row);
            }
        }
        let done = write_chunk(conn, &priced)?;
        report.events += done.events;
        report.added_usd += done.added_usd;

        chunks += 1;
        if chunks.is_multiple_of(CHECKPOINT_EVERY_CHUNKS) {
            // Best-effort: PASSIVE never blocks, and a busy reader only defers it.
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
        }
    }
    Ok(report)
}

/// Models with `unknown` events that the rate card lists today.
fn models_now_known(conn: &Connection, ctx: &NormalizeContext) -> Result<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT DISTINCT model FROM usage_events WHERE cost_source = 'unknown'")?;
    let models = stmt
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(models
        .into_iter()
        .filter(|model| ctx.is_rate_card_model(model))
        .collect())
}

fn fetch_chunk(
    conn: &Connection,
    sql: &str,
    after: i64,
    models: &[String],
) -> Result<Vec<Unpriced>> {
    use rusqlite::types::Value;

    let binds = std::iter::once(Value::Integer(after))
        .chain(models.iter().map(|model| Value::Text(model.clone())));
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt
        .query_map(params_from_iter(binds), |row| {
            Ok(Unpriced {
                id: row.get(0)?,
                message_id: row.get(1)?,
                provider: row.get(2)?,
                project_id: row.get(3)?,
                session_id: row.get(4)?,
                ts: row.get(5)?,
                day: row.get(6)?,
                model: row.get(7)?,
                speed: row.get(8)?,
                input_tokens: row.get(9)?,
                output_tokens: row.get(10)?,
                cache_read_tokens: row.get(11)?,
                cache_create_tokens: row.get(12)?,
                cost_usd: row.get(13)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Price one event the way its own normalizer would today, or `None` when no
/// normalizer is registered for its provider.
fn price(
    conn: &Connection,
    ctx: &NormalizeContext,
    prompts: &mut SessionPrompts,
    event: Unpriced,
) -> Result<Option<Priced>> {
    let Some(normalizer) = normalize::get(&event.provider) else {
        return Ok(None);
    };
    let cost_usd = normalizer.compute_cost_usd(
        ctx,
        &CostArgs {
            input_tokens: event.input_tokens,
            output_tokens: event.output_tokens,
            cache_read_tokens: event.cache_read_tokens,
            cache_create_tokens: event.cache_create_tokens,
            model: &event.model,
            speed: &event.speed,
            cost_source: CostSource::RateCard,
            at_ts: &event.ts,
        },
    );

    // The tool and command marts split an event by what its message holds.
    let message: Option<(i64, i64, Option<String>)> = conn
        .prepare_cached("SELECT session_fk, seq, tools_json FROM messages WHERE id = ?")?
        .query_row([event.message_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let (session_fk, seq, tools_json) = match message {
        Some((session_fk, seq, tools_json)) => (Some(session_fk), Some(seq), tools_json),
        None => (None, None, None),
    };
    let tools = parse_tool_names(tools_json.as_deref())
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let command = prompts.command_of(conn, session_fk, seq)?;
    Ok(Some(Priced {
        event,
        cost_usd,
        tools,
        command,
    }))
}

/// Stamp one chunk and move the marts by the same amount, in one transaction.
fn write_chunk(conn: &Connection, rows: &[Priced]) -> Result<RepriceReport> {
    let mut report = RepriceReport::default();
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    {
        // Read inside the transaction. An event past a mart's watermark is not in
        // that mart yet, and its next refresh reads the new price by itself.
        let daily_to = get_watermark(&tx, "daily")?;
        let session_to = get_watermark(&tx, "session")?;
        let project_to = get_watermark(&tx, "project")?;
        let provider_day_to = get_watermark(&tx, "provider_day")?;
        let model_day_to = get_watermark(&tx, "model_day")?;
        let tool_to = get_watermark(&tx, "tool")?;
        let command_to = get_watermark(&tx, "command")?;

        let mut stamp = tx.prepare_cached(
            "UPDATE usage_events SET cost_usd = ?, cost_source = 'rate_card' \
              WHERE id = ? AND cost_source = 'unknown'",
        )?;
        let mut daily = tx.prepare_cached(
            "UPDATE daily_mart SET cost_usd = cost_usd + ? \
              WHERE day = ? AND project_id = ? AND provider = ? AND model = ? AND speed = ?",
        )?;
        let mut session = tx.prepare_cached(
            "UPDATE session_mart SET cost_usd = cost_usd + ? WHERE session_id = ?",
        )?;
        let mut project = tx.prepare_cached(
            "UPDATE project_mart SET total_cost_usd = total_cost_usd + ? WHERE project_id = ?",
        )?;
        let mut provider_day = tx.prepare_cached(
            "UPDATE provider_day_mart SET cost_usd = cost_usd + ? WHERE day = ? AND provider = ?",
        )?;
        let mut model_day = tx.prepare_cached(
            "UPDATE model_day_mart SET cost_usd = cost_usd + ? \
              WHERE day = ? AND model = ? AND speed = ?",
        )?;
        let mut tool = tx.prepare_cached(
            "UPDATE tool_mart SET cost_usd = cost_usd + ? \
              WHERE day = ? AND project_id = ? AND provider = ? AND tool_name = ?",
        )?;
        let mut command = tx.prepare_cached(
            "UPDATE command_mart SET cost_usd = cost_usd + ? \
              WHERE day = ? AND project_id = ? AND command_name = ?",
        )?;

        for row in rows {
            let e = &row.event;
            if stamp.execute(params![row.cost_usd, e.id])? == 0 {
                // Another process priced it between the read and the lock.
                continue;
            }
            let added = row.cost_usd - e.cost_usd;
            report.events += 1;
            report.added_usd += added;

            if e.id <= daily_to {
                daily.execute(params![
                    added,
                    e.day,
                    e.project_id,
                    e.provider,
                    e.model,
                    e.speed
                ])?;
            }
            if e.id <= session_to {
                session.execute(params![added, e.session_id])?;
            }
            if e.id <= project_to {
                project.execute(params![added, e.project_id])?;
            }
            if e.id <= provider_day_to {
                provider_day.execute(params![added, e.day, e.provider])?;
            }
            if e.id <= model_day_to {
                model_day.execute(params![added, e.day, e.model, e.speed])?;
            }
            if e.id <= tool_to {
                #[allow(clippy::cast_precision_loss)]
                let share = added / row.tools.len() as f64;
                for name in &row.tools {
                    tool.execute(params![share, e.day, e.project_id, e.provider, name])?;
                }
            }
            if e.id <= command_to {
                command.execute(params![added, e.day, e.project_id, row.command])?;
            }
        }
    }
    tx.commit()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backfill::{backfill, testdb};
    use crate::marts::watermark::{rebuild_all_marts, refresh_all_marts};
    use crate::pricing::{EMBEDDED_MANIFEST, Manifest, PricingEngine};

    const MODEL: &str = "claude-opus-5-5";

    fn card(text: &str) -> NormalizeContext {
        NormalizeContext::new(PricingEngine::from_manifest(
            Manifest::from_str_manifest(text).expect("parses"),
        ))
    }

    /// Today's rate card.
    fn knows_it() -> NormalizeContext {
        card(EMBEDDED_MANIFEST)
    }

    /// The same card from before [`MODEL`] was on it.
    fn does_not_know_it() -> NormalizeContext {
        let ctx = card(&EMBEDDED_MANIFEST.replace(&format!("\"{MODEL}\","), ""));
        assert!(!ctx.is_rate_card_model(MODEL));
        ctx
    }

    /// Two projects and three sessions. The unlisted model appears with several
    /// tools, with one, with none, and before any prompt, next to a listed model
    /// and one no card lists.
    fn store() -> Connection {
        let conn = testdb::conn();
        conn.execute_batch(
            r#"
            INSERT INTO projects (id, provider, slug, display_name)
                VALUES (1, 'claude', 'p1', 'p1'), (2, 'claude', 'p2', 'p2');
            INSERT INTO sessions (id, project_id, session_id)
                VALUES (1, 1, 's1'), (2, 1, 's2'), (3, 2, 's3');
            INSERT INTO messages (id, session_fk, seq, timestamp, role, model, content_text,
                                  tools_json, input_tokens, output_tokens,
                                  cache_read_tokens, cache_create_tokens)
            VALUES
             (1, 1, 0, '2026-12-01T09:00:00Z', 'user', NULL, '/review the diff', '[]', 0, 0, 0, 0),
             (2, 1, 1, '2026-12-01T09:00:01Z', 'assistant', 'claude-opus-5-5', '',
                 '["Read","Read","Bash"]', 10, 2000, 150000, 9000),
             (3, 1, 2, '2026-12-01T09:00:02Z', 'assistant', 'claude-opus-5-5', '', '["Bash"]',
                 3, 700, 160000, 1200),
             (4, 1, 3, '2026-12-01T09:00:03Z', 'assistant', 'claude-opus-4-8', '', '["Read"]',
                 5, 400, 90000, 800),
             (5, 1, 4, '2026-12-01T09:05:00Z', 'user', NULL, 'now fix it', '[]', 0, 0, 0, 0),
             (6, 1, 5, '2026-12-02T00:00:01Z', 'assistant', 'claude-opus-5-5', 'done', '[]',
                 7, 900, 170000, 0),
             (7, 2, 0, '2026-12-02T10:00:00Z', 'assistant', 'claude-opus-5-5', '', '["Edit"]',
                 2, 300, 20000, 20000),
             (8, 3, 0, '2026-12-02T11:00:00Z', 'user', NULL, 'hello', '[]', 0, 0, 0, 0),
             (9, 3, 1, '2026-12-02T11:00:01Z', 'assistant', 'mystery-model', '', '["Edit"]',
                 1000, 1000, 0, 0);
            "#,
        )
        .expect("seed");
        conn
    }

    /// Every mart's cost column beside its key, and the events themselves.
    fn costs(conn: &Connection) -> Vec<(String, f64)> {
        let mut out = Vec::new();
        for sql in [
            "SELECT 'event', id, cost_source, '', '', cost_usd FROM usage_events",
            "SELECT 'daily', day, project_id, provider || model, speed, cost_usd FROM daily_mart",
            "SELECT 'session', session_id, '', '', '', cost_usd FROM session_mart",
            "SELECT 'project', project_id, '', '', '', total_cost_usd FROM project_mart",
            "SELECT 'provider_day', day, provider, '', '', cost_usd FROM provider_day_mart",
            "SELECT 'model_day', day, model, speed, '', cost_usd FROM model_day_mart",
            "SELECT 'tool', day, project_id, provider, tool_name, cost_usd FROM tool_mart",
            "SELECT 'command', day, project_id, command_name, '', cost_usd FROM command_mart",
        ] {
            let mut stmt = conn.prepare(sql).expect("prepare");
            let rows = stmt
                .query_map([], |row| {
                    let mut key = String::new();
                    for column in 0..5 {
                        let part = match row.get_ref(column)? {
                            rusqlite::types::ValueRef::Integer(n) => n.to_string(),
                            other => other.as_str().unwrap_or_default().to_owned(),
                        };
                        key.push_str(&part);
                        key.push('|');
                    }
                    Ok((key, row.get::<_, f64>(5)?))
                })
                .expect("query");
            out.extend(rows.map(|row| row.expect("row")));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn assert_same_costs(got: &[(String, f64)], want: &[(String, f64)]) {
        let keys = |rows: &[(String, f64)]| rows.iter().map(|r| r.0.clone()).collect::<Vec<_>>();
        assert_eq!(keys(got), keys(want));
        for (g, w) in got.iter().zip(want) {
            assert!((g.1 - w.1).abs() < 1e-9, "{}: {} is not {}", g.0, g.1, w.1);
        }
    }

    fn rebuilt() -> Vec<(String, f64)> {
        let conn = store();
        backfill(&conn, &knows_it(), true, "t").expect("rebuild");
        costs(&conn)
    }

    /// The claim the module makes: the result is what a full rebuild gives, in
    /// the events and in every mart.
    #[test]
    fn repricing_matches_a_rebuild_from_scratch() {
        let conn = store();
        backfill(&conn, &does_not_know_it(), false, "t").expect("stored unpriced");
        let before: f64 = conn
            .query_row(
                "SELECT SUM(cost_usd) FROM daily_mart WHERE model = ?",
                [MODEL],
                |row| row.get(0),
            )
            .expect("sum");
        assert_eq!(before, 0.0, "the symptom: usage, and no cost");

        let report = reprice_unknown(&conn, &knows_it(), &|| true).expect("reprice");
        assert_eq!(report.events, 4);
        assert_same_costs(&costs(&conn), &rebuilt());

        let total: f64 = conn
            .query_row(
                "SELECT SUM(cost_usd) FROM usage_events WHERE model = ?",
                [MODEL],
                |row| row.get(0),
            )
            .expect("sum");
        assert!((report.added_usd - total).abs() < 1e-9);

        let again = reprice_unknown(&conn, &knows_it(), &|| true).expect("again");
        assert_eq!(again, RepriceReport::default(), "nothing left to price");
        assert_same_costs(&costs(&conn), &rebuilt());
    }

    /// An event the marts have not counted yet must not be added here as well as
    /// by their next refresh.
    #[test]
    fn an_event_past_the_watermark_is_counted_once() {
        let conn = store();
        backfill(&conn, &does_not_know_it(), false, "t").expect("stored unpriced");
        // Leave the last two events uncounted, as a stop between the event insert
        // and the mart refresh does.
        conn.execute(
            "DELETE FROM usage_events WHERE source_message_fk IN (6, 7)",
            [],
        )
        .expect("rewind");
        rebuild_all_marts(&conn, "t").expect("marts without them");
        crate::normalize::pass::run(&conn, &does_not_know_it()).expect("two more events");

        reprice_unknown(&conn, &knows_it(), &|| true).expect("reprice");
        refresh_all_marts(&conn, "t").expect("refresh");
        let strip = |rows: Vec<(String, f64)>| -> Vec<(String, f64)> {
            rows.into_iter()
                .filter(|row| !row.0.starts_with("event|"))
                .collect()
        };
        assert_same_costs(&strip(costs(&conn)), &strip(rebuilt()));
    }

    #[test]
    fn a_model_no_card_lists_stays_unknown_and_a_stop_is_honoured() {
        let conn = store();
        backfill(&conn, &does_not_know_it(), false, "t").expect("stored unpriced");
        let unknown = |conn: &Connection| -> i64 {
            conn.query_row(
                "SELECT COUNT(*) FROM usage_events WHERE cost_source = 'unknown'",
                [],
                |row| row.get(0),
            )
            .expect("count")
        };
        assert_eq!(unknown(&conn), 5);

        let stopped = reprice_unknown(&conn, &knows_it(), &|| false).expect("stopped");
        assert_eq!(stopped.events, 0);
        assert_eq!(unknown(&conn), 5);

        reprice_unknown(&conn, &knows_it(), &|| true).expect("reprice");
        assert_eq!(unknown(&conn), 1, "mystery-model has no price to give it");
    }
}
