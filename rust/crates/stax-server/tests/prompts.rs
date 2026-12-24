//! A prompt is what the user typed, on every page. A log has more in the user's
//! name: what Claude Code adds to the conversation, and what other agents say.

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use rusqlite::Connection;
use serde_json::{Value, json};
use stax_adapters::base::SourceAdapter;
use stax_adapters::claude::ClaudeAdapter;
use stax_etl::ingest::{FixedClock, ingest_changed};
use stax_etl::normalize::NormalizeContext;
use stax_etl::pricing::PricingEngine;
use stax_server::state::{AppState, Config};
use tower::ServiceExt as _;

/// A session with two prompts. The second is a slash command.
fn log() -> String {
    let says = |marks: Value, text: &str| {
        let mut line = json!({"type": "user", "message": {"role": "user", "content": text}});
        for (mark, value) in marks.as_object().unwrap() {
            line[mark] = value.clone();
        }
        line
    };
    let reply = |id: &str| {
        json!({"type": "assistant", "message": {
            "role": "assistant", "id": id, "model": "claude-opus-4-8",
            "content": [{"type": "text", "text": "done"}],
            "usage": {"input_tokens": 1_000, "output_tokens": 100}}})
    };
    let lines = [
        says(json!({"origin": {"kind": "human"}}), "fix the build"),
        says(json!({"isMeta": true}), "[Image: original 10x10]"),
        reply("m1"),
        says(
            json!({"origin": {"kind": "task-notification"}}),
            "<task-notification>\nthe build is done\n</task-notification>",
        ),
        reply("m2"),
        says(json!({}), "[Request interrupted by user]"),
        says(json!({"isCompactSummary": true}), "The build works now."),
        says(
            json!({}),
            "<command-name>/cost</command-name>\n<command-message>cost</command-message>",
        ),
        says(json!({}), "<local-command-stdout>1</local-command-stdout>"),
        says(
            json!({}),
            "<command-message>review</command-message>\n<command-name>/review</command-name>\n\
             <command-args>the parser</command-args>",
        ),
        says(
            json!({"isMeta": true}),
            "Read the code and say what is wrong.",
        ),
        reply("m3"),
    ];
    let mut log = String::new();
    for (second, mut line) in lines.into_iter().enumerate() {
        line["sessionId"] = json!("one");
        line["cwd"] = json!("/w/app");
        line["uuid"] = json!(format!("u{second}"));
        line["timestamp"] = json!(format!("2026-12-01T10:00:{second:02}.000Z"));
        log += &format!("{line}\n");
    }
    log
}

fn state(home: &std::path::Path) -> AppState {
    let logs = home.join(".claude/projects/-w-app");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("one.jsonl"), log()).unwrap();
    let store = home.join("store.db");
    let conn = Connection::open(&store).unwrap();
    stax_core::schema::apply(&conn).unwrap();
    let adapters: [Box<dyn SourceAdapter>; 1] = [Box::new(ClaudeAdapter::with_home(home))];
    let ctx = NormalizeContext::new(PricingEngine::embedded());
    let clock = FixedClock::new(0.0, "2026-12-02T00:00:00Z");
    ingest_changed(&conn, &adapters, &ctx, &clock, &mut |_, _| {}).unwrap();
    let assets = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    AppState::new(store, assets, Config::default())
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
async fn every_page_counts_what_the_user_typed() {
    let home = std::env::temp_dir().join(format!("stax-prompts-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let state = state(&home);
    let get = async |uri: &str| ask(&state, "GET", uri, Value::Null).await;
    let open = json!({"dir_name": "-w-app"});
    ask(&state, "POST", "/api/project-by-dir", open).await;

    let commands = get("/api/commands?sort=time&order=asc").await;
    let listed: Vec<_> = commands["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| (&command["prompt_preview"], &command["steps"]))
        .collect();
    assert_eq!(
        json!(listed),
        json!([["fix the build", 2], ["/review the parser", 1]]),
        "what came of a notification is still for the prompt before it"
    );

    let session = &get("/api/jsonl-files?project=-w-app").await["files"][0];
    assert_eq!(
        (&session["title"], &session["prompts"]),
        (&json!("fix the build"), &json!(2))
    );
    let per_day = get("/api/commands/daily").await;
    let projects = get("/api/projects?include_stats=true").await;
    let stats = get("/api/stats").await;
    let summed = get("/api/dashboard-data").await;
    let counts = [
        &per_day["daily"][0]["commands"],
        &projects["projects"][0]["stats"]["total_commands"],
        &stats["user_interactions"]["real_user_messages"],
        &summed["statistics"]["user_interactions"]["user_commands_analyzed"],
    ];
    assert_eq!(json!(counts), json!([2, 2, 2, 2]));

    std::fs::remove_dir_all(&home).unwrap();
}
