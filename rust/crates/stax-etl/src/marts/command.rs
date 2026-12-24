//! `command_day_mart`: how many prompts a project had each day.
//!
//! A "command" is what `project_mart.total_commands` counts, a real user turn.
//! They are counted off the messages, both by [`dims::totals`], since a prompt
//! can come before the window's events, set off many of them, or none.

use anyhow::Result;
use rusqlite::{Connection, params};

use super::{MartBuilder, dims, in_one_commit, max_event_id};

/// Prompts per `(day, project_id)`.
pub struct CommandMartBuilder;

impl MartBuilder for CommandMartBuilder {
    fn name(&self) -> &'static str {
        "command"
    }

    fn refresh(&self, conn: &Connection, since_event_id: i64) -> Result<i64> {
        let max_id = max_event_id(conn)?;
        if max_id <= since_event_id {
            return Ok(since_event_id);
        }
        let projects: Vec<i64> = conn
            .prepare("SELECT DISTINCT project_id FROM usage_events WHERE id > ? AND id <= ?")?
            .query_map([since_event_id, max_id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for project_id in projects {
            recount_days(conn, project_id)?;
        }
        Ok(max_id)
    }

    fn rebuild_from_scratch(&self, conn: &Connection) -> Result<()> {
        conn.execute("DELETE FROM command_day_mart", [])?;
        self.refresh(conn, 0)?;
        Ok(())
    }
}

/// The rows of one project again.
pub(crate) fn recount_days(conn: &Connection, project_id: i64) -> Result<()> {
    let days = dims::totals(conn, project_id)?.days;
    in_one_commit(conn, || {
        conn.prepare_cached("DELETE FROM command_day_mart WHERE project_id = ?")?
            .execute([project_id])?;
        let mut insert = conn.prepare_cached(
            "INSERT INTO command_day_mart (day, project_id, command_count) VALUES (?, ?, ?)",
        )?;
        for (day, count) in &days {
            insert.execute(params![day, project_id, count])?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::super::testdb;
    use super::*;

    #[test]
    fn command_day_counts_user_turns_not_events() {
        let c = testdb::conn();
        testdb::project(&c, 1, "p", "claude");
        testdb::session(&c, 1, 1, "s1");
        let user = |text: &str| {
            format!(r#"{{"type":"human","message":{{"role":"user","content":"{text}"}}}}"#)
        };
        testdb::message(
            &c,
            1,
            1,
            0,
            "2026-01-01T00:00:00Z",
            "user",
            "a",
            "[]",
            &user("a"),
        );
        testdb::message(
            &c,
            2,
            1,
            1,
            "2026-01-01T00:01:00Z",
            "user",
            "b",
            "[]",
            &user("b"),
        );
        // A tool_result turn is a user row but NOT a command.
        testdb::message(
            &c,
            3,
            1,
            2,
            "2026-01-01T00:02:00Z",
            "user",
            "r",
            "[]",
            r#"{"type":"human","message":{"role":"user","content":[{"type":"tool_result","content":"x"}]}}"#,
        );
        // An interruption is a user turn but NOT a command.
        testdb::message(
            &c,
            4,
            1,
            3,
            "2026-01-02T00:00:00Z",
            "user",
            "i",
            "[]",
            &user("[Request interrupted by user for tool use]"),
        );
        testdb::message(
            &c,
            5,
            1,
            4,
            "2026-01-02T00:01:00Z",
            "assistant",
            "ok",
            "[]",
            "{}",
        );
        testdb::event(
            &c,
            1,
            Some(5),
            1,
            "s1",
            "claude",
            "m",
            "2026-01-02",
            (1, 1, 0, 0),
            0.0,
        );
        CommandMartBuilder.refresh(&c, 0).unwrap();

        let mut stmt = c
            .prepare("SELECT day, command_count FROM command_day_mart ORDER BY day")
            .unwrap();
        let rows: Vec<(String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows, vec![("2026-01-01".to_string(), 2)]);
    }
}
