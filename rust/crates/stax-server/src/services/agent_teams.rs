//! The agents a session worked with: its teammates in an agent team and the
//! sub-agents it started.
//!
//! A teammate is a session of its own, tied to its team by `sessions.team_id`.
//! What a sub-agent did is a row of `sessions` that counts as work of the
//! session that started it (see [`stax_core::subagent`]). Where no log of a
//! sub-agent is stored, the call that started it is all there is to show.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Params};
use serde::Serialize;
use serde_json::{Map, Value};
use stax_core::subagent::WORK_OF;
use stax_etl::stats::aggregator::round_py;

use crate::pyops::{char_prefix, sql_value};
use crate::services::titles::session_title;

/// How much of the first prompt stands for its session, in characters.
const TITLE_CHARS: usize = 150;
/// How much of what an agent was told is shown, in characters.
const PROMPT_CHARS: usize = 4_000;

/// A session that worked with other agents.
#[derive(Debug, Clone, Serialize)]
pub struct TeamSummary {
    /// The session, or the team's name when its leader isn't known.
    pub session_id: String,
    pub project_slug: String,
    pub project_display_name: String,
    /// The team the session led; several with commas between. `None` when it
    /// only started sub-agents.
    pub team_name: Option<String>,
    /// How the session began.
    pub title: Option<String>,
    pub first_ts: Option<String>,
    pub last_ts: Option<String>,
    pub agent_count: i64,
    pub sub_agent_message_count: i64,
    pub lead_message_count: i64,
    pub description: Option<String>,
}

/// One agent of a [`TeamGraph`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct AgentSummary {
    /// The id of the call that started it when no log of it is stored.
    pub session_id: String,
    pub agent_id: Option<String>,
    pub agent_name: String,
    /// The kind of sub-agent that was asked for, such as `Explore`.
    pub agent_type: Option<String>,
    pub is_lead: bool,
    pub parent_session_id: Option<String>,
    /// 0 when no log of it is stored.
    pub message_count: i64,
    pub first_ts: Option<String>,
    pub last_ts: Option<String>,
    /// How its session began.
    pub first_user_prompt: Option<String>,
    /// The model that gave most of its replies.
    pub model: Option<String>,
    /// What its own replies cost, without those of the agents it started.
    pub cost_usd: f64,
    /// What it was told to do.
    pub spawn_prompt: Option<String>,
    /// `lead`, `teammate` or `subagent`.
    pub agent_role: &'static str,
}

/// A session and every agent it worked with, in the order they started. The
/// sub-agents of a teammate follow it.
#[derive(Debug, Clone, Serialize)]
pub struct TeamGraph {
    pub session_id: String,
    pub team_name: Option<String>,
    pub description: Option<String>,
    pub project_slug: String,
    pub project_display_name: String,
    pub lead: AgentSummary,
    pub agents: Vec<AgentSummary>,
}

/// The session that leads a team, or the team's name when it isn't known.
const LEAD: &str = "COALESCE(NULLIF(lead_session_id, ''), team_id)";

/// The calls that start a sub-agent.
const STARTS_AGENT: &str = "tool_name IN ('Task', 'Agent')";

/// The teams a session led, as one: `project_id`, `lead`, `names`, `description`.
fn teams_by_lead() -> String {
    format!(
        "SELECT project_id, {LEAD} AS lead, GROUP_CONCAT(team_id, ', ') AS names, \
         CASE COUNT(*) WHEN 1 THEN MAX(description) END AS description \
         FROM agent_teams GROUP BY 1, 2"
    )
}

// ── the list ─────────────────────────────────────────────────────────────────

/// The sessions that worked with other agents, the latest first.
///
/// What the sub-agents of a teammate did counts for the team. The calls that
/// start sub-agents count only in a session without any agent's log.
///
/// # Errors
/// On a SQLite failure.
pub fn list_team_sessions(
    conn: &Connection,
    limit: i64,
    project_slug: Option<&str>,
) -> rusqlite::Result<Vec<TeamSummary>> {
    let mut stmt = conn.prepare(&format!(
        "WITH chosen AS (
             SELECT id FROM projects WHERE ?1 IS NULL OR slug = ?1
         ), teams AS (
             SELECT team_id, project_id, {LEAD} AS lead FROM agent_teams
         ), logged AS (
             SELECT t.project_id, t.lead, s.message_count, s.first_ts, s.last_ts
             FROM teams t JOIN sessions s ON s.team_id = t.team_id
             WHERE s.session_id != t.lead
             UNION ALL
             SELECT s.project_id, COALESCE(t.lead, s.spawned_by_session_id),
                    s.message_count, s.first_ts, s.last_ts
             FROM sessions s
             LEFT JOIN sessions starter ON starter.project_id = s.project_id
                                       AND starter.session_id = s.spawned_by_session_id
             LEFT JOIN teams t ON t.team_id = starter.team_id
             WHERE s.agent_role = 'sidechain'
         ), agents AS (
             SELECT project_id, lead, COUNT(*) AS agents, SUM(message_count) AS messages,
                    MIN(first_ts) AS first_ts, MAX(last_ts) AS last_ts
             FROM logged WHERE project_id IN chosen GROUP BY project_id, lead
             UNION ALL
             SELECT project_id, session_id, COUNT(*), 0, NULL, NULL
             FROM message_tool_mart c
             WHERE {STARTS_AGENT} AND project_id IN chosen
               AND (project_id, session_id) NOT IN (SELECT project_id, lead FROM logged)
               AND NOT EXISTS (SELECT 1 FROM sessions s
                               WHERE s.project_id = c.project_id
                                 AND s.session_id = c.session_id
                                 AND s.agent_role = 'subagent')
             GROUP BY project_id, session_id
         )
         SELECT a.lead, p.slug, p.display_name, t.names, s.id,
                MIN(COALESCE(s.first_ts, a.first_ts), COALESCE(a.first_ts, s.first_ts)),
                MAX(COALESCE(s.last_ts, a.last_ts), COALESCE(a.last_ts, s.last_ts)) AS last_ts,
                a.agents, a.messages, COALESCE(s.message_count, 0), t.description
         FROM agents a
         JOIN projects p ON p.id = a.project_id
         LEFT JOIN sessions s ON s.project_id = a.project_id AND s.session_id = a.lead
         LEFT JOIN ({}) t ON t.project_id = a.project_id AND t.lead = a.lead
         ORDER BY last_ts DESC, a.lead
         LIMIT ?2",
        teams_by_lead()
    ))?;
    let project = project_slug.filter(|slug| !slug.is_empty());
    let rows = stmt.query_map(rusqlite::params![project, limit], |row| {
        let lead: Option<i64> = row.get(4)?;
        let title = lead.map(|lead| session_title(conn, lead)).transpose()?;
        Ok(TeamSummary {
            session_id: row.get(0)?,
            project_slug: row.get(1)?,
            project_display_name: row.get(2)?,
            team_name: row.get(3)?,
            title: title.flatten().map(|text| char_prefix(&text, TITLE_CHARS)),
            first_ts: row.get(5)?,
            last_ts: row.get(6)?,
            agent_count: row.get(7)?,
            sub_agent_message_count: row.get(8)?,
            lead_message_count: row.get(9)?,
            description: row.get(10)?,
        })
    })?;
    rows.collect()
}

// ── one session's agents ─────────────────────────────────────────────────────

/// The agents of the session `session_id`, or of the one it worked for.
///
/// `None` when there is neither a session nor a team by that id.
///
/// # Errors
/// On a SQLite failure.
pub fn build_team_graph(
    conn: &Connection,
    session_id: &str,
) -> rusqlite::Result<Option<TeamGraph>> {
    let Some((project, lead_id)) = lead_of(conn, session_id)? else {
        return Ok(None);
    };
    let (project_slug, project_display_name) = conn.query_row(
        "SELECT slug, display_name FROM projects WHERE id = ?",
        [project],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let team = format!(
        "SELECT names, description FROM ({}) WHERE project_id = ? AND lead = ?",
        teams_by_lead()
    );
    let team: Option<(String, Option<String>)> = conn
        .query_row(&team, (project, &lead_id), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let (team_name, description) = team.unzip();

    let lead = AgentSummary {
        session_id: lead_id.clone(),
        agent_name: "main".to_owned(),
        is_lead: true,
        agent_role: "lead",
        ..AgentSummary::default()
    };
    let stored = "project_id = ? AND session_id = ?";
    let mut group = match rows(conn, stored, (project, &lead_id))?.pop() {
        Some(row) => with_sub_agents(conn, &row, lead)?,
        // Its log isn't stored, those of its team are.
        None => vec![lead],
    };
    let lead = group.remove(0);

    let mut groups: Vec<Vec<AgentSummary>> = group.into_iter().map(|agent| vec![agent]).collect();
    let teammates = format!(
        "session_id != ?2 AND team_id IN \
         (SELECT team_id FROM agent_teams WHERE project_id = ?1 AND {LEAD} = ?2)"
    );
    for row in rows(conn, &teammates, (project, &lead_id))? {
        let agent_id = agent_id(conn, &row)?;
        let started_by = row.spawned_by.clone().filter(|id| !id.is_empty());
        let mate = AgentSummary {
            agent_name: agent_id.clone().unwrap_or_else(|| row.session_id.clone()),
            agent_id,
            parent_session_id: started_by.or_else(|| Some(lead_id.clone())),
            spawn_prompt: row.spawn_prompt.clone(),
            agent_role: "teammate",
            ..AgentSummary::default()
        };
        groups.push(with_sub_agents(conn, &row, mate)?);
    }
    groups.sort_by(|a, b| a[0].first_ts.cmp(&b[0].first_ts));
    let mut agents = groups.concat();
    if agents.is_empty() {
        let calls = calls(conn, project, &lead_id)?;
        agents = calls.into_iter().map(|call| call.agent(&lead_id)).collect();
    }
    Ok(Some(TeamGraph {
        session_id: lead_id,
        team_name,
        description: description.flatten(),
        project_slug,
        project_display_name,
        lead,
        agents,
    }))
}

/// The project and id of the session that `session_id` worked for: itself, the
/// one that started it or the leader of its team.
fn lead_of(conn: &Connection, session_id: &str) -> rusqlite::Result<Option<(i64, String)>> {
    conn.query_row(
        &format!(
            "SELECT COALESCE(t.project_id, s.project_id), COALESCE({LEAD}, s.session_id)
             FROM (SELECT project_id, {WORK_OF} AS session_id
                   FROM sessions WHERE session_id = ?1) s
             LEFT JOIN (SELECT project_id, session_id, team_id AS team FROM sessions) own
                    ON own.project_id = s.project_id AND own.session_id = s.session_id
             LEFT JOIN agent_teams t ON t.team_id = own.team
             UNION ALL
             SELECT project_id, {LEAD} FROM agent_teams WHERE {LEAD} = ?1
             LIMIT 1"
        ),
        [session_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

/// A row of `sessions`.
struct Row {
    id: i64,
    project_id: i64,
    session_id: String,
    first_ts: Option<String>,
    last_ts: Option<String>,
    message_count: i64,
    spawn_prompt: Option<String>,
    spawned_by: Option<String>,
}

/// The rows of `sessions` that `which` holds for, the first started first.
fn rows(conn: &Connection, which: &str, params: impl Params) -> rusqlite::Result<Vec<Row>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, project_id, session_id, first_ts, last_ts, message_count, spawn_prompt, \
                spawned_by_session_id \
         FROM sessions WHERE {which} ORDER BY first_ts, session_id"
    ))?;
    let rows = stmt.query_map(params, |row| {
        Ok(Row {
            id: row.get(0)?,
            project_id: row.get(1)?,
            session_id: row.get(2)?,
            first_ts: row.get(3)?,
            last_ts: row.get(4)?,
            message_count: row.get(5)?,
            spawn_prompt: row.get(6)?,
            spawned_by: row.get(7)?,
        })
    })?;
    rows.collect()
}

/// The session `row` as `agent`, followed by the sub-agents it started.
fn with_sub_agents(
    conn: &Connection,
    row: &Row,
    agent: AgentSummary,
) -> rusqlite::Result<Vec<AgentSummary>> {
    let mut spent = spending(conn, row)?;
    let mut calls = calls(conn, row.project_id, &row.session_id)?;
    let mut group = vec![agent.with_log(row, spent.remove(&None))];
    group[0].first_user_prompt =
        session_title(conn, row.id)?.map(|text| char_prefix(&text, PROMPT_CHARS));
    let started = "project_id = ? AND spawned_by_session_id = ? AND agent_role = 'sidechain'";
    for sub in rows(conn, started, (row.project_id, &row.session_id))? {
        let told = first_text(conn, sub.id)?.unwrap_or_default();
        // The same words can start several: each takes the first call left.
        let call = calls.iter().position(|call| call.prompt == told.trim());
        let call = call.map(|at| calls.remove(at));
        let id = sub.session_id.strip_prefix("agent-");
        let id = id.unwrap_or(&sub.session_id).to_owned();
        let (name, kind) = call.map_or((None, None), |call| (call.name, call.kind));
        let agent = AgentSummary {
            agent_name: name.unwrap_or_else(|| id.clone()),
            agent_id: Some(id),
            agent_type: kind,
            parent_session_id: Some(row.session_id.clone()),
            spawn_prompt: Some(told).filter(|text| !text.is_empty()),
            agent_role: "subagent",
            ..AgentSummary::default()
        };
        group.push(agent.with_log(&sub, spent.remove(&Some(sub.session_id.clone()))));
    }
    Ok(group)
}

/// What an agent's replies cost, and the model that gave most of them.
type Spent = (f64, Option<String>);

/// What the session `row` spent, by the sub-agent that did, `None` for itself.
fn spending(conn: &Connection, row: &Row) -> rusqlite::Result<HashMap<Option<String>, Spent>> {
    let mut stmt = conn.prepare_cached(
        "SELECT agent, NULLIF(NULLIF(model, ''), '<synthetic>'), TOTAL(cost_usd) \
         FROM usage_events WHERE session_id = ? AND +project_id = ? \
         GROUP BY 1, 2 ORDER BY SUM(calls)",
    )?;
    let mut rows = stmt.query((&row.session_id, row.project_id))?;
    let mut spent: HashMap<Option<String>, Spent> = HashMap::new();
    while let Some(row) = rows.next()? {
        let of = spent.entry(row.get(0)?).or_default();
        of.0 += row.get::<_, f64>(2)?;
        of.1 = row.get::<_, Option<String>>(1)?.or(of.1.take());
    }
    Ok(spent)
}

impl AgentSummary {
    /// The agent whose log `row` is.
    fn with_log(self, row: &Row, spent: Option<Spent>) -> Self {
        let (cost, model) = spent.unwrap_or_default();
        Self {
            session_id: row.session_id.clone(),
            message_count: row.message_count,
            first_ts: row.first_ts.clone(),
            last_ts: row.last_ts.clone(),
            model,
            cost_usd: round_py(cost, 4),
            spawn_prompt: self
                .spawn_prompt
                .map(|text| char_prefix(&text, PROMPT_CHARS)),
            ..self
        }
    }
}

/// A call that started a sub-agent.
struct Call {
    id: String,
    time: String,
    prompt: String,
    name: Option<String>,
    kind: Option<String>,
}

impl Call {
    /// The sub-agent it started, of which no log is stored.
    fn agent(self, session_id: &str) -> AgentSummary {
        AgentSummary {
            agent_name: self.name.unwrap_or_else(|| "sub-agent".to_owned()),
            session_id: self.id,
            agent_type: self.kind,
            parent_session_id: Some(session_id.to_owned()),
            first_ts: Some(self.time),
            spawn_prompt: Some(char_prefix(&self.prompt, PROMPT_CHARS)),
            agent_role: "subagent",
            ..AgentSummary::default()
        }
    }
}

/// The calls of a session, and of its sub-agents, that started a sub-agent.
fn calls(conn: &Connection, project_id: i64, session_id: &str) -> rusqlite::Result<Vec<Call>> {
    let messages: Vec<i64> = conn
        .prepare_cached(&format!(
            "SELECT DISTINCT message_id FROM message_tool_mart \
             WHERE session_id = ? AND +project_id = ? AND +{STARTS_AGENT} ORDER BY message_id"
        ))?
        .query_map((session_id, project_id), |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut message =
        conn.prepare_cached("SELECT timestamp, raw_json FROM messages WHERE id = ?")?;
    let mut calls = Vec::new();
    for id in messages {
        let line: Option<(String, String)> = message
            .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        let Some((time, line)) = line else { continue };
        let line: Value = serde_json::from_str(&line).unwrap_or_default();
        let blocks = line["message"]["content"].as_array();
        for block in blocks.into_iter().flatten() {
            if !matches!(block["name"].as_str(), Some("Task" | "Agent")) {
                continue;
            }
            let word = |key: &str| {
                let text = block["input"][key].as_str().map(str::trim);
                text.filter(|text| !text.is_empty()).map(str::to_owned)
            };
            calls.push(Call {
                id: block["id"].as_str().unwrap_or_default().to_owned(),
                time: time.clone(),
                prompt: word("prompt").unwrap_or_default(),
                name: word("description").or_else(|| word("name")),
                kind: word("subagent_type"),
            });
        }
    }
    Ok(calls)
}

/// The first text in the user's name: what started a sub-agent.
fn first_text(conn: &Connection, session_fk: i64) -> rusqlite::Result<Option<String>> {
    // `seq` is read so that SQLite can stop at the first row.
    conn.prepare_cached(
        "SELECT seq, content_text FROM messages \
         WHERE session_fk = ? AND role = 'user' AND content_text != '' ORDER BY seq LIMIT 1",
    )?
    .query_row([session_fk], |row| row.get(1))
    .optional()
}

/// The name a teammate has in its team: `docs` for `docs@release`.
fn agent_id(conn: &Connection, row: &Row) -> rusqlite::Result<Option<String>> {
    let line: Option<String> = conn
        .prepare_cached(
            "SELECT seq, raw_json FROM messages WHERE session_fk = ? ORDER BY seq LIMIT 1",
        )?
        .query_row([row.id], |row| row.get(1))
        .optional()?;
    let line: Value = serde_json::from_str(&line.unwrap_or_default()).unwrap_or_default();
    let id = line["agentId"].as_str().filter(|id| !id.is_empty());
    Ok(id
        .or_else(|| row.session_id.strip_prefix("agent-"))
        .map(|id| id.split('@').next().unwrap_or(id).to_owned()))
}

// ── one agent's messages ─────────────────────────────────────────────────────

/// The columns of a transcript's message.
const TRANSCRIPT_COLUMNS: [&str; 16] = [
    "id",
    "seq",
    "timestamp",
    "role",
    "model",
    "input_tokens",
    "output_tokens",
    "cache_create_tokens",
    "cache_read_tokens",
    "content_text",
    "tools_json",
    "raw_json",
    "is_sidechain",
    "uuid",
    "parent_uuid",
    "speed",
];

/// The messages of the session `agent_session_id`, which has to be of the same
/// project as `lead_session_id`; else `None`.
///
/// The tokens of a message are those of its event: a reply that was logged on
/// several lines has them once.
///
/// # Errors
/// On a SQLite failure.
pub fn get_agent_transcript(
    conn: &Connection,
    lead_session_id: &str,
    agent_session_id: &str,
) -> rusqlite::Result<Option<Vec<Value>>> {
    let agent: Option<i64> = conn
        .query_row(
            "SELECT agent.id FROM sessions lead \
             JOIN sessions agent ON agent.project_id = lead.project_id \
             WHERE lead.session_id = ? AND agent.session_id = ?",
            [lead_session_id, agent_session_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(agent) = agent else {
        return Ok(None);
    };
    let mut stmt = conn.prepare(
        "SELECT m.id, m.seq, m.timestamp, m.role, m.model, \
                COALESCE(e.input_tokens, 0), COALESCE(e.output_tokens, 0), \
                COALESCE(e.cache_create_tokens, 0), COALESCE(e.cache_read_tokens, 0), \
                m.content_text, m.tools_json, m.raw_json, \
                m.is_sidechain, m.uuid, m.parent_uuid, m.speed \
         FROM messages m LEFT JOIN usage_events e ON e.source_message_fk = m.id \
         WHERE m.session_fk = ? ORDER BY m.seq",
    )?;
    let rows = stmt.query_map([agent], |row| {
        let mut message = Map::new();
        for (index, name) in TRANSCRIPT_COLUMNS.iter().enumerate() {
            let value = match *name {
                "is_sidechain" => Value::Bool(row.get::<_, Option<bool>>(index)? == Some(true)),
                _ => sql_value(row, index)?,
            };
            message.insert((*name).to_owned(), value);
        }
        Ok(Value::Object(message))
    })?;
    rows.collect::<rusqlite::Result<_>>().map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two projects: `app` with the sessions below, `web` with none.
    fn store() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified)
             VALUES (1, 'claude', '-w-app', 'app', 0, 0), (2, 'claude', '-w-web', 'web', 0, 0);",
        )
        .unwrap();
        conn
    }

    /// The second `at` of a minute.
    fn time(at: i64) -> String {
        format!("2026-12-01T10:00:{at:02}Z")
    }

    /// A session with a user's text, and a reply that cost `cost` dollars.
    fn session(conn: &Connection, project: i64, id: &str, at: i64, text: &str, cost: f64) -> i64 {
        conn.execute(
            "INSERT INTO sessions (project_id, session_id, first_ts, last_ts, message_count)
             VALUES (?, ?, ?, ?, 2)",
            (project, id, time(at), time(at + 5)),
        )
        .unwrap();
        let fk = conn.last_insert_rowid();
        line(
            conn,
            fk,
            at,
            "user",
            text,
            &format!(r#"{{"agentId":"{id}@crew"}}"#),
        );
        let reply = line(conn, fk, at + 5, "assistant", "done", "{}");
        event(conn, project, id, None, reply, "big", cost);
        fk
    }

    fn line(conn: &Connection, fk: i64, at: i64, role: &str, text: &str, raw: &str) -> i64 {
        let id = fk * 100 + at;
        conn.execute(
            "INSERT INTO messages_unknown
               (id, session_fk, seq, timestamp, role, content_text, tools_json, raw_json)
             VALUES (?, ?, ?, ?, ?, ?, '[]', ?)",
            rusqlite::params![id, fk, at, time(at), role, text, raw],
        )
        .unwrap();
        id
    }

    fn event(
        conn: &Connection,
        project: i64,
        session: &str,
        agent: Option<&str>,
        message: i64,
        model: &str,
        cost: f64,
    ) {
        conn.execute(
            "INSERT INTO usage_events (project_id, session_id, agent, source_message_fk, provider,
                                       ts, day, role, model, cost_usd, calls)
             VALUES (?, ?, ?, ?, 'claude', '', '', 'assistant', ?, ?, 1)",
            rusqlite::params![project, session, agent, message, model, cost],
        )
        .unwrap();
    }

    /// The log of the sub-agent `agent-{id}` that the session `of` started.
    fn sub_agent(conn: &Connection, id: &str, of: &str, at: i64, told: &str, cost: f64) {
        let name = format!("agent-{id}");
        conn.execute(
            "INSERT INTO sessions (project_id, session_id, first_ts, last_ts, message_count,
                                   agent_role, spawned_by_session_id)
             VALUES (1, ?, ?, ?, 2, 'sidechain', ?)",
            (&name, time(at), time(at + 1), of),
        )
        .unwrap();
        let fk = conn.last_insert_rowid();
        line(conn, fk, at, "user", told, "{}");
        let reply = line(conn, fk, at + 1, "assistant", "found", "{}");
        event(conn, 1, of, Some(&name), reply, "small", cost);
    }

    /// The session `of` starts a sub-agent.
    fn starts(conn: &Connection, fk: i64, of: &str, at: i64, name: &str, told: &str) {
        let call = serde_json::json!({"message": {"content": [
            {"type": "text", "text": "I'll ask"},
            {"type": "tool_use", "id": format!("call-{at}"), "name": "Task",
             "input": {"description": name, "prompt": told, "subagent_type": "Explore"}},
        ]}});
        let id = line(conn, fk, at, "assistant", "I'll ask", &call.to_string());
        conn.execute(
            "INSERT INTO message_tool_mart
               (message_id, project_id, session_id, ts, day, tool_name, call_index)
             VALUES (?, 1, ?, '', '', 'Task', 0)",
            (id, of),
        )
        .unwrap();
    }

    fn team(conn: &Connection, name: &str, lead: Option<&str>, mates: &[&str]) {
        conn.execute(
            "INSERT INTO agent_teams (team_id, project_id, created_ts, description,
                                      lead_session_id, config_json)
             VALUES (?, 1, '', 'the ' || ?1, ?2, '{}')",
            (name, lead),
        )
        .unwrap();
        for (id, role) in
            (lead.iter().map(|id| (id, "lead"))).chain(mates.iter().map(|id| (id, "subagent")))
        {
            conn.execute(
                "UPDATE sessions SET team_id = ?, agent_role = ? WHERE session_id = ?",
                (name, role, id),
            )
            .unwrap();
        }
    }

    fn listed(conn: &Connection, project: Option<&str>) -> Vec<(String, Option<String>, i64, i64)> {
        let teams = list_team_sessions(conn, 50, project).unwrap();
        let brief = |t: TeamSummary| {
            (
                t.session_id,
                t.team_name,
                t.agent_count,
                t.sub_agent_message_count,
            )
        };
        teams.into_iter().map(brief).collect()
    }

    fn agents(graph: &TeamGraph) -> Vec<(&str, &str, Option<&str>, i64, f64)> {
        (graph.agents.iter())
            .map(|a| {
                let parent = a.parent_session_id.as_deref();
                (
                    a.agent_name.as_str(),
                    a.agent_role,
                    parent,
                    a.message_count,
                    a.cost_usd,
                )
            })
            .collect()
    }

    #[test]
    fn a_session_is_shown_with_the_sub_agents_it_started() {
        let conn = store();
        let one = session(&conn, 1, "one", 0, "fix the build", 2.0);
        session(&conn, 1, "two", 9, "write the notes", 1.0);
        starts(&conn, one, "one", 1, "Find the cause", "why does it fail?");
        starts(&conn, one, "one", 2, "Ask again", "why does it fail?");
        sub_agent(&conn, "a1", "one", 2, "why does it fail?", 0.25);
        sub_agent(&conn, "a2", "one", 3, "why does it fail?", 0.5);
        sub_agent(&conn, "a3", "one", 4, "a step of a workflow", 0.125);

        let teams = list_team_sessions(&conn, 50, Some("-w-app")).unwrap();
        assert_eq!(listed(&conn, None), [("one".to_owned(), None, 3, 6)]);
        assert_eq!(teams.len(), 1);
        assert_eq!(teams[0].title.as_deref(), Some("fix the build"));
        assert_eq!(teams[0].lead_message_count, 2);
        assert_eq!(
            (&teams[0].first_ts, &teams[0].last_ts),
            (&Some(time(0)), &Some(time(5)))
        );
        assert_eq!(listed(&conn, Some("-w-web")), []);
        assert_eq!(list_team_sessions(&conn, 0, None).unwrap().len(), 0);

        // A sub-agent's id leads to its session.
        for id in ["one", "agent-a2"] {
            let graph = build_team_graph(&conn, id).unwrap().unwrap();
            assert_eq!(
                (graph.session_id.as_str(), &graph.team_name),
                ("one", &None)
            );
            assert_eq!(
                graph.lead.first_user_prompt.as_deref(),
                Some("fix the build")
            );
            assert!(
                (graph.lead.cost_usd - 2.0).abs() < 1e-9,
                "without its sub-agents"
            );
            assert_eq!(graph.lead.model.as_deref(), Some("big"));
            assert_eq!(
                agents(&graph),
                [
                    ("Find the cause", "subagent", Some("one"), 2, 0.25),
                    ("Ask again", "subagent", Some("one"), 2, 0.5),
                    ("a3", "subagent", Some("one"), 2, 0.125),
                ]
            );
            let first = &graph.agents[0];
            assert_eq!(first.session_id, "agent-a1");
            assert_eq!(first.agent_type.as_deref(), Some("Explore"));
            assert_eq!(first.spawn_prompt.as_deref(), Some("why does it fail?"));
            assert_eq!(first.model.as_deref(), Some("small"));
        }
        let alone = build_team_graph(&conn, "two").unwrap().unwrap();
        assert_eq!(alone.agents.len(), 0);
        assert!(build_team_graph(&conn, "three").unwrap().is_none());
    }

    #[test]
    fn a_team_has_its_teammates_and_what_they_started() {
        let conn = store();
        session(&conn, 1, "boss", 0, "release it", 1.0);
        session(&conn, 1, "docs", 20, "write the docs", 2.0);
        session(&conn, 1, "test", 10, "test it", 4.0);
        sub_agent(&conn, "a1", "docs", 30, "find the old docs", 8.0);
        sub_agent(&conn, "a2", "boss", 15, "read the changelog", 16.0);
        team(&conn, "crew", Some("boss"), &["docs", "test"]);

        assert_eq!(
            listed(&conn, None),
            [("boss".to_owned(), Some("crew".to_owned()), 4, 8)]
        );
        for id in ["boss", "docs", "agent-a1", "agent-a2"] {
            let graph = build_team_graph(&conn, id).unwrap().unwrap();
            assert_eq!(graph.session_id, "boss", "from {id}");
            assert_eq!(graph.team_name.as_deref(), Some("crew"));
            assert_eq!(graph.description.as_deref(), Some("the crew"));
            assert_eq!(
                agents(&graph),
                [
                    ("test", "teammate", Some("boss"), 2, 4.0),
                    ("a2", "subagent", Some("boss"), 2, 16.0),
                    ("docs", "teammate", Some("boss"), 2, 2.0),
                    ("a1", "subagent", Some("docs"), 2, 8.0),
                ]
            );
        }

        // A second team of the same session is no second entry.
        session(&conn, 1, "late", 40, "fix the typos", 32.0);
        team(&conn, "fixers", Some("boss"), &["late"]);
        let graph = build_team_graph(&conn, "boss").unwrap().unwrap();
        assert_eq!(graph.team_name.as_deref(), Some("crew, fixers"));
        assert_eq!((graph.description, graph.agents.len()), (None, 5));
        assert_eq!(listed(&conn, None).len(), 1);
    }

    #[test]
    fn a_team_is_shown_without_its_leaders_log() {
        let conn = store();
        session(&conn, 1, "docs", 20, "write the docs", 2.0);
        session(&conn, 1, "test", 10, "test it", 4.0);
        team(&conn, "crew", Some("gone"), &["docs"]);
        team(&conn, "solo", None, &["test"]);
        for (id, team) in [("gone", "crew"), ("solo", "solo")] {
            let graph = build_team_graph(&conn, id).unwrap().unwrap();
            assert_eq!(graph.team_name.as_deref(), Some(team));
            assert_eq!(
                (graph.lead.session_id.as_str(), graph.lead.message_count),
                (id, 0)
            );
            assert_eq!(graph.agents.len(), 1);
        }
        let ids: Vec<String> = listed(&conn, None).into_iter().map(|t| t.0).collect();
        assert_eq!(ids, ["gone", "solo"]);
    }

    #[test]
    fn without_a_log_there_is_the_call() {
        let conn = store();
        let old = session(&conn, 1, "old", 0, "fix the build", 1.0);
        starts(&conn, old, "old", 1, "Find the cause", "why does it fail?");
        starts(&conn, old, "old", 2, "", "and now?");
        assert_eq!(listed(&conn, None), [("old".to_owned(), None, 2, 0)]);
        let graph = build_team_graph(&conn, "old").unwrap().unwrap();
        assert_eq!(
            agents(&graph),
            [
                ("Find the cause", "subagent", Some("old"), 0, 0.0),
                ("sub-agent", "subagent", Some("old"), 0, 0.0),
            ]
        );
        assert_eq!(graph.agents[0].session_id, "call-1");
        assert_eq!(
            graph.agents[0].spawn_prompt.as_deref(),
            Some("why does it fail?")
        );

        // A leader's calls are how its teammates came to be.
        session(&conn, 1, "mate", 9, "find out", 1.0);
        team(&conn, "crew", Some("old"), &["mate"]);
        let mate = [("old".to_owned(), Some("crew".to_owned()), 1, 2)];
        assert_eq!(listed(&conn, None), mate);
        let graph = build_team_graph(&conn, "old").unwrap().unwrap();
        assert_eq!(agents(&graph), [("mate", "teammate", Some("old"), 2, 1.0)]);
    }

    #[test]
    fn a_transcript_is_of_a_session_in_the_same_project() {
        let conn = store();
        let one = session(&conn, 1, "one", 0, "fix the build", 1.0);
        session(&conn, 2, "elsewhere", 0, "hello", 1.0);
        sub_agent(&conn, "a1", "one", 2, "why does it fail?", 0.25);
        // A second line of the same reply.
        let more = line(&conn, one, 6, "assistant", "really", "{}");
        event(&conn, 1, "one", None, more, "big", 0.0);
        conn.execute(
            "UPDATE usage_events SET input_tokens = 3 WHERE cost_usd > 0",
            [],
        )
        .unwrap();
        conn.execute("UPDATE messages_unknown SET input_tokens = 3", [])
            .unwrap();

        let read = |lead: &str, agent: &str| get_agent_transcript(&conn, lead, agent).unwrap();
        let rows = read("one", "one").unwrap();
        let keys: Vec<&String> = rows[0].as_object().unwrap().keys().collect();
        assert_eq!(keys, TRANSCRIPT_COLUMNS);
        let tokens: Vec<&Value> = rows.iter().map(|row| &row["input_tokens"]).collect();
        assert_eq!(tokens, [0, 3, 0]);
        assert_eq!(rows[0]["is_sidechain"], Value::Bool(false));
        assert_eq!(read("one", "agent-a1").unwrap().len(), 2);
        assert!(read("one", "elsewhere").is_none());
        assert!(read("gone", "one").is_none());
    }
}
