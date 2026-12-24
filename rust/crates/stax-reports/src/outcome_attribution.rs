//! The commits of a session and the sessions of a commit, with the pull requests
//! and checks they went through and what became of them.
//!
//! [`stax_etl::ingest::commits`] finds the links. This reads them.

use std::collections::{BTreeSet, HashMap};

use rusqlite::{Connection, OptionalExtension as _, params};
use serde_json::{Value, json};
use stax_core::queries::outcome::outcome_matches_for;
use stax_core::subagent;
use stax_etl::ingest::commits::Named;
pub use stax_etl::ingest::commits::SURE;

/// What the commits of a session went through.
#[derive(Debug, Clone, Default)]
pub struct Outcomes {
    /// The commits, oldest first.
    pub commits: Vec<Value>,
    /// The pull requests they came in with.
    pub prs: Vec<Value>,
    /// The checks that ran on them.
    pub ci_runs: Vec<Value>,
}

/// A commit of a session, and what became of it.
#[derive(Debug, Clone)]
struct LinkedCommit {
    session: String,
    sha: String,
    repo_slug: String,
    committed_at: String,
    link_type: String,
    confidence: f64,
    evidence: Value,
    subject: Option<String>,
    files: Option<i64>,
    pr_number: Option<i64>,
    /// The hashes of the commits after it that changed the same files.
    later: Vec<String>,
    last_later_at: Option<String>,
    reverted_by: Option<String>,
    reverted_at: Option<String>,
}

const COMMITS: &str = "SELECT l.*, o.subject, o.files, o.pr_number, o.later_json, \
    o.last_later_at, o.reverted_by, o.reverted_at \
    FROM commit_session_link l LEFT JOIN commit_outcomes o USING (repo_slug, commit_sha)";

impl LinkedCommit {
    fn of_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let evidence: String = row.get("evidence_json")?;
        let later: Option<String> = row.get("later_json")?;
        Ok(Self {
            session: row.get("session_id")?,
            sha: row.get("commit_sha")?,
            repo_slug: row.get("repo_slug")?,
            committed_at: row.get("committed_at")?,
            link_type: row.get("link_type")?,
            confidence: row.get("confidence")?,
            evidence: serde_json::from_str(&evidence).unwrap_or_default(),
            subject: row.get("subject")?,
            files: row.get("files")?,
            pr_number: row.get("pr_number")?,
            later: serde_json::from_str(&later.unwrap_or_default()).unwrap_or_default(),
            last_later_at: row.get("last_later_at")?,
            reverted_by: row.get("reverted_by")?,
            reverted_at: row.get("reverted_at")?,
        })
    }

    fn to_value(&self) -> Value {
        json!({
            "commit_sha": self.sha,
            "repo_slug": self.repo_slug,
            "committed_at": self.committed_at,
            "subject": self.subject,
            "files": self.files,
            "link_type": self.link_type,
            "confidence": self.confidence,
            "evidence": self.evidence,
            "pr_number": self.pr_number,
            "later_commits": self.later.len(),
            "last_later_at": self.last_later_at,
            "reverted_by": self.reverted_by,
            "reverted_at": self.reverted_at,
        })
    }
}

/// Every pull request that is known.
#[derive(Default)]
struct Pulls {
    all: Vec<Value>,
    /// Where in `all` one is, by its repository and number.
    by_number: HashMap<(String, i64), usize>,
    /// Where those are that name a commit.
    by_commit: HashMap<String, Vec<usize>>,
}

impl Pulls {
    fn read(conn: &Connection) -> rusqlite::Result<Self> {
        let mut stmt = conn.prepare(
            "SELECT provider, repo_slug, pr_number, title, state, merged_at, reverted_at, \
             author, raw_json FROM pr_outcomes ORDER BY id",
        )?;
        let mut rows = stmt.query([])?;
        let mut pulls = Self::default();
        while let Some(row) = rows.next()? {
            let at = pulls.all.len();
            let (repo, number): (String, i64) = (row.get(1)?, row.get(2)?);
            pulls.all.push(json!({
                "provider": row.get::<_, String>(0)?,
                "repo_slug": repo,
                "pr_number": number,
                "title": row.get::<_, Option<String>>(3)?,
                "state": row.get::<_, String>(4)?,
                "merged_at": row.get::<_, Option<String>>(5)?,
                "reverted_at": row.get::<_, Option<String>>(6)?,
                "author": row.get::<_, Option<String>>(7)?,
            }));
            pulls.by_number.insert((repo, number), at);
            let named = Named::read(&row.get::<_, String>(8)?);
            for sha in [named.head, named.merged] {
                pulls.by_commit.entry(sha).or_default().push(at);
            }
        }
        Ok(pulls)
    }

    /// Where those are that a commit came in with. One that was reported after the
    /// commit was linked is known by the commits it names.
    fn of(&self, commit: &LinkedCommit) -> impl Iterator<Item = usize> {
        let number = commit
            .pr_number
            .map(|number| (commit.repo_slug.clone(), number));
        let by_number = number.and_then(|number| self.by_number.get(&number));
        let by_commit = self.by_commit.get(&commit.sha).into_iter().flatten();
        by_number.into_iter().chain(by_commit).copied()
    }
}

/// Reads what commits went through. It knows all pull requests, so one is enough
/// for all the sessions that are looked at together.
pub struct Reader<'c> {
    conn: &'c Connection,
    pulls: Pulls,
}

impl<'c> Reader<'c> {
    /// # Errors
    /// Any SQLite error.
    pub fn new(conn: &'c Connection) -> rusqlite::Result<Self> {
        let pulls = Pulls::read(conn)?;
        Ok(Self { conn, pulls })
    }

    /// What the commits went through that a session surely made or had a part in.
    ///
    /// # Errors
    /// Any SQLite error.
    pub fn session(&self, id: &str) -> rusqlite::Result<Outcomes> {
        self.outcomes(&commits_of(self.conn, id, SURE)?)
    }

    fn outcomes(&self, commits: &[LinkedCommit]) -> rusqlite::Result<Outcomes> {
        let mut runs = self.conn.prepare_cached(
            "SELECT provider, repo_slug, run_id, commit_sha, status, workflow_name, \
             started_ts, completed_ts FROM ci_runs WHERE commit_sha = ? ORDER BY id",
        )?;
        let mut outcomes = Outcomes::default();
        let mut seen = BTreeSet::new();
        for commit in commits {
            outcomes.commits.push(commit.to_value());
            for pull in self.pulls.of(commit) {
                if seen.insert(pull) {
                    outcomes.prs.push(self.pulls.all[pull].clone());
                }
            }
            let found = runs.query_map([&commit.sha], |row| {
                Ok(json!({
                    "provider": row.get::<_, String>(0)?,
                    "repo_slug": row.get::<_, String>(1)?,
                    "run_id": row.get::<_, String>(2)?,
                    "commit_sha": row.get::<_, String>(3)?,
                    "status": row.get::<_, String>(4)?,
                    "workflow_name": row.get::<_, Option<String>>(5)?,
                    "started_ts": row.get::<_, Option<String>>(6)?,
                    "completed_ts": row.get::<_, Option<String>>(7)?,
                }))
            })?;
            for run in found {
                outcomes.ci_runs.push(run?);
            }
        }
        Ok(outcomes)
    }
}

fn commits_of(conn: &Connection, id: &str, least: f64) -> rusqlite::Result<Vec<LinkedCommit>> {
    let mut stmt = conn.prepare_cached(&format!(
        "{COMMITS} WHERE l.session_id = ? AND l.confidence >= ? ORDER BY l.committed_at, l.id"
    ))?;
    stmt.query_map(params![id, least], LinkedCommit::of_row)?
        .collect()
}

/// What was asked for by the start of its id.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    /// All that is known of it.
    One(Value),
    /// Several start like that.
    Several,
    /// There is none.
    Nothing,
}

/// The commits of the session whose id is, or starts with, `id`, down to a
/// confidence of `least`.
///
/// # Errors
/// Any SQLite error.
pub fn attribute_session(conn: &Connection, id: &str, least: f64) -> rusqlite::Result<Found> {
    let mut ids = whole_ids(conn, id)?;
    let Some(id) = ids.pop() else {
        return Ok(Found::Nothing);
    };
    if !ids.is_empty() {
        return Ok(Found::Several);
    }
    let commits = commits_of(conn, &id, least)?;
    let own: BTreeSet<&str> = commits.iter().map(|commit| commit.sha.as_str()).collect();
    let later: BTreeSet<&str> = commits
        .iter()
        .flat_map(|commit| commit.later.iter().map(String::as_str))
        .filter(|sha| !own.contains(sha))
        .collect();
    let last = commits
        .iter()
        .filter_map(|commit| commit.last_later_at.as_deref());
    let reverted = commits.iter().filter(|commit| commit.reverted_by.is_some());
    let outcomes = Reader::new(conn)?.outcomes(&commits)?;
    let mut found = about_session(conn, &id)?;
    let more = json!({
        "commits": outcomes.commits,
        "pull_requests": outcomes.prs,
        "ci_runs": outcomes.ci_runs,
        "later_commits": later.len(),
        "last_later_at": last.max(),
        "reverted": reverted.count(),
        "min_confidence": least,
    });
    extend(&mut found, more);
    Ok(Found::One(found))
}

/// The sessions of the commit whose hash is, or starts with, `sha`, down to a
/// confidence of `least`. A commit that no session is linked to is not known.
///
/// # Errors
/// Any SQLite error.
pub fn attribute_commit(conn: &Connection, sha: &str, least: f64) -> anyhow::Result<Found> {
    let sha = sha.to_ascii_lowercase();
    if sha.len() < 4 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(Found::Nothing);
    }
    let mut stmt = conn.prepare(&format!(
        "{COMMITS} WHERE l.commit_sha >= ? AND l.commit_sha < ? AND l.confidence >= ? \
         ORDER BY l.confidence DESC, l.id"
    ))?;
    // Every hash that starts like it comes before it with a `g` at its end.
    let links = stmt
        .query_map(params![sha, format!("{sha}g"), least], LinkedCommit::of_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let Some(commit) = links.first() else {
        return Ok(Found::Nothing);
    };
    if links.iter().any(|other| other.sha != commit.sha) {
        return Ok(Found::Several);
    }
    let mut sessions = Vec::new();
    for link in &links {
        let mut about = about_session(conn, &link.session)?;
        let how = json!({
            "link_type": link.link_type,
            "confidence": link.confidence,
            "evidence": link.evidence,
            "outcome": outcome_of(conn, &link.evidence)?,
        });
        extend(&mut about, how);
        sessions.push(about);
    }
    let outcomes = Reader::new(conn)?.outcomes(std::slice::from_ref(commit))?;
    Ok(Found::One(json!({
        "commit_sha": commit.sha,
        "repo_slug": commit.repo_slug,
        "subject": commit.subject,
        "committed_at": commit.committed_at,
        "files": commit.files,
        "sessions": sessions,
        "pull_requests": outcomes.prs,
        "ci_runs": outcomes.ci_runs,
        "later_commits": commit.later.len(),
        "last_later_at": commit.last_later_at,
        "reverted_by": commit.reverted_by,
        "reverted_at": commit.reverted_at,
        "min_confidence": least,
    })))
}

/// What the user had to say after the message that made a commit: `worked`,
/// `failed`, `reverted` or `uncertain`.
fn outcome_of(conn: &Connection, evidence: &Value) -> anyhow::Result<Option<String>> {
    let Some(message) = evidence["message_id"].as_i64() else {
        return Ok(None);
    };
    let place = conn
        .query_row(
            "SELECT session_fk, seq FROM messages WHERE id = ?",
            [message],
            |row| Ok((row.get(0)?, vec![row.get(1)?])),
        )
        .optional()?;
    let places: HashMap<i64, Vec<i64>> = place.into_iter().collect();
    let any = ["worked", "failed", "reverted", "uncertain"];
    let found = outcome_matches_for(conn, &places, None, &any, 1, 0.0, &HashMap::new())?;
    let outcome = found.into_iter().next().and_then(|found| found.outcome);
    Ok(outcome.map(|outcome| outcome.outcome))
}

fn extend(object: &mut Value, more: Value) {
    if let (Value::Object(object), Value::Object(more)) = (object, more) {
        object.extend(more);
    }
}

/// The id of the session that `id` is, or of two that start like it if there are
/// several. What a sub-agent did is part of the session that started it.
fn whole_ids(conn: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let work_of = subagent::WORK_OF;
    let exact = conn
        .query_row(
            &format!("SELECT {work_of} FROM sessions WHERE session_id = ?"),
            [id],
            |row| row.get(0),
        )
        .optional()?;
    if exact.is_some() || id.len() < 4 {
        return Ok(exact.into_iter().collect());
    }
    let mut like_it = conn.prepare(&format!(
        "SELECT DISTINCT {work_of} FROM sessions WHERE substr(session_id, 1, ?) = ? LIMIT 2"
    ))?;
    let length = i64::try_from(id.chars().count()).unwrap_or(i64::MAX);
    like_it
        .query_map(params![length, id], |row| row.get(0))?
        .collect()
}

/// What one wants to know of a session to recognise it.
fn about_session(conn: &Connection, id: &str) -> rusqlite::Result<Value> {
    let found = conn
        .query_row(
            "SELECT p.slug, p.provider, m.primary_model, COALESCE(m.cost_usd, 0.0), \
                    s.first_ts, s.last_ts \
             FROM sessions s JOIN projects p ON p.id = s.project_id \
             LEFT JOIN session_mart m ON m.session_id = s.session_id \
             WHERE s.session_id = ? LIMIT 1",
            [id],
            |row| {
                Ok(json!({
                    "session_id": id,
                    "project_slug": row.get::<_, String>(0)?,
                    "provider": row.get::<_, String>(1)?,
                    "model": row.get::<_, Option<String>>(2)?,
                    "cost_usd": row.get::<_, f64>(3)?,
                    "first_ts": row.get::<_, Option<String>>(4)?,
                    "last_ts": row.get::<_, Option<String>>(5)?,
                }))
            },
        )
        .optional()?;
    Ok(found.unwrap_or_else(|| json!({"session_id": id})))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Connection {
        let conn = Connection::open_in_memory().expect("in-memory");
        stax_core::schema::apply(&conn).expect("schema");
        conn
    }

    /// A link that is `sure`, to a commit of `o/r`.
    fn link(conn: &Connection, session: &str, sha: &str, sure: f64) {
        conn.execute(
            "INSERT INTO commit_session_link (session_id, commit_sha, repo_slug, committed_at, \
             link_type, confidence, evidence_json, established_ts) \
             VALUES (?, ?, 'o/r', '2026-07-01T00:00:00+00:00', 'authored', ?, \
             '{\"by\":\"message\",\"message_id\":7}', '')",
            params![session, sha, sure],
        )
        .expect("insert");
    }

    /// What became of it: `later` commits, and whether one took it back.
    fn became(conn: &Connection, sha: &str, later: &Value, reverted_by: Option<&str>) {
        conn.execute(
            "INSERT INTO commit_outcomes (repo_slug, commit_sha, subject, committed_at, files, \
             later_json, last_later_at, reverted_by, reverted_at) \
             VALUES ('o/r', ?1, 'fix: it', '2026-07-01T00:00:00+00:00', 2, ?2, \
             '2026-07-03T00:00:00+00:00', ?3, ?3)",
            params![sha, later.to_string(), reverted_by],
        )
        .expect("insert");
    }

    fn session(conn: &Connection, id: &str, sub_agent_of: Option<&str>) {
        conn.execute_batch(
            "INSERT OR IGNORE INTO projects (id, provider, slug, display_name, first_seen, \
             last_modified) VALUES (1, 'claude', '-shop', 'shop', 0, 0);",
        )
        .expect("project");
        conn.execute(
            "INSERT INTO sessions (project_id, session_id, first_ts, agent_role, \
             spawned_by_session_id) VALUES (1, ?1, '2026-07-01', \
             CASE WHEN ?2 IS NULL THEN NULL ELSE 'sidechain' END, ?2)",
            [Some(id), sub_agent_of],
        )
        .expect("session");
    }

    fn pull(conn: &Connection, repo: &str, number: i64, title: &str, said: &Value) {
        conn.execute(
            "INSERT INTO pr_outcomes (provider, repo_slug, pr_number, title, state, merged_at, \
             author, raw_json) VALUES ('github', ?, ?, ?, 'merged', '2026-07-02', 'me', ?)",
            params![repo, number, title, said.to_string()],
        )
        .expect("insert");
    }

    fn titles(conn: &Connection, id: &str) -> Vec<String> {
        let outcomes = Reader::new(conn).unwrap().session(id).unwrap();
        let title = |pull: &Value| pull["title"].as_str().unwrap().to_owned();
        outcomes.prs.iter().map(title).collect()
    }

    fn one(found: Found) -> Value {
        match found {
            Found::One(found) => found,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_session_has_its_commits_and_what_became_of_them() {
        let conn = store();
        session(&conn, "s1-long-id", None);
        session(&conn, "agent-7", Some("s1-long-id"));
        let [a, b, c] = ["a", "b", "c"].map(|sha| sha.repeat(40));
        link(&conn, "s1-long-id", &a, 1.0);
        link(&conn, "s1-long-id", &b, 0.95);
        link(&conn, "s1-long-id", &c, 0.3);
        // `b` came after `a`, but it is the session's own.
        became(&conn, &a, &json!([b, "d1", "d2"]), None);
        became(&conn, &b, &json!(["d2", "d3"]), Some("d3"));
        for id in ["s1-long-id", "s1-l", "agent-7"] {
            let found = one(attribute_session(&conn, id, SURE).unwrap());
            assert_eq!(found["session_id"], "s1-long-id", "{id}");
            assert_eq!(found["project_slug"], "-shop");
            assert_eq!(found["commits"].as_array().unwrap().len(), 2);
            assert_eq!(found["commits"][1]["reverted_by"], "d3");
            assert_eq!(found["later_commits"], 3);
            assert_eq!(found["reverted"], 1);
        }
        let all = one(attribute_session(&conn, "s1-long-id", 0.0).unwrap());
        assert_eq!(all["commits"].as_array().unwrap().len(), 3);
        session(&conn, "s1-lost-id", None);
        assert_eq!(
            attribute_session(&conn, "s1-l", SURE).unwrap(),
            Found::Several
        );
        for id in ["nobody", "s1", ""] {
            assert_eq!(
                attribute_session(&conn, id, SURE).unwrap(),
                Found::Nothing,
                "{id}"
            );
        }
    }

    #[test]
    fn a_commit_has_its_sessions_the_likeliest_first() {
        let conn = store();
        session(&conn, "s1", None);
        session(&conn, "s2", None);
        let sha = "ab12".repeat(10);
        link(&conn, "s2", &sha, 0.6);
        link(&conn, "s1", &sha, 0.95);
        became(&conn, &sha, &json!([]), None);
        conn.execute_batch(
            "INSERT INTO messages_unknown (id, session_fk, seq, timestamp, role, content_text, \
             tools_json, raw_json, input_tokens, output_tokens) VALUES \
             (7, 1, 1, '2026-07-01', 'assistant', '', '[]', '{}', 0, 0), \
             (8, 1, 2, '2026-07-01', 'user', 'perfect, that works', '[]', '{}', 0, 0);",
        )
        .unwrap();
        let found = one(attribute_commit(&conn, "AB12ab", SURE).unwrap());
        assert_eq!(found["commit_sha"], sha);
        assert_eq!(found["subject"], "fix: it");
        assert_eq!(found["sessions"][0]["session_id"], "s1");
        assert_eq!(found["sessions"][0]["evidence"]["by"], "message");
        assert_eq!(found["sessions"][0]["outcome"], "worked");
        assert_eq!(found["sessions"][1]["session_id"], "s2");
        let sure = one(attribute_commit(&conn, &sha, 0.9).unwrap());
        assert_eq!(sure["sessions"].as_array().unwrap().len(), 1);
        // Another that starts like it.
        link(&conn, "s1", &"ab12c".repeat(8), 0.95);
        assert_eq!(
            attribute_commit(&conn, "ab12", SURE).unwrap(),
            Found::Several
        );
        for id in ["ffff", "HEAD", "", "ab%"] {
            assert_eq!(
                attribute_commit(&conn, id, SURE).unwrap(),
                Found::Nothing,
                "{id}"
            );
        }
    }

    #[test]
    fn a_session_with_no_commits_went_through_nothing() {
        let conn = store();
        link(&conn, "s1", "abc123", 0.4);
        for id in ["nobody", "s1"] {
            let outcomes = Reader::new(&conn).unwrap().session(id).unwrap();
            assert!(outcomes.commits.is_empty(), "{id}");
            assert!(outcomes.prs.is_empty() && outcomes.ci_runs.is_empty());
        }
    }

    #[test]
    fn a_pull_request_is_found_by_its_number() {
        let conn = store();
        link(&conn, "s1", "abc123", 1.0);
        became(&conn, "abc123", &json!([]), None);
        conn.execute("UPDATE commit_outcomes SET pr_number = 7", [])
            .unwrap();
        pull(&conn, "o/r", 7, "ours", &json!({}));
        pull(&conn, "o/r", 8, "other", &json!({}));
        pull(&conn, "x/r", 7, "not ours", &json!({}));
        assert_eq!(titles(&conn, "s1"), ["ours"]);
    }

    #[test]
    fn a_pull_request_that_only_mentions_a_commit_is_not_it() {
        let conn = store();
        link(&conn, "s1", "abc123", 1.0);
        link(&conn, "s1", "def456", 1.0);
        let base = json!({"base": {"sha": "abc123"}, "body": "after abc123"});
        pull(&conn, "o/r", 1, "after it", &base);
        pull(
            &conn,
            "o/r",
            2,
            "merged",
            &json!({"merge_commit_sha": "def456"}),
        );
        // Of both, and there once.
        let both = json!({"head": {"sha": "abc123"}, "merge_commit_sha": "def456"});
        pull(&conn, "o/r", 3, "of both", &both);
        assert_eq!(titles(&conn, "s1"), ["of both", "merged"]);
    }

    #[test]
    fn what_a_webhook_said_is_not_passed_on() {
        let conn = store();
        link(&conn, "s1", "abc123", 1.0);
        pull(
            &conn,
            "o/r",
            7,
            "a title",
            &json!({"head": {"sha": "abc123"}}),
        );
        conn.execute(
            "INSERT INTO ci_runs (provider, repo_slug, run_id, commit_sha, status, raw_json) \
             VALUES ('github', 'o/r', 'run-1', 'abc123', 'success', '{}')",
            [],
        )
        .unwrap();
        let outcomes = Reader::new(&conn).unwrap().session("s1").unwrap();
        let pull = json!({
            "provider": "github", "repo_slug": "o/r", "pr_number": 7, "title": "a title",
            "state": "merged", "merged_at": "2026-07-02", "reverted_at": null, "author": "me",
        });
        let run = json!({
            "provider": "github", "repo_slug": "o/r", "run_id": "run-1", "commit_sha": "abc123",
            "status": "success", "workflow_name": null, "started_ts": null, "completed_ts": null,
        });
        assert_eq!((outcomes.prs, outcomes.ci_runs), (vec![pull], vec![run]));
    }
}
