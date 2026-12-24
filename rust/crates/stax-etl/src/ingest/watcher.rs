//! Reading sessions while they are written.
//!
//! On any change under a registered adapter's roots:
//!
//! 1. find which adapter owns the changed path,
//! 2. ask it for the sessions kept in the changed files,
//! 3. [`crate::ingest::ingest_file`] each of them from its `ingest_log` watermark,
//! 4. `refresh_all_marts`.
//!
//! Every step is fenced: a single bad record must not stop the pipeline, and the
//! thread must not die.
//!
//! The operating system's file events come through `notify`. A burst of them is
//! one cycle ([`Debouncer`]), and a cycle is followed by a rest ([`rest_after`]).
//!
//! Agents are installed after staxtrace too, so the folders to watch are looked
//! for again every [`LOOK_AGAIN`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};
use stax_adapters::base::{SessionRef, SourceAdapter, SourceKind};

use super::lock::{self, Doing, LockHandle};
use super::{Clock, Progress, writer};
use crate::normalize::NormalizeContext;

/// `DEFAULT_DEBOUNCE_MS` — the spec's "coalesces JSONL append bursts from active
/// sessions": short enough to feel live, long enough to absorb a session that
/// flushes 5+ lines back-to-back.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(200);

/// `DEFAULT_POLL_INTERVAL_MS` — `watchfiles`' inner step, and here the
/// `recv_timeout` granularity that bounds how long `stop()` takes to land.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// How often to look whether an agent's folder has appeared or gone.
const LOOK_AGAIN: Duration = Duration::from_secs(60);

/// How often the commits that sessions made are looked for.
const LINK_AGAIN: Duration = Duration::from_secs(30 * 60);

/// How often the lock file says how far the reading is.
const SAY_AGAIN: Duration = Duration::from_millis(500);

/// The longest [`rest_after`] one cycle.
const MAX_REST: Duration = Duration::from_secs(300);

/// How long to wait after a cycle that took `cycle`.
///
/// An open session appends all day, and each append is a change. Without a rest
/// a large project's cycles run back to back and one resident keeps a core and
/// the disk busy. See [`super::REST`].
fn rest_after(cycle: Duration) -> Duration {
    (cycle * super::REST).min(MAX_REST)
}

/// Returned by [`start_watcher`]. Call [`WatcherHandle::stop`] to halt cleanly.
pub struct WatcherHandle {
    thread: Option<std::thread::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
}

impl WatcherHandle {
    /// Signal the loop to exit and join the thread.
    ///
    /// The loop checks the flag once per poll interval, so this returns within
    /// ~one `poll_interval` of being called. Python passes a 5 s join timeout
    /// against a library whose own wake-up is 1 s; here the wake-up is 50 ms and
    /// the join is unconditional, which is strictly tighter.
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    /// Whether the loop has been asked to stop.
    #[must_use]
    pub fn is_stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

impl Drop for WatcherHandle {
    /// Python's thread is a daemon: dropping the handle without stopping leaves
    /// it running and the process exit reaps it. Rust has no daemon threads, so
    /// a dropped handle that did not stop would leak the thread and — worse —
    /// keep a writer on the store alive past the point anything is reading it.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// `watch_paths_for(adapter)` — the roots to watch, filtered to those that exist.
#[must_use]
pub fn watch_paths_for(adapter: &dyn SourceAdapter) -> Vec<PathBuf> {
    adapter
        .watch_paths()
        .into_iter()
        .filter(|path| path.exists())
        .collect()
}

/// A watched folder, or file, of an agent.
#[derive(Debug, Clone)]
struct Root {
    /// Which adapter it belongs to.
    adapter: usize,
    path: PathBuf,
    /// Without symbolic links, which is how changes are reported.
    resolved: PathBuf,
}

/// The adapter whose roots cover `changed`; the first one, no two share a folder.
fn adapter_for_path(changed: &Path, roots: &[Root]) -> Option<usize> {
    let target = resolve(changed);
    roots
        .iter()
        .find(|root| target.starts_with(&root.resolved))
        .map(|root| root.adapter)
}

fn resolve(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Watch the folders of agents that have appeared and forget those that are gone.
/// Whether any appeared.
fn look_for_roots(
    adapters: &[Box<dyn SourceAdapter>],
    watcher: &mut dyn notify::Watcher,
    roots: &mut Vec<Root>,
) -> bool {
    roots.retain(|root| {
        let there = root.path.exists();
        if !there {
            let _ = watcher.unwatch(&root.path);
        }
        there
    });
    let known = roots.len();
    for (adapter, source) in adapters.iter().enumerate() {
        for path in watch_paths_for(source.as_ref()) {
            // One that went away again since is no reason to stop.
            if !roots.iter().any(|root| root.path == path)
                && watcher
                    .watch(&path, notify::RecursiveMode::Recursive)
                    .is_ok()
            {
                let resolved = resolve(&path);
                roots.push(Root {
                    adapter,
                    path,
                    resolved,
                });
            }
        }
    }
    roots.len() > known
}

/// What one cycle did — the numbers Python's single `_log.info` line carries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CycleReport {
    /// `{provider: messages_added}`, in first-touch order.
    pub counts: Vec<(String, i64)>,
    /// The projects they are in.
    pub touched_slugs: Vec<String>,
    /// Usage events written for them.
    pub events_normalised: u64,
    /// `refresh_all_marts`' report.
    pub marts: Vec<(String, i64)>,
    /// Wall time, which is what the 400 ms budget is measured against.
    pub elapsed: Duration,
    /// The warning lines.
    pub notes: Vec<String>,
}

impl CycleReport {
    /// Total messages added across providers.
    #[must_use]
    pub fn messages_added(&self) -> i64 {
        self.counts.iter().map(|(_, n)| *n).sum()
    }
}

/// `_run_cycle` — ingest the changed paths, refresh the marts.
///
/// `touched` is `(adapter, changed_paths)`. The watcher narrows the sweep to
/// **only** the files it saw change: re-running the full `run_ingest` sweep would
/// walk every project under every adapter root every time, which on a machine
/// with ~150 projects blows the 400 ms budget on its own.
///
/// # Errors
/// Only from opening the connection. Every step inside is fenced, exactly as
/// Python's are.
pub fn run_cycle(
    conn: &Connection,
    touched: &[(&dyn SourceAdapter, Vec<PathBuf>)],
    ctx: &NormalizeContext,
    clock: &dyn Clock,
) -> Result<CycleReport> {
    let mut report = CycleReport::default();
    if touched.is_empty() {
        return Ok(report);
    }
    let started = Instant::now();

    ingest_changed_paths(conn, touched, ctx, clock, &mut report);

    match crate::marts::watermark::refresh_all_marts(conn, &clock.iso_utc()) {
        Ok(marts) => report.marts = marts,
        Err(err) => report
            .notes
            .push(format!("etl.watcher: refresh_all_marts failed: {err}")),
    }

    report.elapsed = started.elapsed();
    Ok(report)
}

/// `_ingest_changed_paths` — the per-file writer, for the watcher's paths only.
///
/// Files are written with [`writer::ingest_file_without_marts`]: the cycle
/// refreshes the marts once at its end, so a per-file refresh would repeat every
/// mart once per changed file for no additional rows.
fn ingest_changed_paths(
    conn: &Connection,
    touched: &[(&dyn SourceAdapter, Vec<PathBuf>)],
    ctx: &NormalizeContext,
    clock: &dyn Clock,
    report: &mut CycleReport,
) {
    let CycleReport {
        counts,
        events_normalised,
        notes,
        ..
    } = report;
    for (adapter, changed) in touched {
        let resolved: Vec<PathBuf> = changed.iter().map(|path| resolve(path)).collect();
        for session in adapter.sessions_in(&resolved) {
            // Look up the watermark exactly the way run_ingest does, so we read
            // only the new bytes / new rowids.
            let since = match watermark_for(conn, &session) {
                Ok(value) => value,
                Err(err) => {
                    notes.push(format!(
                        "etl.watcher: watermark lookup failed for {}: {err}",
                        session.file_path.display()
                    ));
                    continue;
                }
            };
            // The writer's own count, not a `COUNT(*)` of every message before
            // and after: on a large store that alone took minutes per cycle.
            let added = match writer::ingest_file_without_marts(
                conn, *adapter, &session, since, ctx, clock,
            ) {
                Ok(file_report) => {
                    notes.extend(file_report.notes);
                    *events_normalised += file_report.events_inserted;
                    i64::try_from(file_report.messages_added).unwrap_or(i64::MAX)
                }
                Err(err) => {
                    notes.push(format!(
                        "etl.watcher: ingest_file failed for {} ({}): {err}",
                        session.file_path.display(),
                        adapter.name()
                    ));
                    continue;
                }
            };
            match counts
                .iter_mut()
                .find(|(provider, _)| provider == adapter.name())
            {
                Some(entry) => entry.1 += added,
                None => counts.push((adapter.name().to_string(), added)),
            }
        }
    }
}

/// `_watermark_for` — the resume offset for `session`, or 0.
///
/// Mirrors `run_ingest`'s dispatch: file refs key on `(file_path, session_id IS
/// NULL)`, database refs on `(file_path, session_id)`.
fn watermark_for(conn: &Connection, session: &SessionRef) -> Result<i64> {
    let path = stax_core::queries::paths::path_to_string(&session.file_path);
    let value: Option<Option<i64>> = match session.source_kind {
        SourceKind::Database => conn
            .query_row(
                "SELECT last_rowid FROM ingest_log WHERE file_path = ? AND session_id = ?",
                rusqlite::params![path, session.session_id],
                |row| row.get(0),
            )
            .optional()?,
        SourceKind::File => conn
            .query_row(
                "SELECT processed_offset FROM ingest_log \
                 WHERE file_path = ? AND session_id IS NULL",
                [&path],
                |row| row.get(0),
            )
            .optional()?,
    };
    Ok(value.flatten().unwrap_or(0))
}

/// Whether an event means "the bytes changed" rather than "someone looked".
///
/// # This filter is load-bearing, and it was measured
///
/// Without it the watcher **feeds itself into an infinite loop**. The cycle
/// reads the tree — `adapter.enumerate()` opens every project directory and
/// `read_into` opens the changed file — and on a filesystem that does not defer
/// atime updates (`/tmp` here, and any mount without `relatime`) each of those
/// reads emits `IN_ATTRIB`, which arrives as
/// `Modify(Metadata(..))`. That event schedules another cycle, whose reads emit
/// more `IN_ATTRIB`. Observed directly with `STAX_WATCHER_TRACE=1`: cycles every
/// ~0.7 ms, forever, over the same three paths — two of them *directories* that
/// nothing had written to.
///
/// The loop is not merely wasteful. It is what lost a record in the first
/// live-tail run: one of the spurious cycles raced an append and read zero new
/// records, which then moved the watermark to the end of the file.
///
/// What is kept:
///
/// * `Create` / `Remove` — a new session file, a rotation.
/// * `Modify(Data | Name | Any)` — the append itself (`IN_MODIFY`), and moves.
/// * `Access(Close(Write))` — `IN_CLOSE_WRITE`, the "a writer finished" signal.
///
/// What is dropped: `Modify(Metadata(..))` (atime/ctime/permissions) and every
/// other `Access` kind (`IN_OPEN`, `IN_ACCESS`, `IN_CLOSE_NOWRITE`) — all of
/// which a *reader* produces. `Any` and `Other` are kept: an unknown event from
/// a backend we have not characterised should cost a redundant cycle rather than
/// a missed record.
fn is_content_event(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::{AccessKind, AccessMode, ModifyKind};
    match kind {
        EventKind::Modify(ModifyKind::Metadata(_)) => false,
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) => false,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_) => true,
        EventKind::Any | EventKind::Other => true,
    }
}

/// A change batch, grouped into 200 ms windows.
///
/// Split out from the thread so the debounce is testable without a filesystem:
/// [`Debouncer::feed`] takes a timestamp, which is the same injected-clock rule
/// the rest of the layer follows.
#[derive(Debug, Default)]
pub struct Debouncer {
    pending: BTreeMap<PathBuf, ()>,
    window_opened: Option<Instant>,
}

impl Debouncer {
    /// A new, empty window.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a changed path, opening the window if this is the first.
    pub fn feed(&mut self, path: PathBuf, now: Instant) {
        if self.window_opened.is_none() {
            self.window_opened = Some(now);
        }
        self.pending.insert(path, ());
    }

    /// Whether the window has been open for at least `debounce`.
    #[must_use]
    pub fn is_ready(&self, now: Instant, debounce: Duration) -> bool {
        self.window_opened
            .is_some_and(|opened| now.duration_since(opened) >= debounce)
    }

    /// Whether anything is waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Take the batch and close the window.
    pub fn drain(&mut self) -> Vec<PathBuf> {
        self.window_opened = None;
        std::mem::take(&mut self.pending).into_keys().collect()
    }
}

/// Tunables — [`DEFAULT_DEBOUNCE`] and [`DEFAULT_POLL_INTERVAL`].
#[derive(Debug, Clone)]
pub struct WatcherConfig {
    /// Window over which a burst collapses into one cycle.
    pub debounce: Duration,
    /// How often the loop wakes to check the stop flag.
    pub poll_interval: Duration,
    /// [`bring_up_to_date`] before the first event. The resident sets it; off by
    /// default, so a test that writes files still sees only its events.
    pub catch_up: bool,
    /// The full-text index to keep current after every pass that added
    /// messages, and once at start (see [`super::search_index`]).
    pub search_index: Option<PathBuf>,
    /// The file to [`lock`](super::lock) before anything is read. While another
    /// process has it this one waits, and takes over when that one ends.
    pub lock: Option<PathBuf>,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            debounce: DEFAULT_DEBOUNCE,
            poll_interval: DEFAULT_POLL_INTERVAL,
            catch_up: false,
            search_index: None,
            lock: None,
        }
    }
}

/// Bring the full-text index up to the store, when one is configured. A failure
/// is reported and the next pass tries again from where this one stopped.
fn refresh_search_index(conn: &Connection, path: Option<&Path>, all_read: bool) {
    let Some(path) = path else {
        return;
    };
    match super::search_index::refresh(conn, path, all_read) {
        Ok(added) if added > 1_000 => eprintln!("  search index: +{added} messages"),
        Ok(_) => {}
        Err(err) => eprintln!("  search index: refresh failed: {err:#}"),
    }
}

/// Remove the messages that an earlier build stored twice.
fn remove_copies(conn: &Connection, search_index: Option<&Path>, stop: &AtomicBool) {
    let keep_going = || !stop.load(Ordering::SeqCst);
    match super::request_copies::remove(conn, search_index, &keep_going) {
        Ok(0) => {}
        Ok(n) => eprintln!("  store: {n} messages were second copies, removed"),
        Err(err) => eprintln!("  store: could not remove second copies: {err:#}"),
    }
}

/// What a store can need after an upgrade: replies and summaries an earlier
/// build counted twice, events priced from an earlier price table, and prompts
/// one took for replies. A store that needs none of it pays for one look, so
/// once per start is enough.
fn put_right(conn: &Connection, ctx: &NormalizeContext, now: &str, stop: &AtomicBool) {
    let keep_going = || !stop.load(Ordering::SeqCst);
    match super::sub_agents::adopt(conn) {
        Ok(0) => {}
        Ok(n) => eprintln!("  store: {n} sub-agents now belong to the session that started them"),
        Err(err) => eprintln!("  store: could not assign sub-agents to sessions: {err:#}"),
    }
    match crate::replies::recount(conn, ctx, now, &keep_going) {
        Ok(done) => {
            if done.events > 0 {
                eprintln!(
                    "  costs: replies logged on several lines had been counted once per line; \
                     now once (-${:.2} over {} lines)",
                    done.less_usd, done.events
                );
            }
            if done.more_usd > 0.0 {
                eprintln!(
                    "  costs: what Claude keeps in its cache for an hour has its own price now \
                     (+${:.2})",
                    done.more_usd
                );
            }
        }
        Err(err) => eprintln!("  costs: could not recount replies: {err:#}"),
    }
    match crate::marts::watermark::recount_if_off(conn) {
        Ok(true) => eprintln!("  summaries: some days had been counted twice, recounted"),
        Ok(false) => {}
        Err(err) => eprintln!("  summaries: could not recount: {err:#}"),
    }
    match crate::reprice::reprice(conn, ctx, &keep_going) {
        Ok(done) if done.events > 0 => eprintln!(
            "  pricing: {} earlier events now cost what the price table says ({}${:.2})",
            done.events,
            if done.added_usd < 0.0 { '-' } else { '+' },
            done.added_usd.abs()
        ),
        Ok(_) => {}
        Err(err) => eprintln!("  pricing: could not price earlier events: {err:#}"),
    }
    match crate::marts::dims::recount_if_read_differently(conn, now, &keep_going) {
        Ok(true) => eprintln!("  summaries: every project's prompts and replies recounted"),
        Ok(false) => {}
        Err(err) => eprintln!("  summaries: could not recount prompts and replies: {err:#}"),
    }
}

/// Read what was written while nothing watched, and put right what an earlier
/// version stored. `say` is told what it is doing.
///
/// The dashboard does this at its start, and a command that finds the store
/// behind while no dashboard runs. The post-ingest hooks (teams) are left to the
/// next full refresh, as a watcher cycle does.
///
/// # Errors
/// When the logs could not be read. The rest is done all the same.
pub fn bring_up_to_date(
    conn: &Connection,
    adapters: &[Box<dyn SourceAdapter>],
    ctx: &NormalizeContext,
    clock: &dyn Clock,
    search_index: Option<&Path>,
    stop: &AtomicBool,
    say: &mut dyn FnMut(Doing),
) -> Result<CycleReport> {
    say(Doing::Correcting);
    // Before anything is read, which can then have the room.
    remove_copies(conn, search_index, stop);
    let done = catch_up(conn, adapters, ctx, clock, &mut |done, files| {
        say(Doing::Reading { done, files });
    });
    say(Doing::Correcting);
    refresh_search_index(conn, search_index, done.is_ok());
    put_right(conn, ctx, &clock.iso_utc(), stop);
    say(Doing::Watching);
    done
}

/// One pass over every log of every adapter: those whose `(mtime, size)` is
/// recorded are skipped and the rest read, then the marts refresh. They can be
/// behind with nothing to read, after an upgrade that has one counted again or a
/// stop between the two steps; if they are not, it costs a few lookups.
fn catch_up(
    conn: &Connection,
    adapters: &[Box<dyn SourceAdapter>],
    ctx: &NormalizeContext,
    clock: &dyn Clock,
    progress: Progress<'_>,
) -> Result<CycleReport> {
    let started = Instant::now();
    let ingest = super::ingest_changed(conn, adapters, ctx, clock, progress)?;
    let mut report = CycleReport {
        counts: ingest.counts,
        touched_slugs: ingest.touched_slugs,
        events_normalised: ingest.events_inserted,
        notes: ingest.notes,
        ..CycleReport::default()
    };
    match crate::marts::watermark::refresh_all_marts(conn, &clock.iso_utc()) {
        Ok(marts) => report.marts = marts,
        Err(err) => report
            .notes
            .push(format!("etl.watcher: refresh_all_marts failed: {err}")),
    }
    report.elapsed = started.elapsed();
    Ok(report)
}

/// Everything the watching thread works with.
struct Watch<F, C> {
    conn_factory: F,
    adapters: Vec<Box<dyn SourceAdapter>>,
    ctx: NormalizeContext,
    clock: Box<dyn Clock + Send + Sync>,
    config: WatcherConfig,
    on_cycle: C,
    stop: Arc<AtomicBool>,
    lock: Option<LockHandle>,
}

impl<F, C> Watch<F, C>
where
    F: Fn() -> Result<Connection>,
    C: FnMut(&CycleReport),
{
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Wait until this process may read; `false` when it is to stop before.
    fn take_lock(&mut self) -> bool {
        let Some(path) = self.config.lock.clone() else {
            return true;
        };
        let mut told = false;
        while !self.stopping() {
            self.lock = lock::acquire(&path);
            if self.lock.is_some() {
                return true;
            }
            if !told {
                eprintln!("  watcher: another staxtrace reads the sessions; waiting for it to end");
                told = true;
            }
            let wait = Instant::now() + Duration::from_secs(2);
            while Instant::now() < wait && !self.stopping() {
                std::thread::sleep(self.config.poll_interval);
            }
        }
        false
    }

    /// [`bring_up_to_date`]. "Never crash the daemon": watching goes on whatever
    /// fails here.
    fn catch_up(&mut self) {
        let Ok(conn) = (self.conn_factory)() else {
            return;
        };
        let mut said: Option<(Doing, Instant)> = None;
        let lock = &mut self.lock;
        let done = bring_up_to_date(
            &conn,
            &self.adapters,
            &self.ctx,
            self.clock.as_ref(),
            self.config.search_index.as_deref(),
            &self.stop,
            &mut |doing| {
                // Thousands of files that did not change go by in an instant.
                let counting = |doing| matches!(doing, Doing::Reading { .. });
                let just_said = said.is_some_and(|(last, at)| {
                    counting(last) && counting(doing) && at.elapsed() < SAY_AGAIN
                });
                if let Some(lock) = lock.as_mut().filter(|_| !just_said) {
                    lock.say(doing);
                    said = Some((doing, Instant::now()));
                }
            },
        );
        match done {
            Ok(report) if report.messages_added() > 0 || !report.notes.is_empty() => {
                (self.on_cycle)(&report);
            }
            Ok(_) => {}
            Err(err) => eprintln!("  watcher: catch-up failed: {err:#}"),
        }
    }

    /// Find the commits of the sessions that were read since the last time.
    fn link_commits(&self) {
        let Ok(conn) = (self.conn_factory)() else {
            return;
        };
        let keep_going = || !self.stopping();
        if let Err(err) = super::commits::link_new(&conn, self.clock.unix_seconds(), &keep_going) {
            eprintln!("  commits: could not link them to sessions: {err:#}");
        }
    }

    /// Read the files that changed.
    fn cycle(&mut self, batch: Vec<PathBuf>, roots: &[Root]) {
        let mut buckets: BTreeMap<usize, Vec<PathBuf>> = BTreeMap::new();
        for path in batch {
            if let Some(index) = adapter_for_path(&path, roots) {
                buckets.entry(index).or_default().push(path);
            }
        }
        if std::env::var_os("STAX_WATCHER_TRACE").is_some() {
            for (index, paths) in &buckets {
                eprintln!("trace      adapter={index} paths={paths:?}");
            }
        }
        if buckets.is_empty() {
            return;
        }
        let Ok(conn) = (self.conn_factory)() else {
            return;
        };
        let touched: Vec<(&dyn SourceAdapter, Vec<PathBuf>)> = buckets
            .into_iter()
            .map(|(index, paths)| (self.adapters[index].as_ref(), paths))
            .collect();
        // A failed cycle is a skipped cycle.
        if let Ok(report) = run_cycle(&conn, &touched, &self.ctx, self.clock.as_ref()) {
            (self.on_cycle)(&report);
            if report.messages_added() > 0 {
                refresh_search_index(&conn, self.config.search_index.as_deref(), false);
            }
        }
    }

    fn run(mut self, mut watcher: notify::RecommendedWatcher, changes: &mpsc::Receiver<PathBuf>) {
        if !self.take_lock() {
            return;
        }
        let mut roots = Vec::new();
        // Before the catch-up, so that a file that changes while it runs is
        // queued, not lost.
        look_for_roots(&self.adapters, &mut watcher, &mut roots);
        if self.config.catch_up {
            self.catch_up();
            self.link_commits();
        }
        let mut looked = Instant::now();
        let mut linked = Instant::now();
        let mut debouncer = Debouncer::new();
        let mut rested_at = Instant::now();
        while !self.stopping() {
            match changes.recv_timeout(self.config.poll_interval) {
                Ok(path) => debouncer.feed(path, Instant::now()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                // Every sender dropped — the platform watcher is gone.
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if looked.elapsed() >= LOOK_AGAIN {
                looked = Instant::now();
                if look_for_roots(&self.adapters, &mut watcher, &mut roots) && self.config.catch_up
                {
                    self.catch_up();
                }
            }
            if self.config.catch_up && linked.elapsed() >= LINK_AGAIN {
                self.link_commits();
                linked = Instant::now();
            }
            // Paths keep collecting while it rests, so the next cycle has them.
            if debouncer.is_empty()
                || !debouncer.is_ready(Instant::now(), self.config.debounce)
                || Instant::now() < rested_at
            {
                continue;
            }
            let started = Instant::now();
            self.cycle(debouncer.drain(), &roots);
            rested_at = Instant::now() + rest_after(started.elapsed());
        }
    }
}

/// Spawn a thread that watches every adapter's roots.
///
/// `conn_factory` returns a fresh connection per cycle — the watcher does not
/// share one across cycles so a crash mid-write doesn't poison the next refresh.
/// `on_cycle` receives each [`CycleReport`].
///
/// # Errors
/// Only from constructing the platform watcher.
pub fn start_watcher<F, A, C>(
    conn_factory: F,
    adapter_factory: A,
    ctx: NormalizeContext,
    clock: Box<dyn Clock + Send + Sync>,
    config: WatcherConfig,
    on_cycle: C,
) -> Result<WatcherHandle>
where
    F: Fn() -> Result<Connection> + Send + 'static,
    A: FnOnce() -> Vec<Box<dyn SourceAdapter>> + Send + 'static,
    C: FnMut(&CycleReport) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<PathBuf>();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // A callback that panics poisons the backend thread.
        if let Ok(event) = event
            && is_content_event(&event.kind)
        {
            for path in event.paths {
                let _ = tx.send(path);
            }
        }
    })?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_here = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("stax-watcher".into())
        .spawn(move || {
            // Made here because `Box<dyn SourceAdapter>` is not `Send`.
            let adapters = adapter_factory();
            Watch {
                conn_factory,
                adapters,
                ctx,
                clock,
                config,
                on_cycle,
                stop: stop_here,
                lock: None,
            }
            .run(watcher, &rx);
        })?;
    Ok(WatcherHandle {
        thread: Some(thread),
        stop,
    })
}

#[cfg(test)]
mod tests {
    use stax_adapters::base::Record;

    use super::*;
    use crate::ingest::{FixedClock, testdb};

    #[test]
    fn a_readers_own_events_are_filtered_out() {
        use notify::EventKind;
        use notify::event::{AccessKind, AccessMode, DataChange, MetadataKind, ModifyKind};
        // What a WRITER produces — kept.
        assert!(is_content_event(&EventKind::Modify(ModifyKind::Data(
            DataChange::Any
        ))));
        assert!(is_content_event(&EventKind::Access(AccessKind::Close(
            AccessMode::Write
        ))));
        assert!(is_content_event(&EventKind::Create(
            notify::event::CreateKind::File
        )));
        assert!(is_content_event(&EventKind::Remove(
            notify::event::RemoveKind::File
        )));
        // What a READER produces — dropped, or the watcher feeds itself.
        assert!(!is_content_event(&EventKind::Modify(ModifyKind::Metadata(
            MetadataKind::AccessTime
        ))));
        assert!(!is_content_event(&EventKind::Access(AccessKind::Open(
            AccessMode::Read
        ))));
        assert!(!is_content_event(&EventKind::Access(AccessKind::Close(
            AccessMode::Read
        ))));
        assert!(!is_content_event(&EventKind::Access(AccessKind::Read)));
        // Unknown: a redundant cycle beats a missed record.
        assert!(is_content_event(&EventKind::Any));
        assert!(is_content_event(&EventKind::Other));
    }

    #[test]
    fn a_burst_inside_the_window_is_one_batch() {
        let mut debouncer = Debouncer::new();
        let t0 = Instant::now();
        debouncer.feed("/a/one.jsonl".into(), t0);
        debouncer.feed("/a/one.jsonl".into(), t0 + Duration::from_millis(20));
        debouncer.feed("/a/two.jsonl".into(), t0 + Duration::from_millis(80));
        assert!(!debouncer.is_ready(t0 + Duration::from_millis(150), DEFAULT_DEBOUNCE));
        assert!(debouncer.is_ready(t0 + Duration::from_millis(200), DEFAULT_DEBOUNCE));
        let batch = debouncer.drain();
        assert_eq!(batch.len(), 2, "the same path twice is one entry");
        assert!(debouncer.is_empty());
        assert!(!debouncer.is_ready(t0 + Duration::from_secs(10), DEFAULT_DEBOUNCE));
    }

    #[test]
    fn a_cycle_ingests_only_the_changed_paths() {
        let conn = testdb::store();
        let clock = FixedClock::new(1_700_000_100.0, "2026-07-31T00:00:00+00:00");
        let session = testdb::session_ref("claude", "-a-proj", "s1", 1_700_000_000.0, 240);
        let changed = vec![session.file_path.clone()];
        let adapter =
            testdb::FakeAdapter::new_with_ref("claude", session, vec![testdb::billable_record(0)]);
        let touched: Vec<(&dyn SourceAdapter, Vec<PathBuf>)> = vec![(&adapter, changed)];
        let report = run_cycle(&conn, &touched, &testdb::ctx(), &clock).unwrap();
        assert_eq!(report.messages_added(), 1);
        assert_eq!(testdb::count(&conn, "usage_events"), 1);
        assert_eq!(report.marts.len(), 8, "every mart's watermark advanced");
    }

    #[test]
    fn a_path_the_watcher_did_not_see_is_not_ingested() {
        let conn = testdb::store();
        let clock = FixedClock::new(1_700_000_100.0, "2026-07-31T00:00:00+00:00");
        let session = testdb::session_ref("claude", "-a-proj", "s1", 1_700_000_000.0, 240);
        let adapter =
            testdb::FakeAdapter::new_with_ref("claude", session, vec![testdb::billable_record(0)]);
        // The adapter enumerates /tmp/s1.jsonl; the watcher saw something else.
        let touched: Vec<(&dyn SourceAdapter, Vec<PathBuf>)> =
            vec![(&adapter, vec!["/tmp/somewhere-else.jsonl".into()])];
        let report = run_cycle(&conn, &touched, &testdb::ctx(), &clock).unwrap();
        assert_eq!(report.messages_added(), 0);
        assert_eq!(testdb::count(&conn, "messages"), 0);
    }

    #[test]
    fn the_rest_grows_with_the_cycle_up_to_a_limit() {
        assert_eq!(
            rest_after(Duration::from_millis(300)),
            Duration::from_secs(3)
        );
        assert_eq!(rest_after(Duration::from_secs(600)), MAX_REST);
    }

    /// The catch-up is what a resident does about files it never saw change:
    /// `run_cycle` above leaves them alone, this picks them up once, and a
    /// second start finds nothing new.
    #[test]
    fn a_start_up_catch_up_ingests_what_changed_while_nothing_was_watching() {
        let conn = testdb::store();
        let clock = FixedClock::new(1_700_000_100.0, "2026-07-31T00:00:00+00:00");
        let session = testdb::session_ref("claude", "-a-proj", "s1", 1_700_000_000.0, 240);
        let adapters: Vec<Box<dyn SourceAdapter>> = vec![Box::new(
            testdb::FakeAdapter::new_with_ref("claude", session, vec![testdb::billable_record(0)]),
        )];
        let first = catch_up(&conn, &adapters, &testdb::ctx(), &clock, &mut |_, _| {}).unwrap();
        assert_eq!(first.messages_added(), 1);
        assert_eq!(first.marts.len(), 8, "the summary tables follow");
        assert_eq!(testdb::count(&conn, "messages"), 1);

        let second = catch_up(&conn, &adapters, &testdb::ctx(), &clock, &mut |_, _| {}).unwrap();
        assert_eq!(second.messages_added(), 0);
        assert!(second.marts.iter().all(|(_, events)| *events == 0));
        assert_eq!(testdb::count(&conn, "messages"), 1);

        // An upgrade can have one summary counted again.
        conn.execute(
            "DELETE FROM mart_watermark WHERE mart_name = 'message_tool'",
            [],
        )
        .unwrap();
        let third = catch_up(&conn, &adapters, &testdb::ctx(), &clock, &mut |_, _| {}).unwrap();
        assert_eq!(third.messages_added(), 0);
        assert!(third.marts.contains(&("message_tool".to_owned(), 1)));
    }

    #[test]
    fn the_second_cycle_over_an_unchanged_file_adds_nothing() {
        let conn = testdb::store();
        let clock = FixedClock::new(1_700_000_100.0, "2026-07-31T00:00:00+00:00");
        let session = testdb::session_ref("claude", "-a-proj", "s1", 1_700_000_000.0, 240);
        let changed = vec![session.file_path.clone()];
        let adapter =
            testdb::FakeAdapter::new_with_ref("claude", session, vec![testdb::billable_record(0)]);
        let touched: Vec<(&dyn SourceAdapter, Vec<PathBuf>)> = vec![(&adapter, changed)];
        run_cycle(&conn, &touched, &testdb::ctx(), &clock).unwrap();
        // The watcher does NOT consult (mtime, size) — it always re-runs the
        // writer for a changed path — so idempotence here rests entirely on
        // the watermark and UNIQUE (session_fk, seq).
        let second = run_cycle(&conn, &touched, &testdb::ctx(), &clock).unwrap();
        assert_eq!(second.messages_added(), 0);
        assert_eq!(testdb::count(&conn, "messages"), 1);
        assert_eq!(testdb::count(&conn, "usage_events"), 1);
    }

    #[test]
    fn a_cycle_over_two_files_ends_with_the_marts_current() {
        let conn = testdb::store();
        let clock = FixedClock::new(1_700_000_100.0, "2026-07-31T00:00:00+00:00");
        let s1 = testdb::session_ref("claude", "-a-proj", "s1", 1_700_000_000.0, 240);
        let s2 = testdb::session_ref("claude", "-b-proj", "s2", 1_700_000_000.0, 240);
        let (p1, p2) = (vec![s1.file_path.clone()], vec![s2.file_path.clone()]);
        let a = testdb::FakeAdapter::new_with_ref("claude", s1, vec![testdb::billable_record(0)]);
        let b = testdb::FakeAdapter::new_with_ref("claude", s2, vec![testdb::billable_record(0)]);
        let touched: Vec<(&dyn SourceAdapter, Vec<PathBuf>)> = vec![(&a, p1), (&b, p2)];
        let report = run_cycle(&conn, &touched, &testdb::ctx(), &clock).unwrap();
        assert_eq!(report.messages_added(), 2);
        assert_eq!(testdb::count(&conn, "usage_events"), 2);
        // The files were written without per-file refreshes; the one refresh at
        // the end of the cycle still carries every mart to the newest event.
        let behind: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM mart_watermark \
                 WHERE last_event_id < (SELECT MAX(id) FROM usage_events)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!((report.marts.len(), behind), (8, 0));
        assert_eq!(testdb::count(&conn, "daily_mart"), 2);
    }

    #[test]
    fn an_adapter_with_no_existing_roots_is_dropped_from_the_watch_list() {
        let adapter = testdb::FakeAdapter::new("claude", vec![]);
        assert!(
            watch_paths_for(&adapter).is_empty(),
            "the default watch_paths is empty — periodic ingest only"
        );
    }

    #[test]
    fn a_watcher_with_nothing_to_watch_waits_and_stops() {
        let handle = start_watcher(
            || Ok(Connection::open_in_memory()?),
            Vec::new,
            testdb::ctx(),
            Box::new(FixedClock::new(0.0, "t")),
            WatcherConfig::default(),
            |_| {},
        )
        .unwrap();
        handle.stop();
    }

    #[test]
    fn a_folder_that_appears_is_watched_and_one_that_goes_is_not() {
        struct Agent(PathBuf);
        impl SourceAdapter for Agent {
            fn name(&self) -> &str {
                "claude"
            }
            fn enumerate(&self) -> Vec<SessionRef> {
                Vec::new()
            }
            fn read_into(&self, _: &SessionRef, _: i64, _: &mut dyn FnMut(Record)) {}
            fn watch_paths(&self) -> Vec<PathBuf> {
                vec![self.0.clone()]
            }
        }
        let dir = std::env::temp_dir().join(format!("stax-roots-{}", std::process::id()));
        let adapters: Vec<Box<dyn SourceAdapter>> = vec![Box::new(Agent(dir.clone()))];
        let mut watcher = notify::recommended_watcher(|_| {}).unwrap();
        let mut roots = Vec::new();
        let mut look = || {
            let new = look_for_roots(&adapters, &mut watcher, &mut roots);
            (new, adapter_for_path(&dir.join("one.jsonl"), &roots))
        };
        assert_eq!(look(), (false, None));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.jsonl"), "").unwrap();
        assert_eq!(look(), (true, Some(0)));
        assert_eq!(look(), (false, Some(0)), "it is watched already");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(look(), (false, None));
    }
}
