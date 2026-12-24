//! Files the sub-agents that earlier builds stored as sessions of their own
//! under the sessions that started them. The writer does so as it reads a log,
//! which it does once.

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Deserialize;
use stax_core::subagent::ROLE;

use super::writer::find_or_add_session;
use crate::marts::in_one_commit;

struct Stray {
    id: i64,
    project_id: i64,
    session_id: String,
}

/// Returns how many there were. What is summed from their events follows with
/// [`recount_if_off`](crate::marts::watermark::recount_if_off).
///
/// # Errors
/// Any SQLite error. The next call does what this one left.
pub fn adopt(conn: &Connection) -> Result<usize> {
    let strays: Vec<Stray> = conn
        .prepare(
            "SELECT s.id, s.project_id, s.session_id \
               FROM projects p JOIN sessions s ON s.project_id = p.id \
              WHERE p.provider = 'claude' AND s.agent_role IS NULL \
                AND s.session_id GLOB 'agent-*'",
        )?
        .query_map([], |row| {
            Ok(Stray {
                id: row.get(0)?,
                project_id: row.get(1)?,
                session_id: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut adopted = 0;
    for stray in strays {
        let Some(parent) = started_by(conn, &stray)? else {
            continue;
        };
        in_one_commit(conn, || {
            find_or_add_session(conn, stray.project_id, &parent, None)?;
            conn.execute(
                "UPDATE sessions SET agent_role = ?, spawned_by_session_id = ? WHERE id = ?",
                params![ROLE, parent, stray.id],
            )?;
            conn.execute(
                "UPDATE usage_events SET session_id = ?1, agent = ?2 \
                  WHERE session_id = ?2 AND project_id = ?3",
                params![parent, stray.session_id, stray.project_id],
            )?;
            conn.execute(
                "UPDATE message_tool_mart SET session_id = ?1 \
                  WHERE session_id = ?2 AND project_id = ?3",
                params![parent, stray.session_id, stray.project_id],
            )?;
            Ok(())
        })?;
        adopted += 1;
    }
    Ok(adopted)
}

/// The session that the first line of a sub-agent's log names.
fn started_by(conn: &Connection, stray: &Stray) -> Result<Option<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Line {
        #[serde(default)]
        is_sidechain: bool,
        session_id: Option<String>,
    }
    let mut first = conn.prepare_cached(
        "SELECT raw_json, seq FROM messages WHERE session_fk = ? ORDER BY seq LIMIT 1",
    )?;
    let line = first.query([stray.id])?.next()?.map(|row| row.get(0));
    let line: Option<String> = line.transpose()?;
    Ok(line
        .and_then(|line| serde_json::from_str::<Line>(&line).ok())
        .filter(|line| line.is_sidechain)
        .and_then(|line| line.session_id)
        .filter(|parent| !parent.is_empty() && *parent != stray.session_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::marts::{testdb, watermark};

    #[test]
    fn the_work_of_a_stray_sub_agent_goes_to_its_session() {
        let c = testdb::conn();
        testdb::project(&c, 1, "-app", "claude");
        for (id, name) in [(1, "one"), (2, "agent-a"), (3, "agent-b")] {
            testdb::session(&c, id, 1, name);
        }
        for (id, session, names, side) in [
            (1, 1, "one", false),
            (2, 1, "one", false),
            (3, 2, "one", true),
            // A session that only sounds like one.
            (4, 3, "agent-b", false),
        ] {
            let line = format!(r#"{{"sessionId":"{names}","isSidechain":{side}}}"#);
            let ts = "2026-01-01T00:00:00Z";
            testdb::message(&c, id, session, id, ts, "assistant", "", "[]", &line);
        }
        for (id, session) in [(1, "one"), (2, "one"), (3, "agent-a"), (4, "agent-b")] {
            testdb::event(
                &c,
                id,
                Some(id),
                1,
                session,
                "claude",
                "opus",
                "2026-01-01",
                (1, 1, 0, 0),
                1.0,
            );
        }
        watermark::refresh_all_marts(&c, "now").unwrap();

        assert_eq!(adopt(&c).unwrap(), 1);
        assert_eq!(adopt(&c).unwrap(), 0, "and once");
        assert!(watermark::recount_if_off(&c).unwrap());
        assert!(!watermark::recount_if_off(&c).unwrap());

        let sums: Vec<(String, i64, f64)> = c
            .prepare("SELECT session_id, message_count, cost_usd FROM session_mart ORDER BY 1")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(sums, [("agent-b".into(), 1, 1.0), ("one".into(), 3, 3.0)]);
        let row: (String, String, String) = c
            .query_row(
                "SELECT s.agent_role, s.spawned_by_session_id, e.agent \
                   FROM sessions s, usage_events e WHERE s.id = 2 AND e.id = 3",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, ("sidechain".into(), "one".into(), "agent-a".into()));
    }
}
