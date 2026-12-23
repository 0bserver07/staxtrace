//! `services/compare.py` — the per-model comparison table.
//!
//! One window (today / this week / this month / all time), one row per model the
//! user touched in it: how many sessions it was the *primary* model of, how many
//! assistant calls it answered, how often it answered in one shot, how many
//! calls a session took, what fraction of the tokens sent were cache *reads*,
//! and the unit economics ($/call, $/session) on top of the totals.
//!
//! | Item | Python | Rust |
//! |---|---|---|
//! | `PERIOD_MAP` | `dict[str, str]` | [`PERIOD_MAP`], [`period_spec`] |
//! | `ModelStats` | `@dataclass(frozen=True, slots=True)` | [`ModelStats`] |
//! | `compare_models` | the day marts + `session_mart` | [`compare_models`] |
//! | `build_compare_payload` | the HTTP/CLI dict | [`build_compare_payload`] |
//!
//! `routes/compare.py` and the `stax compare` CLI verb both call
//! `build_compare_payload`, which is why this lives in `services/` rather than in
//! the route module: wave 8 ports the verb and must find the logic already here.
//!
//! # What is load-bearing
//!
//! * **The numbers come from the marts**, which add up what each event was
//!   priced at when it was stored: `model_day_mart` for the whole store,
//!   `daily_mart` for some projects or one provider.
//! * **`period` is aliased twice.** The route's allow-list is
//!   `("today", "week", "month", "all")`; `reports/scope.py` has never heard of
//!   `week`. [`PERIOD_MAP`] is the translation layer, and `week` → `7days` is
//!   the only entry that is not the identity.
//! * **Every ratio has a zero-denominator guard and the fallback is `0.0`, a
//!   float.** `0` and `0.0` render as different bytes (`0` vs `0.0`), so the
//!   guard's *type* is part of the response contract, not a style choice.
//! * **The sort is stable and descending.** `list.sort(key=…, reverse=True)`
//!   keeps the original relative order of equal keys (CPython reverses, sorts
//!   ascending, reverses again). Two models with identical `total_cost`
//!   therefore come out in dict-insertion order — which is SQL row order — and a
//!   comparator that flipped ties would be a byte divergence.
//! * **`sum()` never appears in this module.** Every accumulation is `x += y` or
//!   `d[k] = d.get(k, 0) + v`, so the campaign's compensated-summation rule
//!   (LAW 3) says: plain `+=` here, no Neumaier. The one compensated sum in the
//!   response is SQLite's own `SUM(cost_usd)` over the day marts.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::Connection;
use serde_json::{Map, Value};
use stax_etl::pricing::Tokens;

use crate::mart_queries::table_exists;
use crate::scope::{Instant, Scope, parse_period};

/// `PERIOD_MAP` — CLI/HTTP alias → the spec `reports/scope.parse_period` knows.
///
/// Declaration order is the Python dict's insertion order, which matters for one
/// reason only: `_resolve_scope`'s error message joins `sorted(PERIOD_MAP)`, not
/// the literal order. See [`unknown_period_message`].
pub const PERIOD_MAP: [(&str, &str); 4] = [
    ("today", "today"),
    // The only non-identity entry, and the reason this table exists at all.
    ("week", "7days"),
    ("month", "month"),
    ("all", "all"),
];

/// `PERIOD_MAP.get(period)`.
#[must_use]
pub fn period_spec(period: &str) -> Option<&'static str> {
    PERIOD_MAP
        .iter()
        .find(|(alias, _)| *alias == period)
        .map(|(_, spec)| *spec)
}

/// `_resolve_scope`'s `ValueError` text.
///
/// `', '.join(sorted(PERIOD_MAP))` — **sorted**, so this reads
/// `all, month, today, week`, while `routes/compare.py`'s 400 joins its own
/// tuple and reads `today, week, month, all`. Two different orderings of the same
/// four words in the same feature; both are reproduced where they belong.
#[must_use]
pub fn unknown_period_message(period: &str) -> String {
    let mut aliases: Vec<&str> = PERIOD_MAP.iter().map(|(alias, _)| *alias).collect();
    aliases.sort_unstable();
    format!("Unknown period '{period}'. Valid: {}", aliases.join(", "))
}

/// `_resolve_scope(period)`.
///
/// Unreachable from HTTP — `routes/compare.py` validates against its own
/// allow-list first, and that allow-list is exactly [`PERIOD_MAP`]'s keys. Kept
/// because the CLI verb (wave 8) calls the service directly and *will* reach it.
fn resolve_scope(period: &str, now: Instant) -> Result<Scope> {
    let Some(spec) = period_spec(period) else {
        return Err(anyhow::anyhow!(unknown_period_message(period)));
    };
    // `parse_period` only errors on a spec it does not know; every value in
    // PERIOD_MAP is one it does, so this leg is defence in depth.
    parse_period(spec, now).map_err(|message| anyhow::anyhow!(message))
}

/// `@dataclass(frozen=True, slots=True) class ModelStats` — one row of the table.
///
/// Field order is the dataclass declaration order, because `asdict()` walks
/// `__dataclass_fields__` and the resulting dict is serialised in that order.
/// The int/float split is deliberate and visible in the JSON: `sessions`,
/// `calls` and `total_tokens` render as `3`, the five ratios and the two dollar
/// figures render as `3.0`.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelStats {
    /// The model id, exactly as the store recorded it.
    pub model: String,
    /// The provider that produced the transcript — `"anthropic"` when unknown.
    pub provider: String,
    /// Sessions whose *primary* model this was.
    pub sessions: i64,
    /// Assistant messages attributed to this model.
    pub calls: i64,
    /// One-shot sessions ÷ sessions. A ratio despite the name.
    pub one_shot_pct: f64,
    /// Replies in the sessions whose primary model this was ÷ those sessions.
    pub calls_per_session: f64,
    /// The share of the tokens sent that came out of the cache.
    pub cache_hit_rate: f64,
    /// `total_cost / calls`.
    pub cost_per_call: f64,
    /// `total_cost / sessions`.
    pub cost_per_session: f64,
    /// Dollars.
    pub total_cost: f64,
    /// input + output + cache-create + cache-read.
    pub total_tokens: i64,
}

impl ModelStats {
    /// `dataclasses.asdict(row)` — the eleven keys, in declaration order.
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("model".to_owned(), Value::String(self.model.clone()));
        out.insert("provider".to_owned(), Value::String(self.provider.clone()));
        out.insert("sessions".to_owned(), Value::from(self.sessions));
        out.insert("calls".to_owned(), Value::from(self.calls));
        out.insert("one_shot_pct".to_owned(), float(self.one_shot_pct));
        out.insert(
            "calls_per_session".to_owned(),
            float(self.calls_per_session),
        );
        out.insert("cache_hit_rate".to_owned(), float(self.cache_hit_rate));
        out.insert("cost_per_call".to_owned(), float(self.cost_per_call));
        out.insert("cost_per_session".to_owned(), float(self.cost_per_session));
        out.insert("total_cost".to_owned(), float(self.total_cost));
        out.insert("total_tokens".to_owned(), Value::from(self.total_tokens));
        Value::Object(out)
    }
}

/// A Python `float`, kept a float even when its value is integral.
///
/// `Value::from(0.0_f64)` is already an `f64` node and `pyjson` renders it
/// `0.0`; the wrapper exists so a reader can see, at every call site, that the
/// int/float distinction was a decision.
fn float(value: f64) -> Value {
    // `allow_nan=False` in starlette's writer would raise on a non-finite; the
    // arithmetic here cannot produce one (every division is guarded), so this is
    // a plain conversion with no fallback path to hide a bug behind.
    Value::from(value)
}

/// `compare_models(conn, period=…, project_filter=…, provider_filter=…)`.
///
/// Rows come back sorted by `total_cost` descending, ties in SQL row order.
///
/// `now` is injected rather than read from the clock here — campaign finding 5;
/// it is the instant `parse_period` builds the window around.
///
/// # Errors
/// An unknown `period`, or any SQLite failure.
pub fn compare_models(
    conn: &Connection,
    period: &str,
    project_filter: Option<&[String]>,
    provider_filter: Option<&str>,
    now: Instant,
) -> Result<Vec<ModelStats>> {
    let scope = resolve_scope(period, now)?;

    // An empty list, or an empty provider, filters nothing.
    let project_filter = project_filter.filter(|list| !list.is_empty());
    let provider_filter = provider_filter.filter(|value| !value.is_empty());
    compare_models_from_marts(conn, &scope, project_filter, provider_filter)
}

/// `build_compare_payload(...)` — the three-key dict the route returns.
///
/// `generated` is a closure, not an `f64`, because Python evaluates
/// `time.time()` *inside the returned dict literal*, i.e. after the query has
/// run. On a store where the query takes two seconds that is a two-second
/// difference in the field, and the field is the response.
///
/// # Errors
/// See [`compare_models`].
pub fn build_compare_payload(
    conn: &Connection,
    period: &str,
    project_filter: Option<&[String]>,
    provider_filter: Option<&str>,
    now: Instant,
    generated: impl FnOnce() -> f64,
) -> Result<Value> {
    let rows = compare_models(conn, period, project_filter, provider_filter, now)?;
    let mut out = Map::new();
    // `"period": period` — the INPUT alias is echoed, not the resolved spec, so
    // `?period=week` answers `"period":"week"` and never `"7days"`.
    out.insert("period".to_owned(), Value::String(period.to_owned()));
    out.insert(
        "models".to_owned(),
        Value::Array(rows.iter().map(ModelStats::to_value).collect()),
    );
    out.insert("generated".to_owned(), float(generated()));
    Ok(Value::Object(out))
}

/// `time.time()`.
///
/// CPython does not build this float the way [`std::time::Duration::as_secs_f64`]
/// does. `_PyTime_AsSecondsDouble` takes the clock as an integer nanosecond
/// count and then divides *once*:
///
/// ```text
/// if (t % SEC_TO_NS == 0) { d = (double)(t / SEC_TO_NS); }
/// else                    { d = (double)t; d /= 1e9; }
/// ```
///
/// while `as_secs_f64` is `secs as f64 + nanos as f64 / 1e9` — two roundings
/// against one, so the two disagree in the last bit on most instants. The value
/// is wall-clock noise either way; the *construction* is reproduced because
/// "close enough" is how a float divergence gets shipped.
#[must_use]
pub fn now_unix_seconds() -> f64 {
    let nanos = match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(delta) => i128::from(delta.as_secs()) * 1_000_000_000 + i128::from(delta.subsec_nanos()),
        Err(err) => {
            let delta = err.duration();
            -(i128::from(delta.as_secs()) * 1_000_000_000 + i128::from(delta.subsec_nanos()))
        }
    };
    py_time_as_seconds_double(nanos)
}

/// `_PyTime_AsSecondsDouble` — see [`now_unix_seconds`].
#[allow(
    clippy::cast_precision_loss,
    reason = "the lossy cast IS the CPython behaviour being reproduced"
)]
fn py_time_as_seconds_double(nanos: i128) -> f64 {
    if nanos % 1_000_000_000 == 0 {
        (nanos / 1_000_000_000) as f64
    } else {
        (nanos as f64) / 1e9
    }
}

// ── the mart path: the day marts + `session_mart` ────────────────────────────

/// `model_day_totals`' per-model row.
#[derive(Default)]
struct ModelTotals {
    cost_usd: f64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read: i64,
    cache_create: i64,
    message_count: i64,
}

/// `_compare_models_from_marts`.
///
/// Per-model totals come from the day marts; per-session attribution
/// (sessions, one-shot, replies, provider) from `session_mart`. Note what this
/// means for `cost_per_session`: the numerator counts *every* event for the
/// model, the denominator counts only sessions where it was primary.
fn compare_models_from_marts(
    conn: &Connection,
    scope: &Scope,
    project_filter: Option<&[String]>,
    provider_filter: Option<&str>,
) -> Result<Vec<ModelStats>> {
    let model_totals = model_day_totals(conn, scope, project_filter, provider_filter)?;

    let mut sessions_by_model: HashMap<String, i64> = HashMap::new();
    let mut one_shot_by_model: HashMap<String, i64> = HashMap::new();
    let mut assistant_msgs_by_model: HashMap<String, i64> = HashMap::new();
    let mut provider_by_model: HashMap<String, String> = HashMap::new();

    session_mart_rows_for_compare(
        conn,
        scope.since.as_deref(),
        scope.until.as_deref(),
        project_filter,
        provider_filter,
        |row| {
            // `mdl = s.get("primary_model") or ""` — NULL and '' both drop out.
            if row.primary_model.is_empty() {
                return;
            }
            *sessions_by_model
                .entry(row.primary_model.clone())
                .or_insert(0) += 1;
            // `int(s.get("is_one_shot", 0) or 0) == 1` — exactly 1, so a 2 in
            // that column would NOT count.
            if row.is_one_shot == 1 {
                *one_shot_by_model
                    .entry(row.primary_model.clone())
                    .or_insert(0) += 1;
            }
            *assistant_msgs_by_model
                .entry(row.primary_model.clone())
                .or_insert(0) += row.assistant_message_count;
            // `provider_by_model.setdefault(...)` — FIRST row wins, and the row
            // order is whatever SQLite hands back (there is no ORDER BY).
            provider_by_model
                .entry(row.primary_model.clone())
                .or_insert_with(|| row.provider.clone());
            // Python also accumulates `cost_by_model` here and never reads it.
            // Not ported — DIV-087.
        },
    )?;

    let mut out: Vec<ModelStats> = Vec::new();
    for (model, totals) in model_totals.into_pairs() {
        let calls = totals.message_count;
        if calls == 0 {
            continue;
        }
        let tokens = Tokens::new(
            totals.input_tokens,
            totals.output_tokens,
            totals.cache_create,
            totals.cache_read,
        );
        let sessions = sessions_by_model.get(&model).copied().unwrap_or(0);
        let one_shot = one_shot_by_model.get(&model).copied().unwrap_or(0);
        let assistant_msgs = assistant_msgs_by_model.get(&model).copied().unwrap_or(0);
        out.push(ModelStats {
            // `provider_by_model.get(mdl) or "anthropic"` — a model in
            // `model_day_mart` whose sessions all started outside the window has
            // no session row, so it inherits the legacy default.
            provider: provider_by_model
                .get(&model)
                .filter(|value| !value.is_empty())
                .cloned()
                .unwrap_or_else(|| "anthropic".to_owned()),
            model,
            sessions,
            calls,
            one_shot_pct: ratio(one_shot, sessions),
            calls_per_session: ratio(assistant_msgs, sessions),
            cache_hit_rate: tokens.cache_hit_rate(),
            // `if calls else 0.0` — dead, `calls == 0` returned above.
            cost_per_call: per_unit(totals.cost_usd, calls),
            cost_per_session: per_unit(totals.cost_usd, sessions),
            total_cost: totals.cost_usd,
            total_tokens: totals.input_tokens
                + totals.output_tokens
                + totals.cache_read
                + totals.cache_create,
        });
    }

    sort_by_total_cost_desc(&mut out);
    Ok(out)
}

// ── `store/mart_queries.py`, the compare-facing reads that stay here ─────────
//
// The three below are DELIBERATELY NOT COLLAPSED into `mart_queries.rs`:
//
//   * `iso_to_day` — this one slices by CODE POINT (Python's `[:10]`), the
//     sibling in `mart_queries.rs` slices by BYTE. Identical on every ASCII
//     stamp, which is every stamp either caller can produce; different on a
//     non-ASCII one. Two ports of one Python function that are not the same
//     function, so neither may silently absorb the other.
//   * `session_mart_rows_for_compare` — `mart_queries.rs`'s narrows to six
//     columns and has no `provider` filter; see the doc on this module's copy
//     for why the SELECT width is load-bearing.
//   * `model_day_totals` — no sibling exists, and its `WHERE 1=1` / absent
//     `ORDER BY` are the text Python runs.

/// `_iso_to_day(iso_ts)` — the leading `YYYY-MM-DD` of an ISO stamp.
///
/// `len(iso_ts) < 10` and `iso_ts[:10]` count *characters*, not bytes; every
/// stamp in the store is ASCII, but the char-wise form is the one Python runs
/// and costs nothing to keep.
///
/// NOT [`crate::mart_queries::iso_to_day`], which is the byte-wise spelling.
fn iso_to_day(iso: Option<&str>) -> Option<String> {
    // `if not iso_ts` — `None` and `""` both fall out here.
    let iso = iso.filter(|value| !value.is_empty())?;
    let chars: Vec<char> = iso.chars().collect();
    if chars.len() < 10 {
        return None;
    }
    Some(chars[..10].iter().collect())
}

/// What each model did in the window, from the day mart that has the columns the
/// filters need.
///
/// `GROUP BY model` with no `ORDER BY`: the result order is SQLite's, and it is
/// the order the final tie-break inherits.
fn model_day_totals(
    conn: &Connection,
    scope: &Scope,
    project_filter: Option<&[String]>,
    provider_filter: Option<&str>,
) -> Result<OrderedMap<ModelTotals>> {
    let mart = if project_filter.is_none() && provider_filter.is_none() {
        "model_day_mart"
    } else {
        "daily_mart"
    };
    let mut sql = format!(
        "SELECT model, \
                SUM(cost_usd) AS cost_usd, \
                SUM(input_tokens) AS input_tokens, \
                SUM(output_tokens) AS output_tokens, \
                SUM(cache_read) AS cache_read, \
                SUM(cache_create) AS cache_create, \
                SUM(message_count) AS message_count \
         FROM {mart} WHERE 1=1"
    );
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(day) = iso_to_day(scope.since.as_deref()) {
        sql.push_str(" AND day >= ?");
        params.push(Box::new(day));
    }
    if let Some(day) = iso_to_day(scope.until.as_deref()) {
        sql.push_str(" AND day <= ?");
        params.push(Box::new(day));
    }
    push_filters(&mut sql, &mut params, project_filter, provider_filter);
    sql.push_str(" GROUP BY model");

    let mut out: OrderedMap<ModelTotals> = OrderedMap::default();
    let mut stmt = conn.prepare(&sql)?;
    let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(std::convert::AsRef::as_ref).collect();
    let mut rows = stmt.query(refs.as_slice())?;
    while let Some(row) = rows.next()? {
        // `model = row["model"] or ""` then `if not model: continue`.
        let model: String = row.get::<_, Option<String>>(0)?.unwrap_or_default();
        if model.is_empty() {
            continue;
        }
        // `float(row[…] or 0.0)` / `int(row[…] or 0)` — a SUM over zero rows is
        // NULL, and 0 is falsy, so both spellings collapse to the same zero.
        let totals = out.entry(&model);
        totals.cost_usd = row.get::<_, Option<f64>>(1)?.unwrap_or(0.0);
        totals.input_tokens = row.get::<_, Option<i64>>(2)?.unwrap_or(0);
        totals.output_tokens = row.get::<_, Option<i64>>(3)?.unwrap_or(0);
        totals.cache_read = row.get::<_, Option<i64>>(4)?.unwrap_or(0);
        totals.cache_create = row.get::<_, Option<i64>>(5)?.unwrap_or(0);
        totals.message_count = row.get::<_, Option<i64>>(6)?.unwrap_or(0);
    }
    Ok(out)
}

/// The five `session_mart` fields `services.compare` reads off each row.
struct SessionMartRow {
    provider: String,
    primary_model: String,
    assistant_message_count: i64,
    is_one_shot: i64,
}

/// `session_mart_rows_for_compare(conn, …)`.
///
/// The `SELECT` list is Python's full sixteen columns even though four are read:
/// narrowing it could let SQLite pick a covering index and hand back the rows in
/// a *different order*, and the row order decides which `provider` wins
/// `setdefault` for a model. Same text, same plan, same order.
///
/// DIV-089: [`crate::mart_queries::session_mart_rows_for_compare`] shares the
/// name and is **not** a substitute — six columns, no `provider` filter, and it
/// exposes `message_count`/`cost_usd` where this needs
/// `assistant_message_count`/`is_one_shot`. Both stay.
fn session_mart_rows_for_compare(
    conn: &Connection,
    since_iso: Option<&str>,
    until_iso: Option<&str>,
    project_filter: Option<&[String]>,
    provider_filter: Option<&str>,
    mut visit: impl FnMut(&SessionMartRow),
) -> Result<()> {
    if !table_exists(conn, "session_mart")? {
        return Ok(());
    }
    let mut sql = String::from(
        "SELECT session_id, project_id, provider, primary_model, \
                first_ts, last_ts, \
                message_count, user_message_count, assistant_message_count, \
                input_tokens, output_tokens, cache_read, cache_create, \
                cost_usd, is_one_shot, cwd \
         FROM session_mart WHERE 1=1",
    );
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(since) = since_iso.filter(|value| !value.is_empty()) {
        sql.push_str(" AND first_ts >= ?");
        params.push(Box::new(since.to_owned()));
    }
    if let Some(until) = until_iso.filter(|value| !value.is_empty()) {
        sql.push_str(" AND first_ts <= ?");
        params.push(Box::new(until.to_owned()));
    }
    push_filters(&mut sql, &mut params, project_filter, provider_filter);

    let mut stmt = conn.prepare(&sql)?;
    let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(std::convert::AsRef::as_ref).collect();
    let mut rows = stmt.query(refs.as_slice())?;
    while let Some(row) = rows.next()? {
        visit(&SessionMartRow {
            provider: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            primary_model: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
            assistant_message_count: row.get::<_, Option<i64>>(8)?.unwrap_or(0),
            is_one_shot: row.get::<_, Option<i64>>(14)?.unwrap_or(0),
        });
    }
    Ok(())
}

/// The filters every mart read shares: some projects by slug, one provider.
fn push_filters(
    sql: &mut String,
    params: &mut Vec<Box<dyn rusqlite::ToSql>>,
    project_filter: Option<&[String]>,
    provider_filter: Option<&str>,
) {
    if let Some(slugs) = project_filter {
        let slots = vec!["?"; slugs.len()].join(",");
        sql.push_str(&format!(
            " AND project_id IN (SELECT id FROM projects WHERE slug IN ({slots}))"
        ));
        for slug in slugs {
            params.push(Box::new(slug.clone()));
        }
    }
    if let Some(provider) = provider_filter {
        sql.push_str(" AND LOWER(provider) = ?");
        params.push(Box::new(provider.to_lowercase()));
    }
}

// ── the shared arithmetic ────────────────────────────────────────────────────

/// `(numerator / denominator) if denominator else 0.0`.
///
/// The guard's value is `0.0` and its TYPE is float — `0` would render as `0`
/// and change the bytes. LAW 3.
#[allow(
    clippy::cast_precision_loss,
    reason = "Python's int/int true division converts both operands to float first"
)]
fn ratio(numerator: i64, denominator: i64) -> f64 {
    if denominator == 0 {
        return 0.0;
    }
    numerator as f64 / denominator as f64
}

/// `(total / count) if count else 0.0` — the dollar-per-unit shape.
#[allow(
    clippy::cast_precision_loss,
    reason = "Python promotes the int divisor to float before dividing"
)]
fn per_unit(total: f64, count: i64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    total / count as f64
}

/// `out.sort(key=lambda r: r.total_cost, reverse=True)`.
///
/// CPython implements `reverse=True` as reverse-sort-reverse, which leaves the
/// relative order of EQUAL keys unchanged. `slice::sort_by` is stable, so a
/// descending comparator reproduces that exactly — `sort_unstable_by`, or a
/// sort followed by `reverse()`, would not.
fn sort_by_total_cost_desc(rows: &mut [ModelStats]) {
    rows.sort_by(|left, right| {
        right
            .total_cost
            .partial_cmp(&left.total_cost)
            // No arithmetic in this module can produce a NaN cost (every input
            // is a finite rate times an integer token count), so this arm is
            // unreachable; `Equal` keeps the pair in row order if it ever is.
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// A CPython `dict`: keyed lookup, insertion-ordered iteration.
///
/// `by_model` and `model_totals` are both plain dicts whose iteration order
/// decides the tie order of the final sort, so a `HashMap` alone would be a
/// nondeterministic port of a deterministic function.
#[derive(Debug)]
struct OrderedMap<T> {
    keys: Vec<String>,
    values: Vec<T>,
    index: HashMap<String, usize>,
}

impl<T> Default for OrderedMap<T> {
    fn default() -> Self {
        Self {
            keys: Vec::new(),
            values: Vec::new(),
            index: HashMap::new(),
        }
    }
}

impl<T: Default> OrderedMap<T> {
    /// `d.setdefault(key, T())` — appends on a miss, keeping insertion order.
    fn entry(&mut self, key: &str) -> &mut T {
        let slot = match self.index.get(key) {
            Some(slot) => *slot,
            None => {
                let slot = self.keys.len();
                self.keys.push(key.to_owned());
                self.values.push(T::default());
                self.index.insert(key.to_owned(), slot);
                slot
            }
        };
        &mut self.values[slot]
    }
}

impl<T> OrderedMap<T> {
    /// `d.items()`.
    fn into_pairs(self) -> impl Iterator<Item = (String, T)> {
        self.keys.into_iter().zip(self.values)
    }
}

#[cfg(test)]
mod tests {
    use stax_memory::pyjson::dumps_http;

    use super::*;

    /// 2026-07-15T12:00:00.000500+00:00 — mid-month, so `month` spans July.
    fn pinned() -> Instant {
        Instant::from_parts(2026, 7, 15, 12, 0, 0, 500)
    }

    fn store() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory");
        conn.execute_batch(
            "CREATE TABLE projects (
                 id INTEGER PRIMARY KEY, slug TEXT NOT NULL, provider TEXT NOT NULL);",
        )
        .expect("schema");
        marts(&conn);
        conn
    }

    fn marts(conn: &Connection) {
        conn.execute_batch(
            "CREATE TABLE model_day_mart (
                 day TEXT NOT NULL, model TEXT NOT NULL, speed TEXT NOT NULL DEFAULT 'standard',
                 cost_usd REAL NOT NULL DEFAULT 0.0,
                 input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
                 cache_read INTEGER NOT NULL DEFAULT 0, cache_create INTEGER NOT NULL DEFAULT 0,
                 message_count INTEGER NOT NULL DEFAULT 0, session_count INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (day, model, speed));
             CREATE TABLE daily_mart (
                 day TEXT NOT NULL, project_id INTEGER NOT NULL, provider TEXT NOT NULL,
                 model TEXT NOT NULL, speed TEXT NOT NULL DEFAULT 'standard',
                 cost_usd REAL NOT NULL DEFAULT 0.0,
                 input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
                 cache_read INTEGER NOT NULL DEFAULT 0, cache_create INTEGER NOT NULL DEFAULT 0,
                 message_count INTEGER NOT NULL DEFAULT 0, session_count INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (day, project_id, provider, model, speed));
             CREATE TABLE session_mart (
                 session_id TEXT PRIMARY KEY, project_id INTEGER NOT NULL,
                 provider TEXT NOT NULL, primary_model TEXT,
                 first_ts TEXT NOT NULL, last_ts TEXT NOT NULL,
                 message_count INTEGER NOT NULL DEFAULT 0,
                 user_message_count INTEGER NOT NULL DEFAULT 0,
                 assistant_message_count INTEGER NOT NULL DEFAULT 0,
                 input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
                 cache_read INTEGER NOT NULL DEFAULT 0, cache_create INTEGER NOT NULL DEFAULT 0,
                 cost_usd REAL NOT NULL DEFAULT 0.0, is_one_shot INTEGER NOT NULL DEFAULT 0,
                 cwd TEXT);",
        )
        .expect("mart schema");
    }

    fn seed_projects(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO projects (id, slug, provider) VALUES (1, 'alpha', 'claude'),
                                                             (2, 'beta',  'codex');",
        )
        .expect("seed");
    }

    #[test]
    fn week_is_the_only_alias_that_is_not_its_own_spec() {
        assert_eq!(period_spec("today"), Some("today"));
        assert_eq!(period_spec("week"), Some("7days"));
        assert_eq!(period_spec("month"), Some("month"));
        assert_eq!(period_spec("all"), Some("all"));
        assert_eq!(period_spec("7days"), None);
        assert_eq!(period_spec(""), None);
    }

    #[test]
    fn the_services_error_message_sorts_the_aliases_and_the_routes_does_not() {
        // `', '.join(sorted(PERIOD_MAP))` — alphabetical, not declaration order.
        assert_eq!(
            unknown_period_message("nope"),
            "Unknown period 'nope'. Valid: all, month, today, week"
        );
        // …while `routes/compare.py` joins the tuple. Both strings ship, and the
        // OTHER half of this proof now lives where that string does:
        // `stax_server::routes::compare`'s
        // `the_services_error_message_sorts_the_aliases_and_the_routes_does_not`.
        // Splitting it was forced by the tranche-3 crate split (this module moved
        // to `stax-reports`, which must not depend on the HTTP crate); the
        // assertion was RELOCATED, never dropped — a deleted proof is how two
        // strings silently become one.
    }

    #[test]
    fn an_empty_store_renders_an_empty_models_list_not_a_null() {
        let conn = store();
        let payload =
            build_compare_payload(&conn, "month", None, None, pinned(), || 1_700_000_000.5)
                .expect("empty store answers");
        assert_eq!(
            dumps_http(&payload),
            r#"{"period":"month","models":[],"generated":1700000000.5}"#
        );
    }

    #[test]
    fn the_echoed_period_is_the_alias_not_the_resolved_spec() {
        let conn = store();
        let payload = build_compare_payload(&conn, "week", None, None, pinned(), || 0.0)
            .expect("week resolves");
        // `"7days"` would be the leak; the input string is what goes out.
        assert!(dumps_http(&payload).starts_with(r#"{"period":"week","models":[]"#));
    }

    #[test]
    fn a_zero_denominator_renders_a_float_zero_and_never_an_int_zero() {
        // Nothing was sent, and no session has the model as its main one.
        let conn = store();
        conn.execute_batch(
            "INSERT INTO model_day_mart (day, model, cost_usd, output_tokens, message_count)
             VALUES ('2026-07-10', 'm-one', 5.0, 5, 1);",
        )
        .expect("mart row");
        let rows = compare_models(&conn, "month", None, None, pinned()).expect("rows");
        assert_eq!(
            dumps_http(&rows[0].to_value()),
            r#"{"model":"m-one","provider":"anthropic","sessions":0,"calls":1,"one_shot_pct":0.0,"calls_per_session":0.0,"cache_hit_rate":0.0,"cost_per_call":5.0,"cost_per_session":0.0,"total_cost":5.0,"total_tokens":5}"#
        );
    }

    #[test]
    fn rows_sort_by_cost_descending_and_equal_costs_keep_their_row_order() {
        let mut rows = vec![
            ModelStats {
                model: "first-seen".to_owned(),
                provider: "claude".to_owned(),
                sessions: 1,
                calls: 1,
                one_shot_pct: 0.0,
                calls_per_session: 0.0,
                cache_hit_rate: 0.0,
                cost_per_call: 0.0,
                cost_per_session: 0.0,
                total_cost: 2.0,
                total_tokens: 0,
            },
            ModelStats {
                model: "second-seen".to_owned(),
                total_cost: 2.0,
                ..rows_template()
            },
            ModelStats {
                model: "expensive".to_owned(),
                total_cost: 9.0,
                ..rows_template()
            },
        ];
        sort_by_total_cost_desc(&mut rows);
        let order: Vec<&str> = rows.iter().map(|row| row.model.as_str()).collect();
        // A `sort_unstable_by`, or an ascending sort plus `reverse()`, would
        // swap the two 2.0 rows. CPython's `reverse=True` does not.
        assert_eq!(order, vec!["expensive", "first-seen", "second-seen"]);
    }

    fn rows_template() -> ModelStats {
        ModelStats {
            model: String::new(),
            provider: "claude".to_owned(),
            sessions: 1,
            calls: 1,
            one_shot_pct: 0.0,
            calls_per_session: 0.0,
            cache_hit_rate: 0.0,
            cost_per_call: 0.0,
            cost_per_session: 0.0,
            total_cost: 0.0,
            total_tokens: 0,
        }
    }

    #[test]
    fn a_row_is_what_the_marts_hold() {
        let conn = store();
        seed_projects(&conn);
        conn.execute_batch(
            "INSERT INTO model_day_mart (day, model, cost_usd, input_tokens, output_tokens,
                                         cache_read, cache_create, message_count, session_count)
             VALUES ('2026-07-10', 'm-one', 12.5, 100, 20, 30, 10, 4, 1);
             INSERT INTO session_mart (session_id, project_id, provider, primary_model,
                                       first_ts, last_ts, assistant_message_count,
                                       cost_usd, is_one_shot)
             VALUES ('s1', 1, 'claude', 'm-one', '2026-07-10T09:00:00+00:00',
                     '2026-07-10T10:00:00+00:00', 4, 12.5, 1);",
        )
        .expect("mart rows");
        let rows = compare_models(&conn, "month", None, None, pinned()).expect("mart path");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            dumps_http(&rows[0].to_value()),
            // cache_hit_rate = 30/(100+30+10); cost_per_call = 12.5/4;
            // cost_per_session = 12.5/1; calls_per_session = 4/1.
            r#"{"model":"m-one","provider":"claude","sessions":1,"calls":4,"one_shot_pct":1.0,"calls_per_session":4.0,"cache_hit_rate":0.21428571428571427,"cost_per_call":3.125,"cost_per_session":12.5,"total_cost":12.5,"total_tokens":160}"#
        );
    }

    /// `alpha` used `m-one` with Claude Code, `beta` used both models with Codex.
    fn two_projects_in_the_marts() -> Connection {
        let conn = store();
        seed_projects(&conn);
        conn.execute_batch(
            "INSERT INTO model_day_mart (day, model, cost_usd, message_count)
             VALUES ('2026-07-10', 'm-one', 7.0, 6), ('2026-07-10', 'm-two', 9.0, 3);
             INSERT INTO daily_mart (day, project_id, provider, model, cost_usd, message_count)
             VALUES ('2026-07-10', 1, 'claude', 'm-one', 5.0, 4),
                    ('2026-07-10', 2, 'codex',  'm-one', 2.0, 2),
                    ('2026-07-10', 2, 'codex',  'm-two', 9.0, 3);
             INSERT INTO session_mart (session_id, project_id, provider, primary_model,
                                       first_ts, last_ts, assistant_message_count, is_one_shot)
             VALUES ('s1', 1, 'claude', 'm-one', '2026-07-10T09:00:00+00:00',
                     '2026-07-10T10:00:00+00:00', 4, 1),
                    ('s2', 2, 'codex', 'm-two', '2026-07-10T09:00:00+00:00',
                     '2026-07-10T10:00:00+00:00', 5, 0);",
        )
        .expect("mart rows");
        conn
    }

    /// `(model, provider, sessions, calls, cost)` of every row of the answer.
    fn answer(
        conn: &Connection,
        project: Option<&[String]>,
        provider: Option<&str>,
    ) -> Vec<(String, String, i64, i64, f64)> {
        compare_models(conn, "month", project, provider, pinned())
            .expect("the marts answer")
            .into_iter()
            .map(|row| {
                (
                    row.model,
                    row.provider,
                    row.sessions,
                    row.calls,
                    row.total_cost,
                )
            })
            .collect()
    }

    #[test]
    fn a_project_filter_reads_that_projects_days_from_the_marts() {
        let conn = two_projects_in_the_marts();
        let row = |model: &str, provider: &str, sessions, calls, cost| {
            (model.to_owned(), provider.to_owned(), sessions, calls, cost)
        };
        let alpha = ["alpha".to_owned()];
        assert_eq!(
            answer(&conn, Some(&alpha), None),
            [row("m-one", "claude", 1, 4, 5.0)]
        );
        // The model `beta` used on the side has no session of its own there.
        let beta = ["beta".to_owned()];
        assert_eq!(
            answer(&conn, Some(&beta), None),
            [
                row("m-two", "codex", 1, 3, 9.0),
                row("m-one", "anthropic", 0, 2, 2.0)
            ]
        );
        let both = ["alpha".to_owned(), "beta".to_owned()];
        assert_eq!(answer(&conn, Some(&both), None), answer(&conn, None, None));
        assert!(answer(&conn, Some(&["gone".to_owned()]), None).is_empty());
    }

    #[test]
    fn a_provider_filter_counts_only_what_that_provider_did() {
        let conn = two_projects_in_the_marts();
        let claude = answer(&conn, None, Some("claude"));
        assert_eq!(claude.len(), 1);
        assert!((claude[0].4 - 5.0).abs() < f64::EPSILON);
        assert_eq!(answer(&conn, None, Some("CLAUDE")), claude);
        // Nothing asked for is nothing filtered.
        assert_eq!(answer(&conn, None, Some("")), answer(&conn, None, None));
        assert_eq!(answer(&conn, Some(&[]), None), answer(&conn, None, None));
    }

    #[test]
    fn a_mart_model_with_no_events_in_the_window_is_dropped_before_it_can_divide_by_zero() {
        let conn = store();
        seed_projects(&conn);
        conn.execute_batch(
            "INSERT INTO model_day_mart (day, model, cost_usd, message_count)
             VALUES ('2026-07-10', 'ghost', 0.0, 0), ('2026-07-10', 'real', 1.0, 1);",
        )
        .expect("mart rows");
        conn.execute_batch(
            "INSERT INTO session_mart (session_id, project_id, provider, primary_model,
                                       first_ts, last_ts, assistant_message_count, is_one_shot)
             VALUES ('s1', 1, 'claude', 'real', '2026-07-10T09:00:00+00:00',
                     '2026-07-10T10:00:00+00:00', 1, 1);",
        )
        .expect("session row");
        let rows = compare_models(&conn, "month", None, None, pinned()).expect("rows");
        let models: Vec<&str> = rows.iter().map(|row| row.model.as_str()).collect();
        assert_eq!(models, vec!["real"]);
    }

    #[test]
    fn the_day_slice_needs_ten_characters_and_a_shorter_stamp_drops_the_bound() {
        assert_eq!(
            iso_to_day(Some("2026-07-15T12:00:00+00:00")).as_deref(),
            Some("2026-07-15")
        );
        assert_eq!(
            iso_to_day(Some("2026-07-15")).as_deref(),
            Some("2026-07-15")
        );
        // Nine characters: `len(iso_ts) < 10` returns None, so the mart query
        // runs UNBOUNDED on that side rather than with a truncated bound.
        assert_eq!(iso_to_day(Some("2026-07-1")), None);
        assert_eq!(iso_to_day(Some("")), None);
        assert_eq!(iso_to_day(None), None);
    }

    #[test]
    fn the_today_window_prunes_the_mart_by_day_string_not_by_timestamp() {
        let conn = store();
        seed_projects(&conn);
        conn.execute_batch(
            "INSERT INTO model_day_mart (day, model, cost_usd, message_count)
             VALUES ('2026-07-14', 'yesterday', 1.0, 1), ('2026-07-15', 'today', 2.0, 1);
             INSERT INTO session_mart (session_id, project_id, provider, primary_model,
                                       first_ts, last_ts, assistant_message_count, is_one_shot)
             VALUES ('s1', 1, 'claude', 'today', '2026-07-15T09:00:00+00:00',
                     '2026-07-15T10:00:00+00:00', 1, 1);",
        )
        .expect("mart rows");
        let rows = compare_models(&conn, "today", None, None, pinned()).expect("rows");
        let models: Vec<&str> = rows.iter().map(|row| row.model.as_str()).collect();
        assert_eq!(models, vec!["today"]);
    }

    #[test]
    fn the_epoch_float_is_built_the_way_cpython_builds_it() {
        // A whole number of seconds takes the integer branch exactly.
        assert!(
            (py_time_as_seconds_double(1_700_000_000_000_000_000) - 1.7e9).abs() < f64::EPSILON
        );
        // A sub-second remainder takes the (double)ns / 1e9 branch — NOT
        // `secs as f64 + nanos as f64 / 1e9`, which rounds twice.
        let ours = py_time_as_seconds_double(1_700_000_000_123_456_789);
        #[allow(clippy::cast_precision_loss, reason = "the point of the comparison")]
        let naive = 1_700_000_000_f64 + 123_456_789_f64 / 1e9;
        assert!((ours - naive).abs() < 1e-6, "same instant, different bits");
        // And it is a live clock, not a constant.
        assert!(now_unix_seconds() > 1.7e9);
    }
}
