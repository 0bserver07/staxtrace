//! Everything a hook fire reads from the machine, resolved once and injected.
//!
//! Finding 5 of the campaign ledger is law here: `std::env::set_var` is `unsafe`
//! in Rust 2024 and this workspace forbids `unsafe`, so the only testable shape
//! is a pure function over an explicit environment. It buys something else too —
//! the hook path's *entire* contact with ambient state is this one struct, which
//! is what makes "does a hook write anything?" an answerable question rather
//! than a grep.
//!
//! Resolution mirrors the reference exactly:
//!
//! | field | Python |
//! |---|---|
//! | `store_path` | `deps.store_path` = `settings.app_dir()/store.db` |
//! | `app_dir` | `proactive._app_dir()` = `deps.store_path.parent` |
//! | `weights` | `Settings().discovery_rank_weights`, env → file → `0.5,0.2,0.3` |
//! | `now_micros` | `datetime.now(UTC)` |
//! | `cwd` | `os.getcwd()`, for `os.path.abspath` |
//! | `project_dir` | `$CLAUDE_PROJECT_DIR` |
//! | `proactive_enabled` | `deps.config["proactive_enabled"]` |
//! | `kill_switch` | `$STAXTRACE_PROACTIVE_DISABLED` |
//! | `recall_timeout` | `$STAXTRACE_RECALL_TIMEOUT` |

use std::path::PathBuf;

use stax_core::queries::pyjson;
use stax_core::queries::{paths, pytime, rank};
use stax_core::settings;

/// The resolved environment for one hook fire.
#[derive(Debug, Clone)]
pub struct HookEnv {
    /// `deps.store_path`.
    pub store_path: PathBuf,
    /// `settings.app_dir()` — where `proactive_state.json` lives.
    pub app_dir: PathBuf,
    /// `Settings().discovery_rank_weights`, parsed.
    pub weights: (f64, f64, f64),
    /// `datetime.now(UTC)` in microseconds since the epoch.
    pub now_micros: i64,
    /// `os.getcwd()` — `os.path.abspath` resolves relative paths against it.
    pub cwd: PathBuf,
    /// `$CLAUDE_PROJECT_DIR`, the folder the session started in. The `cwd` of a
    /// payload follows every `cd` of the agent.
    pub project_dir: Option<PathBuf>,
    /// `config.json`, or `None` when absent/corrupt (`settings._load`).
    pub config: Option<pyjson::Value>,
    /// `$STAXTRACE_PROACTIVE_DISABLED`, raw.
    pub proactive_disabled: Option<String>,
    /// `$STAXTRACE_RECALL_TIMEOUT`, raw.
    pub recall_timeout: Option<String>,
    /// The `memory` CLI the recall hook shells. Bare `stackunderflow` in the
    /// reference — the bare name IS the portability contract (`recall.py:275`).
    pub memory_bin: String,
    /// `Settings().proactive_*`, resolved env → file → default.
    ///
    /// Resolved eagerly because `Policy.from_settings()` in the reference reads
    /// all of them in one go, and a hook that reads a setting twice can observe two
    /// different values if the file changes underneath it.
    pub proactive: ProactiveSettings,
}

/// The four `proactive_*` settings.
#[derive(Debug, Clone, PartialEq)]
pub struct ProactiveSettings {
    /// `proactive_enabled` — OPT-IN, false by default.
    pub enabled: bool,
    /// `proactive_types` — the kinds of reminders, with commas between them.
    pub types: String,
    /// `proactive_max_per_session`.
    pub max_per_session: i64,
    /// `proactive_cooldown_hours`.
    pub cooldown_hours: f64,
}

impl Default for ProactiveSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            types: "failed-command,file-risk".to_string(),
            max_per_session: 3,
            cooldown_hours: 24.0,
        }
    }
}

impl HookEnv {
    /// Resolve from the real process environment.
    #[must_use]
    pub fn from_process() -> Self {
        let app_dir = settings::app_dir();
        let config = read_config(&app_dir);
        let weights = resolve_weights(
            stax_core::settings::env_var("DISCOVERY_RANK_WEIGHTS")
                .ok_or(())
                .ok()
                .as_deref(),
            config.as_ref(),
        );
        let proactive = resolve_proactive(&stax_core::settings::env_named, config.as_ref());
        Self {
            store_path: app_dir.join("store.db"),
            weights,
            app_dir,
            now_micros: pytime::now_micros(),
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            project_dir: std::env::var_os("CLAUDE_PROJECT_DIR")
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
            config,
            proactive_disabled: stax_core::settings::env_var("PROACTIVE_DISABLED")
                .ok_or(())
                .ok(),
            recall_timeout: stax_core::settings::env_var("RECALL_TIMEOUT")
                .ok_or(())
                .ok(),
            // Post-split: the memory CLI is the native binary. The reference
            // spawned `stackunderflow` (recall.rs's header records why, and
            // named this field the seam for deciding otherwise) — since
            // f6ac5f6 that bare name resolves to nothing a Rust-only machine
            // has, so every recall spawn failed silently.
            memory_bin: "stax".to_string(),
            proactive,
        }
    }

    /// `discovery`'s clock term — `now_micros` as epoch seconds.
    #[must_use]
    pub fn now_epoch(&self) -> f64 {
        self.now_micros as f64 / 1_000_000.0
    }

    /// A `rank::Budget` for one of `inject`'s per-event token budgets.
    #[must_use]
    pub fn budget(&self, tokens: i64) -> rank::Budget {
        rank::Budget::at(tokens, self.weights, self.now_epoch())
    }
}

/// `settings._load()` — `config.json`, or nothing when absent or corrupt.
fn read_config(app_dir: &std::path::Path) -> Option<pyjson::Value> {
    let raw = std::fs::read_to_string(app_dir.join("config.json")).ok()?;
    pyjson::loads(&raw)
}

/// `Settings()`'s `_Opt.__get__` for the `proactive_*` settings — env, then the
/// config file, then the built-in default.
///
/// `getenv` is injected rather than read here so the resolution is testable
/// without `std::env::set_var`, which Rust 2024 makes `unsafe` (finding 5).
///
/// The env leg casts by the *default's* type, exactly as `_Opt._cast` does: a
/// `bool` default accepts `1/true/yes/on` (lowercased) and treats every other
/// string as false; an `int` default falls back to the default on a
/// non-integer. The file leg returns the stored value untouched — so a
/// `proactive_max_per_session` of `"7"` in `config.json` reaches the consumer as
/// a *string*, which `_as_int` then parses. That chain is preserved.
#[must_use]
pub fn resolve_proactive(
    getenv: &dyn Fn(&str) -> Option<String>,
    config: Option<&pyjson::Value>,
) -> ProactiveSettings {
    let defaults = ProactiveSettings::default();
    let file = |key: &str| config.and_then(|config| config.get(key));

    let enabled = match getenv("STAXTRACE_PROACTIVE_ENABLED") {
        Some(raw) => matches!(raw.to_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        None => file("proactive_enabled").map_or(defaults.enabled, pyjson::Value::is_truthy),
    };
    let types = match getenv("STAXTRACE_PROACTIVE_TYPES") {
        Some(raw) => raw,
        None => match file("proactive_types") {
            Some(pyjson::Value::Str(value)) => value.clone(),
            // A non-string in the file is returned as-is by `_Opt.__get__` and
            // then rejected by `_parse_types`'s `isinstance(raw, str)` check,
            // which yields the FULL known set — not the default string. The
            // sentinel below reproduces that, because a `types` field of type
            // `String` cannot carry "a non-string was stored".
            Some(_) => NON_STRING_TYPES.to_string(),
            None => defaults.types.clone(),
        },
    };
    ProactiveSettings {
        enabled,
        types,
        max_per_session: cast_int(
            getenv("STAXTRACE_PROACTIVE_MAX_PER_SESSION").as_deref(),
            file("proactive_max_per_session"),
            defaults.max_per_session,
        ),
        cooldown_hours: cast_int(
            getenv("STAXTRACE_PROACTIVE_COOLDOWN_HOURS").as_deref(),
            file("proactive_cooldown_hours"),
            24,
        ) as f64,
    }
}

/// The one value `proactive_types` can hold that is not a comma list: the
/// marker for "the config file stored a non-string", which `_parse_types` turns
/// into the full known-type set.
pub const NON_STRING_TYPES: &str = "\u{0}non-string";

/// `_Opt._cast` for an `int` default, followed by the consumer's `_as_int`.
fn cast_int(env: Option<&str>, file: Option<&pyjson::Value>, default: i64) -> i64 {
    if let Some(raw) = env {
        return raw.trim().parse::<i64>().unwrap_or(default);
    }
    match file {
        // `_as_int` rejects bools before ints, exactly like the reference.
        Some(pyjson::Value::Bool(_)) => default,
        Some(pyjson::Value::Int(value)) => *value,
        Some(pyjson::Value::Float(value)) => *value as i64,
        Some(pyjson::Value::Str(value)) => value.trim().parse::<i64>().unwrap_or(default),
        _ => default,
    }
}

/// `Settings().discovery_rank_weights` — env, then file, then `0.5,0.2,0.3`.
///
/// Same chain `stax-cli`'s `memory::resolve_weights` walks; duplicated as three
/// lines rather than reached for across a crate boundary the charter does not
/// have (`stax-hooks` must not depend on `stax-cli`).
#[must_use]
pub fn resolve_weights(env: Option<&str>, config: Option<&pyjson::Value>) -> (f64, f64, f64) {
    if let Some(raw) = env {
        return rank::parse_rank_weights(Some(raw));
    }
    match config.and_then(|config| config.get("discovery_rank_weights")) {
        Some(pyjson::Value::Str(value)) => rank::parse_rank_weights(Some(value)),
        _ => rank::parse_rank_weights(None),
    }
}

/// `path` in full, by its text alone: the slug made of it is a key in the store, so
/// a symbolic link in it must stay.
#[must_use]
pub fn abspath(path: &str, cwd: &std::path::Path) -> String {
    paths::tidy(&paths::join(&cwd.to_string_lossy(), path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn abspath_joins_against_the_cwd() {
        let cwd = Path::new("/home/u/proj");
        assert_eq!(abspath("src/app.py", cwd), "/home/u/proj/src/app.py");
        assert_eq!(abspath("/tmp/x", cwd), "/tmp/x");
        assert_eq!(abspath("../sibling", cwd), "/home/u/sibling");
        // No `~` expansion — `os.path.abspath` does not do one.
        assert_eq!(abspath("~/x", cwd), "/home/u/proj/~/x");
        assert_eq!(abspath(r"C:\code\.\app", cwd), r"C:\code\app");
    }

    #[test]
    fn weights_walk_env_then_file_then_default() {
        let config = pyjson::loads(r#"{"discovery_rank_weights": "0.1,0.2,0.7"}"#);
        assert_eq!(
            resolve_weights(Some("0.9,0.05,0.05"), config.as_ref()),
            (0.9, 0.05, 0.05)
        );
        assert_eq!(resolve_weights(None, config.as_ref()), (0.1, 0.2, 0.7));
        assert_eq!(resolve_weights(None, None), (0.5, 0.2, 0.3));
        // A malformed env value falls back — it does not error.
        assert_eq!(resolve_weights(Some("nope"), None), (0.5, 0.2, 0.3));
    }
}
