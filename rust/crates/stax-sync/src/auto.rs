//! `stax sync auto`: a sync every so often, for as long as the dashboard runs.
//!
//! Whether it is on, and how the last round went, is a row of the store. The
//! running dashboard looks at it, so switching it on needs no restart, and
//! `stax sync status` can say what went wrong in the background.
//!
//! A round that fails, because the machine is offline for one, changes nothing.
//! The next one comes after [`RETRY_MINUTES`] and sends everything that is due.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension as _};
use serde_json::{Value, json};
use stax_core::queries::pytime;

use crate::keys::SecretSources;
use crate::runner::{self, PullResult, PushResult, SyncError};

/// How long after a failed round the next one comes, unless it is due earlier.
const RETRY_MINUTES: u32 = 5;

/// How soon after its start the dashboard looks for the first time, and how often
/// from then on.
const FIRST_LOOK: Duration = Duration::from_secs(3);
const LOOK_AGAIN: Duration = Duration::from_secs(60);

/// How long the end of the dashboard waits for a round that is running.
const GRACE: Duration = Duration::from_secs(2);

/// What was asked for, and how the last round went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Minutes from one round to the next.
    pub every_minutes: u32,
    /// How many months before the current one stay in the bucket; `None` for all.
    pub keep_months: Option<u32>,
    /// When the last round ended.
    pub tried_at: Option<String>,
    /// When the last one that went through ended.
    pub succeeded_at: Option<String>,
    /// Why the last one didn't.
    pub error: Option<String>,
}

impl Settings {
    /// Whether it is time for a round; `now` in seconds.
    fn due(&self, now: f64) -> bool {
        let Some(last) = self.tried_at.as_deref().and_then(pytime::parse_iso) else {
            return true;
        };
        let minutes = if self.error.is_some() {
            self.every_minutes.min(RETRY_MINUTES)
        } else {
            self.every_minutes
        };
        // Before the last round: the clock was set back.
        now < last || now - last >= f64::from(minutes) * 60.0
    }

    /// As `stax sync status --json` and `/api/sync/status` show it.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "every_minutes": self.every_minutes,
            "keep_months": self.keep_months,
            "tried_at": self.tried_at,
            "succeeded_at": self.succeeded_at,
            "error": self.error,
        })
    }
}

/// `None` while it is off.
///
/// # Errors
/// Any SQLite failure.
pub fn settings(conn: &Connection) -> rusqlite::Result<Option<Settings>> {
    conn.query_row(
        "SELECT every_minutes, keep_months, tried_at, succeeded_at, error FROM sync_auto",
        [],
        |row| {
            Ok(Settings {
                every_minutes: row.get(0)?,
                keep_months: row.get(1)?,
                tried_at: row.get(2)?,
                succeeded_at: row.get(3)?,
                error: row.get(4)?,
            })
        },
    )
    .optional()
}

/// Switch it on, or change how. The next round comes at once.
///
/// # Errors
/// Any SQLite failure.
pub fn turn_on(
    conn: &Connection,
    every_minutes: u32,
    keep_months: Option<u32>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO sync_auto (id, every_minutes, keep_months) VALUES (1, ?, ?)",
        rusqlite::params![every_minutes, keep_months],
    )
    .map(drop)
}

/// Switch it off; whether it was on.
///
/// # Errors
/// Any SQLite failure.
pub fn turn_off(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(conn.execute("DELETE FROM sync_auto", [])? > 0)
}

/// A round, if it is on and one is due, and what came of it.
///
/// # Errors
/// Why the round failed, which is also recorded. Another sync that is running is no
/// failure: `None`, and the next look tries again.
fn look(
    conn: &Connection,
    now: f64,
    round: impl FnOnce(Option<u32>) -> Result<(PullResult, PushResult), SyncError>,
) -> Result<Option<(PullResult, PushResult)>, SyncError> {
    let Some(settings) = settings(conn)?.filter(|settings| settings.due(now)) else {
        return Ok(None);
    };
    let done = round(settings.keep_months);
    if matches!(done, Err(SyncError::Busy(_))) {
        return Ok(None);
    }
    let error = done.as_ref().err().map(ToString::to_string);
    conn.execute(
        "UPDATE sync_auto SET tried_at = ?1, error = ?2, \
         succeeded_at = CASE WHEN ?2 IS NULL THEN ?1 ELSE succeeded_at END",
        rusqlite::params![runner::utcnow_iso(), error],
    )?;
    done.map(Some)
}

/// The thread of a running dashboard. Dropping it ends it.
pub struct Handle {
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Drop for Handle {
    /// A round that waits for a slow network is left behind: it breaks off with the
    /// process, which harms nothing (see [`runner`]).
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let until = Instant::now() + GRACE;
        while !self.thread.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Look every minute whether a round is due. `open` gives a connection to the
/// store; `ready` is asked first, and says no while the store isn't up to date.
///
/// # Errors
/// When the thread can't be started.
pub fn start<O, R>(open: O, ready: R, state_dir: PathBuf) -> std::io::Result<Handle>
where
    O: Fn() -> Option<Connection> + Send + 'static,
    R: Fn() -> bool + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("sync".to_owned())
        .spawn(move || {
            let mut next = Instant::now() + FIRST_LOOK;
            let mut told = None;
            while !stopping.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(100));
                if Instant::now() < next {
                    continue;
                }
                next = Instant::now() + LOOK_AGAIN;
                if ready()
                    && let Some(conn) = open()
                {
                    tell(&look_now(&conn, &state_dir), &mut told);
                }
            }
        })?;
    Ok(Handle { stop, thread })
}

fn look_now(
    conn: &Connection,
    state_dir: &Path,
) -> Result<Option<(PullResult, PushResult)>, SyncError> {
    #[allow(clippy::cast_precision_loss)]
    let now = pytime::now_micros() as f64 / 1e6;
    look(conn, now, |keep_months| {
        runner::run_both(conn, state_dir, &SecretSources::from_process(), keep_months)
    })
}

/// For the log: what moved, and an error once and not every five minutes.
fn tell(done: &Result<Option<(PullResult, PushResult)>, SyncError>, told: &mut Option<String>) {
    match done {
        Ok(None) => {}
        Ok(Some((pulled, pushed))) => {
            *told = None;
            let read = pulled.shards_ingested + pulled.dropped;
            if read + pushed.uploaded + pushed.removed > 0 {
                eprintln!(
                    "  sync: {} shard(s) sent, {read} read, {} removed from the bucket",
                    pushed.uploaded, pushed.removed
                );
            }
        }
        Err(err) => {
            let why = err.to_string();
            if told.as_ref() != Some(&why) {
                eprintln!("  sync: {why}");
                *told = Some(why);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Connection {
        let conn = Connection::open_in_memory().expect("open");
        stax_core::schema::apply(&conn).expect("schema");
        conn
    }

    fn nothing_new() -> (PullResult, PushResult) {
        let pushed = PushResult {
            uploaded: 0,
            skipped: 0,
            bytes_uploaded: 0,
            generation: 1,
            manifest_written: false,
            shard_keys: vec![],
            removed: 0,
            warnings: vec![],
        };
        (PullResult::default(), pushed)
    }

    fn at(iso: &str) -> f64 {
        pytime::parse_iso(iso).expect("a time")
    }

    #[test]
    fn a_round_comes_when_it_is_due() {
        let settings = |tried_at: Option<&str>, error: Option<&str>| Settings {
            every_minutes: 30,
            keep_months: None,
            tried_at: tried_at.map(str::to_owned),
            succeeded_at: None,
            error: error.map(str::to_owned),
        };
        let noon = Some("2026-12-24T12:00:00+00:00");
        assert!(settings(None, None).due(0.0), "never yet");
        assert!(!settings(noon, None).due(at("2026-12-24T12:29:59+00:00")));
        assert!(settings(noon, None).due(at("2026-12-24T12:30:00+00:00")));
        assert!(!settings(noon, Some("offline")).due(at("2026-12-24T12:04:59+00:00")));
        assert!(settings(noon, Some("offline")).due(at("2026-12-24T12:05:00+00:00")));
        assert!(settings(noon, None).due(at("2026-12-24T11:00:00+00:00")));
    }

    #[test]
    fn it_runs_only_while_it_is_on() {
        let conn = store();
        let never = |_| -> Result<_, SyncError> { panic!("it is off") };
        assert_eq!(look(&conn, 0.0, never).unwrap(), None);
        turn_on(&conn, 30, Some(6)).unwrap();
        look(&conn, 0.0, |keep| {
            assert_eq!(keep, Some(6));
            Ok(nothing_new())
        })
        .unwrap()
        .expect("a round");
        let after = settings(&conn).unwrap().expect("on");
        assert!(after.tried_at.is_some());
        assert_eq!(after.succeeded_at, after.tried_at);
        assert!(turn_off(&conn).unwrap());
        assert!(!turn_off(&conn).unwrap());
        assert_eq!(look(&conn, 0.0, never).unwrap(), None);
    }

    #[test]
    fn a_running_dashboard_looks_by_itself() {
        let dir = std::env::temp_dir().join(format!("stax-auto-{}", runner::new_device_uuid()));
        let file = dir.join("store.db");
        turn_on(&runner::open_store(&file).unwrap(), 30, None).unwrap();
        let store = file.clone();
        let open = move || runner::open_store(&store).ok();
        let running = start(open, || true, dir.clone()).unwrap();
        let until = Instant::now() + FIRST_LOOK + Duration::from_secs(20);
        let error = loop {
            let conn = runner::open_store(&file).unwrap();
            if let Some(error) = settings(&conn).unwrap().unwrap().error {
                break error;
            }
            assert!(Instant::now() < until, "it never looked");
            std::thread::sleep(Duration::from_millis(100));
        };
        assert!(error.contains("sync is not configured"), "{error}");
        drop(running);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failure_is_kept_for_the_status_and_the_last_success_too() {
        let conn = store();
        turn_on(&conn, 30, None).unwrap();
        look(&conn, 0.0, |_| Ok(nothing_new())).unwrap();
        let went_well = settings(&conn).unwrap().unwrap().succeeded_at;
        let later = at(went_well.as_deref().unwrap()) + 3600.0;
        look(&conn, later, |_| {
            Err(SyncError::Other("no route to host".to_owned()))
        })
        .unwrap_err();
        let after = settings(&conn).unwrap().unwrap();
        assert_eq!(after.error.as_deref(), Some("no route to host"));
        assert_eq!(after.succeeded_at, went_well);
        look(&conn, later, |_| Err(SyncError::Busy(String::new()))).unwrap();
        assert_eq!(
            settings(&conn).unwrap().unwrap(),
            after,
            "somebody else's turn"
        );
        look(&conn, later, |_| Ok(nothing_new())).unwrap();
        assert_eq!(settings(&conn).unwrap().unwrap().error, None);
    }
}
