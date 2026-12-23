//! The sub-agents of a session.
//!
//! Claude Code writes what a sub-agent does to a file of its own. The store has
//! it as a row of `sessions` with [`ROLE`] and the session that started it, so
//! its lines stay together. Everything else takes it for work of that session:
//! costs, statistics, search. Lists of sessions leave the row out.
//!
//! A teammate in an agent team is no sub-agent: it is a session with a log, a
//! cost and a place in the lists of its own (`sessions.team_id`).

/// `sessions.agent_role` of a sub-agent.
pub const ROLE: &str = "sidechain";

/// SQL: the row `s` of `sessions` is one to list: no sub-agent's, and something
/// was said. A log is also written when an agent is opened and closed again.
pub const LISTED: &str =
    "s.agent_role IS NOT 'sidechain' AND (s.last_ts IS NOT NULL OR s.message_count > 0)";

/// SQL: the id of the session whose work a row of `sessions` is.
pub const WORK_OF: &str =
    "CASE agent_role WHEN 'sidechain' THEN spawned_by_session_id ELSE session_id END";

/// SQL: the id of the sub-agent a row of `sessions` is, else NULL.
pub const AGENT: &str = "CASE agent_role WHEN 'sidechain' THEN session_id END";

#[cfg(test)]
mod tests {
    use super::{AGENT, LISTED, ROLE, WORK_OF};

    #[test]
    fn a_sub_agent_is_work_of_the_session_that_started_it() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (session_id TEXT, agent_role TEXT, spawned_by_session_id TEXT,
                                    last_ts TEXT, message_count INTEGER);
             INSERT INTO sessions VALUES
               ('main', NULL, NULL, '2026-12-01', 2), ('mate', 'subagent', 'main', NULL, 2),
               ('opened', NULL, NULL, NULL, 0);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES ('helper', ?, 'main', '2026-12-01', 2)",
            [ROLE],
        )
        .unwrap();
        let mut rows = conn
            .prepare(&format!(
                "SELECT {LISTED}, {WORK_OF}, {AGENT} FROM sessions s"
            ))
            .unwrap();
        let rows: Vec<(bool, String, Option<String>)> = rows
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (true, "main".to_owned(), None),
                (true, "mate".to_owned(), None),
                (false, "opened".to_owned(), None),
                (false, "main".to_owned(), Some("helper".to_owned())),
            ]
        );
    }
}
