//! `/api/grades`: the marks a model in the user's Ollama gave to sessions.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::routing::get;
use rusqlite::Connection;
use serde_json::json;
use stax_core::ollama::{Server, Trouble};

use crate::json::{HandlerResult, HttpError, JsonBody, join_failure};
use crate::qs::Query;
use crate::services::grading::{GradeError, Grader, recent, stored};
use crate::state::AppState;

/// This module's routes, added to `router`.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router.route("/api/grades/recent", get(get_recent)).route(
        "/api/grades/session/{id}",
        get(get_session).post(grade_session),
    )
}

fn failed(err: impl std::fmt::Display) -> HttpError {
    HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

async fn get_recent(State(state): State<AppState>, RawQuery(query): RawQuery) -> HandlerResult {
    let query = Query::parse(query.as_deref().unwrap_or_default());
    let wrong = |what: &str| HttpError::bad_request(what);
    let least = match query.get("min_overall") {
        None => 1.0,
        Some(given) => given
            .parse()
            .ok()
            .filter(|least| (1.0..=10.0).contains(least))
            .ok_or_else(|| wrong("min_overall is a number from 1 to 10"))?,
    };
    let most = match query.get("limit") {
        None => 50,
        Some(given) => given
            .parse()
            .ok()
            .filter(|most| (1..=500).contains(most))
            .ok_or_else(|| wrong("limit is a number from 1 to 500"))?,
    };
    let grades = tokio::task::spawn_blocking(move || Ok(recent(&state.connect()?, least, most)?))
        .await
        .map_err(|err| join_failure(&err))?
        .map_err(|err: anyhow::Error| failed(err))?;
    Ok(JsonBody::ok(json!({"grades": grades})))
}

async fn get_session(State(state): State<AppState>, Path(id): Path<String>) -> HandlerResult {
    let asked = id.clone();
    let found = tokio::task::spawn_blocking(move || Ok(stored(&state.connect()?, &asked)?))
        .await
        .map_err(|err| join_failure(&err))?
        .map_err(|err: anyhow::Error| failed(err))?;
    let none = || HttpError::not_found(format!("Session {id} has no marks"));
    found.map(JsonBody::ok).ok_or_else(none)
}

async fn grade_session(State(state): State<AppState>, Path(id): Path<String>) -> HandlerResult {
    grade_with(state, id, Server::from_env()).await
}

/// Tells the model to stop when nobody waits for its answer any more.
struct Waiting(Arc<AtomicBool>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

async fn grade_with(state: AppState, id: String, server: Server) -> HandlerResult {
    let gone = Arc::new(AtomicBool::new(false));
    let _waiting = Waiting(Arc::clone(&gone));
    let work = move || {
        let conn = state.connect().map_err(failed)?;
        if !is_known(&conn, &id).map_err(failed)? {
            return Err(HttpError::not_found(format!("No session {id}")));
        }
        let stop = || gone.load(Ordering::Relaxed);
        Grader::new(server, None, false)
            .map_err(GradeError::Model)
            .and_then(|grader| grader.grade(&conn, &id, &stop))
            .map_err(|why| {
                let status = match &why {
                    GradeError::Model(Trouble::NoModel(_)) => StatusCode::SERVICE_UNAVAILABLE,
                    GradeError::Model(_) => StatusCode::BAD_GATEWAY,
                    GradeError::Empty => StatusCode::UNPROCESSABLE_ENTITY,
                    GradeError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
                };
                HttpError::new(status, why.to_string())
            })
    };
    let marks = tokio::task::spawn_blocking(work)
        .await
        .map_err(|err| join_failure(&err))??;
    Ok(JsonBody::ok(marks))
}

fn is_known(conn: &Connection, id: &str) -> rusqlite::Result<bool> {
    conn.prepare("SELECT 1 FROM sessions WHERE session_id = ?")?
        .exists([id])
}

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse as _;
    use stax_core::ollama::stand_in::StandIn;

    use super::*;

    const GOOD: &str = r#"{"success": 8, "execution_efficiency": 6, "tests": null,
        "code_quality": 7, "edge_cases": null, "goal_clarity": 9,
        "rationale": "It was done.", "suggestions": []}"#;

    fn said(answer: HandlerResult) -> String {
        match answer {
            Ok(body) => body.render(),
            Err(error) => error.into_response().status().to_string(),
        }
    }

    #[tokio::test]
    async fn a_session_gets_marks_only_from_a_model() {
        let home = std::env::temp_dir().join(format!("stax-grades-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("home");
        let store = home.join("store.db");
        let conn = Connection::open(&store).expect("store");
        stax_core::schema::apply(&conn).expect("schema");
        conn.execute_batch(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
             VALUES (1, 'claude', '-shop', 'shop', 0, 0); \
             INSERT INTO sessions (id, project_id, session_id, last_ts, message_count) \
             VALUES (1, 1, 's1', '2026-12-02T10:00:00Z', 1), (2, 1, 's2', '2026-12-02', 1); \
             INSERT INTO messages (session_fk, seq, timestamp, role, content_text, raw_json) \
             VALUES (1, 0, '2026-12-02T10:00:00Z', 'user', 'Fix it', '{}');",
        )
        .expect("rows");
        let state = AppState::new(store, home.clone(), crate::state::Config::default());
        let show = async |id: &str| said(get_session(State(state.clone()), Path(id.into())).await);
        let grade = async |id: &str, base: &str| {
            said(grade_with(state.clone(), id.into(), Server::at(base)).await)
        };
        let list = async |query: &str| {
            said(get_recent(State(state.clone()), RawQuery(Some(query.into()))).await)
        };

        let nobody = "http://127.0.0.1:1";
        assert!(show("s1").await.starts_with("404"));
        assert!(grade("s1", nobody).await.starts_with("503"));
        assert!(grade("gone", nobody).await.starts_with("404"));
        let ollama = StandIn::saying(&["Good work!", GOOD]);
        assert!(grade("s2", &ollama.base).await.starts_with("422"));
        assert!(grade("s1", &ollama.base).await.starts_with("502"));
        assert!(show("s1").await.starts_with("404"));

        let marks = grade("s1", &ollama.base).await;
        assert!(marks.contains(r#""overall_score":7.3"#), "{marks}");
        assert_eq!(show("s1").await, marks);
        assert_eq!(list("").await, format!(r#"{{"grades":[{marks}]}}"#));
        assert_eq!(list("min_overall=7.5").await, r#"{"grades":[]}"#);
        for query in ["min_overall=high", "min_overall=11", "limit=0"] {
            assert!(list(query).await.starts_with("400"), "{query}");
        }
        std::fs::remove_dir_all(&home).expect("clean up");
    }
}
