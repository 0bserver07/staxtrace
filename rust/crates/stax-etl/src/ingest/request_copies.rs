//! Takes back the request copies that earlier builds stored as messages.
//!
//! [`REQUEST_COPY`] says what they are. The reader skips them now, but a store
//! filled before that has one for nearly every message of a recent Claude Code
//! session. They raised the message, prompt and tool counts, gave memory and
//! search the same hit twice, and stood between a slash command and the replies
//! it set off.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use stax_adapters::claude::REQUEST_COPY;

use super::search_index;
use crate::marts::{command, dims, in_one_commit};

/// A copy, among the messages without a time. `?1` is [`pattern`]. The `+` keeps
/// SQLite from finding them by time, which finds everybody's.
const IS_COPY: &str = "+timestamp = '' AND raw_json GLOB ?1";

/// How the store writes the start of a copy's line.
fn pattern() -> String {
    format!("{{\"type\": \"{REQUEST_COPY}\"*")
}

struct Session {
    id: i64,
    session_id: String,
}

/// Remove them from the store and from the search index at `index_path`, and
/// count again what they were counted in. Returns how many there were.
///
/// It goes a project at a time and can stop anywhere: a project still has its
/// copies, and is found again, or its command names are missing, which
/// [`recount_if_off`](crate::marts::watermark::recount_if_off) notices.
///
/// # Errors
/// Any SQLite error. The next call does what this one left.
pub fn remove(
    conn: &Connection,
    index_path: Option<&Path>,
    keep_going: &dyn Fn() -> bool,
) -> Result<u64> {
    let projects = sessions_with_copies(conn)?;
    if projects.is_empty() {
        return Ok(0);
    }
    if let Some(path) = index_path.filter(|path| path.exists()) {
        let sessions = projects.values().flatten();
        search_index::remove_untimed(path, sessions.map(|s| s.session_id.as_str()))?;
    }
    let mut removed = 0;
    for (project_id, sessions) in &projects {
        if !keep_going() {
            break;
        }
        // This reader passes over the copies, so it can go first.
        dims::refresh_message_dims(conn, &[*project_id])?;
        for session in sessions {
            removed += remove_from(conn, *project_id, session)?;
        }
        // Which command a reply belongs to is read off the message before it.
        command::recount_project(conn, *project_id)?;
    }
    Ok(removed)
}

/// By project. Only Claude Code writes them, and it gives every other message a
/// time, so in a store without copies this looks at next to nothing.
fn sessions_with_copies(conn: &Connection) -> Result<BTreeMap<i64, Vec<Session>>> {
    let mut projects: BTreeMap<i64, Vec<Session>> = BTreeMap::new();
    let partition = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'messages_unknown'",
            [],
            |_| Ok(()),
        )
        .optional()?;
    if partition.is_none() {
        return Ok(projects);
    }
    let mut stmt = conn.prepare(&format!(
        "SELECT s.project_id, s.id, s.session_id \
           FROM projects p JOIN sessions s ON s.project_id = p.id \
          WHERE p.provider = 'claude' \
            AND EXISTS (SELECT 1 FROM messages_unknown \
                         WHERE session_fk = s.id AND {IS_COPY})"
    ))?;
    let mut rows = stmt.query([pattern()])?;
    while let Some(row) = rows.next()? {
        projects.entry(row.get(0)?).or_default().push(Session {
            id: row.get(1)?,
            session_id: row.get(2)?,
        });
    }
    Ok(projects)
}

/// One commit, so nothing else waits long for its turn to write.
fn remove_from(conn: &Connection, project_id: i64, session: &Session) -> Result<u64> {
    let mut removed = 0;
    in_one_commit(conn, || {
        removed = conn.execute(
            &format!("DELETE FROM messages_unknown WHERE session_fk = ?2 AND {IS_COPY}"),
            rusqlite::params![pattern(), session.id],
        )?;
        conn.execute(
            "UPDATE sessions SET message_count = MAX(message_count - ?, 0) WHERE id = ?",
            rusqlite::params![i64::try_from(removed)?, session.id],
        )?;
        conn.execute(
            "DELETE FROM command_mart WHERE project_id = ?",
            [project_id],
        )?;
        Ok(())
    })?;
    Ok(u64::try_from(removed)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::marts::{testdb, watermark};

    /// A store as an earlier build left it: `/review`, its copy, a reply and
    /// the reply's copy, all counted.
    fn stored_with_copies() -> Connection {
        let c = testdb::conn();
        c.execute_batch("DROP TABLE messages").unwrap();
        for part in ["messages_202611", "messages_unknown"] {
            c.execute_batch(&format!(
                "CREATE TABLE {part} (id INTEGER PRIMARY KEY, session_fk INTEGER NOT NULL,
                    seq INTEGER NOT NULL, timestamp TEXT NOT NULL, role TEXT, content_text TEXT,
                    tools_json TEXT, raw_json TEXT, UNIQUE (session_fk, seq))"
            ))
            .unwrap();
        }
        c.execute_batch(
            "CREATE VIEW messages AS SELECT * FROM messages_202611 \
             UNION ALL SELECT * FROM messages_unknown",
        )
        .unwrap();
        testdb::project(&c, 1, "p", "claude");
        testdb::session(&c, 7, 1, "s1");
        testdb::session(&c, 8, 1, "s2");
        let line = |kind: &str, role: &str, text: &str| {
            format!(r#"{{"type": "{kind}", "message": {{"role": "{role}", "content": "{text}"}}}}"#)
        };
        let t = "2026-11-02T10:00:0";
        for (id, session, time, role, text, kind) in [
            (1, 7, format!("{t}0Z"), "user", "/review", "user"),
            (2, 7, String::new(), "user", "context", REQUEST_COPY),
            (3, 7, format!("{t}1Z"), "assistant", "ok", "assistant"),
            (4, 7, String::new(), "assistant", "ok", REQUEST_COPY),
            (5, 8, format!("{t}2Z"), "user", "hello", "user"),
            // Without a time, and not a copy.
            (6, 8, String::new(), "user", "old", "user"),
        ] {
            let part = if time.is_empty() { "unknown" } else { "202611" };
            c.execute(
                &format!("INSERT INTO messages_{part} VALUES (?, ?, ?, ?, ?, ?, '[]', ?)"),
                rusqlite::params![id, session, id, time, role, text, line(kind, role, text)],
            )
            .unwrap();
        }
        c.execute_batch(
            "UPDATE sessions SET message_count = 4 WHERE id = 7;
             UPDATE sessions SET message_count = 2 WHERE id = 8;",
        )
        .unwrap();
        let day = "2026-11-02";
        testdb::event(
            &c,
            1,
            Some(3),
            1,
            "s1",
            "claude",
            "m",
            day,
            (1, 1, 0, 0),
            0.5,
        );
        c
    }

    fn one<T: rusqlite::types::FromSql>(c: &Connection, sql: &str) -> T {
        c.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn the_copies_go_and_what_they_changed_is_counted_again() {
        let c = stored_with_copies();
        watermark::refresh_all_marts(&c, "t").unwrap();
        let name = "SELECT group_concat(command_name) FROM command_mart";
        assert_eq!(one::<String>(&c, name), "freeform", "the copy hid it");
        c.execute_batch("UPDATE project_mart SET total_user_messages = 9")
            .unwrap();

        assert_eq!(remove(&c, None, &|| true).unwrap(), 2);

        assert_eq!(
            one::<String>(
                &c,
                "SELECT group_concat(id) FROM (SELECT id FROM messages ORDER BY id)"
            ),
            "1,3,5,6"
        );
        assert_eq!(
            one::<String>(&c, "SELECT group_concat(message_count) FROM sessions"),
            "2,2"
        );
        assert_eq!(one::<String>(&c, name), "/review", "and only that");
        assert_eq!(
            one::<i64>(&c, "SELECT total_user_messages FROM project_mart"),
            3
        );
        assert_eq!(remove(&c, None, &|| true).unwrap(), 0, "once");
    }

    #[test]
    fn stopping_leaves_the_rest_for_the_next_start() {
        let c = stored_with_copies();
        watermark::refresh_all_marts(&c, "t").unwrap();
        assert_eq!(remove(&c, None, &|| false).unwrap(), 0);
        assert_eq!(one::<i64>(&c, "SELECT COUNT(*) FROM messages"), 6);
        assert_eq!(remove(&c, None, &|| true).unwrap(), 2);
    }

    #[test]
    fn a_store_from_before_monthly_tables_is_left_alone() {
        assert_eq!(remove(&testdb::conn(), None, &|| true).unwrap(), 0);
    }

    /// Not a test: run the repair on the COPY of a real store at
    /// `STAX_COPIES_STORE` and say what it did.
    #[test]
    #[ignore]
    fn repair_a_real_store() {
        let Ok(store) = std::env::var("STAX_COPIES_STORE") else {
            return;
        };
        let index = std::env::var("STAX_COPIES_INDEX").ok();
        let c = Connection::open(store).unwrap();
        let started = std::time::Instant::now();
        let removed = remove(&c, index.as_ref().map(Path::new), &|| true).unwrap();
        eprintln!("removed {removed} in {:.1?}", started.elapsed());
        let started = std::time::Instant::now();
        assert_eq!(remove(&c, None, &|| true).unwrap(), 0);
        eprintln!("nothing left, found in {:.1?}", started.elapsed());
    }
}
