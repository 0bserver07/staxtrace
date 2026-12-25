//! What another model would have done at a point of a session.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use serde_json::{Map, Value, json};
use stax_core::ollama::{Server, Trouble};

use crate::json::{HandlerResult, HttpError, JsonBody, dict_body};
use crate::services::session_forks::{ForkError, Question, fork, stored};
use crate::slow;
use crate::state::AppState;

/// This module's routes, added to `router`.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/api/playback/{session_id}/fork", post(ask))
        .route("/api/playback/{session_id}/forks", get(list))
}

fn failed(err: impl std::fmt::Display) -> HttpError {
    HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

async fn list(State(state): State<AppState>, Path(id): Path<String>) -> HandlerResult {
    slow::run(move |_| {
        let conn = state.connect().map_err(failed)?;
        let forks = stored(&conn, &id).map_err(failed)?;
        Ok(JsonBody::ok(json!({"session_id": id, "forks": forks})))
    })
    .await
}

async fn ask(State(state): State<AppState>, Path(id): Path<String>, body: Bytes) -> HandlerResult {
    ask_at(state, &id, &body, Server::from_env()).await
}

async fn ask_at(state: AppState, id: &str, body: &[u8], server: Server) -> HandlerResult {
    let body = match dict_body(body) {
        Ok(body) => body,
        Err(refusal) => return Ok(refusal),
    };
    let question = read_question(id, &body).map_err(HttpError::bad_request)?;
    slow::run(move |stop| {
        let conn = state.connect().map_err(failed)?;
        let answer = fork(&conn, &server, &question, stop);
        answer.map(JsonBody::ok).map_err(|why| {
            let status = match &why {
                ForkError::NoSession(_) => StatusCode::NOT_FOUND,
                ForkError::NotThere(_) => StatusCode::UNPROCESSABLE_ENTITY,
                ForkError::Model(Trouble::NoModel(_)) => StatusCode::SERVICE_UNAVAILABLE,
                ForkError::Model(_) => StatusCode::BAD_GATEWAY,
                ForkError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            HttpError::new(status, why.to_string())
        })
    })
    .await
}

/// A model that runs on another host is never asked from here.
fn read_question(session: &str, body: &Map<String, Value>) -> Result<Question, &'static str> {
    let text = |key: &str, wrong: &'static str| match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone()).filter(|text| !text.trim().is_empty())),
        Some(_) => Err(wrong),
    };
    let at = body.get("at_message").and_then(Value::as_i64);
    let at = at.filter(|at| *at >= 0);
    let mut question = Question::new(session, at.ok_or("at_message is the number of a message")?);
    question.model = text("model", "model is the name of a model")?;
    question.system_prompt = text("system_prompt", "system_prompt is a text")?;
    question.reason = text("reason", "reason is a text")?.unwrap_or_default();
    if let Some(context) = body.get("context").filter(|context| !context.is_null()) {
        let tokens = context.as_u64().and_then(|tokens| tokens.try_into().ok());
        let tokens = tokens.filter(|tokens| *tokens >= 2_048);
        question.context = tokens.ok_or("context is a number of tokens, 2048 or more")?;
    }
    question.again = body.get("again") == Some(&Value::Bool(true));
    Ok(question)
}

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse as _;
    use stax_core::ollama::stand_in::StandIn;

    use super::*;

    fn said(answer: HandlerResult) -> String {
        match answer {
            Ok(body) => body.render(),
            Err(error) => error.into_response().status().to_string(),
        }
    }

    #[tokio::test]
    async fn another_model_is_asked_and_its_answer_stays() {
        let home = std::env::temp_dir().join(format!("stax-forks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("home");
        let store = home.join("store.db");
        let conn = rusqlite::Connection::open(&store).expect("store");
        stax_core::schema::apply(&conn).expect("schema");
        conn.execute_batch(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
             VALUES (1, 'claude', '-shop', 'shop', 0, 0); \
             INSERT INTO sessions (id, project_id, session_id) VALUES (1, 1, 's1'); \
             INSERT INTO messages (session_fk, seq, timestamp, role, content_text, raw_json) \
             VALUES (1, 0, '2026-12-02T10:00:00Z', 'user', 'Fix it', '{}'), \
                    (1, 9, '2026-12-02T10:00:01Z', 'assistant', 'Done', '{}');",
        )
        .expect("rows");
        let state = AppState::new(store, home.clone(), crate::state::Config::default());
        let ask = async |id: &str, body: &str, base: &str| {
            said(ask_at(state.clone(), id, body.as_bytes(), Server::at(base)).await)
        };
        let list = async || said(list(State(state.clone()), Path("s1".to_owned())).await);

        let nobody = "http://127.0.0.1:1";
        assert!(
            ask("s1", r#"{"at_message": 9}"#, nobody)
                .await
                .starts_with("503")
        );
        assert!(
            ask("s1", r#"{"at_message": 4}"#, nobody)
                .await
                .starts_with("422")
        );
        assert!(
            ask("s2", r#"{"at_message": 9}"#, nobody)
                .await
                .starts_with("404")
        );
        for body in [
            "{}",
            r#"{"at_message": -1}"#,
            r#"{"at_message": 9, "model": 7}"#,
            r#"{"at_message": 9, "context": 100}"#,
        ] {
            assert!(ask("s1", body, nobody).await.starts_with("400"), "{body}");
        }
        assert_eq!(list().await, r#"{"session_id":"s1","forks":[]}"#);

        let ollama = StandIn::saying(&[" ", "I would test it."]);
        let body = r#"{"at_message": 9, "model": "stand-in", "reason": "why not"}"#;
        assert!(ask("s1", body, &ollama.base).await.starts_with("502"));
        let answer = ask("s1", body, &ollama.base).await;
        let read: Value = serde_json::from_str(&answer).expect("JSON");
        assert_eq!(read["at_message"], 0);
        assert_eq!(read["answer"], "I would test it.");
        assert_eq!(read["session_did"]["answer"], "Done");
        assert_eq!(
            list().await,
            format!(r#"{{"session_id":"s1","forks":[{answer}]}}"#)
        );
        drop(conn);
        std::fs::remove_dir_all(&home).expect("clean up");
    }
}
