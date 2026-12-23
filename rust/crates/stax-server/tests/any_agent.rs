//! A project of any agent opens, and its tabs show what was said and done in it.
//!
//! Only Claude Code keeps a folder per project and logs in the format the
//! statistics read. A project of any other agent used to open as "No project
//! selected", and its messages came out blank.

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use rusqlite::Connection;
use serde_json::{Value, json};
use stax_server::state::{AppState, Config};
use tower::ServiceExt as _;

/// A store with one Codex session: a prompt, a command it ran, and its reply.
fn store(dir: &std::path::Path) -> AppState {
    let path = dir.join("store.db");
    let conn = Connection::open(&path).unwrap();
    stax_core::schema::apply(&conn).unwrap();
    conn.execute_batch(
        "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
         VALUES (1, 'codex', '-w-shop', 'shop', 0, 0);
         INSERT INTO sessions (id, project_id, session_id, first_ts, last_ts, message_count) \
         VALUES (1, 1, 'sess', '2026-09-01T00:00:00Z', '2026-09-01T00:00:02Z', 3);",
    )
    .unwrap();
    let said = |role: &str, text: &str| {
        json!({"type": "response_item", "payload": {"type": "message", "role": role,
               "content": [{"type": "text", "text": text}]}})
    };
    let ran = json!({"type": "response_item", "payload": {"type": "function_call",
        "name": "exec_command", "arguments": "{\"cmd\": \"cargo test\"}", "call_id": "c1"}});
    for (id, role, model, text, tools, raw) in [
        (
            1,
            "user",
            "",
            "why is it red?",
            "[]",
            said("user", "why is it red?"),
        ),
        (2, "assistant", "gpt-5.4", "", r#"["Bash"]"#, ran),
        (
            3,
            "assistant",
            "gpt-5.4",
            "fixed",
            "[]",
            said("assistant", "fixed"),
        ),
    ] {
        conn.execute(
            "INSERT INTO messages_unknown (id, session_fk, seq, timestamp, role, model, \
             content_text, tools_json, raw_json, input_tokens, output_tokens) \
             VALUES (?1, 1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            rusqlite::params![
                id,
                format!("2026-09-01T00:00:0{}Z", id - 1),
                role,
                model,
                text,
                tools,
                raw.to_string(),
                if role == "user" { 0 } else { 1_000 },
            ],
        )
        .unwrap();
    }
    let ctx =
        stax_etl::normalize::NormalizeContext::new(stax_etl::pricing::PricingEngine::embedded());
    stax_etl::backfill::backfill(&conn, &ctx, false, "2026-09-02T00:00:00Z").unwrap();
    let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    AppState::new(path, assets, Config::default())
}

async fn ask(state: &AppState, method: &str, uri: &str, body: Value) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = stax_server::app(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 24).await.unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(status, StatusCode::OK, "{method} {uri}: {text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn a_codex_project_opens_with_its_prompts_replies_and_commands() {
    let dir = std::env::temp_dir().join(format!("stax-any-agent-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let state = store(&dir);
    let get = async |uri: &str| ask(&state, "GET", uri, Value::Null).await;

    // As the dashboard does it: open by name, then ask without one.
    let open = json!({"dir_name": "-w-shop"});
    ask(&state, "POST", "/api/project-by-dir", open).await;

    let page = get("/api/dashboard-data").await;
    assert_eq!(page["providers"], json!(["codex"]));
    let overview = &page["statistics"]["overview"];
    assert_eq!(
        overview["message_types"],
        json!({"user": 1, "assistant": 2, "tool_use": 1, "tool_result": 0})
    );
    let cost = overview["total_cost"].as_f64().unwrap();
    assert!(cost > 0.0);

    // The page answers from the summaries. It splits a day's cost for the chart,
    // and doesn't put zeros where it hasn't looked.
    let day = &page["statistics"]["daily_stats"]["2026-09-01"];
    let split = &day["cost"]["by_model"]["gpt-5.4"];
    assert!(split["input_cost"].as_f64().unwrap() > 0.0);
    assert!((split["total_cost"].as_f64().unwrap() - cost).abs() < 1e-9);
    assert_eq!(day.get("errors"), None);
    assert_eq!(page["statistics"].get("hourly_pattern"), None);
    assert_eq!(page.get("messages_page"), None);
    // The full statistics have them.
    let full = get("/api/stats?days=0").await;
    assert_eq!(full["daily_stats"]["2026-09-01"]["user_commands"], 1);
    assert_eq!(full["hourly_pattern"]["messages"]["0"], 3);
    assert_eq!(
        full["user_interactions"]["percentage_requiring_tools"],
        100.0
    );
    let only = |agent: &str| format!("/api/stats?include=overview&provider={agent}");
    assert_eq!(get(&only("codex")).await["overview"], full["overview"]);
    assert_eq!(get(&only("claude")).await.get("overview"), None);
    let nobody = get("/api/dashboard-data?provider=claude").await;
    assert_eq!(
        (&nobody["filtered"], &nobody["providers"]),
        (&json!(true), &json!(["codex"]))
    );

    for (filter, found) in [
        ("provider=codex&model=GPT-5.4", 1),
        ("provider=claude", 0),
        ("model=gpt-4.1", 0),
    ] {
        let commands = get(&format!("/api/commands?{filter}")).await;
        assert_eq!(commands["total"], found, "{filter}");
    }
    let commands = get("/api/commands").await;
    assert_eq!(commands["total"], 1);
    let command = &commands["commands"][0];
    assert_eq!(command["prompt_preview"], "why is it red?");
    assert_eq!(
        (&command["steps"], &command["tools_used"]),
        (&json!(2), &json!(1))
    );
    assert_eq!(command["models_used"], json!(["gpt-5.4"]));
    assert!((command["cost"].as_f64().unwrap() - cost).abs() < 1e-9);

    let messages = get("/api/messages").await;
    let shown = messages
        .as_array()
        .unwrap_or_else(|| messages["messages"].as_array().unwrap());
    let texts: Vec<_> = shown.iter().map(|m| (&m["type"], &m["content"])).collect();
    assert_eq!(
        json!(texts),
        json!([
            ["user", "why is it red?"],
            ["assistant", "[Tool: Bash]"],
            ["assistant", "fixed"]
        ])
    );
    assert_eq!(
        shown[1]["tools"][0]["input"],
        json!({"command": "cargo test"})
    );

    let session = get("/api/jsonl-content?file=sess.jsonl&project=-w-shop").await;
    assert_eq!(
        session["lines"][2]["message"]["content"][0]["text"],
        "fixed"
    );
    assert_eq!(session["lines"][2]["timestamp"], "2026-09-01T00:00:02Z");

    let playback = get("/api/playback/sess").await;
    assert_eq!(playback["events"][0]["summary"], "Bash: cargo");
    std::fs::remove_dir_all(&dir).unwrap();
}
