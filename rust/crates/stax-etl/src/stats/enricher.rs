//! Port of `python-legacy: stats/enricher.py`.
//!
//! Two consumers with very different appetites share this builder:
//!
//! * `project_mart`'s second pass (wave 3) reads eight `Record` fields and one
//!   predicate over `model`, across every message on the store.
//! * `aggregator.summarise` (wave 5, RS-3-062) reads all nineteen, plus the
//!   whole `Interaction` chain, for one project at a time.
//!
//! # What a record keeps
//!
//! A project can hold hundreds of thousands of messages and over a gigabyte of
//! log lines, and every record of it is in memory at once. So a record keeps
//! what its reader needs and no more, which is what [`Detail`] says, and no
//! record keeps the log line it came from. Text that repeats on every record of
//! a project (the session, the provider) is stored once and shared.
//!
//! # What is still not ported
//!
//! Step 5 (`scan_sessions`) builds `EnrichedDataset.sessions`, a
//! `dict[str, SessionMeta]`. Neither `summarise` nor `formatter.to_dicts` nor
//! the mart path reads it — `_SessionsCollector` recomputes the same fold from
//! `records` — so it is not built here. It is a pure fold and can be added
//! without touching anything else.
//!
//! # Ordering is the contract
//!
//! `group_interactions` sorts by `timestamp or ""` with Python's *stable*
//! `sorted`, and the interaction chain it builds depends on the order of
//! equal-timestamp records. `slice::sort_by` is stable too, and the input order
//! is the SQL row order — which is why both `_refresh_message_dims`' query and
//! `build_enriched_dataset`'s keep their `ORDER BY m.timestamp` exactly as
//! Python wrote them.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use stax_adapters::claude::is_request_copy;
use stax_core::prompt::is_typed;

use super::classifier::{INTERRUPT_API, INTERRUPT_PREFIX, RawEntry, TaggedEntry, tag_one};
use super::pytext::{py_char_prefix, py_lstrip, py_str, py_strip, py_truthy};
use super::sha256;
use crate::pricing::{CostBreakdown, PricingEngine, Tokens};
use crate::replies::kept_for_an_hour;

/// How much of each entry to keep. Each level keeps what the one before it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detail {
    /// Counting: a prompt's first 64 characters (its identity), and tools
    /// reduced to their dedup key.
    Lean,
    /// Statistics: whole prompts and the tools' names. Not the text of replies
    /// and tool results, nor what the tools were called with: the aggregator
    /// asks a few yes/no questions of those, answered while the message is read.
    Stats,
    /// Showing messages: everything the message list prints.
    Full,
}

/// `enricher._usage_from`'s result, plus the optional `reasoning` overlay.
///
/// Python's `tokens` is a `dict[str, int]` whose **key order is observable**:
/// it reaches the wire in `overview.total_tokens`, `session_costs[].tokens`,
/// `command_costs[].tokens`, `token_composition.*` and `daily_stats[].tokens`,
/// and `json.dumps` writes a dict in insertion order. `_usage_from` always
/// inserts the same four keys in `_TOKEN_FIELDS` order and `_parse_entry`
/// appends `reasoning` after them, so the order is fixed and a struct models it
/// exactly — see [`TokenBag::to_json`].
///
/// `touched` is not decoration: `Counter()` that never saw a record serialises
/// as `{}`, not as four zeros, and `_CommandCostCollector` hits that case for
/// every interaction with no responses and no tool results.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenBag {
    /// Whether any record has contributed. A fresh `Counter()` has not.
    pub touched: bool,
    /// `usage.input_tokens`.
    pub input: i64,
    /// `usage.output_tokens`.
    pub output: i64,
    /// `usage.cache_creation_input_tokens`.
    pub cache_creation: i64,
    /// `usage.cache_read_input_tokens`.
    pub cache_read: i64,
    /// The part of `cache_creation` that stays for an hour. Not in
    /// [`TokenBag::to_json`]: it only has a price of its own.
    pub cache_creation_1h: i64,
    /// The attribution-only reasoning subset of `output`, present only when a
    /// contributing record carried a separable count.
    pub reasoning: Option<i64>,
}

impl TokenBag {
    /// The four-key shape `_usage_from` always returns.
    #[must_use]
    pub fn quad(input: i64, output: i64, cache_creation: i64, cache_read: i64) -> Self {
        Self {
            touched: true,
            input,
            output,
            cache_creation,
            cache_read,
            cache_creation_1h: 0,
            reasoning: None,
        }
    }

    /// `for k, v in other.items(): self[k] += v`.
    pub fn add(&mut self, other: &Self) {
        if !other.touched {
            return;
        }
        self.touched = true;
        self.input += other.input;
        self.output += other.output;
        self.cache_creation += other.cache_creation;
        self.cache_read += other.cache_read;
        self.cache_creation_1h += other.cache_creation_1h;
        // A key once present in a Counter stays present, so `reasoning` is
        // `Some` if EITHER side had it.
        if self.reasoning.is_some() || other.reasoning.is_some() {
            self.reasoning = Some(self.reasoning.unwrap_or(0) + other.reasoning.unwrap_or(0));
        }
    }

    /// `dict(counter)` — the four keys in `_TOKEN_FIELDS` order, `reasoning`
    /// last, and `{}` when nothing was ever added.
    #[must_use]
    pub fn to_json(self) -> Value {
        let mut map = serde_json::Map::new();
        if !self.touched {
            return Value::Object(map);
        }
        map.insert("input".into(), self.input.into());
        map.insert("output".into(), self.output.into());
        map.insert("cache_creation".into(), self.cache_creation.into());
        map.insert("cache_read".into(), self.cache_read.into());
        if let Some(reasoning) = self.reasoning {
            map.insert("reasoning".into(), reasoning.into());
        }
        Value::Object(map)
    }

    /// The counts that are billed; `reasoning` is a part of `output`.
    #[must_use]
    pub fn billed(self) -> Tokens {
        Tokens::new(
            self.input,
            self.output,
            self.cache_creation,
            self.cache_read,
        )
        .with_1h(self.cache_creation_1h)
    }
}

/// The `{"name", "id", "input"}` dict `_tools_from` builds, kept whole.
///
/// Present only on [`Detail::Full`] builds. `input` is the expensive field —
/// on a `Write` call it is the entire file body — and the mart path reads
/// nothing from any of the three.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolBlock {
    /// `blk.get("name", "Unknown")`.
    pub name: Value,
    /// `blk.get("id", "")`.
    pub id: Value,
    /// `blk.get("input", {})`. `Null` below [`Detail::Full`].
    pub input: Value,
    /// Whether this call searched files, worked out while `input` was at hand.
    /// `None` on [`Detail::Full`] builds, which still have the `input`.
    pub searched: Option<bool>,
}

/// One tool-use block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRef {
    /// A key that compares equal exactly when Python's set membership would.
    ///
    /// Tagged by JSON type so a string `"5"` and a number `5` stay distinct the
    /// way two Python dict keys would. `None` when Python's `t.get("id", "")`
    /// would be falsy — those blocks are never deduplicated and every
    /// occurrence counts.
    pub id_key: Option<String>,
    /// The call itself, above [`Detail::Lean`]. Shared, because a command's
    /// `tools_used` lists the same calls its replies do.
    pub block: Option<Arc<ToolBlock>>,
}

impl ToolRef {
    /// `t.get("name", "?")` as a dict key / display string.
    ///
    /// `_tools_from` always writes a `name` (defaulting to `"Unknown"`), so the
    /// `"?"` fallback in `_ToolCostCollector` / `_RetryCollector` /
    /// `_SessionEfficiencyCollector` is unreachable for records built here —
    /// it is reachable only through `recompute_tz_stats`' `_DictProxy`, which
    /// is not on this path. The fallback is kept anyway, for lean builds.
    #[must_use]
    pub fn name_key(&self) -> String {
        match &self.block {
            Some(b) => super::aggregator::py_dict_key(&b.name),
            None => "?".to_string(),
        }
    }

    /// `t.get("name")` under Python truthiness — the `if nm:` guard in
    /// `_ErrorCostCollector.result`.
    #[must_use]
    pub fn name_if_truthy(&self) -> Option<String> {
        let b = self.block.as_ref()?;
        py_truthy(&b.name).then(|| super::aggregator::py_dict_key(&b.name))
    }
}

/// One fully-parsed log entry (`enricher.Record`).
#[derive(Debug, Clone)]
pub struct Record {
    /// `te.session_id`.
    pub session_id: Arc<str>,
    /// The sub-agent of the session that wrote the line, if it was one.
    pub agent: Option<Arc<str>>,
    /// `te.kind`.
    pub kind: &'static str,
    /// `raw.get("timestamp", "")`.
    pub timestamp: String,
    /// `msg.get("model", "N/A") if msg else "N/A"` — kept as the wire value,
    /// because `_ModelsCollector` uses it as a dict KEY and the formatter
    /// echoes it, and neither coerces.
    pub model: Value,
    /// `_text_from(raw)` — the flattening extraction, not the classifier's.
    ///
    /// Below [`Detail::Full`] only a prompt has it (see [`Record::is_prompt`]),
    /// and under [`Detail::Lean`] only its first 64 chars, the interaction key's
    /// material. What else is asked of the text is worked out from all of it
    /// before it is dropped: the three `content_…` fields below.
    pub content: String,
    /// `_is_interrupt_text(content)` over the FULL text — an interruption
    /// marker opens it.
    pub content_is_interrupt: bool,
    /// `content.strip() == INTERRUPT_API` over the FULL text — an aborted-request
    /// turn. See [`Record::cuts_short`].
    pub content_is_api_abort: bool,
    /// The FULL text opens, after white space, with `Error` or `failed`.
    pub content_opens_with_error: bool,
    /// `_usage_from(msg)` plus the `reasoning` overlay.
    pub tokens: TokenBag,
    /// `_tools_from(msg)`.
    pub tools: Vec<ToolRef>,
    /// `te.is_error`.
    pub is_error: bool,
    /// `te.error_category`.
    pub error_category: Option<String>,
    /// The `tool_use_id` of every failed `tool_result` block, as dict keys.
    /// Empty under [`Detail::Lean`].
    pub failed_tool_ids: Vec<String>,
    /// `te.is_interruption`.
    pub is_interruption: bool,
    /// `_has_result_block(msg)`.
    pub has_tool_result: bool,
    /// Of a line in the user's name: the user wrote what it says.
    pub typed: bool,
    /// The fields only the message list prints, on [`Detail::Full`] builds.
    pub wire: Option<Box<Wire>>,
    /// `te.provider`.
    pub provider: Arc<str>,
    /// `_speed_from(msg)` — `"fast"` or `"standard"`.
    pub speed: &'static str,
    /// Python's `rec.model and rec.model != "N/A"`, precomputed.
    pub model_named: bool,
    /// `messages.id`, or 0 for an entry that did not come from the store.
    pub row_id: i64,
    /// Where SQLite sorts the row's own `timestamp` column: NULL (0) before
    /// empty (1) before a time (2). See [`Builder::finish_in_time_order`].
    time_rank: u8,
    /// The time of the reply's last line, if it was logged on several.
    last_line: Option<Box<str>>,
    /// A further line of a reply that has its own record. Only
    /// [`Detail::Full`] has those.
    pub further: bool,
}

/// The parts of a log line that identify it, passed through to the message list
/// exactly as the agent wrote them.
#[derive(Debug, Clone, Default)]
pub struct Wire {
    /// `raw.get("uuid", "")`.
    pub uuid: Value,
    /// `raw.get("parentUuid")` — `null` when absent, which is what Python's
    /// bare `.get` returns and what the formatter emits.
    pub parent_uuid: Value,
    /// `raw.get("isSidechain", False)`.
    pub is_sidechain: Value,
    /// `msg.get("id", "") if msg else ""`.
    pub message_id: Value,
    /// `raw.get("cwd", "")`.
    pub cwd: Value,
}

impl Record {
    /// A turn the user typed, which starts an interaction. The other lines in the
    /// user's name are a tool's result, the agent's note that it was stopped, or
    /// text that the agent, a hook or another agent wrote.
    #[must_use]
    pub fn is_prompt(&self) -> bool {
        self.typed && self.kind == "user" && !self.content_is_interrupt
    }

    /// It says that the reply to the session's last prompt was cut short: the
    /// agent's note in the user's name, or a request to the model that was aborted.
    /// What a sub-agent asked for can be, with the session going on.
    #[must_use]
    pub fn cuts_short(&self) -> bool {
        match self.kind {
            "user" => self.content_is_interrupt && !self.has_tool_result,
            "assistant" => self.content_is_api_abort && self.agent.is_none(),
            _ => false,
        }
    }

    /// The order of what each agent of a session did, one after the other.
    #[must_use]
    pub fn by_agent(&self, other: &Self) -> std::cmp::Ordering {
        (&self.agent, &self.timestamp).cmp(&(&other.agent, &other.timestamp))
    }

    /// Whether the row's own `timestamp` column held a time.
    #[must_use]
    pub fn is_timed(&self) -> bool {
        self.time_rank == 2
    }

    /// When the last line of it was logged.
    #[must_use]
    pub fn ended(&self) -> &str {
        self.last_line.as_deref().unwrap_or(&self.timestamp)
    }

    /// What `ORDER BY timestamp` sorts the row by. Only a row with a time of its
    /// own is ordered by it: for the others, [`Record::timestamp`] came from the
    /// payload.
    fn time_key(&self) -> (u8, &str) {
        let time = if self.is_timed() { &self.timestamp } else { "" };
        (self.time_rank, time)
    }

    /// Take in a further line of the same reply, which is there from its earliest
    /// line to its latest.
    fn absorb(&mut self, mut line: Self) {
        if line.time_key() < self.time_key() {
            std::mem::swap(&mut self.timestamp, &mut line.timestamp);
            self.time_rank = line.time_rank;
        }
        if *line.timestamp > *self.ended() {
            self.last_line = Some(line.timestamp.into());
        }
        self.tokens.add(&line.tokens);
        self.tools.extend(line.tools);
        self.is_error |= line.is_error;
        self.error_category = self.error_category.take().or(line.error_category);
        self.is_interruption |= line.is_interruption;
        self.content_is_interrupt |= line.content_is_interrupt;
        self.content_is_api_abort |= line.content_is_api_abort;
        self.content_opens_with_error |= line.content_opens_with_error;
        if line.model_named && !self.model_named {
            self.model_named = true;
            self.model = line.model;
        }
    }

    /// A reply of a model the log names. Nothing else costs anything.
    #[must_use]
    pub fn is_reply(&self) -> bool {
        self.kind == "assistant" && self.model_named
    }

    /// What the record cost, at its model's price on its day. It is one request.
    #[must_use]
    pub fn cost(&self, engine: &PricingEngine) -> CostBreakdown {
        self.cost_of(engine, &self.tokens.billed())
    }

    /// What `tokens` would have cost in this record's place.
    #[must_use]
    pub fn cost_of(&self, engine: &PricingEngine, tokens: &Tokens) -> CostBreakdown {
        match self.model.as_str() {
            Some(model) if self.is_reply() => {
                engine.request_cost(tokens, model, self.speed, &self.timestamp)
            }
            _ => CostBreakdown::default(),
        }
    }
}

/// A user prompt and everything that followed until the next prompt
/// (`enricher.Interaction`).
///
/// `command`, `responses` and `tool_results` are indices into
/// [`EnrichedDataset::records`] rather than owned `Record`s: Python holds
/// references into the same list, and cloning a `Record` here would duplicate
/// every `raw_data` blob a `Full` build carries.
#[derive(Debug, Clone)]
pub struct Interaction {
    /// `sha256(f"{timestamp}|{content[:64]}").hexdigest()[:16]`.
    pub interaction_id: String,
    /// The unhashed material behind [`Interaction::interaction_id`] — the
    /// literal key `_command_analysis` builds its lookup table on, and the
    /// identity this port deduplicates by. See [`build_with`].
    pub key: String,
    /// Index of the command record.
    pub command: usize,
    /// Indices of the assistant records in this chain.
    pub responses: Vec<usize>,
    /// Indices of the tool-result records in this chain.
    pub tool_results: Vec<usize>,
    /// `rec.session_id` of the command.
    pub session_id: Arc<str>,
    /// `rec.timestamp` of the command.
    pub start_time: String,
    /// The latest assistant timestamp seen, seeded from the command's.
    pub end_time: String,
    /// The last named model any response carried, else `"N/A"`.
    pub model: Value,
    /// `len(tools_used)` after dedup.
    pub tool_count: usize,
    /// How many replies `responses` are.
    pub assistant_steps: usize,
    /// Never set by the builder — Python's field defaults to `False` and
    /// nothing assigns it. Carried so the shape is not silently narrower.
    pub is_continuation: bool,
    /// Accumulated `tools_used`, deduplicated by step 4.
    pub tools_used: Vec<ToolRef>,
    /// Whether a sub-agent was started: `Agent`, once called `Task`.
    pub has_task_tool: bool,
}

/// `enricher.EnrichedDataset` (without `sessions` — see the module docs).
#[derive(Debug, Default)]
pub struct EnrichedDataset {
    /// Every record, in input order.
    pub records: Vec<Record>,
    /// The deduplicated interaction chains.
    pub interactions: Vec<Interaction>,
}

/// `enricher.build`, mart-path detail. See [`build_with`].
#[must_use]
pub fn build<I: IntoIterator<Item = TaggedEntry>>(tagged: I) -> EnrichedDataset {
    build_with(tagged, Detail::Lean)
}

/// `enricher.build`, aggregator detail. See [`build_with`].
#[must_use]
pub fn build_detailed<I: IntoIterator<Item = TaggedEntry>>(tagged: I) -> EnrichedDataset {
    build_with(tagged, Detail::Full)
}

/// `enricher.build` — steps 1, 2, 3 and 4 (see the module docs for 5).
///
/// # The one deliberate substitution
///
/// Python identifies an interaction by the truncated SHA-256 in
/// [`Interaction::interaction_id`] and *deduplicates* on it, while
/// `_command_analysis` looks interactions up by the *unhashed* material. This
/// port computes the id (it reaches the wire in five places) but keys the
/// dedup map on the material, which is the same partition of the input unless
/// two distinct materials collide in 64 bits of SHA-256 — at which point Python
/// merges two unrelated interactions and this port does not. The wave-3
/// full-row diff over the live store is the evidence that no such collision
/// exists there.
///
/// `tagged` may be a lazy iterator: step 1 consumes it one entry at a time and
/// keeps only the [`Record`], so a caller that streams rows from the store
/// never holds more than one payload. A `Vec` still works as before.
#[must_use]
pub fn build_with<I: IntoIterator<Item = TaggedEntry>>(
    tagged: I,
    detail: Detail,
) -> EnrichedDataset {
    let mut builder = Builder::new(detail);
    for entry in tagged {
        builder.push_tagged(entry);
    }
    builder.finish()
}

/// Builds a dataset one entry at a time. Each payload is reduced to its record
/// and dropped before the next is read, so a project never sits in memory as
/// parsed JSON.
///
/// Claude Code logs a reply on a line for each thing in it: what it thought,
/// what it said, every tool it called. They are one record here, in the place
/// of the first. Only [`Detail::Full`], which is there to show what was logged,
/// keeps the lines apart.
pub struct Builder {
    detail: Detail,
    records: Vec<Record>,
    names: HashSet<Arc<str>>,
    by_line: bool,
    /// Where the record of each reply is, by its session and id.
    replies: HashMap<(Arc<str>, String), usize>,
}

impl Builder {
    /// An empty dataset to be.
    #[must_use]
    pub fn new(detail: Detail) -> Self {
        Self::with_capacity(detail, 0)
    }

    /// [`Builder::new`] with room for `records`.
    #[must_use]
    pub fn with_capacity(detail: Detail, records: usize) -> Self {
        Self {
            detail,
            records: Vec::with_capacity(records),
            names: HashSet::new(),
            by_line: detail == Detail::Full,
            replies: HashMap::new(),
        }
    }

    /// Keep the lines of a reply apart whatever the detail.
    pub(super) fn line_by_line(mut self) -> Self {
        self.by_line = true;
        self
    }

    /// Classify an entry and keep its record. A copy of a request that an
    /// earlier build stored as a message has none: see
    /// [`stax_adapters::claude::REQUEST_COPY`].
    pub fn push(&mut self, entry: RawEntry) {
        if !is_request_copy(&entry.payload) {
            self.push_tagged(tag_one(entry));
        }
    }

    /// [`Builder::push`] for a `messages` row: `timestamp` is the row's column.
    pub fn push_row(&mut self, row_id: i64, timestamp: Option<&str>, entry: RawEntry) {
        let kept = self.records.len();
        self.push(entry);
        if let Some(record) = self.records.get_mut(kept) {
            record.row_id = row_id;
            record.time_rank = match timestamp {
                None => 0,
                Some("") => 1,
                Some(_) => 2,
            };
        }
    }

    fn push_tagged(&mut self, entry: TaggedEntry) {
        let session_id = self.shared(&entry.session_id);
        let provider = self.shared(&entry.provider);
        let agent = sub_agent(&entry.payload).map(|id| self.shared(id));
        let reply = (entry.kind == "assistant")
            .then(|| entry.payload.pointer("/message/id"))
            .flatten()
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let mut record = parse_entry(entry, self.detail, Arc::clone(&session_id), provider);
        record.agent = agent;
        if let Some(reply) = reply {
            match self.replies.entry((session_id, reply)) {
                Entry::Vacant(new) => {
                    new.insert(self.records.len());
                }
                Entry::Occupied(_) if self.by_line => record.further = true,
                Entry::Occupied(first) => return self.records[*first.get()].absorb(record),
            }
        }
        self.records.push(record);
    }

    fn shared(&mut self, text: &str) -> Arc<str> {
        if let Some(known) = self.names.get(text) {
            return Arc::clone(known);
        }
        let new: Arc<str> = Arc::from(text);
        self.names.insert(Arc::clone(&new));
        new
    }

    /// The dataset, its records in the order they were pushed.
    #[must_use]
    pub fn finish(self) -> EnrichedDataset {
        assemble(self.records)
    }

    /// The dataset, its records as `ORDER BY timestamp` returns the rows. Rows
    /// with equal timestamps stay in the order they were pushed.
    #[must_use]
    pub fn finish_in_time_order(self) -> EnrichedDataset {
        assemble(self.in_time_order())
    }

    /// The records alone, as [`Builder::finish_in_time_order`] orders them.
    pub(crate) fn in_time_order(mut self) -> Vec<Record> {
        self.records.sort_by(|a, b| a.time_key().cmp(&b.time_key()));
        self.records
    }
}

/// The dataset of records that are already in order.
pub(crate) fn assemble(records: Vec<Record>) -> EnrichedDataset {
    let interactions = deduplicate(group(&records), &records);
    EnrichedDataset {
        records,
        interactions,
    }
}

/// Step 2, `group_interactions`: each prompt with the replies and tool results
/// that follow it in its session, those of sub-agents included. Two prompts with
/// the same time and text are still two here.
pub(super) fn group(records: &[Record]) -> Vec<Interaction> {
    let mut order: Vec<usize> = (0..records.len()).collect();
    // Python: `sorted(self.records, key=lambda r: r.timestamp or "")`, stable.
    order.sort_by(|&a, &b| records[a].timestamp.cmp(&records[b].timestamp));

    let mut interactions: Vec<Interaction> = Vec::new();
    // Where the last one of each session is. Several sessions can run at once.
    let mut active: HashMap<&str, usize> = HashMap::new();
    for i in order {
        let rec = &records[i];
        if rec.is_prompt() {
            active.insert(&rec.session_id, interactions.len());
            let key = interaction_key(rec);
            interactions.push(Interaction {
                interaction_id: sha256::hexdigest(key.as_bytes())[..16].to_string(),
                key,
                command: i,
                responses: Vec::new(),
                tool_results: Vec::new(),
                session_id: rec.session_id.clone(),
                start_time: rec.timestamp.clone(),
                end_time: rec.timestamp.clone(),
                model: Value::String("N/A".to_string()),
                tool_count: 0,
                assistant_steps: 0,
                is_continuation: false,
                tools_used: Vec::new(),
                has_task_tool: false,
            });
            continue;
        }
        let Some(&at) = active.get(&*rec.session_id) else {
            continue;
        };
        let act = &mut interactions[at];
        if rec.kind == "assistant" {
            act.responses.push(i);
            if rec.model_named && (rec.agent.is_none() || act.model.as_str() == Some("N/A")) {
                act.model = rec.model.clone();
            }
            act.tools_used.extend(rec.tools.iter().cloned());
            if *rec.ended() > *act.end_time {
                act.end_time = rec.ended().to_owned();
            }
        } else if rec.has_tool_result {
            act.tool_results.push(i);
        }
    }
    interactions
}

/// Steps 3 and 4: one interaction per key, its tools counted once each.
fn deduplicate(interactions: Vec<Interaction>, records: &[Record]) -> Vec<Interaction> {
    // step 3 — deduplicate_interactions (insertion-ordered, first-wins on ties)
    let mut keys: Vec<String> = Vec::new();
    let mut best: std::collections::HashMap<String, Interaction> = std::collections::HashMap::new();
    for ix in interactions {
        match best.remove(&ix.key) {
            None => {
                keys.push(ix.key.clone());
                best.insert(ix.key.clone(), ix);
            }
            Some(prev) => {
                // `(ix, prev) if len(ix.responses) > len(prev.responses) else (prev, ix)`
                let (mut winner, loser) = if ix.responses.len() > prev.responses.len() {
                    (ix, prev)
                } else {
                    (prev, ix)
                };
                absorb_tools(&mut winner, &loser);
                best.insert(winner.key.clone(), winner);
            }
        }
    }
    let mut interactions: Vec<Interaction> =
        keys.into_iter().filter_map(|k| best.remove(&k)).collect();

    // step 4 — finalise_tools
    for ix in &mut interactions {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut deduped: Vec<ToolRef> = Vec::with_capacity(ix.tools_used.len());
        for t in ix.tools_used.drain(..) {
            if let Some(id) = &t.id_key {
                if seen.contains(id) {
                    continue;
                }
                seen.insert(id.clone());
            }
            deduped.push(t);
        }
        ix.tool_count = deduped.len();
        ix.assistant_steps = ix
            .responses
            .iter()
            .filter(|&&i| !records[i].further)
            .count();
        ix.has_task_tool = deduped.iter().any(|t| {
            t.block
                .as_ref()
                .is_some_and(|b| matches!(b.name.as_str(), Some("Task" | "Agent")))
        });
        ix.tools_used = deduped;
    }
    interactions
}

/// `f"{rec.timestamp}|{rec.content[:64]}"` — the material behind `_make_id`
/// and the literal key `_command_analysis` builds its lookup table on.
#[must_use]
pub fn interaction_key(rec: &Record) -> String {
    format!("{}|{}", rec.timestamp, py_char_prefix(&rec.content, 64))
}

/// `enricher._absorb_tools`.
fn absorb_tools(winner: &mut Interaction, loser: &Interaction) {
    let mut existing: std::collections::HashSet<String> = winner
        .tools_used
        .iter()
        .filter_map(|t| t.id_key.clone())
        .collect();
    for t in &loser.tools_used {
        if let Some(id) = &t.id_key
            && !existing.contains(id)
        {
            winner.tools_used.push(t.clone());
            existing.insert(id.clone());
        }
    }
}

/// `enricher._parse_entry`.
fn parse_entry(
    te: TaggedEntry,
    detail: Detail,
    session_id: Arc<str>,
    provider: Arc<str>,
) -> Record {
    let raw = te.payload;
    // `msg = raw.get("message") if isinstance(raw.get("message"), dict) else {}`
    let msg = raw.get("message").and_then(Value::as_object);

    let mut tokens = usage_from(msg);
    let reasoning = reasoning_from(&raw, msg);
    if reasoning > 0 {
        tokens.reasoning = Some(reasoning);
    }

    // `msg.get("model", "N/A") if msg else "N/A"`. `if msg` is truthiness: an
    // empty dict takes the "N/A" branch, as does a non-dict `message`.
    let model = match msg {
        Some(m) if !m.is_empty() => m
            .get("model")
            .cloned()
            .unwrap_or_else(|| Value::String("N/A".to_string())),
        _ => Value::String("N/A".to_string()),
    };
    let model_named = py_truthy(&model) && model.as_str() != Some("N/A");

    let content = text_from(&raw);
    let content_is_interrupt =
        content.starts_with(INTERRUPT_PREFIX) || content.starts_with(INTERRUPT_API);
    let content_is_api_abort = py_strip(&content) == INTERRUPT_API;
    let content_opens_with_error = {
        let text = py_lstrip(&content);
        text.starts_with("Error") || text.starts_with("failed")
    };
    let has_tool_result = has_result_block(msg);
    let kind = kind_name(&te.kind);
    let typed = kind == "user" && !has_tool_result && is_typed(&raw, &content);
    let prompt = typed && !content_is_interrupt;
    let content = match detail {
        Detail::Full => content,
        _ if !prompt => String::new(),
        Detail::Stats => content,
        Detail::Lean => py_char_prefix(&content, 64).to_string(),
    };
    let tools = tools_from(msg, detail);
    let failed_tool_ids = match detail {
        Detail::Lean => Vec::new(),
        Detail::Stats | Detail::Full => failed_tool_ids(msg),
    };
    let speed = speed_from(msg);
    let wire = (detail == Detail::Full).then(|| {
        let or_empty =
            |v: Option<&Value>| v.cloned().unwrap_or_else(|| Value::String(String::new()));
        Box::new(Wire {
            uuid: or_empty(raw.get("uuid")),
            parent_uuid: raw.get("parentUuid").cloned().unwrap_or(Value::Null),
            is_sidechain: raw
                .get("isSidechain")
                .cloned()
                .unwrap_or(Value::Bool(false)),
            message_id: or_empty(msg.and_then(|m| m.get("id"))),
            cwd: or_empty(raw.get("cwd")),
        })
    });
    let timestamp = match raw.get("timestamp") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        // Python keeps the raw value; a non-string one makes the
        // `sorted(..., key=lambda r: r.timestamp or "")` in step 2 raise
        // `TypeError` as soon as a string timestamp is present too, so Python
        // cannot complete a pass that reaches this branch on a mixed project.
        // Coercing keeps the port total; the gate counts occurrences (zero on
        // the live store — `build_enriched_dataset` overwrites `timestamp`
        // from the authoritative column before we ever see the payload).
        Some(other) => py_str(other),
    };

    Record {
        session_id,
        agent: None,
        kind,
        timestamp,
        model,
        content,
        content_is_interrupt,
        content_is_api_abort,
        content_opens_with_error,
        tokens,
        tools,
        is_error: te.is_error,
        error_category: te.error_category,
        failed_tool_ids,
        is_interruption: te.is_interruption,
        has_tool_result,
        typed,
        wire,
        provider,
        speed,
        model_named,
        row_id: 0,
        time_rank: 2,
        last_line: None,
        further: false,
    }
}

/// `enricher._usage_from` — `usage.get(api_key, 0) or 0` for the four fields.
///
/// # The one coercion
///
/// Python keeps whatever the wire held: a float `1.5` stays `1.5` and rides
/// through every `Counter` sum into the payload as a float. Every token field
/// on the maintainer's store is an integer, and modelling the alternative would
/// mean an int-or-float sum type threaded through nine collectors. A
/// non-integral value is truncated toward zero here and counted — see
/// [`non_integer_token_count`], which the parity binary reports so the
/// assumption is a measurement rather than a hope.
fn usage_from(msg: Option<&serde_json::Map<String, Value>>) -> TokenBag {
    let Some(usage) = msg.and_then(|m| m.get("usage")).filter(|u| u.is_object()) else {
        return TokenBag::quad(0, 0, 0, 0);
    };
    let field = |key: &str| -> i64 {
        match usage.get(key) {
            // `or 0` — a falsy value (0, 0.0, null, "", false) becomes int 0.
            Some(v) if py_truthy(v) => py_int_lossy(v),
            _ => 0,
        }
    };
    TokenBag {
        cache_creation_1h: kept_for_an_hour(usage),
        ..TokenBag::quad(
            field("input_tokens"),
            field("output_tokens"),
            field("cache_creation_input_tokens"),
            field("cache_read_input_tokens"),
        )
    }
}

/// How many non-integer token values have been seen this process. See
/// [`usage_from`].
pub fn non_integer_token_count() -> u64 {
    NON_INTEGER_TOKENS.load(std::sync::atomic::Ordering::Relaxed)
}

static NON_INTEGER_TOKENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn py_int_lossy(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n.as_i64().unwrap_or_else(|| {
            NON_INTEGER_TOKENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            #[allow(clippy::cast_possible_truncation)]
            {
                n.as_f64().unwrap_or(0.0) as i64
            }
        }),
        _ => {
            NON_INTEGER_TOKENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            0
        }
    }
}

/// `enricher._reasoning_from` — the first wire field carrying a separable
/// reasoning count, else 0.
fn reasoning_from(raw: &Value, msg: Option<&serde_json::Map<String, Value>>) -> i64 {
    if let Some(usage) = msg.and_then(|m| m.get("usage")).and_then(Value::as_object) {
        for key in ["reasoning_output_tokens", "reasoning_tokens"] {
            if let Some(v) = usage.get(key)
                && py_truthy(v)
            {
                return py_int_lossy(v).max(0);
            }
        }
    }
    if let Some(v) = raw
        .get("info")
        .and_then(|i| i.get("last_token_usage"))
        .and_then(|l| l.get("reasoning_output_tokens"))
        && py_truthy(v)
    {
        return py_int_lossy(v).max(0);
    }
    if let Some(v) = raw.get("tokenUsage").and_then(|t| t.get("thinkingTokens"))
        && py_truthy(v)
    {
        return py_int_lossy(v).max(0);
    }
    0
}

/// The reply's `usage.speed`, as the Claude adapter reads it.
fn speed_from(msg: Option<&serde_json::Map<String, Value>>) -> &'static str {
    let fast = msg
        .and_then(|m| m.get("usage"))
        .and_then(Value::as_object)
        .and_then(|u| u.get("speed"))
        .and_then(Value::as_str)
        == Some("fast");
    if fast { "fast" } else { "standard" }
}

/// The sub-agent whose log a line is from.
fn sub_agent(line: &Value) -> Option<&str> {
    let aside = line.get("isSidechain").is_some_and(py_truthy);
    line.get("agentId").filter(|_| aside)?.as_str()
}

/// `determine_kind`'s answer as one of its five names.
fn kind_name(kind: &str) -> &'static str {
    ["user", "summary", "compact_summary", "task"]
        .into_iter()
        .find(|name| *name == kind)
        .unwrap_or("assistant")
}

/// `_ErrorCostCollector._tool_names_for_error`'s half of the work that needs the
/// message: the `tool_use_id` of each `tool_result` block that reports an error.
fn failed_tool_ids(msg: Option<&serde_json::Map<String, Value>>) -> Vec<String> {
    let blocks = msg.and_then(|m| m.get("content")).and_then(Value::as_array);
    blocks
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        .filter(|b| b.get("is_error").is_some_and(py_truthy))
        .filter_map(|b| b.get("tool_use_id").filter(|id| py_truthy(id)))
        .map(super::aggregator::py_dict_key)
        .collect()
}

/// `enricher._text_from` — readable text from a JSONL entry.
///
/// Distinct from `classifier._surface_text`: this one renders `tool_use` as
/// `[Tool: name]` and recurses into `tool_result` content. Both exist in
/// Python; this is the one that becomes `Record.content`, and therefore the one
/// the interruption tally and the interaction identity are computed from.
#[must_use]
pub fn text_from(raw: &Value) -> String {
    if let Some(s) = raw.get("summary").and_then(Value::as_str) {
        return s.to_string();
    }
    let Some(msg) = raw.get("message").and_then(Value::as_object) else {
        return String::new();
    };
    match msg.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => flatten_content_blocks(items).join("\n"),
        _ => String::new(),
    }
}

/// `enricher._flatten_content_blocks`.
fn flatten_content_blocks(blocks: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for blk in blocks {
        match blk {
            Value::String(s) => {
                out.push(s.clone());
                continue;
            }
            Value::Object(o) => {
                let bt = o.get("type").and_then(Value::as_str).unwrap_or("");
                match bt {
                    "text" => out.push(
                        o.get("text")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    ),
                    "tool_use" => {
                        // f"[Tool: {blk.get('name', '?')}]" — `name` need not be
                        // a string, and Python's f-string calls `str()` on it.
                        let name = match o.get("name") {
                            None => "?".to_string(),
                            Some(v) => py_str(v),
                        };
                        out.push(format!("[Tool: {name}]"));
                    }
                    "tool_result" => match o.get("content") {
                        Some(Value::String(s)) => out.push(s.clone()),
                        Some(Value::Array(inner)) => out.extend(flatten_content_blocks(inner)),
                        _ => {}
                    },
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

/// `enricher._tools_from`.
fn tools_from(msg: Option<&serde_json::Map<String, Value>>, detail: Detail) -> Vec<ToolRef> {
    let Some(msg) = msg else { return Vec::new() };
    let Some(body) = msg.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    body.iter()
        .filter_map(Value::as_object)
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("tool_use"))
        .map(|o| ToolRef {
            // `blk.get("id", "")` then `if tid:` — falsy ids never dedup.
            id_key: match o.get("id") {
                Some(v) if py_truthy(v) => Some(match v {
                    Value::String(s) => format!("s:{s}"),
                    other => format!("v:{other}"),
                }),
                _ => None,
            },
            block: (detail != Detail::Lean).then(|| {
                let name = o
                    .get("name")
                    .cloned()
                    .unwrap_or_else(|| Value::String("Unknown".to_string()));
                let id = o
                    .get("id")
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new()));
                let empty = Value::Object(serde_json::Map::new());
                let input = o.get("input").unwrap_or(&empty);
                Arc::new(match detail {
                    Detail::Full => ToolBlock {
                        name,
                        id,
                        input: input.clone(),
                        searched: None,
                    },
                    Detail::Lean | Detail::Stats => ToolBlock {
                        searched: Some(super::aggregator::searches_files(&name, input)),
                        name,
                        id,
                        input: Value::Null,
                    },
                })
            }),
        })
        .collect()
}

/// `enricher._has_result_block`.
#[must_use]
pub fn has_result_block(msg: Option<&serde_json::Map<String, Value>>) -> bool {
    msg.and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .is_some_and(|body| {
            body.iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
        })
}

/// `_has_result_block` over a raw payload's `message`, the shape both
/// `_count_message_dims` and `command.py::_is_user_command` use.
#[must_use]
pub fn has_result_block_of(raw: &Value) -> bool {
    has_result_block(raw.get("message").and_then(Value::as_object))
}

/// `_tools_from(msg)` over a raw payload — non-empty iff the turn used tools.
#[must_use]
pub fn tools_from_raw(raw: &Value) -> Vec<ToolRef> {
    tools_from(raw.get("message").and_then(Value::as_object), Detail::Lean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::classifier::{RawEntry, tag};
    use serde_json::json;

    fn entry(payload: Value) -> RawEntry {
        RawEntry {
            payload,
            session_id: "s".into(),
            provider: "anthropic".into(),
        }
    }

    #[test]
    fn text_from_flattens_tool_blocks_and_joins_with_newlines() {
        let raw = json!({"message": {"content": [
            {"type": "text", "text": "one"},
            {"type": "tool_use", "name": "Read"},
            {"type": "tool_result", "content": [{"type": "text", "text": "two"}]},
            "bare",
        ]}});
        assert_eq!(text_from(&raw), "one\n[Tool: Read]\ntwo\nbare");
        assert_eq!(text_from(&json!({"summary": "s"})), "s");
        assert_eq!(text_from(&json!({"message": {"content": "flat"}})), "flat");
        assert_eq!(text_from(&json!({})), "");
        // missing name renders the literal '?'
        assert_eq!(
            text_from(&json!({"message": {"content": [{"type": "tool_use"}]}})),
            "[Tool: ?]"
        );
    }

    #[test]
    fn interactions_chain_from_user_turns_and_count_assistant_steps() {
        let tagged = tag(vec![
            entry(json!({"type": "human", "timestamp": "t1", "message": {"content": "ask"}})),
            entry(json!({"type": "assistant", "timestamp": "t2", "message": {
                "content": [{"type": "tool_use", "id": "a", "name": "Read"}]}})),
            entry(json!({"type": "assistant", "timestamp": "t3", "message": {
                "content": [{"type": "tool_use", "id": "b", "name": "Edit"}]}})),
            entry(json!({"type": "human", "timestamp": "t4", "message": {"content": "again"}})),
        ]);
        let ds = build(tagged);
        assert_eq!(ds.records.len(), 4);
        assert_eq!(ds.interactions.len(), 2);
        assert_eq!(ds.interactions[0].responses.len(), 2);
        assert_eq!(ds.interactions[0].assistant_steps, 2);
        assert_eq!(ds.interactions[0].tool_count, 2);
        assert_eq!(ds.interactions[1].responses.len(), 0);
        // The command index points back into `records`, in INPUT order.
        assert_eq!(ds.interactions[0].command, 0);
        assert_eq!(ds.interactions[1].command, 3);
    }

    #[test]
    fn the_lines_of_a_reply_are_one_record() {
        let line = |reply: &str, time: &str, output: i64, block: Value| {
            entry(json!({"type": "assistant", "timestamp": time, "message": {
                "id": reply, "role": "assistant", "content": [block],
                "usage": {"output_tokens": output}}}))
        };
        let logged = || {
            tag(vec![
                entry(json!({"type": "human", "timestamp": "t1", "message": {"content": "ask"}})),
                line("a", "t2", 5, json!({"type": "text", "text": "on it"})),
                line(
                    "a",
                    "t3",
                    2,
                    json!({"type": "tool_use", "id": "x", "name": "Read"}),
                ),
                // The first call is answered before the last is logged.
                entry(
                    json!({"type": "human", "timestamp": "t4", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "x", "content": "out"}]}}),
                ),
                line(
                    "a",
                    "t5",
                    1,
                    json!({"type": "tool_use", "id": "y", "name": "Edit"}),
                ),
                line("b", "t6", 9, json!({"type": "text", "text": "done"})),
            ])
        };
        for detail in [Detail::Lean, Detail::Stats] {
            let ds = build_with(logged(), detail);
            let output: Vec<i64> = ds.records.iter().map(|r| r.tokens.output).collect();
            assert_eq!(output, [0, 8, 0, 9], "{detail:?}");
            let reply = &ds.records[1];
            assert_eq!((&*reply.timestamp, reply.ended()), ("t2", "t5"));
            assert_eq!(reply.tools.len(), 2);
            let ix = &ds.interactions[0];
            assert_eq!((ix.assistant_steps, ix.tool_count), (2, 2));
            assert_eq!(ix.responses, [1, 3]);
        }

        let ds = build_with(logged(), Detail::Full);
        let further: Vec<bool> = ds.records.iter().map(|r| r.further).collect();
        assert_eq!(further, [false, false, true, false, true, false]);
        let ix = &ds.interactions[0];
        assert_eq!((ix.assistant_steps, ix.tool_count), (2, 2));
        assert_eq!(ix.responses.len(), 4, "every line is there to show");
    }

    #[test]
    fn a_reply_that_two_sessions_have_is_a_record_in_each() {
        let line = |session: &str, time: &str| RawEntry {
            session_id: session.into(),
            ..entry(json!({"type": "assistant", "timestamp": time,
                           "message": {"id": "a", "content": "hi"}}))
        };
        let ds = build(tag(vec![
            line("s", "t1"),
            line("a-fork-of-s", "t1"),
            line("s", "t2"),
            line("a-fork-of-s", "t2"),
        ]));
        let sessions: Vec<&str> = ds.records.iter().map(|r| &*r.session_id).collect();
        assert_eq!(sessions, ["s", "a-fork-of-s"]);
    }

    #[test]
    fn tool_result_turns_do_not_start_an_interaction() {
        let tagged = tag(vec![
            entry(json!({"type": "human", "timestamp": "t1", "message": {"content": "ask"}})),
            entry(json!({"type": "human", "timestamp": "t2", "message": {
                "content": [{"type": "tool_result", "content": "out"}]}})),
            entry(json!({"type": "assistant", "timestamp": "t3", "message": {"content": "ok"}})),
        ]);
        let ds = build(tagged);
        assert_eq!(ds.interactions.len(), 1);
        assert_eq!(ds.interactions[0].responses.len(), 1);
        assert_eq!(ds.interactions[0].tool_results, vec![1]);
    }

    #[test]
    fn what_follows_the_note_that_it_was_stopped_is_still_for_the_prompt_before() {
        let ds = build(tag(vec![
            entry(json!({"type": "human", "timestamp": "t1", "message": {"content": "ask"}})),
            entry(json!({"type": "human", "timestamp": "t2", "message": {
                "content": "[Request interrupted by user]"}})),
            entry(
                json!({"type": "human", "timestamp": "t3", "isMeta": true, "message": {
                "content": "Continue."}}),
            ),
            entry(json!({"type": "assistant", "timestamp": "t4", "message": {"content": "late"}})),
        ]));
        assert_eq!(ds.interactions.len(), 1);
        assert_eq!(ds.interactions[0].responses, [3]);
    }

    #[test]
    fn duplicate_interactions_merge_with_the_longer_response_chain_winning() {
        // Same timestamp + same first 64 chars = same identity. Every record
        // shares a timestamp so the stable sort leaves them in input order and
        // both chains are non-empty — the shape the merge actually has to
        // decide between.
        let dup = json!({"type": "human", "timestamp": "t", "message": {"content": "ask"}});
        let tagged = tag(vec![
            entry(dup.clone()),
            entry(json!({"type": "assistant", "timestamp": "t", "message": {
                "content": [{"type": "tool_use", "id": "a", "name": "Read"}]}})),
            entry(dup),
            entry(json!({"type": "assistant", "timestamp": "t", "message": {
                "content": [{"type": "tool_use", "id": "b", "name": "Edit"}]}})),
            entry(json!({"type": "assistant", "timestamp": "t", "message": {"content": "more"}})),
        ]);
        let ds = build(tagged);
        assert_eq!(ds.interactions.len(), 1);
        // Chain 1 has 1 response, chain 2 has 2 — strictly greater, so chain 2
        // wins. (`>` not `>=`: a tie keeps the FIRST.)
        assert_eq!(ds.interactions[0].responses.len(), 2);
        // …and the loser's tool is absorbed rather than dropped.
        assert_eq!(ds.interactions[0].tool_count, 2);
    }

    #[test]
    fn a_tie_on_response_count_keeps_the_first_chain() {
        let dup = json!({"type": "human", "timestamp": "t", "message": {"content": "ask"}});
        let tagged = tag(vec![
            entry(dup.clone()),
            entry(json!({"type": "assistant", "timestamp": "t", "message": {
                "content": [{"type": "tool_use", "id": "a", "name": "Read"}]}})),
            entry(dup),
            entry(json!({"type": "assistant", "timestamp": "t", "message": {
                "content": [{"type": "tool_use", "id": "b", "name": "Edit"}]}})),
        ]);
        let ds = build(tagged);
        assert_eq!(ds.interactions.len(), 1);
        assert_eq!(ds.interactions[0].responses.len(), 1);
        assert_eq!(ds.interactions[0].tool_count, 2);
    }

    #[test]
    fn tools_without_an_id_are_never_deduplicated() {
        let tagged = tag(vec![
            entry(json!({"type": "human", "timestamp": "t1", "message": {"content": "ask"}})),
            entry(
                json!({"type": "assistant", "timestamp": "t2", "message": {"content": [
                    {"type": "tool_use", "name": "Read"},
                    {"type": "tool_use", "name": "Read"},
                    {"type": "tool_use", "id": "x", "name": "Edit"},
                    {"type": "tool_use", "id": "x", "name": "Edit"},
                ]}}),
            ),
        ]);
        let ds = build(tagged);
        assert_eq!(ds.interactions[0].tool_count, 3);
    }

    #[test]
    fn stable_sort_keeps_equal_timestamps_in_input_order() {
        // Two user turns sharing a timestamp: the chain that forms depends on
        // which one the sort leaves first, and Python's `sorted` is stable.
        let tagged = tag(vec![
            entry(json!({"type": "human", "timestamp": "t", "message": {"content": "first"}})),
            entry(json!({"type": "assistant", "timestamp": "t", "message": {"content": "reply"}})),
            entry(json!({"type": "human", "timestamp": "t", "message": {"content": "second"}})),
        ]);
        let ds = build(tagged);
        assert_eq!(ds.interactions.len(), 2);
        assert_eq!(ds.interactions[0].key, "t|first");
        assert_eq!(ds.interactions[0].responses.len(), 1);
        assert_eq!(ds.interactions[1].responses.len(), 0);
    }

    #[test]
    fn each_level_keeps_what_its_reader_needs() {
        let ask = "a".repeat(80);
        let entries = || {
            tag(vec![
                entry(json!({"type": "human", "timestamp": "t1", "uuid": "u1",
                             "message": {"content": ask}})),
                entry(json!({"type": "assistant", "timestamp": "t2", "message": {
                    "model": "claude-opus-4-8",
                    "usage": {"input_tokens": 3, "output_tokens": 4,
                              "cache_creation_input_tokens": 5, "cache_read_input_tokens": 6},
                    "content": [{"type": "text", "text": "a reply"},
                                {"type": "tool_use", "id": "x", "name": "Bash",
                                 "input": {"command": "grep -r x ."}}]}})),
                entry(
                    json!({"type": "human", "timestamp": "t3", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "x", "is_error": true,
                     "content": "Error: no such file"}]}}),
                ),
            ])
        };
        let lean = build(entries());
        let stats = build_with(entries(), Detail::Stats);
        let full = build_detailed(entries());

        // The prompt: its identity, all of it, all of it.
        let prompt = |ds: &EnrichedDataset| ds.records[0].content.len();
        assert_eq!((prompt(&lean), prompt(&stats), prompt(&full)), (64, 80, 80));
        // Replies and tool results: only a message list has their text…
        for i in [1, 2] {
            assert_eq!(lean.records[i].content, "");
            assert_eq!(stats.records[i].content, "");
            assert_ne!(full.records[i].content, "");
        }
        // …and what a log line says about itself.
        assert!(lean.records[0].wire.is_none() && stats.records[0].wire.is_none());
        assert_eq!(full.records[0].wire.as_ref().unwrap().uuid, json!("u1"));
        // A tool call: nothing, that it searched, what it ran.
        assert!(lean.records[1].tools[0].block.is_none());
        let call = stats.records[1].tools[0].block.as_deref().unwrap();
        assert_eq!((&call.input, call.searched), (&Value::Null, Some(true)));
        let call = full.records[1].tools[0].block.as_deref().unwrap();
        assert_eq!(call.input, json!({"command": "grep -r x ."}));
        assert_eq!(stats.records[2].failed_tool_ids, ["x"]);

        // Everything else is identical, the answers taken from dropped text too.
        for ds in [&lean, &stats, &full] {
            let r = &ds.records[1];
            assert_eq!(r.tokens, TokenBag::quad(3, 4, 5, 6));
            assert_eq!(r.model.as_str(), Some("claude-opus-4-8"));
            assert!(r.model_named);
            assert_eq!(r.speed, "standard");
            assert!(ds.records[2].content_opens_with_error);
            assert_eq!(ds.interactions[0].key, full.interactions[0].key);
        }
    }

    #[test]
    fn a_project_stores_its_session_and_provider_once() {
        let ds = build(tag(vec![
            entry(json!({"type": "human", "message": {"content": "a"}})),
            entry(json!({"type": "assistant", "message": {"content": "b"}})),
        ]));
        assert!(Arc::ptr_eq(
            &ds.records[0].session_id,
            &ds.records[1].session_id
        ));
        assert!(Arc::ptr_eq(
            &ds.records[0].provider,
            &ds.records[1].provider
        ));
    }

    #[test]
    fn the_interaction_id_is_the_truncated_sha256_of_the_key() {
        let ds = build(tag(vec![entry(
            json!({"type": "human", "timestamp": "2026-01-01T00:00:00+00:00",
                   "message": {"content": "hello"}}),
        )]));
        assert_eq!(ds.interactions[0].key, "2026-01-01T00:00:00+00:00|hello");
        assert_eq!(ds.interactions[0].interaction_id, "85e40597f50c27d6");
    }

    #[test]
    fn token_bag_merges_reasoning_only_once_a_record_carries_it() {
        let mut acc = TokenBag::default();
        assert_eq!(acc.to_json(), json!({}));
        acc.add(&TokenBag::quad(1, 2, 3, 4));
        assert_eq!(
            acc.to_json(),
            json!({"input": 1, "output": 2, "cache_creation": 3, "cache_read": 4})
        );
        let mut with_reasoning = TokenBag::quad(0, 10, 0, 0);
        with_reasoning.reasoning = Some(7);
        acc.add(&with_reasoning);
        assert_eq!(
            acc.to_json(),
            json!({"input": 1, "output": 12, "cache_creation": 3,
                   "cache_read": 4, "reasoning": 7})
        );
        // Once present, the key stays present.
        acc.add(&TokenBag::quad(1, 1, 1, 1));
        assert_eq!(acc.reasoning, Some(7));
    }

    #[test]
    fn speed_is_fast_only_in_fast_mode() {
        let mk = |usage: Value| {
            let ds = build(tag(vec![entry(
                json!({"type": "assistant", "message": {"usage": usage}}),
            )]));
            ds.records[0].speed
        };
        assert_eq!(mk(json!({"speed": "fast"})), "fast");
        assert_eq!(mk(json!({"speed": "standard"})), "standard");
        assert_eq!(mk(json!({"speed": null})), "standard");
        assert_eq!(mk(json!({"service_tier": "priority"})), "standard");
    }

    #[test]
    fn reasoning_takes_the_first_wire_field_that_has_one() {
        let mk = |payload: Value| {
            let ds = build(tag(vec![entry(payload)]));
            ds.records[0].tokens.reasoning
        };
        assert_eq!(
            mk(json!({"type": "assistant",
                      "message": {"usage": {"reasoning_output_tokens": 9}}})),
            Some(9)
        );
        assert_eq!(
            mk(json!({"type": "assistant", "message": {"usage": {"reasoning_tokens": 4}}})),
            Some(4)
        );
        assert_eq!(
            mk(json!({"type": "assistant",
                      "info": {"last_token_usage": {"reasoning_output_tokens": 11}}})),
            Some(11)
        );
        assert_eq!(
            mk(json!({"type": "assistant", "tokenUsage": {"thinkingTokens": 3}})),
            Some(3)
        );
        // Zero is falsy, so the key is never added.
        assert_eq!(
            mk(json!({"type": "assistant",
                      "message": {"usage": {"reasoning_output_tokens": 0}}})),
            None
        );
    }
}
