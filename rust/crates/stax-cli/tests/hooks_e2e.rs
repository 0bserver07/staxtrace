//! The hooks as Claude Code runs them: installed into a project, then one
//! process per event with the event on stdin.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("stax-hooks-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("shop/.git")).unwrap();
        Self(root)
    }

    fn stax(&self, args: &[&str], stdin: &str) -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_stax"))
            .args(args)
            .env_clear()
            .env("HOME", &self.0)
            .env("USERPROFILE", &self.0)
            .env("STAXTRACE_HOME", self.0.join("data"))
            .env("CLAUDE_PROJECT_DIR", self.0.join("shop"))
            .current_dir(self.0.join("shop"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn event(&self, hook: &str, session: &str, event: &str, more: &str) -> String {
        let payload = format!(
            r#"{{"session_id": "{session}", "cwd": "/code/shop", "hook_event_name": "{event}",
                "tool_name": "Bash", "tool_input": {{"command": "make test"}}{more}}}"#
        );
        self.stax(&["hooks", "run", hook], &payload)
    }

    fn fails(&self, session: &str) {
        let error = r#", "error": "Exit code 2\nmake: *** No rule to make target test.  Stop.", "is_interrupt": false"#;
        let said = self.event(
            "staxtrace-post-tool-use",
            session,
            "PostToolUseFailure",
            error,
        );
        assert_eq!(said, "");
    }

    fn about_to_run(&self, session: &str) -> String {
        self.event("staxtrace-pretool-recall", session, "PreToolUse", "")
    }

    fn state(&self) -> PathBuf {
        self.0.join("data/proactive_state.json")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn another_session_hears_that_the_command_failed() {
    let home = Home::new("reminders");
    let said = home.stax(&["hooks", "install", "--proactive"], "");
    assert!(said.contains("proactive_enabled"), "{said}");
    let settings = std::fs::read_to_string(home.0.join("shop/.claude/settings.json")).unwrap();
    assert!(settings.contains("PostToolUseFailure"), "{settings}");
    assert!(settings.contains("staxtrace-pretool-recall"), "{settings}");

    home.fails("monday");
    assert_eq!(home.about_to_run("monday"), "", "it knows");
    home.fails("monday");
    let said = home.about_to_run("tuesday");
    assert!(
        said.starts_with(r#"{"hookSpecificOutput": {"hookEventName": "PreToolUse""#)
            && said.contains("This command failed when it was last run")
            && said.contains("No rule to make target test"),
        "{said}"
    );
    assert_eq!(home.about_to_run("wednesday"), "", "it worked on tuesday");

    let store = rusqlite::Connection::open(home.0.join("data/store.db")).unwrap();
    let recorded: i64 = store
        .query_row(
            "SELECT count(*) FROM captured_events WHERE event_kind = 'failure'
               AND payload_json LIKE '%\"exit_code\": 2%' AND payload_json NOT LIKE '%make test%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(recorded, 2);
}

#[test]
fn without_the_option_nothing_is_remembered() {
    let home = Home::new("quiet");
    let said = home.stax(&["hooks", "install", "--inject"], "");
    assert!(!said.contains("proactive_enabled"), "{said}");
    home.fails("monday");
    assert_eq!(home.about_to_run("tuesday"), "");
    assert!(!home.state().exists());

    let said = home.stax(&["hooks", "install", "--proactive", "--dry-run"], "");
    assert!(said.contains("would set proactive_enabled"), "{said}");
    assert!(!home.0.join("data/config.json").exists());
}
