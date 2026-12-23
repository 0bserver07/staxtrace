//! `routes/pricing.py::assemble_pricing_health` — the pricing-health report,
//! shared by `GET /api/pricing/doctor` and `stax pricing doctor`.
//!
//! # Why it lives here and not in the route module
//!
//! `cli.py:4896` is `from stackunderflow.routes.pricing import
//! assemble_pricing_health` — the CLI verb imports the *route's* assembler, the
//! same construction `worktrees` uses ("so they never disagree"). `stax-cli`
//! may not link `stax-server` (DIV-279), so the shared home is this crate, and
//! `crates/stax-server/src/routes/pricing.rs` is left as the HTTP shell that
//! parses two query parameters and calls [`assemble_pricing_health`]. That is
//! DIV-375's close applied before the fork rather than after it.
//!
//! # A price is not enough
//!
//! A model newer than the table is priced like the version before it, so "it has
//! a price" does not mean the price is known. The report keeps the two apart:
//! `assumed_models` have a price by way of an earlier version, `unpriced_models`
//! have none.

use rusqlite::Connection;
use serde_json::{Map, Value};
use stax_etl::pricing::costs::PricingEngine;
use stax_etl::pricing::{Tokens, today};
// `round_py` is `round(x, n)` and `neumaier_sum` is CPython's `sum()` over
// floats.
use stax_etl::stats::aggregator::{neumaier_sum, round_py as round_half_even};

use crate::mart_queries::table_exists;

/// `DEFAULT_LIMIT` — per-list cap; the full counts stay in `summary`.
pub const DEFAULT_LIMIT: i64 = 50;
/// `_BILLABLE_SOURCES`.
const BILLABLE_SOURCES: [&str; 2] = ["rate_card", "live"];
/// A model without a price is guessed to cost what this one does.
const GUESS: &str = "claude-sonnet-4-6";
// ── the assembler ────────────────────────────────────────────────────────────

/// `assemble_pricing_health` — read-only, and complete even on a cold store.
///
/// # Errors
/// Any SQLite error from the three sweeps.
pub fn assemble_pricing_health(
    conn: &Connection,
    engine: &PricingEngine,
    limit: i64,
) -> anyhow::Result<Value> {
    if !table_exists(conn, "usage_events")? {
        return Ok(empty_payload(engine));
    }

    let (mut unpriced, mut assumed) = unlisted_models(conn, engine)?;
    let mut unknown = unknown_cost_source(conn, engine)?;
    let violation_rows = unknown_nonzero_cost_rows(conn)?;
    let (total_events, total_cost) = totals(conn)?;

    // `sort(key=lambda d: -(d["estimated_delta_usd"] or 0.0))` — a STABLE sort
    // on the negated delta, so ties keep the GROUP BY order SQLite produced.
    sort_by_negated_delta(&mut unpriced);
    sort_by_negated_delta(&mut unknown);

    let billable_unpriced: Vec<&Value> = unpriced
        .iter()
        .filter(|row| {
            row.get("billable")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .collect();
    // `ok` reflects HARD defects only: no billable row against an unresolvable
    // model, and no `unknown` row carrying a nonzero cost. Correctly-stamped
    // exotic models are warnings, not failures.
    let ok = billable_unpriced.is_empty() && violation_rows == 0;
    let billable_count = billable_unpriced.len();

    // `sum(... or 0.0)` over a Python list is Neumaier-compensated (gh-100425),
    // so a plain `+=` chain can drift 1-2 ULP past a few thousand rows. The
    // exposure figure is rounded to 6 dp afterwards, which usually hides it —
    // "usually" is not a parity argument, so the compensated sum it is.
    let exposure = round_half_even(
        neumaier_sum(unpriced.iter().map(|row| {
            row.get("estimated_delta_usd")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        })),
        6,
    );

    let mut summary = Map::new();
    summary.insert("total_events".to_owned(), Value::from(total_events));
    summary.insert(
        "total_cost_usd".to_owned(),
        Value::from(round_half_even(total_cost, 6)),
    );
    summary.insert(
        "unpriced_model_count".to_owned(),
        Value::from(unpriced.len()),
    );
    summary.insert(
        "billable_unpriced_model_count".to_owned(),
        Value::from(billable_count),
    );
    summary.insert(
        "unknown_cost_source_model_count".to_owned(),
        Value::from(unknown.len()),
    );
    summary.insert(
        "unknown_nonzero_cost_rows".to_owned(),
        Value::from(violation_rows),
    );
    summary.insert(
        "estimated_unpriced_exposure_usd".to_owned(),
        Value::from(exposure),
    );
    summary.insert("assumed_model_count".to_owned(), Value::from(assumed.len()));

    let cap = usize::try_from(limit.max(0)).unwrap_or(usize::MAX);
    unpriced.truncate(cap);
    assumed.truncate(cap);
    unknown.truncate(cap);

    let mut payload = Map::new();
    payload.insert("ok".to_owned(), Value::Bool(ok));
    payload.insert("summary".to_owned(), Value::Object(summary));
    payload.insert("unpriced_models".to_owned(), Value::Array(unpriced));
    payload.insert("assumed_models".to_owned(), Value::Array(assumed));
    payload.insert("unknown_cost_source".to_owned(), Value::Array(unknown));
    payload.insert("prices".to_owned(), prices(engine));
    Ok(Value::Object(payload))
}

fn sort_by_negated_delta(rows: &mut [Value]) {
    rows.sort_by(|a, b| {
        let key = |row: &Value| {
            -row.get("estimated_delta_usd")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        };
        key(a)
            .partial_cmp(&key(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
}

/// The price table this build carries: how many names it knows, and the day it
/// was last compared with the vendors' own pages.
fn prices(engine: &PricingEngine) -> Value {
    serde_json::json!({
        "models": engine.rate_card(&today()).len(),
        "checked": engine.checked(),
    })
}

fn empty_payload(engine: &PricingEngine) -> Value {
    let mut summary = Map::new();
    summary.insert("total_events".to_owned(), Value::from(0));
    summary.insert("total_cost_usd".to_owned(), Value::from(0.0));
    summary.insert("unpriced_model_count".to_owned(), Value::from(0));
    summary.insert("billable_unpriced_model_count".to_owned(), Value::from(0));
    summary.insert("unknown_cost_source_model_count".to_owned(), Value::from(0));
    summary.insert("unknown_nonzero_cost_rows".to_owned(), Value::from(0));
    summary.insert(
        "estimated_unpriced_exposure_usd".to_owned(),
        Value::from(0.0),
    );
    summary.insert("assumed_model_count".to_owned(), Value::from(0));

    let mut payload = Map::new();
    payload.insert("ok".to_owned(), Value::Bool(true));
    payload.insert("summary".to_owned(), Value::Object(summary));
    payload.insert("unpriced_models".to_owned(), Value::Array(Vec::new()));
    payload.insert("assumed_models".to_owned(), Value::Array(Vec::new()));
    payload.insert("unknown_cost_source".to_owned(), Value::Array(Vec::new()));
    payload.insert("prices".to_owned(), prices(engine));
    Value::Object(payload)
}

// ── dimension builders ───────────────────────────────────────────────────────

/// One `GROUP BY provider, model` row, for either sweep.
///
/// The two queries select the same measures in a different column order; one
/// struct carries both so neither `query_map` closure needs a nine-tuple (and
/// so the field names, rather than an index, say which measure is which).
struct ModelRollup {
    provider: Option<String>,
    model: String,
    events: i64,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_create_tokens: i64,
    cost_usd: f64,
    sources: Option<String>,
}

/// Every `(provider, model)` the rate card does not list: those without a price,
/// and those priced like an earlier version of the model.
fn unlisted_models(
    conn: &Connection,
    engine: &PricingEngine,
) -> anyhow::Result<(Vec<Value>, Vec<Value>)> {
    let mut stmt = conn.prepare(
        "SELECT provider, model, \
                COUNT(*)                  AS events, \
                SUM(input_tokens)         AS it, \
                SUM(output_tokens)        AS ot, \
                SUM(cache_read_tokens)    AS crt, \
                SUM(cache_create_tokens)  AS cct, \
                SUM(cost_usd)             AS cost, \
                GROUP_CONCAT(DISTINCT cost_source) AS sources \
         FROM usage_events \
         WHERE model <> '' \
         GROUP BY provider, model",
    )?;
    let rows: Vec<ModelRollup> = stmt
        .query_map([], |row| {
            Ok(ModelRollup {
                provider: row.get(0)?,
                model: row.get(1)?,
                events: row.get(2)?,
                input_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                output_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                cache_read_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                cache_create_tokens: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                cost_usd: row.get::<_, Option<f64>>(7)?.unwrap_or(0.0),
                sources: row.get(8)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut out = Vec::new();
    let mut assumed = Vec::new();
    for row in rows {
        let ModelRollup {
            provider,
            model,
            events,
            input_tokens: it,
            output_tokens: ot,
            cache_read_tokens: crt,
            cache_create_tokens: cct,
            cost_usd: cost,
            sources,
        } = row;
        if let Some(found) = engine.find(&model) {
            if !found.same {
                assumed.push(serde_json::json!({
                    "provider": provider,
                    "model": model,
                    "events": events,
                    "cost_usd": round_half_even(cost, 6),
                    "priced_like": found.id,
                }));
            }
            continue;
        }
        let est = estimate(engine, &model, &Tokens::new(it, ot, cct, crt));
        // `sorted(s for s in (r["sources"] or "").split(",") if s)` — a plain
        // string sort, and the empty pieces are dropped BEFORE sorting.
        let mut source_list: Vec<String> = sources
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        source_list.sort();
        let billable = source_list
            .iter()
            .any(|s| BILLABLE_SOURCES.contains(&s.as_str()));

        let mut obj = Map::new();
        obj.insert(
            "provider".to_owned(),
            provider.map_or(Value::Null, Value::from),
        );
        obj.insert("model".to_owned(), Value::from(model));
        obj.insert("events".to_owned(), Value::from(events));
        obj.insert("input_tokens".to_owned(), Value::from(it));
        obj.insert("output_tokens".to_owned(), Value::from(ot));
        obj.insert("cache_read_tokens".to_owned(), Value::from(crt));
        obj.insert("cache_create_tokens".to_owned(), Value::from(cct));
        obj.insert(
            "current_cost_usd".to_owned(),
            Value::from(round_half_even(cost, 6)),
        );
        obj.insert("estimated_cost_usd".to_owned(), optional_round(est, est));
        obj.insert(
            "estimated_delta_usd".to_owned(),
            optional_round(est, est - cost),
        );
        obj.insert(
            "cost_sources".to_owned(),
            Value::Array(source_list.into_iter().map(Value::from).collect()),
        );
        obj.insert("billable".to_owned(), Value::Bool(billable));
        out.push(Value::Object(obj));
    }
    Ok((out, assumed))
}

/// `_unknown_cost_source` — per-model rollup of `cost_source='unknown'` rows.
fn unknown_cost_source(conn: &Connection, engine: &PricingEngine) -> anyhow::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT provider, model, \
                COUNT(*)                  AS events, \
                SUM(cost_usd)             AS cost, \
                SUM(input_tokens)         AS it, \
                SUM(output_tokens)        AS ot, \
                SUM(cache_read_tokens)    AS crt, \
                SUM(cache_create_tokens)  AS cct \
         FROM usage_events \
         WHERE cost_source = 'unknown' \
         GROUP BY provider, model",
    )?;
    let rows: Vec<ModelRollup> = stmt
        .query_map([], |row| {
            Ok(ModelRollup {
                provider: row.get(0)?,
                model: row.get(1)?,
                events: row.get(2)?,
                cost_usd: row.get::<_, Option<f64>>(3)?.unwrap_or(0.0),
                input_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                output_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                cache_read_tokens: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                cache_create_tokens: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                sources: None,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let ModelRollup {
            provider,
            model,
            events,
            cost_usd: cost,
            input_tokens: it,
            output_tokens: ot,
            cache_read_tokens: crt,
            cache_create_tokens: cct,
            ..
        } = row;
        // No model name, no guess.
        let est = if model.is_empty() {
            0.0
        } else {
            estimate(engine, &model, &Tokens::new(it, ot, cct, crt))
        };
        let mut obj = Map::new();
        obj.insert(
            "provider".to_owned(),
            provider.map_or(Value::Null, Value::from),
        );
        obj.insert("model".to_owned(), Value::from(model));
        obj.insert("events".to_owned(), Value::from(events));
        // `it + ot + crt + cct` — Python ints, so no overflow to reproduce.
        obj.insert(
            "tokens".to_owned(),
            Value::from(
                it.saturating_add(ot)
                    .saturating_add(crt)
                    .saturating_add(cct),
            ),
        );
        obj.insert("cost_usd".to_owned(), Value::from(round_half_even(cost, 6)));
        obj.insert("estimated_cost_usd".to_owned(), optional_round(est, est));
        obj.insert(
            "estimated_delta_usd".to_owned(),
            optional_round(est, est - cost),
        );
        out.push(Value::Object(obj));
    }
    Ok(out)
}

/// What `tokens` may have cost: `model`'s price if it has one, else a guess.
fn estimate(engine: &PricingEngine, model: &str, tokens: &Tokens) -> f64 {
    let model = engine.find(model).map_or(GUESS, |_| model);
    engine
        .compute_cost(tokens, model, "standard", &today())
        .total_cost
}

/// `round(value, 6) if est > 0 else None` — the gate is on `est`, not `value`.
fn optional_round(est: f64, value: f64) -> Value {
    if est > 0.0 {
        Value::from(round_half_even(value, 6))
    } else {
        Value::Null
    }
}

fn unknown_nonzero_cost_rows(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COUNT(*) AS n FROM usage_events WHERE cost_source = 'unknown' AND cost_usd <> 0",
        [],
        |row| row.get(0),
    )
}

fn totals(conn: &Connection) -> rusqlite::Result<(i64, f64)> {
    conn.query_row(
        "SELECT COUNT(*) AS n, COALESCE(SUM(cost_usd), 0.0) AS c FROM usage_events",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

// ── shared numerics ──────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cold_store_is_healthy_and_says_which_prices_it_has() {
        let conn = Connection::open_in_memory().expect("in-memory");
        let report =
            assemble_pricing_health(&conn, &PricingEngine::embedded(), 50).expect("assembles");
        assert_eq!(report["ok"], true);
        assert_eq!(report["summary"]["total_events"], 0);
        assert!(report["prices"]["models"].as_u64() > Some(100));
        let checked = report["prices"]["checked"].as_str().expect("a day");
        assert_eq!(checked.len(), "2026-12-23".len(), "{checked}");
    }

    #[test]
    fn a_model_is_listed_assumed_or_without_a_price() {
        let conn = Connection::open_in_memory().expect("in-memory");
        conn.execute_batch(
            "CREATE TABLE usage_events (provider TEXT, model TEXT, input_tokens INTEGER,
                 output_tokens INTEGER, cache_read_tokens INTEGER, cache_create_tokens INTEGER,
                 cost_usd REAL, cost_source TEXT);
             INSERT INTO usage_events VALUES
                 ('claude', 'claude-opus-5-6', 1000000, 0, 0, 0, 4.0, 'rate_card'),
                 ('claude', 'claude-opus-5-99', 1000000, 0, 0, 0, 4.0, 'assumed'),
                 ('opencode', 'big-pickle', 1000000, 0, 0, 0, 0.0, 'unknown');",
        )
        .expect("store");
        let engine = PricingEngine::embedded();
        let report = assemble_pricing_health(&conn, &engine, 50).expect("assembles");
        assert_eq!(report["ok"], true);
        assert_eq!(
            report["assumed_models"],
            serde_json::json!([{
                "provider": "claude", "model": "claude-opus-5-99", "events": 1,
                "cost_usd": 4.0, "priced_like": "claude-opus-5-6",
            }])
        );
        assert_eq!(report["unpriced_models"].as_array().map(Vec::len), Some(1));
        assert_eq!(report["unpriced_models"][0]["model"], "big-pickle");
        assert_eq!(report["unpriced_models"][0]["estimated_cost_usd"], 3.0);
        assert_eq!(report["unknown_cost_source"][0]["model"], "big-pickle");
    }

    #[test]
    fn a_negative_limit_empties_the_lists_rather_than_panicking() {
        // `unpriced[: max(0, limit)]` — Python's slice, reproduced. A naive
        // `truncate(limit as usize)` on -1 would be a wrapping no-op instead.
        let mut rows = vec![Value::from(1), Value::from(2)];
        let limit: i64 = -1;
        let cap = usize::try_from(limit.max(0)).unwrap_or(usize::MAX);
        rows.truncate(cap);
        assert!(rows.is_empty());
    }

    #[test]
    fn round_is_bankers_on_the_decimal_expansion() {
        assert!((round_half_even(0.000_000_5, 6) - 0.0).abs() < f64::EPSILON);
        assert!((round_half_even(1.234_567_5, 6) - 1.234_568).abs() < 1e-12);
    }

    #[test]
    fn the_compensated_sum_matches_a_plain_one_on_short_input() {
        let values = [1.5_f64, 2.25, -0.75];
        assert!((neumaier_sum(values.into_iter()) - 3.0).abs() < f64::EPSILON);
    }
}
