//! Which reminders are worth saying.
//!
//! Switched off, which is the default, [`recall`](crate::recall) warns about a
//! file each time it is about to change. With `proactive_enabled` its warnings
//! are counted ([`admit`]): at most `proactive_max_per_session` in a session,
//! none twice there, and none again within `proactive_cooldown_hours`. There is
//! one more kind then, [`failed_before`]: the very command the agent is about to
//! run failed the last time, in another session.
//!
//! What the user dismissed in the dashboard stays away in either case.
//!
//! All of it is one small JSON file next to the store, so a hook never waits for
//! the store. When the file cannot be read or locked, nothing is said.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use stax_core::queries::pyjson::Value;
use stax_core::queries::{pyjson, pytime};

use crate::env::{HookEnv, NON_STRING_TYPES};
use crate::pystr;
use crate::recall::Recall;

// ── filenames / knobs ───────────────────────────────────────────────────────

const STATE_FILENAME: &str = "proactive_state.json";
const LOCK_SUFFIX: &str = ".lock";

/// The command that is about to run failed the last time.
pub const TYPE_FAILED_COMMAND: &str = "failed-command";
/// The file that is about to change went wrong before.
pub const TYPE_FILE_RISK: &str = "file-risk";
/// Every kind of reminder, by the name `proactive_types` has for it.
pub const TYPES: [&str; 2] = [TYPE_FAILED_COMMAND, TYPE_FILE_RISK];

/// The reminder about commands had this name before, so it can be in a config.
const OLD_FAILED_COMMAND: &str = "command-cluster";

/// How long a failed command is remembered.
const FAILED_DAYS: i64 = 30;

const MAX_SESSIONS: usize = 256;
const MAX_COOLDOWNS: usize = 1024;
const MAX_FEEDBACK: usize = 1024;
const MAX_FAILED: usize = 512;

const LOCK_TIMEOUT_S: f64 = 1.0;
const LOCK_SPIN_S: f64 = 0.01;
const LOCK_STALE_S: f64 = 10.0;

/// The most characters of the line that says why a command failed.
const WHY_CHARS: usize = 200;

// ── mode ────────────────────────────────────────────────────────────────────

/// `off` (kill-switch) · `passthrough` (disabled, the default) · `governed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Kill-switch set: nothing is said before a tool runs.
    Off,
    /// The default: `recall` warns every time, and nothing is written.
    Passthrough,
    /// Switched on: reminders are counted, and failed commands remembered.
    Governed,
}

/// Whether `$STAXTRACE_PROACTIVE_DISABLED` switches everything off.
#[must_use]
pub fn kill_switch(raw: Option<&str>) -> bool {
    matches!(
        raw.unwrap_or("").trim().to_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// The current [`Mode`].
#[must_use]
pub fn mode(env: &HookEnv) -> Mode {
    Policy::from_settings(env).mode()
}

/// The settings for one decision.
#[derive(Debug, Clone, PartialEq)]
pub struct Policy {
    /// `proactive_enabled`.
    pub enabled: bool,
    /// The env kill-switch.
    pub kill_switch: bool,
    /// The kinds of `proactive_types`.
    pub types: Vec<String>,
    /// `proactive_max_per_session`.
    pub max_per_session: i64,
    /// `proactive_cooldown_hours`.
    pub cooldown_hours: f64,
}

impl Policy {
    /// The settings of this fire.
    #[must_use]
    pub fn from_settings(env: &HookEnv) -> Self {
        Self {
            enabled: env.proactive.enabled,
            kill_switch: kill_switch(env.proactive_disabled.as_deref()),
            types: parse_types(&env.proactive.types),
            max_per_session: env.proactive.max_per_session,
            cooldown_hours: env.proactive.cooldown_hours,
        }
    }

    /// See [`Mode`].
    #[must_use]
    pub fn mode(&self) -> Mode {
        if self.kill_switch {
            Mode::Off
        } else if self.enabled {
            Mode::Governed
        } else {
            Mode::Passthrough
        }
    }

    /// Whether reminders of this kind are said at all.
    fn has(&self, kind: &str) -> bool {
        self.mode() == Mode::Governed && self.types.iter().any(|known| known == kind)
    }
}

/// The kinds in a `proactive_types`. What is not one is left out.
#[must_use]
pub fn parse_types(raw: &str) -> Vec<String> {
    if raw == NON_STRING_TYPES {
        return TYPES.iter().map(|kind| (*kind).to_string()).collect();
    }
    let mut out: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let mut part = part.trim().to_lowercase();
        if part == OLD_FAILED_COMMAND {
            part = TYPE_FAILED_COMMAND.to_string();
        }
        if TYPES.contains(&part.as_str()) && !out.contains(&part) {
            out.push(part);
        }
    }
    out
}

// ── one reminder ────────────────────────────────────────────────────────────

/// A reminder that could be said, reduced to what the decision needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    /// One of [`TYPES`].
    pub kind: String,
    /// The path or command it is about.
    pub target_key: String,
    /// The Claude Code session, `""` when there is none.
    pub session_id: String,
    /// The two counts that say how bad it is.
    pub counts: (i64, i64),
    /// Whether there is anything to warn about.
    pub eligible: bool,
}

impl Signal {
    /// What makes it the same reminder: kind, target and roughly how bad it is.
    /// A file that got much worse is worth another word.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let (a, b) = self.counts;
        let raw = format!(
            "{}:{}:{}.{}",
            self.kind,
            self.target_key,
            coarse(a),
            coarse(b)
        );
        sha1_hex(raw.as_bytes())
    }
}

/// A [`Signal`] from its parts.
#[must_use]
pub fn make_signal(
    kind: &str,
    target_key: &str,
    session_id: Option<&str>,
    counts: (i64, i64),
    eligible: bool,
) -> Signal {
    Signal {
        kind: kind.to_string(),
        target_key: target_key.to_string(),
        session_id: session_id.unwrap_or("").to_string(),
        counts,
        eligible,
    }
}

/// 0, 1, 2-4, 5-9, 10-49 and 50 or more, as a number from 0 to 5.
#[must_use]
pub fn coarse(n: i64) -> i64 {
    match n {
        ..=0 => 0,
        1 => 1,
        2..=4 => 2,
        5..=9 => 3,
        10..=49 => 4,
        _ => 5,
    }
}

// ── whether to say it ───────────────────────────────────────────────────────

/// Whether to say it, by what was said before. Any doubt means no.
#[must_use]
pub fn should_surface(signal: &Signal, state: &Value, policy: &Policy, now_micros: i64) -> bool {
    if !policy.has(&signal.kind) || !signal.eligible {
        return false;
    }
    let fingerprint = signal.fingerprint();
    let sess = state
        .get("sessions")
        .and_then(|sessions| sessions.get(&signal.session_id));
    if let Some(Value::Array(fired)) = sess.and_then(|sess| sess.get("fired"))
        && fired
            .iter()
            .any(|item| item.as_str() == Some(fingerprint.as_str()))
    {
        return false; // said in this session
    }
    if let Some(until) = state
        .get("cooldowns")
        .and_then(|cooldowns| cooldowns.get(&fingerprint))
        .and_then(Value::as_str)
        .and_then(parse_iso_seconds)
        && until > seconds(now_micros)
    {
        return false; // said a short while ago
    }
    int_at(sess, "count", 0) < policy.max_per_session
}

/// [`should_surface`], and if so, a note that it was said.
///
/// `true` only when the note was written: with a lock that is held or a file that
/// cannot be read, a reminder could come again and again.
#[must_use]
pub fn admit(signal: &Signal, env: &HookEnv) -> bool {
    let policy = Policy::from_settings(env);
    if !policy.has(&signal.kind) || !signal.eligible {
        return false;
    }
    let Some(mut state) = State::open(&env.app_dir) else {
        return false;
    };
    if !should_surface(signal, &state.value, &policy, env.now_micros) {
        return false;
    }
    record_fire(&mut state.value, signal, &policy, env.now_micros);
    state.write(env.now_micros);
    true
}

/// [`admit`] for a warning about files, by the one with the most trouble.
#[must_use]
pub fn admit_file_risk(recalls: &[Recall], payload: &Value, env: &HookEnv) -> bool {
    let Some(primary) = recalls.first() else {
        return false;
    };
    let failed: i64 = recalls.iter().map(|recall| recall.failed).sum();
    let reverted: i64 = recalls.iter().map(|recall| recall.reverted).sum();
    let signal = make_signal(
        TYPE_FILE_RISK,
        &primary.path,
        session_id(payload),
        (failed, reverted),
        failed + reverted >= 1,
    );
    admit(&signal, env)
}

fn record_fire(state: &mut Value, signal: &Signal, policy: &Policy, now_micros: i64) {
    let fingerprint = signal.fingerprint();

    let sessions = ensure_object(state, "sessions");
    let sess = ensure_object(sessions, &signal.session_id);
    if !matches!(sess.get("fired"), Some(Value::Array(_))) {
        set(sess, "fired", Value::Array(Vec::new()));
    }
    if let Some(Value::Array(fired)) = get_mut(sess, "fired") {
        fired.push(Value::Str(fingerprint.clone()));
    }
    let count = int_at(Some(sess), "count", 0);
    set(sess, "count", Value::Int(count + 1));
    set(sess, "ts", Value::Str(pytime::isoformat_utc(now_micros)));

    if policy.cooldown_hours > 0.0 {
        let until = now_micros + (policy.cooldown_hours * 3_600.0 * 1_000_000.0).round() as i64;
        set(
            ensure_object(state, "cooldowns"),
            &fingerprint,
            Value::Str(pytime::isoformat_utc(until)),
        );
    }
}

// ── the command that failed the last time ───────────────────────────────────

/// Remember that this command failed, and why, for whoever is about to run it
/// next.
///
/// The command itself is not kept, only a hash of it.
pub fn note_failure(payload: &Value, why: Option<&str>, env: &HookEnv) {
    if !Policy::from_settings(env).has(TYPE_FAILED_COMMAND) {
        return;
    }
    let Some(key) = command_key(payload, env) else {
        return;
    };
    let Some(mut state) = State::open(&env.app_dir) else {
        return;
    };
    let mut note = vec![
        (
            "ts".to_string(),
            Value::Str(pytime::isoformat_utc(env.now_micros)),
        ),
        (
            "session".to_string(),
            Value::Str(session_id(payload).unwrap_or("").to_string()),
        ),
    ];
    if let Some(why) = why {
        note.push(("why".to_string(), Value::Str(pystr::trim(why, WHY_CHARS))));
    }
    set(
        ensure_object(&mut state.value, "failed"),
        &key,
        Value::Object(note),
    );
    state.write(env.now_micros);
}

/// The reminder that the very command about to run failed the last time, in
/// another session; `""` when it did not.
///
/// Looking a command up takes the note away: if it fails again there is a new
/// one, and if it works there is nothing left to warn about.
#[must_use]
pub fn failed_before(payload: &Value, env: &HookEnv) -> String {
    let policy = Policy::from_settings(env);
    if !policy.has(TYPE_FAILED_COMMAND) {
        return String::new();
    }
    let Some(key) = command_key(payload, env) else {
        return String::new();
    };
    // As good as every command: nothing to say, so nothing to lock or write.
    let noted = |state: &Value| state.get("failed").is_some_and(|f| f.get(&key).is_some());
    if !read_state(&state_path(&env.app_dir)).is_some_and(|state| noted(&state)) {
        return String::new();
    }
    let Some(mut state) = State::open(&env.app_dir) else {
        return String::new();
    };
    let Some(note) = take(ensure_object(&mut state.value, "failed"), &key) else {
        return String::new();
    };
    let session = session_id(payload).unwrap_or("");
    let elsewhere = note.get("session").and_then(Value::as_str) != Some(session);
    let signal = make_signal(
        TYPE_FAILED_COMMAND,
        &key,
        Some(session),
        (1, 0),
        elsewhere && is_recent(&note, env.now_micros),
    );
    let say = should_surface(&signal, &state.value, &policy, env.now_micros);
    if say {
        record_fire(&mut state.value, &signal, &policy, env.now_micros);
    }
    state.write(env.now_micros);
    if say {
        render_failed(&note)
    } else {
        String::new()
    }
}

fn render_failed(note: &Value) -> String {
    let day = note.get("ts").and_then(Value::as_str).unwrap_or("");
    let mut text = format!(
        "[staxtrace memory] This command failed when it was last run, in another session on {}",
        pystr::head(day, 10)
    );
    match note.get("why").and_then(Value::as_str) {
        Some(why) => text.push_str(&format!(": {why}")),
        None => text.push('.'),
    }
    text
}

/// The project and the command line, as one hash. Spaces and line ends do not
/// make another command.
fn command_key(payload: &Value, env: &HookEnv) -> Option<String> {
    if payload.get("tool_name").and_then(Value::as_str) != Some("Bash") {
        return None;
    }
    let command = payload.get("tool_input")?.get("command")?.as_str()?;
    let words: Vec<&str> = command.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    let project = match &env.project_dir {
        Some(dir) => dir.to_string_lossy().into_owned(),
        None => payload.get("cwd")?.as_str()?.to_string(),
    };
    let raw = format!("{}\n{}", project.trim_end_matches('/'), words.join(" "));
    Some(sha1_hex(raw.as_bytes()))
}

fn is_recent(note: &Value, now_micros: i64) -> bool {
    note.get("ts")
        .and_then(Value::as_str)
        .and_then(parse_iso_seconds)
        .is_some_and(|at| seconds(now_micros) - at <= (FAILED_DAYS * 86_400) as f64)
}

// ── what the user dismissed ─────────────────────────────────────────────────

/// What the user wants to hear no more of.
pub struct Dismissed(Value);

impl Dismissed {
    /// Read it from the state file in `app_dir`.
    #[must_use]
    pub fn read(app_dir: &Path) -> Self {
        Self(read_state(&state_path(app_dir)).unwrap_or(Value::Null))
    }

    /// Whether everything of this kind is dismissed or, with a target, this one.
    #[must_use]
    pub fn covers(&self, kind: &str, target: Option<&str>) -> bool {
        let has = |key: &str| {
            let entry = self.0.get("feedback").and_then(|all| all.get(key));
            int_at(entry, "dismissed", 0) > 0
        };
        has(kind) || target.is_some_and(|target| has(&dismissal(kind, Some(target))))
    }
}

/// Say no more about this target or, with `None`, nothing of this kind. Returns
/// the key it is kept under.
pub fn dismiss(app_dir: &Path, kind: &str, target: Option<&str>, now_micros: i64) -> String {
    let key = dismissal(kind, target);
    // A file that cannot be read has nothing in it that is worth keeping.
    if let Some(mut state) = State::open_or_new(app_dir) {
        let entry = ensure_object(ensure_object(&mut state.value, "feedback"), &key);
        let times = int_at(Some(entry), "dismissed", 0);
        set(entry, "dismissed", Value::Int(times + 1));
        state.write(now_micros);
    }
    key
}

/// Forget all that was dismissed.
pub fn restore(app_dir: &Path, now_micros: i64) {
    if let Some(mut state) = State::open_or_new(app_dir) {
        set(&mut state.value, "feedback", Value::Object(Vec::new()));
        state.write(now_micros);
    }
}

fn dismissal(kind: &str, target: Option<&str>) -> String {
    match target {
        Some(target) => sha1_hex(format!("{kind}:{target}").as_bytes()),
        None => kind.to_string(),
    }
}

// ── the state file ──────────────────────────────────────────────────────────

/// The state file, held so that no other process changes it.
struct State {
    path: PathBuf,
    value: Value,
    _lock: FileLock,
}

impl State {
    /// `None` when another process holds it or it cannot be read.
    fn open(app_dir: &Path) -> Option<Self> {
        let path = state_path(app_dir);
        let lock = FileLock::acquire(&path)?;
        Some(Self {
            value: read_state(&path)?,
            path,
            _lock: lock,
        })
    }

    /// The same, but one that cannot be read is started again.
    fn open_or_new(app_dir: &Path) -> Option<Self> {
        let path = state_path(app_dir);
        let lock = FileLock::acquire(&path)?;
        Some(Self {
            value: read_state(&path).unwrap_or_else(|| Value::Object(Vec::new())),
            path,
            _lock: lock,
        })
    }

    /// Write it back, without what is too old. At best: nothing depends on it.
    fn write(&mut self, now_micros: i64) {
        prune_state(&mut self.value, now_micros);
        write_json(&self.path, &self.value);
    }
}

fn prune_state(state: &mut Value, now_micros: i64) {
    let text = |value: &Value, key: &str| -> String {
        let found = value.get(key).and_then(Value::as_str);
        found.unwrap_or("").to_string()
    };
    if let Some(Value::Object(sessions)) = get_mut(state, "sessions") {
        keep_most(sessions, MAX_SESSIONS, |value| text(value, "ts"));
    }
    if let Some(Value::Object(cooldowns)) = get_mut(state, "cooldowns") {
        cooldowns.retain(|(_, until)| {
            let until = until.as_str().and_then(parse_iso_seconds);
            until.is_some_and(|until| until > seconds(now_micros))
        });
        keep_most(cooldowns, MAX_COOLDOWNS, |value| {
            value.as_str().unwrap_or("").to_string()
        });
    }
    if let Some(Value::Object(feedback)) = get_mut(state, "feedback") {
        feedback.retain(|(_, entry)| int_at(Some(entry), "dismissed", 0) > 0);
        keep_most(feedback, MAX_FEEDBACK, |value| {
            int_at(Some(value), "dismissed", 0)
        });
    }
    if let Some(Value::Object(failed)) = get_mut(state, "failed") {
        failed.retain(|(_, note)| is_recent(note, now_micros));
        keep_most(failed, MAX_FAILED, |value| text(value, "ts"));
    }
}

/// Keep the `most` entries with the highest rank.
fn keep_most<K: Ord>(entries: &mut Vec<(String, Value)>, most: usize, rank: impl Fn(&Value) -> K) {
    if entries.len() > most {
        entries.sort_by_key(|(_, value)| std::cmp::Reverse(rank(value)));
        entries.truncate(most);
    }
}

fn state_path(app_dir: &Path) -> PathBuf {
    app_dir.join(STATE_FILENAME)
}

/// What is in the file: nothing yet when there is none, `None` when it cannot be
/// read.
fn read_state(path: &Path) -> Option<Value> {
    if !path.exists() {
        return Some(Value::Object(Vec::new()));
    }
    let raw = std::fs::read_to_string(path).ok()?;
    match pyjson::loads(&raw) {
        Some(value @ Value::Object(_)) => Some(value),
        _ => None,
    }
}

/// Write to a file next to it and swap the two.
fn write_json(path: &Path, data: &Value) {
    let temp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    if std::fs::write(&temp, pyjson::dumps_default(data)).is_ok() {
        let _ = std::fs::rename(&temp, path);
    }
}

/// A lock file next to the state file. One that is older than ten seconds was
/// left by a hook that crashed, and is taken over.
struct FileLock {
    path: PathBuf,
}

impl FileLock {
    fn acquire(target: &Path) -> Option<Self> {
        let lock_path = PathBuf::from(format!("{}{LOCK_SUFFIX}", target.display()));
        std::fs::create_dir_all(lock_path.parent()?).ok()?;
        let deadline = Instant::now() + Duration::from_secs_f64(LOCK_TIMEOUT_S);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(_) => return Some(Self { path: lock_path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = std::fs::metadata(&lock_path)
                        && let Ok(modified) = meta.modified()
                        && modified
                            .elapsed()
                            .is_ok_and(|age| age.as_secs_f64() > LOCK_STALE_S)
                    {
                        let _ = std::fs::remove_file(&lock_path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return None;
                    }
                    std::thread::sleep(Duration::from_secs_f64(LOCK_SPIN_S));
                }
                Err(_) => return None,
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ── small utils ─────────────────────────────────────────────────────────────

fn session_id(payload: &Value) -> Option<&str> {
    payload
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
}

fn seconds(micros: i64) -> f64 {
    micros as f64 / 1_000_000.0
}

fn parse_iso_seconds(value: &str) -> Option<f64> {
    if value.is_empty() {
        return None;
    }
    pytime::parse_iso(&value.replace('Z', "+00:00"))
}

fn int_at(blob: Option<&Value>, key: &str, default: i64) -> i64 {
    match blob.and_then(|blob| blob.get(key)) {
        Some(Value::Int(number)) => *number,
        Some(Value::Float(number)) => *number as i64,
        _ => default,
    }
}

// `pyjson::Value::Object` is a list of pairs, so these stand in for a map's.

fn get_mut<'a>(blob: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    match blob {
        Value::Object(entries) => entries
            .iter_mut()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value),
        _ => None,
    }
}

fn set(blob: &mut Value, key: &str, value: Value) {
    if let Value::Object(entries) = blob {
        match entries.iter_mut().find(|(name, _)| name == key) {
            Some((_, slot)) => *slot = value,
            None => entries.push((key.to_string(), value)),
        }
    }
}

fn take(blob: &mut Value, key: &str) -> Option<Value> {
    let Value::Object(entries) = blob else {
        return None;
    };
    let at = entries.iter().position(|(name, _)| name == key)?;
    Some(entries.remove(at).1)
}

/// The object under `key`, made or replaced when there is none.
fn ensure_object<'a>(blob: &'a mut Value, key: &str) -> &'a mut Value {
    if !matches!(get_mut(blob, key), Some(Value::Object(_))) {
        set(blob, key, Value::Object(Vec::new()));
    }
    get_mut(blob, key).expect("just set")
}

// ── SHA-1 ───────────────────────────────────────────────────────────────────

/// SHA-1 in hex. For keys only, never for security.
#[must_use]
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..80 {
            w[index] = (w[index - 3] ^ w[index - 8] ^ w[index - 14] ^ w[index - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (index, word) in w.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::ProactiveSettings;

    const DAY: i64 = 86_400_000_000;

    fn env_at(dir: &Path, enabled: bool) -> HookEnv {
        HookEnv {
            store_path: dir.join("store.db"),
            app_dir: dir.to_path_buf(),
            weights: (0.5, 0.2, 0.3),
            now_micros: 1_785_456_000_000_000,
            cwd: PathBuf::from("/home/u/proj"),
            project_dir: None,
            config: None,
            proactive_disabled: None,
            recall_timeout: None,
            memory_bin: "stax".into(),
            proactive: ProactiveSettings {
                enabled,
                ..ProactiveSettings::default()
            },
        }
    }

    fn later(env: &HookEnv, micros: i64) -> HookEnv {
        HookEnv {
            now_micros: env.now_micros + micros,
            ..env.clone()
        }
    }

    /// The payload of a shell command in a session.
    fn bash(session: &str, command: &str) -> Value {
        let text = |text: &str| Value::Str(text.to_string());
        Value::Object(vec![
            ("session_id".into(), text(session)),
            ("cwd".into(), text("/home/u/proj")),
            ("tool_name".into(), text("Bash")),
            (
                "tool_input".into(),
                Value::Object(vec![("command".into(), text(command))]),
            ),
        ])
    }

    #[test]
    fn sha1_of_known_texts() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        // 56 bytes: the padding needs a second block.
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn a_reminder_is_a_new_one_when_things_got_much_worse() {
        let with = |counts| make_signal(TYPE_FILE_RISK, "/a/b.py", Some("s"), counts, true);
        assert_eq!(with((3, 3)).fingerprint(), with((4, 3)).fingerprint());
        assert_ne!(with((3, 3)).fingerprint(), with((12, 3)).fingerprint());
        assert_eq!([-7, 0, 1, 4, 9, 49, 50].map(coarse), [0, 0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn the_kinds_are_read_leniently() {
        assert_eq!(parse_types(&ProactiveSettings::default().types), TYPES);
        assert_eq!(parse_types(NON_STRING_TYPES), TYPES);
        assert_eq!(
            parse_types("file-risk, nonsense , FILE-RISK"),
            [TYPE_FILE_RISK]
        );
        assert_eq!(parse_types("command-cluster"), [TYPE_FAILED_COMMAND]);
        assert!(parse_types("").is_empty());
    }

    #[test]
    fn switched_off_nothing_is_written() {
        let dir = tempdir();
        let env = env_at(&dir, false);
        assert_eq!(mode(&env), Mode::Passthrough);
        let signal = make_signal(TYPE_FILE_RISK, "/a/b.py", Some("s"), (1, 0), true);
        assert!(!admit(&signal, &env));
        note_failure(&bash("one", "make test"), Some("boom"), &env);
        assert_eq!(failed_before(&bash("two", "make test"), &env), "");
        assert!(!dir.join(STATE_FILENAME).exists());
    }

    #[test]
    fn the_kill_switch_wins_over_the_setting() {
        let dir = tempdir();
        let mut env = env_at(&dir, true);
        assert_eq!(mode(&env), Mode::Governed);
        for (raw, mode_now) in [("1", Mode::Off), (" ON ", Mode::Off), ("0", Mode::Governed)] {
            env.proactive_disabled = Some(raw.into());
            assert_eq!(mode(&env), mode_now);
        }
    }

    #[test]
    fn nothing_is_said_twice() {
        let dir = tempdir();
        let env = env_at(&dir, true);
        let of = |session| make_signal(TYPE_FILE_RISK, "/a/b.py", Some(session), (2, 0), true);
        assert!(admit(&of("one"), &env));
        assert!(!admit(&of("one"), &env), "in one session");
        assert!(!admit(&of("two"), &env), "within a day");
        assert!(!admit(&of("one"), &later(&env, 2 * DAY)));
        assert!(admit(&of("two"), &later(&env, 2 * DAY)));
        let none = make_signal(TYPE_FILE_RISK, "/a/c.py", Some("two"), (0, 0), false);
        assert!(!admit(&none, &env), "nothing to warn about");
    }

    #[test]
    fn a_session_hears_at_most_three() {
        let dir = tempdir();
        let env = env_at(&dir, true);
        let of = |n: i64| make_signal(TYPE_FILE_RISK, &format!("/a/{n}"), Some("s"), (1, 0), true);
        assert_eq!(
            [0, 1, 2, 3].map(|n| admit(&of(n), &env)),
            [true, true, true, false]
        );
        note_failure(&bash("other", "make test"), Some("boom"), &env);
        assert_eq!(failed_before(&bash("s", "make test"), &env), "");
    }

    #[test]
    fn a_state_file_that_cannot_be_read_means_silence() {
        let dir = tempdir();
        let env = env_at(&dir, true);
        std::fs::write(dir.join(STATE_FILENAME), "{not json").expect("write");
        let signal = make_signal(TYPE_FILE_RISK, "/a/b.py", Some("s"), (1, 0), true);
        assert!(!admit(&signal, &env));
        note_failure(&bash("one", "make test"), Some("boom"), &env);
        assert_eq!(failed_before(&bash("two", "make test"), &env), "");
        // The user's own click starts it again.
        dismiss(&dir, TYPE_FILE_RISK, None, env.now_micros);
        assert!(Dismissed::read(&dir).covers(TYPE_FILE_RISK, None));
    }

    #[test]
    fn a_command_that_failed_in_another_session() {
        let dir = tempdir();
        let env = env_at(&dir, true);
        note_failure(&bash("one", "make  test"), Some("error: no rule"), &env);
        let raw = std::fs::read_to_string(dir.join(STATE_FILENAME)).expect("state");
        assert!(!raw.contains("make"), "the command is not kept: {raw}");

        assert_eq!(failed_before(&bash("two", "make lint"), &env), "");
        let mut edit = bash("two", "make test");
        set(&mut edit, "tool_name", Value::Str("Edit".into()));
        assert_eq!(failed_before(&edit, &env), "");
        assert_eq!(
            failed_before(&bash("two", "make test\n"), &later(&env, DAY)),
            "[staxtrace memory] This command failed when it was last run, \
             in another session on 2026-07-31: error: no rule"
        );
        // It ran and no failure followed, so it works now.
        assert_eq!(
            failed_before(&bash("three", "make test"), &later(&env, 3 * DAY)),
            ""
        );
    }

    #[test]
    fn a_session_is_not_told_of_its_own_failure() {
        let dir = tempdir();
        let env = env_at(&dir, true);
        note_failure(&bash("one", "make test"), None, &env);
        assert_eq!(failed_before(&bash("one", "make test"), &env), "");
        // It worked at the second try, which another session need not hear about.
        assert_eq!(failed_before(&bash("two", "make test"), &env), "");
        // It did not.
        note_failure(&bash("one", "make test"), None, &env);
        assert_eq!(
            failed_before(&bash("two", "make test"), &env),
            "[staxtrace memory] This command failed when it was last run, \
             in another session on 2026-07-31."
        );
    }

    #[test]
    fn a_failure_is_forgotten_after_a_month_and_known_per_project() {
        let dir = tempdir();
        let env = env_at(&dir, true);
        let in_project = |env: &HookEnv, dir: &str| HookEnv {
            project_dir: Some(PathBuf::from(dir)),
            ..env.clone()
        };
        let here = in_project(&env, "/home/u/proj");
        note_failure(&bash("one", "make test"), None, &here);
        let there = in_project(&env, "/home/u/other");
        assert_eq!(failed_before(&bash("two", "make test"), &there), "");
        assert_eq!(
            failed_before(&bash("two", "make test"), &later(&here, 31 * DAY)),
            ""
        );
        note_failure(&bash("one", "make test"), None, &here);
        assert_ne!(
            failed_before(&bash("two", "make test"), &later(&here, 29 * DAY)),
            ""
        );
    }

    #[test]
    fn what_is_dismissed_stays_away_until_it_is_brought_back() {
        let dir = tempdir();
        let now = 1_785_456_000_000_000;
        let covers = |target| Dismissed::read(&dir).covers(TYPE_FILE_RISK, target);
        assert!(!covers(Some("/a/b.py")));
        let key = dismiss(&dir, TYPE_FILE_RISK, Some("/a/b.py"), now);
        assert_eq!(key, sha1_hex(b"file-risk:/a/b.py"));
        assert!(covers(Some("/a/b.py")));
        assert!(!covers(Some("/a/c.py")) && !covers(None));
        assert_eq!(dismiss(&dir, TYPE_FILE_RISK, None, now), TYPE_FILE_RISK);
        assert!(covers(Some("/a/c.py")) && covers(None));
        assert!(!Dismissed::read(&dir).covers(TYPE_FAILED_COMMAND, None));
        restore(&dir, now);
        assert!(!covers(Some("/a/b.py")) && !covers(None));
    }

    #[test]
    fn the_state_file_stays_small() {
        let many = |n: usize, value: &dyn Fn(usize) -> Value| {
            Value::Object((0..n).map(|i| (format!("k{i}"), value(i))).collect())
        };
        let now = 1_785_456_000_000_000;
        let at = |i: usize| Value::Str(pytime::isoformat_utc(now + i as i64 * 1_000_000));
        let dated = |i: usize| Value::Object(vec![("ts".into(), at(i))]);
        let times = |i: usize| Value::Object(vec![("dismissed".into(), Value::Int(i as i64))]);
        let mut state = Value::Object(vec![
            ("sessions".into(), many(300, &dated)),
            ("cooldowns".into(), many(1100, &at)),
            ("feedback".into(), many(1100, &times)),
            ("failed".into(), many(600, &dated)),
        ]);
        prune_state(&mut state, now);
        let left = |key: &str| match state.get(key) {
            Some(Value::Object(entries)) => (entries.len(), entries[0].0.clone()),
            _ => panic!("{key}"),
        };
        assert_eq!(left("sessions"), (256, "k299".into()));
        assert_eq!(left("cooldowns"), (1024, "k1099".into()));
        assert_eq!(left("feedback"), (1024, "k1099".into()));
        assert_eq!(left("failed"), (512, "k599".into()));
    }

    /// An empty folder for one test.
    fn tempdir() -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "stax-hooks-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("scratch dir");
        base
    }
}
