//! Port of `python-legacy: etl/watermark.py`.
//!
//! Each mart keeps an independent `last_event_id` so incremental refresh
//! resumes where the last run stopped, and a partial failure of one mart cannot
//! strand another.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};

use super::{
    all, command, daily, dims, max_event_id, model_day, project, provider_day, session, tool,
};
use crate::marts::MartBuilder as _;

/// `watermark.get_watermark` — the current `last_event_id`, `0` when unset.
///
/// `optional()` rather than `.ok()`: "no such mart" is `0`, but a genuine SQL
/// error must not be laundered into one.
pub fn get_watermark(conn: &Connection, mart_name: &str) -> Result<i64> {
    let v: Option<i64> = conn
        .query_row(
            "SELECT last_event_id FROM mart_watermark WHERE mart_name = ?",
            [mart_name],
            |r| r.get(0),
        )
        .optional()?;
    Ok(v.unwrap_or(0))
}

/// `watermark.set_watermark` — upsert, stamping `last_refresh_ts` with now.
///
/// The update is **monotonic**: `MAX(mart_watermark.last_event_id,
/// excluded.last_event_id)`. That is not decoration — Python's docstring
/// records the production failure it fixes, where a server-startup refresh
/// working from an older event snapshot committed a stale value over a faster
/// concurrent writer's and silently forced a full re-scan. Deliberate resets
/// (`etl backfill --force`) DELETE the row first, so the INSERT path is
/// unaffected by the guard.
///
/// `now` is injected rather than read from the clock: `set_var` is unsafe under
/// Rust 2024 and this workspace forbids `unsafe`, so the campaign's settings
/// pattern is pure-function-plus-injection throughout (ARCHITECT-STATE finding
/// 5). It is also the only way a watermark test can assert on the stamp.
pub fn set_watermark(
    conn: &Connection,
    mart_name: &str,
    last_event_id: i64,
    now: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO mart_watermark (mart_name, last_event_id, last_refresh_ts) \
         VALUES (?, ?, ?) \
         ON CONFLICT(mart_name) DO UPDATE SET \
             last_event_id = MAX(mart_watermark.last_event_id, excluded.last_event_id), \
             last_refresh_ts = excluded.last_refresh_ts",
        rusqlite::params![mart_name, last_event_id, now],
    )?;
    Ok(())
}

/// `watermark.refresh_all_marts` — refresh every registered mart from its
/// watermark and persist the result.
///
/// Returns `(mart_name, events_processed)` in registry order, where
/// `events_processed = max(0, new - old)`. Python returns a `dict`, which is
/// insertion-ordered over the same registry, so the sequence is the same.
pub fn refresh_all_marts(conn: &Connection, now: &str) -> Result<Vec<(String, i64)>> {
    let mut out = Vec::new();
    for mart in all() {
        let name = mart.name();
        let old = get_watermark(conn, name)?;
        let new = mart.refresh(conn, old)?;
        set_watermark(conn, name, new, now)?;
        // From the start means every project, by today's reading.
        if name == "project" && old == 0 {
            dims::all_counted(conn, now)?;
        }
        out.push((name.to_string(), (new - old).max(0)));
    }
    Ok(out)
}

/// Recount what is summed from the events, if the sums are not the events'.
/// Returns whether they were off.
///
/// Two things put them off, and each does so once per store: the marts used to be
/// added to, and a window could be counted twice (see [`super::replace_keys`]);
/// and [`crate::replies::recount`] lets events count less than they did.
///
/// # Errors
/// Any SQLite error. Each mart is replaced in one commit, the last one compared
/// here last, so a stop part-way leaves the rest for the next call.
pub fn recount_if_off(conn: &Connection) -> Result<bool> {
    let mut off = false;
    for (mart, column) in [
        ("daily", "message_count"),
        ("provider_day", "message_count"),
        ("model_day", "message_count"),
        ("command", "event_count"),
    ] {
        off |= conn.query_row(
            &format!(
                "SELECT (SELECT COALESCE(SUM({column}), 0) FROM {mart}_mart) \
                     <> (SELECT COALESCE(SUM(calls), 0) FROM usage_events WHERE id <= ?)"
            ),
            [get_watermark(conn, mart)?],
            |row| row.get::<_, bool>(0),
        )?;
    }
    if off {
        recount_from_events(conn)?;
    }
    Ok(off)
}

/// Every sum over the events again, from all of them. What the marts count from
/// the messages themselves stays: prompts, replies, errors, commands a day.
///
/// # Errors
/// Any SQLite error. Each mart is replaced in one commit.
pub(crate) fn recount_from_events(conn: &Connection) -> Result<()> {
    daily::DailyMartBuilder.refresh(conn, 0)?;
    session::SessionMartBuilder.refresh(conn, 0)?;
    project::recount_from_events(conn)?;
    provider_day::ProviderDayMartBuilder.refresh(conn, 0)?;
    model_day::ModelDayMartBuilder.refresh(conn, 0)?;
    tool::ToolMartBuilder.refresh(conn, 0)?;
    // Not its `refresh`, which also re-reads every message of every project for
    // `command_day_mart`.
    command::replace_days(conn, 0, max_event_id(conn)?)?;
    Ok(())
}

/// The wave-3 gate's rebuild path: wipe every mart and rebuild it from event 0.
///
/// This is `etl/backfill.py::_drop_events_and_marts` **minus the two event-side
/// DELETEs** — the marts are rebuilt from the `usage_events` already in the
/// store rather than from a re-normalised event stream. That separation is what
/// makes the gate a *mart* gate: `usage_events.cost_usd` is frozen at
/// normalisation time (DIV-001), so leaving the events untouched holds the prices
/// fixed.
///
/// The watermark is stamped afterwards with the value `refresh` returned, which
/// is what `refresh_all_marts` would have persisted; `rebuild_from_scratch`
/// itself does not touch `mart_watermark` in Python either.
pub fn rebuild_all_marts(conn: &Connection, now: &str) -> Result<Vec<(String, i64)>> {
    rebuild_all_marts_with(conn, now, |_, _, _| {})
}

/// [`rebuild_all_marts`] with a per-mart progress callback.
///
/// A full rebuild of the maintainer's store is a ~40-minute single-threaded
/// grind — `tool_mart`'s session-count recompute and `command_mart`'s per-event
/// prompt walk are both documented as unbounded by the watermark window — and a
/// run with no output is indistinguishable from a hang. The callback receives
/// `(mart_name, high_water_mark, seconds)` as each mart lands.
pub fn rebuild_all_marts_with(
    conn: &Connection,
    now: &str,
    mut progress: impl FnMut(&str, i64, f64),
) -> Result<Vec<(String, i64)>> {
    conn.execute("DELETE FROM mart_watermark", [])?;
    let mut out = Vec::new();
    for mart in all() {
        let name = mart.name();
        let started = std::time::Instant::now();
        mart.rebuild_from_scratch(conn)?;
        let high = super::max_event_id(conn)?;
        set_watermark(conn, name, high, now)?;
        progress(name, high, started.elapsed().as_secs_f64());
        out.push((name.to_string(), high));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::testdb;
    use super::*;

    #[test]
    fn a_missing_watermark_reads_zero() {
        let c = testdb::conn();
        assert_eq!(get_watermark(&c, "daily").unwrap(), 0);
    }

    #[test]
    fn the_watermark_update_is_monotonic() {
        let c = testdb::conn();
        set_watermark(&c, "daily", 100, "t1").unwrap();
        set_watermark(&c, "daily", 40, "t2").unwrap();
        assert_eq!(get_watermark(&c, "daily").unwrap(), 100);
        // …but the timestamp still moves, exactly as Python's does.
        let ts: String = c
            .query_row(
                "SELECT last_refresh_ts FROM mart_watermark WHERE mart_name='daily'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ts, "t2");
        // A deliberate reset DELETEs first, so the guard cannot pin it high.
        c.execute("DELETE FROM mart_watermark", []).unwrap();
        set_watermark(&c, "daily", 5, "t3").unwrap();
        assert_eq!(get_watermark(&c, "daily").unwrap(), 5);
    }

    #[test]
    fn refresh_all_reports_zero_for_every_mart_on_an_empty_store() {
        let c = testdb::conn();
        let out = refresh_all_marts(&c, "t").unwrap();
        assert_eq!(out.len(), 8);
        assert!(out.iter().all(|(_, n)| *n == 0));
    }

    /// Two days, two tools and a command, refreshed once; the rows of the marts
    /// that used to be added to.
    fn counted() -> Connection {
        let c = testdb::conn();
        testdb::project(&c, 1, "p", "claude");
        testdb::session(&c, 1, 1, "s1");
        testdb::message(
            &c,
            1,
            1,
            0,
            "2026-01-01T00:00:00Z",
            "user",
            "/review it",
            "[]",
            "{}",
        );
        for (id, day, tools) in [
            (2, "2026-01-01", r#"["Read","Bash"]"#),
            (3, "2026-01-01", r#"["Read"]"#),
            (4, "2026-01-02", "[]"),
        ] {
            let ts = format!("{day}T00:00:0{id}Z");
            testdb::message(&c, id, 1, id, &ts, "assistant", "", tools, "{}");
            testdb::event(
                &c,
                id,
                Some(id),
                1,
                "s1",
                "claude",
                "m",
                day,
                (5, 7, 11, 13),
                1.5,
            );
        }
        refresh_all_marts(&c, "t").unwrap();
        c
    }

    fn rows(c: &Connection) -> Vec<String> {
        let mut out = Vec::new();
        for (table, columns) in [
            (
                "daily_mart",
                "day, message_count, input_tokens, session_count, cost_usd",
            ),
            (
                "provider_day_mart",
                "day, message_count, session_count, project_count, cost_usd",
            ),
            (
                "model_day_mart",
                "day, message_count, output_tokens, session_count, cost_usd",
            ),
            (
                "tool_mart",
                "tool_name, event_count, calls_total, session_count, cost_usd",
            ),
            (
                "command_mart",
                "command_name, event_count, tokens_in, session_count, cost_usd",
            ),
        ] {
            let joined = columns.replace(", ", " || ' ' || ");
            let mut stmt = c
                .prepare(&format!(
                    "SELECT '{table} ' || {joined} FROM {table} ORDER BY 1"
                ))
                .unwrap();
            let read = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
            out.extend(read.map(Result::unwrap));
        }
        out
    }

    /// What a stop between the refresh and the watermark leaves behind: the marts
    /// have the window and the watermark says they do not.
    #[test]
    fn a_window_refreshed_twice_is_counted_once() {
        let c = counted();
        let before = rows(&c);
        assert_eq!(before.len(), 2 + 2 + 2 + 2 + 2, "{before:#?}");

        c.execute("UPDATE mart_watermark SET last_event_id = 2", [])
            .unwrap();
        refresh_all_marts(&c, "t").unwrap();
        assert_eq!(rows(&c), before);
        c.execute("DELETE FROM mart_watermark", []).unwrap();
        refresh_all_marts(&c, "t").unwrap();
        assert_eq!(rows(&c), before);
    }

    #[test]
    fn a_store_that_already_counted_twice_is_put_right_once() {
        let c = counted();
        let right = rows(&c);
        assert!(!recount_if_off(&c).unwrap(), "nothing to do");

        c.execute_batch(
            "UPDATE daily_mart SET message_count = message_count * 2, input_tokens = input_tokens * 2;
             UPDATE tool_mart SET event_count = event_count * 2;
             INSERT INTO command_mart (day, project_id, command_name, event_count)
                 VALUES ('2025-01-01', 9, 'gone', 4);",
        )
        .unwrap();
        assert!(recount_if_off(&c).unwrap());
        assert_eq!(rows(&c), right);
        assert!(!recount_if_off(&c).unwrap());
    }

    #[test]
    fn refresh_all_is_idempotent() {
        let c = testdb::conn();
        testdb::project(&c, 1, "p", "claude");
        testdb::session(&c, 1, 1, "s1");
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
            (5, 7, 0, 0),
            1.5,
        );

        let first = refresh_all_marts(&c, "t").unwrap();
        assert_eq!(first.iter().find(|(n, _)| n == "daily").unwrap().1, 1);
        let cost_after_one: f64 = c
            .query_row("SELECT SUM(cost_usd) FROM daily_mart", [], |r| r.get(0))
            .unwrap();

        let second = refresh_all_marts(&c, "t").unwrap();
        assert!(second.iter().all(|(_, n)| *n == 0));
        let cost_after_two: f64 = c
            .query_row("SELECT SUM(cost_usd) FROM daily_mart", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            cost_after_one, cost_after_two,
            "a second refresh must not re-add the same window"
        );
    }
}
