//! Links sessions to the commits they made.
//!
//! A commit doesn't say what session it is from, and a log rarely has the hash
//! that `git` answered with. But a log has every command with its time, and every
//! file that was edited. So a session is linked to a commit
//!
//! - as `authored`, if it ran a command that makes commits when the commit was
//!   made. 1.0 if the command has the message of the commit in it or the answer
//!   its hash, else 0.95, which sessions that did so at the same time share.
//! - as `inferred-by-touch`, if it was the last to edit files of the commit
//!   before that: 0.8 for all of them, less for a part.
//! - as `co-authored`, if it was that and another session made the commit.
//!
//! Only links from [`SURE`] on are shown, unless others are asked for.
//!
//! With each commit is kept what became of it: the commits of the next 30 days
//! that changed the same files, the one that took it back, and the pull request
//! it came in with.

mod history;
mod matching;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::Value;
use stax_adapters::pyval::epoch_seconds_to_iso;
use stax_core::queries::{folder_of_project, pytime};

use self::history::{Commit, History, Places};
pub use self::matching::SURE;
use self::matching::{Edit, LATER, Link, Run, Work};
use crate::git;
use crate::marts::watermark::{get_watermark, set_watermark};
use crate::marts::{in_one_commit, lookup, message_tool};

/// The row of `mart_watermark` with the last event whose commits were looked for.
const LINKED_TO: &str = "commits";

/// How long before a commit the work on it may have been, and with it the commit
/// before that.
const BEFORE: i64 = 8 * 86_400;

/// How long a command may take whose answer is not in the log.
const UNANSWERED: i64 = 120;

/// How many messages after a command its answer is looked for in.
const ANSWER_WITHIN: i64 = 8;

/// What a pass has linked.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Linked {
    /// The repositories that were read.
    pub repositories: usize,
    /// The commits that have a session.
    pub commits: usize,
    /// The links between them and sessions.
    pub links: usize,
}

/// Link what was done since the last time: all there is the first time, and later
/// the commits of 30 days in the repositories that sessions worked in. What isn't
/// done when `keep_going` says no is left to the next time.
///
/// # Errors
/// Any SQLite error.
pub fn link_new(conn: &Connection, now: f64, keep_going: &dyn Fn() -> bool) -> Result<Linked> {
    // The tool calls are read out of the messages up to there.
    let newest = get_watermark(conn, "message_tool")?;
    let last = get_watermark(conn, LINKED_TO)?;
    if newest <= last {
        return Ok(Linked::default());
    }
    let mut worked_in =
        conn.prepare("SELECT DISTINCT project_id FROM usage_events WHERE id > ? AND id <= ?")?;
    let projects = worked_in
        .query_map([last, newest], |row| row.get(0))?
        .collect::<rusqlite::Result<HashSet<i64>>>()?;
    let since = (last > 0).then_some(seconds(now) - LATER);
    let done = link(conn, Some(&projects), since, now, keep_going)?;
    if keep_going() {
        set_watermark(conn, LINKED_TO, newest, &iso(seconds(now)))?;
    }
    Ok(done)
}

/// Link the commits made after `since`, or all, in the repositories that sessions
/// of `projects`, or any, worked in. What was known of them is replaced.
///
/// # Errors
/// Any SQLite error. A repository that can't be read is left as it is.
pub fn link(
    conn: &Connection,
    projects: Option<&HashSet<i64>>,
    since: Option<i64>,
    now: f64,
    keep_going: &dyn Fn() -> bool,
) -> Result<Linked> {
    let mut places = Places::default();
    let looked_at = since.map(|since| since - BEFORE);
    let work = work(conn, projects, looked_at, &mut places)?;
    let mut done = Linked::default();
    let mut repos: Vec<(usize, Work)> = work.into_iter().collect();
    repos.sort_unstable_by_key(|(repo, _)| *repo);
    for (repo, work) in repos {
        if !keep_going() {
            break;
        }
        let repo = &places.repos[repo];
        let Some(history) = history::read(repo, looked_at.map(iso).as_deref()) else {
            continue;
        };
        let links = matching::links(&history, &work);
        done.repositories += 1;
        in_one_commit(conn, || {
            let (commits, links) = store(conn, &repo.slug, &history, &links, since, now)?;
            done.commits += commits;
            done.links += links;
            Ok(())
        })?;
    }
    Ok(done)
}

/// What sessions ran and edited since then, by repository. With `projects`, only
/// of the repositories that sessions of them worked in.
fn work(
    conn: &Connection,
    projects: Option<&HashSet<i64>>,
    since: Option<i64>,
    places: &mut Places,
) -> Result<HashMap<usize, Work>> {
    let day = since.map_or_else(String::new, |since| iso(since)[..10].to_owned());
    let mut folders = Folders::default();
    let mut wanted = HashSet::new();
    let mut work: HashMap<usize, Work> = HashMap::new();
    let mut is_wanted = |project: i64, repo: usize| {
        if projects.is_none_or(|projects| projects.contains(&project)) {
            wanted.insert(repo);
        }
    };

    let mut edits = conn.prepare(
        "SELECT project_id, session_id, ts, file_path FROM message_tool_mart \
         WHERE tool_name IN ('Edit', 'Write', 'MultiEdit', 'NotebookEdit') \
           AND day >= ? AND file_path IS NOT NULL",
    )?;
    let mut rows = edits.query([&day])?;
    while let Some(row) = rows.next()? {
        let project = row.get(0)?;
        let Some(at) = time(&row.get::<_, String>(2)?) else {
            continue;
        };
        let session = row.get(1)?;
        let mut path: String = row.get(3)?;
        let mut file = PathBuf::from(&path);
        if file.is_relative() {
            let Some(folder) = folders.of(conn, project)? else {
                continue;
            };
            file = folder.join(file);
            path = file.display().to_string();
        }
        if let Some(placed) = places.file(&file) {
            is_wanted(project, placed.repo);
            let path = placed.path;
            let of_repo = work.entry(placed.repo).or_default();
            of_repo.edits.push(Edit { session, at, path });
        } else if let Some(folder) = folders.of(conn, project)?
            && let Some((repo, _)) = places.of(&folder)
        {
            is_wanted(project, repo);
            let path = path.replace('\\', "/");
            let of_repo = work.entry(repo).or_default();
            of_repo.elsewhere.push(Edit { session, at, path });
        }
    }

    for call in calls(conn, &day)? {
        let home = folders.of(conn, call.project)?;
        let Some((run, dirs)) = read_run(conn, &call, home.as_deref())? else {
            continue;
        };
        let mut in_repos = HashSet::new();
        for dir in dirs {
            // Where the folder is gone, the repository is the one of the project.
            let dirs = [dir, home.clone()].into_iter().flatten();
            let repo = dirs.into_iter().find_map(|dir| places.of(&dir));
            in_repos.extend(repo.map(|(repo, _)| repo));
        }
        for repo in in_repos {
            is_wanted(call.project, repo);
            work.entry(repo).or_default().runs.push(run.clone());
        }
    }
    work.retain(|repo, _| wanted.contains(repo));
    Ok(work)
}

/// The folders of projects.
#[derive(Default)]
struct Folders(HashMap<i64, Option<PathBuf>>);

impl Folders {
    fn of(&mut self, conn: &Connection, project: i64) -> Result<Option<PathBuf>> {
        if let Some(known) = self.0.get(&project) {
            return Ok(known.clone());
        }
        let slug: String =
            conn.query_row("SELECT slug FROM projects WHERE id = ?", [project], |row| {
                row.get(0)
            })?;
        let folder = folder_of_project(conn, &slug);
        let folder = (!folder.is_empty()).then(|| PathBuf::from(folder));
        self.0.insert(project, folder.clone());
        Ok(folder)
    }
}

/// A tool call that makes commits, as the mart has it.
struct Call {
    message: i64,
    project: i64,
    session: String,
    at: i64,
    tool: String,
    index: i64,
}

fn calls(conn: &Connection, day: &str) -> Result<Vec<Call>> {
    let mut stmt = conn.prepare(
        "SELECT message_id, project_id, session_id, ts, tool_name, call_index \
         FROM message_tool_mart WHERE commits = 1 AND day >= ?",
    )?;
    let mut rows = stmt.query([day])?;
    let mut calls = Vec::new();
    while let Some(row) = rows.next()? {
        let Some(at) = time(&row.get::<_, String>(3)?) else {
            continue;
        };
        calls.push(Call {
            message: row.get(0)?,
            project: row.get(1)?,
            session: row.get(2)?,
            at,
            tool: row.get(4)?,
            index: row.get(5)?,
        });
    }
    Ok(calls)
}

/// What ran, and the folders it made commits in, as far as they are known.
type Ran = (Run, Vec<Option<PathBuf>>);

fn read_run(conn: &Connection, call: &Call, home: Option<&Path>) -> Result<Option<Ran>> {
    let message =
        lookup::messages_by_id(conn, "session_fk, seq, raw_json", [call.message], |row| {
            Ok((row.get(1)?, row.get(2)?, row.get::<_, Option<String>>(3)?))
        })?
        .remove(&call.message);
    let Some((session_fk, seq, Some(line))) = message else {
        return Ok(None);
    };
    let Ok(line) = serde_json::from_str::<Value>(&line) else {
        return Ok(None);
    };
    let blocks = line["message"]["content"].as_array().into_iter().flatten();
    let mut of_tool = blocks.filter(|block| block["name"] == call.tool.as_str());
    let index = usize::try_from(call.index).unwrap_or(usize::MAX);
    let Some(block) = of_tool.nth(index) else {
        return Ok(None);
    };
    let command = message_tool::command(&block["input"]);

    let from = line["cwd"].as_str().map(PathBuf::from);
    let from = from.or(home.map(Path::to_path_buf)).unwrap_or_default();
    let from = block["input"]["workdir"]
        .as_str()
        .map_or_else(|| from.clone(), |dir| from.join(dir));
    let mut folders = git::commit_folders(&command, &from);
    for folder in &mut folders {
        // The shell was somewhere that only it knew.
        folder.get_or_insert_with(|| from.clone());
    }

    let (to, answer) = answer(conn, session_fk, seq, block["id"].as_str())?
        .unwrap_or((call.at + UNANSWERED, String::new()));
    let run = Run {
        session: call.session.clone(),
        message: call.message,
        from: call.at,
        to: to.max(call.at),
        said: matching::squeeze(&command),
        has_message: git::has_message(&command),
        answered: matching::answered(&answer),
    };
    Ok(Some((run, folders)))
}

/// When the answer to a call was there, and what it was.
fn answer(
    conn: &Connection,
    session_fk: i64,
    seq: i64,
    id: Option<&str>,
) -> Result<Option<(i64, String)>> {
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT seq, timestamp, raw_json FROM messages \
         WHERE session_fk = ? AND seq > ? ORDER BY seq LIMIT ?",
    )?;
    let mut rows = stmt.query(params![session_fk, seq, ANSWER_WITHIN])?;
    while let Some(row) = rows.next()? {
        let said: Option<String> = row.get(2)?;
        let Some(said) = said.filter(|said| said.contains(id)) else {
            continue;
        };
        let at: Option<String> = row.get(1)?;
        return Ok(at.and_then(|at| time(&at)).map(|at| (at, said)));
    }
    Ok(None)
}

/// Replace what is stored of the commits since then. How many commits and links
/// there are now.
fn store(
    conn: &Connection,
    slug: &str,
    history: &History,
    links: &[Vec<Link>],
    since: Option<i64>,
    now: f64,
) -> Result<(usize, usize)> {
    let from = since.map_or_else(String::new, iso);
    for table in ["commit_session_link", "commit_outcomes"] {
        let clear = format!("DELETE FROM {table} WHERE repo_slug = ? AND committed_at >= ?");
        conn.execute(&clear, [slug, &from])?;
    }
    let later = matching::later(history, links);
    let pulls = pull_requests(conn, slug, &history.commits)?;
    let mut link_to = conn.prepare(
        "INSERT OR IGNORE INTO commit_session_link (session_id, commit_sha, repo_slug, \
         committed_at, link_type, confidence, evidence_json, established_ts) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )?;
    let mut add = conn.prepare(
        "INSERT OR REPLACE INTO commit_outcomes (repo_slug, commit_sha, subject, committed_at, \
         files, pr_number, later_json, last_later_at, reverted_by, reverted_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )?;
    let established = iso(seconds(now));
    let (mut commits, mut linked) = (0, 0);
    for (index, commit) in history.commits.iter().enumerate() {
        let before = since.is_some_and(|since| commit.made < since);
        let Some(after) = later.get(&index).filter(|_| !before) else {
            continue;
        };
        let made = iso(commit.made);
        for link in &links[index] {
            linked += link_to.execute(params![
                link.session,
                commit.sha,
                slug,
                made,
                link.kind,
                link.confidence,
                link.evidence.to_string(),
                established,
            ])?;
        }
        let others = after.commits.iter().map(|other| &history.commits[*other]);
        let last = others.clone().map(|other| other.written).max();
        let others: Vec<&str> = others.map(|other| other.sha.as_str()).collect();
        let undone = after.reverted_by.map(|by| &history.commits[by]);
        commits += add.execute(params![
            slug,
            commit.sha,
            commit.subject,
            made,
            i64::try_from(commit.files.len())?,
            pulls.get(&index),
            serde_json::to_string(&others)?,
            last.map(iso),
            undone.map(|by| &by.sha),
            undone.map(|by| iso(by.written)),
        ])?;
    }
    Ok((commits, linked))
}

/// The commits that a pull request names, in what GitHub or GitLab says of it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Named {
    /// The last one of its branch.
    pub head: String,
    /// The one its branch is compared with.
    pub base: String,
    /// The one it was merged with.
    pub merged: String,
}

impl Named {
    /// Read them from a `raw_json` of `pr_outcomes`.
    #[must_use]
    pub fn read(raw_json: &str) -> Self {
        let said: Value = serde_json::from_str(raw_json).unwrap_or_default();
        let pull = said.get("pull_request").unwrap_or(&said);
        let gitlab = &said["object_attributes"];
        let first = |values: [&Value; 2]| {
            let named = values.into_iter().find_map(Value::as_str);
            named.unwrap_or_default().to_owned()
        };
        Self {
            head: first([&pull["head"]["sha"], &gitlab["last_commit"]["id"]]),
            base: first([&pull["base"]["sha"], &gitlab["oldrev"]]),
            merged: first([&pull["merge_commit_sha"], &gitlab["merge_commit_sha"]]),
        }
    }
}

/// The pull request that commits came in with, by their place in `commits`.
fn pull_requests(conn: &Connection, slug: &str, commits: &[Commit]) -> Result<HashMap<usize, i64>> {
    let mut stmt =
        conn.prepare("SELECT pr_number, raw_json FROM pr_outcomes WHERE repo_slug = ?")?;
    let mut rows = stmt.query([slug])?;
    let mut found = HashMap::new();
    while let Some(row) = rows.next()? {
        let number: i64 = row.get(0)?;
        let named = Named::read(&row.get::<_, String>(1)?);
        for commit in matching::of_pull_request(commits, &named.head, &named.base, &named.merged) {
            found.insert(commit, number);
        }
    }
    Ok(found)
}

fn time(iso: &str) -> Option<i64> {
    pytime::parse_iso(iso).map(seconds)
}

#[allow(clippy::cast_possible_truncation, reason = "seconds since 1970")]
fn seconds(epoch: f64) -> i64 {
    epoch.floor() as i64
}

#[allow(clippy::cast_precision_loss, reason = "seconds since 1970")]
fn iso(seconds: i64) -> String {
    epoch_seconds_to_iso(seconds as f64).unwrap_or_default()
}
