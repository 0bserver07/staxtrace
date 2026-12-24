//! Port of `python-legacy: etl/marts/provider_day.py` — the `(day, provider)`
//! rollup behind the by-provider chart.
//!
//! A refresh replaces the keys its window touched, as `daily` does.

use anyhow::Result;
use rusqlite::Connection;

use super::{MartBuilder, max_event_id, replace_keys};

/// Per-`(day, provider)` cost + count rollup.
pub struct ProviderDayMartBuilder;

impl MartBuilder for ProviderDayMartBuilder {
    fn name(&self) -> &'static str {
        "provider_day"
    }

    fn refresh(&self, conn: &Connection, since_event_id: i64) -> Result<i64> {
        let max_id = max_event_id(conn)?;
        if max_id <= since_event_id {
            return Ok(since_event_id);
        }

        replace_keys(
            conn,
            "provider_day_mart",
            since_event_id,
            r"
            INSERT OR REPLACE INTO provider_day_mart (
                day, provider, cost_usd, message_count,
                session_count, project_count
            )
            SELECT
                day, provider,
                SUM(cost_usd),
                SUM(calls),
                COUNT(DISTINCT session_id),
                COUNT(DISTINCT project_id)
            FROM usage_events
            WHERE (day, provider) IN (
                SELECT day, provider
                  FROM usage_events
                 WHERE id > ? AND id <= ?
            )
            GROUP BY day, provider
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
    fn both_distinct_columns_are_recomputed_across_windows() {
        let c = testdb::conn();
        testdb::project(&c, 1, "a", "claude");
        testdb::project(&c, 2, "b", "claude");
        testdb::event(
            &c,
            1,
            None,
            1,
            "s1",
            "claude",
            "m",
            "2026-01-01",
            (1, 1, 0, 0),
            1.0,
        );
        ProviderDayMartBuilder.refresh(&c, 0).unwrap();
        // Same session AND same project again — neither DISTINCT count moves.
        testdb::event(
            &c,
            2,
            None,
            1,
            "s1",
            "claude",
            "m",
            "2026-01-01",
            (1, 1, 0, 0),
            1.0,
        );
        // …plus a genuinely new project.
        testdb::event(
            &c,
            3,
            None,
            2,
            "s2",
            "claude",
            "m",
            "2026-01-01",
            (1, 1, 0, 0),
            1.0,
        );
        ProviderDayMartBuilder.refresh(&c, 1).unwrap();

        let (msgs, sc, pc, cost): (i64, i64, i64, f64) = c
            .query_row(
                "SELECT message_count, session_count, project_count, cost_usd \
                 FROM provider_day_mart",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!((msgs, sc, pc), (3, 2, 2));
        assert!((cost - 3.0).abs() < 1e-12);
    }
}
