//! The normalize pass — `messages → usage_events` over a whole store.
//!
//! * **A message is converted once.** `INSERT OR IGNORE` against the unique
//!   index on `source_message_fk` turns an already-converted message into a
//!   counted skip, which makes a second run a no-op and an interrupted run
//!   resumable.
//! * **A line that cannot be read costs that line, not the run.** It is counted
//!   in [`PassReport::rows_raised`].
//! * **Messages of an agent without a normalizer are passed over.**

use std::collections::HashMap;

use rusqlite::{Connection, Result as SqlResult};
use stax_core::queries::pyjson::Value as PyValue;
use stax_core::subagent::{AGENT, WORK_OF};

use super::base::UsageEvent;
use super::row::MsgRow;
use super::{NormalizeContext, Normalizer};

/// `_CHUNK_SIZE` — rows per streamed chunk, and per transaction.
pub const CHUNK_SIZE: i64 = 5_000;

/// `_CHECKPOINT_EVERY_CHUNKS` — fold the WAL back every N chunks so a
/// full-store pass cannot grow it into the gigabytes (observed: 1.5 GB after an
/// interrupted `--force`, which then degraded every reader).
pub const CHECKPOINT_EVERY_CHUNKS: u64 = 5;

/// The message's own columns a normalizer is given. Its session's id, its
/// project and its provider come after them.
pub(crate) const MESSAGE_COLUMNS: [&str; 17] = [
    "id",
    "session_fk",
    "seq",
    "timestamp",
    "role",
    "model",
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_create_tokens",
    "content_text",
    "tools_json",
    "raw_json",
    "is_sidechain",
    "uuid",
    "parent_uuid",
    "speed",
];

/// What one pass did — the events half of `BackfillReport`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PassReport {
    /// Rows written to `usage_events`.
    pub events_inserted: u64,
    /// Rows the UNIQUE index rejected because the message was already converted.
    pub events_skipped_duplicate: u64,
    /// `messages` rows streamed.
    pub messages_seen: u64,
    /// Rows whose normalizer raised — silently dropped, counted here because
    /// Python only logs them at DEBUG and a silent drop that nobody counts is
    /// how a parity gap hides.
    pub rows_raised: u64,
}

/// Read every message once and store the usage it reports.
///
/// # Errors
/// Any SQLite error. A chunk that fails is rolled back; earlier chunks stay
/// committed and the next pass resumes through `uniq_events_msg`.
pub fn run(conn: &Connection, ctx: &NormalizeContext) -> SqlResult<PassReport> {
    let sessions = sessions(conn)?;
    let mut report = PassReport::default();
    let mut last_id: i64 = 0;
    let mut chunks_done: u64 = 0;

    loop {
        let chunk = fetch_chunk(conn, last_id)?;
        let Some((id, ..)) = chunk.last() else {
            break;
        };
        last_id = *id;

        conn.execute_batch("BEGIN")?;
        let outcome = (|| -> SqlResult<()> {
            for (_, session_fk, mut row) in chunk {
                let Some(session) = sessions.get(&session_fk) else {
                    continue;
                };
                report.messages_seen += 1;
                row.insert("session_id", PyValue::Str(session.session_id.clone()));
                row.insert("agent", session.agent.clone());
                row.insert("project_id", PyValue::Int(session.project_id));
                row.insert("provider", PyValue::Str(session.provider.clone()));

                let (inserted, skipped, raised) =
                    normalize_and_insert(conn, ctx, session.normalizer, &row)?;
                report.events_inserted += inserted;
                report.events_skipped_duplicate += skipped;
                report.rows_raised += raised;
            }
            Ok(())
        })();
        match outcome {
            Ok(()) => conn.execute_batch("COMMIT")?,
            Err(err) => {
                conn.execute_batch("ROLLBACK")?;
                return Err(err);
            }
        }

        chunks_done += 1;
        if chunks_done.is_multiple_of(CHECKPOINT_EVERY_CHUNKS) {
            // PASSIVE never blocks; a busy reader defers it to the next pass.
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
        }
    }

    Ok(report)
}

/// What a normalizer needs to know beside the message itself.
struct Session {
    session_id: String,
    agent: PyValue,
    project_id: i64,
    provider: String,
    normalizer: &'static dyn Normalizer,
}

/// Every session whose agent has a normalizer.
fn sessions(conn: &Connection) -> SqlResult<HashMap<i64, Session>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT s.id, {WORK_OF}, s.project_id, p.provider, {AGENT} \
         FROM sessions s JOIN projects p ON p.id = s.project_id",
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = HashMap::new();
    while let Some(row) = rows.next()? {
        let provider: String = row.get(3)?;
        if let Some(normalizer) = super::get(&provider) {
            let session = Session {
                session_id: row.get(1)?,
                agent: sqlite_to_py(row.get_ref(4)?),
                project_id: row.get(2)?,
                provider,
                normalizer,
            };
            out.insert(row.get(0)?, session);
        }
    }
    Ok(out)
}

/// The next messages after `last_id`: id, session, and the row.
///
/// They are read alone, in the order of their ids. Joined to their sessions,
/// SQLite would start from the agents and sort the whole store again for every
/// chunk: on a store of 13 GB that never came to an end, and filled the disk.
fn fetch_chunk(conn: &Connection, last_id: i64) -> SqlResult<Vec<(i64, i64, MsgRow)>> {
    let mut stmt = conn.prepare_cached(&chunk_sql())?;
    let rows = stmt.query_map([last_id, CHUNK_SIZE], |row| {
        let mut out = MsgRow::new();
        for (index, name) in MESSAGE_COLUMNS.iter().enumerate() {
            out.insert(*name, sqlite_to_py(row.get_ref(index)?));
        }
        Ok((row.get(0)?, row.get(1)?, out))
    })?;
    rows.collect()
}

fn chunk_sql() -> String {
    format!(
        "SELECT {} FROM messages WHERE id > ? ORDER BY id LIMIT ?",
        MESSAGE_COLUMNS.join(", ")
    )
}

/// The `sqlite3` type mapping Python's driver applies: INTEGER → `int`, REAL →
/// `float`, TEXT → `str`, NULL → `None`.
///
/// BLOB has no `pyjson::Value` home. It is unreachable for these twenty columns
/// on the maintainer's store (measured: `typeof(raw_json)` is `'text'` for all
/// 383,700 rows) and is mapped to a lossy-UTF-8 string, which is what
/// `_safe_load_raw`'s `decode("utf-8", errors="replace")` would have produced
/// had it been reached.
pub(crate) fn sqlite_to_py(value: rusqlite::types::ValueRef<'_>) -> PyValue {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => PyValue::Null,
        ValueRef::Integer(n) => PyValue::Int(n),
        ValueRef::Real(x) => PyValue::Float(x),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            PyValue::Str(String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

/// Dispatch one row and persist what it yields.
/// Returns `(inserted, skipped_duplicate, raised)`.
fn normalize_and_insert(
    conn: &Connection,
    ctx: &NormalizeContext,
    normalizer: &dyn Normalizer,
    row: &MsgRow,
) -> SqlResult<(u64, u64, u64)> {
    // `except Exception: return 0, 0` — never let a poison row stop the run.
    let Ok(events) = normalizer.normalize(ctx, row) else {
        return Ok((0, 0, 1));
    };
    let mut inserted = 0;
    let mut skipped = 0;
    for event in events {
        if insert_event(conn, ctx, row, event)? {
            inserted += 1;
        } else {
            skipped += 1;
        }
    }
    Ok((inserted, skipped, 0))
}

/// Port of `ingest.writer.normalize_and_insert_event`. `true` when the row was
/// written, `false` when `uniq_events_msg` rejected it as a duplicate.
///
/// Every bind reproduces the writer's `event.get(k) or msg_row.get(k) or …`
/// chain. The `or`s are Python truthiness, so a `0` token count falls back the
/// same way a missing one does — which is invisible here (both sides are 0) and
/// would not be for a column where zero is meaningful.
///
/// Tokens that another event of the same reply counts are left out
/// ([`crate::replies`]).
pub(crate) fn insert_event(
    conn: &Connection,
    ctx: &NormalizeContext,
    row: &MsgRow,
    event: UsageEvent,
) -> SqlResult<bool> {
    use rusqlite::types::Value as SqlValue;

    let event = crate::replies::uncounted(conn, ctx, event)?;
    let provider = first_truthy_str(&[&event.provider, &super::row::str_or_empty(row, "provider")]);
    let account = if event.account.is_empty() {
        "default".to_string()
    } else {
        event.account.clone()
    };
    let session_id = first_truthy_str(&[
        &event.session_id,
        &super::row::str_or_empty(row, "session_id"),
    ]);
    let ts = first_truthy_str(&[&event.ts, &super::row::str_or_empty(row, "timestamp")]);
    let day = if event.day.is_empty() {
        day_of(&ts)
    } else {
        event.day.clone()
    };
    let model = first_truthy_str(&[&event.model, &super::row::str_or_empty(row, "model")]);
    let speed = {
        let candidate = first_truthy_str(&[&event.speed, &super::row::str_or_empty(row, "speed")]);
        if candidate.is_empty() {
            "standard".to_string()
        } else {
            candidate
        }
    };
    // `event.get("project_id") or msg_row.get("project_id")` — no coercion on
    // either side, so the value's Python type reaches the bind.
    let project_id = if event.project_id.is_truthy() {
        py_to_sqlite(&event.project_id)
    } else {
        py_to_sqlite(row.get("project_id").unwrap_or(&PyValue::Null))
    };
    let source_fk = py_to_sqlite(row.get("id").unwrap_or(&PyValue::Null));
    let role = first_truthy_str(&[&event.role, &super::row::str_or_empty(row, "role")]);

    let mut stmt = conn.prepare_cached(
        "INSERT OR IGNORE INTO usage_events (
            source_message_fk, provider, account, project_id,
            session_id, ts, day, model, speed,
            input_tokens, output_tokens,
            cache_read_tokens, cache_create_tokens, reasoning_tokens,
            cost_usd, cost_source, role, raw_extras, reply_id, calls, agent,
            cache_create_1h_tokens
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?;
    let changed = stmt.execute(rusqlite::params![
        source_fk,
        provider,
        account,
        project_id,
        session_id,
        ts,
        day,
        model,
        speed,
        event.input_tokens,
        event.output_tokens,
        event.cache_read_tokens,
        event.cache_create_tokens,
        event.reasoning_tokens,
        event.cost_usd,
        event.cost_source.as_str(),
        role,
        event
            .raw_extras
            .as_ref()
            .map_or(SqlValue::Null, |text| SqlValue::Text(text.clone())),
        event.reply_id,
        event.calls,
        py_to_sqlite(row.get("agent").unwrap_or(&PyValue::Null)),
        event.cache_create_1h_tokens,
    ])?;
    Ok(changed > 0)
}

/// `a or b or ""` over strings.
fn first_truthy_str(candidates: &[&String]) -> String {
    candidates
        .iter()
        .find(|text| !text.is_empty())
        .map_or_else(String::new, |text| (*text).clone())
}

/// `writer._day_of` — the cheap slice ONLY, no `fromisoformat` fallback. It is
/// a *different* function from `normalize.base._day_from_ts` and is written to
/// be, so the two are ported separately rather than shared.
fn day_of(ts: &str) -> String {
    let chars: Vec<char> = ts.chars().collect();
    if chars.len() < 10 {
        return String::new();
    }
    if chars[4] == '-' && chars[7] == '-' {
        chars[..10].iter().collect()
    } else {
        String::new()
    }
}

fn py_to_sqlite(value: &PyValue) -> rusqlite::types::Value {
    use rusqlite::types::Value as SqlValue;
    match value {
        PyValue::Null => SqlValue::Null,
        PyValue::Bool(b) => SqlValue::Integer(i64::from(*b)),
        PyValue::Int(n) => SqlValue::Integer(*n),
        PyValue::Float(x) => SqlValue::Real(*x),
        PyValue::Str(text) => SqlValue::Text(text.clone()),
        // A list or dict has no SQLite representation; `sqlite3` raises
        // `InterfaceError`. Unreachable for `id` / `project_id`.
        other => SqlValue::Text(super::row::py_repr(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::test_support::ctx;

    /// The minimal slice of schema v030 the pass touches.
    fn store() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory store");
        conn.execute_batch(
            "CREATE TABLE projects (id INTEGER PRIMARY KEY, provider TEXT NOT NULL);
             CREATE TABLE sessions (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL,
                                    project_id INTEGER NOT NULL, agent_role TEXT,
                                    spawned_by_session_id TEXT);
             CREATE TABLE messages (
                id INTEGER PRIMARY KEY, session_fk INTEGER, seq INTEGER,
                timestamp TEXT, role TEXT, model TEXT,
                input_tokens INTEGER DEFAULT 0, output_tokens INTEGER DEFAULT 0,
                cache_read_tokens INTEGER DEFAULT 0, cache_create_tokens INTEGER DEFAULT 0,
                content_text TEXT DEFAULT '', tools_json TEXT DEFAULT '[]', raw_json TEXT,
                is_sidechain INTEGER DEFAULT 0, uuid TEXT, parent_uuid TEXT,
                speed TEXT DEFAULT 'standard');
             CREATE TABLE usage_events (
                id INTEGER PRIMARY KEY, source_message_fk INTEGER NOT NULL,
                provider TEXT NOT NULL, account TEXT NOT NULL DEFAULT 'default',
                project_id INTEGER NOT NULL, session_id TEXT NOT NULL,
                ts TEXT NOT NULL, day TEXT NOT NULL, model TEXT NOT NULL DEFAULT '',
                speed TEXT NOT NULL DEFAULT 'standard',
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_create_tokens INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0.0,
                cost_source TEXT NOT NULL DEFAULT 'rate_card',
                role TEXT NOT NULL, raw_extras TEXT,
                reasoning_tokens INTEGER NOT NULL DEFAULT 0, reply_id TEXT, agent TEXT,
                calls INTEGER NOT NULL DEFAULT 1,
                cache_create_1h_tokens INTEGER NOT NULL DEFAULT 0);
             CREATE UNIQUE INDEX uniq_events_msg ON usage_events(source_message_fk);
             INSERT INTO projects VALUES (1, 'claude'), (2, 'antigravity');
             INSERT INTO sessions (id, session_id, project_id)
               VALUES (1, 'sess-a', 1), (2, 'sess-b', 2);
             INSERT INTO messages (id, session_fk, seq, timestamp, role, model,
                                   input_tokens, output_tokens)
               VALUES (1, 1, 0, '2026-04-25T00:00:00+00:00', 'assistant',
                       'claude-sonnet-4-5-20250929', 1000, 100),
                      (2, 1, 1, '2026-04-25T00:00:01+00:00', 'user', NULL, 0, 0),
                      (3, 1, 2, '2026-04-26T00:00:00+00:00', 'assistant',
                       'claude-sonnet-4-5-20250929', 0, 0),
                      (4, 2, 0, '2026-04-25T00:00:00+00:00', 'assistant', 'gemini-3-pro', 5, 5);",
        )
        .expect("schema");
        conn
    }

    #[test]
    fn only_billable_rows_of_registered_providers_become_events() {
        let conn = store();
        let report = run(&conn, &ctx()).expect("pass");
        // id 1 only: 2 is a user turn, 3 is all-zero, 4 is antigravity (no
        // normalizer, filtered in SQL).
        assert_eq!(report.events_inserted, 1);
        assert_eq!(report.messages_seen, 3, "antigravity never streams");
        assert_eq!(report.rows_raised, 0);
        let (fk, cost): (i64, f64) = conn
            .query_row(
                "SELECT source_message_fk, cost_usd FROM usage_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("one event");
        assert_eq!(fk, 1);
        assert!(cost > 0.0);
    }

    #[test]
    fn a_second_pass_inserts_nothing_and_counts_every_row_as_a_skip() {
        let conn = store();
        let first = run(&conn, &ctx()).expect("first pass");
        let second = run(&conn, &ctx()).expect("second pass");
        assert_eq!(second.events_inserted, 0);
        assert_eq!(second.events_skipped_duplicate, first.events_inserted);
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM usage_events", [], |r| r.get(0))
            .expect("count");
        assert_eq!(count, 1, "uniq_events_msg is the idempotence contract");
    }

    #[test]
    fn the_keyset_walk_crosses_chunk_boundaries_without_losing_or_repeating_a_row() {
        let conn = store();
        // More rows than one chunk, so `m.id > ?` has to carry the cursor.
        let rows = CHUNK_SIZE + 17;
        {
            let mut stmt = conn
                .prepare(
                    "INSERT INTO messages (id, session_fk, seq, timestamp, role, model,
                                           input_tokens, output_tokens)
                     VALUES (?, 1, ?, '2026-05-01T00:00:00+00:00', 'assistant',
                             'claude-sonnet-4-5-20250929', 10, 1)",
                )
                .expect("prepare");
            for i in 0..rows {
                stmt.execute(rusqlite::params![100 + i, i]).expect("insert");
            }
        }
        let report = run(&conn, &ctx()).expect("pass");
        assert_eq!(report.events_inserted, (rows + 1) as u64);
        let distinct: i64 = conn
            .query_row(
                "SELECT COUNT(DISTINCT source_message_fk) FROM usage_events",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(distinct, rows + 1);
    }

    #[test]
    fn a_poison_row_costs_the_row_not_the_run() {
        let conn = store();
        // A TEXT token column on an INTEGER-declared table: SQLite's type
        // affinity keeps 'abc' as TEXT, `int('abc')` raises, and the row is
        // dropped without stopping the pass.
        conn.execute(
            "INSERT INTO messages (id, session_fk, seq, timestamp, role, model, input_tokens)
             VALUES (99, 1, 9, '2026-04-25T00:00:00+00:00', 'assistant',
                     'claude-sonnet-4-5-20250929', 'abc')",
            [],
        )
        .expect("insert poison");
        let report = run(&conn, &ctx()).expect("pass survives");
        assert_eq!(report.rows_raised, 1);
        assert_eq!(report.events_inserted, 1, "the healthy row still lands");
    }

    #[test]
    fn messages_are_read_in_the_order_of_their_ids_without_sorting() {
        let conn = Connection::open_in_memory().expect("open");
        stax_core::schema::apply(&conn).expect("schema");
        for month in ["messages_202604", "messages_202605"] {
            crate::ingest::writer::ensure_partition(&conn, month).expect("partition");
        }
        let mut plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {}", chunk_sql()))
            .expect("prepare");
        let steps: Vec<String> = plan
            .query_map([0, CHUNK_SIZE], |row| row.get(3))
            .expect("plan")
            .collect::<SqlResult<_>>()
            .expect("steps");
        let reads: Vec<&String> = steps
            .iter()
            .filter(|step| step.contains("messages_"))
            .collect();
        assert!(reads.len() >= 3, "{steps:?}");
        assert!(
            reads.iter().all(|step| step.ends_with("(rowid>?)")),
            "{steps:?}"
        );
        assert!(
            !steps.iter().any(|step| step.contains("TEMP B-TREE")),
            "{steps:?}"
        );
    }

    #[test]
    fn day_of_is_the_cheap_slice_only() {
        assert_eq!(day_of("2026-04-25T00:00:00+00:00"), "2026-04-25");
        assert_eq!(day_of("2026-04-25"), "2026-04-25");
        assert_eq!(day_of("20260425T000000"), "", "no fromisoformat fallback");
        assert_eq!(day_of("short"), "");
    }
}
