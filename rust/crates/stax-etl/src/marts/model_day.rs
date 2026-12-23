//! Port of `python-legacy: etl/marts/model_day.py` — the `(day, model, speed)`
//! rollup for the compare-across-agents view.
//!
//! A refresh replaces the keys its window touched, as `daily` does.

use anyhow::Result;
use rusqlite::Connection;

use super::{MartBuilder, max_event_id, replace_keys};

/// Per-`(day, model, speed)` rollup across all providers + projects.
pub struct ModelDayMartBuilder;

impl MartBuilder for ModelDayMartBuilder {
    fn name(&self) -> &'static str {
        "model_day"
    }

    fn refresh(&self, conn: &Connection, since_event_id: i64) -> Result<i64> {
        let max_id = max_event_id(conn)?;
        if max_id <= since_event_id {
            return Ok(since_event_id);
        }

        replace_keys(
            conn,
            "model_day_mart",
            since_event_id,
            r"
            INSERT OR REPLACE INTO model_day_mart (
                day, model, speed,
                cost_usd, input_tokens, output_tokens,
                cache_read, cache_create,
                message_count, session_count
            )
            SELECT
                day, model, speed,
                SUM(cost_usd),
                SUM(input_tokens),
                SUM(output_tokens),
                SUM(cache_read_tokens),
                SUM(cache_create_tokens),
                SUM(calls),
                COUNT(DISTINCT session_id)
            FROM usage_events
            WHERE (day, model, speed) IN (
                SELECT day, model, speed
                  FROM usage_events
                 WHERE id > ? AND id <= ?
            )
            GROUP BY day, model, speed
            ",
            max_id,
        )?;

        Ok(max_id)
    }
}

#[cfg(test)]
mod tests {
    use super::super::testdb;
    use super::*;

    #[test]
    fn the_key_spans_projects_and_providers() {
        let c = testdb::conn();
        testdb::project(&c, 1, "a", "claude");
        testdb::project(&c, 2, "b", "codex");
        testdb::event(
            &c,
            1,
            None,
            1,
            "s1",
            "claude",
            "opus",
            "2026-01-01",
            (1, 1, 0, 0),
            1.0,
        );
        testdb::event(
            &c,
            2,
            None,
            2,
            "s2",
            "codex",
            "opus",
            "2026-01-01",
            (2, 2, 0, 0),
            2.0,
        );
        ModelDayMartBuilder.refresh(&c, 0).unwrap();

        let (rows, msgs, sc, cost): (i64, i64, i64, f64) = c
            .query_row(
                "SELECT COUNT(*), SUM(message_count), SUM(session_count), SUM(cost_usd) \
                 FROM model_day_mart",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!((rows, msgs, sc), (1, 2, 2));
        assert!((cost - 3.0).abs() < 1e-12);
    }

    #[test]
    fn session_count_is_recomputed_across_windows() {
        let c = testdb::conn();
        testdb::project(&c, 1, "a", "claude");
        testdb::event(
            &c,
            1,
            None,
            1,
            "s1",
            "claude",
            "opus",
            "2026-01-01",
            (1, 1, 0, 0),
            0.0,
        );
        ModelDayMartBuilder.refresh(&c, 0).unwrap();
        testdb::event(
            &c,
            2,
            None,
            1,
            "s1",
            "claude",
            "opus",
            "2026-01-01",
            (1, 1, 0, 0),
            0.0,
        );
        ModelDayMartBuilder.refresh(&c, 1).unwrap();
        let sc: i64 = c
            .query_row("SELECT session_count FROM model_day_mart", [], |r| r.get(0))
            .unwrap();
        assert_eq!(sc, 1);
    }
}
