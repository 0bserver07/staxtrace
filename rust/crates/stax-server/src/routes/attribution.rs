//! `GET /api/attribution/commit/{sha}` and `GET /api/attribution/session/{id}`:
//! who made a commit, and what became of the commits of a session.

use axum::Router;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::routing::get;
use rusqlite::Connection;

use crate::json::{HandlerResult, HttpError, JsonBody, join_failure};
use crate::qs::Query;
use crate::services::outcome_attribution::{Found, SURE, attribute_commit, attribute_session};
use crate::state::AppState;

/// This module's routes, added to `router`.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/api/attribution/commit/{sha}", get(get_commit))
        .route("/api/attribution/session/{id}", get(get_session))
}

async fn get_commit(
    State(state): State<AppState>,
    Path(sha): Path<String>,
    RawQuery(query): RawQuery,
) -> HandlerResult {
    answer(state, "commit", sha, query, attribute_commit).await
}

async fn get_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> HandlerResult {
    answer(state, "session", id, query, |conn, id, least| {
        Ok(attribute_session(conn, id, least)?)
    })
    .await
}

async fn answer(
    state: AppState,
    what: &'static str,
    id: String,
    query: Option<String>,
    read: fn(&Connection, &str, f64) -> anyhow::Result<Found>,
) -> HandlerResult {
    let query = Query::parse(query.as_deref().unwrap_or_default());
    let least = match query.get("min_confidence") {
        None => SURE,
        Some(given) => given
            .parse()
            .ok()
            .filter(|least| (0.0..=1.0).contains(least))
            .ok_or_else(|| HttpError::bad_request("min_confidence is a number from 0 to 1"))?,
    };
    let asked = id.clone();
    let found = tokio::task::spawn_blocking(move || read(&state.connect()?, &asked, least))
        .await
        .map_err(|err| join_failure(&err))?
        .map_err(|err| HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?;
    match found {
        Found::One(found) => Ok(JsonBody::ok(found)),
        Found::Several => Err(HttpError::not_found(format!(
            "Several {what}s start with {id}"
        ))),
        Found::Nothing if what == "commit" => Err(HttpError::not_found(format!(
            "No session is linked to commit {id} with a confidence of {least} or more"
        ))),
        Found::Nothing => Err(HttpError::not_found(format!("No session {id}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_commit_is_found_or_the_answer_says_why_not() {
        let home = std::env::temp_dir().join(format!("stax-attribution-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("home");
        let store = home.join("store.db");
        let conn = Connection::open(&store).expect("store");
        stax_core::schema::apply(&conn).expect("schema");
        conn.execute_batch(
            "INSERT INTO commit_session_link (session_id, commit_sha, repo_slug, committed_at, \
             link_type, confidence, evidence_json, established_ts) VALUES \
             ('s1', '1a2b3c', 'me/shop', '2026-12-02', 'authored', 0.95, '{}', ''), \
             ('s2', '1a2b3c', 'me/shop', '2026-12-02', 'co-authored', 0.3, '{}', ''), \
             ('s1', '1a2bff', 'me/shop', '2026-12-02', 'authored', 1.0, '{}', '');",
        )
        .expect("rows");
        let state = AppState::new(store, home.clone(), crate::state::Config::default());
        let ask = async |id: &str, query: &str| {
            let (state, id) = (State(state.clone()), Path(id.to_owned()));
            match get_commit(state, id, RawQuery(Some(query.to_owned()))).await {
                Ok(body) => body.render(),
                Err(error) => error.body().render(),
            }
        };
        let sessions = |body: &str| body.matches("\"session_id\"").count();
        assert_eq!(sessions(&ask("1a2b3", "").await), 1);
        assert_eq!(sessions(&ask("1a2b3", "min_confidence=0.2").await), 2);
        for (id, query, why) in [
            ("1a2b", "", "Several commits start with 1a2b"),
            (
                "ffff",
                "",
                "No session is linked to commit ffff with a confidence of 0.5",
            ),
            (
                "1a2b",
                "min_confidence=2",
                "min_confidence is a number from 0 to 1",
            ),
        ] {
            let said = ask(id, query).await;
            assert!(said.contains(why), "{said}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
