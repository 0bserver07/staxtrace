//! Keep what is stored in step with the price table.
//!
//! An event is priced once, when it is written. Later the table lists a model it
//! did not have, corrects a price, or the user gives a model an alias. This pass
//! looks at every stored event and gives those whose price or label is no longer
//! what the table says the one they would get today, at the price of their own
//! day.
//!
//! The difference is added to every mart that has already counted the event. A
//! mart's cost column is a sum over events, so that gives what a rebuild would.
//! Token and message counts do not depend on price and are left alone.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use crate::marts::command::{NO_PROMPT, find_command_for};
use crate::marts::tool::parse_tool_names;
use crate::marts::watermark::get_watermark;
use crate::normalize::NormalizeContext;
use crate::normalize::base::CostSource;
use crate::pricing::Tokens;

/// Events looked at per transaction. Small enough that another writer never
/// waits long for the lock.
const CHUNK: usize = 5_000;

/// WAL checkpoint cadence, so a large store does not grow a large WAL.
const CHECKPOINT_EVERY_CHUNKS: u64 = 5;

/// What one [`reprice`] call did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RepriceReport {
    /// Events whose price or label changed.
    pub events: u64,
    /// Dollars those events add, or take away.
    pub added_usd: f64,
}

/// A stored event whose price or label is out of date, with the right ones.
struct Outdated {
    id: i64,
    message_id: Option<i64>,
    reply_id: Option<String>,
    provider: String,
    project_id: i64,
    session_id: String,
    day: String,
    model: String,
    speed: String,
    stored_usd: f64,
    stored_source: String,
    cost_usd: f64,
    cost_source: &'static str,
}

/// An [`Outdated`] event with the two attributions that live in `messages`
/// rather than on the event.
struct Attributed {
    event: Outdated,
    tools: Vec<String>,
    command: String,
}

/// Give every stored event the price and label `ctx` has for it.
///
/// Each chunk commits on its own: the events and the marts move together, so
/// stopping at any point leaves totals that agree, and the next call carries on.
/// `keep_going` is asked between chunks.
///
/// # Errors
/// Any SQLite error. Chunks already committed stay.
pub fn reprice(
    conn: &Connection,
    ctx: &NormalizeContext,
    keep_going: &dyn Fn() -> bool,
) -> Result<RepriceReport> {
    let mut report = RepriceReport::default();
    let mut last_id = 0;
    let mut written = 0_u64;
    while keep_going() {
        // Every read happens before the write lock is taken.
        let (outdated, read_to) = outdated_after(conn, ctx, last_id)?;
        let Some(read_to) = read_to else {
            break;
        };
        last_id = read_to;
        if outdated.is_empty() {
            continue;
        }
        let events = outdated
            .into_iter()
            .map(|event| attribute(conn, event))
            .collect::<Result<Vec<_>>>()?;
        let done = write_chunk(conn, &events)?;
        report.events += done.events;
        report.added_usd += done.added_usd;

        written += 1;
        if written.is_multiple_of(CHECKPOINT_EVERY_CHUNKS) {
            // Best-effort: PASSIVE never blocks, and a busy reader only defers it.
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
        }
    }
    Ok(report)
}

/// The outdated ones of the next [`CHUNK`] events, and the last id looked at.
fn outdated_after(
    conn: &Connection,
    ctx: &NormalizeContext,
    after: i64,
) -> Result<(Vec<Outdated>, Option<i64>)> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, source_message_fk, provider, project_id, session_id, day, model, speed, \
                cost_usd, cost_source, ts, \
                input_tokens, output_tokens, cache_create_tokens, cache_read_tokens, reply_id \
           FROM usage_events WHERE id > ? ORDER BY id LIMIT {CHUNK}"
    ))?;
    let mut rows = stmt.query([after])?;
    let mut outdated = Vec::new();
    let mut read_to = None;
    while let Some(row) = rows.next()? {
        read_to = Some(row.get(0)?);
        outdated.extend(if_outdated(ctx, row)?);
    }
    Ok((outdated, read_to))
}

fn if_outdated(ctx: &NormalizeContext, row: &Row<'_>) -> Result<Option<Outdated>> {
    let text = |column| anyhow::Ok(row.get_ref(column)?.as_str()?);
    let (model, speed) = (text(6)?, text(7)?);
    let (stored_usd, stored_source): (f64, _) = (row.get(8)?, text(9)?);
    let tokens = Tokens::new(row.get(11)?, row.get(12)?, row.get(13)?, row.get(14)?);
    let cost_usd = ctx
        .engine()
        .compute_cost(&tokens, model, speed, text(10)?)
        .total_cost;
    // That the tokens are a guess says more than where the price came from.
    let cost_source = if stored_source == CostSource::Estimated.as_str() {
        CostSource::Estimated
    } else {
        ctx.price_source(model)
    }
    .as_str();
    // Sums made in another order differ in their last digits.
    let same_price = (cost_usd - stored_usd).abs() <= 1e-9 * cost_usd.max(stored_usd);
    if same_price && cost_source == stored_source {
        return Ok(None);
    }
    Ok(Some(Outdated {
        id: row.get(0)?,
        message_id: row.get(1)?,
        reply_id: row.get(15)?,
        provider: row.get(2)?,
        project_id: row.get(3)?,
        session_id: row.get(4)?,
        day: row.get(5)?,
        model: model.to_owned(),
        speed: speed.to_owned(),
        stored_usd,
        stored_source: stored_source.to_owned(),
        cost_usd,
        cost_source,
    }))
}

/// The tool and command marts split an event by what its reply and its message
/// hold.
fn attribute(conn: &Connection, event: Outdated) -> Result<Attributed> {
    let position: Option<(i64, i64)> = conn
        .prepare_cached("SELECT session_fk, seq FROM messages WHERE id = ?")?
        .query_row([event.message_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let command = match position {
        Some((session_fk, seq)) => find_command_for(conn, session_fk, seq)?,
        None => NO_PROMPT.to_owned(),
    };
    let mut tools: Vec<String> = Vec::new();
    for message in messages_of(conn, &event)? {
        let called: Option<Option<String>> = conn
            .prepare_cached("SELECT tools_json FROM messages WHERE id = ?")?
            .query_row([message], |row| row.get(0))
            .optional()?;
        for (name, _) in parse_tool_names(called.flatten().as_deref()) {
            if !tools.contains(&name) {
                tools.push(name);
            }
        }
    }
    Ok(Attributed {
        event,
        tools,
        command,
    })
}

/// The messages whose tools `tool_mart` splits this event over: all of its
/// reply's that are in the same row of it, or its own.
fn messages_of(conn: &Connection, event: &Outdated) -> Result<Vec<i64>> {
    let Some(reply) = &event.reply_id else {
        return Ok(event.message_id.into_iter().collect());
    };
    let mut lines = conn.prepare_cached(
        "SELECT source_message_fk FROM usage_events \
          WHERE reply_id = ? AND day = ? AND project_id = ? AND provider = ? ORDER BY id",
    )?;
    let ids = lines.query_map(
        params![reply, event.day, event.project_id, event.provider],
        |row| row.get(0),
    )?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

/// Stamp one chunk and move the marts by the same amount, in one transaction.
fn write_chunk(conn: &Connection, rows: &[Attributed]) -> Result<RepriceReport> {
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
            "UPDATE usage_events SET cost_usd = ?, cost_source = ? \
              WHERE id = ? AND cost_usd = ? AND cost_source = ?",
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
            let stamped = stamp.execute(params![
                e.cost_usd,
                e.cost_source,
                e.id,
                e.stored_usd,
                e.stored_source
            ])?;
            if stamped == 0 {
                // Another process did it between the read and the lock.
                continue;
            }
            let added = e.cost_usd - e.stored_usd;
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
    use crate::pricing::{Manifest, PricingEngine};

    const MODEL: &str = "claude-opus-5-5";

    /// A price table with these models, at these dollars per million of input.
    fn card(models: &[(&str, f64)]) -> NormalizeContext {
        let entry = |(id, input): &(&str, f64)| {
            format!(
                "[[model]]\nids = [\"{id}\"]\n[[model.price]]\ninput = {input:?}\noutput = {:?}\n\
                 cache_write = {:?}\ncache_read = {:?}\n",
                input * 5.0,
                input * 1.25,
                input * 0.05,
            )
        };
        let table: String = models.iter().map(entry).collect();
        let table = Manifest::parse(&table).expect("a usable table");
        NormalizeContext::new(PricingEngine::from_manifest(table))
    }

    /// A table that has [`MODEL`]'s price.
    fn lists_it() -> NormalizeContext {
        card(&[
            ("claude-sonnet-4-6", 3.0),
            ("claude-opus-5", 5.0),
            (MODEL, 4.0),
        ])
    }

    /// One from before that, which has an earlier version.
    fn lists_the_one_before() -> NormalizeContext {
        card(&[("claude-sonnet-4-6", 3.0), ("claude-opus-5", 5.0)])
    }

    /// One that has neither.
    fn lists_neither() -> NormalizeContext {
        card(&[("claude-sonnet-4-6", 3.0)])
    }

    /// One with a mistake in it.
    fn has_it_wrong() -> NormalizeContext {
        card(&[("claude-sonnet-4-6", 3.0), (MODEL, 15.0)])
    }

    /// Two projects and three sessions. The unlisted model appears with several
    /// tools, with one, with none, and before any prompt, next to a listed model
    /// and one no table lists. The second project's agent logs no token counts.
    fn store() -> Connection {
        let conn = testdb::conn();
        conn.execute_batch(
            r#"
            INSERT INTO projects (id, provider, slug, display_name)
                VALUES (1, 'claude', 'p1', 'p1'), (2, 'grok', 'p2', 'p2');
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
             (4, 1, 3, '2026-12-01T09:00:03Z', 'assistant', 'claude-sonnet-4-6', '', '["Read"]',
                 5, 400, 90000, 800),
             (5, 1, 4, '2026-12-01T09:05:00Z', 'user', NULL, 'now fix it', '[]', 0, 0, 0, 0),
             (6, 1, 5, '2026-12-02T00:00:01Z', 'assistant', 'claude-opus-5-5', 'done', '[]',
                 7, 900, 170000, 0),
             (7, 2, 0, '2026-12-02T10:00:00Z', 'assistant', 'claude-opus-5-5', '', '["Edit"]',
                 2, 300, 20000, 20000),
             (8, 3, 0, '2026-12-02T11:00:00Z', 'user', NULL, 'hello', '[]', 0, 0, 0, 0),
             (9, 3, 1, '2026-12-02T11:00:01Z', 'assistant', 'claude-opus-5-5',
                 'as long as the text it is counted from', '["Edit"]', 0, 0, 0, 0),
             (10, 2, 1, '2026-12-02T10:00:01Z', 'assistant', 'mystery-model', '', '["Edit"]',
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

    fn rebuilt(ctx: &NormalizeContext) -> Vec<(String, f64)> {
        let conn = store();
        backfill(&conn, ctx, true, "t").expect("rebuild");
        costs(&conn)
    }

    /// What the events cost together, and the labels of [`MODEL`]'s.
    fn total(conn: &Connection) -> (f64, String) {
        conn.query_row(
            "SELECT SUM(cost_usd), (SELECT GROUP_CONCAT(DISTINCT cost_source) \
                                      FROM usage_events WHERE model = ?) FROM usage_events",
            [MODEL],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("total")
    }

    /// The claim the module makes: whatever table priced the events first, the
    /// result is what a full rebuild with today's gives, in the events and in
    /// every mart.
    #[test]
    fn repricing_matches_a_rebuild_from_scratch() {
        for (first, then, labels) in [
            (lists_neither(), lists_it(), "rate_card,estimated"),
            (lists_the_one_before(), lists_it(), "rate_card,estimated"),
            (has_it_wrong(), lists_it(), "rate_card,estimated"),
            (lists_neither(), lists_the_one_before(), "assumed,estimated"),
            (lists_it(), lists_neither(), "unknown,estimated"),
        ] {
            let conn = store();
            backfill(&conn, &first, false, "t").expect("stored");
            let (before, _) = total(&conn);

            let report = reprice(&conn, &then, &|| true).expect("reprice");
            assert_eq!(report.events, 5);
            let (after, now) = total(&conn);
            assert_eq!(now, labels);
            assert!((report.added_usd - (after - before)).abs() < 1e-9);
            assert_same_costs(&costs(&conn), &rebuilt(&then));

            let again = reprice(&conn, &then, &|| true).expect("again");
            assert_eq!(again, RepriceReport::default(), "nothing left to do");
        }
    }

    /// An event the marts have not counted yet must not be added here as well as
    /// by their next refresh.
    #[test]
    fn an_event_past_the_watermark_is_counted_once() {
        let conn = store();
        backfill(&conn, &lists_neither(), false, "t").expect("stored unpriced");
        // Leave the last two events uncounted, as a stop between the event insert
        // and the mart refresh does.
        conn.execute(
            "DELETE FROM usage_events WHERE source_message_fk IN (6, 7)",
            [],
        )
        .expect("rewind");
        rebuild_all_marts(&conn, "t").expect("marts without them");
        crate::normalize::pass::run(&conn, &lists_neither()).expect("two more events");

        reprice(&conn, &lists_it(), &|| true).expect("reprice");
        refresh_all_marts(&conn, "t").expect("refresh");
        let strip = |rows: Vec<(String, f64)>| -> Vec<(String, f64)> {
            rows.into_iter()
                .filter(|row| !row.0.starts_with("event|"))
                .collect()
        };
        assert_same_costs(&strip(costs(&conn)), &strip(rebuilt(&lists_it())));
    }

    #[test]
    fn a_stop_is_honoured() {
        let conn = store();
        backfill(&conn, &lists_neither(), false, "t").expect("stored unpriced");
        let before = costs(&conn);
        let stopped = reprice(&conn, &lists_it(), &|| false).expect("stopped");
        assert_eq!(stopped, RepriceReport::default());
        assert_same_costs(&costs(&conn), &before);
    }
}
