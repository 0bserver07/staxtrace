//! A stored message as a line of Claude Code's log.
//!
//! The statistics, the message list, the session view and playback read that one
//! format. Every other agent logs in its own, and so does Claude Code's file of
//! past prompts. Those messages are put into it here, from the columns their
//! adapter filled in and the event they were billed as.

use rusqlite::{Connection, OptionalExtension as _};
use serde_json::{Map, Value, json};

use crate::marts::json::loads;

/// The message `id` of a project of `provider`, whose line in the agent's own
/// log is `raw_json`. `None` when that is no JSON object.
///
/// The time in it is whatever the agent wrote. The one to go by is the column's.
///
/// # Errors
/// Any SQLite failure.
pub fn line(
    conn: &Connection,
    provider: Option<&str>,
    id: i64,
    raw_json: Option<&str>,
) -> rusqlite::Result<Option<Value>> {
    let Some(raw) = loads(raw_json).filter(Value::is_object) else {
        return Ok(None);
    };
    let by_claude = matches!(provider, None | Some("" | "claude" | "anthropic"));
    if !by_claude {
        return from_columns(conn, id, &raw).map(Some);
    }
    let mut line = past_prompt(&raw).unwrap_or(raw);
    if let Some(usage) = line
        .pointer_mut("/message/usage")
        .and_then(Value::as_object_mut)
        && let Some((_, counted)) = billed(conn, id)?
    {
        // Every line of a reply has the tokens of all of it.
        usage.extend(counted);
    }
    Ok(Some(line))
}

/// The model a message was billed for, and the usage it counts for.
fn billed(conn: &Connection, id: i64) -> rusqlite::Result<Option<(String, Map<String, Value>)>> {
    conn.prepare_cached(
        "SELECT model, speed, input_tokens, output_tokens, cache_create_tokens, \
                cache_read_tokens, cache_create_1h_tokens \
           FROM usage_events WHERE source_message_fk = ?",
    )?
    .query_row([id], |row| {
        let mut usage = Map::new();
        usage.insert("speed".to_owned(), row.get::<_, String>(1)?.into());
        for (at, name) in [
            (2, "input_tokens"),
            (3, "output_tokens"),
            (4, "cache_creation_input_tokens"),
            (5, "cache_read_input_tokens"),
        ] {
            usage.insert(name.to_owned(), row.get::<_, i64>(at)?.into());
        }
        let for_an_hour = json!({"ephemeral_1h_input_tokens": row.get::<_, i64>(6)?});
        usage.insert("cache_creation".to_owned(), for_an_hour);
        Ok((row.get(0)?, usage))
    })
    .optional()
}

/// Whether the message is a prompt from Claude Code's file of past prompts that
/// the log of its session, stored as well, has too.
///
/// # Errors
/// Any SQLite failure.
pub(super) fn is_logged_too(conn: &Connection, id: i64, line: &Value) -> rusqlite::Result<bool> {
    let Some(session) = line.get(PAST_PROMPT_OF).and_then(Value::as_str) else {
        return Ok(false);
    };
    conn.prepare_cached(
        "SELECT 1 FROM sessions WHERE session_id = ?2 AND project_id = \
         (SELECT project_id FROM sessions WHERE id = \
          (SELECT session_fk FROM messages WHERE id = ?1))",
    )?
    .exists(rusqlite::params![id, session])
}

/// The session a past prompt was typed in, in the line made of it.
const PAST_PROMPT_OF: &str = "promptOf";

/// A line of `~/.claude/history.jsonl`: what was typed, when and where.
fn past_prompt(raw: &Value) -> Option<Value> {
    if raw.get("type").is_some() || raw.get("message").is_some() {
        return None;
    }
    let typed = raw.get("display")?.as_str()?;
    let mut line = json!({"type": "user", "message": {"role": "user", "content": typed}});
    for (key, theirs) in [("cwd", "project"), (PAST_PROMPT_OF, "sessionId")] {
        if let Some(value) = raw.get(theirs) {
            line[key] = value.clone();
        }
    }
    Some(line)
}

/// What the store has of a message of any other agent.
fn from_columns(conn: &Connection, id: i64, raw: &Value) -> rusqlite::Result<Value> {
    let mut columns = conn.prepare_cached(
        "SELECT role, model, content_text, tools_json, is_sidechain, uuid, parent_uuid \
         FROM messages WHERE id = ?",
    )?;
    let mut line = Map::new();
    columns.query_row([id], |row| {
        let text = |at: usize| row.get::<_, Option<String>>(at);
        let role = text(0)?.unwrap_or_default();
        // A tool's answer goes back in the user's name.
        let from_user = role == "user" || role == "tool";
        let speaker = if from_user { "user" } else { "assistant" };
        let mut message = json!({
            "role": speaker,
            "content": content(
                &role,
                text(2)?.unwrap_or_default(),
                text(3)?.as_deref(),
                raw,
            ),
        });
        if !from_user && let Some(model) = text(1)?.filter(|model| !model.is_empty()) {
            message["model"] = model.into();
        }
        line.insert("type".to_owned(), speaker.into());
        line.insert("uuid".to_owned(), text(5)?.into());
        line.insert("parentUuid".to_owned(), text(6)?.into());
        let aside = row.get::<_, Option<i64>>(4)?.unwrap_or_default() != 0;
        line.insert("isSidechain".to_owned(), aside.into());
        if let Some(cwd) = raw.get("cwd").filter(|cwd| cwd.is_string()) {
            line.insert("cwd".to_owned(), cwd.clone());
        }
        line.insert("message".to_owned(), message);
        Ok(())
    })?;
    // The tokens and the model it was billed for. Some agents log neither, and
    // what the adapter worked out instead is in the event alone.
    if let Some((model, usage)) = billed(conn, id)? {
        line["message"]["model"] = model.into();
        line["message"]["usage"] = usage.into();
    }
    Ok(Value::Object(line))
}

/// A message's blocks: what it says, then the tools it calls.
fn content(role: &str, text: String, tools: Option<&str>, raw: &Value) -> Value {
    // Droid writes the same blocks as Claude Code, the answers of tools included.
    let own = raw.pointer("/message/content").and_then(Value::as_array);
    if let Some(own) = own
        && own.iter().any(|block| {
            matches!(
                block.get("type").and_then(Value::as_str),
                Some("tool_use" | "tool_result")
            )
        })
    {
        return own.clone().into();
    }
    if role == "tool" {
        let call = raw.get("tool_call_id").cloned().unwrap_or_default();
        return json!([{"type": "tool_result", "tool_use_id": call, "content": text}]);
    }
    let mut blocks = Vec::new();
    if !text.is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }
    if role != "user" {
        let names = serde_json::from_str(tools.unwrap_or_default()).unwrap_or_default();
        blocks.extend(calls(names, raw));
    }
    blocks.into()
}

/// The tools a message calls, under the names the adapter gave them and with what
/// the agent's own line says they were given. An adapter that keeps no names
/// leaves them the agent's.
fn calls(names: Vec<String>, raw: &Value) -> Vec<Value> {
    let mut found = Vec::new();
    find_calls(raw, &mut found);
    if found.len() == names.len() {
        for (call, name) in found.iter_mut().zip(names) {
            call["name"] = name.into();
        }
    } else if !names.is_empty() {
        found = names
            .into_iter()
            .map(|name| json!({"type": "tool_use", "name": name, "input": {}}))
            .collect();
    }
    found
}

/// Whichever agent wrote it, a call is an object with a name and what the tool
/// was given.
fn find_calls(raw: &Value, found: &mut Vec<Value>) {
    match raw {
        Value::Object(fields) => {
            let first = |keys: &[&str]| keys.iter().find_map(|key| fields.get(*key));
            let name = fields.get("name").and_then(Value::as_str);
            let given = first(&["arguments", "args", "rawArgs", "input"]);
            if let (Some(name), Some(given)) = (name, given) {
                let mut call = json!({"type": "tool_use", "name": name, "input": input(given)});
                if let Some(id) = first(&["call_id", "toolCallId", "id"]) {
                    call["id"] = id.clone();
                }
                found.push(call);
            } else {
                fields.values().for_each(|field| find_calls(field, found));
            }
        }
        Value::Array(items) => items.iter().for_each(|item| find_calls(item, found)),
        _ => {}
    }
}

/// What a tool was given, the usual fields under the names Claude Code has for
/// them. Many agents log it as JSON in a string.
fn input(given: &Value) -> Value {
    let parsed = given.as_str().map(|text| loads(Some(text)));
    let fields = match parsed.as_ref().map_or(Some(given), Option::as_ref) {
        Some(Value::Object(fields)) => fields,
        _ if given.is_string() => return json!({ "input": given }),
        _ => return json!({}),
    };
    let ours = |key: &String| match key.as_str() {
        "cmd" => "command".to_owned(),
        "target_file" | "absolute_path" => "file_path".to_owned(),
        _ => key.clone(),
    };
    fields
        .iter()
        .map(|(key, value)| (ours(key), value.clone()))
        .collect::<Map<_, _>>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::dataset::{Window, load, project_messages};
    use crate::stats::enricher::Detail;

    /// A store of one project of `provider` with these messages in one session:
    /// role, text, the names of the tools called and the agent's own line.
    fn store(provider: &str, messages: &[(&str, &str, &str, Value)]) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        conn.execute(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
             VALUES (1, ?, 'p', 'p', 0, 0)",
            [provider],
        )
        .unwrap();
        conn.execute_batch("INSERT INTO sessions (id, project_id, session_id) VALUES (1, 1, 's')")
            .unwrap();
        for (i, (role, text, tools, raw)) in (0_i64..).zip(messages) {
            conn.execute(
                "INSERT INTO messages_unknown (id, session_fk, seq, timestamp, role, \
                 content_text, tools_json, raw_json) VALUES (?1, 1, ?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![
                    i + 1,
                    format!("2026-09-01T00:00:0{i}Z"),
                    role,
                    text,
                    tools,
                    raw.to_string()
                ],
            )
            .unwrap();
        }
        conn
    }

    /// The calls of a reply whose line is `raw`.
    fn called(provider: &str, tools: &str, raw: Value) -> Value {
        let conn = store(provider, &[("assistant", "", tools, raw)]);
        project_messages(&conn, &[1]).unwrap()[0]["tools"].clone()
    }

    #[test]
    fn every_agents_calls_are_read_with_what_they_were_given() {
        let codex = json!({"type": "response_item", "payload": {"type": "function_call",
            "name": "exec_command", "arguments": "{\"cmd\": \"ls -l\"}", "call_id": "c1"}});
        assert_eq!(
            called("codex", r#"["Bash"]"#, codex),
            json!([{"name": "Bash", "id": "c1", "input": {"command": "ls -l"}}])
        );
        let patch = json!({"type": "response_item", "payload": {"type": "custom_tool_call",
            "name": "apply_patch", "input": "*** Begin Patch", "call_id": "c2"}});
        assert_eq!(
            called("codex", r#"["Edit"]"#, patch),
            json!([{"name": "Edit", "id": "c2", "input": {"input": "*** Begin Patch"}}])
        );
        let gemini = json!({"type": "gemini", "content": "", "toolCalls": [
            {"id": "g1", "name": "read_file", "args": {"absolute_path": "/a"},
             "result": [{"functionResponse": {"id": "g1", "name": "read_file"}}]},
            {"id": "g2", "name": "glob", "args": {"pattern": "*"}}]});
        assert_eq!(
            called("gemini", r#"["Read", "Glob"]"#, gemini),
            json!([{"name": "Read", "id": "g1", "input": {"file_path": "/a"}},
                   {"name": "Glob", "id": "g2", "input": {"pattern": "*"}}])
        );
        // Cursor's names are not among the columns.
        let cursor = json!({"type": 2, "toolFormerData": {"toolCallId": "t1", "name": "read_file",
            "rawArgs": "{\"target_file\": \"b.rs\"}", "params": "{}"}});
        assert_eq!(
            called("cursor", "[]", cursor),
            json!([{"name": "read_file", "id": "t1", "input": {"file_path": "b.rs"}}])
        );
        // OpenCode's line says nothing of them.
        assert_eq!(
            called(
                "opencode",
                r#"["bash", "bash"]"#,
                json!({"role": "assistant"})
            ),
            json!([{"name": "bash", "id": "", "input": {}}, {"name": "bash", "id": "", "input": {}}])
        );
    }

    #[test]
    fn a_session_of_another_agent_has_its_prompts_replies_and_answers() {
        let conn = store(
            "grok",
            &[
                (
                    "user",
                    "fix it",
                    "[]",
                    json!({"type": "user", "content": "fix it"}),
                ),
                (
                    "reasoning",
                    "",
                    "[]",
                    json!({"type": "reasoning", "summary": [{"text": "hm"}]}),
                ),
                (
                    "assistant",
                    "on it",
                    r#"["Grep"]"#,
                    json!({"type": "assistant", "content": "on it", "tool_calls": [
                        {"id": "a", "name": "grep", "arguments": "{\"pattern\": \"x\"}"}]}),
                ),
                (
                    "tool",
                    "no match",
                    "[]",
                    json!({"type": "tool_result", "tool_call_id": "a", "content": "no match"}),
                ),
            ],
        );
        conn.execute_batch(
            "INSERT INTO usage_events (source_message_fk, provider, project_id, session_id, ts, \
             day, model, speed, input_tokens, output_tokens, cache_create_tokens, \
             cache_read_tokens, cost_usd, cost_source, role) \
             VALUES (3, 'grok', 1, 's', '2026-09-01T00:00:02Z', '2026-09-01', 'grok-4.5', \
             'standard', 10, 20, 30, 40, 1.0, 'rate_card', 'assistant')",
        )
        .unwrap();
        let messages = project_messages(&conn, &[1]).unwrap();
        let shown: Vec<_> = messages
            .iter()
            .map(|m| (&m["type"], &m["content"], &m["model"]))
            .collect();
        assert_eq!(
            json!(shown),
            json!([
                ["user", "fix it", "N/A"],
                ["assistant", "", "N/A"],
                ["assistant", "on it\n[Tool: Grep]", "grok-4.5"],
                ["user", "no match", "N/A"],
            ])
        );
        assert_eq!(
            messages[2]["tokens"],
            json!({"input": 10, "output": 20, "cache_creation": 30, "cache_read": 40})
        );
        assert_eq!(messages[3]["has_tool_result"], true);
        let dataset = load(&conn, &[1], Detail::Stats, Window::default()).unwrap();
        assert_eq!(dataset.interactions.len(), 1, "the answer is no prompt");
        assert_eq!(dataset.interactions[0].tool_count, 1);
        assert_eq!(dataset.interactions[0].model, "grok-4.5");
    }

    #[test]
    fn blocks_that_are_claudes_already_stay_as_they_are() {
        let blocks = json!([{"type": "tool_result", "tool_use_id": "d", "is_error": true,
                             "content": "Error: permission denied"}]);
        let conn = store(
            "droid",
            &[(
                "user",
                "",
                "[]",
                json!({"type": "message", "message": {"role": "user", "content": blocks}}),
            )],
        );
        let messages = project_messages(&conn, &[1]).unwrap();
        assert_eq!(messages[0]["content"], "Error: permission denied");
        assert_eq!(messages[0]["error"], true);
    }

    #[test]
    fn a_past_prompt_is_a_prompt_unless_its_log_has_it() {
        let typed = |text: &str, session: &str| {
            let line = json!({"display": text, "timestamp": 1, "project": "/p",
                              "sessionId": session});
            ("user", "", "[]", line)
        };
        let conn = store("claude", &[typed("/review", "gone"), typed("again", "s")]);
        let messages = project_messages(&conn, &[1]).unwrap();
        assert_eq!(messages.len(), 1, "the session `s` is stored");
        assert_eq!(messages[0]["type"], "user");
        assert_eq!(messages[0]["content"], "/review");
        assert_eq!(messages[0]["cwd"], "/p");
    }
}
