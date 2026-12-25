//! What another model would have done at a point of a session.
//!
//! It reads what the session's own model had read by then, and answers once. The
//! tools it asks for are written down and not run: the files they are about have
//! changed since. So this shows its next step, not where it would have ended up.
//!
//! What isn't in the log can't be given to it: the agent's own instructions and the
//! descriptions of its tools. A sentence stands in for the first, and the tools are
//! described by what the session gave them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use rusqlite::{Connection, OptionalExtension as _, Row, params};
use serde_json::{Map, Value, json};
use stax_core::ollama::{CONTEXT_TOKENS, Server, Trouble};
use stax_core::queries::pytime;

use crate::context_replay::{resolve_session, summarize_tool_call};

/// What to ask, and whom.
#[derive(Debug, Clone)]
pub struct Question {
    /// The session.
    pub session: String,
    /// The message to go on from, `messages.seq`. If the agent wrote it, that reply is
    /// asked for again.
    pub at: i64,
    /// The model, else the newest one that runs here.
    pub model: Option<String>,
    /// What the model is told first, else that it is a coding agent.
    pub system_prompt: Option<String>,
    /// The user's note.
    pub reason: String,
    /// How many tokens the model may read and write.
    pub context: u32,
    /// Whether a model that runs on another host will do.
    pub elsewhere_too: bool,
    /// Whether to ask even if there is an answer.
    pub again: bool,
}

impl Question {
    /// What the newest model here would have done at message `at`.
    #[must_use]
    pub fn new(session: &str, at: i64) -> Self {
        Self {
            session: session.to_owned(),
            at,
            model: None,
            system_prompt: None,
            reason: String::new(),
            context: CONTEXT_TOKENS,
            elsewhere_too: false,
            again: false,
        }
    }
}

/// Why there is no answer.
#[derive(Debug)]
pub enum ForkError {
    /// There is no such session.
    NoSession(String),
    /// Nothing can be asked at this point of it.
    NotThere(String),
    /// The model gave none.
    Model(Trouble),
    /// The store can't be read or written.
    Store(rusqlite::Error),
}

impl std::fmt::Display for ForkError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSession(session) => write!(out, "No session {session} is known"),
            Self::NotThere(why) => out.write_str(why),
            Self::Model(trouble) => trouble.fmt(out),
            Self::Store(err) => err.fmt(out),
        }
    }
}

impl std::error::Error for ForkError {}

impl From<rusqlite::Error> for ForkError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Store(err)
    }
}

impl From<Trouble> for ForkError {
    fn from(trouble: Trouble) -> Self {
        Self::Model(trouble)
    }
}

// ── what is stored ───────────────────────────────────────────────────────────

const STORED: &str = "SELECT id, session_id, at_message, model, system_prompt, reason, asked_at, \
    seconds, answer, calls_json, input_tokens, output_tokens, shortened, cut FROM session_forks";

fn of_row(row: &Row<'_>) -> rusqlite::Result<Value> {
    let calls: String = row.get("calls_json")?;
    Ok(json!({
        "id": row.get::<_, i64>("id")?,
        "session_id": row.get::<_, String>("session_id")?,
        "at_message": row.get::<_, i64>("at_message")?,
        "model": row.get::<_, String>("model")?,
        "system_prompt": row.get::<_, String>("system_prompt")?,
        "reason": row.get::<_, String>("reason")?,
        "asked_at": row.get::<_, String>("asked_at")?,
        "seconds": row.get::<_, f64>("seconds")?,
        "answer": row.get::<_, String>("answer")?,
        "calls": serde_json::from_str::<Value>(&calls).unwrap_or_default(),
        "input_tokens": row.get::<_, i64>("input_tokens")?,
        "output_tokens": row.get::<_, i64>("output_tokens")?,
        "shortened": row.get::<_, i64>("shortened")?,
        "cut": row.get::<_, bool>("cut")?,
    }))
}

/// Every answer another model gave for a session, in its order, each with what the
/// session did there: `session_did`.
///
/// # Errors
/// Any SQLite error.
pub fn stored(conn: &Connection, session: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(&format!(
        "{STORED} WHERE session_id = ? ORDER BY at_message, id"
    ))?;
    let forks = stmt.query_map([session], of_row)?;
    let row = resolve_session(conn, session).map(|(row, _)| row);
    forks
        .map(|fork| {
            let mut fork = fork?;
            let at = fork["at_message"].as_i64().unwrap_or_default();
            fork["session_did"] = match row {
                Some(row) => did(conn, row, at)?,
                None => Value::Null,
            };
            Ok(fork)
        })
        .collect()
}

/// The answer of `model` after message `at`.
fn answered(
    conn: &Connection,
    question: &Question,
    at: i64,
    model: &str,
) -> rusqlite::Result<Option<Value>> {
    conn.query_row(
        &format!(
            "{STORED} WHERE session_id = ? AND at_message = ? AND system_prompt = ? \
             AND model IN (?4, ?4 || ':latest')"
        ),
        params![question.session, at, system_prompt(question), model],
        of_row,
    )
    .optional()
}

fn system_prompt(question: &Question) -> &str {
    question.system_prompt.as_deref().unwrap_or_default().trim()
}

// ── asking ───────────────────────────────────────────────────────────────────

/// Room for the answer. A model that thinks needs most of it for that.
const ANSWER: u32 = 4_096;

/// So many bytes make a token, at least. In code and the output of tools it is
/// little more, in prose about four.
const BYTES: usize = 3;

/// Ask a model what it would have done, and store the answer. If it was asked the
/// same before, that answer is returned.
///
/// # Errors
/// When there is nothing to ask, no answer, or the store fails.
pub fn fork(
    conn: &Connection,
    server: &Server,
    question: &Question,
    stop: &dyn Fn() -> bool,
) -> Result<Value, ForkError> {
    let missing = || ForkError::NoSession(question.session.clone());
    let (row, _) = resolve_session(conn, &question.session).ok_or_else(missing)?;
    let mut past = Past::read(conn, row, question.at)?;
    let session_did = did(conn, row, past.at)?;
    let known = |model: Option<&str>| match model {
        Some(model) if !question.again => answered(conn, question, past.at, model),
        _ => Ok(None),
    };
    let with_both = |mut fork: Value| {
        fork["session_did"] = session_did.clone();
        fork
    };
    if let Some(fork) = known(question.model.as_deref())? {
        return Ok(with_both(fork));
    }
    let model = server.choose(question.model.as_deref(), question.elsewhere_too)?;
    if let Some(fork) = known(Some(&model))? {
        return Ok(with_both(fork));
    }

    let skills = server.skills(&model)?;
    let context = question.context.min(skills.context.unwrap_or(u32::MAX));
    let answer = ANSWER.min(context / 4);
    let tools = if skills.tools {
        past.tools.described()
    } else {
        Vec::new()
    };
    let told = match system_prompt(question) {
        "" => past.introduction(),
        given => given.to_owned(),
    };
    let around = told.len() + Value::from(tools.clone()).to_string().len();
    let room = usize::try_from(context - answer).unwrap_or(usize::MAX);
    let mut room = room.saturating_mul(BYTES).saturating_sub(around);
    let asked_at = pytime::isoformat_utc(pytime::now_micros()).replace("+00:00", "Z");
    let began = Instant::now();
    let mut shortened = 0;
    let reply = loop {
        let Some(steps) = shorten(&mut past.lines, room) else {
            let needs = past.lines.iter().map(Line::size).sum::<usize>() / BYTES;
            let other = match skills.context {
                Some(most) if most <= question.context => "another model",
                _ => "a larger --context",
            };
            return Err(ForkError::NotThere(format!(
                "What was said up to message {} is about {needs} tokens, even without the output \
                 of tools. That and an answer don't fit in the {context} tokens {model} gets. \
                 Choose an earlier message or {other}",
                question.at
            )));
        };
        shortened += steps;
        let mut messages = vec![json!({"role": "system", "content": told})];
        messages.extend(conversation(&past.lines, skills.tools));
        let mut request = json!({
            "model": model,
            "messages": messages,
            // Ollama would leave out the start and not say so.
            "truncate": false,
            "shift": false,
            "options": {"num_ctx": context, "num_predict": answer},
        });
        if !tools.is_empty() {
            request["tools"] = Value::from(tools.clone());
        }
        match server.ask(request, stop) {
            // Some text has more tokens than its length lets one think.
            Err(Trouble::NoAnswer(why)) if why.contains("context length") => room = room / 4 * 3,
            reply => break reply?,
        }
    };
    let calls: Vec<Value> = reply.calls.iter().filter_map(called).collect();
    if reply.text.trim().is_empty() && calls.is_empty() {
        return Err(ForkError::Model(Trouble::NoAnswer(if reply.cut {
            format!("{model} was still thinking after {answer} tokens")
        } else {
            format!("{model} gave an empty answer")
        })));
    }
    conn.execute(
        "INSERT INTO session_forks (session_id, at_message, model, system_prompt, reason, \
         asked_at, seconds, answer, calls_json, input_tokens, output_tokens, shortened, cut) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT (session_id, at_message, model, system_prompt) DO UPDATE SET \
         reason = excluded.reason, asked_at = excluded.asked_at, seconds = excluded.seconds, \
         answer = excluded.answer, calls_json = excluded.calls_json, \
         input_tokens = excluded.input_tokens, output_tokens = excluded.output_tokens, \
         shortened = excluded.shortened, cut = excluded.cut",
        params![
            question.session,
            past.at,
            model,
            system_prompt(question),
            question.reason.trim(),
            asked_at,
            (began.elapsed().as_secs_f64() * 10.0).round() / 10.0,
            reply.text.trim(),
            Value::from(calls).to_string(),
            reply.input_tokens,
            reply.output_tokens,
            i64::try_from(shortened).unwrap_or(i64::MAX),
            reply.cut,
        ],
    )?;
    let fork = answered(conn, question, past.at, &model)?;
    Ok(with_both(fork.unwrap_or_default()))
}

/// A tool a model in Ollama wants run.
fn called(call: &Value) -> Option<Value> {
    let name = call.pointer("/function/name")?.as_str()?;
    let input = call.pointer("/function/arguments");
    Some(step(name, input.unwrap_or(&Value::Null)))
}

fn step(name: &str, input: &Value) -> Value {
    json!({"name": name, "summary": summarize_tool_call(name, input), "input": input})
}

// ── what was read ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
enum Part {
    Text(String),
    Call {
        id: String,
        name: String,
        input: Value,
    },
    Output {
        call: String,
        text: String,
    },
}

/// One message of a log.
#[derive(Debug)]
struct Line {
    seq: i64,
    is_agents: bool,
    /// The vendor's id of the reply it is a part of.
    reply: Option<String>,
    /// Whether it sums up what came before, which the model doesn't see any more.
    is_summary: bool,
    folder: Option<String>,
    model: Option<String>,
    parts: Vec<Part>,
}

const LINES: &str = "SELECT seq, role, model, content_text, raw_json FROM messages \
    WHERE session_fk = ? AND seq > ? ORDER BY seq";

impl Line {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let raw: Option<String> = row.get("raw_json")?;
        let line: Value = raw
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let has = |at: &str| line.pointer(at).and_then(Value::as_str).map(str::to_owned);
        let parts = match line.pointer("/message/content") {
            Some(Value::Array(blocks)) => blocks.iter().filter_map(Part::read).collect(),
            Some(Value::String(text)) => vec![Part::Text(text.clone())],
            _ => vec![Part::Text(
                row.get::<_, Option<String>>("content_text")?
                    .unwrap_or_default(),
            )],
        };
        let is_empty = |part: &Part| matches!(part, Part::Text(text) if text.trim().is_empty());
        Ok(Self {
            seq: row.get("seq")?,
            is_agents: row.get::<_, String>("role")? == "assistant",
            reply: has("/message/id"),
            is_summary: line.get("isCompactSummary") == Some(&Value::Bool(true)),
            folder: has("/cwd"),
            model: row.get("model")?,
            parts: parts.into_iter().filter(|part| !is_empty(part)).collect(),
        })
    }

    fn size(&self) -> usize {
        // Something is around each message.
        self.parts.iter().map(Part::size).sum::<usize>() + 4 * BYTES
    }
}

impl Part {
    fn read(block: &Value) -> Option<Self> {
        let has = |key: &str| block.get(key).and_then(Value::as_str).unwrap_or_default();
        Some(match has("type") {
            "text" => Self::Text(has("text").to_owned()),
            "image" | "document" => Self::Text("[a picture or document]".to_owned()),
            "tool_use" => Self::Call {
                id: has("id").to_owned(),
                name: has("name").to_owned(),
                input: match block.get("input") {
                    Some(input @ Value::Object(_)) => input.clone(),
                    _ => json!({}),
                },
            },
            "tool_result" => Self::Output {
                call: has("tool_use_id").to_owned(),
                text: match block.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    Some(Value::Array(blocks)) => {
                        let texts = blocks.iter().filter_map(Self::read);
                        let texts = texts.filter_map(|part| match part {
                            Self::Text(text) => Some(text),
                            _ => None,
                        });
                        texts.collect::<Vec<_>>().join("\n")
                    }
                    _ => String::new(),
                },
            },
            _ => return None,
        })
    }

    fn size(&self) -> usize {
        match self {
            Self::Text(text) | Self::Output { text, .. } => text.len(),
            Self::Call { name, input, .. } => name.len() + input.to_string().len(),
        }
    }

    /// Leave out what is long: the output of a tool, and what one was given.
    fn shorten(&mut self) {
        match self {
            Self::Text(_) => {}
            Self::Output { text, .. } => {
                if text.len() > LONG {
                    *text = "[left out]".to_owned();
                }
            }
            Self::Call { input, .. } => cut_texts(input),
        }
    }
}

const LONG: usize = 300;

fn cut_texts(value: &mut Value) {
    match value {
        Value::String(text) if text.len() > LONG => {
            let start: String = text.chars().take(LONG / 3).collect();
            *text = format!("{start}… [left out]");
        }
        Value::Array(values) => values.iter_mut().for_each(cut_texts),
        Value::Object(values) => values.values_mut().for_each(cut_texts),
        _ => {}
    }
}

/// Shorten the oldest steps until all fits in `room` bytes, and return how many
/// that took. `None` if it can't be done: what was said stays, and what the model is
/// to react to.
fn shorten(lines: &mut [Line], room: usize) -> Option<usize> {
    let mut size: usize = lines.iter().map(Line::size).sum();
    let newest = lines.iter().rposition(|line| line.is_agents).unwrap_or(0);
    let mut steps = HashSet::new();
    for line in &mut lines[..newest] {
        if size <= room {
            break;
        }
        for part in &mut line.parts {
            let before = part.size();
            part.shorten();
            let after = part.size();
            size = size - before + after;
            if after < before
                && let Part::Call { id: call, .. } | Part::Output { call, .. } = part
            {
                steps.insert(call.clone());
            }
        }
    }
    (size <= room).then_some(steps.len())
}

/// All that the model of a session had read when it was asked for one reply.
#[derive(Debug, Default)]
struct Past {
    lines: Vec<Line>,
    /// The last message it read.
    at: i64,
    /// The tools of the whole session.
    tools: Tools,
    folder: Option<String>,
}

impl Past {
    /// Up to message `at`, or to the reply that it is a part of.
    fn read(conn: &Connection, session: i64, at: i64) -> Result<Self, ForkError> {
        let mut stmt = conn.prepare(LINES)?;
        let mut rows = stmt.query([session, -1])?;
        let mut past = Self::default();
        // Where each reply starts. Its lines can have the output of tools in between.
        let mut replies: HashMap<String, usize> = HashMap::new();
        // The same for one without an id: the lines of the agent in a row.
        let mut row_of_lines: Option<usize> = None;
        let (mut first, mut last) = (None, None);
        let (mut is_there, mut is_done) = (false, false);
        while let Some(row) = rows.next()? {
            let line = Line::read(row)?;
            past.tools.learn(&line);
            first = first.or(Some(line.seq));
            last = Some(line.seq);
            is_there |= line.seq == at;
            if is_done {
                continue;
            }
            if line.is_summary {
                past.lines.clear();
                replies.clear();
            }
            if line.is_agents {
                let next = past.lines.len();
                let start = match &line.reply {
                    Some(reply) => *replies.entry(reply.clone()).or_insert(next),
                    None => *row_of_lines.get_or_insert(next),
                };
                if line.seq == at || (line.seq > at && start == next) {
                    past.lines.truncate(start);
                    is_done = true;
                    continue;
                }
            } else {
                row_of_lines = None;
            }
            past.folder = line.folder.clone().or(past.folder);
            past.lines.push(line);
        }
        let not_there = |why: String| Err(ForkError::NotThere(why));
        match (first, last, past.lines.last()) {
            (Some(first), Some(last), _) if !is_there => not_there(format!(
                "There is no message {at} in this session. They go from {first} to {last}"
            )),
            (Some(_), _, Some(line)) => {
                past.at = line.seq;
                Ok(past)
            }
            (Some(_), ..) => not_there(format!(
                "Nothing comes before message {at}, so there is nothing to ask"
            )),
            (None, ..) => not_there("There are no messages in this session".to_owned()),
        }
    }

    /// What the model is told when the user has nothing else for it.
    fn introduction(&self) -> String {
        let place = match &self.folder {
            Some(folder) => format!(" in the folder {folder}"),
            None => String::new(),
        };
        format!(
            "You are a coding agent. You work{place} and use the tools you have to do what the \
             user asks."
        )
    }
}

/// What the session did after message `at`: the next reply of its model.
fn did(conn: &Connection, session: i64, at: i64) -> rusqlite::Result<Value> {
    let mut stmt = conn.prepare(LINES)?;
    let mut rows = stmt.query([session, at])?;
    let mut reply: Vec<Line> = Vec::new();
    while let Some(row) = rows.next()? {
        let line = Line::read(row)?;
        let is_next = match (reply.first(), line.is_agents) {
            (Some(first), true) => first.reply != line.reply,
            // The output of its tools can come before its last lines.
            (Some(first), false) => {
                first.reply.is_none() || line.parts.iter().any(|part| matches!(part, Part::Text(_)))
            }
            (None, _) => false,
        };
        if is_next {
            break;
        }
        if line.is_agents {
            reply.push(line);
        }
    }
    let (Some(first), Some(last)) = (reply.first(), reply.last()) else {
        return Ok(Value::Null);
    };
    let (mut texts, mut calls) = (Vec::new(), Vec::new());
    for part in reply.iter().flat_map(|line| &line.parts) {
        match part {
            Part::Text(text) => texts.push(text.trim()),
            Part::Call { name, input, .. } => calls.push(step(name, input)),
            Part::Output { .. } => {}
        }
    }
    Ok(json!({
        "model": first.model,
        "first_message": first.seq,
        "last_message": last.seq,
        "answer": texts.join("\n\n"),
        "calls": calls,
    }))
}

/// `lines` as Ollama takes them. For a model without tools, what was called and what
/// came of it are told in words.
fn conversation(lines: &[Line], with_tools: bool) -> Vec<Value> {
    fn say(out: &mut Vec<Value>, role: &str, text: &str) {
        match out.last_mut() {
            Some(last) if last["role"] == role => {
                let said = last["content"].as_str().unwrap_or_default();
                last["content"] = Value::from(format!("{said}\n\n{text}").trim_start());
            }
            _ => out.push(json!({"role": role, "content": text})),
        }
    }
    let mut tools: HashMap<&str, &str> = HashMap::new();
    let mut out = Vec::new();
    for line in lines {
        let role = if line.is_agents { "assistant" } else { "user" };
        for part in &line.parts {
            match part {
                Part::Text(text) => say(&mut out, role, text),
                Part::Call { id, name, input } => {
                    tools.insert(id, name);
                    if with_tools {
                        say(&mut out, role, "");
                        let call = json!({"function": {"name": name, "arguments": input}});
                        if let Some(turn) = out.last_mut().and_then(Value::as_object_mut) {
                            let calls = turn.entry("tool_calls").or_insert_with(|| json!([]));
                            calls.as_array_mut().into_iter().for_each(|calls| {
                                calls.push(call.clone());
                            });
                        }
                    } else {
                        say(&mut out, role, &format!("[{name} {input}]"));
                    }
                }
                Part::Output { call, text } => {
                    let name = tools.get(call.as_str()).copied().unwrap_or("tool");
                    if with_tools {
                        out.push(json!({"role": "tool", "tool_name": name, "content": text}));
                    } else {
                        say(&mut out, role, &format!("[Output of {name}]\n{text}"));
                    }
                }
            }
        }
    }
    out
}

// ── the tools ────────────────────────────────────────────────────────────────

/// The tools a session used, by name, and what it gave them.
#[derive(Debug, Default)]
struct Tools(BTreeMap<String, Tool>);

#[derive(Debug, Default)]
struct Tool {
    calls: usize,
    /// In how many of the calls each thing was given, and of what type it was.
    given: BTreeMap<String, (usize, &'static str)>,
}

impl Tools {
    fn learn(&mut self, line: &Line) {
        for part in &line.parts {
            let Part::Call { name, input, .. } = part else {
                continue;
            };
            let tool = self.0.entry(name.clone()).or_default();
            tool.calls += 1;
            for (key, value) in input.as_object().into_iter().flatten() {
                tool.given
                    .entry(key.clone())
                    .or_insert((0, type_of(value)))
                    .0 += 1;
            }
        }
    }

    /// The way Ollama wants to have them.
    fn described(&self) -> Vec<Value> {
        let described = self.0.iter().map(|(name, tool)| {
            let properties: Map<String, Value> = tool
                .given
                .iter()
                .map(|(key, (_, kind))| (key.clone(), json!({"type": kind})))
                .collect();
            let always = tool.given.iter().filter(|(_, (in_, _))| *in_ == tool.calls);
            let always: Vec<&String> = always.map(|(key, _)| key).collect();
            json!({"type": "function", "function": {
                "name": name,
                "description": purpose(name),
                "parameters": {
                    "type": "object",
                    "properties": properties,
                    "required": always,
                },
            }})
        });
        described.collect()
    }
}

fn type_of(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "boolean",
        Value::Number(number) if number.is_f64() => "number",
        Value::Number(_) => "integer",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        Value::String(_) | Value::Null => "string",
    }
}

/// What the tools do that every agent has. The names of the others have to do.
fn purpose(name: &str) -> &'static str {
    match name {
        "Bash" => "Run a shell command",
        "Read" => "Read a file",
        "Write" => "Write a file",
        "Edit" | "MultiEdit" => "Replace text in a file",
        "Grep" => "Search the content of files",
        "Glob" => "Find files by name",
        "WebFetch" => "Read a web page",
        "WebSearch" => "Search the web",
        "Task" | "Agent" => "Have another agent do a part of the work",
        "TodoWrite" => "Keep a list of what is left to do",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use stax_core::ollama::stand_in::{StandIn, lines};

    use super::*;

    const GO_ON: &dyn Fn() -> bool = &|| false;

    fn text(role: &str, text: &str) -> Value {
        json!({"cwd": "/shop", "message": {"role": role, "content": text}})
    }

    fn call(reply: &str, id: &str, name: &str, input: &Value) -> Value {
        json!({"cwd": "/shop", "message": {"id": reply, "role": "assistant", "content":
            [{"type": "tool_use", "id": id, "name": name, "input": input}]}})
    }

    fn output(id: &str, text: &str) -> Value {
        json!({"message": {"role": "user", "content":
            [{"type": "tool_result", "tool_use_id": id, "content": text}]}})
    }

    /// A store with the session `s1`, whose messages count from 0.
    fn store(log: &[Value]) -> Connection {
        let conn = Connection::open_in_memory().expect("a store");
        stax_core::schema::apply(&conn).expect("its tables");
        conn.execute_batch(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
             VALUES (1, 'claude', '-shop', 'shop', 0, 0); \
             INSERT INTO sessions (id, project_id, session_id) VALUES (1, 1, 's1'), (2, 1, 's2');",
        )
        .expect("a project");
        for (seq, line) in log.iter().enumerate() {
            let text = line.pointer("/message/content").and_then(Value::as_str);
            conn.execute(
                "INSERT INTO messages (session_fk, seq, timestamp, role, model, content_text, \
                 raw_json) VALUES (1, ?, '2026-12-02T10:00:00Z', ?, 'claude-opus-5-5', ?, ?)",
                params![
                    i64::try_from(seq).expect("few"),
                    line.pointer("/message/role").and_then(Value::as_str),
                    text.unwrap_or_default(),
                    line.to_string(),
                ],
            )
            .expect("a message");
        }
        conn
    }

    /// A prompt, two calls with their output in between, a last reply and a prompt.
    fn shop() -> Connection {
        store(&[
            text("user", "The cart test fails"),
            call(
                "a",
                "1",
                "Bash",
                &json!({"command": "pytest", "timeout": 5}),
            ),
            output("1", "1 failed"),
            call("a", "2", "Read", &json!({"file_path": "/shop/cart.py"})),
            output("2", "def total(): ..."),
            json!({"message": {"id": "b", "role": "assistant", "content": [
                {"type": "thinking", "thinking": "Hm"}, {"type": "text", "text": "Found it."}]}}),
            call("b", "3", "Bash", &json!({"command": "pytest -x"})),
            output("3", "ok"),
            text("user", "Thanks"),
        ])
    }

    fn server(answers: Vec<(u16, String)>) -> StandIn {
        let models = json!([
            {"name": "small:latest", "capabilities": ["completion", "tools"]},
            {"name": "plain:1b", "context_length": 2048, "capabilities": ["completion"]},
            {"name": "far", "remote_host": "ollama.com"},
        ]);
        StandIn::new(&models, answers)
    }

    fn ask(conn: &Connection, ollama: &StandIn, question: &Question) -> Result<Value, ForkError> {
        fork(conn, &Server::at(&ollama.base), question, GO_ON)
    }

    fn at(at: i64) -> Question {
        Question::new("s1", at)
    }

    #[test]
    fn a_model_reads_what_came_before_and_its_tools_are_not_run() {
        let conn = shop();
        let wants = json!({"message": {"content": "", "tool_calls": [{"function":
            {"name": "Edit", "arguments": {"file_path": "/shop/cart.py"}}}]}});
        let ollama = server(vec![(200, format!("{wants}\n{}", lines("I fix it.")))]);

        // Message 6 is a part of the reply that starts with 5.
        let fork = ask(&conn, &ollama, &at(6)).expect("an answer");
        assert_eq!(fork["at_message"], 4);
        assert_eq!(fork["model"], "small:latest");
        assert_eq!(fork["answer"], "I fix it.");
        assert_eq!(
            fork["calls"],
            json!([{"name": "Edit", "summary": "Edit shop/cart.py",
                "input": {"file_path": "/shop/cart.py"}}])
        );
        assert_eq!(
            fork["session_did"],
            json!({"model": "claude-opus-5-5", "first_message": 5, "last_message": 6,
                "answer": "Found it.",
                "calls": [{"name": "Bash", "summary": "Bash: pytest",
                    "input": {"command": "pytest -x"}}]})
        );

        let asked = ollama.asked().swap_remove(0);
        assert_eq!(
            asked["messages"],
            json!([
                {"role": "system", "content": "You are a coding agent. You work in the folder \
                    /shop and use the tools you have to do what the user asks."},
                {"role": "user", "content": "The cart test fails"},
                {"role": "assistant", "content": "", "tool_calls": [{"function":
                    {"name": "Bash", "arguments": {"command": "pytest", "timeout": 5}}}]},
                {"role": "tool", "tool_name": "Bash", "content": "1 failed"},
                {"role": "assistant", "content": "", "tool_calls": [{"function":
                    {"name": "Read", "arguments": {"file_path": "/shop/cart.py"}}}]},
                {"role": "tool", "tool_name": "Read", "content": "def total(): ..."},
            ])
        );
        assert_eq!(
            asked["tools"][0]["function"],
            json!({"name": "Bash", "description": "Run a shell command", "parameters": {
                "type": "object", "required": ["command"], "properties":
                    {"command": {"type": "string"}, "timeout": {"type": "integer"}}}})
        );
        assert_eq!(asked["truncate"], false);
    }

    #[test]
    fn the_same_is_asked_once() {
        let conn = shop();
        let ollama = server(vec![(200, lines("One")), (200, lines("Two"))]);
        let said = |question: &Question| {
            let fork = ask(&conn, &ollama, question).expect("an answer");
            (fork["id"].clone(), fork["answer"].clone())
        };
        let first = said(&at(4));
        // Any message of the reply is the same point, and so is any output before it.
        for at in [at(2), at(5), at(6)] {
            assert_eq!(said(&at), first);
        }
        let named = Question {
            model: Some("small".to_owned()),
            ..at(4)
        };
        assert_eq!(said(&named), first);
        assert_eq!(ollama.asked().len(), 1);

        let again = Question {
            again: true,
            ..named
        };
        assert_eq!(said(&again), (first.0.clone(), json!("Two")));
        let other = Question {
            system_prompt: Some(" Be brief. ".to_owned()),
            reason: "what-if".to_owned(),
            ..at(4)
        };
        assert_ne!(said(&other).0, first.0);
        assert_eq!(
            ollama.asked()[2]["messages"][0]["content"],
            json!("Be brief.")
        );
        let stored = stored(&conn, "s1").expect("forks");
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[1]["reason"], "what-if");
        assert_eq!(stored[1]["session_did"]["first_message"], 5);
    }

    #[test]
    fn a_point_is_before_a_reply() {
        let conn = shop();
        let point = |at| match Past::read(&conn, 1, at) {
            Ok(past) => Ok(past.at),
            Err(why) => Err(why.to_string()),
        };
        // The output of one of two calls, or the second call: both are of one reply.
        assert_eq!(point(2), Ok(4));
        assert_eq!(point(3), Ok(0));
        assert_eq!(point(0), Ok(0));
        // After the last prompt there is no reply yet.
        assert_eq!(point(8), Ok(8));
        assert_eq!(did(&conn, 1, 8).expect("a row"), Value::Null);
        let why = point(9).expect_err("too far");
        assert!(why.contains("They go from 0 to 8"), "{why}");
        let why = Past::read(&conn, 2, 0).expect_err("empty").to_string();
        assert!(why.contains("no messages"), "{why}");

        let alone = store(&[text("assistant", "Hi"), text("assistant", "there")]);
        let why = Past::read(&alone, 1, 1).expect_err("no question");
        assert!(why.to_string().contains("Nothing comes before"), "{why}");
        assert_eq!(did(&alone, 1, -1).expect("a row")["answer"], "Hi\n\nthere");
    }

    #[test]
    fn what_was_summed_up_is_gone() {
        let mut summary = text("user", "So far: the test was fixed");
        summary["isCompactSummary"] = json!(true);
        let conn = store(&[
            text("user", "Fix it"),
            text("assistant", "Done"),
            summary,
            text("user", "Now the docs"),
            text("assistant", "Yes"),
        ]);
        let ollama = server(vec![(200, lines("OK"))]);
        ask(&conn, &ollama, &at(3)).expect("an answer");
        let asked = ollama.asked().swap_remove(0);
        assert_eq!(
            asked["messages"][1],
            json!({"role": "user", "content": "So far: the test was fixed\n\nNow the docs"})
        );
        assert_eq!(asked["messages"].as_array().map(Vec::len), Some(2));
        assert_eq!(asked.get("tools"), None);
    }

    #[test]
    fn the_oldest_steps_are_shortened_until_it_fits() {
        let long = "x".repeat(3_000);
        let conn = store(&[
            text("user", "Go"),
            call(
                "a",
                "1",
                "Write",
                &json!({"file_path": "a", "content": long}),
            ),
            output("1", "written"),
            call("b", "2", "Read", &json!({"file_path": "a"})),
            output("2", &long),
            call("c", "3", "Read", &json!({"file_path": "b"})),
            output("3", &long),
        ]);
        let ollama = server(vec![(200, lines("OK"))]);
        let small = |context, model: &str| Question {
            context,
            model: Some(model.to_owned()),
            ..at(6)
        };
        let fork = ask(&conn, &ollama, &small(3_200, "small")).expect("an answer");
        assert_eq!(fork["shortened"], 1);
        // One without tools gets it in words. It takes 2,048 tokens at most.
        let fork = ask(&conn, &ollama, &small(3_200, "plain:1b")).expect("an answer");
        assert_eq!(fork["shortened"], 2);
        let asked = ollama.asked().swap_remove(1);
        assert_eq!(asked["options"]["num_ctx"], 2_048);
        assert_eq!(asked.get("tools"), None);
        let said = asked["messages"].to_string();
        assert!(said.contains(r#"[Read {\"file_path\":\"a\"}]"#), "{said}");
        assert!(said.contains(r"[Output of Read]\n[left out]"), "{said}");
        assert!(said.contains(&long), "the newest output stays");

        // What has more tokens than it seems is shortened further.
        let full = json!({"error": "the input length exceeds the context length"});
        let ollama = server(vec![(400, full.to_string()), (200, lines("OK"))]);
        let fork = ask(&conn, &ollama, &small(4_096, "small:latest"));
        assert_eq!(ollama.asked().len(), 0, "it has an answer: {fork:?}");
        let again = Question {
            again: true,
            ..small(4_096, "small")
        };
        let fork = ask(&conn, &ollama, &again).expect("an answer");
        assert_eq!((&fork["shortened"], ollama.asked().len()), (&json!(1), 2));

        let smaller = Question {
            again: true,
            ..small(1_024, "small")
        };
        let why = ask(&conn, &ollama, &smaller).expect_err("too long");
        assert!(why.to_string().contains("--context"), "{why}");
        assert!(matches!(why, ForkError::NotThere(_)));
        assert_eq!(ollama.asked().len(), 2);
    }

    #[test]
    fn without_an_answer_nothing_is_stored() {
        let conn = shop();
        let cut = json!({"message": {"content": "", "thinking": "Hm"}, "done": true,
            "done_reason": "length"});
        let ollama = server(vec![
            (200, cut.to_string()),
            (200, lines(" ")),
            (400, json!({"error": "too long"}).to_string()),
        ]);
        for expected in ["still thinking", "empty answer", "too long"] {
            let why = ask(&conn, &ollama, &at(4))
                .expect_err("no answer")
                .to_string();
            assert!(why.contains(expected), "{why}");
        }
        let far = Question {
            model: Some("far".to_owned()),
            ..at(4)
        };
        let why = ask(&conn, &ollama, &far).expect_err("not here").to_string();
        assert!(why.contains("leave this computer"), "{why}");
        let gone = Question::new("s9", 1);
        assert!(matches!(
            ask(&conn, &ollama, &gone),
            Err(ForkError::NoSession(_))
        ));
        let stopped = fork(&conn, &Server::at(&ollama.base), &at(4), &|| true);
        assert!(matches!(stopped, Err(ForkError::Model(Trouble::Stopped))));
        assert_eq!(stored(&conn, "s1").expect("forks"), Vec::<Value>::new());
    }
}
