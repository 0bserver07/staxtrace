//! `/api/patterns`: what kept failing in the last weeks, and about which of it
//! the agent should hear no more.
//!
//! The reminders themselves are the hooks' ([`stax_hooks::proactive`]). This only
//! writes down what the user dismissed, in the file that the hooks look at.

use std::path::Path;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use stax_core::queries::pytime::now_micros;
use stax_etl::stats::pytext::py_strip;
use stax_hooks::proactive::{self, Dismissed};

use crate::json::{HandlerResult, HttpError, JsonBody, dict_body, join_failure};
use crate::pyops::path_name;
use crate::qs::Query;
use crate::services::patterns::{DEFAULT_SINCE_DAYS, Instant, MAX_SINCE_DAYS, mine_patterns};
use crate::state::AppState;

/// Mount this module's endpoints onto `router`.
pub fn register(router: Router<AppState>) -> Router<AppState> {
    router
        .route("/api/patterns", get(get_patterns))
        .route("/api/patterns/dismiss", post(dismiss_pattern))
        .route("/api/patterns/restore", post(restore_patterns))
}

/// `_parse_since` — `"90d"` → `90`, or a `400`.
///
/// `_SINCE_RE` is `^(\d{1,3})d$` applied to `since.strip()`, so `" 7d "` is 7,
/// `007d` is 7, and `1000d` fails the *pattern* (four digits) rather than the
/// range. `0d` and `366d` match the pattern and fail the range. All four land on
/// the same message, and the message interpolates the **unstripped** input.
///
/// `\d` is Unicode `Nd` in CPython and ASCII here — the same narrowing recorded
/// in `services::patterns::sub_nums`, and it can only ever turn an accepted
/// exotic-digit window into a `400`.
fn parse_since(since: Option<&str>) -> Result<i64, HttpError> {
    let Some(since) = since else {
        return Ok(DEFAULT_SINCE_DAYS);
    };
    let trimmed = py_strip(since);
    if let Some(digits) = trimmed.strip_suffix('d')
        && (1..=3).contains(&digits.chars().count())
        && digits.chars().all(|c| c.is_ascii_digit())
        && let Ok(days) = digits.parse::<i64>()
        && (1..=MAX_SINCE_DAYS).contains(&days)
    {
        return Ok(days);
    }
    Err(HttpError::bad_request(format!(
        "Invalid since '{since}'. Use <days>d between 1d and {MAX_SINCE_DAYS}d, e.g. 7d, 30d, 90d."
    )))
}

/// `_project_ids_for_slug` — every `projects.id` carrying *slug*, one per provider.
///
/// Guarded so a bare store yields an EMPTY scope rather than a 500. Note what
/// that empty scope then means downstream: `mine_patterns` reads `Some(&[])` as
/// "a filter matched nothing" and returns an empty report. An unknown slug is
/// therefore an empty panel, not a 404 — the feature is advisory.
fn project_ids_for_slug(conn: &Connection, slug: &str) -> Vec<i64> {
    let read = || -> rusqlite::Result<Vec<i64>> {
        let mut stmt = conn.prepare("SELECT id FROM projects WHERE slug = ?")?;
        let ids = stmt
            .query_map([slug], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        Ok(ids)
    };
    read().unwrap_or_default()
}

async fn get_patterns(State(state): State<AppState>, RawQuery(raw): RawQuery) -> HandlerResult {
    let query = Query::parse(raw.as_deref().unwrap_or_default());
    // `project: str | None`. FastAPI hands the handler a real `str` for
    // `?project=` — an EMPTY one — and `None` only when the key is absent. The
    // difference is load-bearing three lines down.
    let project = query.get("project").map(str::to_owned);
    let days = parse_since(query.get("since"))?;

    // `slug = project_str; if slug is None and deps.current_log_path: …`
    //
    // So `?project=` (present, empty) short-circuits BOTH branches: the active
    // project is not consulted, `if slug` is false so no scope is applied, and
    // the response echoes `"project": ""`. That is the whole-store view under an
    // empty parameter, and it is Python's behaviour.
    let slug = match project {
        Some(project) => Some(project),
        None => state
            .current_project()
            .log_path
            .filter(|path| !path.is_empty())
            .map(|path| path_name(&path)),
    };

    let worker = state.clone();
    let scope = slug.clone();
    let report = tokio::task::spawn_blocking(move || -> Result<Value, HttpError> {
        let conn = worker
            .connect()
            .map_err(|err| HttpError::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))?;
        // `if slug` — truthiness, so an empty slug means "no scope at all".
        let project_ids = scope
            .filter(|slug| !slug.is_empty())
            .map(|slug| project_ids_for_slug(&conn, &slug));
        Ok(mine_patterns(
            &conn,
            days,
            project_ids.as_deref(),
            Instant::now_utc(),
        ))
    })
    .await
    .map_err(|err| join_failure(&err))??;

    let mut payload = Map::new();
    payload.insert("project".to_owned(), slug.map_or(Value::Null, Value::from));
    payload.insert("since".to_owned(), Value::from(format!("{days}d")));
    payload.insert("dismissed".to_owned(), dismissed(&state, &report));
    payload.insert("report".to_owned(), report);
    Ok(JsonBody::ok(Value::Object(payload)))
}

/// The folder of the store, where the hooks have their file too.
fn app_dir(state: &AppState) -> &Path {
    state
        .store_path()
        .parent()
        .unwrap_or_else(|| Path::new("."))
}

/// What of the report the user dismissed: whole kinds, and single files.
fn dismissed(state: &AppState, report: &Value) -> Value {
    let dismissed = Dismissed::read(app_dir(state));
    let types: Vec<&str> = proactive::TYPES
        .into_iter()
        .filter(|kind| dismissed.covers(kind, None))
        .collect();
    let risks = report["file_risk"].as_array().into_iter().flatten();
    let files: Vec<&str> = risks
        .filter_map(|file| file["path"].as_str())
        .filter(|path| dismissed.covers(proactive::TYPE_FILE_RISK, Some(path)))
        .collect();
    json!({"types": types, "files": files})
}

/// `{"type": …, "target_key": …}`; without a target everything of the type.
async fn dismiss_pattern(State(state): State<AppState>, body: Bytes) -> HandlerResult {
    let fields = match dict_body(&body) {
        Ok(fields) => fields,
        Err(answer) => return Ok(answer),
    };
    let kind = fields.get("type").and_then(Value::as_str).unwrap_or("");
    if !proactive::TYPES.contains(&kind) {
        return Err(HttpError::bad_request(format!(
            "type is one of {}",
            proactive::TYPES.join(", ")
        )));
    }
    let whole = fields.get("scope").and_then(Value::as_str) == Some("type");
    let target = fields.get("target_key").and_then(Value::as_str);
    let target = target.filter(|target| !whole && !target.is_empty());

    let (kind, target) = (kind.to_owned(), target.map(str::to_owned));
    let scope = if target.is_some() {
        "fingerprint"
    } else {
        "type"
    };
    let key = tokio::task::spawn_blocking(move || {
        proactive::dismiss(app_dir(&state), &kind, target.as_deref(), now_micros())
    })
    .await
    .map_err(|err| join_failure(&err))?;
    Ok(JsonBody::ok(
        json!({"ok": true, "scope": scope, "dismissed": key}),
    ))
}

async fn restore_patterns(State(state): State<AppState>) -> HandlerResult {
    tokio::task::spawn_blocking(move || proactive::restore(app_dir(&state), now_micros()))
        .await
        .map_err(|err| join_failure(&err))?;
    Ok(JsonBody::ok(json!({"ok": true})))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]
mod tests {
    use std::path::PathBuf;

    use super::*;

    // ── the since validator ──────────────────────────────────────────────────

    #[test]
    fn since_accepts_the_documented_windows_and_both_boundaries() {
        assert_eq!(parse_since(None).expect("absent"), DEFAULT_SINCE_DAYS);
        assert_eq!(parse_since(Some("7d")).expect("7d"), 7);
        assert_eq!(parse_since(Some("30d")).expect("30d"), 30);
        assert_eq!(parse_since(Some("90d")).expect("90d"), 90);
        assert_eq!(parse_since(Some("1d")).expect("1d"), 1);
        assert_eq!(parse_since(Some("365d")).expect("365d"), 365);
        // `since.strip()` runs before the match, and `\d{1,3}` allows leading
        // zeros — `007d` is a perfectly good 7.
        assert_eq!(parse_since(Some("  7d  ")).expect("padded"), 7);
        assert_eq!(parse_since(Some("007d")).expect("zero-padded"), 7);
    }

    #[test]
    fn since_rejects_both_edges_and_every_malformed_shape() {
        for bad in [
            "0d", "366d", "1000d", "nonsense", "", "7", "d", "7 d", "7D", "-1d", "7days",
        ] {
            let err = parse_since(Some(bad)).expect_err(bad);
            assert_eq!(
                err.body().render(),
                format!(
                    r#"{{"detail":"Invalid since '{bad}'. Use <days>d between 1d and 365d, e.g. 7d, 30d, 90d."}}"#
                ),
                "input {bad:?}"
            );
        }
    }

    /// The `!PT-bad-since` body, byte for byte — em-dash-free, but with the
    /// trailing period and the unstripped echo both intact.
    #[test]
    fn the_bad_since_body_is_reproduced_exactly() {
        let err = parse_since(Some("nonsense")).expect_err("400");
        assert_eq!(
            err.body().render(),
            r#"{"detail":"Invalid since 'nonsense'. Use <days>d between 1d and 365d, e.g. 7d, 30d, 90d."}"#
        );
        // The message echoes the RAW parameter, whitespace included.
        let padded = parse_since(Some("  bad  ")).expect_err("400");
        assert!(padded.body().render().contains("Invalid since '  bad  '."));
    }

    // ── the HTTP surface ─────────────────────────────────────────────────────

    fn app(store: &str) -> Router {
        let state = AppState::new(
            PathBuf::from(store),
            PathBuf::from("."),
            crate::state::Config::default(),
        );
        // `method_not_allowed_fallback` is `lib.rs`'s (it restores starlette's
        // JSON 405 over axum's empty one), mirrored here so the router under test
        // answers what the mounted one does. `lib.rs` itself is untouched.
        register(Router::new())
            .method_not_allowed_fallback(|| async { crate::json::method_not_allowed() })
            .with_state(state)
    }

    async fn call(method: &str, uri: &str) -> (StatusCode, Option<String>, String) {
        call_with(":memory:", method, uri, "").await
    }

    async fn call_with(
        store: &str,
        method: &str,
        uri: &str,
        body: &str,
    ) -> (StatusCode, Option<String>, String) {
        let response = tower::ServiceExt::oneshot(
            app(store),
            axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::from(body.to_owned()))
                .expect("request"),
        )
        .await
        .expect("response");
        let status = response.status();
        let content_type = response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (
            status,
            content_type,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    /// `!PT-bad-since`, in process. This is the one row of the three that CAN
    /// flip, and this is the byte contract it flips against.
    #[tokio::test]
    async fn the_bad_since_row_is_a_400_with_starlettes_bare_content_type() {
        let (status, content_type, body) = call("GET", "/api/patterns?since=nonsense").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(content_type.as_deref(), Some("application/json"));
        assert_eq!(
            body,
            r#"{"detail":"Invalid since 'nonsense'. Use <days>d between 1d and 365d, e.g. 7d, 30d, 90d."}"#
        );
    }

    /// The three envelope keys, in the return dict's order, over a store with
    /// nothing in it. `report.window.since` is the wall clock and is asserted
    /// only for its SHAPE — see the module docs.
    #[tokio::test]
    async fn the_envelope_is_project_since_report_in_that_order() {
        let (status, content_type, body) = call("GET", "/api/patterns").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(content_type.as_deref(), Some("application/json"));
        assert!(
            body.starts_with(concat!(
                r#"{"project":null,"since":"90d","dismissed":{"types":[],"files":[]},"#,
                r#""report":{"window":{"since":""#
            )),
            "body was {body}"
        );
        assert!(
            body.ends_with(concat!(
                r#""sources":{"message_tool_mart":false},"#,
                r#""totals":{"tool_call_count":0,"error_count":0,"attributed_error_count":0,"#,
                r#""interruption_count":0,"interruption_session_count":0,"session_count":0,"#,
                r#""sessions_with_failures":0,"files_touched":0},"#,
                r#""file_risk":[],"error_signatures":[],"command_clusters":[]}}"#
            )),
            "body was {body}"
        );
    }

    #[tokio::test]
    async fn the_since_echo_is_the_normalised_window_not_the_raw_parameter() {
        for (query, echoed) in [
            ("?since=7d", "7d"),
            ("?since=1d", "1d"),
            ("?since=365d", "365d"),
            ("?since=007d", "7d"),
            ("?since=%20%2030d%20", "30d"),
        ] {
            let (status, _, body) = call("GET", &format!("/api/patterns{query}")).await;
            assert_eq!(status, StatusCode::OK, "query {query}");
            assert!(
                body.contains(&format!(r#""since":"{echoed}""#)),
                "query {query} gave {body}"
            );
        }
    }

    /// `?project=` is a present-but-empty `str`, which is NOT `None`: the active
    /// project is never consulted, no scope is applied, and the echo is `""`.
    #[tokio::test]
    async fn an_empty_project_parameter_echoes_empty_and_scopes_to_nothing() {
        let (status, _, body) = call("GET", "/api/patterns?project=").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.starts_with(r#"{"project":"","since":"90d","#),
            "body was {body}"
        );
    }

    /// An unknown slug is an empty report, not a 404 — the feature is advisory.
    #[tokio::test]
    async fn an_unknown_project_is_an_empty_report_not_a_404() {
        let (status, _, body) = call("GET", "/api/patterns?project=-no-such-project").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.starts_with(r#"{"project":"-no-such-project","since":"90d","#),
            "body was {body}"
        );
        assert!(body.contains(r#""tool_call_count":0"#));
    }

    #[tokio::test]
    async fn the_unclaimed_methods_answer_starlettes_405() {
        for (method, path) in [
            ("POST", "/api/patterns"),
            ("PUT", "/api/patterns"),
            ("DELETE", "/api/patterns"),
            ("GET", "/api/patterns/dismiss"),
            ("GET", "/api/patterns/restore"),
        ] {
            let (status, content_type, body) = call(method, path).await;
            assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {path}");
            assert_eq!(content_type.as_deref(), Some("application/json"));
            assert_eq!(body, r#"{"detail":"Method Not Allowed"}"#);
        }
    }

    /// The hooks look at the same file, so what is dismissed here is not said
    /// any more there.
    #[tokio::test]
    async fn what_is_dismissed_is_dismissed_for_the_hooks() {
        let home = std::env::temp_dir().join(format!("stax-dismiss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("home");
        let store = home.join("store.db");
        let store = store.to_str().expect("utf-8");
        let covers = |target| Dismissed::read(&home).covers("file-risk", target);

        let one = r#"{"type": "file-risk", "target_key": "/repo/auth.py", "counts": [3, 1]}"#;
        let (status, _, body) = call_with(store, "POST", "/api/patterns/dismiss", one).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.starts_with(r#"{"ok":true,"scope":"fingerprint","dismissed":""#));
        assert!(covers(Some("/repo/auth.py")) && !covers(Some("/repo/cart.py")));

        let all = r#"{"type": "file-risk", "scope": "type", "target_key": "/repo/auth.py"}"#;
        let (_, _, body) = call_with(store, "POST", "/api/patterns/dismiss", all).await;
        assert_eq!(
            body,
            r#"{"ok":true,"scope":"type","dismissed":"file-risk"}"#
        );
        assert!(covers(None));
        let (_, _, body) = call_with(store, "GET", "/api/patterns", "").await;
        assert!(body.contains(r#""types":["file-risk"]"#), "{body}");

        let (_, _, body) = call_with(store, "POST", "/api/patterns/restore", "").await;
        assert_eq!(body, r#"{"ok":true}"#);
        assert!(!covers(None) && !covers(Some("/repo/auth.py")));

        for (bad, status) in [
            (r#"{"type": "weather"}"#, StatusCode::BAD_REQUEST),
            ("{}", StatusCode::BAD_REQUEST),
            ("{", StatusCode::UNPROCESSABLE_ENTITY),
        ] {
            let answer = call_with(store, "POST", "/api/patterns/dismiss", bad).await;
            assert_eq!(answer.0, status, "{bad}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
