//! What a sub-agent does is part of the session that started it, on every page.
//!
//! Claude Code gives each sub-agent a log of its own, two folders down from the
//! session's, and nothing read them.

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

const MODEL: &str = "claude-opus-4-8";
const OTHER_MODEL: &str = "claude-haiku-4-5-20251001";

/// A line of the log of `session`, `second` seconds into the hour. `agent` is the
/// sub-agent whose line it is.
fn line(session: &str, agent: Option<&str>, second: u32, role: &str, message: Value) -> Value {
    let mut line = json!({
        "type": role, "sessionId": session, "cwd": "/w/app", "isSidechain": agent.is_some(),
        "uuid": format!("{session}-{}-{second}", agent.unwrap_or("main")),
        "timestamp": format!("2026-12-01T10:00:{second:02}.000Z"), "message": message,
    });
    if let Some(agent) = agent {
        line["agentId"] = json!(agent);
    }
    line
}

fn says(text: &str) -> Value {
    json!({"role": "user", "content": text})
}

fn result(of: &str, text: &str) -> Value {
    let content = json!([{"type": "tool_result", "tool_use_id": of, "content": text}]);
    json!({"role": "user", "content": content})
}

fn reply(id: &str, model: &str, block: Value) -> Value {
    json!({"role": "assistant", "id": id, "model": model, "content": [block],
           "usage": {"input_tokens": 1_000, "output_tokens": 100}})
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn call(id: &str, tool: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": tool, "input": input})
}

/// A project with two sessions that were open at the same time. The first one
/// started a sub-agent.
fn state(home: &std::path::Path) -> AppState {
    let logs: [(&str, Vec<Value>); 3] = [
        (
            "one.jsonl",
            vec![
                line("one", None, 0, "user", says("fix the build")),
                line("one", None, 1, "assistant", {
                    let task = json!({"description": "Find the cause", "subagent_type": "Explore",
                                      "prompt": "find out why the build fails"});
                    reply("m1", MODEL, call("t1", "Task", task))
                }),
                line("one", None, 7, "user", result("t1", "a missing import")),
                line(
                    "one",
                    None,
                    8,
                    "assistant",
                    reply("m2", MODEL, text("fixed")),
                ),
            ],
        ),
        (
            "one/subagents/agent-a1.jsonl",
            vec![
                line(
                    "one",
                    Some("a1"),
                    2,
                    "user",
                    says("find out why the build fails"),
                ),
                line("one", Some("a1"), 3, "assistant", {
                    let run = json!({"command": "cargo build"});
                    reply("s1", OTHER_MODEL, call("t2", "Bash", run))
                }),
                line("one", Some("a1"), 5, "user", result("t2", "error[E0432]")),
                line("one", Some("a1"), 6, "assistant", {
                    reply("s2", OTHER_MODEL, text("a missing import"))
                }),
            ],
        ),
        (
            "two.jsonl",
            vec![
                line("two", None, 4, "user", says("write the notes")),
                line(
                    "two",
                    None,
                    9,
                    "assistant",
                    reply("m3", MODEL, text("written")),
                ),
            ],
        ),
    ];
    for (name, lines) in logs {
        let log = home.join(".claude/projects/-w-app").join(name);
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        let lines: String = lines.iter().map(|line| format!("{line}\n")).collect();
        std::fs::write(log, lines).unwrap();
    }
    let store = home.join("store.db");
    let conn = Connection::open(&store).unwrap();
    stax_core::schema::apply(&conn).unwrap();
    let adapters: [Box<dyn SourceAdapter>; 1] = [Box::new(ClaudeAdapter::with_home(home))];
    let ctx = NormalizeContext::new(PricingEngine::embedded());
    let clock = FixedClock::new(0.0, "2026-12-02T00:00:00Z");
    let report = ingest_changed(&conn, &adapters, &ctx, &clock, &mut |_, _| {}).unwrap();
    assert_eq!((report.counts[0].1, report.events_inserted), (10, 5));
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
async fn the_work_of_a_sub_agent_is_part_of_its_session() {
    let home = std::env::temp_dir().join(format!("stax-sub-agents-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let state = state(&home);
    let get = async |uri: &str| ask(&state, "GET", uri, Value::Null).await;
    let open = json!({"dir_name": "-w-app"});
    ask(&state, "POST", "/api/project-by-dir", open).await;

    let price = |model: &str| {
        let used = stax_etl::pricing::Tokens::new(1_000, 100, 0, 0);
        let at = "2026-12-01T10:00:00Z";
        PricingEngine::embedded()
            .compute_cost(&used, model, "standard", at)
            .total_cost
    };
    let own = 2.0 * price(MODEL);
    let helped = 2.0 * price(OTHER_MODEL);
    let near = |value: &Value, expected: f64| (value.as_f64().unwrap() - expected).abs() < 1e-4;

    // Two sessions, not three, and what both did in the first one is its work.
    let sessions = get("/api/jsonl-files?project=-w-app").await;
    let sessions = sessions["files"].as_array().unwrap();
    let found: Vec<_> = sessions
        .iter()
        .map(|session| {
            let count = |of: &str| session[of].as_i64().unwrap();
            let counts = [count("prompts"), count("replies"), count("tool_calls")];
            (&session["name"], &session["title"], counts)
        })
        .collect();
    assert_eq!(
        json!(found),
        json!([
            ["one.jsonl", "fix the build", [1, 4, 2]],
            ["two.jsonl", "write the notes", [1, 1, 0]]
        ])
    );
    assert!(near(&sessions[0]["estimated_cost"], own + helped));
    assert!(near(&sessions[1]["estimated_cost"], price(MODEL)));

    // One prompt each. What was said to the sub-agent is none.
    let commands = get("/api/commands?sort=time&order=asc").await;
    assert_eq!(commands["total"], 2);
    let (first, second) = (&commands["commands"][0], &commands["commands"][1]);
    assert_eq!(first["prompt_preview"], "fix the build");
    assert!(near(&first["cost"], own + helped));
    assert_eq!(
        (&first["steps"], &first["tools_used"]),
        (&json!(4), &json!(2))
    );
    assert_eq!(second["prompt_preview"], "write the notes");
    assert!(near(&second["cost"], price(MODEL)));

    // The statistics from the messages and the ones from the summaries agree.
    let stats = get("/api/stats").await;
    let counted = &stats["overview"];
    let types = json!({"user": 4, "assistant": 5, "task": 1});
    assert_eq!(
        (&counted["sessions"], &counted["message_types"]),
        (&json!(2), &types)
    );
    assert_eq!(stats["user_interactions"]["real_user_messages"], 2);
    let summed = &get("/api/dashboard-data").await["statistics"]["overview"];
    assert_eq!(summed["total_sessions"], 2);
    for total in [counted, summed] {
        assert!(near(&total["total_cost"], own + helped + price(MODEL)));
    }

    // Its own transcript is there to open.
    let log = get("/api/jsonl-content?file=agent-a1.jsonl&project=-w-app").await;
    assert_eq!(log["lines"].as_array().unwrap().len(), 4);

    let compared = get("/api/sessions/compare?a=one&b=two").await;
    assert!(near(&compared["a"]["cost"], own + helped));
    assert!(near(&compared["b"]["cost"], price(MODEL)));
    assert_eq!(compared["a"]["commands"], 1);

    // The sub-agent itself is shown with the session that started it.
    let teams = ask(
        &state,
        "GET",
        "/api/agent-teams?project=-w-app",
        json!(null),
    )
    .await;
    assert_eq!(teams["teams"].as_array().unwrap().len(), 1);
    let team = &teams["teams"][0];
    assert_eq!(
        (&team["session_id"], &team["title"], &team["team_name"]),
        (&json!("one"), &json!("fix the build"), &Value::Null)
    );
    assert_eq!(
        (&team["agent_count"], &team["sub_agent_message_count"]),
        (&json!(1), &json!(4))
    );
    let graph = get("/api/agent-teams/one").await;
    let agent = &graph["agents"][0];
    assert_eq!(
        (&agent["agent_name"], &agent["agent_type"], &agent["model"]),
        (
            &json!("Find the cause"),
            &json!("Explore"),
            &json!(OTHER_MODEL)
        )
    );
    assert!(near(&graph["lead"]["cost_usd"], own) && near(&agent["cost_usd"], helped));
    let id = agent["session_id"].as_str().unwrap();
    let transcript = get(&format!("/api/agent-teams/one/agent/{id}")).await;
    assert_eq!(transcript["message_count"], json!(4));
    std::fs::remove_dir_all(&home).unwrap();
}
