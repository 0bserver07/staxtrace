//! OpenAI's Codex, on the command line and in its apps.
//!
//! It logs each session to `rollout-<time>-<id>.jsonl` in `~/.codex/sessions`, a
//! folder for each day, and moves it to `~/.codex/archived_sessions` when the user
//! archives it. Older logs are packed there ([`packed`]). The first line tells the
//! session's id and folder, and [`reader`] what follows. A sub-agent has a log of
//! its own, which belongs to the session that started it.

mod calls;
mod prompt;
mod reader;
mod script;

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use self::reader::Reader;
use crate::base::{Record, SessionRef, SourceAdapter, home_dir, read_dir_sorted};
use crate::jsonl::{parse_json, py_bytes_strip};
use crate::{packed, pyval};

/// The provider key.
pub const NAME: &str = "codex";

/// How long a log stays the same before nothing more is expected of it.
const SETTLED_AFTER: f64 = 3_600.0;

/// Reads Codex's logs.
#[derive(Debug, Clone)]
pub struct CodexAdapter {
    roots: Vec<PathBuf>,
    /// Where the reading of the logs that still grow ended.
    kept: Arc<Mutex<HashMap<PathBuf, Kept>>>,
}

/// What a line means depends on those before it, and a log can be 200 MB long. So
/// the next reading goes on from this one.
#[derive(Debug)]
struct Kept {
    reader: Reader,
    /// The byte to go on from, and the last one whose message was given out.
    next: i64,
    last: i64,
    /// When the log was changed last.
    changed: f64,
}

impl Default for CodexAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexAdapter {
    /// The logs in `$CODEX_HOME`, or else in `~/.codex`.
    #[must_use]
    pub fn new() -> Self {
        let home = std::env::var_os("CODEX_HOME").filter(|home| !home.is_empty());
        let default = || home_dir().unwrap_or_default().join(".codex");
        Self::with_home(&home.map_or_else(default, PathBuf::from))
    }

    /// The logs in `home`, a folder like `~/.codex`.
    #[must_use]
    pub fn with_home(home: &Path) -> Self {
        Self::with_roots(["sessions", "archived_sessions"].map(|name| home.join(name)))
    }

    /// The logs in one folder.
    #[must_use]
    pub fn with_sessions_root(root: impl Into<PathBuf>) -> Self {
        Self::with_roots([root.into()])
    }

    fn with_roots(roots: impl Into<Vec<PathBuf>>) -> Self {
        Self {
            roots: roots.into(),
            kept: Arc::default(),
        }
    }

    fn kept(&self) -> MutexGuard<'_, HashMap<PathBuf, Kept>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl SourceAdapter for CodexAdapter {
    fn name(&self) -> &str {
        NAME
    }

    fn enumerate(&self) -> Vec<SessionRef> {
        let mut logs = BTreeSet::new();
        for root in &self.roots {
            find_logs(root, &mut logs);
        }
        logs.iter().filter_map(|log| session_in(log)).collect()
    }

    fn sessions_in(&self, files: &[PathBuf]) -> Vec<SessionRef> {
        let mut logs = BTreeSet::new();
        for root in &self.roots {
            let resolved = root.canonicalize().unwrap_or_else(|_| root.clone());
            let inside = files
                .iter()
                .filter_map(|file| file.strip_prefix(&resolved).ok());
            // Named as `enumerate` does, which is how the store knows it.
            logs.extend(inside.filter_map(|file| log_in(&root.join(file))));
        }
        logs.iter().filter_map(|log| session_in(log)).collect()
    }

    fn read_into(&self, session: &SessionRef, since_offset: i64, sink: &mut dyn FnMut(Record)) {
        let log = &session.file_path;
        let kept = self.kept().remove(log);
        let mut kept = kept
            .filter(|kept| kept.last == since_offset)
            .unwrap_or(Kept {
                reader: Reader::default(),
                next: 0,
                last: since_offset,
                changed: 0.0,
            });
        let mut out = |message: Record| {
            if since_offset == 0 || message.seq > since_offset {
                kept.last = message.seq.max(kept.last);
                sink(message);
            }
        };
        for (at, line) in packed::lines(log, u64::try_from(kept.next).unwrap_or(0)) {
            // It is being written.
            if !line.ends_with(b"\n") && parse_json(py_bytes_strip(&line)).is_none() {
                break;
            }
            kept.next = at + i64::try_from(line.len()).unwrap_or(0);
            kept.reader.line(at, &line, since_offset, &mut out);
        }
        let now = now();
        if is_settled(session, now) {
            kept.reader.end(&mut out);
        } else {
            kept.changed = session.file_mtime;
            let mut all = self.kept();
            all.retain(|_, kept| now - kept.changed < SETTLED_AFTER);
            all.insert(log.clone(), kept);
        }
    }

    fn is_unfinished(&self, session: &SessionRef) -> bool {
        let kept = self.kept();
        let kept = kept.get(&session.file_path);
        kept.is_some_and(|kept| kept.reader.is_waiting())
    }

    fn watch_paths(&self) -> Vec<PathBuf> {
        self.roots.clone()
    }
}

/// Now, in seconds as a file's time is.
fn now() -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0.0, |now| now.as_secs_f64())
}

fn is_settled(session: &SessionRef, now: f64) -> bool {
    now - session.file_mtime >= SETTLED_AFTER
}

/// The logs in `folder` and the folders in it.
fn find_logs(folder: &Path, logs: &mut BTreeSet<PathBuf>) {
    for path in read_dir_sorted(folder) {
        if path.is_dir() {
            find_logs(&path, logs);
        } else {
            logs.extend(log_in(&path));
        }
    }
}

fn log_in(file: &Path) -> Option<PathBuf> {
    let is_log = file.file_name()?.to_str()?.starts_with("rollout-");
    packed::log_in(file).filter(|_| is_log)
}

/// The session a log is of, going by its first line.
fn session_in(log: &Path) -> Option<SessionRef> {
    let (line, changed, size) = packed::first_line(log)?;
    let line = parse_json(py_bytes_strip(&line))?;
    // Until late 2025 the line was what is now in it.
    let about = line.get("payload").unwrap_or(&line);
    let text = |key: &str| about.get(key)?.as_str().filter(|text| !text.is_empty());
    let id = text("id")?;
    let project = match text("cwd") {
        Some(cwd) => {
            let here = std::env::current_dir().unwrap_or_default();
            pyval::slug_for(cwd, &here.to_string_lossy())
        }
        None => format!("codex-{id}"),
    };
    Some(SessionRef::file(NAME, project, id, log, changed, size))
}
