//! What `GET /api/etl/status` and `stax etl status` report: whether new sessions
//! are being read, and whether the summaries have everything that was.
//!
//! * `watcher` is who has the [`lock`] and what it says it is doing.
//! * `events_behind` is how many events some summary doesn't have yet.
//! * `marts` are the five summaries that hold costs. The others are filled by the
//!   same refresh.
//! * Every block is zeros on a store without its table: a new store answers.

use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{Map, Value, json};
use stax_core::queries::pytime;
use stax_etl::ingest::lock::{self, Doing, Reader};

use crate::mart_queries::table_exists;

/// How many events the summaries may be behind while one is being read.
pub const EVENTS_IN_FLIGHT: i64 = 100;

/// The five summaries that are shown.
pub const KNOWN_MART_NAMES: [&str; 5] =
    ["daily", "session", "project", "provider_day", "model_day"];

/// `COVERAGE_SAMPLE_LIMIT` — uncovered project ids carried in the payload.
pub const COVERAGE_SAMPLE_LIMIT: i64 = 20;

/// `_MART_TABLES` — mart name → the table its `row_count` comes from.
fn mart_table(name: &str) -> &'static str {
    match name {
        "daily" => "daily_mart",
        "session" => "session_mart",
        "project" => "project_mart",
        "provider_day" => "provider_day_mart",
        _ => "model_day_mart",
    }
}

// ── public entry point ───────────────────────────────────────────────────────

/// The whole report. `data_dir` is where the store and its lock file are; the two
/// jobs are the server's running and last backfill, which a command doesn't have.
///
/// # Errors
/// Any SQLite error. Zeros are for a missing table, not for a broken store.
pub fn assemble_status(
    conn: &Connection,
    data_dir: &Path,
    current_job: Option<Value>,
    last_job: Option<Value>,
) -> rusqlite::Result<Value> {
    let events = events_summary(conn)?;
    let marts = marts_summary(conn)?;
    let coverage = coverage_summary(conn)?;
    let reader = lock::reader(&data_dir.join(lock::FILE_NAME));
    let behind = events_behind(events.max_id, &marts.watermarks);
    let backfill_failed = last_job
        .as_ref()
        .is_some_and(|job| job["status"] == "failed");
    Ok(json!({
        "watcher": watcher_state(reader.as_ref(), marts.last_refresh.as_deref()),
        "marts": marts.value,
        "events": events.value,
        "coverage": coverage,
        "events_behind": behind,
        "health": health(reader.as_ref(), behind, backfill_failed),
        "current_job": current_job,
        "last_job": last_job,
    }))
}

// ── events ───────────────────────────────────────────────────────────────────

/// The `events` block plus the `max_id` [`events_behind`] needs.
#[derive(Debug)]
pub struct EventsSummary {
    /// `{total, max_id, by_provider, by_cost_source}`.
    pub value: Value,
    /// `COALESCE(MAX(id), 0)`.
    pub max_id: i64,
}

/// One `(provider, cost_source, events)` row of the cross-tab.
type CrossTabRow = (Option<String>, Option<String>, i64);

/// The cross-tab as last counted, and how far into the events it reaches.
struct Counted {
    store: String,
    at: Instant,
    max_id: i64,
    rows: Vec<CrossTabRow>,
}

static COUNTED: Mutex<Option<Counted>> = Mutex::new(None);

/// How long a count is added to before it is taken again in full. Re-pricing
/// changes the `cost_source` of events already counted.
const RECOUNT_AFTER: Duration = Duration::from_secs(600);

/// Events per `(provider, cost_source)` up to `max_id`.
///
/// No index covers both columns, so the count reads the whole table, and every
/// open dashboard page polls it each 10 seconds: half a core on an 856,000-event
/// store. Events are only ever appended, so a later poll counts the new ones and
/// adds them.
fn cross_tab(conn: &Connection, max_id: i64) -> rusqlite::Result<Vec<CrossTabRow>> {
    // An in-memory store has no name to remember it by.
    let store = conn.path().filter(|path| !path.is_empty());
    let mut memo = COUNTED.lock().unwrap_or_else(PoisonError::into_inner);
    let (from, mut rows) = match memo.take() {
        Some(last)
            if Some(last.store.as_str()) == store
                && last.max_id <= max_id
                && last.at.elapsed() < RECOUNT_AFTER =>
        {
            let from = (last.max_id, last.at);
            (Some(from), last.rows)
        }
        _ => (None, Vec::new()),
    };
    let mut stmt = conn.prepare_cached(
        "SELECT provider, cost_source, COUNT(*) FROM usage_events \
         WHERE id > ? AND id <= ? GROUP BY provider, cost_source",
    )?;
    let mut added = stmt.query([from.map_or(0, |(id, _)| id), max_id])?;
    while let Some(row) = added.next()? {
        // NULL and non-TEXT are both possible on a store an older writer touched;
        // `r["provider"]` in Python hands back whatever the driver produced and
        // `if prov:` then tests Python truthiness. `None` and `""` are both
        // falsy, and so is the integer `0` — the three collapse to "no key" here.
        let key = (truthy_text(row.get_ref(0)?), truthy_text(row.get_ref(1)?));
        let n: i64 = row.get(2)?;
        match rows
            .iter_mut()
            .find(|row| (&row.0, &row.1) == (&key.0, &key.1))
        {
            Some(row) => row.2 += n,
            None => rows.push((key.0, key.1, n)),
        }
    }
    rows.sort();
    if let Some(store) = store {
        *memo = Some(Counted {
            store: store.to_owned(),
            at: from.map_or_else(Instant::now, |(_, at)| at),
            max_id,
            rows: rows.clone(),
        });
    }
    Ok(rows)
}

/// `_events_summary` — one `GROUP BY provider, cost_source` pass, summed host
/// side.
///
/// The two breakdowns used to be two `GROUP BY` passes and `GROUP BY
/// cost_source` had no index to ride, so it was a full table scan on every 10 s
/// poll (#43). One pass yields a tiny cross-tab; `total` falls out of it, which
/// is why the standalone `COUNT(*)` is gone. Reproduce the fold, not the three
/// scans it replaced.
///
/// # Errors
/// Any SQLite error.
pub fn events_summary(conn: &Connection) -> rusqlite::Result<EventsSummary> {
    if !table_exists(conn, "usage_events")? {
        let mut out = Map::new();
        out.insert("total".to_owned(), Value::from(0));
        out.insert("max_id".to_owned(), Value::from(0));
        out.insert("by_provider".to_owned(), Value::Object(Map::new()));
        out.insert("by_cost_source".to_owned(), Value::Object(Map::new()));
        return Ok(EventsSummary {
            value: Value::Object(out),
            max_id: 0,
        });
    }

    let max_id: i64 = conn.query_row(
        "SELECT COALESCE(MAX(id), 0) AS m FROM usage_events",
        [],
        |r| r.get(0),
    )?;

    let mut total: i64 = 0;
    let mut by_provider = Map::new();
    let mut by_cost_source = Map::new();
    for (provider, cost_source, n) in cross_tab(conn, max_id)? {
        // `total` counts every event, including rows whose provider or
        // cost_source is blank — summed BEFORE the truthiness filters so it stays
        // identical to the `COUNT(*)` it replaced.
        total += n;
        if let Some(key) = provider {
            bump(&mut by_provider, &key, n);
        }
        if let Some(key) = cost_source {
            bump(&mut by_cost_source, &key, n);
        }
    }

    let mut out = Map::new();
    out.insert("total".to_owned(), Value::from(total));
    out.insert("max_id".to_owned(), Value::from(max_id));
    out.insert("by_provider".to_owned(), Value::Object(by_provider));
    out.insert("by_cost_source".to_owned(), Value::Object(by_cost_source));
    Ok(EventsSummary {
        value: Value::Object(out),
        max_id,
    })
}

/// `d[key] = d.get(key, 0) + n` — a `+=` chain over integers (law 3).
fn bump(map: &mut Map<String, Value>, key: &str, n: i64) {
    let previous = map.get(key).and_then(Value::as_i64).unwrap_or(0);
    map.insert(key.to_owned(), Value::from(previous + n));
}

/// `if prov:` — the value as a dict key, or `None` when Python would call it
/// falsy.
fn truthy_text(value: rusqlite::types::ValueRef<'_>) -> Option<String> {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => None,
        ValueRef::Text(bytes) => {
            let text = String::from_utf8_lossy(bytes).into_owned();
            (!text.is_empty()).then_some(text)
        }
        // A numeric provider is not reachable through any writer, but `if prov:`
        // would accept a non-zero one and `dict[int]` would key on it. JSON has
        // no numeric keys, so `json.dumps` stringifies it on the way out —
        // `dumps_http` of the bare scalar is that same rendering, CPython float
        // repr included, and it is the deduped owner of it (law 9).
        ValueRef::Integer(n) => (n != 0).then(|| n.to_string()),
        ValueRef::Real(x) => (x != 0.0).then(|| stax_memory::pyjson::dumps_http(&Value::from(x))),
        ValueRef::Blob(bytes) => {
            (!bytes.is_empty()).then(|| String::from_utf8_lossy(bytes).into_owned())
        }
    }
}

// ── marts ────────────────────────────────────────────────────────────────────

/// The `marts` block plus the watermarks [`events_behind`] looks at.
#[derive(Debug)]
pub struct MartsSummary {
    /// `{mart_name: {watermark, row_count, last_refresh_ts}}`.
    pub value: Value,
    /// One entry per [`KNOWN_MART_NAMES`] member, in that order.
    pub watermarks: Vec<i64>,
    /// When a summary last gained something.
    pub last_refresh: Option<String>,
}

/// `_marts_summary` — all five names, always, zeros where the store has nothing.
///
/// One round trip pulls every `mart_watermark` row (including the three the
/// surface does not render, which are then ignored); the per-mart `COUNT(*)` is
/// separate and guarded by its own table probe.
///
/// # Errors
/// Any SQLite error.
pub fn marts_summary(conn: &Connection) -> rusqlite::Result<MartsSummary> {
    let mut watermarks: Vec<(String, i64, Value)> = Vec::new();
    if table_exists(conn, "mart_watermark")? {
        let mut stmt =
            conn.prepare("SELECT mart_name, last_event_id, last_refresh_ts FROM mart_watermark")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let last_event_id: i64 = row.get(1)?;
            let ts: Option<String> = row.get(2)?;
            watermarks.push((name, last_event_id, ts.map_or(Value::Null, Value::from)));
        }
    }

    let mut out = Map::new();
    let mut folded = Vec::with_capacity(KNOWN_MART_NAMES.len());
    for name in KNOWN_MART_NAMES {
        // `watermarks.get(name, (0, None))` — a dict, so a duplicated
        // `mart_name` would be last-wins. `mart_name` is the PRIMARY KEY, so
        // duplicates cannot arise; `.rev().find()` spells last-wins anyway
        // rather than relying on that.
        let (wm, ts) = watermarks
            .iter()
            .rev()
            .find(|(key, _, _)| key == name)
            .map_or((0, Value::Null), |(_, wm, ts)| (*wm, ts.clone()));

        let table = mart_table(name);
        let row_count: i64 = if table_exists(conn, table)? {
            conn.query_row(&format!("SELECT COUNT(*) AS n FROM {table}"), [], |r| {
                r.get(0)
            })?
        } else {
            0
        };

        let mut block = Map::new();
        block.insert("watermark".to_owned(), Value::from(wm));
        block.insert("row_count".to_owned(), Value::from(row_count));
        block.insert("last_refresh_ts".to_owned(), ts);
        out.insert((*name).to_owned(), Value::Object(block));
        folded.push(wm);
    }

    let last_refresh = watermarks
        .iter()
        .filter_map(|(_, _, ts)| ts.as_str())
        .max()
        .map(str::to_owned);
    Ok(MartsSummary {
        value: Value::Object(out),
        watermarks: folded,
        last_refresh,
    })
}

// ── coverage ─────────────────────────────────────────────────────────────────

/// `_coverage_summary` — how many `projects` rows have no `project_mart` row.
///
/// The counter that made a 91-of-334 gap observable. Lag only compares
/// watermarks, so a project that never produced a `usage_event` is not "behind"
/// — it is absent, and every mart-backed read path silently omits it.
///
/// Three branches, all reproduced: no `projects` table (all zeros), no
/// `project_mart` table (everything uncovered, sample from `projects` directly),
/// and the anti-join. Note the last one issues its sample query **only when
/// `missing`** is non-zero.
///
/// # Errors
/// Any SQLite error.
pub fn coverage_summary(conn: &Connection) -> rusqlite::Result<Value> {
    let block = |projects: i64, with_mart: i64, without: i64, sample: Vec<Value>| {
        let mut out = Map::new();
        out.insert("projects".to_owned(), Value::from(projects));
        out.insert("projects_with_mart".to_owned(), Value::from(with_mart));
        out.insert("projects_without_mart".to_owned(), Value::from(without));
        out.insert(
            "projects_without_mart_sample".to_owned(),
            Value::Array(sample),
        );
        Value::Object(out)
    };

    if !table_exists(conn, "projects")? {
        return Ok(block(0, 0, 0, Vec::new()));
    }

    if !table_exists(conn, "project_mart")? {
        // No mart table at all: every project is uncovered. Note the ORDER OF
        // STATEMENTS — the sample is fetched first and the total second, which
        // is invisible on the wire but is what the reference does.
        let mut stmt = conn.prepare("SELECT id FROM projects ORDER BY id LIMIT ?")?;
        let sample: Vec<Value> = stmt
            .query_map([COVERAGE_SAMPLE_LIMIT], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(Value::from)
            .collect();
        let total: i64 =
            conn.query_row("SELECT COUNT(*) AS n FROM projects", [], |row| row.get(0))?;
        return Ok(block(total, 0, total, sample));
    }

    let (total, covered): (i64, i64) = conn.query_row(
        "SELECT COUNT(*) AS total, COUNT(m.project_id) AS covered \
         FROM projects p LEFT JOIN project_mart m ON m.project_id = p.id",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let missing = (total - covered).max(0);

    let mut sample: Vec<Value> = Vec::new();
    if missing != 0 {
        let mut stmt = conn.prepare(
            "SELECT p.id AS id FROM projects p \
             LEFT JOIN project_mart m ON m.project_id = p.id \
             WHERE m.project_id IS NULL ORDER BY p.id LIMIT ?",
        )?;
        sample = stmt
            .query_map([COVERAGE_SAMPLE_LIMIT], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .map(Value::from)
            .collect();
    }

    Ok(block(total, covered, missing, sample))
}

// ── watcher ──────────────────────────────────────────────────────────────────

/// Who reads new sessions into the store and what it is doing, and when the
/// summaries last gained something.
fn watcher_state(reader: Option<&Reader>, last_refresh: Option<&str>) -> Value {
    let (doing, files_read, files) = match reader.map(|reader| reader.doing) {
        None => (None, None, None),
        Some(Doing::Reading { done, files }) => (Some("reading"), Some(done), Some(files)),
        Some(Doing::Correcting) => (Some("correcting"), None, None),
        Some(Doing::Watching) => (Some("watching"), None, None),
    };
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "whole seconds since a moment of this century"
    )]
    let seconds_since = last_refresh
        .and_then(pytime::parse_iso)
        .map(|at| (pytime::now_micros() as f64 / 1e6 - at).max(0.0) as i64);
    json!({
        "running": reader.is_some(),
        "doing": doing,
        "files_read": files_read,
        "files": files,
        "last_refresh_ts": last_refresh,
        "seconds_since_refresh": seconds_since,
        "lock_held_by": reader.and_then(|reader| reader.pid),
    })
}

/// How many events the summary that is furthest behind doesn't have yet.
fn events_behind(max_event_id: i64, watermarks: &[i64]) -> i64 {
    let least = watermarks.iter().min().copied().unwrap_or(0);
    (max_event_id - least).max(0)
}

/// `"error"`, `"stale"`, `"syncing"` or `"live"`: the last backfill failed,
/// nobody reads new sessions, some are still to come, all is there.
fn health(reader: Option<&Reader>, events_behind: i64, backfill_failed: bool) -> &'static str {
    match reader {
        _ if backfill_failed => "error",
        None => "stale",
        // One that is just being added must not make the status flicker.
        Some(reader) if reader.doing != Doing::Watching || events_behind > EVENTS_IN_FLIGHT => {
            "syncing"
        }
        Some(_) => "live",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use stax_etl::backfill::testdb;

    use super::*;

    /// The stamp `stax-server`'s slot tests produce from their `T0`, kept so
    /// the job blocks below are the ones a real run would carry.
    const T0_ISO: &str = "2026-01-02T00:00:00+00:00";

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("stax-etl-status-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn status(conn: &Connection) -> Value {
        assemble_status(conn, &scratch_dir("empty"), None, None).expect("status")
    }

    /// The poll adds what is new to the last count. It has to be what counting
    /// everything gives, and a store that was rebuilt has to be counted afresh.
    #[test]
    fn a_later_poll_counts_the_new_events_only_and_agrees() {
        let path = scratch_dir("cross-tab").join("store.db");
        let _ = std::fs::remove_file(&path);
        let conn = Connection::open(&path).expect("open");
        conn.execute_batch(testdb::SCHEMA).expect("schema");
        let summary = || events_summary(&conn).expect("events").value;

        testdb::event(&conn, 1, "codex", "unknown");
        testdb::event(&conn, 2, "claude", "rate_card");
        assert_eq!(summary()["by_provider"], json!({"claude": 1, "codex": 1}));

        testdb::event(&conn, 3, "claude", "rate_card");
        testdb::event(&conn, 4, "gemini", "rate_card");
        let later = summary();
        assert_eq!(later["total"], json!(4));
        assert_eq!(
            later["by_provider"],
            json!({"claude": 2, "codex": 1, "gemini": 1})
        );
        assert_eq!(
            later["by_cost_source"],
            json!({"rate_card": 3, "unknown": 1})
        );

        conn.execute_batch("DELETE FROM usage_events")
            .expect("rebuilt");
        testdb::event(&conn, 1, "claude", "rate_card");
        assert_eq!(summary()["total"], json!(1));
    }

    /// A store with none of the ETL tables must answer a complete payload of
    /// zeros, not 500 and not a payload with keys missing.
    #[test]
    fn a_pre_wave_one_store_degrades_to_a_complete_payload_of_zeros() {
        let conn = Connection::open_in_memory().expect("store");
        let body = stax_memory::pyjson::dumps_http(&status(&conn));
        assert_eq!(
            body,
            concat!(
                r#"{"watcher":{"running":false,"doing":null,"files_read":null,"files":null,"#,
                r#""last_refresh_ts":null,"seconds_since_refresh":null,"lock_held_by":null},"#,
                r#""marts":{"daily":{"watermark":0,"row_count":0,"last_refresh_ts":null},"#,
                r#""session":{"watermark":0,"row_count":0,"last_refresh_ts":null},"#,
                r#""project":{"watermark":0,"row_count":0,"last_refresh_ts":null},"#,
                r#""provider_day":{"watermark":0,"row_count":0,"last_refresh_ts":null},"#,
                r#""model_day":{"watermark":0,"row_count":0,"last_refresh_ts":null}},"#,
                r#""events":{"total":0,"max_id":0,"by_provider":{},"by_cost_source":{}},"#,
                r#""coverage":{"projects":0,"projects_with_mart":0,"projects_without_mart":0,"#,
                r#""projects_without_mart_sample":[]},"events_behind":0,"health":"stale","#,
                r#""current_job":null,"last_job":null}"#
            )
        );
    }

    /// The five mart names are rendered in `KNOWN_MART_NAMES` order — the
    /// registry's, not the alphabet's, and not the eight `marts::all()` returns.
    #[test]
    fn the_mart_block_is_five_names_in_registration_order() {
        let conn = testdb::conn();
        let body = status(&conn);
        let names: Vec<&String> = body["marts"]
            .as_object()
            .expect("marts is an object")
            .keys()
            .collect();
        assert_eq!(
            names,
            vec!["daily", "session", "project", "provider_day", "model_day"]
        );
    }

    /// `total` counts rows a breakdown drops. Three events, one with a blank
    /// provider: `total` is 3, `by_provider` sums to 2.
    #[test]
    fn total_counts_the_rows_the_truthiness_filters_drop() {
        let conn = testdb::conn();
        testdb::event(&conn, 1, "claude", "rate_card");
        testdb::event(&conn, 2, "claude", "estimated");
        testdb::event(&conn, 3, "", "");
        let events = events_summary(&conn).expect("events");
        assert_eq!(events.value["total"], Value::from(3));
        assert_eq!(events.value["max_id"], Value::from(3));
        assert_eq!(events.value["by_provider"]["claude"], Value::from(2));
        assert_eq!(
            events.value["by_provider"].as_object().expect("obj").len(),
            1,
            "the blank provider is not a key"
        );
        assert_eq!(
            events.value["by_cost_source"]
                .as_object()
                .expect("obj")
                .len(),
            2
        );
    }

    /// The anti-join, its sample cap, and the "no sample when nothing is
    /// missing" short circuit.
    #[test]
    fn coverage_counts_and_samples_the_projects_no_mart_row_covers() {
        let conn = testdb::conn();
        for id in 1..=25 {
            conn.execute(
                "INSERT INTO projects (id, provider, slug, display_name)
                 VALUES (?, 'claude', 'p' || ?, 'p')",
                rusqlite::params![id, id],
            )
            .expect("project");
        }
        conn.execute(
            "INSERT INTO project_mart (project_id, provider, slug, display_name)
             VALUES (1, 'claude', 'p1', 'p')",
            [],
        )
        .expect("mart row");

        let coverage = coverage_summary(&conn).expect("coverage");
        assert_eq!(coverage["projects"], Value::from(25));
        assert_eq!(coverage["projects_with_mart"], Value::from(1));
        assert_eq!(coverage["projects_without_mart"], Value::from(24));
        let sample = coverage["projects_without_mart_sample"]
            .as_array()
            .expect("array");
        assert_eq!(sample.len(), 20, "COVERAGE_SAMPLE_LIMIT");
        assert_eq!(sample[0], Value::from(2), "id 1 is covered");

        // Cover the rest: the sample query is not issued at all.
        conn.execute(
            "INSERT INTO project_mart (project_id, provider, slug, display_name)
             SELECT id, 'claude', slug, 'p' FROM projects WHERE id > 1",
            [],
        )
        .expect("cover");
        let coverage = coverage_summary(&conn).expect("coverage");
        assert_eq!(coverage["projects_without_mart"], Value::from(0));
        assert_eq!(
            coverage["projects_without_mart_sample"],
            Value::Array(Vec::new())
        );
    }

    /// Who has the lock says how the reading goes.
    #[test]
    fn the_status_says_whether_sessions_are_read_and_how_far() {
        let dir = scratch_dir("reader");
        let conn = testdb::conn();
        for id in 1..=300 {
            testdb::event(&conn, id, "claude", "rate_card");
        }
        for name in KNOWN_MART_NAMES {
            conn.execute(
                "INSERT INTO mart_watermark (mart_name, last_event_id, last_refresh_ts)
                 VALUES (?, 300, '2026-01-01T00:00:00+00:00')",
                [name],
            )
            .expect("watermark");
        }
        let status = || assemble_status(&conn, &dir, None, None).expect("status");

        let body = status();
        assert_eq!(body["health"], "stale", "nobody reads");
        assert_eq!(body["watcher"]["running"], false);
        assert_eq!(
            body["watcher"]["last_refresh_ts"],
            "2026-01-01T00:00:00+00:00"
        );
        assert!(body["watcher"]["seconds_since_refresh"].as_i64() > Some(0));

        let mut lock = lock::acquire(&dir.join(lock::FILE_NAME)).expect("nobody has it");
        let body = status();
        assert_eq!(body["health"], "live");
        assert_eq!(body["watcher"]["running"], true);
        assert_eq!(body["watcher"]["doing"], "watching");
        assert_eq!(body["watcher"]["lock_held_by"], std::process::id());

        lock.say(Doing::Reading { done: 3, files: 9 });
        let body = status();
        assert_eq!(body["health"], "syncing");
        assert_eq!(body["watcher"]["doing"], "reading");
        assert_eq!(body["watcher"]["files_read"], 3);
        assert_eq!(body["watcher"]["files"], 9);
        lock.say(Doing::Correcting);
        assert_eq!(status()["health"], "syncing");
        assert_eq!(status()["watcher"]["files"], Value::Null);

        lock.say(Doing::Watching);
        let behind = |events: i64| {
            conn.execute(
                "UPDATE mart_watermark SET last_event_id = 300 - ? WHERE mart_name = 'daily'",
                [events],
            )
            .expect("watermark");
            let body = status();
            assert_eq!(body["events_behind"], events);
            body["health"].clone()
        };
        assert_eq!(behind(EVENTS_IN_FLIGHT), "live");
        assert_eq!(behind(EVENTS_IN_FLIGHT + 1), "syncing");
    }

    /// The job blocks reach the payload verbatim, and a `failed` one escalates
    /// `health` to `error` even on a perfectly caught-up pipeline.
    ///
    /// The slot machinery that PRODUCES these blocks stayed in the server crate
    /// and is tested there (the single claim, the 409, the destructive 30 s
    /// TTL). What this asserts is the half that moved: the escalation reads
    /// `last_job["status"]`, and both blocks are copied into the payload rather
    /// than re-derived.
    #[test]
    fn a_failed_backfill_block_escalates_health_to_error() {
        let conn = testdb::conn();
        let dir = scratch_dir("jobs");

        let running = json!({
            "job_id": "0123456789abcdef0123456789abcdef",
            "started_at": T0_ISO, "force": true, "status": "running",
        });
        let body = assemble_status(&conn, &dir, Some(running.clone()), None).expect("status");
        assert_eq!(body["current_job"], running);
        assert_eq!(body["last_job"], Value::Null);
        assert_eq!(body["health"], "stale");

        let failed = json!({
            "job_id": "0123456789abcdef0123456789abcdef",
            "started_at": T0_ISO, "force": true, "status": "failed",
            "completed_at": T0_ISO, "error": "boom",
        });
        let body = assemble_status(&conn, &dir, None, Some(failed)).expect("status");
        assert_eq!(body["current_job"], Value::Null);
        assert_eq!(body["last_job"]["error"], Value::from("boom"));
        assert_eq!(body["health"], "error");

        // A COMPLETED job does not escalate — the predicate is on the string,
        // not on the presence of a last job.
        let done = json!({
            "job_id": "0123456789abcdef0123456789abcdef",
            "started_at": T0_ISO, "force": false, "status": "complete",
            "completed_at": T0_ISO,
        });
        let body = assemble_status(&conn, &dir, None, Some(done)).expect("status");
        assert_eq!(body["health"], "stale");
    }
}
