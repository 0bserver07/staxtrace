//! `hooks/inject.py` — the three context-injection hooks.
//!
//! Where the capture handlers WRITE `captured_events`, these READ the store and
//! hand Claude Code a small block of text to splice into the live session:
//!
//! * `SessionStart` → the recent recorded sessions in this repo,
//! * `UserPromptSubmit` → past decisions that lexically overlap the prompt,
//! * `PreToolUse` (Edit/Write/MultiEdit) → messages of other sessions, nothing else.
//!
//! The output is Claude Code's context-injection envelope, rendered with
//! `json.dumps` and **every default** — `", "` / `": "` separators and
//! `ensure_ascii=True`:
//!
//! ```text
//! {"hookSpecificOutput": {"hookEventName": "<Event>", "additionalContext": "<text>"}}
//! ```
//!
//! That last flag is not cosmetic here. The truncator inserts `…` on its own,
//! so the *common* case for a clipped digest is a non-ASCII character in the
//! payload, and `stax_core::queries::pyjson::dumps_default` is the writer that
//! escapes it the way CPython does (`…`). Using the HTTP writer, or
//! serde_json's, would diverge on the first clipped line.
//!
//! ## Divergences from the reference, both filed
//!
//! * **DIV-200 — the reference opens the store READ-WRITE from a hook.**
//!   `inject._connect` calls `store.db.connect`, which is
//!   `sqlite3.connect(...)` followed by `PRAGMA journal_mode = WAL` and
//!   `PRAGMA synchronous = NORMAL`. On a store that is not already in WAL that
//!   is a write to the maintainer's live database, performed from inside an
//!   agent's hook budget, by a code path whose own docstring says "Fast +
//!   read-only … no writes of our own". This port opens `SQLITE_OPEN_READ_ONLY`.
//!   No stdout effect; recorded, not hidden.
//! * **DIV-026 (inherited)** — `discovery`'s `find_*` functions bump
//!   `discovery_telemetry` for every surfaced session, so the reference writes a
//!   second time per injection fire. A read-only handle cannot, which is the
//!   ruling already on the books for the CLI verbs.

use stax_core::lexical::LexicalIndex;
use stax_core::queries::pyjson::Value;
use stax_core::queries::{self, paths, pyjson};
use stax_core::store::Store;

use crate::env::{HookEnv, abspath};
use crate::pystr;
use crate::templates;

// ── budgets ─────────────────────────────────────────────────────────────────

/// Look up a canonical injection id without re-running the external legacy-id
/// normalizer. The event/id table is the installed-hook authority.
fn injection_event(hook_id: &str) -> Option<&'static str> {
    templates::INJECT_EVENT_HOOK_IDS
        .iter()
        .find_map(|&(event, id)| (id == hook_id).then_some(event))
}

/// `inject._TOKEN_BUDGET` — SessionStart fires once and can afford a fuller
/// digest; the per-prompt / per-edit hooks stay lean.
#[must_use]
pub fn token_budget(hook_id: &str) -> i64 {
    match injection_event(hook_id) {
        Some("SessionStart") => 400,
        // `_clip`'s `.get(hook_id, 200)` — the default for an id with no entry.
        _ => 200,
    }
}

/// `inject._CHARS_PER_TOKEN` — the chars/4 estimate the discovery packer uses.
const CHARS_PER_TOKEN: i64 = 4;

const SESSION_START_LIMIT: i64 = 6;
const USER_PROMPT_LIMIT: usize = 3;
/// Of how many sessions the hits are read to find those that say the very word.
const SESSIONS_LOOKED_AT: i64 = 20;

const SNIPPET_CHARS: usize = 140;

// ── public entry point ──────────────────────────────────────────────────────

/// `inject.build_injection` — the JSON envelope for *hook_id*, or `""`.
///
/// Never fails. Any failure — unknown id, bad payload, no store, query error —
/// returns `""` so the caller emits nothing and exits 0. An empty return is also
/// the normal "nothing useful to say" outcome, not just the error path; the
/// reference's blanket `except Exception` is reproduced as a `Result` that every
/// internal step folds into `""`.
#[must_use]
pub fn build_injection(hook_id: &str, payload: &Value, env: &HookEnv) -> String {
    let Some(event) = injection_event(hook_id) else {
        return String::new();
    };

    let budget = token_budget(hook_id);
    let text = match event {
        "SessionStart" => session_start_context(payload, env, budget),
        "UserPromptSubmit" => user_prompt_context(payload, env),
        // Before an edit it only hands over messages. The recall hook, which is
        // installed with it, tells what is known about the file.
        _ => Ok(String::new()),
    }
    .unwrap_or_default();

    // The agent inbox rides the same two mid-session events (agent-remotes
    // Phase 3): unseen cross-machine messages surface ahead of the memory
    // block, once each. Works even with no store — the inbox is files.
    // PreToolUse is what makes this a real interject: a message lands in a
    // *running* turn at the next tool call, not just at the next prompt.
    //
    // Placed BEFORE `clip`, as the reference places it: the inbox block is
    // inside the hook's token budget, not on top of it, so a chatty peer costs
    // the memory block its tail rather than blowing the budget. And
    // `render_for_injection` is called unconditionally for these two ids —
    // its mark-seen side effect fires even when the text it produced is
    // dropped by the emptiness check below, which is the reference's
    // behaviour and the reason a message is never announced twice.
    let text = if matches!(event, "UserPromptSubmit" | "PreToolUse") {
        let inbox = stax_core::agent_inbox::render_for_injection(Some(&env.app_dir));
        if inbox.is_empty() {
            text
        } else if text.trim().is_empty() {
            inbox
        } else {
            format!("{inbox}\n\n{text}").trim().to_string()
        }
    } else {
        text
    };

    let text = clip(&text, hook_id);
    if text.trim().is_empty() {
        return String::new();
    }
    pyjson::dumps_default(&Value::Object(vec![(
        "hookSpecificOutput".into(),
        Value::Object(vec![
            ("hookEventName".into(), Value::Str(event.to_string())),
            ("additionalContext".into(), Value::Str(text)),
        ]),
    )]))
}

// ── store access ────────────────────────────────────────────────────────────

/// `inject._connect` — the store for reading, or `None` if it isn't there yet.
///
/// No schema apply: injection is a reader. The short `busy_timeout` is the
/// reference's, and its reasoning is the reference's too — injected context is
/// nice-to-have, so a fire under writer contention skips rather than stalls the
/// agent. See DIV-200 in the module docs for the one thing that differs.
fn connect(env: &HookEnv) -> Option<Store> {
    if !env.store_path.exists() {
        return None;
    }
    let store = Store::open_read_only(&env.store_path).ok()?;
    store
        .conn()
        .busy_timeout(std::time::Duration::from_millis(250))
        .ok()?;
    Some(store)
}

// ── SessionStart: project digest ────────────────────────────────────────────

fn session_start_context(
    payload: &Value,
    env: &HookEnv,
    token_budget: i64,
) -> anyhow::Result<String> {
    let Some(cwd) = payload
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(String::new());
    };
    let Some(store) = connect(env) else {
        return Ok(String::new());
    };
    if project_of(store.conn(), cwd).is_none() {
        return Ok(String::new());
    }
    let result = queries::find_sessions_in_path(
        store.conn(),
        cwd,
        None,
        SESSION_START_LIMIT,
        None,
        &env.budget(token_budget),
    )?;

    if result.sessions.is_empty() {
        return Ok(String::new());
    }
    let mut lines =
        vec!["[staxtrace memory] This project has prior recorded coding sessions:".to_string()];
    lines.extend(result.sessions.iter().map(session_line));
    lines.push(
        "Query this history with `stax memory sessions --json`, or \
         `memory file <path> --json` / `memory decisions \"<topic>\" --json`."
            .to_string(),
    );
    Ok(lines.join("\n"))
}

/// `inject._session_line`.
fn session_line(m: &queries::SessionMatch) -> String {
    let ts = date_or_undated(&m.last_ts);
    let provider = if m.provider.is_empty() {
        "?"
    } else {
        m.provider.as_str()
    };
    format!(
        "  • {ts}  {} msgs  ${}  [{provider}]",
        m.message_count,
        pystr::format_2f(m.cost_usd)
    )
}

/// `(getattr(m, "last_ts", "") or "")[:10] or "(undated)"`.
fn date_or_undated(last_ts: &str) -> String {
    let head = pystr::head(last_ts, 10);
    if head.is_empty() {
        "(undated)".to_string()
    } else {
        head
    }
}

// ── UserPromptSubmit: matching past decision ────────────────────────────────

const MIN_TOKEN_LEN: usize = 5;

/// `inject._TOKEN_RE` = `[A-Za-z0-9_./:-]+`, scanned rather than compiled — the
/// class is a fixed ASCII set, so a byte scan is exactly the same automaton and
/// costs nothing at spawn.
fn tokens(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (index, byte) in bytes.iter().enumerate() {
        let member =
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'/' | b':' | b'-');
        match (member, start) {
            (true, None) => start = Some(index),
            (false, Some(begin)) => {
                out.push(&text[begin..index]);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(begin) = start {
        out.push(&text[begin..]);
    }
    out
}

/// Whether `word` names something in code or on disk, like `daily_mart`,
/// `buildQuery`, `src/app.rs` or `gpt-5.6`. Words of plain language are in too many
/// sessions to say what one was about.
fn is_name(word: &str) -> bool {
    let pairs = |test: fn(u8, u8) -> bool| word.as_bytes().windows(2).any(|p| test(p[0], p[1]));
    let snake = pairs(|a, b| a.is_ascii_alphanumeric() && b == b'_');
    let camel = pairs(|a, b| a.is_ascii_lowercase() && b.is_ascii_uppercase());
    // Not the end of a sentence without a space after it, unless in lower case.
    let dotted = pairs(|a, b| a == b'.' && (b.is_ascii_lowercase() || b.is_ascii_digit()));
    let path = word.matches('/').count() > 1 || (word.contains('/') && word.contains('-'));
    snake || camel || path || word.contains("::") || (dotted && !word.contains(".."))
}

/// `inject._prompt_to_query` — what to look up for a prompt: the longest name in
/// it, or `None`, and then nothing is said.
#[must_use]
pub fn prompt_to_query(prompt: &str) -> Option<String> {
    let window = pystr::head(prompt.trim(), 400);
    tokens(&window)
        .into_iter()
        .map(|raw| raw.trim_matches(|c| matches!(c, '.' | '/' | ':' | '-')))
        .filter(|word| pystr::len_chars(word) >= MIN_TOKEN_LEN && is_name(word))
        // The first of the longest.
        .rev()
        .max_by_key(|word| word.len())
        .map(str::to_string)
}

fn user_prompt_context(payload: &Value, env: &HookEnv) -> anyhow::Result<String> {
    let text = |key: &str| payload.get(key).and_then(Value::as_str);
    let (Some(query), Some(cwd)) = (text("prompt").and_then(prompt_to_query), text("cwd")) else {
        return Ok(String::new());
    };
    let (Some(store), Some(index)) = (connect(env), LexicalIndex::beside_store(&env.store_path))
    else {
        return Ok(String::new());
    };
    let Some(project) = project_of(store.conn(), cwd) else {
        return Ok(String::new());
    };
    let found = queries::past_decisions_in(
        &index,
        store.conn(),
        &query,
        &project,
        SESSIONS_LOOKED_AT,
        &env.budget(0),
    )?;
    // The index knows words, not the signs between them. And what was said in this
    // session is known already.
    let name = query.to_lowercase();
    let says_it = |snippet: &str| snippet.to_lowercase().contains(&name);
    let mut lines: Vec<String> = found
        .iter()
        .filter(|session| Some(session.session_id.as_str()) != text("session_id"))
        .filter(|session| session.snippet.as_deref().is_some_and(says_it))
        .take(USER_PROMPT_LIMIT)
        .map(decision_line)
        .collect();
    if lines.is_empty() {
        return Ok(String::new());
    }
    let title = format!("[staxtrace memory] Past sessions here mention \"{query}\":");
    lines.insert(0, title);
    lines.push(format!(
        "Full context: `stax memory decisions \"{query}\" --json`."
    ));
    Ok(lines.join("\n"))
}

/// `inject._decision_line`.
fn decision_line(m: &queries::SessionMatch) -> String {
    let ts = date_or_undated(&m.last_ts);
    let snippet = pystr::trim(m.snippet.as_deref().unwrap_or(""), SNIPPET_CHARS);
    if snippet.is_empty() {
        format!("  • {ts}  (session {})", pystr::head(&m.session_id, 12))
    } else {
        format!("  • {ts}  {snippet}")
    }
}

// ── small utils ─────────────────────────────────────────────────────────────

/// The recorded project that `cwd` is in. A folder without sessions of its own is
/// in the home folder's, if that has some, but they say nothing about the folder.
fn project_of(conn: &rusqlite::Connection, cwd: &str) -> Option<String> {
    let project = queries::detect_cwd_project_slug(conn, cwd)?;
    let home = paths::home_dir().map(|home| paths::flatten(&home.to_string_lossy()));
    let is_home = |name: &str| home.as_deref() == Some(&*paths::flatten(name));
    (!is_home(&project) || is_home(cwd)).then_some(project)
}

/// The name of the project in a `cwd`: `/Users/a/b` → `-Users-a-b`.
///
/// Best-effort by design: the `cwd` of a session that moved into a folder of the
/// project gives a name no project has, and what is asked for that project is
/// then nothing.
#[must_use]
pub fn slug_from_cwd(cwd: Option<&Value>, env: &HookEnv) -> Option<String> {
    let cwd = cwd?.as_str()?;
    if cwd.is_empty() {
        return None;
    }
    let folder = abspath(cwd, &env.cwd);
    Some(paths::flatten(folder.trim_end_matches('/')))
}

/// `inject._clip` — hard-clip to the hook's token budget (the chars/4 estimate).
///
/// The real, unconditional bound: `context_budget` caps row *count*, but the
/// rendered text is what lands in the context window, so it gets the final say.
#[must_use]
pub fn clip(text: &str, hook_id: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let max_chars = token_budget(hook_id) * CHARS_PER_TOKEN;
    pystr::clip(text, usize::try_from(max_chars).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU32 = AtomicU32::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock before the epoch")
                .as_nanos();
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "stax-inject-dispatch-{tag}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create injection scratch directory");
            Self { path }
        }

        fn store(&self) -> PathBuf {
            self.path.join("store.db")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn env() -> HookEnv {
        HookEnv {
            store_path: PathBuf::from("/nonexistent/store.db"),
            app_dir: PathBuf::from("/nonexistent"),
            weights: (0.5, 0.2, 0.3),
            now_micros: 1_785_456_000_000_000,
            cwd: PathBuf::from("/home/u/proj"),
            project_dir: None,
            config: None,
            proactive_disabled: None,
            recall_timeout: None,
            memory_bin: "stackunderflow".into(),
            proactive: crate::env::ProactiveSettings::default(),
        }
    }

    fn obj(pairs: &[(&str, Value)]) -> Value {
        Value::Object(
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone()))
                .collect(),
        )
    }

    fn seeded_env(tag: &str) -> (Scratch, HookEnv) {
        let scratch = Scratch::new(tag);
        let project_dir = scratch.path.join("project");
        fs::create_dir_all(project_dir.join("src")).expect("create seeded project tree");
        let project_dir = paths::canonical(&project_dir).expect("resolve seeded project tree");
        let project_path = project_dir.to_string_lossy().into_owned();
        let file_path = project_dir
            .join("src/lib.rs")
            .to_string_lossy()
            .into_owned();
        let env = HookEnv {
            store_path: scratch.store(),
            app_dir: scratch.path.clone(),
            cwd: project_dir,
            ..env()
        };
        let conn = rusqlite::Connection::open(&env.store_path).expect("create injection store");
        stax_core::schema::apply(&conn).expect("apply production schema");
        conn.execute(
            "INSERT INTO projects \
             (id, provider, slug, path, display_name, first_seen, last_modified) \
             VALUES (1, 'local', ?, ?, 'project', 0, 0)",
            rusqlite::params![
                stax_core::queries::paths::flatten(&project_path),
                project_path
            ],
        )
        .expect("seed project");
        conn.execute_batch(
            r#"
            INSERT INTO sessions
              (id, project_id, session_id, first_ts, last_ts, message_count)
            VALUES
              (1, 1, 'seeded-session',
               '2026-07-30T09:00:00+00:00', '2026-07-30T10:00:00+00:00', 3);

            INSERT INTO session_mart
              (session_id, project_id, provider, first_ts, last_ts, message_count, cost_usd)
            VALUES
              ('seeded-session', 1, 'local',
               '2026-07-30T09:00:00+00:00', '2026-07-30T10:00:00+00:00', 3, 0.25);
            "#,
        )
        .expect("seed session evidence");

        let partition: String = conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                 AND (name GLOB 'messages_[0-9][0-9][0-9][0-9][0-9][0-9]' \
                      OR name = 'messages_unknown') \
                 ORDER BY name LIMIT 1",
                [],
                |row| row.get(0),
            )
            .expect("production schema must expose a message partition");
        let suffix = partition
            .strip_prefix("messages_")
            .expect("trusted partition prefix");
        assert!(
            suffix == "unknown"
                || (suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_digit())),
            "reject an untrusted partition identifier"
        );
        let insert = format!(
            "INSERT INTO \"{partition}\" \
             (id, session_fk, seq, timestamp, role, content_text, tools_json, raw_json) \
             VALUES (?, 1, ?, ?, ?, ?, ?, '{{}}')"
        );
        conn.execute(
            &insert,
            rusqlite::params![
                1_i64,
                1_i64,
                "2026-07-30T09:10:00+00:00",
                "user",
                "keep canonicalDispatchToken in the selected path",
                "[]"
            ],
        )
        .expect("seed decision message");
        let tools_json = pyjson::dumps_default(&Value::Array(vec![obj(&[
            ("name", Value::Str("Edit".into())),
            ("input", obj(&[("file_path", Value::Str(file_path))])),
        ])]));
        conn.execute(
            &insert,
            rusqlite::params![
                2_i64,
                2_i64,
                "2026-07-30T09:20:00+00:00",
                "assistant",
                "",
                tools_json
            ],
        )
        .expect("seed file edit message");
        conn.execute(
            &insert,
            rusqlite::params![
                3_i64,
                3_i64,
                "2026-07-30T09:30:00+00:00",
                "user",
                "that broke the build",
                "[]"
            ],
        )
        .expect("seed failure response");
        let visible: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .expect("read production messages view");
        assert_eq!(visible, 3, "the production view must expose seeded rows");
        drop(conn);
        let decision = "keep canonicalDispatchToken in the selected path";
        index(&env, &[("seeded-session", &project_path, decision)]);
        (scratch, env)
    }

    /// The search index that is kept next to the store, with `(session, folder of
    /// the project, text)`.
    fn index(env: &HookEnv, messages: &[(&str, &str, &str)]) {
        let path = env.store_path.with_file_name("search_index.db");
        let conn = rusqlite::Connection::open(path).expect("create the index");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS messages (
                 id INTEGER PRIMARY KEY, session_id TEXT, project TEXT, role TEXT, content TEXT,
                 timestamp TEXT, model TEXT, tokens_input INTEGER DEFAULT 0,
                 tokens_output INTEGER DEFAULT 0);
             CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
                 content, content='messages', content_rowid='id', tokenize='porter unicode61');
             CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
                 INSERT INTO messages_fts(rowid, content) VALUES (new.id, new.content);
             END;",
        )
        .expect("index schema");
        for (session, folder, text) in messages {
            conn.execute(
                "INSERT INTO messages (session_id, project, role, content, timestamp) \
                 VALUES (?, ?, 'user', ?, '2026-07-30T09:10:00+00:00')",
                rusqlite::params![session, paths::flatten(folder), text],
            )
            .expect("index row");
        }
    }

    #[test]
    fn an_unknown_id_injects_nothing() {
        assert_eq!(build_injection("nope", &Value::Object(vec![]), &env()), "");
        // A capture id is not an injection id, even though it HAS an event.
        assert_eq!(
            build_injection("staxtrace-stop", &Value::Object(vec![]), &env()),
            ""
        );
    }

    #[test]
    fn a_missing_store_injects_nothing_rather_than_failing() {
        let payload = Value::Object(vec![("cwd".into(), Value::Str("/home/u/proj".into()))]);
        assert_eq!(
            build_injection("staxtrace-inject-session-start", &payload, &env()),
            ""
        );
    }

    #[test]
    fn a_prompt_brings_up_other_sessions_that_have_the_very_word() {
        let (_scratch, env) = seeded_env("prompt");
        let folder = env.cwd.to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(&env.store_path).expect("the store");
        conn.execute(
            "INSERT INTO sessions (id, project_id, session_id, first_ts, last_ts, message_count) \
             VALUES (2, 1, 'words-apart', '2026-07-29T09:00:00+00:00', '2026-07-29T10:00:00+00:00', 1)",
            [],
        )
        .expect("another session");
        let apart = "the daily, mart by mart";
        index(
            &env,
            &[
                ("words-apart", &folder, apart),
                ("seeded-session", &folder, "daily_mart"),
            ],
        );
        let said = |prompt: &str, session: &str| {
            let payload = obj(&[
                ("prompt", Value::Str(prompt.to_owned())),
                ("cwd", Value::Str(folder.clone())),
                ("session_id", Value::Str(session.to_owned())),
            ]);
            build_injection("staxtrace-inject-user-prompt", &payload, &env)
        };
        let answer = said("is daily_mart right?", "now");
        assert!(answer.contains("2026-07-30"), "{answer}");
        assert!(!answer.contains("2026-07-29"), "{answer}");
        // What this session said itself is no news to it.
        assert_eq!(said("is daily_mart right?", "seeded-session"), "");
        assert_eq!(said("is that right?", "now"), "");
        std::fs::remove_file(env.store_path.with_file_name("search_index.db")).expect("remove");
        assert_eq!(
            said("is daily_mart right?", "now"),
            "",
            "no slow search instead"
        );
    }

    #[test]
    fn sessions_of_the_home_folder_are_not_those_of_every_folder_in_it() {
        let (_scratch, env) = seeded_env("home");
        let home = queries::paths::home_dir().expect("a home folder");
        let home = home.to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(&env.store_path).expect("the store");
        let slug = queries::paths::flatten(&home);
        conn.execute(
            "UPDATE projects SET path = NULL, slug = ?",
            rusqlite::params![slug],
        )
        .expect("rename");
        drop(conn);
        let said = |folder: &str| {
            let payload = obj(&[("cwd", Value::Str(folder.to_owned()))]);
            build_injection("staxtrace-inject-session-start", &payload, &env)
        };
        assert!(said(&home).contains("prior recorded coding sessions"));
        assert_eq!(said(&format!("{home}/a-new-project")), "");
    }

    #[test]
    fn canonical_query_errors_and_malformed_payloads_are_silent() {
        let scratch = Scratch::new("query-failure");
        let broken = HookEnv {
            store_path: scratch.store(),
            app_dir: scratch.path.clone(),
            ..env()
        };
        drop(
            rusqlite::Connection::open(&broken.store_path)
                .expect("create a store without the production schema"),
        );
        let payload = obj(&[("cwd", Value::Str("/project".into()))]);
        assert_eq!(
            crate::handlers::run("staxtrace-inject-session-start", &payload, false, &broken,)
                .stdout,
            ""
        );
        assert_eq!(
            crate::handlers::run(
                "staxtrace-inject-user-prompt",
                &Value::Str("malformed".into()),
                false,
                &broken,
            )
            .stdout,
            ""
        );
    }

    #[test]
    fn every_canonical_injection_and_legacy_command_reaches_the_same_envelope() {
        let (_scratch, env) = seeded_env("matrix");
        let project_path = env.cwd.to_string_lossy().into_owned();
        let source_dir = env.cwd.join("src").to_string_lossy().into_owned();
        let cases = [
            (
                "staxtrace-inject-session-start",
                "stackunderflow-inject-session-start",
                obj(&[("cwd", Value::Str(source_dir))]),
                "SessionStart",
                "prior recorded coding sessions",
            ),
            (
                "staxtrace-inject-user-prompt",
                "stackunderflow-inject-user-prompt",
                obj(&[
                    (
                        "prompt",
                        Value::Str("what about canonicalDispatchToken?".into()),
                    ),
                    ("cwd", Value::Str(project_path)),
                ]),
                "UserPromptSubmit",
                "canonicalDispatchToken",
            ),
        ];

        for (canonical_id, legacy_id, payload, event, evidence) in cases {
            if event == "SessionStart" {
                let direct = session_start_context(&payload, &env, 400)
                    .expect("seeded SessionStart query must succeed");
                assert!(
                    !direct.is_empty(),
                    "the seeded SessionStart store must warrant output"
                );
            }
            let canonical = crate::handlers::run(canonical_id, &payload, false, &env).stdout;
            let legacy = crate::handlers::run(legacy_id, &payload, false, &env).stdout;
            assert!(!canonical.is_empty(), "{canonical_id} must inject evidence");
            assert_eq!(legacy, canonical, "legacy input must normalize once");
            assert!(
                canonical.contains(&format!(r#""hookEventName": "{event}""#)),
                "{canonical_id} selected the wrong event envelope: {canonical}"
            );
            assert!(
                canonical.contains(evidence),
                "{canonical_id} omitted its seeded evidence: {canonical}"
            );
        }
    }

    #[test]
    fn only_the_two_canonical_mid_session_hooks_consume_inbox_messages() {
        let (_scratch, env) = seeded_env("inbox");
        stax_core::agent_inbox::deliver_local(
            "fresh coordination note",
            "peer",
            "message-1",
            "2026-08-27T12:00:00+00:00",
            Some(&env.app_dir),
        )
        .expect("seed inbox message");
        let session_start = crate::handlers::run(
            "staxtrace-inject-session-start",
            &obj(&[(
                "cwd",
                Value::Str(env.cwd.join("src").to_string_lossy().into_owned()),
            )]),
            false,
            &env,
        )
        .stdout;
        assert!(!session_start.contains("[staxtrace inbox]"));
        assert_eq!(
            stax_core::agent_inbox::list_messages(false, Some(&env.app_dir)).len(),
            1,
            "SessionStart must leave the inbox message unseen"
        );

        let prompt_payload = obj(&[
            (
                "prompt",
                Value::Str("what about canonicalDispatchToken?".into()),
            ),
            ("cwd", Value::Str(env.cwd.to_string_lossy().into_owned())),
        ]);
        let prompt_output =
            crate::handlers::run("staxtrace-inject-user-prompt", &prompt_payload, false, &env)
                .stdout;
        let inbox = prompt_output
            .find("[staxtrace inbox]")
            .expect("prompt inbox block");
        let memory = prompt_output
            .find("[staxtrace memory]")
            .expect("prompt memory block");
        assert!(inbox < memory, "the inbox must remain ahead of memory");
        assert!(prompt_output.contains("fresh coordination note"));
        assert!(stax_core::agent_inbox::list_messages(false, Some(&env.app_dir)).is_empty());

        stax_core::agent_inbox::deliver_local(
            "second coordination note",
            "peer",
            "message-2",
            "2026-08-27T12:01:00+00:00",
            Some(&env.app_dir),
        )
        .expect("seed second inbox message");
        // The file has failed before, which is for the recall hook to tell.
        let pretool_output = crate::handlers::run(
            "staxtrace-inject-pre-tool-use",
            &obj(&[(
                "tool_input",
                obj(&[(
                    "file_path",
                    Value::Str(env.cwd.join("src/lib.rs").to_string_lossy().into_owned()),
                )]),
            )]),
            false,
            &env,
        )
        .stdout;
        assert!(pretool_output.contains("second coordination note"));
        assert!(pretool_output.contains("[staxtrace inbox]"));
        assert!(!pretool_output.contains("[staxtrace memory]"));
        assert!(stax_core::agent_inbox::list_messages(false, Some(&env.app_dir)).is_empty());
    }

    #[test]
    fn canonical_registry_drives_the_exact_injection_budgets() {
        assert_eq!(token_budget("staxtrace-inject-session-start"), 400);
        assert_eq!(token_budget("staxtrace-inject-user-prompt"), 200);
        assert_eq!(token_budget("staxtrace-inject-pre-tool-use"), 200);
        assert_eq!(token_budget("staxtrace-stop"), 200);
        assert_eq!(token_budget("unknown"), 200);
    }

    #[test]
    fn the_query_picker_favours_identifier_shapes() {
        assert_eq!(
            prompt_to_query("please update services/discovery.py now").as_deref(),
            Some("services/discovery.py")
        );
        // The longest, and of those the first.
        for (prompt, query) in [
            ("rename theThing to otherwise", "theThing"),
            ("is daily_mart slower than tool_mart?", "daily_mart"),
            ("price gpt-5.6 like gpt-5.5", "gpt-5.6"),
            ("look in web/my-shop", "web/my-shop"),
            ("see src/pages/home and Cart::total()", "src/pages/home"),
        ] {
            let found = prompt_to_query(prompt);
            assert_eq!(found.as_deref(), Some(query), "{prompt}");
        }
        // Plain words are everywhere.
        for prompt in [
            "",
            "   ",
            "please continue",
            "is the certificate page done?",
            "make it work it..review the configuration",
            "yes and/or no, IMPORTANT",
            "That is wrong.Stop now. e.g. this",
        ] {
            assert_eq!(prompt_to_query(prompt), None, "{prompt}");
        }
    }

    #[test]
    fn the_token_scanner_matches_the_character_class() {
        assert_eq!(tokens("a-b_c.d/e:f g!h"), vec!["a-b_c.d/e:f", "g", "h"]);
        assert_eq!(tokens(""), Vec::<&str>::new());
        assert_eq!(tokens("!!!"), Vec::<&str>::new());
    }

    #[test]
    fn strip_of_the_token_edges_matches_python() {
        // `raw.strip("./:-")` — both ends, any of the four characters.
        assert_eq!(
            prompt_to_query("...config.toml...").as_deref(),
            Some("config.toml")
        );
    }

    #[test]
    fn the_clip_is_the_real_bound() {
        let long = "x".repeat(2_000);
        let clipped = clip(&long, "staxtrace-inject-session-start");
        assert_eq!(pystr::len_chars(&clipped), 1_600);
        assert!(clipped.ends_with('…'));
        // The per-prompt budget is a quarter of that.
        let clipped = clip(&long, "staxtrace-inject-user-prompt");
        assert_eq!(pystr::len_chars(&clipped), 800);
        let clipped = clip(&long, "staxtrace-inject-pre-tool-use");
        assert_eq!(pystr::len_chars(&clipped), 800);
        // An unknown id takes `.get(hook_id, 200)`.
        assert_eq!(pystr::len_chars(&clip(&long, "who?")), 800);
    }

    #[test]
    fn the_envelope_escapes_non_ascii_like_cpython() {
        // The ellipsis the truncator itself inserts is the common case.
        let rendered = pyjson::dumps_default(&Value::Object(vec![(
            "hookSpecificOutput".into(),
            Value::Object(vec![
                ("hookEventName".into(), Value::Str("SessionStart".into())),
                ("additionalContext".into(), Value::Str("a…b".into())),
            ]),
        )]));
        assert_eq!(
            rendered,
            r#"{"hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "a\u2026b"}}"#
        );
    }

    #[test]
    fn the_slug_encoding_matches_the_adapters() {
        for (cwd, slug) in [
            ("/Users/a/b", "-Users-a-b"),
            ("/Users/a/my_proj/", "-Users-a-my-proj"),
            ("/srv/shop.example/new cart", "-srv-shop-example-new-cart"),
            ("src", "-home-u-proj-src"),
        ] {
            let cwd = Value::Str(cwd.into());
            assert_eq!(slug_from_cwd(Some(&cwd), &env()).as_deref(), Some(slug));
        }
        assert_eq!(slug_from_cwd(None, &env()), None);
    }

    #[test]
    fn undated_rows_say_so() {
        assert_eq!(date_or_undated(""), "(undated)");
        assert_eq!(date_or_undated("2026-07-31T12:00:00"), "2026-07-31");
    }
}
