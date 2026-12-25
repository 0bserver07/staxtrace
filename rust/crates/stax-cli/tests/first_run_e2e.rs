//! The first commands of a new user: the real binary, an invented `$HOME`, and
//! nothing run before them.

use std::path::PathBuf;
use std::process::Command;

struct Home(PathBuf);

impl Home {
    /// Two replies in a Claude Code session and one in a Codex session in the
    /// same folder, a minute old.
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("stax-first-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Self(root);
        home.claude("one", 2);
        let id = "00000009-0000-4000-8000-000000000009";
        let line = |kind: &str, payload: String| {
            format!(
                r#"{{"timestamp":"{}","type":"{kind}","payload":{{{payload}}}}}"#,
                stamp()
            )
        };
        let usage = r#""input_tokens":1000,"output_tokens":1000,"total_tokens":2000"#;
        home.write(
            &format!(".codex/sessions/2026/01/01/rollout-2026-01-01T00-00-00-{id}.jsonl"),
            &[
                line("session_meta", format!(r#""id":"{id}","timestamp":"{}","cwd":"/code/my-shop""#, stamp())),
                line("turn_context", r#""cwd":"/code/my-shop","model":"gpt-5-codex""#.to_owned()),
                line("response_item", r#""type":"message","role":"user","content":[{"type":"input_text","text":"Add a test"}]"#.to_owned()),
                line("response_item", r#""type":"message","role":"assistant","content":[{"type":"output_text","text":"Added"}]"#.to_owned()),
                line("event_msg", format!(r#""type":"token_count","info":{{"total_token_usage":{{{usage}}},"last_token_usage":{{{usage}}}}}"#)),
            ],
        );
        home
    }

    fn claude(&self, session: &str, replies: usize) {
        let line = |kind: &str, n: usize, message: String| {
            format!(
                r#"{{"type":"{kind}","uuid":"{session}-{kind}-{n}","sessionId":"{session}","cwd":"/code/my-shop","timestamp":"{}","message":{{"role":"{kind}",{message}}}}}"#,
                stamp()
            )
        };
        let lines: Vec<String> = (0..replies)
            .flat_map(|n| {
                [
                    line("user", n, r#""content":"Why is the total wrong?""#.to_owned()),
                    line("assistant", n, format!(
                        r#""content":[{{"type":"tool_use","id":"t{n}","name":"Edit","input":{{"file_path":"/code/my-shop/cart.py"}}}}],"id":"msg_{session}_{n}","model":"claude-opus-4-6","usage":{{"input_tokens":1000,"output_tokens":1000}}"#
                    )),
                ]
            })
            .collect();
        self.write(
            &format!(".claude/projects/-code-my-shop/{session}.jsonl"),
            &lines,
        );
    }

    fn write(&self, name: &str, lines: &[String]) {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    fn stax(&self, args: &[&str]) -> (String, String) {
        self.stax_with(&[], args)
    }

    fn stax_with(&self, settings: &[(&str, &str)], args: &[&str]) -> (String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_stax"))
            .args(args)
            .env_clear()
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("COLUMNS", "100")
            .envs(settings.iter().copied())
            .output()
            .expect("spawn stax");
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let (stdout, stderr) = (text(&out.stdout), text(&out.stderr));
        assert!(out.status.success(), "{args:?}: {stdout}{stderr}");
        (stdout, stderr)
    }

    fn messages(&self, args: &[&str]) -> i64 {
        let args = [&["report", "-p", "all", "--format", "json"], args].concat();
        let report: serde_json::Value = serde_json::from_str(&self.stax(&args).0).unwrap();
        report["total_messages"].as_i64().unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stamp() -> String {
    let now = stax_core::queries::pytime::now_micros() - 60_000_000;
    stax_core::queries::pytime::isoformat_utc(now)
}

#[test]
fn status_is_a_first_command() {
    let home = Home::new("status");
    let (stdout, stderr) = home.stax(&["status"]);
    assert!(stdout.contains("(3 msg)"), "{stdout}");
    assert_eq!(stderr, "Reading new sessions...\n");
    let (again, stderr) = home.stax(&["status"]);
    assert_eq!(again, stdout);
    assert_eq!(stderr, "", "the store is fresh");
}

#[test]
fn a_report_reads_what_it_is_asked_to() {
    let home = Home::new("report");
    assert_eq!(home.messages(&["--no-auto-ingest"]), 0);
    assert_eq!(home.messages(&[]), 3);
    assert_eq!(home.messages(&["--provider", "claude"]), 2);
    assert_eq!(home.messages(&["--provider", "codex"]), 1);

    home.claude("two", 1);
    assert_eq!(home.messages(&[]), 3, "under six hours old");
    assert_eq!(home.messages(&["--ingest"]), 4);
}

#[test]
fn a_report_leaves_reading_to_the_dashboard() {
    let home = Home::new("dashboard");
    home.stax(&["report", "--no-auto-ingest"]);
    let lock = home.0.join(".staxtrace/server.lock");
    let held = stax_etl::ingest::lock::acquire(&lock).expect("nobody has it");
    assert_eq!(home.messages(&["--ingest"]), 0);
    drop(held);
    assert_eq!(home.messages(&["--ingest"]), 3);
}

#[test]
fn memory_knows_the_folder_and_the_file() {
    let home = Home::new("memory");
    home.stax(&["status"]);
    let sessions = |args: &[&str]| {
        let args = [&["memory"], args, &["--json"]].concat();
        let answer: serde_json::Value = serde_json::from_str(&home.stax(&args).0).unwrap();
        answer["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|session| {
                assert_eq!(session["project_path"], "/code/my-shop");
                session["provider"].as_str().unwrap().to_owned()
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let both = std::collections::BTreeSet::from(["claude".to_owned(), "codex".to_owned()]);
    assert_eq!(sessions(&["sessions", "/code/my-shop"]), both);
    assert_eq!(sessions(&["sessions", "/code/my-shop/src"]), both);
    assert_eq!(sessions(&["sessions", "/code/my"]).len(), 0);
    let claude = std::collections::BTreeSet::from(["claude".to_owned()]);
    assert_eq!(sessions(&["file", "/code/my-shop/cart.py"]), claude);
}

/// The documented name is the new one; a shell profile may still set the old.
#[test]
fn a_setting_is_read_under_both_of_its_names() {
    let home = Home::new("names");
    let shown = |settings: &[(&str, &str)]| {
        let (stdout, _) = home.stax_with(settings, &["cfg", "ls"]);
        let line = stdout.lines().find(|line| line.contains("budget_tokens"));
        line.expect("the setting is listed")
            .split_whitespace()
            .skip(1)
            .collect::<Vec<_>>()
            .join(" ")
    };
    let new = ("STAXTRACE_DISCOVERY_BUDGET_TOKENS", "1234");
    let old = ("STACKUNDERFLOW_DISCOVERY_BUDGET_TOKENS", "4321");
    assert_eq!(shown(&[]), "2000 [default]");
    assert_eq!(shown(&[new]), "1234 [env]");
    assert_eq!(shown(&[old]), "4321 [env]");
    assert_eq!(shown(&[old, new]), "1234 [env]");
}
