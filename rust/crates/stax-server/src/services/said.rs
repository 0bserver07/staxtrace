//! What was said in the sessions, for what is worked out from the words alone:
//! questions with their answers ([`crate::routes::qa`]) and tags
//! ([`crate::routes::tags`]).
//!
//! One log at a time, and from the columns that hold the words. The lines the
//! agents wrote are not read: those of one project can take gigabytes.

use rusqlite::{Connection, Result};
use stax_core::prompt::own_words;
use stax_core::queries::outcome::is_injected_user_text;
use stax_core::subagent::{AGENT, WORK_OF};

/// One session's log, or one sub-agent's.
pub struct Log {
    row: i64,
    file: String,
    /// The session whose work it is.
    pub session_id: String,
    pub project: String,
    /// `false` for a sub-agent's: what that was told, no person typed.
    pub own: bool,
}

/// A prompt or a reply.
#[derive(Debug, Default, Clone)]
pub struct Message {
    /// Typed by a person.
    pub is_prompt: bool,
    /// Empty when a reply only used tools.
    pub text: String,
    pub timestamp: String,
    pub model: String,
    /// The names of the tools it used.
    pub tools: Vec<String>,
}

/// A file or a command that a tool was used on.
pub struct Target {
    pub file: String,
    pub command: String,
}

/// Every log in the store.
///
/// # Errors
/// On a SQLite failure.
pub fn logs(conn: &Connection) -> Result<Vec<Log>> {
    conn.prepare(&format!(
        "SELECT s.id, s.session_id, {WORK_OF}, p.slug, {AGENT} IS NULL \
           FROM sessions s JOIN projects p ON p.id = s.project_id ORDER BY s.id"
    ))?
    .query_map([], |row| {
        Ok(Log {
            row: row.get(0)?,
            file: row.get(1)?,
            session_id: row.get(2)?,
            project: row.get(3)?,
            own: row.get(4)?,
        })
    })?
    .collect()
}

/// The prompts and replies of one log, in order. What an agent writes in the
/// user's name is left out.
///
/// # Errors
/// On a SQLite failure.
pub fn messages(conn: &Connection, log: &Log) -> Result<Vec<Message>> {
    // `seq` is read so that SQLite takes the order from the index.
    let mut stmt = conn.prepare_cached(
        "SELECT seq, role = 'user', content_text, timestamp, COALESCE(model, ''), \
                tools_json \
           FROM messages \
          WHERE session_fk = ? AND role IN ('user', 'assistant') \
            AND (content_text <> '' OR tools_json <> '[]') \
          ORDER BY seq",
    )?;
    let mut rows = stmt.query([log.row])?;
    let mut messages = Vec::new();
    while let Some(row) = rows.next()? {
        let is_user: bool = row.get(1)?;
        let mut text: String = row.get(2)?;
        if is_user && log.own {
            if text.trim().is_empty() || is_injected_user_text(&text) {
                continue;
            }
            text = own_words(&text).to_owned();
        }
        let tools: String = row.get(5)?;
        messages.push(Message {
            is_prompt: is_user && log.own,
            text,
            timestamp: row.get(3)?,
            model: row.get(4)?,
            tools: serde_json::from_str(&tools).unwrap_or_default(),
        });
    }
    Ok(messages)
}

/// What the tools of one log were used on.
///
/// # Errors
/// On a SQLite failure.
pub fn targets(conn: &Connection, log: &Log) -> Result<Vec<Target>> {
    conn.prepare_cached(
        "SELECT DISTINCT COALESCE(file_path, ''), COALESCE(command, '') \
           FROM message_tool_mart \
          WHERE session_id = ? AND (file_path IS NOT NULL OR command IS NOT NULL)",
    )?
    .query_map([&log.file], |row| {
        Ok(Target {
            file: row.get(0)?,
            command: row.get(1)?,
        })
    })?
    .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Two sessions: in the first the user asks twice and a sub-agent helps.
    pub fn store() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified)
               VALUES (1, 'claude', '-srv-shop', 'shop', 0, 0);
             INSERT INTO sessions (id, project_id, session_id, agent_role, spawned_by_session_id)
               VALUES (1, 1, 's1', NULL, NULL), (2, 1, 'agent-1', 'sidechain', 's1'),
                      (3, 1, 's2', NULL, NULL);
             INSERT INTO message_tool_mart (message_id, project_id, session_id, tool_name, ts, day,
                                            file_path, command, call_index)
               VALUES (4, 1, 's1', 'Edit', '', '', '/srv/shop/tests/test_cart.py', NULL, 0),
                      (4, 1, 's1', 'Bash', '', '', NULL, 'docker build .', 0),
                      (10, 1, 'agent-1', 'Grep', '', '', '/srv/shop/main.tf', NULL, 0);",
        )
        .unwrap();
        let fixed = "The fixture was gone:\n```python\nimport pytest\nassert total == 3\n```";
        let said = [
            (1, "user", "", "why is the pytest run failing?", "[]"),
            (1, "assistant", "m1", "I will look.", r#"["Read"]"#),
            (1, "user", "", "", "[]"),
            (1, "assistant", "m1", "", r#"["Bash", "Edit"]"#),
            (1, "assistant", "m1", fixed, "[]"),
            (1, "user", "", "<task-notification>done", "[]"),
            (1, "user", "", "still broken", "[]"),
            (1, "assistant", "m2", "Now it passes.", "[]"),
            (2, "user", "", "Is there a kubernetes file?", "[]"),
            (2, "assistant", "m3", "There is none.", r#"["Grep"]"#),
            (3, "user", "", "go on", "[]"),
            (3, "assistant", "m1", "Done.", "[]"),
        ];
        for (seq, (log, role, model, text, tools)) in (0_i64..).zip(said) {
            conn.execute(
                "INSERT INTO messages (session_fk, seq, timestamp, role, model, content_text, \
                                       tools_json, raw_json) \
                 VALUES (?1, ?2, printf('2026-05-01T10:00:%02dZ', ?2), ?3, NULLIF(?4, ''), ?5, ?6, '{}')",
                rusqlite::params![log, seq, role, model, text, tools],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn a_log_is_read_without_what_no_person_typed() {
        let conn = store();
        let logs = logs(&conn).unwrap();
        let of: Vec<(&str, bool)> = logs.iter().map(|l| (&*l.session_id, l.own)).collect();
        assert_eq!(of, [("s1", true), ("s1", false), ("s2", true)]);

        let first = messages(&conn, &logs[0]).unwrap();
        let prompts: Vec<&str> = first
            .iter()
            .filter(|m| m.is_prompt)
            .map(|m| &*m.text)
            .collect();
        assert_eq!(prompts, ["why is the pytest run failing?", "still broken"]);
        assert_eq!(first.len(), 6);
        assert_eq!(first[2].tools, ["Bash", "Edit"]);
        assert!(first[2].text.is_empty());

        let helper = messages(&conn, &logs[1]).unwrap();
        assert!(helper.iter().all(|m| !m.is_prompt));
        assert_eq!(helper.len(), 2);

        let used = targets(&conn, &logs[0]).unwrap();
        let used: Vec<&str> = used.iter().map(|t| &*t.command).collect();
        assert_eq!(used.len(), 2);
        assert!(used.contains(&"docker build ."));
    }
}
