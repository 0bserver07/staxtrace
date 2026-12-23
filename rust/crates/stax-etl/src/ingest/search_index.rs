//! Keeping `search_index.db` current: the full-text index every `stax memory`
//! verb searches.
//!
//! The Python build re-indexed a project after each ingest. The Rust port left
//! that slot empty ([`super::reindex`] registers no sink), and the memory verbs
//! trust an index that has any rows at all, so on a store that came from
//! Python every search silently stopped at the day of the switch.
//!
//! This appends instead of re-indexing. Existing rows stay as they are, because
//! `embeddings.db` points at their ids. New rows come from the store in id
//! order up to a watermark kept in `index_metadata`, so a pass costs what is
//! new. An index without a watermark (written by Python, or new) is brought up
//! to date once: a session it already knows continues after its last indexed
//! timestamp, and every other session goes in whole.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context as _, Result};
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};
use stax_adapters::pyval::slug_for_path;
use stax_core::subagent::{AGENT, WORK_OF};

/// The `index_metadata` row holding the last store message id indexed.
const WATERMARK: &str = ".store-watermark";
/// The row that says that [`put_right`] has nothing left to do.
const RIGHT: &str = ".put-right";
/// Store ids read per transaction: bounded memory, and progress that survives
/// an interrupted first pass.
const WINDOW: i64 = 20_000;

/// The newest message id in the store. Not `MAX(id)`: `messages` is a view over
/// monthly tables, and SQLite answers `MAX` over it by reading every row (39 s
/// for 1.5M messages). This stops at the first.
const NEWEST_ID_SQL: &str = "SELECT id FROM messages ORDER BY id DESC LIMIT 1";
/// One window of messages. `id` is selected so SQLite can merge the monthly
/// tables in order instead of copying and sorting them.
const WINDOW_SQL: &str = "SELECT id, session_fk, role, content_text, \
        COALESCE(timestamp, ''), COALESCE(model, '') \
   FROM messages WHERE id > ?1 AND id <= ?2 \
    AND role IN ('user', 'assistant') AND content_text <> '' ORDER BY id";

/// The schema Python's `SearchService` creates, verbatim: `messages_fts` is an
/// external-content index the triggers keep in step with `messages`.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    project TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    timestamp TEXT,
    model TEXT,
    tokens_input INTEGER DEFAULT 0,
    tokens_output INTEGER DEFAULT 0
);
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
    content, content='messages', content_rowid='id', tokenize='porter unicode61'
);
CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
END;
CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, content) VALUES('delete', old.id, old.content);
END;
CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, content) VALUES('delete', old.id, old.content);
    INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
END;
CREATE TABLE IF NOT EXISTS index_metadata (
    project TEXT PRIMARY KEY,
    indexed_at TEXT,
    message_count INTEGER
);
CREATE INDEX IF NOT EXISTS idx_messages_project ON messages(project);
CREATE INDEX IF NOT EXISTS idx_messages_timestamp ON messages(timestamp);
CREATE INDEX IF NOT EXISTS idx_messages_role ON messages(role);
CREATE INDEX IF NOT EXISTS idx_messages_model ON messages(model);
";

/// Drop what the index holds without a time from these sessions; how many rows.
///
/// # Errors
/// The index cannot be opened or written.
pub fn remove_untimed<'a>(
    index_path: &Path,
    sessions: impl Iterator<Item = &'a str>,
) -> Result<usize> {
    let index = open(index_path)?;
    let sessions = serde_json::to_string(&sessions.collect::<Vec<_>>())?;
    Ok(index.execute(
        "DELETE FROM messages WHERE timestamp = '' \
            AND session_id IN (SELECT value FROM json_each(?))",
        [sessions],
    )?)
}

fn open(index_path: &Path) -> Result<Connection> {
    let index = Connection::open(index_path)
        .with_context(|| format!("opening {}", index_path.display()))?;
    index.busy_timeout(std::time::Duration::from_secs(10))?;
    index.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    index.execute_batch(SCHEMA)?;
    Ok(index)
}

/// Build the index again from nothing; the number of messages added.
///
/// # Errors
/// As for [`refresh`], which goes on from where this stopped.
pub fn rebuild(store: &Connection, index_path: &Path) -> Result<u64> {
    open(index_path)?.execute_batch(
        "BEGIN IMMEDIATE;
         DROP TABLE messages_fts;
         DROP TRIGGER messages_ai; DROP TRIGGER messages_ad; DROP TRIGGER messages_au;
         DELETE FROM messages; DELETE FROM index_metadata;
         COMMIT;",
    )?;
    refresh(store, index_path, false)
}

/// Index every user and assistant message `store` gained since the last call;
/// the number added. `all_read` when the store has every log there is.
///
/// # Errors
/// The index cannot be opened or written, or the store cannot be read. What
/// earlier windows added stays: the next call continues from there.
pub fn refresh(store: &Connection, index_path: &Path, all_read: bool) -> Result<u64> {
    let mut index = open(index_path)?;

    let last: i64 = store
        .query_row(NEWEST_ID_SQL, [], |row| row.get(0))
        .optional()?
        .unwrap_or(0);
    let watermark = indexed_up_to(&index)?;
    put_right(store, &mut index, watermark.unwrap_or(0), all_read)?;
    if watermark.is_some_and(|mark| mark >= last) {
        return Ok(0);
    }
    // Only the first pass over an index without a watermark needs this.
    let already: HashMap<String, String> = match watermark {
        Some(_) => HashMap::new(),
        None => {
            let mut stmt = index.prepare(
                "SELECT session_id, COALESCE(MAX(timestamp), '') FROM messages GROUP BY session_id",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        }
    };
    // Loaded up front: joining the partitioned `messages` view would copy it.
    // What a sub-agent wrote is found in the session that started it.
    let sessions: HashMap<i64, (String, String, bool)> = {
        let mut stmt = store.prepare(&format!(
            "SELECT s.id, {WORK_OF}, COALESCE(p.slug, ''), {AGENT} IS NULL FROM sessions s \
             LEFT JOIN projects p ON p.id = s.project_id"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let mut added = 0_u64;
    loop {
        // Asked each time, because another process can be adding too.
        let tx = index.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let from = indexed_up_to(&tx)?.unwrap_or(0);
        if from >= last {
            break;
        }
        let to = from.saturating_add(WINDOW).min(last);
        {
            let mut read = store.prepare_cached(WINDOW_SQL)?;
            let mut write = tx.prepare_cached(
                "INSERT INTO messages (session_id, project, role, content, timestamp, model) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut rows = read.query([from, to])?;
            while let Some(row) = rows.next()? {
                let fk: i64 = row.get(1)?;
                let Some((session, project, own)) = sessions.get(&fk) else {
                    continue;
                };
                let timestamp: String = row.get(4)?;
                if *own && already.get(session).is_some_and(|seen| timestamp <= *seen) {
                    continue;
                }
                let (mut role, content, model): (String, String, String) =
                    (row.get(2)?, row.get(3)?, row.get(5)?);
                if content.trim().is_empty() {
                    continue;
                }
                if !own {
                    // Its instructions come from the model, not from the user.
                    "assistant".clone_into(&mut role);
                }
                write.execute(params![session, project, role, content, timestamp, model])?;
                added += 1;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO index_metadata (project, indexed_at, message_count) \
             VALUES (?1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), ?2)",
            params![WATERMARK, to],
        )?;
        tx.commit()?;
    }
    Ok(added)
}

/// The last store message the index has, `None` when it does not say.
fn indexed_up_to(index: &Connection) -> rusqlite::Result<Option<i64>> {
    index
        .query_row(
            "SELECT message_count FROM index_metadata WHERE project = ?",
            [WATERMARK],
            |row| row.get(0),
        )
        .optional()
}

/// Follow what reading changes in a store of an earlier build: projects get
/// other names ([`super::project_names`]), and Codex sessions are read anew
/// ([`super::old_codex`]). Of those the index drops what it has, because all they
/// say is in messages after the `watermark`.
///
/// Nothing is left to do once every log was read.
fn put_right(
    store: &Connection,
    index: &mut Connection,
    watermark: i64,
    all_read: bool,
) -> Result<()> {
    let is_done = index
        .prepare("SELECT 1 FROM index_metadata WHERE project = ?")?
        .exists([RIGHT])?;
    if is_done {
        return Ok(());
    }
    let mut is_project = store.prepare("SELECT 1 FROM projects WHERE slug = ?")?;
    let mut renamed: Vec<(String, String)> = Vec::new();
    {
        let mut indexed = index.prepare("SELECT DISTINCT project FROM messages")?;
        let mut rows = indexed.query([])?;
        while let Some(row) = rows.next()? {
            let old: String = row.get(0)?;
            let new = slug_for_path(&old);
            if new != old && !is_project.exists([&old])? && is_project.exists([&new])? {
                renamed.push((new, old));
            }
        }
    }
    let mut sessions = store.prepare(
        "SELECT s.id, s.session_id FROM projects p JOIN sessions s ON s.project_id = p.id \
          WHERE p.provider = 'codex'",
    )?;
    let mut known =
        store.prepare("SELECT 1 FROM messages WHERE session_fk = ? AND +id <= ? LIMIT 1")?;
    let mut old: Vec<String> = Vec::new();
    let mut rows = sessions.query([])?;
    while let Some(row) = rows.next()? {
        if !known.exists([row.get::<_, i64>(0)?, watermark])? {
            old.push(row.get(1)?);
        }
    }
    let change = index.transaction()?;
    change.execute(
        "DELETE FROM messages WHERE session_id IN (SELECT value FROM json_each(?))",
        [serde_json::to_string(&old)?],
    )?;
    for (new, old) in renamed {
        change.execute(
            "UPDATE messages SET project = ? WHERE project = ?",
            [new, old],
        )?;
    }
    if all_read {
        change.execute(
            "INSERT INTO index_metadata (project, indexed_at) \
             VALUES (?, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))",
            [RIGHT],
        )?;
    }
    Ok(change.commit()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE projects (id INTEGER PRIMARY KEY, slug TEXT, provider TEXT);
             CREATE TABLE sessions (id INTEGER PRIMARY KEY, session_id TEXT, project_id INTEGER,
                                    agent_role TEXT, spawned_by_session_id TEXT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, session_fk INTEGER, role TEXT,
                                    content_text TEXT, timestamp TEXT, model TEXT);
             INSERT INTO projects VALUES (1, '-x-app', 'claude');
             INSERT INTO sessions (id, session_id, project_id) VALUES (1, 'old', 1), (2, 'new', 1);
             INSERT INTO messages VALUES
               (1, 1, 'user',      'fix the cache watermark', '2026-05-01T10:00:00Z', NULL),
               (2, 1, 'assistant', 'done, watermark moved',   '2026-05-01T10:01:00Z', 'm'),
               (3, 1, 'user',      'now the dns rebinding',   '2026-06-01T10:00:00Z', NULL),
               (4, 2, 'tool',      'rebinding tool output',   '2026-06-02T10:00:00Z', NULL),
               (5, 2, 'assistant', 'rebinding blocked',       '2026-06-02T10:01:00Z', 'm'),
               (6, 2, 'assistant', '',                        '2026-06-02T10:02:00Z', 'm');",
        )
        .unwrap();
        conn
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "stax-search-index-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("search_index.db")
    }

    fn matches(path: &Path, word: &str) -> Vec<(i64, String)> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT m.id, m.session_id FROM messages_fts \
                 JOIN messages m ON messages_fts.rowid = m.id \
                 WHERE messages_fts MATCH ?1 ORDER BY m.id",
            )
            .unwrap();
        let rows = stmt.query_map([word], |row| Ok((row.get(0)?, row.get(1)?)));
        rows.unwrap().map(Result::unwrap).collect()
    }

    /// A real store's `messages` is a view over monthly tables. Both reads have to
    /// walk those by id: this runs after every cycle that adds a message.
    #[test]
    fn neither_store_read_scans_or_sorts_the_whole_history() {
        let store = store();
        store
            .execute_batch(
                "ALTER TABLE messages RENAME TO messages_202605;
                 CREATE TABLE messages_202606 (id INTEGER PRIMARY KEY, session_fk INTEGER,
                     role TEXT, content_text TEXT, timestamp TEXT, model TEXT);
                 CREATE VIEW messages AS SELECT * FROM messages_202605
                     UNION ALL SELECT * FROM messages_202606;",
            )
            .unwrap();
        let plan = |sql: &str| -> String {
            let mut stmt = store.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            for i in 1..=stmt.parameter_count() {
                stmt.raw_bind_parameter(i, 1).unwrap();
            }
            let mut rows = stmt.raw_query();
            let mut lines = Vec::new();
            while let Some(row) = rows.next().unwrap() {
                lines.push(row.get::<_, String>(3).unwrap());
            }
            lines.join("\n")
        };
        let copies = |plan: &str| plan.contains("CO-ROUTINE") || plan.contains("TEMP B-TREE");
        for sql in [NEWEST_ID_SQL, WINDOW_SQL] {
            let plan = plan(sql);
            assert!(plan.starts_with("MERGE") && !copies(&plan), "{sql}\n{plan}");
        }
        assert!(
            copies(&plan("SELECT MAX(id) FROM messages")),
            "the shape this replaced is still the slow one"
        );
        assert_eq!(refresh(&store, &scratch("partitioned"), true).unwrap(), 4);
    }

    /// The case on every machine that came from Python: an index that stops in
    /// May. Its rows keep their ids; a known session continues after its last
    /// timestamp, a new one goes in whole, and nothing is indexed twice.
    #[test]
    fn a_python_index_is_caught_up_once_and_keeps_its_rows() {
        let store = store();
        let path = scratch("python");
        {
            let index = Connection::open(&path).unwrap();
            index.execute_batch(SCHEMA).unwrap();
            index
                .execute_batch(
                    "INSERT INTO messages (id, session_id, project, role, content, timestamp) VALUES
                       (7, 'old', '-x-app', 'user', 'fix the cache watermark', '2026-05-01T10:00:00Z'),
                       (8, 'old', '-x-app', 'assistant', 'done, watermark moved', '2026-05-01T10:01:00Z');",
                )
                .unwrap();
        }
        assert_eq!(refresh(&store, &path, true).unwrap(), 2);
        assert_eq!(
            matches(&path, "watermark"),
            [(7, "old".to_owned()), (8, "old".to_owned())]
        );
        let rebinding = matches(&path, "rebinding");
        assert_eq!(
            rebinding.len(),
            2,
            "user and assistant text, not tool output"
        );
        assert_eq!(refresh(&store, &path, true).unwrap(), 0, "nothing new");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn texts_follow_a_project_to_its_new_name() {
        let store = store();
        let path = scratch("renamed");
        refresh(&store, &path, false).unwrap();
        let index = Connection::open(&path).unwrap();
        index
            .execute_batch("UPDATE messages SET project = '-x.app' WHERE id < 3")
            .unwrap();
        let names = || -> String {
            let sql = "SELECT MIN(project) || ' ' || MAX(project) FROM messages";
            index.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        assert_eq!(names(), "-x-app -x.app");
        refresh(&store, &path, true).unwrap();
        assert_eq!(names(), "-x-app -x-app");
        assert_eq!(matches(&path, "watermark").len(), 2);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn what_a_sub_agent_wrote_is_found_in_its_session() {
        let store = store();
        store
            .execute_batch(
                "INSERT INTO sessions VALUES (3, 'agent-1', 1, 'sidechain', 'old');
                 INSERT INTO messages VALUES
                   (7, 3, 'user',      'look into the turbine', '2026-04-01T10:00:00Z', NULL),
                   (8, 3, 'assistant', 'the turbine is fine',   '2026-04-01T10:01:00Z', 'm');",
            )
            .unwrap();
        let path = scratch("sub-agent");
        assert_eq!(refresh(&store, &path, true).unwrap(), 6);
        let index = Connection::open(&path).unwrap();
        let found: i64 = index
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE content LIKE '%turbine%' \
                 AND session_id = 'old' AND role = 'assistant'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(found, 2);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_rebuild_keeps_nothing_of_the_old_index() {
        let store = store();
        let path = scratch("rebuild");
        refresh(&store, &path, true).unwrap();
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "INSERT INTO messages (session_id, project, role, content)
                   VALUES ('old', '-x-app', 'user', '[Tool Result: watermark]')",
            )
            .unwrap();
        assert_eq!(matches(&path, "watermark").len(), 3);
        assert_eq!(rebuild(&store, &path).unwrap(), 4);
        assert_eq!(matches(&path, "watermark").len(), 2);
        assert_eq!(refresh(&store, &path, true).unwrap(), 0);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn later_passes_add_only_what_the_store_gained() {
        let store = store();
        let path = scratch("fresh");
        assert_eq!(
            refresh(&store, &path, true).unwrap(),
            4,
            "a missing index is created"
        );
        store
            .execute_batch(
                "INSERT INTO messages VALUES (7, 1, 'user', 'rebinding again', '2025-01-01T00:00:00Z', NULL)",
            )
            .unwrap();
        // Once there is a watermark, only the id decides: a late-arriving old
        // session is new to the index whatever its timestamp says.
        assert_eq!(refresh(&store, &path, true).unwrap(), 1);
        assert_eq!(matches(&path, "rebinding").len(), 3);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
