//! `GET /api/whatif`: what a project's tokens, or all of them, would cost on the
//! models vendors offer today.
//!
//! It is the same tokens at other prices, no more. Another model splits text into
//! tokens its own way and may need more or fewer of them for the same work.

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::routing::get;
use rusqlite::{Connection, params_from_iter};
use serde_json::{Value, json};
use stax_etl::pricing::{PricingEngine, Usage, today};

use crate::currency::active_currency_payload;
use crate::json::{HandlerResult, HttpError, JsonBody, join_failure};
use crate::pyops::path_name;
use crate::qs::Query;
use crate::services::mart_queries::table_exists;
use crate::state::AppState;

/// Mount this module's endpoints onto `router`.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router.route("/api/whatif", get(get_whatif))
}

/// What was used, what it cost, and the models it was used on.
#[derive(Debug, Default)]
struct Spent {
    used: Usage,
    cost_usd: f64,
    models: Vec<String>,
}

// ── GET /api/whatif ──────────────────────────────────────────────────────────

async fn get_whatif(State(state): State<AppState>, RawQuery(raw): RawQuery) -> HandlerResult {
    let query = Query::parse(raw.as_deref().unwrap_or_default());
    // An empty `log_path=` is none: the project that is open, or everything.
    let path = match query.get("log_path").filter(|path| !path.is_empty()) {
        Some(path) => path.to_owned(),
        None => state.current_project().log_path.unwrap_or_default(),
    };
    let slug = (!path.is_empty()).then(|| path_name(&path));
    let currency = active_currency_payload(&state.config().currency);

    let answer = move || -> Result<Value, HttpError> {
        let conn = state.connect().map_err(|err| failed(&err))?;
        let engine =
            crate::pricing::engine(&conn, state.package_dir()).map_err(|err| failed(&err))?;
        let projects = slug.as_deref().map(|slug| projects(&conn, slug));
        let spent = spent(&conn, &engine, projects.transpose()?.as_deref());
        let mut answer = compared(&engine, &spent.map_err(|err| failed(&err))?);
        let scope = if slug.is_some() { "project" } else { "all" };
        answer["scope"] = scope.into();
        answer["project_slug"] = slug.into();
        answer["currency"] = currency;
        Ok(answer)
    };
    let answer = tokio::task::spawn_blocking(answer);
    let answer = answer.await.map_err(|err| join_failure(&err))??;
    Ok(JsonBody::ok(answer))
}

/// What was spent, and what it would cost on each model, the cheapest first.
fn compared(engine: &PricingEngine, spent: &Spent) -> Value {
    let today = today();
    let mut offers: Vec<(f64, Value)> = engine
        .offered()
        .map(|(vendor, model)| {
            let id = &model.ids[0];
            let cost = spent.used.cost(engine, id, "standard", &today);
            let more = cost - spent.cost_usd;
            // Nothing was spent: there is nothing to be more or less than.
            let percent = (spent.cost_usd > 0.0).then(|| more / spent.cost_usd * 100.0);
            let offer = json!({
                "provider": vendor,
                "model": id,
                "label": model.name,
                "cost_usd": cost,
                "delta_usd": more,
                "delta_pct": percent,
            });
            (cost, offer)
        })
        .collect();
    offers.sort_by(|(a, _), (b, _)| a.total_cmp(b));
    let offers: Vec<Value> = offers.into_iter().map(|(_, offer)| offer).collect();
    let used = spent.used.total();
    json!({
        "tokens": {
            "input": used.input,
            "output": used.output,
            "cache_read": used.cache_read,
            "cache_create": used.cache_creation,
            "total": used.sent() + used.output,
        },
        "actual": {"cost_usd": spent.cost_usd, "models": spent.models},
        "cheapest": offers.first(),
        "candidates": offers,
    })
}

/// What `projects` spent; without any given, all of them.
fn spent(
    conn: &Connection,
    engine: &PricingEngine,
    projects: Option<&[i64]>,
) -> rusqlite::Result<Spent> {
    if !table_exists(conn, "usage_events")? {
        return Ok(Spent::default());
    }
    let projects_are = projects.map_or("TRUE".to_owned(), |ids| {
        format!("project_id IN ({})", vec!["?"; ids.len()].join(","))
    });
    let ids = || params_from_iter(projects.unwrap_or_default());
    let models = conn
        .prepare(&format!(
            "SELECT DISTINCT model FROM usage_events WHERE {projects_are} AND model <> '' \
             ORDER BY model"
        ))?
        .query_map(ids(), |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let sum = format!("SELECT TOTAL(cost_usd) FROM usage_events WHERE {projects_are}");
    Ok(Spent {
        used: Usage::of(conn, engine, &format!("WHERE {projects_are}"), ids())?,
        cost_usd: conn.query_row(&sum, ids(), |row| row.get(0))?,
        models,
    })
}

/// The projects of that name, one per agent that worked in it.
fn projects(conn: &Connection, slug: &str) -> Result<Vec<i64>, HttpError> {
    let ids = conn
        .prepare("SELECT id FROM projects WHERE slug = ?")
        .and_then(|mut found| found.query_map([slug], |row| row.get(0))?.collect())
        .map_err(|err| failed(&err))?;
    let ids: Vec<i64> = ids;
    if ids.is_empty() {
        return Err(HttpError::not_found(format!(
            "Project '{slug}' not found in store — try /api/refresh first"
        )));
    }
    Ok(ids)
}

fn failed(err: &impl std::fmt::Display) -> HttpError {
    HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project with a short and a long prompt, and another one.
    fn store() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = OFF;
             INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified)
                 VALUES (1, 'claude', '-srv-shop', 'shop', 0, 0),
                        (2, 'claude', '-srv-blog', 'blog', 0, 0);
             INSERT INTO usage_events (ts, day, project_id, session_id, provider, model,
                     source_message_fk, input_tokens, output_tokens, cache_create_tokens,
                     cache_read_tokens, cache_create_1h_tokens, cost_usd, cost_source, role)
                 VALUES ('t', 'd', 1, 's', 'claude', 'claude-opus-5', 1,
                         1000, 1000, 0, 0, 0, 0.5, 'rate_card', 'assistant'),
                        ('t', 'd', 1, 's', 'claude', 'claude-haiku-5-5', 2,
                         0, 1000, 100000, 300000, 100000, 1.5, 'rate_card', 'assistant'),
                        ('t', 'd', 2, 't', 'codex', '', 3,
                         7, 0, 0, 0, 0, 0.0, 'unknown', 'assistant');",
        )
        .unwrap();
        conn
    }

    fn answer(projects: Option<&[i64]>) -> Value {
        let engine = PricingEngine::embedded();
        compared(&engine, &spent(&store(), &engine, projects).unwrap())
    }

    #[test]
    fn the_same_tokens_are_priced_on_what_vendors_offer_today() {
        let answer = answer(Some(&[1]));
        assert_eq!(
            answer["tokens"],
            json!({"input": 1000, "output": 2000, "cache_read": 300_000,
                   "cache_create": 100_000, "total": 403_000})
        );
        assert_eq!(
            answer["actual"],
            json!({"cost_usd": 2.0, "models": ["claude-haiku-5-5", "claude-opus-5"]})
        );
        let offers = answer["candidates"].as_array().unwrap();
        let cost = |model: &str| {
            let offer = offers.iter().find(|offer| offer["model"] == model).unwrap();
            let cost = offer["cost_usd"].as_f64().unwrap();
            assert!((offer["delta_usd"].as_f64().unwrap() - (cost - 2.0)).abs() < 1e-12);
            assert!((offer["delta_pct"].as_f64().unwrap() - (cost - 2.0) * 50.0).abs() < 1e-9);
            cost
        };
        // Its long prompt costs GPT-6.2 Sol twice the input and half more output.
        let short = 1e-3 * 2.0 + 1e-3 * 10.0;
        let long = 0.1 * 2.5 * 2.0 + 0.3 * 0.1 * 2.0 + 1e-3 * 10.0 * 1.5;
        assert!((cost("gpt-6.2-sol") - short - long).abs() < 1e-9);
        // The writes for an hour cost Opus 5.6 twice its input.
        let opus = 1e-3 * 4.0 + 2e-3 * 20.0 + 0.1 * 8.0 + 0.3 * 0.2;
        assert!((cost("claude-opus-5-6") - opus).abs() < 1e-9);

        let costs: Vec<_> = offers.iter().map(|o| o["cost_usd"].as_f64()).collect();
        assert!(costs.is_sorted(), "{costs:?}");
        assert_eq!(answer["cheapest"], offers[0]);
    }

    #[test]
    fn without_a_project_it_is_everything_and_without_a_cost_no_percentage() {
        assert_eq!(answer(None)["tokens"]["total"], 403_007);
        let blog = answer(Some(&[2]));
        assert_eq!(blog["actual"], json!({"cost_usd": 0.0, "models": []}));
        assert_eq!(blog["cheapest"]["delta_pct"], Value::Null);
        let none = compared(&PricingEngine::embedded(), &Spent::default());
        assert_eq!(none["tokens"]["total"], 0);
        assert_eq!(none["cheapest"]["cost_usd"], 0.0);
    }

    #[test]
    fn a_project_is_found_by_its_name() {
        assert_eq!(projects(&store(), "-srv-blog").unwrap(), [2]);
        assert!(projects(&store(), "-srv-none").is_err());
    }
}
