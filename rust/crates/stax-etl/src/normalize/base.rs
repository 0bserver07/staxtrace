//! The `Normalizer` contract and the event builder every provider shares.
//!
//! An event is priced once, here, from the price table the caller hands in, and
//! the summary tables add the stored numbers up. When the table changes,
//! [`crate::reprice`] brings the stored events up to date.

use stax_core::queries::pyjson::Value as PyValue;

use super::row::{MsgRow, PyRaise, py_str, str_or, str_or_empty};
use crate::pricing::{PricingEngine, Tokens};
use crate::replies::Reply;

/// `cost_source` — where an event's dollars came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CostSource {
    /// `"live"` — an upstream feed priced this row. No normalizer stamps it.
    Live,
    /// `"rate_card"` — the price table lists the model.
    RateCard,
    /// `"estimated"` — tokens were recovered from text length.
    Estimated,
    /// `"assumed"` — the table does not list the model yet, and it is priced
    /// like an earlier version of it ([`crate::pricing::lines`]).
    Assumed,
    /// `"unknown"` — the model has no price. The event costs `0.0`.
    Unknown,
}

impl CostSource {
    /// The wire string stored in `usage_events.cost_source`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::RateCard => "rate_card",
            Self::Estimated => "estimated",
            Self::Assumed => "assumed",
            Self::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for CostSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One `usage_events` row, in the key order `_build_event` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageEvent {
    /// `msg_row.get("id")`, passed through uncoerced as Python does.
    pub source_message_fk: PyValue,
    /// `str(msg_row["provider"] or self.provider_name)`.
    pub provider: String,
    /// `str(msg_row["account"] or "default")`.
    pub account: String,
    /// `msg_row.get("project_id")`, passed through uncoerced.
    pub project_id: PyValue,
    /// `str(msg_row["session_id"] or "")`.
    pub session_id: String,
    /// The event timestamp.
    pub ts: String,
    /// `YYYY-MM-DD` derived from [`UsageEvent::ts`].
    pub day: String,
    /// The model id the source recorded.
    pub model: String,
    /// `"standard"` or `"fast"` (Claude's fast mode).
    pub speed: String,
    /// Fresh (uncached) input tokens.
    pub input_tokens: i64,
    /// Output tokens, reasoning folded in where the provider bundles it.
    pub output_tokens: i64,
    /// Cache-read tokens.
    pub cache_read_tokens: i64,
    /// Cache-write tokens.
    pub cache_create_tokens: i64,
    /// The part of `cache_create_tokens` that stays for an hour.
    pub cache_create_1h_tokens: i64,
    /// Attribution-only subset of `output_tokens`; never priced, clamped `>= 0`.
    pub reasoning_tokens: i64,
    /// Dollars, computed once here.
    pub cost_usd: f64,
    /// Where the dollars came from.
    pub cost_source: CostSource,
    /// `str(msg_row["role"] or "")`.
    pub role: String,
    /// `json.dumps(raw_extras)` when non-empty, else `NULL`.
    pub raw_extras: Option<String>,
    /// The reply this is one line of, when the agent logs a reply on several and
    /// repeats its tokens on each. See [`crate::replies`].
    pub reply_id: Option<String>,
    /// 1 if this begins a request to the model, 0 for a further line of its reply.
    pub calls: i64,
}

/// What a normalize run prices with, shared by every normalizer in it.
#[derive(Debug, Clone)]
pub struct NormalizeContext {
    engine: PricingEngine,
}

impl NormalizeContext {
    /// Wrap an engine.
    #[must_use]
    pub fn new(engine: PricingEngine) -> Self {
        Self { engine }
    }

    /// The pricing engine backing this run.
    #[must_use]
    pub fn engine(&self) -> &PricingEngine {
        &self.engine
    }

    /// The label of an event whose tokens are exact.
    #[must_use]
    pub fn price_source(&self, model: &str) -> CostSource {
        match self.engine.find(model) {
            Some(found) if found.same => CostSource::RateCard,
            Some(_) => CostSource::Assumed,
            None => CostSource::Unknown,
        }
    }
}

/// The token shape + stamps a normalizer hands [`Normalizer::build_event`].
///
/// A struct rather than a long argument list because Python's is a
/// keyword-only signature, and getting `cache_read` and `cache_create` the
/// wrong way round is exactly the mistake positional arguments invite.
#[derive(Debug, Clone)]
pub struct EventSpec {
    /// Canonical fresh input.
    pub input_tokens: i64,
    /// Canonical output.
    pub output_tokens: i64,
    /// Canonical cache reads.
    pub cache_read_tokens: i64,
    /// Canonical cache writes.
    pub cache_create_tokens: i64,
    /// [`UsageEvent::cache_create_1h_tokens`].
    pub cache_create_1h_tokens: i64,
    /// The stamp.
    pub cost_source: CostSource,
    /// Attribution-only reasoning subset (default 0).
    pub reasoning_tokens: i64,
    /// Explicit model id; `None` falls back to the row's column.
    pub model: Option<String>,
    /// Explicit role; `None` falls back to the row's column.
    pub role: Option<String>,
    /// Explicit speed; `None` falls back to the row's column.
    pub speed: Option<String>,
    /// Explicit timestamp; `None` falls back to the row's column.
    pub ts: Option<String>,
    /// Provider keepsakes; serialised only when non-empty.
    pub raw_extras: Option<PyValue>,
    /// [`UsageEvent::reply_id`].
    pub reply_id: Option<String>,
}

impl EventSpec {
    /// The canonical four tokens plus a stamp — every other field defaulted the
    /// way Python's keyword defaults are.
    #[must_use]
    pub fn new(
        input_tokens: i64,
        output_tokens: i64,
        cache_read_tokens: i64,
        cache_create_tokens: i64,
        cost_source: CostSource,
    ) -> Self {
        Self {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_create_tokens,
            cache_create_1h_tokens: 0,
            cost_source,
            reasoning_tokens: 0,
            model: None,
            role: None,
            speed: None,
            ts: None,
            raw_extras: None,
            reply_id: None,
        }
    }

    /// `model=...`.
    #[must_use]
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// `reasoning_tokens=...`.
    #[must_use]
    pub fn reasoning(mut self, reasoning_tokens: i64) -> Self {
        self.reasoning_tokens = reasoning_tokens;
        self
    }

    /// What the line of a reply says besides its tokens.
    #[must_use]
    pub fn reply(mut self, reply: Reply) -> Self {
        self.reply_id = reply.id;
        self.cache_create_1h_tokens = reply.cache_create_1h;
        self
    }

    /// `raw_extras=...`.
    #[must_use]
    pub fn raw_extras(mut self, raw_extras: Option<PyValue>) -> Self {
        self.raw_extras = raw_extras;
        self
    }
}

/// Per-provider transform: `messages.row → usage_events.row(s)`.
pub trait Normalizer {
    /// The registry key.
    fn provider_name(&self) -> &'static str;

    /// Yield 0..N `usage_events` rows for one `messages` row.
    ///
    /// # Errors
    /// A Python exception escaping a coercion. `backfill` catches it, logs at
    /// DEBUG and drops the row; see [`super::row`].
    fn normalize(&self, ctx: &NormalizeContext, row: &MsgRow) -> Result<Vec<UsageEvent>, PyRaise>;

    /// `Normalizer._build_event` — assemble one row and price it once.
    fn build_event(&self, ctx: &NormalizeContext, row: &MsgRow, spec: EventSpec) -> UsageEvent {
        let ts_value = spec.ts.unwrap_or_else(|| str_or_empty(row, "timestamp"));
        // `model if model is not None else (msg_row.get("model") or "")`.
        // NOTE the missing `str()`: Python leaves a truthy non-string model
        // uncoerced here. Every shipped normalizer passes `model=` explicitly,
        // so the branch is unreachable; `py_str` is applied rather than
        // widening the column's type for a path nothing takes.
        let model_value = spec.model.unwrap_or_else(|| match row.get("model") {
            Some(value) if value.is_truthy() => py_str(value),
            _ => String::new(),
        });
        let role_value = spec.role.unwrap_or_else(|| str_or_empty(row, "role"));
        let speed_value = spec
            .speed
            .unwrap_or_else(|| str_or(row, "speed", "standard"));

        let tokens = Tokens::new(
            spec.input_tokens,
            spec.output_tokens,
            spec.cache_create_tokens,
            spec.cache_read_tokens,
        )
        .with_1h(spec.cache_create_1h_tokens);
        let cost_usd = ctx
            .engine()
            .request_cost(&tokens, &model_value, &speed_value, &ts_value)
            .total_cost;

        UsageEvent {
            source_message_fk: row.get("id").cloned().unwrap_or(PyValue::Null),
            provider: str_or(row, "provider", self.provider_name()),
            account: str_or(row, "account", "default"),
            project_id: row.get("project_id").cloned().unwrap_or(PyValue::Null),
            session_id: str_or_empty(row, "session_id"),
            day: day_from_ts(&ts_value),
            ts: ts_value,
            model: model_value,
            speed: speed_value,
            input_tokens: spec.input_tokens,
            output_tokens: spec.output_tokens,
            cache_read_tokens: spec.cache_read_tokens,
            cache_create_tokens: spec.cache_create_tokens,
            cache_create_1h_tokens: tokens.cache_creation_1h,
            reasoning_tokens: spec.reasoning_tokens.max(0),
            cost_usd,
            cost_source: spec.cost_source,
            role: role_value,
            raw_extras: spec.raw_extras.and_then(dumps_if_truthy),
            reply_id: spec.reply_id,
            calls: 1,
        }
    }
}

/// `json.dumps(raw_extras) if raw_extras else None`.
///
/// The truthiness test is on the *dict*, so an empty one stays `NULL` and the
/// column never holds `"{}"`.
fn dumps_if_truthy(value: PyValue) -> Option<String> {
    value
        .is_truthy()
        .then(|| stax_core::queries::pyjson::dumps_default(&value))
}

/// Derive `YYYY-MM-DD` from an ISO 8601 timestamp. Port of `_day_from_ts`.
///
/// Anything that does not parse returns `""` — callers decide whether an
/// empty-day row is a hard error or a filter.
///
/// The cheap path is a *character* slice (`ts[4]`, `ts[7]`, `ts[:10]`), not a
/// byte one, because Python's is. On the maintainer's store all 383,700 rows
/// take it (measured: zero rows fail the `-` positions), so the
/// `datetime.fromisoformat` fallback below is reachable only from synthetic
/// data; it covers the forms `fromisoformat` accepts that a store row could
/// plausibly hold — the basic `YYYYMMDD` date, with or without a time — and
/// returns `""` for the rest. That is narrower than CPython 3.11+'s full
/// grammar (week dates, `±HH:MM:SS.ffffff` offsets), and the narrowing is
/// recorded rather than hidden.
#[must_use]
pub fn day_from_ts(ts: &str) -> String {
    if ts.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = ts.chars().collect();
    if chars.len() >= 10 && chars[4] == '-' && chars[7] == '-' {
        return chars[..10].iter().collect();
    }
    basic_iso_date(&chars).unwrap_or_default()
}

/// The `YYYYMMDD…` basic form, validated the way `date(y, m, d)` would be.
fn basic_iso_date(chars: &[char]) -> Option<String> {
    if chars.len() < 8 || !chars[..8].iter().all(char::is_ascii_digit) {
        return None;
    }
    // A separator (or nothing) must follow the date part.
    if let Some(next) = chars.get(8)
        && !matches!(next, 'T' | 't' | ' ')
    {
        return None;
    }
    let digits: String = chars[..8].iter().collect();
    let year: u32 = digits[0..4].parse().ok()?;
    let month: u32 = digits[4..6].parse().ok()?;
    let day: u32 = digits[6..8].parse().ok()?;
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400) => {
            29
        }
        2 => 28,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::claude::ClaudeNormalizer;
    use crate::normalize::test_support::ctx;

    fn claude_row() -> MsgRow {
        MsgRow::new()
            .with("id", PyValue::Int(1))
            .with("provider", PyValue::Str("claude".into()))
            .with("project_id", PyValue::Int(42))
            .with("session_id", PyValue::Str("s-1".into()))
            .with(
                "timestamp",
                PyValue::Str("2026-04-25T12:00:00+00:00".into()),
            )
            .with("role", PyValue::Str("assistant".into()))
            .with("model", PyValue::Str("claude-sonnet-4-5-20250929".into()))
            .with("input_tokens", PyValue::Int(1_000))
            .with("output_tokens", PyValue::Int(500))
            .with("cache_read_tokens", PyValue::Int(0))
            .with("cache_create_tokens", PyValue::Int(0))
            .with("speed", PyValue::Str("standard".into()))
    }

    #[test]
    fn day_takes_the_character_slice_and_falls_back_only_when_it_must() {
        assert_eq!(day_from_ts("2026-04-25T23:59:59+00:00"), "2026-04-25");
        assert_eq!(day_from_ts("2026-04-25"), "2026-04-25");
        assert_eq!(day_from_ts(""), "");
        assert_eq!(day_from_ts("nope"), "");
        // The fallback: the basic form has no dashes at 4 and 7.
        assert_eq!(day_from_ts("20260425T120000"), "2026-04-25");
        assert_eq!(day_from_ts("20260230"), ""); // 30 February
        // A leading multi-byte character must not shift the `-` test: Python
        // indexes characters, so this is a miss, not a panic and not a hit.
        assert_eq!(day_from_ts("é2026-04-25"), "");
    }

    #[test]
    fn raw_extras_is_null_when_empty_and_python_json_when_not() {
        let ctx = ctx();
        let n = ClaudeNormalizer;
        let empty = n.build_event(
            &ctx,
            &claude_row(),
            EventSpec::new(1, 0, 0, 0, CostSource::RateCard)
                .model("claude-sonnet-4-5-20250929")
                .raw_extras(Some(PyValue::Object(vec![]))),
        );
        assert_eq!(empty.raw_extras, None);
        let filled = n.build_event(
            &ctx,
            &claude_row(),
            EventSpec::new(1, 0, 0, 0, CostSource::RateCard)
                .model("claude-sonnet-4-5-20250929")
                .raw_extras(Some(PyValue::Object(vec![
                    ("cost".into(), PyValue::Float(0.5)),
                    ("note".into(), PyValue::Str("é".into())),
                ]))),
        );
        // `json.dumps` defaults: `", "` / `": "` separators, and
        // `ensure_ascii=True` — so the `é` is escaped, not passed through.
        assert_eq!(
            filled.raw_extras.as_deref(),
            Some(r#"{"cost": 0.5, "note": "\u00e9"}"#)
        );
    }

    #[test]
    fn passthrough_columns_keep_their_python_types() {
        let ctx = ctx();
        let n = ClaudeNormalizer;
        let event = n.build_event(
            &ctx,
            &claude_row(),
            EventSpec::new(1, 0, 0, 0, CostSource::RateCard).model("claude-sonnet-4-5-20250929"),
        );
        assert_eq!(event.source_message_fk, PyValue::Int(1));
        assert_eq!(event.project_id, PyValue::Int(42));
        // …and an absent one is None, not 0.
        let bare = n.build_event(
            &ctx,
            &MsgRow::new(),
            EventSpec::new(1, 0, 0, 0, CostSource::RateCard).model("m"),
        );
        assert_eq!(bare.source_message_fk, PyValue::Null);
        assert_eq!(bare.project_id, PyValue::Null);
        assert_eq!(bare.provider, "claude"); // falls back to provider_name
        assert_eq!(bare.account, "default");
        assert_eq!(bare.speed, "standard");
        assert_eq!(bare.day, "");
    }

    #[test]
    fn reasoning_tokens_are_clamped_and_never_priced() {
        let ctx = ctx();
        let n = ClaudeNormalizer;
        let plain = n.build_event(
            &ctx,
            &claude_row(),
            EventSpec::new(1_000, 500, 0, 0, CostSource::RateCard)
                .model("claude-sonnet-4-5-20250929"),
        );
        let attributed = n.build_event(
            &ctx,
            &claude_row(),
            EventSpec::new(1_000, 500, 0, 0, CostSource::RateCard)
                .model("claude-sonnet-4-5-20250929")
                .reasoning(400),
        );
        assert_eq!(attributed.reasoning_tokens, 400);
        assert_eq!(plain.cost_usd.to_bits(), attributed.cost_usd.to_bits());
        let negative = n.build_event(
            &ctx,
            &claude_row(),
            EventSpec::new(1, 0, 0, 0, CostSource::RateCard)
                .model("m")
                .reasoning(-9),
        );
        assert_eq!(negative.reasoning_tokens, 0);
    }
}
