//! Takes out what earlier builds stored of a Codex session, as its log is read.
//!
//! They stored a message for each line of a reply. The reader gives one for each
//! request now, and keeps it under another byte of the log, so both would be
//! counted. A session whose log is gone keeps the messages it has: the statistics
//! still know how to read them.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde::de::IgnoredAny;
use stax_adapters::base::SessionRef;
use stax_adapters::codex;

use super::writer;

/// Make room for `session`, whose log is read from its beginning. This belongs in
/// the commit that stores what is read.
///
/// The sums it was part of are off until
/// [`recount_if_off`](crate::marts::watermark::recount_if_off).
///
/// # Errors
/// Any SQLite error.
pub(super) fn take_out(conn: &Connection, session: &SessionRef) -> Result<()> {
    if session.provider != codex::NAME {
        return Ok(());
    }
    let stored: Vec<i64> = conn
        .prepare_cached(
            "SELECT s.id FROM projects p JOIN sessions s ON s.project_id = p.id \
              WHERE p.provider = ? AND s.session_id = ?",
        )?
        .query_map([codex::NAME, &session.session_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in stored {
        if is_old(conn, id)? {
            remove(conn, id)?;
        }
    }
    Ok(())
}

/// Whether the messages of a session are lines of Codex's log. Now they have the
/// form of Claude Code's, with a `message`.
fn is_old(conn: &Connection, session_fk: i64) -> Result<bool> {
    #[derive(Deserialize)]
    struct Line {
        message: Option<IgnoredAny>,
    }
    let first: Option<String> = conn
        .prepare_cached(
            "SELECT raw_json, seq FROM messages WHERE session_fk = ? ORDER BY seq LIMIT 1",
        )?
        .query_row([session_fk], |row| row.get(0))
        .optional()?;
    let line = first.and_then(|line| serde_json::from_str::<Line>(&line).ok());
    Ok(line.is_some_and(|line| line.message.is_none()))
}

/// Its row goes too. It may turn out to be a sub-agent's, and is made again.
fn remove(conn: &Connection, session_fk: i64) -> Result<()> {
    for table in writer::list_partitions(conn)? {
        for (counted_in, key) in [
            ("usage_events", "source_message_fk"),
            ("message_tool_mart", "message_id"),
        ] {
            conn.execute(
                &format!(
                    "DELETE FROM {counted_in} \
                      WHERE {key} IN (SELECT id FROM {table} WHERE session_fk = ?)"
                ),
                [session_fk],
            )?;
        }
        let sql = format!("DELETE FROM {table} WHERE session_fk = ?");
        conn.execute(&sql, [session_fk])?;
    }
    conn.execute(
        "DELETE FROM discovery_embeddings \
          WHERE session_id = (SELECT session_id FROM sessions WHERE id = ?)",
        [session_fk],
    )?;
    conn.execute("DELETE FROM sessions WHERE id = ?", params![session_fk])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use serde_json::json;
    use stax_adapters::base::SourceAdapter;
    use stax_adapters::codex::CodexAdapter;

    use super::*;
    use crate::ingest::{FixedClock, ingest_changed, search_index};
    use crate::marts::watermark;
    use crate::normalize::NormalizeContext;
    use crate::pricing::PricingEngine;

    const NOW: &str = "2026-10-02T00:00:00Z";

    /// A log of one request by `id`, which says `text` and runs `ls`. With a
    /// `parent` it is a sub-agent's.
    fn log(dir: &Path, id: &str, parent: Option<&str>, text: &str) -> PathBuf {
        let mut about = json!({"id": id, "cwd": "/srv/shop"});
        if let Some(parent) = parent {
            about["parent_thread_id"] = parent.into();
            about["agent_path"] = "/root/check".into();
        }
        let given = json!({"cmd": "ls"}).to_string();
        let lines = [
            json!({"type": "session_meta", "payload": about}),
            json!({"type": "turn_context", "payload": {"model": "gpt-5.4"}}),
            json!({"type": "response_item", "payload": {"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": text}]}}),
            json!({"type": "response_item", "payload": {"type": "function_call",
                "name": "exec_command", "arguments": given, "call_id": "c1"}}),
            json!({"type": "token_usage_record", "payload": {
                "usage": {"input_tokens": 1_000, "output_tokens": 100}}}),
        ];
        let lines = lines.map(|mut line| {
            line["timestamp"] = "2026-10-01T08:00:00Z".into();
            format!("{line}\n")
        });
        let file = dir.join(format!("rollout-{id}.jsonl"));
        std::fs::write(&file, lines.concat()).unwrap();
        file
    }

    /// The session `id` as an earlier build stored it: a message for the text and
    /// one for the call.
    fn stored(conn: &Connection, fk: i64, id: &str) {
        conn.execute(
            "INSERT INTO sessions (id, project_id, session_id, message_count) VALUES (?, 1, ?, 2)",
            params![fk, id],
        )
        .unwrap();
        for (nth, (text, tools, tokens)) in [("old words", "[]", 900), ("", r#"["Bash"]"#, 0)]
            .into_iter()
            .enumerate()
        {
            let at = fk * 10 + i64::try_from(nth).unwrap();
            conn.execute(
                "INSERT INTO messages_unknown (id, session_fk, seq, timestamp, role, model, \
                     input_tokens, content_text, tools_json, raw_json) \
                 VALUES (?1, ?2, ?1, '2026-10-01T08:00:00Z', 'assistant', 'gpt-5.4', ?3, ?4, ?5, \
                         '{\"type\": \"response_item\", \"payload\": {\"type\": \"message\"}}')",
                params![at, fk, tokens, text, tools],
            )
            .unwrap();
        }
    }

    fn texts(conn: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |row| row.get(0)).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn a_session_is_replaced_by_what_its_log_says() {
        let dir = std::env::temp_dir().join(format!("stax-old-codex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        log(&dir, "one", None, "new words");
        log(&dir, "sub", Some("one"), "words of a sub-agent");
        let index = dir.join("search_index.db");
        let _ = std::fs::remove_file(&index);

        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
             VALUES (1, 'codex', '-srv-shop', 'shop', 0, 0)",
        )
        .unwrap();
        // Of the last one the log is gone.
        for (fk, id) in [(1, "one"), (2, "sub"), (3, "gone")] {
            stored(&conn, fk, id);
        }
        conn.execute_batch("UPDATE _messages_id_seq SET next_id = 40")
            .unwrap();
        let ctx = NormalizeContext::new(PricingEngine::embedded());
        crate::backfill::backfill(&conn, &ctx, false, NOW).unwrap();
        search_index::refresh(&conn, &index).unwrap();
        let indexed = Connection::open(&index).unwrap();
        // An earlier build doesn't write this.
        let note = "DELETE FROM index_metadata WHERE project = '.codex-sessions'";
        assert_eq!(indexed.execute(note, []).unwrap(), 1);
        assert_eq!(texts(&conn, "SELECT session_id FROM session_mart").len(), 3);

        let adapters: Vec<Box<dyn SourceAdapter>> =
            vec![Box::new(CodexAdapter::with_sessions_root(&dir))];
        let clock = FixedClock::new(0.0, NOW);
        let read = || ingest_changed(&conn, &adapters, &ctx, &clock, &mut |_, _| {}).unwrap();
        assert_eq!(read().files_processed, 2);
        assert!(watermark::recount_if_off(&conn).unwrap());

        let messages = "SELECT s.session_id || ': ' || content_text || ' ' || tools_json \
                          FROM messages m JOIN sessions s ON s.id = m.session_fk ORDER BY 1";
        assert_eq!(
            texts(&conn, messages),
            [
                "gone:  [\"Bash\"]",
                "gone: old words []",
                "one: new words [\"Bash\"]",
                "sub: check []",
                "sub: words of a sub-agent [\"Bash\"]",
            ]
        );
        let sums = "SELECT session_id || ' ' || message_count || ' ' || input_tokens \
                      FROM session_mart ORDER BY 1";
        assert_eq!(texts(&conn, sums), ["gone 1 900", "one 2 2000"]);
        assert_eq!(
            texts(&conn, "SELECT session_id FROM message_tool_mart ORDER BY 1"),
            ["one", "one"]
        );

        search_index::refresh(&conn, &index).unwrap();
        let found = "SELECT session_id || ': ' || content FROM messages ORDER BY 1";
        assert_eq!(
            texts(&indexed, found),
            [
                "gone: old words",
                "one: check",
                "one: new words",
                "one: words of a sub-agent",
            ]
        );

        assert_eq!(read().files_processed, 0, "and once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_session_in_the_new_form_stays_when_its_log_is_read_again() {
        let dir = std::env::temp_dir().join(format!("stax-new-codex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        log(&dir, "one", None, "new words");
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        let ctx = NormalizeContext::new(PricingEngine::embedded());
        let adapters: Vec<Box<dyn SourceAdapter>> =
            vec![Box::new(CodexAdapter::with_sessions_root(&dir))];
        let clock = FixedClock::new(0.0, NOW);
        let read = || ingest_changed(&conn, &adapters, &ctx, &clock, &mut |_, _| {}).unwrap();
        read();
        let before = texts(
            &conn,
            "SELECT id FROM (SELECT CAST(id AS TEXT) AS id FROM messages)",
        );
        conn.execute_batch("DELETE FROM ingest_log").unwrap();
        read();
        let after = texts(
            &conn,
            "SELECT id FROM (SELECT CAST(id AS TEXT) AS id FROM messages)",
        );
        assert_eq!((before.len(), &before), (1, &after));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
