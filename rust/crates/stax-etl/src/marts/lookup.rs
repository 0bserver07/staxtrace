//! Id-keyed reads from the partitioned `messages` view.
//!
//! Since v008, `messages` is a UNION-ALL view over monthly partitions. Put that
//! view on the right side of a `LEFT JOIN` and SQLite cannot flatten it — a
//! compound subquery is never flattened into the right operand of an outer join
//! — so it copies the whole view into a temp b-tree, then builds an automatic
//! index over the copy to probe it. Every column the statement reads is copied
//! for every message in the store, `raw_json` included. On the maintainer's
//! store one resident process held three such temp files totalling over 9.5
//! GB, and macOS logged 549.76 GB of file-backed writes from it over 19,037
//! seconds.
//!
//! A `WHERE` term that names only view columns and bound values is pushed into
//! every arm instead, and each arm seeks its own primary key or `(session_fk,
//! seq)` index. So the marts read their `usage_events` window on its own and
//! fetch the messages it names through the two functions here.
//! [`tests::window_reads_never_materialize_the_view`] pins the plans.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params_from_iter};

/// Ids per `IN (…)` list: far below SQLite's bound-parameter limit, and small
/// enough that one chunk of `raw_json` stays a few megabytes.
const CHUNK: usize = 256;

/// `SELECT id, <columns> FROM messages WHERE id IN (…)`, chunked, keyed by id.
///
/// An id with no message row is absent from the map, which is exactly what the
/// `LEFT JOIN` this replaces produced for a deleted source message. `columns` is
/// a fixed string at every call site, never input; `map` reads them by name.
pub(crate) fn messages_by_id<T>(
    conn: &Connection,
    columns: &str,
    ids: impl IntoIterator<Item = i64>,
    mut map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<HashMap<i64, T>> {
    let mut wanted: Vec<i64> = ids.into_iter().collect();
    wanted.sort_unstable();
    wanted.dedup();
    let mut out = HashMap::with_capacity(wanted.len());
    for chunk in wanted.chunks(CHUNK) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT id, {columns} FROM messages WHERE id IN ({placeholders})"
        ))?;
        let mut rows = stmt.query(params_from_iter(chunk))?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get("id")?;
            out.insert(id, map(row)?);
        }
    }
    Ok(out)
}

/// `raw_json` of the message that follows `(session_fk, seq)` in its session.
///
/// The bound form of the correlated subquery `message_tool` used to run inside
/// its `LEFT JOIN`. With both values bound, every arm seeks its `(session_fk,
/// seq)` index and SQLite merges the arms in `seq` order, so `LIMIT 1` stops at
/// the first row rather than sorting the rest of the session.
///
/// `seq` is selected although only `raw_json` is wanted: SQLite flattens the
/// view into a compound `ORDER BY` — the merge — only when the sort column is
/// in the result set. Without it the arms feed a co-routine and every later
/// message of the session is read and sorted to find the first one.
pub(crate) fn next_raw_json(
    conn: &Connection,
    session_fk: i64,
    seq: i64,
) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached(NEXT_MESSAGE_SQL)?;
    let raw: Option<Option<String>> = stmt
        .query_row(rusqlite::params![session_fk, seq], |r| r.get(1))
        .optional()?;
    Ok(raw.flatten())
}

const NEXT_MESSAGE_SQL: &str =
    "SELECT seq, raw_json FROM messages WHERE session_fk = ? AND seq > ? ORDER BY seq LIMIT 1";

#[cfg(test)]
pub(crate) mod tests {
    use super::super::testdb;
    use super::*;

    /// The mart test store with `messages` swapped for the real v008 shape: two
    /// monthly partitions plus `messages_unknown` behind a UNION-ALL view. The
    /// plain-table `messages` in [`testdb`] is why no mart test ever saw the
    /// materialization this module exists to avoid.
    pub(crate) fn partitioned() -> Connection {
        let c = testdb::conn();
        c.execute_batch("DROP TABLE messages").unwrap();
        let parts = ["messages_202608", "messages_202609", "messages_unknown"];
        for p in parts {
            c.execute_batch(&format!(
                "CREATE TABLE {p} (
                    id INTEGER PRIMARY KEY, session_fk INTEGER NOT NULL,
                    seq INTEGER NOT NULL, timestamp TEXT, role TEXT,
                    content_text TEXT, tools_json TEXT, raw_json TEXT,
                    UNIQUE (session_fk, seq));
                 CREATE INDEX idx_{p}_session_seq ON {p}(session_fk, seq);"
            ))
            .unwrap();
        }
        let arms: Vec<String> = parts
            .iter()
            .map(|p| {
                format!(
                    "SELECT id, session_fk, seq, timestamp, role, content_text, \
                     tools_json, raw_json FROM {p}"
                )
            })
            .collect();
        c.execute_batch(&format!(
            "CREATE VIEW messages AS {}",
            arms.join(" UNION ALL ")
        ))
        .unwrap();
        c
    }

    /// Insert straight into a partition — the view is not writable.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn part_message(
        c: &Connection,
        partition: &str,
        id: i64,
        session_fk: i64,
        seq: i64,
        ts: &str,
        role: &str,
        content_text: &str,
        tools_json: &str,
        raw_json: &str,
    ) {
        c.execute(
            &format!(
                "INSERT INTO {partition} (id, session_fk, seq, timestamp, role, \
                 content_text, tools_json, raw_json) VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
            ),
            rusqlite::params![
                id,
                session_fk,
                seq,
                ts,
                role,
                content_text,
                tools_json,
                raw_json
            ],
        )
        .unwrap();
    }

    /// Every `detail` line of `EXPLAIN QUERY PLAN` for `sql`.
    pub(crate) fn plan(c: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let n = stmt.parameter_count();
        let params: Vec<i64> = vec![1; n];
        stmt.query_map(params_from_iter(params), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// A plan that copies, scans or sorts the partitioned view instead of
    /// seeking it.
    pub(crate) fn touches_the_whole_view(plan: &[String]) -> bool {
        plan.iter().any(|line| {
            line.contains("MATERIALIZE")
                || line.contains("AUTOMATIC")
                || line.starts_with("SCAN messages")
                || line.contains("CO-ROUTINE messages")
                || line.contains("TEMP B-TREE")
        })
    }

    #[test]
    fn window_reads_never_materialize_the_view() {
        let c = partitioned();
        let by_id = format!(
            "SELECT id, session_fk, seq, raw_json FROM messages WHERE id IN ({})",
            ["?"; 3].join(",")
        );
        for sql in [by_id.as_str(), NEXT_MESSAGE_SQL] {
            let p = plan(&c, sql);
            assert!(!touches_the_whole_view(&p), "{sql}\n{p:#?}");
        }
        let merged = plan(&c, NEXT_MESSAGE_SQL);
        assert!(merged.iter().any(|l| l.starts_with("MERGE")), "{merged:#?}");
    }

    #[test]
    fn dropping_seq_from_the_follower_query_loses_the_merge() {
        // Why `NEXT_MESSAGE_SQL` selects a column it does not use.
        let c = partitioned();
        let p = plan(
            &c,
            "SELECT raw_json FROM messages WHERE session_fk = ? AND seq > ? ORDER BY seq LIMIT 1",
        );
        assert!(touches_the_whole_view(&p), "{p:#?}");
    }

    #[test]
    fn the_gate_catches_the_shape_it_replaced() {
        // The pre-fix `message_tool` window, verbatim. If this ever stops
        // materializing, SQLite learned to flatten it and the gate above is
        // guarding nothing — revisit, do not delete.
        let c = partitioned();
        let legacy = "SELECT e.source_message_fk, m.raw_json, (
                          SELECT m2.raw_json FROM messages m2
                           WHERE m2.session_fk = m.session_fk AND m2.seq > m.seq
                           ORDER BY m2.seq LIMIT 1)
                        FROM usage_events e
                        LEFT JOIN messages m ON m.id = e.source_message_fk
                       WHERE e.id > ? AND e.id <= ?
                       ORDER BY e.id";
        let p = plan(&c, legacy);
        assert!(touches_the_whole_view(&p), "{p:#?}");
    }

    #[test]
    fn lookups_cross_partitions_and_skip_missing_ids() {
        let c = partitioned();
        part_message(
            &c,
            "messages_202608",
            1,
            7,
            10,
            "2026-08-31T23:59:59Z",
            "assistant",
            "",
            "[]",
            "a",
        );
        part_message(
            &c,
            "messages_202609",
            2,
            7,
            20,
            "2026-09-01T00:00:01Z",
            "user",
            "",
            "[]",
            "b",
        );
        part_message(&c, "messages_unknown", 3, 8, 5, "", "user", "", "[]", "c");

        let got = messages_by_id(&c, "raw_json", [2, 1, 99, 3, 1], |r| {
            r.get::<_, Option<String>>("raw_json")
        })
        .unwrap();
        assert_eq!(got.len(), 3, "99 has no row; the duplicate 1 is read once");
        assert_eq!(got[&1].as_deref(), Some("a"));
        assert_eq!(got[&3].as_deref(), Some("c"));

        // The next message sits in the following month's partition.
        assert_eq!(next_raw_json(&c, 7, 10).unwrap().as_deref(), Some("b"));
        assert_eq!(next_raw_json(&c, 7, 20).unwrap(), None);
        assert_eq!(next_raw_json(&c, 8, 5).unwrap(), None);
    }

    #[test]
    fn a_long_id_list_is_read_in_chunks() {
        let c = partitioned();
        let n = i64::try_from(CHUNK).unwrap() * 2 + 3;
        for id in 1..=n {
            part_message(
                &c,
                "messages_202609",
                id,
                1,
                id,
                "2026-09-02T00:00:00Z",
                "user",
                "",
                "[]",
                "x",
            );
        }
        let got = messages_by_id(&c, "seq", 1..=n, |r| r.get::<_, i64>("seq")).unwrap();
        assert_eq!(i64::try_from(got.len()).unwrap(), n);
        assert_eq!(got[&n], n);
    }
}
