//! Gives stored projects the name Claude Code gives their folder.
//!
//! Earlier builds kept the dots, spaces and so on of a path in the names of some
//! agents' projects. A folder was two projects then, and the worktrees in
//! `.worktrees` weren't recognised.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use stax_adapters::pyval::slug_for_path;

use crate::marts::in_one_commit;

/// The agents whose projects are named after the folder in the log. The others
/// name projects themselves.
const BY_FOLDER: &str = "'antigravity', 'codex', 'cursor', 'droid', 'pi'";

/// What [`correct`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Corrected {
    pub renamed: usize,
    /// Projects that turned out to be another one. The summaries have to be
    /// counted from the first event then.
    pub joined: usize,
}

/// Do so. Before any log is read, which would start projects with the new names.
///
/// # Errors
/// Any SQLite error. The next call does what this one left.
pub(super) fn correct(conn: &Connection) -> Result<Corrected> {
    let stored: Vec<(i64, String, String)> = conn
        .prepare(&format!(
            "SELECT id, provider, slug FROM projects \
              WHERE provider IN ({BY_FOLDER}) AND slug GLOB '*[^-0-9A-Za-z]*'"
        ))?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut done = Corrected::default();
    for (id, provider, slug) in stored {
        let name = slug_for_path(&slug);
        let other: Option<i64> = conn
            .query_row(
                "SELECT id FROM projects WHERE provider = ? AND slug = ?",
                [&provider, &name],
                |row| row.get(0),
            )
            .optional()?;
        match other {
            None => {
                in_one_commit(conn, || rename(conn, id, &name))?;
                done.renamed += 1;
            }
            Some(other) if !share_a_session(conn, id, other)? => {
                in_one_commit(conn, || join(conn, id, other))?;
                done.joined += 1;
            }
            Some(_) => {}
        }
    }
    Ok(done)
}

fn rename(conn: &Connection, id: i64, name: &str) -> Result<()> {
    for (table, key) in [("projects", "id"), ("project_mart", "project_id")] {
        conn.execute(
            &format!(
                "UPDATE {table} SET slug = ?1, \
                        display_name = CASE display_name WHEN slug THEN ?1 ELSE display_name END \
                  WHERE {key} = ?2"
            ),
            params![name, id],
        )?;
    }
    Ok(())
}

fn share_a_session(conn: &Connection, one: i64, other: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sessions a \
                          JOIN sessions b ON b.project_id = ? AND b.session_id = a.session_id \
                         WHERE a.project_id = ?)",
        [other, one],
        |row| row.get(0),
    )?)
}

/// Give all that `from` has to `to`.
fn join(conn: &Connection, from: i64, to: i64) -> Result<()> {
    for table in [
        "sessions",
        "usage_events",
        "message_tool_mart",
        "agent_teams",
        "captured_events",
    ] {
        let sql = format!("UPDATE {table} SET project_id = ? WHERE project_id = ?");
        conn.execute(&sql, [to, from])?;
    }
    for table in [
        "daily_mart",
        "project_mart",
        "tool_mart",
        "command_day_mart",
    ] {
        let sql = format!("DELETE FROM {table} WHERE project_id = ?");
        conn.execute(&sql, [from])?;
    }
    conn.execute("DELETE FROM mart_watermark", [])?;
    conn.execute("DELETE FROM projects WHERE id = ?", [from])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::marts::watermark;
    use crate::normalize::NormalizeContext;
    use crate::pricing::PricingEngine;

    const NOW: &str = "2026-10-02T00:00:00Z";

    /// A store with a session of one request in each project.
    fn store(projects: &[(&str, &str)]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        for (nth, (provider, slug)) in projects.iter().enumerate() {
            let id = i64::try_from(nth).unwrap() + 1;
            conn.execute(
                "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
                 VALUES (?1, ?2, ?3, ?3, 0, 0)",
                params![id, provider, slug],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (id, project_id, session_id) VALUES (?1, ?1, 's' || ?1)",
                [id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages_unknown (id, session_fk, seq, timestamp, role, model, \
                     output_tokens, content_text, tools_json, raw_json) \
                 VALUES (?1, ?1, 0, '2026-10-01T08:00:00Z', 'assistant', 'gpt-5.4', 100, 'words', \
                         '[]', '{\"message\": {}}')",
                [id],
            )
            .unwrap();
        }
        let ctx = NormalizeContext::new(PricingEngine::embedded());
        crate::backfill::backfill(&conn, &ctx, false, NOW).unwrap();
        conn
    }

    fn lines(conn: &Connection, sql: &str) -> Vec<String> {
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |row| row.get(0)).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn a_project_gets_the_name_of_its_folder() {
        let conn = store(&[
            ("codex", "-srv-shop.example-.worktrees-new cart"),
            ("codex", "-srv-shop"),
            ("gemini", "shop.example"),
        ]);
        let done = correct(&conn).unwrap();
        assert_eq!((done.renamed, done.joined), (1, 0));
        let names = [
            "-srv-shop-example--worktrees-new-cart",
            "-srv-shop",
            "shop.example",
        ];
        for table in ["projects", "project_mart"] {
            for column in ["slug", "display_name"] {
                let sql = format!("SELECT {column} FROM {table} ORDER BY rowid");
                assert_eq!(lines(&conn, &sql), names, "{column} of {table}");
            }
        }
        assert_eq!(correct(&conn).unwrap(), Corrected::default(), "and once");
    }

    #[test]
    fn two_names_of_a_folder_become_one_project() {
        let conn = store(&[
            ("codex", "-srv-shop.example"),
            ("codex", "-srv-shop-example"),
            ("claude", "-srv-shop-example"),
        ]);
        let done = correct(&conn).unwrap();
        assert_eq!((done.renamed, done.joined), (0, 1));
        watermark::refresh_all_marts(&conn, NOW).unwrap();
        for sql in [
            "SELECT id || ' ' || slug || ' ' || (SELECT COUNT(*) FROM sessions WHERE project_id = p.id) \
               FROM projects p ORDER BY id",
            "SELECT project_id || ' ' || slug || ' ' || total_sessions FROM project_mart ORDER BY 1",
        ] {
            assert_eq!(
                lines(&conn, sql),
                ["2 -srv-shop-example 2", "3 -srv-shop-example 1"],
                "{sql}"
            );
        }
        for table in ["daily_mart", "session_mart", "usage_events"] {
            let sql = format!("SELECT DISTINCT CAST(project_id AS TEXT) FROM {table} ORDER BY 1");
            assert_eq!(lines(&conn, &sql), ["2", "3"], "{table}");
        }
        assert!(!watermark::recount_if_off(&conn).unwrap());
    }

    /// Joined, one of the two would be lost.
    #[test]
    fn a_session_in_both_keeps_them_apart() {
        let conn = store(&[
            ("codex", "-srv-shop.example"),
            ("codex", "-srv-shop-example"),
        ]);
        conn.execute("UPDATE sessions SET session_id = 'same'", [])
            .unwrap();
        assert_eq!(correct(&conn).unwrap(), Corrected::default());
        assert_eq!(lines(&conn, "SELECT session_id FROM sessions").len(), 2);
    }
}
