//! `hooks/handlers.py` — the dispatch point Claude Code actually runs.
//!
//! One short-lived process per fire: Claude Code spawns it, pipes the payload as
//! JSON on stdin, and (for the passive-observer hooks) ignores the result. The
//! contract is narrow and defensive — `run()` catches everything and returns
//! `0`. We are a tape recorder, not a gate.
//!
//! Eight ids arrive here. Four RECORD (`captured_events`), three INJECT
//! ([`crate::inject`]) and one RECALLS ([`crate::recall`]). Only events worth a
//! row produce one: a shell command that failed, a prompt that *looked like a
//! correction*, every `Stop` and every `PreCompact`. An ordinary prompt is a
//! silent no-op.
//!
//! ## The write, flagged
//!
//! **DIV-201 — the capture hooks WRITE the live store, and this port does too.**
//! Three writes per recorded fire, on the agent's critical path:
//! `store.db.connect`'s `PRAGMA journal_mode = WAL`, a `CREATE TABLE IF NOT
//! EXISTS captured_events` (+ two indexes) self-heal, and an `INSERT OR IGNORE`.
//! That is the feature working as designed — a capture hook that does not
//! capture is nothing — so it is ported **bug-for-bug**, including the schema
//! self-heal (`ensure_captured_events_table` deliberately does *not* bump
//! `user_version`, so it can race the dashboard's `v010` migration and both
//! win). It is called out because "hooks are read-only" is false for this crate
//! and the next reader must not assume it: the injection half is read-only
//! (DIV-200), the capture half is not.

use rusqlite::{Connection, config::DbConfig};
use stax_core::failure;
use stax_core::queries::pyjson::Value;
use stax_core::queries::{pyjson, pytime};

use crate::env::HookEnv;
use crate::inject;
use crate::pystr;
use crate::templates;

/// `event_kind` values written to `captured_events`.
pub const KIND_FAILURE: &str = "failure";
/// See [`KIND_FAILURE`].
pub const KIND_CORRECTION: &str = "correction";
/// See [`KIND_FAILURE`].
pub const KIND_BOUNDARY: &str = "boundary";
/// See [`KIND_FAILURE`].
pub const KIND_SNAPSHOT: &str = "snapshot";

/// `handlers._TRUNCATE` — how much of an error line survives into the sanitised
/// payload. Long enough to be useful, short enough that a secret pasted into a
/// prompt does not end up here.
const TRUNCATE: usize = 500;

/// The host whose hooks this module implements (`handlers._HOST_PROVIDER`).
///
/// Everything in `hooks/` is Claude Code's hook surface, so a slug collision
/// across providers resolves in the host's favour — a self-declaration passed
/// into the query as a *parameter* rather than baked into SQL.
const HOST_PROVIDER: &str = "claude";

/// What one hook fire produced. The process exit code is always 0; this is what
/// goes to stdout.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fired {
    /// The bytes to write to stdout (already newline-terminated, or empty).
    pub stdout: String,
}

/// `handlers.run` — handle one hook fire. Always exit code `0`.
///
/// Dispatches on *hook_id*: the four capture ids record a row (or no-op), the
/// three `staxtrace-inject-*` ids write a context-injection envelope, and
/// `staxtrace-pretool-recall` shells the `memory` CLI. An unknown id is a no-op.
/// Any error is swallowed — neither a recorder nor an injector may make Claude
/// Code stumble.
#[must_use]
pub fn run(hook_id: &str, payload: &Value, capture_content: bool, env: &HookEnv) -> Fired {
    let payload = match payload {
        Value::Object(_) => payload.clone(),
        // `payload if isinstance(payload, dict) else {}`.
        _ => Value::Object(Vec::new()),
    };

    // A settings.json written before the rename invokes
    // `stax-hooks run stackunderflow-stop`. Fold it here, once, so every table
    // lookup below sees the canonical spelling and an un-repaired install keeps
    // firing exactly as it did.
    let canonical = templates::canonical_hook_id(hook_id);
    let hook_id = canonical.as_str();

    if templates::INJECT_HOOK_IDS.contains(&hook_id) {
        return emit(inject::build_injection(hook_id, &payload, env));
    }
    if templates::RECALL_HOOK_IDS.contains(&hook_id) {
        return emit(crate::recall::build_recall(hook_id, &payload, env));
    }

    let Some((kind, sanitised)) = classify(hook_id, &payload, capture_content, env) else {
        return Fired::default(); // nothing worth recording
    };
    // The reference's blanket `except Exception` — a locked store, a missing
    // `projects` table, a read-only file: all swallowed.
    let _ = write_event(hook_id, kind, &sanitised, &payload, env);
    if kind == KIND_FAILURE {
        crate::proactive::note_failure(&payload, reason(&payload).as_deref(), env);
    }
    Fired::default()
}

/// `sys.stdout.write(output if output.endswith("\n") else output + "\n")`, and
/// nothing at all for an empty output.
fn emit(output: String) -> Fired {
    if output.is_empty() {
        return Fired::default();
    }
    let stdout = if output.ends_with('\n') {
        output
    } else {
        format!("{output}\n")
    };
    Fired { stdout }
}

// ── classification ──────────────────────────────────────────────────────────

/// `handlers._classify` — `(event_kind, payload_to_store)`, or `None` for
/// "don't record this one".
fn classify(
    hook_id: &str,
    payload: &Value,
    capture_content: bool,
    env: &HookEnv,
) -> Option<(&'static str, Value)> {
    let stored = |meta: Vec<(String, Value)>| {
        if capture_content {
            payload.clone()
        } else {
            drop_none(meta)
        }
    };

    let event = templates::EVENT_HOOK_IDS
        .iter()
        .find_map(|&(event, id)| (id == hook_id).then_some(event))?;
    match event {
        "PostToolUseFailure" => {
            // Older versions put this hook under `PostToolUse`, which Claude Code
            // runs after a tool that worked. And a command that the user stopped
            // did not fail.
            if payload.get("hook_event_name").and_then(Value::as_str) != Some(event)
                || payload.get("is_interrupt") == Some(&Value::Bool(true))
            {
                return None;
            }
            let error = payload.get("error").and_then(Value::as_str).unwrap_or("");
            let mut meta = vec![
                ("hook_event_name".into(), Value::Str(event.to_string())),
                ("tool_name".into(), cloned(payload, "tool_name")),
                (
                    "exit_code".into(),
                    failure::exit_code(error).map_or(Value::Null, Value::Int),
                ),
                ("cwd".into(), cloned(payload, "cwd")),
            ];
            if let Some(reason) = reason(payload) {
                let short = pystr::trim(&reason, TRUNCATE);
                meta.push(("error_summary".into(), Value::Str(short)));
            }
            Some((KIND_FAILURE, stored(meta)))
        }

        "UserPromptSubmit" => {
            let prompt = payload.get("prompt").and_then(Value::as_str)?;
            let matched = correction_match(prompt)?;
            let meta = vec![
                (
                    "hook_event_name".into(),
                    default_str(payload, "hook_event_name", "UserPromptSubmit"),
                ),
                ("matched_keyword".into(), Value::Str(matched)),
                (
                    "prompt_length".into(),
                    Value::Int(pystr::len_chars(prompt) as i64),
                ),
                ("cwd".into(), cloned(payload, "cwd")),
            ];
            Some((KIND_CORRECTION, stored(meta)))
        }

        "Stop" => {
            let meta = vec![
                (
                    "hook_event_name".into(),
                    default_str(payload, "hook_event_name", "Stop"),
                ),
                (
                    "stop_hook_active".into(),
                    cloned(payload, "stop_hook_active"),
                ),
                ("cwd".into(), cloned(payload, "cwd")),
                (
                    "session_totals".into(),
                    session_totals(payload.get("session_id"), env),
                ),
            ];
            Some((KIND_BOUNDARY, stored(meta)))
        }

        "PreCompact" => {
            let meta = vec![
                (
                    "hook_event_name".into(),
                    default_str(payload, "hook_event_name", "PreCompact"),
                ),
                ("trigger".into(), cloned(payload, "trigger")),
                ("cwd".into(), cloned(payload, "cwd")),
                (
                    "session_totals".into(),
                    session_totals(payload.get("session_id"), env),
                ),
            ];
            Some((KIND_SNAPSHOT, stored(meta)))
        }

        _ => None, // unknown hook id
    }
}

/// The line that says why a tool failed.
fn reason(payload: &Value) -> Option<String> {
    failure::reason(payload.get("error")?.as_str()?)
}

fn cloned(payload: &Value, key: &str) -> Value {
    payload.get(key).cloned().unwrap_or(Value::Null)
}

/// `payload.get(key, default)` where the default is a literal string.
fn default_str(payload: &Value, key: &str, fallback: &str) -> Value {
    payload
        .get(key)
        .cloned()
        .unwrap_or_else(|| Value::Str(fallback.to_string()))
}

/// `handlers._drop_none` — strip `None`-valued keys so the stored metadata stays
/// tidy. Note `session_totals` is a dict and always survives.
fn drop_none(entries: Vec<(String, Value)>) -> Value {
    Value::Object(
        entries
            .into_iter()
            .filter(|(_, value)| !matches!(value, Value::Null))
            .collect(),
    )
}

// ── correction heuristic ────────────────────────────────────────────────────

/// `handlers._CORRECTION_OPENERS` — bare lowercase tokens matched only at the
/// *start* of the prompt and only on a word boundary, so "no" fires on "no, …"
/// but not on "nobody" or "now". Order is the literal's: the first match wins.
const CORRECTION_OPENERS: [&str; 27] = [
    "no",
    "nope",
    "nah",
    "stop",
    "stop it",
    "undo",
    "revert",
    "rollback",
    "wait",
    "hold on",
    "hold up",
    "don't",
    "dont",
    "do not",
    "that's not",
    "thats not",
    "that is not",
    "that's wrong",
    "thats wrong",
    "not what i",
    "not quite",
    "go back",
    "back up",
    "scratch that",
    "cancel that",
    "never mind",
    "nevermind",
];

/// `handlers._CORRECTION_PHRASES` — unambiguous phrases matched anywhere.
///
/// The *pattern string itself* is what gets stored in `matched_keyword`
/// (`return pat.pattern`), so these literals are a wire contract, not an
/// implementation detail: change one and last month's rows stop grouping with
/// this month's.
const CORRECTION_PHRASES: [&str; 8] = [
    r"\bundo (that|the |what)",
    r"\brevert (that|the |what)",
    r"\broll ?back\b",
    r"\bthat'?s (not right|wrong|incorrect)\b",
    r"\bnot what i (wanted|asked|meant)\b",
    r"\bdon'?t (do|change|touch|edit|modify|add|remove|delete)\b",
    r"\bstop (doing|editing|changing|adding)\b",
    r"\bgo back to\b",
];

static CORRECTION_RES: std::sync::LazyLock<Vec<regex::Regex>> = std::sync::LazyLock::new(|| {
    CORRECTION_PHRASES
        .iter()
        .map(|pattern| {
            // `re.I` — the patterns are authored lowercase and matched
            // case-insensitively.
            regex::Regex::new(&format!("(?i){pattern}"))
                .expect("the correction patterns are literals and compile")
        })
        .collect()
});

/// `handlers._correction_match` — the keyword/phrase that flagged *prompt*.
#[must_use]
pub fn correction_match(prompt: &str) -> Option<String> {
    let text = prompt.trim();
    if text.is_empty() {
        return None;
    }
    let low = text.to_lowercase();
    for opener in &CORRECTION_OPENERS {
        if low == *opener {
            return Some((*opener).to_string());
        }
        if let Some(rest) = low.strip_prefix(opener) {
            // `nxt = low[len(opener):len(opener)+1]` — one CHARACTER, and the
            // boundary test is `nxt == "" or not nxt.isalnum()`.
            match rest.chars().next() {
                None => return Some((*opener).to_string()),
                Some(ch) if !ch.is_alphanumeric() => return Some((*opener).to_string()),
                Some(_) => {}
            }
        }
    }
    for (index, re) in CORRECTION_RES.iter().enumerate() {
        if re.is_match(text) {
            // `pat.pattern` — the raw pattern, WITHOUT the `(?i)` this port
            // prepends to carry `re.I`.
            return Some(CORRECTION_PHRASES[index].to_string());
        }
    }
    None
}

// ── session totals snapshot (boundary / pre-compact) ────────────────────────

/// `handlers._session_totals` — a cheap best-effort per-session rollup.
///
/// Reads the *real* store; the JSONL for this very session may not have landed
/// yet, in which case the counts are whatever is there so far. Any failure →
/// `{"available": False}`.
fn session_totals(session_id: Option<&Value>, env: &HookEnv) -> Value {
    let unavailable = || Value::Object(vec![("available".into(), Value::Bool(false))]);
    let Some(session_id) = session_id.and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return unavailable();
    };
    match session_totals_inner(session_id, env) {
        Ok(value) => value,
        Err(_) => unavailable(),
    }
}

/// What the store has about one session, with the work of its sub-agents.
const SESSION_TOTALS_SQL: &str = "
    SELECT message_count, input_tokens, output_tokens, cache_read, cache_create, cost_usd
      FROM session_mart
     WHERE session_id = ?";

fn session_totals_inner(session_id: &str, env: &HookEnv) -> anyhow::Result<Value> {
    // `db.connect` — read-WRITE, like the reference (DIV-201). The totals query
    // itself is a read, but the reference reaches it through the same
    // connect-and-WAL helper the writer uses.
    let conn = open_store(env)?;
    let totals = conn.query_row(SESSION_TOTALS_SQL, [session_id], |row| {
        Ok(vec![
            ("available".to_string(), Value::Bool(true)),
            ("message_count".to_string(), Value::Int(row.get(0)?)),
            ("input_tokens".to_string(), Value::Int(row.get(1)?)),
            ("output_tokens".to_string(), Value::Int(row.get(2)?)),
            ("cache_read_tokens".to_string(), Value::Int(row.get(3)?)),
            ("cache_create_tokens".to_string(), Value::Int(row.get(4)?)),
            ("cost_usd".to_string(), Value::Float(row.get(5)?)),
        ])
    })?;
    Ok(Value::Object(totals))
}

// ── write path ──────────────────────────────────────────────────────────────

/// How long a hook waits while another process writes. The agent waits with it.
const BUSY: std::time::Duration = std::time::Duration::from_secs(1);

/// The most a hook moves from the write-ahead log into the store, in bytes.
const TO_MOVE: u64 = 16 << 20;

/// `store.db.connect` — read-write, creating the file if missing, with the
/// standard PRAGMAs. See DIV-201: this is the reference's helper, ported.
fn open_store(env: &HookEnv) -> anyhow::Result<Connection> {
    if let Some(parent) = env.store_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(&env.store_path)?;
    conn.busy_timeout(BUSY)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    // SQLite has whoever writes next, or leaves last, move what was written into
    // the store. After a large read that is gigabytes.
    let log = std::fs::metadata(env.store_path.with_extension("db-wal"));
    if log.is_ok_and(|log| log.len() > TO_MOVE) {
        conn.pragma_update(None, "wal_autocheckpoint", 0)?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    }
    Ok(conn)
}

/// `handlers.ensure_captured_events_table` — the hook path's self-heal.
///
/// Never bumps `user_version`: the dashboard's `schema.apply` owns the versioned
/// `v010_captured_events.sql` migration, both create the identical shape, and
/// both use `IF NOT EXISTS`, so the two never collide.
///
/// # Errors
/// When the script cannot run (locked store, read-only file).
pub fn ensure_captured_events_table(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS captured_events (
            id              INTEGER PRIMARY KEY,
            ts              TEXT NOT NULL,
            project_id      INTEGER,
            session_id      TEXT,
            hook_id         TEXT NOT NULL,
            event_kind      TEXT NOT NULL,
            payload_json    TEXT NOT NULL,
            UNIQUE (ts, hook_id, session_id)
        );
        CREATE INDEX IF NOT EXISTS idx_captured_events_session ON captured_events(session_id);
        CREATE INDEX IF NOT EXISTS idx_captured_events_kind    ON captured_events(event_kind, ts);
        ",
    )
}

/// `handlers._write_event` — one `INSERT OR IGNORE` into the real store.
///
/// `project_id` is resolved best-effort from the payload's `cwd`; `session_id`
/// comes straight from the payload. The `UNIQUE (ts, hook_id, session_id)` index
/// makes a re-fire of the same hook a no-op.
fn write_event(
    hook_id: &str,
    event_kind: &str,
    stored_payload: &Value,
    payload: &Value,
    env: &HookEnv,
) -> anyhow::Result<()> {
    let ts = pytime::isoformat_utc(env.now_micros);
    let session_id = payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());

    let conn = open_store(env)?;
    ensure_captured_events_table(&conn)?;
    let project_id = resolve_project_id(&conn, payload.get("cwd"), HOST_PROVIDER, env);
    conn.execute(
        "INSERT OR IGNORE INTO captured_events \
         (ts, project_id, session_id, hook_id, event_kind, payload_json) \
         VALUES (?, ?, ?, ?, ?, ?)",
        rusqlite::params![
            ts,
            project_id,
            session_id,
            hook_id,
            event_kind,
            // `json.dumps(stored_payload, default=str)` — bare defaults, so
            // `", "` / `": "` and `ensure_ascii=True`. `default=str` cannot
            // fire here: every value came out of `json.loads`.
            pyjson::dumps_default(stored_payload),
        ],
    )?;
    Ok(())
}

/// `handlers._resolve_project_id` — a hook's `cwd` → `projects.id`, if the store
/// already knows it.
///
/// When several providers share the slug the row belonging to *prefer_provider*
/// — the host this hook fires under — wins; otherwise any provider with that
/// slug, oldest row for determinism. `None` when the project isn't in the store
/// yet, and `None` (quietly) when `projects` is somehow absent.
fn resolve_project_id(
    conn: &Connection,
    cwd: Option<&Value>,
    prefer_provider: &str,
    env: &HookEnv,
) -> Option<i64> {
    let slug = inject::slug_from_cwd(cwd, env)?;
    conn.query_row(
        "SELECT id FROM projects WHERE slug = ? ORDER BY (provider = ?) DESC, id LIMIT 1",
        rusqlite::params![slug, prefer_provider],
        |row| row.get::<_, i64>(0),
    )
    .ok()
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
                "stax-hook-dispatch-{tag}-{}-{nanos}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create hook scratch directory");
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
            store_path: PathBuf::from("/nonexistent/deep/store.db"),
            app_dir: PathBuf::from("/nonexistent/deep"),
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

    fn scratch_env(scratch: &Scratch, now_micros: i64) -> HookEnv {
        HookEnv {
            store_path: scratch.store(),
            app_dir: scratch.path.clone(),
            now_micros,
            ..env()
        }
    }

    fn obj(pairs: &[(&str, Value)]) -> Value {
        Value::Object(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), v.clone()))
                .collect(),
        )
    }

    #[test]
    fn a_stop_records_what_the_store_has_of_the_session() {
        let folder = std::env::temp_dir().join(format!("stax-stop-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let env = HookEnv {
            store_path: folder.join("store.db"),
            ..env()
        };
        let conn = Connection::open(&env.store_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_mart (session_id TEXT PRIMARY KEY, message_count INTEGER,
                 input_tokens INTEGER, output_tokens INTEGER, cache_read INTEGER,
                 cache_create INTEGER, cost_usd REAL);
             INSERT INTO session_mart VALUES ('mine', 2, 20, 3, 400, 50, 0.5);",
        )
        .unwrap();
        let totals = |id: &str| session_totals(Some(&Value::Str(id.into())), &env);
        let (mine, other) = (totals("mine"), totals("other"));
        drop(conn);
        std::fs::remove_dir_all(&folder).unwrap();

        assert_eq!(
            mine,
            obj(&[
                ("available", Value::Bool(true)),
                ("message_count", Value::Int(2)),
                ("input_tokens", Value::Int(20)),
                ("output_tokens", Value::Int(3)),
                ("cache_read_tokens", Value::Int(400)),
                ("cache_create_tokens", Value::Int(50)),
                ("cost_usd", Value::Float(0.5)),
            ])
        );
        assert_eq!(other, obj(&[("available", Value::Bool(false))]));
    }

    /// What Claude Code hands over when a shell command failed.
    fn failed(session: &str, command: &str, error: &str) -> Value {
        obj(&[
            ("session_id", Value::Str(session.into())),
            ("cwd", Value::Str("/home/u/proj".into())),
            ("hook_event_name", Value::Str("PostToolUseFailure".into())),
            ("tool_name", Value::Str("Bash".into())),
            (
                "tool_input",
                obj(&[("command", Value::Str(command.into()))]),
            ),
            ("error", Value::Str(error.into())),
            ("is_interrupt", Value::Bool(false)),
        ])
    }

    fn with(payload: &Value, key: &str, value: Value) -> Value {
        let Value::Object(mut entries) = payload.clone() else {
            panic!("object");
        };
        entries.retain(|(name, _)| name != key);
        entries.push((key.to_string(), value));
        Value::Object(entries)
    }

    #[test]
    fn a_failed_command_is_recorded_without_the_command() {
        let payload = failed("s", "make test", "Exit code 2\nmake: *** No rule\n");
        let (kind, stored) =
            classify("staxtrace-post-tool-use", &payload, false, &env()).expect("failure row");
        assert_eq!(kind, KIND_FAILURE);
        assert_eq!(
            pyjson::dumps_default(&stored),
            r#"{"hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "exit_code": 2, "cwd": "/home/u/proj", "error_summary": "make: *** No rule"}"#
        );
        let long = failed("s", "make test", &format!("Error: {}", "x".repeat(600)));
        let (_, stored) = classify("staxtrace-post-tool-use", &long, false, &env()).expect("row");
        let summary = stored.get("error_summary").and_then(Value::as_str);
        assert_eq!(summary.map(pystr::len_chars), Some(500));
        assert!(stored.get("exit_code").is_none(), "it had none");
    }

    #[test]
    fn what_did_not_fail_is_not_recorded() {
        let payload = failed("s", "make test", "Exit code 130");
        let recorded =
            |payload: &Value| classify("staxtrace-post-tool-use", payload, false, &env()).is_some();
        assert!(recorded(&payload));
        // The user stopped it.
        assert!(!recorded(&with(
            &payload,
            "is_interrupt",
            Value::Bool(true)
        )));
        // An entry from an older version runs after a tool that worked.
        let worked = Value::Str("PostToolUse".into());
        assert!(!recorded(&with(&payload, "hook_event_name", worked)));
        assert!(!recorded(&obj(&[])));
    }

    #[test]
    fn the_correction_heuristic_needs_a_word_boundary() {
        assert_eq!(
            correction_match("no, do it the other way").as_deref(),
            Some("no")
        );
        assert_eq!(correction_match("no").as_deref(), Some("no"));
        assert_eq!(correction_match("nobody knows"), None);
        assert_eq!(correction_match("now do the thing"), None);
        assert_eq!(correction_match("I have no idea how this works"), None);
        assert_eq!(correction_match("   "), None);
    }

    #[test]
    fn a_matched_phrase_stores_its_own_pattern() {
        // `matched_keyword` is the PATTERN string — a wire contract.
        assert_eq!(
            correction_match("please undo that change").as_deref(),
            Some(r"\bundo (that|the |what)")
        );
        assert_eq!(
            correction_match("could you ROLL BACK the migration").as_deref(),
            Some(r"\broll ?back\b")
        );
        // Not "that is not …" — that string starts with the `that is not`
        // OPENER, which wins before any phrase is tried.
        assert_eq!(
            correction_match("well, not what i wanted").as_deref(),
            Some(r"\bnot what i (wanted|asked|meant)\b")
        );
        // A contraction is not the phrase, on either side: `isn't` has no `not`.
        assert_eq!(correction_match("that isn't what i wanted at all"), None);
    }

    #[test]
    fn openers_win_over_phrases_and_the_first_opener_wins() {
        // "stop" precedes "stop it" in the tuple, and both match.
        assert_eq!(correction_match("stop it now").as_deref(), Some("stop"));
    }

    #[test]
    fn capture_content_stores_the_whole_payload_verbatim() {
        let payload = failed("s", "make test", "Exit code 3");
        let (_, stored) =
            classify("staxtrace-post-tool-use", &payload, true, &env()).expect("failure row");
        assert_eq!(
            pyjson::dumps_default(&stored),
            pyjson::dumps_default(&payload)
        );
    }

    #[test]
    fn prompt_length_counts_characters() {
        let payload = obj(&[("prompt", Value::Str("no ❤❤❤".into()))]);
        let (kind, stored) =
            classify("staxtrace-user-prompt", &payload, false, &env()).expect("correction");
        assert_eq!(kind, KIND_CORRECTION);
        assert_eq!(
            pyjson::dumps_default(&stored),
            r#"{"hook_event_name": "UserPromptSubmit", "matched_keyword": "no", "prompt_length": 6}"#
        );
    }

    #[test]
    fn a_boundary_row_carries_unavailable_totals_without_a_store() {
        let payload = obj(&[("session_id", Value::Str("s-1".into()))]);
        let (kind, stored) = classify("staxtrace-stop", &payload, false, &env()).expect("boundary");
        assert_eq!(kind, KIND_BOUNDARY);
        assert_eq!(
            pyjson::dumps_default(&stored),
            r#"{"hook_event_name": "Stop", "session_totals": {"available": false}}"#
        );
    }

    #[test]
    fn an_unknown_id_is_a_silent_noop() {
        assert_eq!(
            run("stackunderflow-nope", &Value::Object(vec![]), false, &env()),
            Fired::default()
        );
        // A non-object payload becomes `{}` rather than an error.
        assert_eq!(
            run(
                "stackunderflow-stop",
                &Value::Str("garbage".into()),
                false,
                &env()
            )
            .stdout,
            ""
        );

        let scratch = Scratch::new("unknown");
        let fresh = scratch_env(&scratch, 1_785_456_000_000_000);
        assert_eq!(
            run("not-an-installed-id", &Value::Object(vec![]), false, &fresh),
            Fired::default()
        );
        assert!(
            !fresh.store_path.exists(),
            "an unknown id must not create a fresh store"
        );
    }

    #[test]
    fn a_canonical_capture_write_failure_is_swallowed() {
        let scratch = Scratch::new("write-failure");
        let blocker = scratch.path.join("not-a-directory");
        fs::write(&blocker, "block").expect("create path blocker");
        let mut env = scratch_env(&scratch, 1_785_456_000_000_000);
        env.store_path = blocker.join("store.db");
        assert_eq!(
            run(
                "staxtrace-stop",
                &obj(&[("session_id", Value::Str("blocked".into()))]),
                false,
                &env,
            ),
            Fired::default()
        );
        assert_eq!(
            fs::read_to_string(blocker).expect("blocker survives"),
            "block"
        );
    }

    #[test]
    fn a_hook_leaves_a_large_log_to_whoever_wrote_it() {
        let scratch = Scratch::new("large-log");
        let env = scratch_env(&scratch, 1_785_456_000_000_000);
        let stop = obj(&[("session_id", Value::Str("s".into()))]);
        let _ = run("staxtrace-stop", &stop, false, &env);
        let log = scratch.path.join("store.db-wal");
        assert!(!log.exists(), "a small one is moved at once");

        // Another process has just written more than a hook should wait for.
        let other = Connection::open(&env.store_path).expect("the store");
        other
            .execute_batch(
                "PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE filler (body BLOB);
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 20)
                 INSERT INTO filler SELECT zeroblob(1 << 20) FROM n;",
            )
            .expect("a large write");
        other
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .expect("as after a crash");
        drop(other);
        let before = fs::metadata(&log).expect("the log").len();
        assert!(before > TO_MOVE);

        let later = scratch_env(&scratch, 1_785_456_001_000_000);
        let _ = run("staxtrace-stop", &stop, false, &later);
        assert!(fs::metadata(&log).expect("still there").len() >= before);
        let kept: i64 = Connection::open(&env.store_path)
            .and_then(|conn| {
                conn.query_row("SELECT COUNT(*) FROM captured_events", [], |row| row.get(0))
            })
            .expect("both events");
        assert_eq!(kept, 2);
    }

    #[test]
    fn a_fresh_home_self_heals_and_stores_canonical_stop_ids() {
        let scratch = Scratch::new("fresh-stop");
        let env = scratch_env(&scratch, 1_785_456_000_000_000);
        assert!(
            !env.store_path.exists(),
            "the proof must start without a store"
        );

        let canonical_payload = obj(&[
            ("session_id", Value::Str("canonical-session".into())),
            ("stop_hook_active", Value::Bool(true)),
            ("cwd", Value::Str("/workspace/project".into())),
        ]);
        assert_eq!(
            run("staxtrace-stop", &canonical_payload, false, &env),
            Fired::default()
        );

        let conn = Connection::open(&env.store_path).expect("open self-healed store");
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .expect("read schema version");
        assert_eq!(version, 0, "hook self-healing must not claim a migration");
        let table_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'table' AND name = 'captured_events'",
                [],
                |row| row.get(0),
            )
            .expect("capture table exists");
        assert_eq!(table_count, 1);
        let index_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' \
                 AND name IN ('idx_captured_events_session', 'idx_captured_events_kind')",
                [],
                |row| row.get(0),
            )
            .expect("capture indexes exist");
        assert_eq!(index_count, 2);
        let canonical: (String, Option<i64>, String, String, String, String) = conn
            .query_row(
                "SELECT ts, project_id, session_id, hook_id, event_kind, payload_json \
                 FROM captured_events",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .expect("canonical boundary row");
        assert_eq!(
            canonical,
            (
                "2026-07-31T00:00:00+00:00".into(),
                None,
                "canonical-session".into(),
                "staxtrace-stop".into(),
                KIND_BOUNDARY.into(),
                r#"{"hook_event_name": "Stop", "stop_hook_active": true, "cwd": "/workspace/project", "session_totals": {"available": false}}"#.into(),
            )
        );
        drop(conn);

        let legacy_payload = obj(&[("session_id", Value::Str("legacy-session".into()))]);
        assert_eq!(
            run("stackunderflow-stop", &legacy_payload, false, &env),
            Fired::default()
        );
        let conn = Connection::open(&env.store_path).expect("reopen self-healed store");
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM captured_events", [], |row| row.get(0))
            .expect("count boundary rows");
        assert_eq!(count, 2);
        let legacy: (String, String, String) = conn
            .query_row(
                "SELECT hook_id, event_kind, payload_json FROM captured_events \
                 WHERE session_id = 'legacy-session'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("legacy boundary row");
        assert_eq!(
            legacy,
            (
                "staxtrace-stop".into(),
                KIND_BOUNDARY.into(),
                r#"{"hook_event_name": "Stop", "session_totals": {"available": false}}"#.into(),
            )
        );
    }

    #[test]
    fn canonical_capture_dispatch_preserves_the_positive_and_negative_matrix() {
        let scratch = Scratch::new("capture-matrix");
        let env = scratch_env(&scratch, 1_785_456_000_000_000);

        let failed_tool = failed("tool-failed", "make test", "Exit code 7\nboom\nmore");
        let worked = Value::Str("PostToolUse".into());
        let successful_tool = with(&failed_tool, "hook_event_name", worked);
        for payload in [&successful_tool, &failed_tool] {
            let _ = run("staxtrace-post-tool-use", payload, false, &env);
        }
        let _ = run(
            "staxtrace-user-prompt",
            &obj(&[
                ("session_id", Value::Str("ordinary".into())),
                ("prompt", Value::Str("please keep going".into())),
            ]),
            false,
            &env,
        );
        let _ = run(
            "staxtrace-user-prompt",
            &obj(&[
                ("session_id", Value::Str("correction".into())),
                ("prompt", Value::Str("no, undo that".into())),
            ]),
            false,
            &env,
        );
        let _ = run(
            "staxtrace-stop",
            &obj(&[("session_id", Value::Str("stop".into()))]),
            false,
            &env,
        );
        let _ = run(
            "staxtrace-pre-compact",
            &obj(&[
                ("session_id", Value::Str("compact".into())),
                ("trigger", Value::Str("manual".into())),
            ]),
            false,
            &env,
        );

        let conn = Connection::open(&env.store_path).expect("open capture matrix");
        let rows = conn
            .prepare(
                "SELECT session_id, hook_id, event_kind, payload_json \
                 FROM captured_events ORDER BY id",
            )
            .expect("prepare capture matrix")
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .expect("query capture matrix")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("collect capture matrix");
        assert_eq!(rows.len(), 4, "the two negative cases must stay no-ops");
        assert_eq!(
            rows.iter()
                .map(|(session, hook, kind, _)| (session.as_str(), hook.as_str(), kind.as_str()))
                .collect::<Vec<_>>(),
            [
                ("tool-failed", "staxtrace-post-tool-use", KIND_FAILURE),
                ("correction", "staxtrace-user-prompt", KIND_CORRECTION),
                ("stop", "staxtrace-stop", KIND_BOUNDARY),
                ("compact", "staxtrace-pre-compact", KIND_SNAPSHOT),
            ]
        );
        assert!(rows[0].3.contains(r#""error_summary": "boom""#));
        assert_eq!(
            rows[3].3,
            r#"{"hook_event_name": "PreCompact", "trigger": "manual", "session_totals": {"available": false}}"#
        );
        drop(conn);

        let content_env = scratch_env(&scratch, 1_785_456_000_000_001);
        let full_payload = failed("content", "make test", "Exit code 9");
        let _ = run("staxtrace-post-tool-use", &full_payload, true, &content_env);
        let conn = Connection::open(&content_env.store_path).expect("open content row");
        let stored: String = conn
            .query_row(
                "SELECT payload_json FROM captured_events WHERE session_id = 'content'",
                [],
                |row| row.get(0),
            )
            .expect("content row");
        assert_eq!(stored, pyjson::dumps_default(&full_payload));
    }

    #[test]
    fn every_installed_id_belongs_to_exactly_one_dispatch_family() {
        use std::collections::BTreeSet;

        type EventTable = &'static [(&'static str, &'static str)];
        type FamilyIds = &'static [&'static str];
        let registries: [(EventTable, FamilyIds); 3] = [
            (
                templates::EVENT_HOOK_IDS.as_slice(),
                templates::HOOK_IDS.as_slice(),
            ),
            (
                templates::INJECT_EVENT_HOOK_IDS.as_slice(),
                templates::INJECT_HOOK_IDS.as_slice(),
            ),
            (
                templates::RECALL_EVENT_HOOK_IDS.as_slice(),
                templates::RECALL_HOOK_IDS.as_slice(),
            ),
        ];
        let mut installed = Vec::new();
        let mut unique = BTreeSet::new();

        for (event_table, family_ids) in &registries {
            let event_ids: Vec<&str> = event_table.iter().map(|(_, id)| *id).collect();
            assert_eq!(
                event_ids.as_slice(),
                *family_ids,
                "event-table order drifted from its dispatch family"
            );
            assert_eq!(
                event_ids.iter().copied().collect::<BTreeSet<_>>(),
                family_ids.iter().copied().collect::<BTreeSet<_>>(),
                "event-table membership drifted from its dispatch family"
            );
            for hook_id in event_ids {
                assert!(
                    unique.insert(hook_id),
                    "{hook_id} appears in more than one installed event registry"
                );
                installed.push(hook_id);
            }
        }

        assert_eq!(
            installed.as_slice(),
            templates::ALL_HOOK_IDS.as_slice(),
            "the global installed registry must exactly concatenate the family registries"
        );
        assert_eq!(
            unique,
            templates::ALL_HOOK_IDS
                .iter()
                .copied()
                .collect::<BTreeSet<_>>(),
            "the global installed registry set must exactly match the event registries"
        );

        for hook_id in installed {
            let bindings: Vec<&(&str, &str)> = registries
                .iter()
                .flat_map(|(event_table, _)| event_table.iter())
                .filter(|(_, id)| *id == hook_id)
                .collect();
            assert_eq!(bindings.len(), 1, "{hook_id} must have one family/event");
            let (event, _) = *bindings[0];
            assert!(
                registries
                    .iter()
                    .filter(|(_, family_ids)| family_ids.contains(&hook_id))
                    .count()
                    == 1,
                "{hook_id} must belong to exactly one dispatch family"
            );
            assert_eq!(
                templates::hook_id_event(hook_id),
                Some(event),
                "{hook_id} maps to a different installed event"
            );
        }
    }
}
