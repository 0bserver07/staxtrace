//! Port of `project.py`'s second pass — `_refresh_message_dims` and the two
//! counters it drives. This is the hard half of the mart layer.
//!
//! `usage_events` is assistant-only (the normalizers skip non-billable rows),
//! so the token/cost totals in `project_mart` cannot see user turns, tool-result
//! turns, or commands. The Overview's User / Assistant / Tool-Use / Tool-Results
//! cards, the Commands KPI, and the v023 cache / interruption / error rates all
//! need those, so twelve extra columns are materialised straight off the
//! project's `messages.raw_json` — running the **same** classifier + enricher +
//! `aggregator._command_analysis` the full pipeline runs, which is why the
//! counts equal `get_project_stats` (the Python suite's equivalence tests pin
//! it).
//!
//! # This is where DIV-002 lands in a column
//!
//! The classifier's fall-through sends every unplaceable entry to `"assistant"`.
//! On the maintainer's store that is 5,656 legacy-history user turns counted as
//! assistant messages, and it is *also* why 57 of 243 events-backed rows report
//! `total_commands = 0`. Cent-exact mart parity means reproducing both numbers
//! exactly (§6b divergence 2), so nothing here rounds the corner off.
//!
//! # Only what is new is read again
//!
//! `project_mart` and `command_day_mart` are both counted from a project's
//! messages, and both used to read all of them each time the project gained
//! one. On a machine where agents work all day that was 157,000 messages, twice,
//! for a few hundred new ones. [`totals`] counts a project whole once and
//! remembers what everything up to some message added up to ([`Settled`]). After
//! that it reads from that message on, as long as nothing arrived from before it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Result;
use rusqlite::Connection;

use super::command;
use super::watermark::{get_watermark, set_watermark};
use crate::stats::dataset::{Row, Window, expected, walk};
use crate::stats::enricher::{Builder, Detail, Record};
use crate::stats::pytext::{py_char_prefix, py_json_dumps_counter};

/// How many of a project's latest messages to read again each time, at least.
/// Messages arrive a little out of order when several sessions run at once, and
/// one from before the settled ones costs a whole count.
const KEEP: usize = 5_000;

/// What a run of a project's messages adds up to.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Totals {
    /// `overview.message_types["user"]`.
    user: i64,
    /// `overview.message_types["assistant"]`.
    assistant: i64,
    /// Assistant records carrying `tool_use` blocks.
    tool_use: i64,
    /// Records carrying a `tool_result` block, of *any* kind.
    tool_result: i64,
    /// `user_interactions.user_commands_analyzed`: real user turns, neither a
    /// tool's result nor an interruption.
    commands: i64,
    /// The commands of each day that had any, by the first ten characters of
    /// the message's timestamp. Untimed ones are in `commands` only.
    pub(super) days: BTreeMap<String, i64>,
    /// `len(EnrichedDataset.records)` — the all-kinds record count `errors.rate`
    /// divides by. Distinct from `total_messages`, which is billable events.
    records: i64,
    /// `_ErrorsCollector.by_category`, in order of first occurrence: that is
    /// the order `json.dumps` writes a `Counter` in.
    errors: Vec<(String, i64)>,
    /// Commands whose reply the user cut short.
    interrupted: i64,
    /// Tools called for the commands.
    command_tools: i64,
    /// Replies of the model to the commands.
    command_steps: i64,
    /// The sessions that are at a command, and whether nothing has said yet that
    /// its reply was cut short.
    at: BTreeMap<Arc<str>, bool>,
}

impl Totals {
    /// Count the next record in time order.
    fn tally(&mut self, record: &Record) {
        self.records += 1;
        if record.has_tool_result {
            self.tool_result += 1;
        }
        if record.kind == "user" {
            self.user += 1;
        } else if record.kind == "assistant" {
            self.assistant += 1;
            if !record.tools.is_empty() {
                self.tool_use += 1;
            }
        }
        if record.is_prompt() {
            self.tally_prompt(record);
        } else if record.kind == "assistant"
            && let Some(open) = self.at.get_mut(&record.session_id)
        {
            self.command_steps += 1;
            self.command_tools += i64::try_from(record.tools.len()).unwrap_or(i64::MAX);
            if record.is_aborted() && std::mem::take(open) {
                self.interrupted += 1;
            }
        }
        if record.is_error {
            // `rec.error_category or "Other"` — falsy includes the empty string.
            let category = record.error_category.as_deref().filter(|c| !c.is_empty());
            self.count_error(category.unwrap_or("Other"));
        }
    }

    fn tally_prompt(&mut self, record: &Record) {
        if record.content_is_interrupt {
            // The agent's note, in the user's name.
            if self.at.remove(&record.session_id) == Some(true) {
                self.interrupted += 1;
            }
            return;
        }
        self.commands += 1;
        self.at.insert(Arc::clone(&record.session_id), true);
        if record.is_timed() {
            let day = py_char_prefix(&record.timestamp, 10);
            *self.days.entry(day.to_owned()).or_default() += 1;
        }
    }

    fn count_error(&mut self, category: &str) {
        match self.errors.iter_mut().find(|(known, _)| known == category) {
            Some((_, count)) => *count += 1,
            None => self.errors.push((category.to_owned(), 1)),
        }
    }

    fn errors_total(&self) -> i64 {
        self.errors.iter().map(|(_, n)| n).sum()
    }
}

/// A project's totals up to some message.
#[derive(Debug, Clone)]
struct Settled {
    totals: Totals,
    /// The message's time. It and everything later is not in `totals`.
    from: String,
    /// The lowest id of a message not in `totals`.
    first_id: i64,
    /// The highest id the project had, and how many messages up to it.
    last_id: i64,
    messages: i64,
}

impl Settled {
    /// Whether the project still has the messages it had, and has gained none
    /// from before the cut. Messages are only ever added, with a higher id each
    /// time, but a file can be read late, and a session can change projects.
    fn holds(&self, conn: &Connection, project_id: i64) -> Result<bool> {
        let mut sessions = conn.prepare_cached("SELECT id FROM sessions WHERE project_id = ?")?;
        let mut had =
            conn.prepare_cached("SELECT COUNT(*) FROM messages WHERE session_fk = ? AND +id <= ?")?;
        let mut late = conn.prepare_cached(
            "SELECT 1 FROM messages WHERE session_fk = ? AND +id > ? AND +timestamp <= ? LIMIT 1",
        )?;
        let mut messages = 0;
        let mut rows = sessions.query([project_id])?;
        while let Some(row) = rows.next()? {
            let session: i64 = row.get(0)?;
            if late.exists(rusqlite::params![session, self.last_id, self.from])? {
                return Ok(false);
            }
            messages += had.query_row([session, self.last_id], |r| r.get::<_, i64>(0))?;
        }
        Ok(messages == self.messages)
    }
}

/// The [`Settled`] totals of the projects this process has counted, by store and
/// project. A few kilobytes each.
static SETTLED: Mutex<BTreeMap<(String, i64), Settled>> = Mutex::new(BTreeMap::new());

fn remembered() -> MutexGuard<'static, BTreeMap<(String, i64), Settled>> {
    SETTLED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The project's totals as of now.
///
/// The first call in a process reads all of its messages, one at a time: each
/// payload is parsed, reduced to a lean record and dropped before the next is
/// read. The ignored tests below are the proof that later calls, which read the
/// last few thousand, give the same numbers.
///
/// # Errors
/// On any SQLite failure.
pub(super) fn totals(conn: &Connection, project_id: i64) -> Result<Totals> {
    // A store in memory has no path to know it by.
    let key = conn
        .path()
        .filter(|path| !path.is_empty())
        .map(|path| (path.to_owned(), project_id));
    let settled = key.as_ref().and_then(|key| remembered().remove(key));
    let (totals, settled) = count(conn, project_id, settled, KEEP)?;
    if let Some((key, settled)) = key.zip(settled) {
        remembered().insert(key, settled);
    }
    Ok(totals)
}

/// The project's totals, and what to settle for next time.
fn count(
    conn: &Connection,
    project_id: i64,
    settled: Option<Settled>,
    keep: usize,
) -> Result<(Totals, Option<Settled>)> {
    // One snapshot for the check and the read: a message stored between the two
    // would be missed by both.
    let snapshot = conn.is_autocommit().then(|| conn.unchecked_transaction());
    let _snapshot = snapshot.transpose()?;

    let settled = match settled {
        Some(settled) if settled.holds(conn, project_id)? => Some(settled),
        _ => None,
    };
    let (window, room) = match &settled {
        Some(settled) => (
            Window {
                since: Some(&settled.from),
                until: None,
                first_id: Some(settled.first_id),
            },
            keep,
        ),
        None => (Window::default(), expected(conn, &[project_id])),
    };
    let known = settled.as_ref().map(|settled| settled.last_id);
    let mut last_id = known.unwrap_or_default();
    let mut messages = settled.as_ref().map_or(0, |settled| settled.messages);
    let mut records = Builder::with_capacity(Detail::Lean, room);
    walk(conn, &[project_id], window, |row| {
        if known.is_none_or(|known| row.id > known) {
            messages += 1;
        }
        last_id = last_id.max(row.id);
        push(conn, &mut records, row)
    })?;

    let records = records.in_time_order();
    let mut totals = settled
        .as_ref()
        .map(|settled| settled.totals.clone())
        .unwrap_or_default();
    let at = cut(&records, keep);
    for record in &records[..at.unwrap_or_default()] {
        totals.tally(record);
    }
    let rest = &records[at.unwrap_or_default()..];
    let settled = match (at, settled) {
        (Some(_), _) => Some(Settled {
            totals: totals.clone(),
            from: rest[0].timestamp.clone(),
            first_id: rest.iter().map(|r| r.row_id).min().unwrap_or_default(),
            last_id,
            messages,
        }),
        (None, settled) => settled.map(|settled| Settled {
            last_id,
            messages,
            ..settled
        }),
    };
    for record in rest {
        totals.tally(record);
    }
    Ok((totals, settled))
}

/// The last record with `keep` records after it that is the first of its time,
/// and that no reply from before it goes on after.
///
/// `None` when a row without a time of its own took one from its payload: such
/// a record isn't where its time says it is.
fn cut(records: &[Record], keep: usize) -> Option<usize> {
    let end = records.len().checked_sub(keep)?;
    let mut at = None;
    let mut ended = "";
    for (i, record) in records[..end].iter().enumerate() {
        if i > 0 && *ended < *record.timestamp {
            at = Some(i);
        }
        ended = ended.max(record.ended());
    }
    let at = at?;
    records
        .iter()
        .all(|r| r.is_timed() || r.timestamp.is_empty())
        .then_some(at)
}

/// `project._refresh_message_dims` — recompute and store the dims for each id.
///
/// Callers pass only ids they just wrote a row for (the events pass or the
/// coverage seed), so the UPDATE always matches; an id that somehow has no row
/// is a silent no-op rather than an error.
pub fn refresh_message_dims(conn: &Connection, project_ids: &[i64]) -> Result<()> {
    let mut update = conn.prepare(
        "UPDATE project_mart SET \
         total_user_messages = ?, \
         total_assistant_messages = ?, \
         total_tool_use_messages = ?, \
         total_tool_result_messages = ?, \
         total_commands = ?, \
         total_records = ?, \
         total_errors = ?, \
         errors_by_category = ?, \
         total_commands_followed_by_interruption = ?, \
         total_command_tools = ?, \
         total_command_steps = ? \
         WHERE project_id = ?",
    )?;

    for pid in project_ids {
        let t = totals(conn, *pid)?;
        update.execute(rusqlite::params![
            t.user,
            t.assistant,
            t.tool_use,
            t.tool_result,
            t.commands,
            t.records,
            t.errors_total(),
            py_json_dumps_counter(&t.errors),
            t.interrupted,
            t.command_tools,
            t.command_steps,
            pid,
        ])?;
    }
    Ok(())
}

/// Which way of reading a message the stored counts come from. Raise it when
/// that changes, and every project is counted again, once.
const READING: i64 = 3;

/// The row of `mart_watermark` with the [`READING`] of a store.
const COUNTED_BY: &str = "message_counts";

/// Take note that every project was counted by this [`READING`].
pub(super) fn all_counted(conn: &Connection, now: &str) -> Result<()> {
    set_watermark(conn, COUNTED_BY, READING, now)
}

/// Count every project's messages again if they were last counted by a build that
/// read them differently. Returns whether there was a need to.
///
/// # Errors
/// Any SQLite error. The next call starts over, as it does after a stop.
pub(crate) fn recount_if_read_differently(
    conn: &Connection,
    now: &str,
    keep_going: &dyn Fn() -> bool,
) -> Result<bool> {
    if get_watermark(conn, COUNTED_BY)? == READING {
        return Ok(false);
    }
    let projects: Vec<i64> = conn
        .prepare("SELECT project_id FROM project_mart")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for project_id in projects {
        if !keep_going() {
            return Ok(true);
        }
        refresh_message_dims(conn, &[project_id])?;
        command::recount_days(conn, project_id)?;
        correct_starts(conn, project_id)?;
    }
    all_counted(conn, now)?;
    Ok(true)
}

/// Set when the project's sessions began. Early builds took the end of what they
/// read first for the beginning, so those sessions seem to have lasted no time.
fn correct_starts(conn: &Connection, project_id: i64) -> Result<()> {
    let sessions: Vec<i64> = conn
        .prepare_cached("SELECT id FROM sessions WHERE project_id = ?")?
        .query_map([project_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut first = conn.prepare_cached(FIRST_TS_SQL)?;
    let mut correct = conn
        .prepare_cached("UPDATE sessions SET first_ts = ?2 WHERE id = ?1 AND first_ts IS NOT ?2")?;
    for session in sessions {
        let began: Option<String> = first.query_row([session], |row| row.get(0))?;
        if began.is_some() {
            correct.execute(rusqlite::params![session, began])?;
        }
    }
    Ok(())
}

const FIRST_TS_SQL: &str =
    "SELECT MIN(timestamp) FROM messages WHERE session_fk = ? AND timestamp <> ''";

/// Add a row's record. A message without a line of its own counts as a reply; a
/// line that can't be read counts for nothing.
fn push(conn: &Connection, records: &mut Builder, mut row: Row<'_>) -> rusqlite::Result<()> {
    if row.raw_json.as_deref().unwrap_or_default().is_empty() {
        row.raw_json = Some("{}".to_owned());
    }
    if let Some(entry) = row.entry(conn)? {
        records.push_row(row.id, row.timestamp.as_deref(), entry);
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    /// Not a test: the order oracle for [`walk`]. For every project in the COPY
    /// at `STAX_DIMS_BENCH_STORE`, the rows it hands over, back in time order,
    /// must be the id sequence of the statement Python shipped (raw rows sorted
    /// by `m.timestamp`), under the SQLite this crate bundles. The fold is
    /// order-sensitive, so equal counts alone would not prove it.
    #[test]
    #[ignore]
    fn the_walk_keeps_the_shipped_order_on_a_real_store() {
        let Ok(store) = std::env::var("STAX_DIMS_BENCH_STORE") else {
            return;
        };
        let conn = Connection::open(&store).expect("open the copied store");
        let ids = |sql: &str, pid: i64| -> Vec<i64> {
            conn.prepare(sql)
                .unwrap()
                .query_map([pid], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let shipped_sql = "SELECT m.id, m.raw_json AS raw_json, s.session_id AS session_id, \
                           m.timestamp AS timestamp, p.provider AS provider \
                           FROM messages m \
                           JOIN sessions s ON s.id = m.session_fk \
                           JOIN projects p ON p.id = s.project_id \
                           WHERE s.project_id = ? \
                           ORDER BY m.timestamp";
        let projects = ids("SELECT id FROM projects WHERE id > ? ORDER BY id", 0);
        let (mut rows, mut differing) = (0, Vec::new());
        for pid in &projects {
            let shipped = ids(shipped_sql, *pid);
            rows += shipped.len();
            let mut walked: Vec<(Option<String>, i64)> = Vec::new();
            walk(&conn, &[*pid], Window::default(), |row| {
                walked.push((row.timestamp, row.id));
                Ok(())
            })
            .unwrap();
            walked.sort_by(|a, b| a.0.cmp(&b.0));
            if !shipped.iter().eq(walked.iter().map(|(_, id)| id)) {
                differing.push(*pid);
            }
        }
        eprintln!(
            "order oracle: projects={} rows={rows} differing={differing:?}",
            projects.len()
        );
        assert!(differing.is_empty());
    }

    /// Not a test: a measurement harness for the per-tick peak. Run the
    /// release test binary under `/usr/bin/time -l` (macOS) or
    /// `/usr/bin/time -v` (Linux) with `STAX_DIMS_BENCH_STORE` pointing at a
    /// COPY of a real store and `STAX_DIMS_BENCH_PROJECT` naming a slug; the
    /// max RSS it prints is the number this module's design is judged on.
    #[test]
    #[ignore]
    fn bench_refresh_message_dims_on_a_real_store() {
        let Ok(store) = std::env::var("STAX_DIMS_BENCH_STORE") else {
            return;
        };
        let slug = std::env::var("STAX_DIMS_BENCH_PROJECT").expect("STAX_DIMS_BENCH_PROJECT");
        let conn = Connection::open(&store).expect("open the copied store");
        // `ALL` refreshes every project — the parity oracle: dump
        // `project_mart` before and after a change and diff the rows.
        let ids: Vec<i64> = if slug == "ALL" {
            let mut stmt = conn.prepare("SELECT id FROM projects ORDER BY id").unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        } else {
            vec![
                conn.query_row("SELECT id FROM projects WHERE slug = ?", [&slug], |r| {
                    r.get(0)
                })
                .expect("project slug exists"),
            ]
        };
        let id_list = ids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let messages: i64 = conn
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM messages m JOIN sessions s ON s.id = m.session_fk WHERE s.project_id IN ({id_list})"
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        let started = std::time::Instant::now();
        refresh_message_dims(&conn, &ids).expect("refresh");
        eprintln!(
            "dims bench: {slug} projects={} messages={messages} elapsed={:.1?}",
            ids.len(),
            started.elapsed()
        );
    }

    use super::super::testdb;
    use super::*;
    use crate::pricing::PricingEngine;
    use crate::stats::dataset::project_stats;

    fn row(raw: &str, ts: &str) -> Row<'static> {
        Row {
            id: 0,
            session_id: "s1",
            provider: Some("claude"),
            timestamp: Some(ts.to_string()),
            raw_json: Some(raw.to_string()),
        }
    }

    fn count_rows(rows: Vec<Row<'_>>) -> Totals {
        let conn = Connection::open_in_memory().unwrap();
        let mut records = Builder::new(Detail::Lean);
        for row in rows {
            push(&conn, &mut records, row).unwrap();
        }
        let mut totals = Totals::default();
        for record in records.in_time_order() {
            totals.tally(&record);
        }
        totals
    }

    #[test]
    fn div_002_a_legacy_user_turn_is_counted_as_an_assistant_message() {
        // No `type`, no `message.role` — exactly the shape behind the 5,656.
        let rows = vec![row(r#"{"message":{"content":"legacy user text"}}"#, "t1")];
        let totals = count_rows(rows);
        assert_eq!(totals.user, 0, "the bug: this IS a user turn");
        assert_eq!(totals.assistant, 1, "…and Python counts it as an assistant");
        assert_eq!(totals.commands, 0, "…so it is not a command either");
    }

    #[test]
    fn message_type_dims_follow_the_pipelines_rules() {
        let rows = vec![
            row(
                r#"{"type":"human","message":{"role":"user","content":"/init"}}"#,
                "t1",
            ),
            row(
                r#"{"type":"assistant","message":{"role":"assistant","content":[
                    {"type":"tool_use","id":"a","name":"Read","input":{}}]}}"#,
                "t2",
            ),
            row(
                r#"{"type":"human","message":{"role":"user","content":[
                    {"type":"tool_result","tool_use_id":"a","content":"out"}]}}"#,
                "t3",
            ),
            row(
                r#"{"type":"assistant","message":{"role":"assistant","content":"done"}}"#,
                "t4",
            ),
        ];
        let totals = count_rows(rows);
        assert_eq!(totals.user, 2, "the tool_result turn is still kind=user");
        assert_eq!(totals.assistant, 2);
        assert_eq!(totals.tool_use, 1);
        assert_eq!(totals.tool_result, 1);
        assert_eq!(totals.commands, 1, "a tool_result turn is not a command");
    }

    #[test]
    fn interruption_turns_are_user_messages_but_not_commands() {
        let rows = vec![
            row(r#"{"type":"human","message":{"content":"real"}}"#, "t1"),
            row(
                r#"{"type":"human","message":{"content":"[Request interrupted by user for tool use]"}}"#,
                "t2",
            ),
            row(
                r#"{"type":"human","message":{"content":"API Error: Request was aborted."}}"#,
                "t3",
            ),
        ];
        let totals = count_rows(rows);
        assert_eq!(totals.user, 3);
        assert_eq!(totals.commands, 1);
    }

    #[test]
    fn undecodable_rows_are_skipped_by_both_counters() {
        let rows = vec![
            row("{not json", "t1"),
            row("[1,2]", "t2"),
            row("\"a string\"", "t3"),
            row("5", "t4"),
            row(r#"{"type":"human","message":{"content":"ok"}}"#, "t5"),
        ];
        let totals = count_rows(rows);
        assert_eq!(totals.user, 1);
        assert_eq!(totals.assistant, 0);
        assert_eq!(totals.records, 1, "the record count must skip them too");
    }

    #[test]
    fn an_empty_raw_json_is_counted_as_an_assistant_not_skipped() {
        // `json.loads(rj) if rj else {}` — NULL and '' become an empty dict,
        // which has no `type` and no `message.role`, so DIV-002's fall-through
        // files it as an assistant message AND as a step of the command before
        // it. "Nothing to parse" is not "nothing to count".
        let rows = vec![
            row(r#"{"type":"human","message":{"content":"go"}}"#, "t1"),
            Row {
                raw_json: None,
                ..row("", "t2")
            },
            row("", "t3"),
        ];
        let totals = count_rows(rows);
        assert_eq!(totals.user, 1);
        assert_eq!(
            totals.assistant, 2,
            "both empty rows are assistant messages"
        );
        assert_eq!(totals.records, 3);
        assert_eq!(
            totals.command_steps, 2,
            "…and both are steps of the command"
        );
    }

    #[test]
    fn errors_bucket_by_category_with_cpython_json_separators() {
        let err = |body: &str| {
            format!(
                r#"{{"type":"human","message":{{"content":[
                    {{"type":"tool_result","is_error":true,"content":"{body}"}}]}}}}"#
            )
        };
        let rows = vec![
            row(&err("Traceback (most recent call last)"), "t1"),
            row(&err("permission denied"), "t2"),
            row(&err("Traceback again"), "t3"),
            row(&err("nothing matches this"), "t4"),
        ];
        let totals = count_rows(rows);
        assert_eq!(totals.errors_total(), 4);
        assert_eq!(
            py_json_dumps_counter(&totals.errors),
            r#"{"Code Runtime Error": 2, "Permission Error": 1, "Other": 1}"#
        );
    }

    #[test]
    fn no_errors_renders_an_empty_object() {
        let rows = vec![row(
            r#"{"type":"human","message":{"content":"fine"}}"#,
            "t1",
        )];
        let totals = count_rows(rows);
        assert_eq!(py_json_dumps_counter(&totals.errors), "{}");
        assert_eq!(totals.errors_total(), 0);
    }

    #[test]
    fn the_column_timestamp_wins_over_the_payloads_own() {
        // `build_enriched_dataset`'s rule, and it changes the interaction order.
        let rows = vec![
            row(
                r#"{"type":"human","timestamp":"z-late","message":{"content":"first"}}"#,
                "a",
            ),
            row(
                r#"{"type":"assistant","timestamp":"a-early","message":{"content":"reply"}}"#,
                "b",
            ),
        ];
        let totals = count_rows(rows);
        // With the column timestamps (a < b) the assistant follows the user and
        // counts as its step. With the payload ones (z-late > a-early) it would
        // precede it and count as nothing.
        assert_eq!(totals.command_steps, 1);
    }

    #[test]
    fn a_command_has_the_replies_of_its_own_session() {
        let ask = r#"{"type":"human","message":{"content":"go"}}"#;
        let note = r#"{"type":"human","message":{"content":"[Request interrupted by user for tool use]"}}"#;
        let tools = r#"{"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"a","name":"Read","input":{}},
            {"type":"tool_use","id":"b","name":"Edit","input":{}}]}}"#;
        let aborted = r#"{"type":"assistant","message":{"content":
            " API Error: Request was aborted. "}}"#;
        let other = |raw, time| Row {
            session_id: "s2",
            ..row(raw, time)
        };
        let numbers = |rows| {
            let totals = count_rows(rows);
            let Totals {
                commands,
                command_steps,
                command_tools,
                interrupted,
                ..
            } = totals;
            (commands, command_steps, command_tools, interrupted)
        };
        assert_eq!(
            numbers(vec![row(ask, "t1"), row(tools, "t2"), row(note, "t3")]),
            (1, 1, 2, 1)
        );
        // Nobody asked for what comes after the note, nor for what comes first.
        assert_eq!(
            numbers(vec![row(tools, "t1"), row(note, "t2"), row(tools, "t3")]),
            (0, 0, 0, 0)
        );
        // The other session's reply goes on, and only that one is cut short.
        assert_eq!(
            numbers(vec![
                other(ask, "t1"),
                row(ask, "t2"),
                other(tools, "t3"),
                row(tools, "t4"),
                other(aborted, "t5"),
                other(note, "t6"),
                row(tools, "t7"),
            ]),
            (2, 4, 6, 1)
        );
    }

    #[test]
    fn what_a_sub_agent_does_is_for_the_command_at_the_time() {
        let ask = r#"{"type":"user","message":{"role":"user","content":"go"}}"#;
        let errand = r#"{"type":"user","isSidechain":true,"agentId":"a1",
            "message":{"role":"user","content":"look there"}}"#;
        let call = r#"{"type":"assistant","isSidechain":true,"agentId":"a1",
            "message":{"role":"assistant","content":[{"type":"tool_use","id":"a","name":"Read"}]}}"#;
        let result = r#"{"type":"user","isSidechain":true,"agentId":"a1",
            "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"a"}]}}"#;
        let totals = count_rows(vec![
            row(ask, "t1"),
            row(errand, "t2"),
            row(call, "t3"),
            row(result, "t4"),
        ]);
        assert_eq!((totals.commands, totals.user), (1, 2), "{totals:?}");
        assert_eq!((totals.command_steps, totals.command_tools), (1, 1));
        assert_eq!(totals.records, 4);
    }

    #[test]
    fn prompts_taken_for_replies_are_counted_again_once() {
        let c = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&c).unwrap();
        let prompt = r#"{"type":"response_item","payload":{"type":"message","role":"user"}}"#;
        c.execute_batch(&format!(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
             VALUES (1, 'codex', 'p', 'p', 0, 0);
             INSERT INTO sessions (id, project_id, session_id, first_ts, last_ts) \
             VALUES (1, 1, 's', '2026-09-01T00:00:09Z', '2026-09-01T00:00:09Z');
             INSERT INTO messages_unknown (id, session_fk, seq, timestamp, role, content_text, \
             tools_json, raw_json) VALUES (1, 1, 1, '2026-09-01T00:00:00Z', 'user', 'go', '[]', \
             '{prompt}'), (2, 1, 2, '', 'user', '', '[]', '');
             INSERT INTO project_mart (project_id, provider, slug, display_name, \
             total_assistant_messages) VALUES (1, 'codex', 'p', 'p', 1);"
        ))
        .unwrap();
        let counted = || -> (i64, i64, i64) {
            c.query_row(
                "SELECT total_user_messages, total_assistant_messages, \
                 (SELECT SUM(command_count) FROM command_day_mart) FROM project_mart",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        assert!(recount_if_read_differently(&c, "t", &|| false).unwrap());
        assert!(
            recount_if_read_differently(&c, "t", &|| true).unwrap(),
            "stopped before it was done"
        );
        assert_eq!(counted(), (2, 0, 1));
        let began: String = c
            .query_row("SELECT first_ts FROM sessions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            began, "2026-09-01T00:00:00Z",
            "not the end it was taken for"
        );
        assert!(!recount_if_read_differently(&c, "t", &|| true).unwrap());
    }

    #[test]
    fn a_stored_copy_of_a_request_counts_for_nothing() {
        let copy = r#"{"type":"api-request-blob","message":{"role":"user","content":"go"}}"#;
        let real = r#"{"type":"user","message":{"role":"user","content":"go"}}"#;
        assert_eq!(
            count_rows(vec![row(real, "t1"), row(copy, "")]),
            count_rows(vec![row(real, "t1")])
        );
    }

    // ── what is settled ──────────────────────────────────────────────────────

    /// A project that grows: sessions side by side, times that repeat.
    struct Growing {
        conn: Connection,
        id: i64,
        random: u64,
    }

    impl Growing {
        fn new(seed: u64) -> Self {
            let conn = testdb::conn();
            testdb::project(&conn, 1, "p", "claude");
            for (fk, name) in [(1, "zeta"), (2, "alpha"), (3, "mid")] {
                testdb::session(&conn, fk, 1, name);
            }
            Self {
                conn,
                id: 0,
                random: seed,
            }
        }

        fn pick(&mut self, n: u64) -> u64 {
            // xorshift: the same messages on every run.
            self.random ^= self.random << 13;
            self.random ^= self.random >> 7;
            self.random ^= self.random << 17;
            self.random % n
        }

        fn add(&mut self, time: &str) {
            self.id += 1;
            let session = i64::try_from(self.pick(3)).unwrap() + 1;
            let (id, tool) = (self.id, self.pick(40));
            // Up to three lines in a row can be of one reply.
            let reply = id / 3;
            let raw = match self.pick(13) {
                0 | 1 => format!(r#"{{"type":"human","message":{{"content":"ask {id}"}}}}"#),
                2 => r#"{"type":"human","message":{"content":"[Request interrupted by user]"}}"#
                    .to_owned(),
                3 => format!(
                    r#"{{"type":"human","message":{{"content":[{{"type":"tool_result",
                        "tool_use_id":"t{tool}","is_error":true,"content":"{}"}}]}}}}"#,
                    ["Traceback", "permission denied", "odd"][self.random as usize % 3]
                ),
                4 => r#"{"type":"assistant","message":{"content":
                        "API Error: Request was aborted."}}"#
                    .to_owned(),
                5 => "not json".to_owned(),
                6 => r#"{"type":"summary","summary":"s"}"#.to_owned(),
                7 => r#"{"type":"assistant","isSidechain":true,"agentId":"a1",
                        "message":{"content":"API Error: Request was aborted."}}"#
                    .to_owned(),
                _ => format!(
                    r#"{{"type":"assistant","message":{{"id":"m{reply}",
                        "content":[{{"type":"tool_use","id":"t{id}","name":"Read"}}]}}}}"#
                ),
            };
            testdb::message(&self.conn, id, session, id, time, "user", "", "[]", &raw);
        }

        /// Counts it both ways; whether the short way was taken.
        fn check(&self, settled: &mut Option<Settled>, keep: usize) -> bool {
            let short = settled
                .as_ref()
                .is_some_and(|s| s.holds(&self.conn, 1).unwrap());
            let (whole, _) = count(&self.conn, 1, None, keep).unwrap();
            let (totals, next) = count(&self.conn, 1, settled.take(), keep).unwrap();
            assert_eq!(totals, whole, "after message {}", self.id);
            *settled = next;
            short
        }
    }

    #[test]
    fn commands_are_counted_as_the_statistics_count_them() {
        for seed in 1..=4 {
            let mut project = Growing::new(seed * 104_729);
            for i in 0..400 {
                project.add(&format!("2026-09-{:02}T00:00:{:02}", i / 60 + 1, i % 60));
            }
            let (totals, _) = count(&project.conn, 1, None, KEEP).unwrap();
            let engine = PricingEngine::embedded();
            let statistics = project_stats(&project.conn, &[1], 0, &engine).unwrap();
            let theirs = |name: &str| statistics["user_interactions"][name].as_i64().unwrap();
            assert_eq!(
                (
                    totals.commands,
                    totals.command_steps,
                    totals.command_tools,
                    totals.interrupted,
                ),
                (
                    theirs("user_commands_analyzed"),
                    theirs("total_assistant_steps"),
                    theirs("total_tools_used"),
                    theirs("commands_followed_by_interruption"),
                )
            );
            assert!(totals.interrupted > 5 && totals.command_steps > 100);
        }
    }

    #[test]
    fn counting_from_a_settled_message_gives_the_whole_count() {
        let (mut short, mut long) = (0, 0);
        for seed in 1..=8 {
            let mut project = Growing::new(seed * 7_919);
            let mut settled = None;
            let mut clock = 0_u64;
            for step in 0..60 {
                for _ in 0..=project.pick(9) {
                    // Two in three messages share the last one's time.
                    clock += u64::from(project.pick(3) == 0);
                    let (day, second) = (clock / 40 + 1, clock % 40);
                    let time = format!("2026-09-{day:02}T00:00:{second:02}");
                    match project.pick(150) {
                        0 => project.add("2026-08-31T00:00:00"),
                        1 => project.add(""),
                        _ => project.add(&time),
                    }
                }
                if project.check(&mut settled, 12) {
                    short += 1;
                } else if step > 10 {
                    long += 1;
                }
            }
        }
        assert!(short > 200, "the short way was taken {short} times");
        assert!(long > 5, "and given up {long} times for a late message");
    }

    #[test]
    fn messages_that_went_away_are_noticed() {
        let mut project = Growing::new(3);
        for i in 0..60 {
            project.add(&format!("2026-09-01T00:00:{i:02}"));
        }
        let mut settled = None;
        project.check(&mut settled, 5);
        assert!(project.check(&mut settled, 5));
        project
            .conn
            .execute("DELETE FROM messages WHERE id = 4", [])
            .unwrap();
        assert!(!project.check(&mut settled, 5));
        // A session that joins the project brings messages with low ids.
        testdb::project(&project.conn, 2, "q", "claude");
        assert!(project.check(&mut settled, 5));
        project
            .conn
            .execute("UPDATE sessions SET project_id = 2 WHERE id = 2", [])
            .unwrap();
        assert!(!project.check(&mut settled, 5));
    }

    /// Not a test: the same proof on real messages. Project
    /// `STAX_DIMS_BENCH_PROJECT` of the COPY at `STAX_DIMS_BENCH_STORE` is
    /// stored again message by message, in the order it was first stored, and
    /// counted both ways a few times on the way.
    #[test]
    #[ignore]
    fn the_short_way_agrees_on_a_real_store() {
        let Ok(store) = std::env::var("STAX_DIMS_BENCH_STORE") else {
            return;
        };
        let pid: i64 = std::env::var("STAX_DIMS_BENCH_PROJECT")
            .expect("STAX_DIMS_BENCH_PROJECT, an id")
            .parse()
            .expect("an id");
        let source = Connection::open(store).unwrap();
        let mut project = Growing::new(1);
        project
            .conn
            .execute_batch(
                "DELETE FROM sessions; CREATE INDEX by_session ON messages(session_fk, seq);",
            )
            .unwrap();
        let mut rows: Vec<(i64, i64)> = Vec::new();
        let mut sessions = source
            .prepare("SELECT id, session_id FROM sessions WHERE project_id = ?")
            .unwrap();
        let mut ids = source
            .prepare("SELECT id FROM messages WHERE session_fk = ?")
            .unwrap();
        let found: Vec<(i64, String)> = sessions
            .query_map([pid], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (fk, name) in found {
            testdb::session(&project.conn, fk, 1, &name);
            rows.extend(
                ids.query_map([fk], |r| Ok((r.get(0)?, fk)))
                    .unwrap()
                    .map(Result::unwrap),
            );
        }
        rows.sort_unstable();
        let mut message = source
            .prepare("SELECT seq, timestamp, raw_json FROM messages WHERE id = ?")
            .unwrap();
        let mut settled = None;
        let (mut short, mut counts) = (0, 0);
        for step in rows.chunks(rows.len() / 24 + 1) {
            for (id, fk) in step {
                let (seq, time, raw): (i64, String, String) = message
                    .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap();
                testdb::message(&project.conn, *id, *fk, seq, &time, "", "", "[]", &raw);
                project.id = *id;
            }
            short += u32::from(project.check(&mut settled, KEEP.min(rows.len() / 20)));
            counts += 1;
        }
        eprintln!(
            "project {pid}: {} messages, {counts} counts agree, {short} of them the short way",
            rows.len()
        );
    }
}
