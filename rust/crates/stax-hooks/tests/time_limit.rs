//! The agent waits for a hook, so a hook that is stuck gives up.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn a_hook_that_is_stuck_ends_without_an_error() {
    let started = Instant::now();
    let mut hook = Command::new(env!("CARGO_BIN_EXE_stax-hooks"))
        .args(["run", "staxtrace-inject-user-prompt"])
        .env("HOME", std::env::temp_dir())
        .env("USERPROFILE", std::env::temp_dir())
        .env(
            "STAXTRACE_HOME",
            std::env::temp_dir().join("stax-hook-stuck"),
        )
        // Nothing comes, and it is not closed either.
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("the hook starts");
    let stdin = hook.stdin.take();
    let done = hook.wait().expect("the hook ends");
    drop(stdin);
    assert!(done.success(), "{done}");
    assert!(started.elapsed() > Duration::from_secs(1));
    assert!(started.elapsed() < Duration::from_secs(20));
}
