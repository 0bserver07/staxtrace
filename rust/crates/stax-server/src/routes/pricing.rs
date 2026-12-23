//! What models cost: `GET /api/pricing` lists the price table this build carries,
//! `GET /api/pricing/doctor` says which models it has no price for. The report is
//! [`stax_reports::pricing_doctor`], which `stax pricing doctor` prints too.

use axum::Router;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::routing::get;
use serde_json::{Map, Value, json};
use stax_etl::pricing::costs::PricingEngine;
use stax_etl::pricing::{MILLION, today};
use stax_reports::pricing_doctor::{DEFAULT_LIMIT, assemble_pricing_health};

use crate::json::{HandlerResult, HttpError, JsonBody, join_failure, validation_422};
use crate::qs::Query;
use crate::state::AppState;

/// Mount this module's endpoints onto `router`.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/api/pricing", get(get_pricing))
        .route("/api/pricing/doctor", get(get_pricing_doctor))
}

/// Every model name with today's rates in dollars per token, and the day the
/// table was last compared with the vendors' own pages.
async fn get_pricing(State(state): State<AppState>) -> HandlerResult {
    tokio::task::spawn_blocking(move || {
        let engine = engine(&state)?;
        let mut models = Map::new();
        for (model, rates) in engine.rate_card(&today()) {
            models.insert(
                model.to_owned(),
                json!({
                    "input_cost_per_token": rates.input / MILLION,
                    "output_cost_per_token": rates.output / MILLION,
                    "cache_creation_cost_per_token": rates.cache_write / MILLION,
                    "cache_creation_1h_cost_per_token": rates.cache_write_1h / MILLION,
                    "cache_read_cost_per_token": rates.cache_read / MILLION,
                }),
            );
        }
        let body = json!({"checked": engine.checked(), "pricing": Value::Object(models)});
        Ok(JsonBody::ok(body))
    })
    .await
    .map_err(|err| join_failure(&err))?
}

async fn get_pricing_doctor(
    State(state): State<AppState>,
    RawQuery(raw): RawQuery,
) -> HandlerResult {
    let query = Query::parse(raw.as_deref().unwrap_or_default());
    let limit = match query.int_or("limit", DEFAULT_LIMIT) {
        Ok(value) => value,
        Err(err) => return Ok(validation_422(&err)),
    };

    tokio::task::spawn_blocking(move || {
        let conn = state.connect().map_err(failed)?;
        assemble_pricing_health(&conn, &engine(&state)?, limit)
            .map(JsonBody::ok)
            .map_err(failed)
    })
    .await
    .map_err(|err| join_failure(&err))?
}

fn engine(state: &AppState) -> Result<PricingEngine, HttpError> {
    let conn = state.connect().map_err(failed)?;
    crate::pricing::engine(&conn, state.package_dir()).map_err(failed)
}

fn failed(err: impl std::fmt::Display) -> HttpError {
    HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt as _;

    #[tokio::test]
    async fn the_price_list_has_todays_rates_and_the_day_it_was_checked() {
        let dir = std::env::temp_dir().join(format!("stax-price-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let store = dir.join("store.db");
        drop(rusqlite::Connection::open(&store).expect("store"));
        let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let state = AppState::new(store, assets, crate::state::Config::default());
        let request = Request::get("/api/pricing").body(Body::empty());
        let response = register(Router::new())
            .with_state(state)
            .oneshot(request.expect("request"))
            .await
            .expect("answer");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
        let list: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(list["checked"], PricingEngine::embedded().checked());
        let opus = &list["pricing"]["claude-opus-5-6"];
        assert_eq!(opus["input_cost_per_token"], 4e-6);
        assert_eq!(opus["cache_creation_1h_cost_per_token"], 8e-6);
        std::fs::remove_dir_all(&dir).expect("clean up");
    }
}
