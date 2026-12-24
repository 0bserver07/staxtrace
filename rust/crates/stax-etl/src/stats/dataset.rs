//! Port of `store/queries.py::build_enriched_dataset` (line 323) and
//! `get_project_stats` (line 395) — the store-reading half of the stats path.
//!
//! [`load`] reconstructs the pipeline's `RawEntry` objects out of
//! `messages.raw_json` and runs classify → enrich on them, one message at a
//! time. The rest are the questions the server asks of the result:
//! [`project_stats`], [`project_messages`], [`interaction`], and
//! [`get_project_stats_with`] for the pair `pipeline.process(log_dir)` returned.
//!
//! # The authoritative timestamp
//!
//! Python overwrites `payload["timestamp"]` from the `messages.timestamp`
//! COLUMN whenever the column is non-empty, and the comment there says why:
//! `raw_json` may hold epoch-millis integers from non-Claude adapters, and the
//! aggregator's string-timestamp assumption cannot handle those. That
//! overwrite is reproduced verbatim — without it, every codex/grok project's
//! `daily_stats` would be empty and its session durations zero.
//!
//! # Pricing is injected, not global
//!
//! Python reaches the rate card through module state. Here every caller hands
//! one in. [`default_engine`] is the checked-in manifest with no alias map, no
//! overlay and no price book (DIV-016), for the tests and the parity binary.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;

use super::classifier::RawEntry;
use super::enricher::{Builder, Detail, EnrichedDataset, Interaction, group};
use super::{aggregator, formatter};
use crate::marts::json::loads;
use crate::pricing::{Manifest, PricingEngine};

/// The checked-in rate card, embedded rather than located at run time.
///
/// Every other consumer in this workspace resolves `data/models.toml` from
/// `CARGO_MANIFEST_DIR`, which works for tests and parity binaries and does not
/// work for a shipped server binary that has no source tree beside it.
///
/// The `include_str!` moved to [`crate::pricing::EMBEDDED_MANIFEST`] in wave 10
/// when `stax_reports::pricing` needed the same bytes: one owner per copy, or
/// there are two build-time copies to keep true instead of one.
use crate::pricing::EMBEDDED_MANIFEST;

/// The pricing state a freshly imported `stackunderflow` process is in.
///
/// # Errors
/// When the embedded manifest does not parse, which is a build-time-detectable
/// bug rather than a runtime condition.
pub fn default_engine() -> Result<PricingEngine> {
    let manifest = Manifest::from_str_manifest(EMBEDDED_MANIFEST)
        .map_err(|e| anyhow::anyhow!("parsing the embedded data/models.toml: {e}"))?;
    Ok(PricingEngine::from_manifest(manifest))
}

/// `adapters/claude.py::resolve_legacy_log_dir` — stored path, or claude's
/// legacy slug→dir fallback, claude ONLY.
///
/// A non-claude project with no stored path resolves to `""` (unknown), which
/// consumers treat as "no on-disk dir" and never as cwd. Every project row on
/// the maintainer's store has a NULL `path`, so this fallback is not a corner:
/// it produces `overview.project_path` and, through it,
/// `overview.project_name` and `overview.log_dir_name`.
#[must_use]
pub fn resolve_legacy_log_dir(
    provider: Option<&str>,
    stored_path: Option<&str>,
    slug: &str,
) -> String {
    if let Some(path) = stored_path
        && !path.is_empty()
    {
        return path.to_string();
    }
    // `(provider or "claude") in ("claude", "anthropic")`
    let effective = match provider {
        Some(p) if !p.is_empty() => p,
        _ => "claude",
    };
    if effective != "claude" && effective != "anthropic" {
        return String::new();
    }
    let root = default_projects_root();
    // `str(root / slug)` — an absolute right-hand side replaces the root, which
    // is `pathlib` semantics and not something any real slug triggers.
    if slug.starts_with('/') {
        return slug.to_string();
    }
    format!("{}/{slug}", root.trim_end_matches('/'))
}

/// `adapters/claude.py::default_projects_root` — `_claude_home() / "projects"`.
fn default_projects_root() -> String {
    format!("{}/projects", claude_home())
}

/// `adapters/claude.py::_claude_home` — `CLAUDE_CONFIG_DIR`, else `~/.claude`.
///
/// Reading an environment variable is not the banned operation; *setting* one
/// is (`std::env::set_var`, findings ledger #5). This one has to be read,
/// because the WSL bridge relocates the config dir and every path in the
/// overview block moves with it.
fn claude_home() -> String {
    if let Ok(env) = std::env::var("CLAUDE_CONFIG_DIR") {
        let env = env.trim();
        if !env.is_empty() {
            return stax_core::queries::paths::expanduser(env, None);
        }
    }
    let home = stax_core::queries::paths::home_dir()
        .map(|p| stax_core::queries::paths::path_to_string(&p))
        .unwrap_or_default();
    format!("{}/.claude", home.trim_end_matches('/'))
}

/// How many `raw_json` blobs failed to parse this process.
///
/// Python calls `json.loads` here with **no** `try`, so a poison blob raises
/// and the whole request 500s. This port skips the row and counts it (DIV-064):
/// a store that has one is a store the Python side cannot serve at all, so the
/// two implementations can only be compared where this counter is zero.
#[must_use]
pub fn unparseable_raw_json_count() -> u64 {
    UNPARSEABLE.load(std::sync::atomic::Ordering::Relaxed)
}

static UNPARSEABLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Which messages to read. The default is all of them.
#[derive(Debug, Clone, Copy, Default)]
pub struct Window<'a> {
    /// The first timestamp to read, as the store writes it.
    pub since: Option<&'a str>,
    /// The first timestamp not to.
    pub until: Option<&'a str>,
    /// The lowest `messages.id` to read. The index that finds a session's
    /// messages has their ids, so an earlier one isn't looked at.
    pub first_id: Option<i64>,
}

/// One message, as [`walk`] hands it over.
pub(crate) struct Row<'a> {
    pub(crate) id: i64,
    pub(crate) session_id: &'a str,
    pub(crate) provider: Option<&'a str>,
    pub(crate) timestamp: Option<String>,
    pub(crate) raw_json: Option<String>,
}

/// Hand over a project's messages one at a time, session by session, each
/// session in `seq` order.
///
/// This is the cheap way to read a project. The statement it replaces sorted the
/// project's rows by time, which SQLite does through temp files, and a later
/// form sorted the ids alone and then looked every message up in each monthly
/// partition. Here each partition is asked once per session, and the caller
/// drops what it doesn't need of a message before the next is read.
///
/// The rows come out of time order. Sorting them by timestamp, stably, gives
/// exactly the order `ORDER BY m.timestamp` gave, ties included, because that
/// statement walked the sessions in this order too:
/// [`crate::stats::enricher::Builder::finish_in_time_order`] does it. Checked
/// over a copy of a real store: 586 projects, 1,482,780 messages, 158,686 ties.
/// `session_id` has to stay in the sessions statement for that. Without it the
/// planner walks them by rowid.
///
/// # Errors
/// On any SQLite failure.
pub(crate) fn walk(
    conn: &Connection,
    project_ids: &[i64],
    window: Window<'_>,
    mut visit: impl FnMut(Row<'_>),
) -> rusqlite::Result<()> {
    // `project_id IN (…)` visits the ids in ascending order, once each.
    let mut project_ids = project_ids.to_vec();
    project_ids.sort_unstable();
    project_ids.dedup();

    // The `+` keeps the time terms from choosing the index: a session's
    // messages are few, a month's are not. `seq` is selected because SQLite
    // merges the partitions by it only then, and sorts them otherwise.
    let mut sql =
        "SELECT seq, id, timestamp, raw_json FROM messages WHERE session_fk = ?1".to_owned();
    if window.since.is_some() {
        sql.push_str(" AND +timestamp >= ?2");
    }
    if window.until.is_some() {
        sql.push_str(" AND +timestamp < ?3");
    }
    if window.first_id.is_some() {
        sql.push_str(" AND +id >= ?4");
    }
    sql.push_str(" ORDER BY seq");
    let mut messages = conn.prepare_cached(&sql)?;
    let mut sessions =
        conn.prepare_cached("SELECT id, session_id FROM sessions WHERE project_id = ?")?;
    let mut projects = conn.prepare_cached("SELECT provider FROM projects WHERE id = ?")?;

    for project_id in project_ids {
        let provider: Option<Option<String>> =
            projects.query_row([project_id], |r| r.get(0)).optional()?;
        let Some(provider) = provider else { continue };
        let found: Vec<(i64, Option<String>)> = sessions
            .query_map([project_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (session_fk, session_id) in found {
            messages.raw_bind_parameter(1, session_fk)?;
            if let Some(since) = window.since {
                messages.raw_bind_parameter(2, since)?;
            }
            if let Some(until) = window.until {
                messages.raw_bind_parameter(3, until)?;
            }
            if let Some(first_id) = window.first_id {
                messages.raw_bind_parameter(4, first_id)?;
            }
            let mut rows = messages.raw_query();
            while let Some(r) = rows.next()? {
                visit(Row {
                    id: r.get(1)?,
                    session_id: session_id.as_deref().unwrap_or_default(),
                    provider: provider.as_deref(),
                    timestamp: r.get(2)?,
                    raw_json: r.get(3)?,
                });
            }
        }
    }
    Ok(())
}

/// How many messages the sessions of these projects say they have, to size a
/// dataset by. Zero when it can't be told: the count is only a hint.
pub(crate) fn expected(conn: &Connection, project_ids: &[i64]) -> usize {
    project_ids
        .iter()
        .filter_map(|id| {
            conn.query_row(
                "SELECT COALESCE(SUM(message_count), 0) FROM sessions WHERE project_id = ?",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .ok()
        })
        .filter_map(|n| usize::try_from(n).ok())
        .sum()
}

/// The entry a stored message stands for.
///
/// The authoritative clean timestamp lives in the column. Python's
/// `if r["timestamp"]:` is a truthiness check, so an empty string leaves the
/// payload's own alone.
pub(crate) fn entry(
    mut payload: Value,
    timestamp: Option<&str>,
    session_id: &str,
    provider: Option<&str>,
) -> RawEntry {
    if let Some(ts) = timestamp.filter(|ts| !ts.is_empty())
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("timestamp".to_string(), Value::String(ts.to_string()));
    }
    RawEntry {
        payload,
        session_id: session_id.to_string(),
        // `provider=r["provider"] or "anthropic"`
        provider: match provider {
            Some(p) if !p.is_empty() => p.to_string(),
            _ => "anthropic".to_string(),
        },
    }
}

/// The projects' messages inside `window`, in time order, keeping what `detail`
/// asks for. `store/queries.py::build_enriched_dataset`, a row at a time.
///
/// # Errors
/// On any SQLite failure. Python lets those propagate too.
pub fn load(
    conn: &Connection,
    project_ids: &[i64],
    detail: Detail,
    window: Window<'_>,
) -> Result<EnrichedDataset> {
    let expected = match window {
        Window {
            since: None,
            until: None,
            first_id: None,
        } => expected(conn, project_ids),
        _ => 0,
    };
    let mut builder = Builder::with_capacity(detail, expected);
    walk(conn, project_ids, window, |row| {
        let Some(payload) = loads(row.raw_json.as_deref()) else {
            UNPARSEABLE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        };
        let timestamp = row.timestamp.as_deref();
        let entry = entry(payload, timestamp, row.session_id, row.provider);
        builder.push_row(row.id, timestamp, entry);
    })
    .context("reading the project's messages")?;
    Ok(builder.finish_in_time_order())
}

/// The first project's log folder, or `None` for the two cases Python returns
/// `(None, "")` for: an empty id list, and a first id that names no project.
fn log_dir(conn: &Connection, project_ids: &[i64]) -> Option<String> {
    let (path, slug, provider): (Option<String>, String, Option<String>) = conn
        .query_row(
            "SELECT path, slug, provider FROM projects WHERE id = ?",
            [project_ids.first()?],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok()?;
    Some(resolve_legacy_log_dir(
        provider.as_deref(),
        path.as_deref(),
        &slug,
    ))
}

/// `store/queries.py::get_project_stats` — `(messages, statistics)`.
///
/// `tz_offset` is in minutes and is **added** to each timestamp's wall clock,
/// which is Python's sign convention and deliberately not the one the React
/// client thinks it is sending (spec §6b).
///
/// A missing project returns `([], {})`, exactly as Python does.
///
/// Every message of the projects is in memory for this. Callers that want one
/// half use [`project_stats`] or [`project_messages`].
///
/// # Errors
/// On a SQLite failure.
pub fn get_project_stats_with(
    conn: &Connection,
    project_ids: &[i64],
    tz_offset: i64,
    engine: &PricingEngine,
) -> Result<(Vec<Value>, Value)> {
    let Some(log_dir) = log_dir(conn, project_ids) else {
        return Ok((Vec::new(), Value::Object(serde_json::Map::new())));
    };
    let dataset = load(conn, project_ids, Detail::Full, Window::default())?;
    let stats = aggregator::summarise(&dataset, &log_dir, tz_offset, engine);
    Ok((formatter::to_dicts(dataset, None), stats))
}

/// The statistics half of [`get_project_stats_with`], without holding the text
/// of the messages.
///
/// # Errors
/// On a SQLite failure.
pub fn project_stats(
    conn: &Connection,
    project_ids: &[i64],
    tz_offset: i64,
    engine: &PricingEngine,
) -> Result<Value> {
    let Some(log_dir) = log_dir(conn, project_ids) else {
        return Ok(Value::Object(serde_json::Map::new()));
    };
    let dataset = load(conn, project_ids, Detail::Stats, Window::default())?;
    Ok(aggregator::summarise(&dataset, &log_dir, tz_offset, engine))
}

/// The message half of [`get_project_stats_with`].
///
/// # Errors
/// On a SQLite failure.
pub fn project_messages(conn: &Connection, project_ids: &[i64]) -> Result<Vec<Value>> {
    if log_dir(conn, project_ids).is_none() {
        return Ok(Vec::new());
    }
    let dataset = load(conn, project_ids, Detail::Full, Window::default())?;
    Ok(formatter::to_dicts(dataset, None))
}

/// One command with everything it set off, by its interaction id.
///
/// The projects are read once to find which messages belong to it, and those
/// alone are then read in full. The dataset returned holds only them. `None`
/// when no command has that id.
///
/// # Errors
/// On a SQLite failure.
pub fn interaction(
    conn: &Connection,
    project_ids: &[i64],
    interaction_id: &str,
) -> Result<Option<(EnrichedDataset, Interaction)>> {
    let found = load(conn, project_ids, Detail::Lean, Window::default())?;
    // Every prompt with this id, not only the one kept: a repeated prompt lends
    // its tools to the one that is.
    let mut wanted: Vec<usize> = group(&found.records)
        .into_iter()
        .filter(|ix| ix.interaction_id == interaction_id)
        .flat_map(|ix| {
            std::iter::once(ix.command)
                .chain(ix.responses)
                .chain(ix.tool_results)
        })
        .collect();
    wanted.sort_unstable();

    let mut builder = Builder::with_capacity(Detail::Full, wanted.len());
    let mut message =
        conn.prepare_cached("SELECT timestamp, raw_json FROM messages WHERE id = ?")?;
    for record in wanted.into_iter().map(|i| &found.records[i]) {
        let row: Option<(Option<String>, Option<String>)> = message
            .query_row([record.row_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((timestamp, raw_json)) = row else {
            continue;
        };
        if let Some(payload) = loads(raw_json.as_deref()) {
            let timestamp = timestamp.as_deref();
            builder.push(entry(
                payload,
                timestamp,
                &record.session_id,
                Some(&record.provider),
            ));
        }
    }
    let dataset = builder.finish();
    let ix = dataset
        .interactions
        .iter()
        .find(|ix| ix.interaction_id == interaction_id)
        .cloned();
    Ok(ix.map(|ix| (dataset, ix)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats_of(conn: &Connection, ids: &[i64]) -> (Vec<Value>, Value) {
        get_project_stats_with(conn, ids, 0, &default_engine().unwrap()).unwrap()
    }

    #[test]
    fn the_embedded_manifest_is_the_one_on_disk() {
        // Not a tautology: it catches an `include_str!` path that silently
        // resolves to some other TOML, and it catches the manifest gaining a
        // construct `toml_lite` cannot read.
        let engine = default_engine().expect("the checked-in models.toml parses");
        let on_disk =
            PricingEngine::from_manifest_path(&crate::pricing::test_support::manifest_path())
                .expect("loads");
        let tokens = crate::pricing::RawTokens::canonical(1_000, 1_000, 1_000, 1_000);
        for model in ["claude-opus-4-8", "claude-sonnet-4-5", "gpt-5"] {
            let a = engine.compute_cost(&tokens, model, "anthropic", "standard", None);
            let b = on_disk.compute_cost(&tokens, model, "anthropic", "standard", None);
            assert!(
                (a.total_cost - b.total_cost).abs() < f64::EPSILON,
                "{model} priced differently from the embedded manifest"
            );
        }
    }

    #[test]
    fn the_claude_fallback_applies_to_claude_and_anthropic_only() {
        assert_eq!(
            resolve_legacy_log_dir(Some("codex"), Some("/stored"), "slug"),
            "/stored"
        );
        assert_eq!(resolve_legacy_log_dir(Some("codex"), None, "slug"), "");
        assert_eq!(resolve_legacy_log_dir(Some("cursor"), Some(""), "slug"), "");
        for provider in [None, Some(""), Some("claude"), Some("anthropic")] {
            let out = resolve_legacy_log_dir(provider, None, "-Users-x-proj");
            assert!(
                out.ends_with("/projects/-Users-x-proj"),
                "{provider:?} → {out}"
            );
        }
    }

    #[test]
    fn an_empty_id_list_is_the_none_case() {
        let conn = Connection::open_in_memory().expect("in-memory db");
        let (messages, stats) = stats_of(&conn, &[]);
        assert!(messages.is_empty());
        assert_eq!(stats, Value::Object(serde_json::Map::new()));
    }

    #[test]
    fn a_missing_project_returns_the_empty_pair() {
        let conn = Connection::open_in_memory().expect("in-memory db");
        conn.execute_batch(
            "CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT, slug TEXT, provider TEXT);",
        )
        .expect("schema");
        let (messages, stats) = stats_of(&conn, &[404]);
        assert!(messages.is_empty());
        assert_eq!(stats, Value::Object(serde_json::Map::new()));
    }

    #[test]
    fn the_column_timestamp_overwrites_the_payload_one() {
        let conn = Connection::open_in_memory().expect("in-memory db");
        conn.execute_batch(
            "CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT, slug TEXT, provider TEXT);
             CREATE TABLE sessions (id INTEGER PRIMARY KEY, project_id INTEGER, session_id TEXT);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, session_fk INTEGER,
                                    seq INTEGER, timestamp TEXT, raw_json TEXT);
             INSERT INTO projects VALUES (1, '/logs/proj', 'proj', 'codex');
             INSERT INTO sessions VALUES (1, 1, 'sess-a');
             -- raw_json carries epoch millis; the column carries the real thing.
             INSERT INTO messages VALUES (1, 1, 0, '2026-03-04T05:06:07+00:00',
                 '{\"type\": \"human\", \"timestamp\": 1763189610900,
                   \"message\": {\"content\": \"hi\"}}');",
        )
        .expect("fixture");
        assert_eq!(log_dir(&conn, &[1]).as_deref(), Some("/logs/proj"));
        let ds = load(&conn, &[1], Detail::Full, Window::default()).expect("query runs");
        assert_eq!(ds.records[0].timestamp, "2026-03-04T05:06:07+00:00");
        assert_eq!(&*ds.records[0].provider, "codex");

        let (messages, stats) = stats_of(&conn, &[1]);
        assert_eq!(messages.len(), 1);
        assert_eq!(
            stats["daily_stats"]
                .as_object()
                .expect("object")
                .keys()
                .collect::<Vec<_>>(),
            vec!["2026-03-04"]
        );
        assert_eq!(stats["overview"]["project_path"], "/logs/proj");
        assert_eq!(stats["overview"]["log_dir_name"], "proj");
        assert_eq!(stats["overview"]["project_name"], "Unknown Project");
    }

    /// A store whose `messages` is the real shape, a view over monthly tables.
    fn partitioned(rows: &[(i64, i64, i64, Option<&str>, Value)]) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE projects (id INTEGER PRIMARY KEY, path TEXT, slug TEXT, provider TEXT);
             CREATE TABLE sessions (id INTEGER PRIMARY KEY, project_id INTEGER, session_id TEXT,
                                    message_count INTEGER);
             CREATE UNIQUE INDEX by_name ON sessions(project_id, session_id);
             INSERT INTO projects VALUES (1, '/p', 'p', 'claude'), (2, '/p', 'p', 'codex');
             INSERT INTO sessions VALUES (10, 1, 'zeta', 3), (11, 1, 'alpha', 3), (20, 2, 'c', 1);",
        )
        .unwrap();
        for month in ["202608", "202609", "unknown"] {
            c.execute_batch(&format!(
                "CREATE TABLE messages_{month} (id INTEGER PRIMARY KEY, session_fk INTEGER,
                    seq INTEGER, timestamp TEXT, raw_json TEXT);
                 CREATE INDEX seq_{month} ON messages_{month}(session_fk, seq);"
            ))
            .unwrap();
        }
        c.execute_batch(
            "CREATE VIEW messages AS SELECT * FROM messages_202608 UNION ALL
             SELECT * FROM messages_202609 UNION ALL SELECT * FROM messages_unknown;",
        )
        .unwrap();
        for (id, session, seq, time, payload) in rows {
            let month = match time {
                Some(t) if t.starts_with("2026-08") => "202608",
                Some(t) if t.starts_with("2026-09") => "202609",
                _ => "unknown",
            };
            c.execute(
                &format!("INSERT INTO messages_{month} VALUES (?, ?, ?, ?, ?)"),
                rusqlite::params![id, session, seq, time, payload.to_string()],
            )
            .unwrap();
        }
        c
    }

    fn says(role: &str, text: &str) -> Value {
        serde_json::json!({"type": if role == "user" { "human" } else { role },
                           "message": {"role": role, "content": text}})
    }

    #[test]
    fn rows_come_back_in_the_order_the_sort_gave() {
        let same = Some("2026-09-01T00:00:00");
        let c = partitioned(&[
            (1, 10, 0, same, says("user", "a")),
            (2, 11, 0, same, says("user", "b")),
            (3, 11, 1, same, says("assistant", "c")),
            (4, 10, 1, Some("2026-08-31T00:00:00"), says("user", "d")),
            (5, 11, 2, None, says("user", "e")),
            (6, 10, 2, Some(""), says("user", "f")),
            (7, 20, 0, same, says("user", "g")),
        ]);
        let sorted: Vec<i64> = c
            .prepare(
                "SELECT m.id, s.session_id, m.timestamp, p.provider FROM messages m \
                 JOIN sessions s ON s.id = m.session_fk JOIN projects p ON p.id = s.project_id \
                 WHERE s.project_id IN (2, 1) ORDER BY m.timestamp",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let ds = load(&c, &[2, 1], Detail::Lean, Window::default()).unwrap();
        let loaded: Vec<i64> = ds.records.iter().map(|r| r.row_id).collect();
        assert_eq!(loaded, sorted);
        assert_eq!(loaded, [5, 6, 4, 2, 3, 1, 7], "NULL, empty, then by time");
    }

    #[test]
    fn a_window_takes_its_first_moment_and_not_its_last() {
        let day = |d: i64| format!("2026-09-0{d}T00:00:00");
        let days: Vec<String> = (1..=4).map(day).collect();
        let c = partitioned(
            &(0..4)
                .map(|i| (i, 10, i, Some(&*days[i as usize]), says("user", "x")))
                .collect::<Vec<_>>(),
        );
        let ids = |since, until| -> Vec<i64> {
            let ds = load(
                &c,
                &[1],
                Detail::Stats,
                Window {
                    since,
                    until,
                    first_id: None,
                },
            )
            .unwrap();
            ds.records.iter().map(|r| r.row_id).collect()
        };
        assert_eq!(ids(Some(&*days[1]), Some(&*days[3])), [1, 2]);
        assert_eq!(ids(None, Some(&*days[1])), [0]);
        assert_eq!(ids(Some(&*days[2]), None), [2, 3]);
    }

    #[test]
    fn a_command_is_read_back_whole_with_the_tools_its_repeat_lent_it() {
        let reply = |id: &str, tool: &str| {
            serde_json::json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "text", "text": "on it"},
                {"type": "tool_use", "id": id, "name": tool, "input": {"path": id}}]}})
        };
        let at = Some("2026-09-01T00:00:00");
        let c = partitioned(&[
            (1, 11, 0, at, says("user", "ask")),
            (2, 11, 1, at, reply("a", "Read")),
            (3, 11, 2, at, says("user", "ask")),
            (4, 11, 3, at, reply("b", "Edit")),
            (5, 11, 4, at, says("assistant", "done")),
            (
                6,
                11,
                5,
                Some("2026-09-02T00:00:00"),
                says("user", "another"),
            ),
        ]);
        let all = load(&c, &[1], Detail::Full, Window::default()).unwrap();
        let want = &all.interactions[0];
        let (ds, got) = interaction(&c, &[1], &want.interaction_id)
            .unwrap()
            .expect("the command exists");
        let texts = |ds: &EnrichedDataset, ix: &Interaction| -> Vec<String> {
            let of = |i: &usize| ds.records[*i].content.clone();
            std::iter::once(&ix.command)
                .chain(&ix.responses)
                .map(of)
                .collect()
        };
        assert_eq!(texts(&ds, &got), texts(&all, want));
        assert_eq!(got.tools_used, want.tools_used, "inputs and all");
        assert_eq!(got.tools_used.len(), 2);
        assert_eq!(
            ds.records.len(),
            5,
            "the other command was not read in full"
        );
        assert!(interaction(&c, &[1], "nope").unwrap().is_none());
    }

    #[test]
    fn the_statistics_do_not_miss_what_was_not_kept() {
        let long = format!("please {}", "look into it ".repeat(20));
        let tool = |id: &str, name: &str, input: Value| {
            serde_json::json!({"type": "assistant", "message": {"role": "assistant",
                "model": "claude-opus-4-8", "usage": {"input_tokens": 9, "output_tokens": 7},
                "content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}})
        };
        let failed = |id: &str, text: &str| {
            serde_json::json!({"type": "human", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": id, "is_error": true, "content": text}]}})
        };
        let bash = |cmd: &str| serde_json::json!({ "command": cmd });
        let lines = vec![
            says("user", &long),
            tool("1", "Bash", bash("rg needle src")),
            failed("1", "Error: rg is not installed"),
            tool("2", "Bash", bash("cargo build")),
            says("user", "failed again?"),
            tool("3", "Grep", serde_json::json!({"pattern": "x"})),
            failed("3", "  failed to read"),
            says("assistant", "API Error: Request was aborted."),
            says("user", "[Request interrupted by user]"),
            says("user", "/review"),
            tool("4", "Bash", serde_json::json!("not an object")),
            says("assistant", "Error: this is only a sentence"),
        ];
        let times: Vec<String> = (0..lines.len())
            .map(|i| format!("2026-09-01T00:00:{i:02}"))
            .collect();
        let c = partitioned(
            &lines
                .into_iter()
                .enumerate()
                .map(|(i, line)| (i as i64, 10, i as i64, Some(&*times[i]), line))
                .collect::<Vec<_>>(),
        );
        let engine = default_engine().unwrap();
        let (_, whole) = get_project_stats_with(&c, &[1], 0, &engine).unwrap();
        let light = project_stats(&c, &[1], 0, &engine).unwrap();
        for (section, value) in whole.as_object().unwrap() {
            assert_eq!(&light[section], value, "{section}");
        }
        assert_eq!(whole["error_cost"]["errors_by_tool"]["Bash"], 1);
        let commands = &whole["user_interactions"]["command_details"];
        assert_eq!(commands[0]["search_tools_used"], 1);
        assert_eq!(commands[0]["user_message"], *long);
    }
}
