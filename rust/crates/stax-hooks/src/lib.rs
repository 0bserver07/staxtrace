//! The hook surface — the layer that runs inside a coding agent's hook budget.
//!
//! Charter (`docs/specs/rust-port.md` §3): port the Python `hooks/` package. The
//! budget is the whole point. Python's CLI process floor alone is 159 ms
//! (measured; `rust/PERF.md`), so every hook the reference installs pays that
//! before it reads a single row, and the design is bent around it — bounded
//! sidecar reads, a 250 ms `busy_timeout` that would rather skip than wait, a
//! 1.5 s subprocess deadline for a query that takes milliseconds. Wave 0 measured
//! this port's process floor at **0.94 ms**, 176× lower, and wave 6 measures the
//! whole fire end to end rather than asserting it.
//!
//! ## The eight entry points
//!
//! | family | id | event | matcher | what it does |
//! |---|---|---|---|---|
//! | capture | `staxtrace-post-tool-use` | PostToolUseFailure | `Bash` | **writes** a `failure` row |
//! | capture | `staxtrace-user-prompt` | UserPromptSubmit | — | **writes** a `correction` row |
//! | capture | `staxtrace-stop` | Stop | — | **writes** a `boundary` row + session totals |
//! | capture | `staxtrace-pre-compact` | PreCompact | — | **writes** a `snapshot` row |
//! | inject | `staxtrace-inject-session-start` | SessionStart | — | reads: the project digest |
//! | inject | `staxtrace-inject-user-prompt` | UserPromptSubmit | — | reads: what was said before |
//! | inject | `staxtrace-inject-pre-tool-use` | PreToolUse | `Edit|Write|MultiEdit` | reads: messages of other sessions |
//! | recall | `staxtrace-pretool-recall` | PreToolUse | `Edit|Write|Bash` | **spawns** `memory file --json` |
//!
//! Capture and injection are independently opt-in (`hooks install` /
//! `hooks install --inject`); [`proactive`], which counts what recall says and
//! remembers failed commands, is opt-in again on top of that (`--proactive`).
//!
//! ## Is the hook path read-only?
//!
//! No, and the answer is per-family. Recorded rather than assumed:
//!
//! * **Injection — read-only here, read-WRITE in the reference (DIV-200).**
//!   `inject._connect` goes through `store.db.connect`, which opens read-write
//!   and issues `PRAGMA journal_mode = WAL`. This port opens
//!   `SQLITE_OPEN_READ_ONLY`. Invisible on stdout.
//! * **Capture — writes, by design, in both (DIV-201).** Ported bug-for-bug,
//!   including the `CREATE TABLE IF NOT EXISTS` self-heal that runs on every
//!   recorded fire.
//! * **Recall — read-only itself, but it spawns a process** that is the Python
//!   CLI and therefore writes whatever that writes (DIV-026's telemetry).
//! * **The reminders — never `store.db`:** one small locked JSON file next to
//!   it, so a hook cannot contend with the ingest writer.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod env;
pub mod handlers;
pub mod inject;
pub mod install;
pub mod jsonerr;
pub mod proactive;
pub mod pystr;
pub mod recall;
pub mod repair;
pub mod templates;

pub use env::HookEnv;
pub use handlers::{Fired, run};
pub use inject::build_injection;
pub use recall::build_recall;
