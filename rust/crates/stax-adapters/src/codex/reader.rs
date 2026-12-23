//! A log of Codex, line by line.
//!
//! Codex logs what the model says in pieces: a line for each text and each call of
//! a reply, and then one with the tokens of the whole request. The store gets one
//! message for a request. It is kept under the line with the tokens, so that every
//! request is counted once, wherever a reading of the log ended.
//!
//! The messages have the form of Claude Code's log lines, which is the one that
//! the rest of staxtrace reads: a reply with its calls, then a message with what
//! the tools answered. Of an answer the beginning is kept, or the end if the tool
//! failed. Answers are nearly all of these logs.

use std::collections::VecDeque;

use serde_json::{Map, Value, json};

use super::calls::{self, Call};
use super::prompt;
use crate::base::{Record, Speed};
use crate::jsonl::{parse_json, py_bytes_strip};
use crate::pyval::safe_int;

/// What takes the messages of a log.
pub(super) type Out<'a> = &'a mut dyn FnMut(Record);

/// How much of a line tells what it is.
const HEAD: usize = 400;

/// How much is kept of what a tool answers, and of what a failed one does.
const ANSWER: usize = 200;
const FAILURE: usize = 1_000;

/// How many lines with calls may wait for an answer at a time.
const ASKED: usize = 200;

/// What Claude Code logs when the user stops a reply.
const INTERRUPTED: &str = "[Request interrupted by user]";

/// What the lines read so far say about those that follow.
#[derive(Debug, Default)]
pub(super) struct Reader {
    /// The session the log is of.
    id: String,
    /// The session that started it, if it is a sub-agent's.
    parent: Option<String>,
    /// The first line that isn't copied from the log of the session it was started
    /// or continued from.
    own_from: Option<i64>,
    time: String,
    model: Option<String>,
    /// The folder the session works in.
    dir: String,
    counted: Counted,
    /// The request whose tokens haven't come yet, and what came after its reply.
    reply: Reply,
    behind: Vec<Record>,
    is_over: bool,
    /// The calls that haven't ended yet, oldest first.
    asked: VecDeque<Asked>,
    /// Whether the log tells when a command, a change or a call to an MCP server
    /// ends, as it does since 2026.
    tells_ends: bool,
}

/// How the log says what a request took.
#[derive(Debug, Default, PartialEq)]
enum Counted {
    #[default]
    Unknown,
    /// By running totals, which are logged again at times without a new request.
    InTotals(i64),
    /// On a line of its own for each request. There are totals too, but those are
    /// estimates after the history is summed up.
    ByRequest,
}

/// What has been logged of a reply.
#[derive(Debug, Default)]
struct Reply {
    model: Option<String>,
    blocks: Vec<Value>,
    texts: Vec<String>,
    tools: Vec<String>,
    /// The time and the byte of its last line.
    time: String,
    at: i64,
}

/// A line of a reply that calls tools: one, or as many as a script does.
#[derive(Debug)]
struct Asked {
    id: String,
    is_script: bool,
    calls: Vec<Open>,
    /// Whether the line with the answer has come. Commands can run on after it.
    is_answered: bool,
}

#[derive(Debug)]
struct Open {
    id: String,
    call: Call,
    has_ended: bool,
    /// What is known and hasn't been given out.
    answer: Option<Answer>,
}

/// What a tool answered.
#[derive(Debug, Clone, Default, PartialEq)]
struct Answer {
    /// Whether the tool failed, if that is known.
    has_failed: Option<bool>,
    text: String,
    /// How long all of it was.
    size: usize,
}

impl Reader {
    /// Take in the line that begins at byte `at`, and give `out` the messages that
    /// are complete with it. `since` is the last byte whose message was given out
    /// by an earlier reading.
    pub(super) fn line(&mut self, at: i64, line: &[u8], since: i64, out: Out<'_>) {
        if at > 0 && !is_wanted(line) {
            return;
        }
        let Some(Value::Object(mut line)) = parse_json(py_bytes_strip(line)) else {
            return;
        };
        if at == 0 {
            return self.begin(line, out);
        }
        let ordinal = line.get("ordinal").and_then(Value::as_i64);
        if self.own_from.is_some_and(|own| ordinal.unwrap_or(0) < own) {
            return;
        }
        if let Some(time) = line.get("timestamp").and_then(Value::as_str) {
            time.clone_into(&mut self.time);
        }
        let Some(Value::Object(payload)) = line.remove("payload") else {
            // Until late 2025 a line was the item itself.
            return self.item(at, &line, out);
        };
        match text(&line, "type") {
            "response_item" => self.item(at, &payload, out),
            "event_msg" => self.event(at, &payload, since, out),
            "token_usage_record" => {
                self.counted = Counted::ByRequest;
                if let Some(usage) = payload.get("usage").and_then(Value::as_object) {
                    self.spent(at, usage, since, out);
                }
            }
            // The next turn begins.
            "turn_context" => {
                self.is_over = self.is_waiting();
                self.settings(&payload);
            }
            _ => {}
        }
    }

    /// Nothing more is coming: give out the reply whose tokens never came.
    pub(super) fn end(&mut self, out: Out<'_>) {
        if !self.reply.is_empty() {
            let reply = std::mem::take(&mut self.reply);
            out(self.message_of(reply, None));
        }
        self.is_over = false;
        self.behind.drain(..).for_each(out);
    }

    /// Whether a reply is waiting for its tokens.
    pub(super) fn is_waiting(&self) -> bool {
        !self.reply.is_empty()
    }

    /// The first line, which is about the session.
    fn begin(&mut self, mut line: Map<String, Value>, out: Out<'_>) {
        text(&line, "timestamp").clone_into(&mut self.time);
        let about = match line.remove("payload") {
            Some(Value::Object(payload)) => payload,
            _ => line,
        };
        text(&about, "id").clone_into(&mut self.id);
        self.own_from = about
            .get("subagent_history_start_ordinal")
            .and_then(Value::as_i64);
        self.settings(&about);
        let source = about
            .get("source")
            .and_then(|source| source.get("subagent"));
        let source = source.and_then(|source| source.get("thread_spawn")?.as_object());
        let parent = [Some(&about), source].into_iter().flatten();
        let parent = parent.map(|about| text(about, "parent_thread_id"));
        let Some(parent) = parent.into_iter().find(|id| !id.is_empty()) else {
            return;
        };
        // A sub-agent of a sub-agent works for the same session.
        let session =
            Some(text(&about, "session_id")).filter(|id| !id.is_empty() && *id != self.id);
        self.parent = Some(session.unwrap_or(parent).to_owned());
        // What it is told is encrypted. Its name says what it is for.
        let task = text(&about, "agent_path").rsplit('/').next();
        if let Some(task) = task.filter(|task| !task.is_empty()) {
            out(self.said_by_user(0, task.to_owned()));
        }
    }

    fn settings(&mut self, about: &Map<String, Value>) {
        let model = Some(text(about, "model")).filter(|model| !model.is_empty());
        self.model = model.map(str::to_owned).or(self.model.take());
        let dir = Some(text(about, "cwd")).filter(|dir| !dir.is_empty());
        if let Some(dir) = dir {
            dir.clone_into(&mut self.dir);
        }
    }

    /// Something that was said, called or answered.
    fn item(&mut self, at: i64, item: &Map<String, Value>, out: Out<'_>) {
        match text(item, "type") {
            "message" if text(item, "role") == "assistant" => {
                self.continue_reply(at, out);
                let said = prompt::texts(item.get("content")).join("\n");
                if !said.is_empty() {
                    let block = json!({"type": "text", "text": said});
                    self.reply.blocks.push(block);
                    self.reply.texts.push(said);
                }
            }
            "message" if text(item, "role") == "user" => {
                if let Some(typed) = prompt::typed(item.get("content")) {
                    self.is_over = self.is_waiting();
                    let message = self.said_by_user(at, typed);
                    self.follow(message, out);
                }
            }
            kind if kind.ends_with("_output") => self.answer(at, item, out),
            _ => {
                let calls = calls::of_item(item, &self.dir);
                if !calls.is_empty() {
                    self.continue_reply(at, out);
                    self.ask(item, calls);
                }
            }
        }
    }

    /// The reply has one more line, unless it was over: then this begins the next.
    fn continue_reply(&mut self, at: i64, out: Out<'_>) {
        if self.is_over {
            self.end(out);
        }
        self.reply.at = at;
        self.time.clone_into(&mut self.reply.time);
        self.model.clone_into(&mut self.reply.model);
    }

    /// Remember what a line of the reply calls.
    fn ask(&mut self, item: &Map<String, Value>, calls: Vec<Call>) {
        let id = ["call_id", "id"].map(|key| text(item, key));
        let id = id.into_iter().find(|id| !id.is_empty()).unwrap_or_default();
        let mut open = Vec::new();
        for (nth, call) in (1..).zip(calls) {
            let id = if nth == 1 {
                id.to_owned()
            } else {
                format!("{id}.{nth}")
            };
            self.reply.tools.push(call.name.clone());
            self.reply.blocks.push(json!({
                "type": "tool_use", "id": id, "name": call.name, "input": call.input,
            }));
            open.push(Open {
                id,
                call,
                has_ended: false,
                answer: None,
            });
        }
        // What the provider does itself is done with the reply.
        if text(item, "type") != "web_search_call" {
            if self.asked.len() == ASKED {
                self.asked.pop_front();
            }
            self.asked.push_back(Asked {
                id: id.to_owned(),
                is_script: text(item, "type") == "custom_tool_call" && text(item, "name") == "exec",
                calls: open,
                is_answered: false,
            });
        }
    }

    fn event(&mut self, at: i64, event: &Map<String, Value>, since: i64, out: Out<'_>) {
        match text(event, "type") {
            "token_count" if self.counted != Counted::ByRequest => {
                let Some(Value::Object(info)) = event.get("info") else {
                    return;
                };
                let total = info.get("total_token_usage");
                let total = total.and_then(|total| total.get("total_tokens"));
                if let Some(total) = total.and_then(Value::as_i64) {
                    let counted = Counted::InTotals(total);
                    if self.counted == counted {
                        return;
                    }
                    self.counted = counted;
                }
                if let Some(Value::Object(usage)) = info.get("last_token_usage") {
                    self.spent(at, usage, since, out);
                }
            }
            "item_completed" => {
                if let Some(Value::Object(item)) = event.get("item") {
                    self.tells_ends = true;
                    self.ended(at, item, out);
                }
            }
            "turn_aborted" => {
                // A reply that was stopped gets no tokens.
                self.end(out);
                // A sub-agent is stopped by the session that started it.
                if text(event, "reason") == "interrupted" && self.parent.is_none() {
                    out(self.said_by_user(at, INTERRUPTED.to_owned()));
                }
            }
            _ => {}
        }
    }

    /// What the request took, whose reply is logged by now.
    fn spent(&mut self, at: i64, usage: &Map<String, Value>, since: i64, out: Out<'_>) {
        // What was given out by a reading that ended before this line, since nothing
        // more seemed to come.
        let is_known = |seq: i64| seq <= since && since < at;
        let mut reply = std::mem::take(&mut self.reply);
        if is_known(reply.at) {
            reply = Reply::default();
        }
        let usage = Usage::of(usage);
        if !reply.is_empty() || usage != Usage::default() {
            if reply.is_empty() {
                self.time.clone_into(&mut reply.time);
                self.model.clone_into(&mut reply.model);
            }
            reply.at = at;
            out(self.message_of(reply, Some(usage)));
        }
        self.is_over = false;
        // The line with the tokens is longer than there are messages behind it, so
        // each gets a byte of it to be known by.
        let behind = self.behind.drain(..);
        let behind = behind.filter(|message| !is_known(message.seq));
        for (seq, mut message) in (at + 1..).zip(behind) {
            message.uuid = format!("{}:{seq}", self.id);
            message.seq = seq;
            out(message);
        }
    }

    /// Give out a message, after the reply that is still waiting for its tokens.
    fn follow(&mut self, message: Record, out: Out<'_>) {
        if self.is_waiting() {
            self.behind.push(message);
        } else {
            out(message);
        }
    }

    // ── what tools answer ────────────────────────────────────────────────────

    /// A tool has ended. This tells how it went, more than the line with the answer
    /// to the call: a script has one answer for all that it calls, and a command can
    /// run on in the background.
    fn ended(&mut self, at: i64, item: &Map<String, Value>, out: Out<'_>) {
        let has_failed = match text(item, "status") {
            "completed" => Some(false),
            "failed" => Some(true),
            _ => None,
        };
        let id = text(item, "id");
        let blocks = match text(item, "type") {
            "CommandExecution" if text(item, "source") != "unified_exec_interaction" => {
                let command = item.get("command").and_then(Value::as_array);
                let command = command.and_then(|words| words.last()?.as_str());
                let code = item.get("exit_code").and_then(Value::as_i64);
                let answer = Answer::new(has_failed, code, text(item, "aggregated_output"));
                self.answered(id, &["Bash"], command.unwrap_or_default(), answer)
            }
            "FileChange" => {
                let is_error = has_failed == Some(true);
                let output = text(item, if is_error { "stderr" } else { "stdout" });
                let files = item.get("changes").and_then(Value::as_object);
                let files = files.into_iter().flat_map(Map::keys);
                let answer = Answer::new(has_failed, None, output);
                let answered = |file| self.answered(id, &calls::CHANGES, file, answer.clone());
                files.map(String::as_str).flat_map(answered).collect()
            }
            "McpToolCall" => {
                let name = format!("mcp__{}__{}", text(item, "server"), text(item, "tool"));
                let result = item.get("result").or(item.get("error"));
                let output =
                    result.and_then(|result| result.get("content").or(result.get("message")));
                let output = prompt::texts(output).join("\n");
                let answer = Answer::new(has_failed, None, &output);
                self.answered(id, &[&name.replace('.', "_")], "", answer)
            }
            _ => Vec::new(),
        };
        self.tell(at, blocks, out);
    }

    /// Give `answer` to the call it is for, and return it if the line with the answer
    /// has come before.
    ///
    /// The call has the `id`, or it is the last one of a tool among `names` about the
    /// same `subject`. A script may call it more than once, and its text may say only
    /// in part what it calls.
    fn answered(&mut self, id: &str, names: &[&str], subject: &str, answer: Answer) -> Vec<Value> {
        let find = |is_it: &dyn Fn(&Open) -> bool| {
            let mut asked = self.asked.iter().enumerate().rev();
            asked.find_map(|(at, asked)| Some((at, asked.calls.iter().position(is_it)?)))
        };
        let is_tool = |open: &Open| names.contains(&&*open.call.name);
        let is_about = |open: &Open| is_tool(open) && open.call.subject().trim() == subject.trim();
        let found = find(&|open| open.id == id)
            .or_else(|| find(&|open| is_about(open) && !open.has_ended))
            .or_else(|| find(&|open| is_about(open)))
            .or_else(|| find(&|open| is_tool(open) && open.call.subject().contains("${")))
            .or_else(|| find(&|open| open.call.name == "exec"));
        let Some((asked, call)) = found else {
            return Vec::new();
        };
        let asked = &mut self.asked[asked];
        asked.calls[call].take(answer);
        if !asked.is_answered {
            return Vec::new();
        }
        asked.tell()
    }

    /// The line with the answer to a call, or to all of a script's.
    fn answer(&mut self, at: i64, item: &Map<String, Value>, out: Out<'_>) {
        self.is_over = self.is_waiting();
        let id = text(item, "call_id");
        let Some(asked) = self.asked.iter_mut().find(|asked| asked.id == id) else {
            return;
        };
        let (runs_on, answer) = Answer::read(&prompt::texts(item.get("output")).join("\n"));
        asked.is_answered = true;
        asked.conclude(runs_on, answer, self.tells_ends);
        let blocks = asked.tell();
        self.tell(at, blocks, out);
    }

    fn tell(&mut self, at: i64, blocks: Vec<Value>, out: Out<'_>) {
        if !blocks.is_empty() {
            let line = json!({"type": "user", "message": {"role": "user", "content": blocks}});
            let message = self.message(at, "tool", String::new(), line);
            self.follow(message, out);
        }
        let is_open = |asked: &Asked| asked.calls.iter().any(|open| !open.has_ended);
        self.asked
            .retain(|asked| !asked.is_answered || is_open(asked));
    }

    // ── messages ─────────────────────────────────────────────────────────────

    fn said_by_user(&self, at: i64, said: String) -> Record {
        let line = json!({
            "type": "user", "cwd": self.dir, "message": {"role": "user", "content": said},
        });
        self.message(at, "user", said, line)
    }

    fn message_of(&self, reply: Reply, usage: Option<Usage>) -> Record {
        let mut line = json!({
            "type": "assistant",
            "message": {"role": "assistant", "model": reply.model, "content": reply.blocks},
        });
        if let Some(usage) = usage {
            line["message"]["usage"] = usage.to_json();
        }
        let usage = usage.unwrap_or_default();
        Record {
            timestamp: reply.time,
            model: reply.model,
            input_tokens: usage.input,
            output_tokens: usage.output,
            cache_create_tokens: usage.cache_write,
            cache_read_tokens: usage.cache_read,
            tools: reply.tools,
            ..self.message(reply.at, "assistant", reply.texts.join("\n"), line)
        }
    }

    fn message(&self, seq: i64, role: &str, said: String, line: Value) -> Record {
        Record {
            provider: super::NAME.to_owned(),
            session_id: self.parent.as_ref().unwrap_or(&self.id).clone(),
            seq,
            timestamp: self.time.clone(),
            role: role.to_owned(),
            model: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_create_tokens: 0,
            cache_read_tokens: 0,
            content_text: said,
            tools: Vec::new(),
            cwd: Some(self.dir.clone()).filter(|dir| !dir.is_empty()),
            is_sidechain: self.parent.is_some(),
            uuid: format!("{}:{seq}", self.id),
            parent_uuid: None,
            raw: line,
            speed: Speed::Standard,
        }
    }
}

impl Asked {
    /// End the calls that `answer` tells about, which came for the whole line.
    fn conclude(&mut self, runs_on: bool, answer: Answer, tells_ends: bool) {
        if runs_on && (self.is_script || tells_ends) {
            return;
        }
        if !self.is_script {
            let open = self.calls.iter_mut().filter(|open| !open.has_ended);
            open.for_each(|open| open.take(answer.clone()));
            return;
        }
        let has_failed = |answer: &Answer| answer.has_failed == Some(true);
        let mut told = self.calls.iter().filter_map(|open| open.answer.as_ref());
        if has_failed(&answer) && !told.any(has_failed) {
            // It stopped the script at the first call that hasn't ended.
            let open = self.calls.iter().position(|open| !open.has_ended);
            let open = open.unwrap_or(self.calls.len() - 1);
            self.calls[open].take(answer);
            return;
        }
        let is_only_one = self.calls.len() == 1;
        for open in &mut self.calls {
            // The others may run on, and then their end is told.
            if !open.has_ended && !(tells_ends && open.is_told()) {
                open.take(if is_only_one {
                    answer.clone()
                } else {
                    Answer::default()
                });
            }
        }
    }

    /// What is new about the calls, as parts of a message.
    fn tell(&mut self) -> Vec<Value> {
        self.calls.iter_mut().filter_map(Open::tell).collect()
    }
}

impl Open {
    /// Whether the log tells when this ends, if it does so at all.
    fn is_told(&self) -> bool {
        let name = &*self.call.name;
        name == "Bash" || name.starts_with("mcp__") || calls::CHANGES.contains(&name)
    }

    /// Take in an answer. There can be more than one: a script has loops.
    fn take(&mut self, more: Answer) {
        self.has_ended = true;
        let Some(known) = &mut self.answer else {
            self.answer = Some(more);
            return;
        };
        known.size += more.size;
        if more.has_failed == Some(true) && known.has_failed != Some(true) {
            known.text = more.text;
        }
        known.has_failed = known.has_failed.max(more.has_failed);
    }

    /// What is known by now, as a part of a message.
    fn tell(&mut self) -> Option<Value> {
        let answer = self.answer.take()?;
        let mut block = json!({
            "type": "tool_result", "tool_use_id": self.id, "content": answer.text,
        });
        if let Some(has_failed) = answer.has_failed {
            block["is_error"] = has_failed.into();
        }
        if answer.size > answer.text.len() {
            block["size"] = answer.size.into();
        }
        Some(block)
    }
}

impl Reply {
    fn is_empty(&self) -> bool {
        self.at == 0
    }
}

/// Whether anything is read from a line, going by its beginning. The lines that
/// aren't are most of a log: parsing them all takes longer than the rest.
fn is_wanted(line: &[u8]) -> bool {
    let head = &line[..line.len().min(HEAD)];
    let head = match std::str::from_utf8(head) {
        Ok(head) => head,
        Err(cut) => std::str::from_utf8(&head[..cut.valid_up_to()]).unwrap_or_default(),
    };
    let mut kinds = head.split(r#""type":"#).skip(1).map(|rest| {
        let kind = rest.trim_start().strip_prefix('"').unwrap_or_default();
        kind.split('"').next().unwrap_or_default()
    });
    match kinds.next() {
        Some("response_item") => kinds.next() != Some("reasoning"),
        Some("event_msg") => match kinds.next() {
            Some("token_count" | "turn_aborted") => true,
            Some("item_completed") => {
                let known = ["CommandExecution", "FileChange", "McpToolCall"];
                kinds.next().is_none_or(|kind| known.contains(&kind))
            }
            Some(_) => false,
            None => true,
        },
        Some("compacted" | "world_state") => false,
        _ => true,
    }
}

fn text<'a>(fields: &'a Map<String, Value>, key: &str) -> &'a str {
    fields.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// What a request took.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Usage {
    input: i64,
    output: i64,
    cache_write: i64,
    cache_read: i64,
    /// The part of the output that is reasoning.
    reasoning: i64,
}

impl Usage {
    /// OpenAI counts as input what was read from the cache and written to it too,
    /// and as output what the model reasoned.
    fn of(usage: &Map<String, Value>) -> Self {
        let count = |key: &str| safe_int(usage.get(key)).max(0);
        let cache_read = count("cached_input_tokens");
        let cache_write = count("cache_write_input_tokens");
        Self {
            input: (count("input_tokens") - cache_read - cache_write).max(0),
            output: count("output_tokens"),
            cache_write,
            cache_read,
            reasoning: count("reasoning_output_tokens"),
        }
    }

    fn to_json(self) -> Value {
        json!({
            "input_tokens": self.input,
            "output_tokens": self.output,
            "cache_creation_input_tokens": self.cache_write,
            "cache_read_input_tokens": self.cache_read,
            "reasoning_output_tokens": self.reasoning,
        })
    }
}

impl Answer {
    fn new(has_failed: Option<bool>, exit_code: Option<i64>, output: &str) -> Self {
        let has_failed = has_failed.max(exit_code.map(|code| code != 0));
        let mut text = String::new();
        if has_failed == Some(true) {
            // The reason is at the end.
            if let Some(code) = exit_code {
                text = format!("Exit code {code}\n");
            }
            let output = output.trim_end();
            let cut = output.char_indices().rev().nth(FAILURE - 1);
            text += &output[cut.map_or(0, |(at, _)| at)..];
        } else {
            text.extend(output.chars().take(ANSWER));
        }
        let size = output.len();
        Self {
            has_failed,
            text,
            size,
        }
    }

    /// The answer as the model got it: what the tool said, under a few lines about
    /// how it went. And whether the command or the script runs on in the background.
    fn read(text: &str) -> (bool, Self) {
        // Older versions answer in JSON.
        if text.starts_with("{\"output\":")
            && let Some(answer) = parse_json(text.as_bytes())
            && let Some(about) = answer.get("metadata")
        {
            let code = about.get("exit_code").and_then(Value::as_i64);
            let output = answer.get("output").and_then(Value::as_str);
            return (false, Self::new(None, code, output.unwrap_or_default()));
        }
        let first = text.lines().next().unwrap_or_default();
        let is_header = HEADERS.iter().any(|start| first.starts_with(start));
        let (header, output) = match text.split_once("\nOutput:\n") {
            Some(parts) if is_header => parts,
            _ => ("", text),
        };
        let code = header.lines().rev().find_map(|line| {
            let code = ["Process exited with code ", "Exit code: "];
            let code = code.iter().find_map(|start| line.strip_prefix(start))?;
            code.trim().parse().ok()
        });
        // Without a header it is Codex that speaks, and not the tool.
        let has_failed = first == "Script failed"
            || !is_header
                && (first.starts_with("aborted")
                    || first.starts_with("error: ")
                    || first.split([' ', ':']).take(4).any(|word| word == "failed"));
        let runs_on = first.starts_with("Script running")
            || header.contains("\nProcess running with session ID ");
        let has_failed = has_failed.then_some(true);
        (runs_on, Self::new(has_failed, code, output.trim_start()))
    }
}

/// How the lines begin that an answer has above what the tool said.
const HEADERS: [&str; 5] = [
    "Script ",
    "Command: ",
    "Chunk ID: ",
    "Wall time: ",
    "Exit code: ",
];

#[cfg(test)]
mod tests {
    use super::*;

    /// A log line by line, and what is read from it.
    struct Log(Vec<String>);

    impl Log {
        fn of(about: Value) -> Self {
            let first = json!({"timestamp": "2026-10-01T08:00:00Z", "type": "session_meta", "payload": about});
            Self(vec![first.to_string()])
        }

        /// A session in `/srv/shop` whose model is `gpt-6-sol`.
        fn new() -> Self {
            let about = json!({"id": "s1", "cwd": "/srv/shop", "originator": "codex-tui"});
            Self::of(about).line(
                "turn_context",
                json!({"cwd": "/srv/shop", "model": "gpt-6-sol"}),
            )
        }

        fn line(mut self, kind: &str, payload: Value) -> Self {
            let time = format!("2026-10-01T08:00:{:02}Z", self.0.len());
            let ordinal = self.0.len();
            let line = json!({
                "timestamp": time, "ordinal": ordinal, "type": kind, "payload": payload,
            });
            self.0.push(line.to_string());
            self
        }

        fn item(self, item: Value) -> Self {
            self.line("response_item", item)
        }

        fn event(self, event: Value) -> Self {
            self.line("event_msg", event)
        }

        fn message(self, role: &str, text: &str) -> Self {
            let content = json!([{"type": "output_text", "text": text}]);
            self.item(json!({"type": "message", "role": role, "content": content}))
        }

        fn runs(self, id: &str, command: &str) -> Self {
            let given = json!({"cmd": command}).to_string();
            self.item(json!({
                "type": "function_call", "name": "exec_command", "arguments": given, "call_id": id,
            }))
        }

        fn script(self, id: &str, script: &str) -> Self {
            self.item(json!({
                "type": "custom_tool_call", "name": "exec", "input": script, "call_id": id,
            }))
        }

        fn answer(self, id: &str, text: &str) -> Self {
            self.item(json!({"type": "function_call_output", "call_id": id, "output": text}))
        }

        /// A command ends.
        fn ends(self, command: &str, code: i64, output: &str) -> Self {
            let status = if code == 0 { "completed" } else { "failed" };
            self.event(json!({"type": "item_completed", "item": {
                "type": "CommandExecution", "id": "item", "status": status,
                "command": ["/bin/zsh", "-lc", command], "exit_code": code,
                "aggregated_output": output,
            }}))
        }

        /// The tokens of a request. 10 of the input come from the cache.
        fn tokens(self, input: i64, output: i64) -> Self {
            self.line(
                "token_usage_record",
                json!({"usage": {
                    "input_tokens": input, "cached_input_tokens": 10, "output_tokens": output,
                    "reasoning_output_tokens": 3,
                }}),
            )
        }

        /// The tokens as they were logged until September 2026, with `total` so far.
        fn total(self, total: i64, input: i64) -> Self {
            self.event(json!({"type": "token_count", "info": {
                "total_token_usage": {"total_tokens": total},
                "last_token_usage": {"input_tokens": input, "output_tokens": 5},
            }}))
        }

        /// The byte each line begins at.
        fn starts(&self) -> Vec<i64> {
            let ends = self.0.iter().scan(0, |at, line| {
                *at += i64::try_from(line.len()).unwrap() + 1;
                Some(*at)
            });
            [0].into_iter().chain(ends).collect()
        }

        fn read(&self) -> Vec<Record> {
            let mut messages = Vec::new();
            let mut reader = Reader::default();
            for (at, line) in self.starts().into_iter().zip(&self.0) {
                reader.line(at, line.as_bytes(), 0, &mut |message| {
                    messages.push(message)
                });
            }
            reader.end(&mut |message| messages.push(message));
            messages
        }
    }

    /// Who said each message, and what: the text, or the tools it is about.
    fn told(messages: &[Record]) -> Vec<(String, String)> {
        let tell = |message: &Record| {
            let mut told = vec![message.content_text.clone()];
            for block in message.raw["message"]["content"]
                .as_array()
                .into_iter()
                .flatten()
            {
                match block["type"].as_str().unwrap() {
                    "tool_use" => told.push(format!("{} {}", block["name"], block["input"])),
                    "tool_result" => told.push(format!(
                        "{}{} {}",
                        block["tool_use_id"].as_str().unwrap(),
                        if block["is_error"] == true {
                            " failed"
                        } else {
                            ""
                        },
                        block["content"],
                    )),
                    _ => {}
                }
            }
            told.retain(|part| !part.is_empty());
            (message.role.clone(), told.join(" | ").replace('"', ""))
        };
        messages.iter().map(tell).collect()
    }

    fn pairs(told: &[(String, String)]) -> Vec<(&str, &str)> {
        told.iter().map(|(role, told)| (&**role, &**told)).collect()
    }

    #[test]
    fn a_request_is_one_message_kept_under_the_line_with_its_tokens() {
        let log = Log::new()
            .message("user", "What is here?")
            .message("assistant", "I look.")
            .runs("c1", "ls")
            .tokens(100, 20)
            .answer("c1", "shop.py");
        let messages = log.read();
        assert_eq!(
            pairs(&told(&messages)),
            [
                ("user", "What is here?"),
                ("assistant", "I look. | Bash {command:ls}"),
                ("tool", "c1 shop.py"),
            ]
        );
        let reply = &messages[1];
        assert_eq!(reply.seq, log.starts()[5]);
        assert_eq!(reply.uuid, format!("s1:{}", reply.seq));
        assert_eq!(reply.timestamp, "2026-10-01T08:00:04Z");
        assert_eq!(reply.model.as_deref(), Some("gpt-6-sol"));
        assert_eq!(reply.tools, ["Bash"]);
        assert_eq!((reply.input_tokens, reply.cache_read_tokens), (90, 10));
        assert_eq!(reply.output_tokens, 20);
        let usage = &reply.raw["message"]["usage"];
        assert_eq!(usage["reasoning_output_tokens"], 3, "a part of the output");
        assert!(messages.iter().all(|message| message.session_id == "s1"));
        assert!(messages.iter().all(|message| !message.is_sidechain));
        assert_eq!(messages[0].cwd.as_deref(), Some("/srv/shop"));
    }

    #[test]
    fn totals_that_are_logged_again_are_no_new_request() {
        let log = Log::new()
            .message("assistant", "One.")
            .total(105, 100)
            .total(105, 100)
            .message("assistant", "Two.")
            .total(210, 100);
        let inputs = log.read().into_iter().map(|message| message.input_tokens);
        assert_eq!(inputs.collect::<Vec<_>>(), [100, 100]);
    }

    #[test]
    fn totals_say_nothing_once_each_request_has_a_line_of_its_own() {
        let log = Log::new()
            .message("assistant", "One.")
            .tokens(100, 20)
            .total(120, 100)
            .message("assistant", "Two.")
            .tokens(200, 20)
            .total(9_000, 8_000);
        let inputs = log.read().into_iter().map(|message| message.input_tokens);
        assert_eq!(inputs.collect::<Vec<_>>(), [90, 190]);
    }

    #[test]
    fn a_request_that_says_nothing_still_counts() {
        // Codex sums the history up when it gets long.
        let messages = Log::new().tokens(5_000, 400).read();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            (messages[0].input_tokens, messages[0].output_tokens),
            (4_990, 400)
        );
        for info in [
            json!(null),
            json!({"last_token_usage": {"input_tokens": 0}}),
        ] {
            let nothing = json!({"type": "token_count", "info": info});
            assert!(Log::new().event(nothing).read().is_empty());
        }
    }

    #[test]
    fn answers_that_come_before_the_tokens_follow_the_reply() {
        let log = Log::new()
            .runs("c1", "ls")
            .runs("c2", "pwd")
            .answer("c1", "shop.py")
            .answer("c2", "/srv/shop")
            .total(105, 100)
            .message("assistant", "Done.")
            .total(210, 100);
        let messages = log.read();
        assert_eq!(
            pairs(&told(&messages)),
            [
                ("assistant", "Bash {command:ls} | Bash {command:pwd}"),
                ("tool", "c1 shop.py"),
                ("tool", "c2 /srv/shop"),
                ("assistant", "Done."),
            ]
        );
        let tokens = log.starts()[6];
        let seqs: Vec<i64> = messages.iter().map(|message| message.seq).collect();
        assert_eq!(seqs[..3], [tokens, tokens + 1, tokens + 2]);
        assert_eq!(messages[1].uuid, format!("s1:{}", tokens + 1));
        assert_eq!(messages[1].timestamp, "2026-10-01T08:00:04Z");
    }

    #[test]
    fn a_reply_has_the_model_it_was_asked_of() {
        let next = json!({"cwd": "/srv/shop", "model": "gpt-6-luna"});
        let messages = Log::new()
            .message("assistant", "One.")
            .line("turn_context", next)
            .message("assistant", "Two.")
            .tokens(100, 20)
            .read();
        let models = messages.iter().map(|message| message.model.as_deref());
        assert_eq!(
            models.collect::<Vec<_>>(),
            [Some("gpt-6-sol"), Some("gpt-6-luna")]
        );
        assert_eq!(messages[0].input_tokens, 0);
    }

    #[test]
    fn a_stopped_reply_is_kept_and_the_stop_is_told() {
        let stop = json!({"type": "turn_aborted", "reason": "interrupted"});
        let messages = Log::new()
            .message("assistant", "I will delete")
            .event(stop.clone())
            .message("user", "Not that!")
            .read();
        assert_eq!(
            pairs(&told(&messages)),
            [
                ("assistant", "I will delete"),
                ("user", INTERRUPTED),
                ("user", "Not that!"),
            ]
        );
        let replaced = json!({"type": "turn_aborted", "reason": "replaced"});
        assert!(Log::new().event(replaced).read().is_empty());
    }

    #[test]
    fn of_an_answer_the_beginning_is_kept_or_the_end_if_the_tool_failed() {
        let long = format!("{}{}", "a".repeat(1_500), "z".repeat(1_500));
        let failed = format!(
            "Chunk ID: 1\nWall time: 1 seconds\nProcess exited with code 2\nOutput:\n{long}"
        );
        let messages = Log::new()
            .runs("c1", "cat a")
            .runs("c2", "cat b")
            .runs("c3", "true")
            .tokens(100, 20)
            .answer("c1", &long)
            .answer("c2", &failed)
            .answer("c3", "Exit code: 0\nWall time: 0 seconds\nOutput:\n")
            .read();
        let result = |message: &Record| message.raw["message"]["content"][0].clone();
        let worked = result(&messages[1]);
        assert_eq!(worked["content"], "a".repeat(ANSWER));
        assert_eq!(worked["size"], 3_000);
        assert_eq!(worked.get("is_error"), None);
        let failed = result(&messages[2]);
        assert_eq!(
            failed["content"],
            format!("Exit code 2\n{}", "z".repeat(FAILURE))
        );
        assert_eq!(failed["size"], 3_000);
        assert_eq!(failed["is_error"], true);
        assert_eq!(result(&messages[3])["is_error"], false);
    }

    #[test]
    fn a_script_is_told_call_by_call() {
        let script = r#"
            const [a, b] = await Promise.all([
                tools.exec_command({cmd: "cargo test"}), tools.exec_command({cmd: "ls"}),
            ]);
            await tools.update_plan({plan: []});
        "#;
        let messages = Log::new()
            .script("c1", script)
            .tokens(100, 20)
            .ends("ls", 0, "shop.py")
            .ends("cargo test", 101, "1 failed")
            .answer("c1", "Script completed\nWall time 3 seconds\nOutput:\nfine")
            .read();
        assert_eq!(
            pairs(&told(&messages))[1..],
            [(
                "tool",
                "c1 failed Exit code 101\\n1 failed | c1.2 shop.py | c1.3 "
            )]
        );
    }

    #[test]
    fn a_script_that_failed_did_so_at_the_first_call_without_an_end() {
        let script = r#"await tools.exec_command({cmd: "ls"}); await tools.no_such_tool({});"#;
        let messages = Log::new()
            .script("c1", script)
            .tokens(100, 20)
            .ends("ls", 0, "shop.py")
            .answer(
                "c1",
                "Script failed\nWall time 0 seconds\nOutput:\nno_such_tool is not a function",
            )
            .read();
        assert_eq!(
            pairs(&told(&messages))[1..],
            [(
                "tool",
                "c1 shop.py | c1.2 failed no_such_tool is not a function"
            )]
        );
    }

    #[test]
    fn a_command_is_answered_when_it_ends_though_the_call_was_before() {
        let running =
            "Chunk ID: 1\nWall time: 10 seconds\nProcess running with session ID 7\nOutput:\n";
        let messages = Log::new()
            .script("c1", r#"text(await tools.exec_command({cmd: "make"}));"#)
            .runs("c2", "make check")
            .tokens(100, 20)
            .ends("true", 0, "")
            .answer(
                "c1",
                "Script completed\nWall time 1 seconds\nOutput:\nstarted",
            )
            .answer("c2", running)
            .ends("make check", 2, "no rule")
            .message("assistant", "Still building.")
            .tokens(100, 20)
            .ends("make", 0, "built")
            .ends("make", 0, "built")
            .read();
        assert_eq!(
            pairs(&told(&messages))[1..],
            [
                ("tool", "c2 failed Exit code 2\\nno rule"),
                ("assistant", "Still building."),
                ("tool", "c1 built"),
            ]
        );
    }

    #[test]
    fn without_word_of_their_end_calls_are_answered_by_the_line_of_the_script() {
        // As it was logged until 2026.
        let messages = Log::new()
            .script("c1", r#"await tools.exec_command({cmd: "make"});"#)
            .runs("c2", "ls")
            .tokens(100, 20)
            .answer(
                "c1",
                "Script completed\nWall time 1 seconds\nOutput:\nbuilt",
            )
            .answer(
                "c2",
                r#"{"output":"no such folder","metadata":{"exit_code":2}}"#,
            )
            .answer("c3", "of a call that was never seen")
            .read();
        assert_eq!(
            pairs(&told(&messages))[1..],
            [
                ("tool", "c1 built"),
                ("tool", "c2 failed Exit code 2\\nno such folder"),
            ]
        );
    }

    #[test]
    fn codex_says_itself_that_a_call_did_not_work() {
        let has_failed = |text: &str| Answer::read(text).1.has_failed;
        for text in [
            "aborted by user after 3.2s",
            "error: no such thread",
            "write_stdin failed: stdin is closed",
            "apply_patch verification failed: no such line",
            "failed to parse function arguments: missing field `cmd`",
            "Script failed\nWall time 0 seconds\nOutput:\nReferenceError",
            "Exit code: 1\nWall time: 0 seconds\nOutput:\n",
            "Command: for f in a b\ndo cat $f\ndone\nChunk ID: 2\nProcess exited with code 1\nOutput:\n",
        ] {
            assert_eq!(has_failed(text), Some(true), "{text}");
        }
        for text in [
            "",
            "Script completed\nWall time 0 seconds\nOutput:\nerror: printed by the script",
            "{\"output\":\"x\"",
        ] {
            assert_eq!(has_failed(text), None, "{text}");
        }
        let text = "Exit code: 0\nWall time: 0 seconds\nOutput:\nProcess exited with code 1";
        assert_eq!(has_failed(text), Some(false));
    }

    #[test]
    fn a_sub_agent_works_for_the_session_that_started_it() {
        let about = json!({
            "id": "a2", "session_id": "s1", "parent_thread_id": "a1", "cwd": "/srv/shop",
            "agent_path": "/root/review/check_prices", "subagent_history_start_ordinal": 4,
        });
        let log = Log::of(about)
            .message("user", "What the session was asked")
            .message("assistant", "What it said")
            .tokens(100, 20)
            .message("assistant", "The prices are right.")
            .tokens(200, 20)
            .event(json!({"type": "turn_aborted", "reason": "interrupted"}));
        let messages = log.read();
        assert_eq!(
            pairs(&told(&messages)),
            [
                ("user", "check_prices"),
                ("assistant", "The prices are right.")
            ]
        );
        assert!(messages.iter().all(|message| message.is_sidechain));
        assert!(messages.iter().all(|message| message.session_id == "s1"));
        assert_eq!(messages[0].seq, 0);
        assert_eq!(messages[1].uuid, format!("a2:{}", log.starts()[5]));

        // Its first line could also say it like this.
        let source = json!({"subagent": {"thread_spawn": {"parent_thread_id": "s1"}}});
        let about = json!({"id": "a1", "session_id": "a1", "source": source});
        let messages = Log::of(about)
            .message("assistant", "Hello.")
            .tokens(20, 1)
            .read();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            (&*messages[0].session_id, messages[0].is_sidechain),
            ("s1", true)
        );
    }

    #[test]
    fn lines_without_a_wrapper_are_items() {
        let mut log = Log(vec![
            r#"{"id":"s1","timestamp":"2025-08-01T08:00:00Z","instructions":null}"#.to_owned(),
        ]);
        for item in [
            json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Hi"}]}),
            json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Hello."}]}),
            json!({"type": "function_call", "name": "shell", "call_id": "c1",
                "arguments": r#"{"command":["bash","-lc","ls"]}"#}),
            json!({"type": "function_call_output", "call_id": "c1", "output": "shop.py"}),
            json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]}),
        ] {
            log.0.push(item.to_string());
        }
        let messages = log.read();
        assert_eq!(
            pairs(&told(&messages)),
            [
                ("user", "Hi"),
                ("assistant", "Hello. | Bash {command:ls}"),
                ("tool", "c1 shop.py"),
                ("assistant", "Done."),
            ]
        );
        assert!(
            messages
                .iter()
                .all(|message| message.timestamp == "2025-08-01T08:00:00Z")
        );
        assert!(messages.windows(2).all(|two| two[0].seq < two[1].seq));
    }

    #[test]
    fn lines_that_are_damaged_or_unknown_are_passed_over() {
        let mut log = Log::new().message("assistant", "Still here.");
        for line in [
            r#"[1, 2, 3]"#,
            r#""just a text""#,
            r#"{"type":"response_item","payload":"garbage"}"#,
            r#"{"type":"event_msg","payload":[1,2]}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"ty"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1,"output_tokens":Infinity}}}}"#,
            r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"rules"}]}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":"garbage","cached_input_tokens":[1],"output_tokens":9}}}}"#,
        ] {
            log.0.push(line.to_owned());
        }
        let messages = log.read();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content_text, "Still here.");
        assert_eq!(
            (messages[0].input_tokens, messages[0].output_tokens),
            (0, 9)
        );
    }

    #[test]
    fn calls_that_are_never_answered_are_forgotten_in_time() {
        let mut reader = Reader::default();
        for nth in 0..ASKED + 5 {
            let line = json!({"type": "response_item", "payload": {
                "type": "function_call", "name": "sleep", "arguments": "{}", "call_id": nth.to_string(),
            }});
            let at = 1 + i64::try_from(nth).unwrap();
            reader.line(at, line.to_string().as_bytes(), 0, &mut |_| {});
        }
        assert_eq!(reader.asked.len(), ASKED);
    }
}
