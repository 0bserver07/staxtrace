//! `stax attribute`: which session made a commit, and what became of the commits
//! of a session.

use std::collections::BTreeMap;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::Value;
use stax_core::queries::pytime;
use stax_etl::ingest::commits;
use stax_etl::ingest::{Clock as _, SystemClock};
use stax_reports::outcome_attribution::{Found, attribute_commit, attribute_session};
use stax_reports::render::render_json;

use crate::click::{Output, PROGRAM, UsageError};
use crate::reports::{IngestFlags, guard_refresh, open_store};

/// `stax attribute`.
#[derive(Debug, Args)]
pub struct AttributeArgs {
    /// The subcommand.
    #[command(subcommand)]
    pub verb: AttributeVerb,
}

/// Its subcommands.
#[derive(Debug, Subcommand)]
pub enum AttributeVerb {
    /// Which session made a commit, and what became of it.
    Commit(AttributeCommitArgs),
    /// Which commits a session made, and what became of them.
    Session(AttributeSessionArgs),
    /// Look for the commits of all sessions again, not only of new ones.
    ///
    /// The dashboard and the other two commands do it for what is new.
    Backfill(AttributeBackfillArgs),
}

/// `stax attribute commit`.
#[derive(Debug, Args)]
pub struct AttributeCommitArgs {
    /// The hash of the commit, or its first characters
    #[arg(value_name = "SHA")]
    pub sha: String,
    /// What both take.
    #[command(flatten)]
    pub how: AttributeFlags,
}

/// `stax attribute session`.
#[derive(Debug, Args)]
pub struct AttributeSessionArgs {
    /// The id of the session, or its first characters
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
    /// What both take.
    #[command(flatten)]
    pub how: AttributeFlags,
}

/// What both take.
#[derive(Debug, Args)]
pub struct AttributeFlags {
    /// Leave out links that are less sure than this, from 0 to 1
    #[arg(long = "min-confidence", value_name = "FLOAT", default_value = "0.5",
          value_parser = share)]
    pub min_confidence: f64,
    /// Output format
    #[arg(long = "format", value_name = "FMT", default_value = "text",
          value_parser = ["text", "json"])]
    pub format: String,
    /// Whether new sessions are read first.
    #[command(flatten)]
    pub ingest: IngestFlags,
}

/// `stax attribute backfill`.
#[derive(Debug, Args)]
pub struct AttributeBackfillArgs {
    /// Only commits newer than this. Accepts '7d', '1w', '1m', '24h', or an ISO
    /// date/datetime. Default: all of them
    #[arg(long = "since", value_name = "TEXT", allow_hyphen_values = true)]
    pub since: Option<String>,
}

fn share(given: &str) -> Result<f64, String> {
    given
        .parse()
        .ok()
        .filter(|share| (0.0..=1.0).contains(share))
        .ok_or_else(|| "is not a number from 0 to 1".to_owned())
}

/// Run `stax attribute`.
///
/// # Errors
/// When the store can't be opened or read.
pub fn run_attribute(args: &AttributeArgs) -> Result<Output> {
    let conn = open_store()?;
    let now = SystemClock.unix_seconds();
    let (what, id, how) = match &args.verb {
        AttributeVerb::Commit(args) => ("commit", &args.sha, &args.how),
        AttributeVerb::Session(args) => ("session", &args.session_id, &args.how),
        AttributeVerb::Backfill(args) => {
            let since = match pytime::parse_since(args.since.as_deref()) {
                Ok(since) => since.and_then(|since| pytime::parse_iso(&since)),
                Err(why) => {
                    let why = why.to_string();
                    let error = UsageError::bad_parameter(
                        "attribute backfill",
                        "[OPTIONS]",
                        "--since",
                        &why,
                    );
                    return Ok(Output::usage(&error, PROGRAM));
                }
            };
            #[allow(clippy::cast_possible_truncation, reason = "seconds since 1970")]
            let since = since.map(|since| since as i64);
            let done = commits::link(&conn, None, since, now, &|| true)?;
            return Ok(Output::ok(format!(
                "{} in {} that a session made or had a part in.\n",
                counted(done.commits, "commit"),
                counted(done.repositories, "repository"),
            )));
        }
    };
    guard_refresh(&conn, &how.ingest)?;
    commits::link_new(&conn, now, &|| true)?;
    let least = how.min_confidence;
    let found = if what == "commit" {
        attribute_commit(&conn, id, least)?
    } else {
        attribute_session(&conn, id, least)?
    };
    let found = match found {
        Found::One(found) => found,
        Found::Several => {
            return Ok(failed(&format!("Several {what}s start with {id}.")));
        }
        Found::Nothing if what == "commit" && least > 0.0 => {
            return Ok(failed(&format!(
                "No session is known to have made commit {id}. \
                 `--min-confidence 0` shows guesses too."
            )));
        }
        Found::Nothing => return Ok(failed(&format!("No session is known for {what} {id}."))),
    };
    Ok(Output::ok(match how.format.as_str() {
        "json" => format!("{}\n", render_json(&found)),
        _ if what == "commit" => commit_text(&found),
        _ => session_text(&found),
    }))
}

fn failed(why: &str) -> Output {
    Output {
        stdout: String::new(),
        stderr: format!("{why}\n"),
        code: 1,
    }
}

fn counted(count: usize, what: &str) -> String {
    match (count, what.strip_suffix('y')) {
        (1, _) => format!("1 {what}"),
        (_, Some(start)) => format!("{count} {start}ies"),
        (_, None) => format!("{count} {what}s"),
    }
}

fn text<'a>(of: &'a Value, key: &str) -> &'a str {
    of[key].as_str().unwrap_or_default()
}

fn number(of: &Value, key: &str) -> usize {
    of[key]
        .as_u64()
        .and_then(|number| usize::try_from(number).ok())
        .unwrap_or(0)
}

fn list<'a>(of: &'a Value, key: &str) -> &'a [Value] {
    of[key].as_array().map_or(&[], Vec::as_slice)
}

fn day(of: &Value, key: &str) -> String {
    text(of, key).chars().take(10).collect()
}

fn short(sha: &str) -> &str {
    sha.get(..10).unwrap_or(sha)
}

/// `claude-opus-5-5, $0.42, worked`
fn session_line(session: &Value) -> String {
    let cost = session["cost_usd"].as_f64();
    let parts = [
        text(session, "model").to_owned(),
        cost.map(|cost| format!("${cost:.2}")).unwrap_or_default(),
        text(session, "outcome").to_owned(),
    ];
    let known: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    known.join(", ")
}

/// Why the session is linked to the commit.
fn reason(session: &Value) -> String {
    let how = &session["evidence"];
    match text(how, "by") {
        "answer" => "git told it this hash".to_owned(),
        "message" => "it committed with this message".to_owned(),
        "time" => "it was running git when the commit was made".to_owned(),
        _ => format!(
            "it was the last to edit {} of the {} before",
            number(how, "edited"),
            counted(number(how, "of"), "file"),
        ),
    }
}

/// Pull requests, checks, later commits and reverts, one line each.
fn became(found: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    for pull in list(found, "pull_requests") {
        lines.push(format!(
            "pull request #{} is {}: {}",
            number(pull, "pr_number"),
            text(pull, "state"),
            text(pull, "title"),
        ));
    }
    let mut checks: BTreeMap<&str, usize> = BTreeMap::new();
    for run in list(found, "ci_runs") {
        *checks.entry(text(run, "status")).or_default() += 1;
    }
    if !checks.is_empty() {
        let checks = checks
            .iter()
            .map(|(status, count)| format!("{count} {status}"));
        lines.push(format!("checks: {}", checks.collect::<Vec<_>>().join(", ")));
    }
    let later = number(found, "later_commits");
    if later > 0 {
        lines.push(format!(
            "{} changed the same files in the 30 days after, the last on {}",
            counted(later, "commit"),
            day(found, "last_later_at"),
        ));
    }
    lines
}

fn commit_text(commit: &Value) -> String {
    let mut out = format!(
        "{}\n  commit {} of {}, {}, {}\n",
        text(commit, "subject"),
        short(text(commit, "commit_sha")),
        text(commit, "repo_slug"),
        day(commit, "committed_at"),
        counted(number(commit, "files"), "file"),
    );
    for session in list(commit, "sessions") {
        let how = match text(session, "link_type") {
            "authored" => "made by",
            "co-authored" => "with edits of",
            _ => "probably made by",
        };
        out.push_str(&format!(
            "\n  {how} session {}\n    {}\n    confidence {:.2}: {}\n",
            text(session, "session_id"),
            session_line(session),
            session["confidence"].as_f64().unwrap_or(0.0),
            reason(session),
        ));
    }
    let mut lines = became(commit);
    if !text(commit, "reverted_by").is_empty() {
        lines.push(format!(
            "taken back on {} by {}",
            day(commit, "reverted_at"),
            short(text(commit, "reverted_by")),
        ));
    }
    if !lines.is_empty() {
        out.push_str(&format!("\n  {}\n", lines.join("\n  ")));
    }
    out
}

fn session_text(session: &Value) -> String {
    let commits = list(session, "commits");
    let mut out = format!(
        "Session {}\n  {}, {}\n\n",
        text(session, "session_id"),
        day(session, "first_ts"),
        session_line(session),
    );
    if commits.is_empty() {
        out.push_str("  No commits of it are known.\n");
        return out;
    }
    for commit in commits {
        let back = match text(commit, "reverted_by") {
            "" => String::new(),
            _ => format!("  (taken back on {})", day(commit, "reverted_at")),
        };
        out.push_str(&format!(
            "  {}  {}  {:.2}  {}{back}\n",
            short(text(commit, "commit_sha")),
            day(commit, "committed_at"),
            commit["confidence"].as_f64().unwrap_or(0.0),
            text(commit, "subject"),
        ));
    }
    let mut lines = became(session);
    let reverted = number(session, "reverted");
    if reverted > 0 {
        lines.push(format!("{} taken back", counted(reverted, "commit")));
    }
    if !lines.is_empty() {
        out.push_str(&format!("\n  {}\n", lines.join("\n  ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn commit() -> Value {
        json!({
            "commit_sha": "1a2b3c4d5e6f", "repo_slug": "me/shop", "subject": "fix: the total",
            "committed_at": "2026-12-20T14:03:00+00:00", "files": 3,
            "sessions": [
                {"session_id": "s1", "model": "claude-opus-5-5", "cost_usd": 0.421,
                 "link_type": "authored", "confidence": 1.0, "outcome": "worked",
                 "evidence": {"by": "message", "message_id": 7}},
                {"session_id": "s2", "model": null, "cost_usd": 0.0,
                 "link_type": "co-authored", "confidence": 0.53, "outcome": null,
                 "evidence": {"by": "files", "files": ["a.rs"], "edited": 1, "of": 3}},
            ],
            "pull_requests": [{"pr_number": 42, "state": "merged", "title": "Totals"}],
            "ci_runs": [{"status": "success"}, {"status": "failure"}, {"status": "success"}],
            "later_commits": 1, "last_later_at": "2026-12-23T09:00:00+00:00",
            "reverted_by": "9f8e7d6c5b4a", "reverted_at": "2026-12-24T10:00:00+00:00",
        })
    }

    #[test]
    fn a_commit_is_told_with_its_sessions_and_what_became_of_it() {
        assert_eq!(
            commit_text(&commit()),
            "\
fix: the total
  commit 1a2b3c4d5e of me/shop, 2026-12-20, 3 files

  made by session s1
    claude-opus-5-5, $0.42, worked
    confidence 1.00: it committed with this message

  with edits of session s2
    $0.00
    confidence 0.53: it was the last to edit 1 of the 3 files before

  pull request #42 is merged: Totals
  checks: 1 failure, 2 success
  1 commit changed the same files in the 30 days after, the last on 2026-12-23
  taken back on 2026-12-24 by 9f8e7d6c5b
"
        );
    }

    #[test]
    fn a_session_is_told_with_its_commits() {
        let mut one = commit();
        one["confidence"] = json!(1.0);
        let mut session = json!({
            "session_id": "s1", "model": "claude-opus-5-5", "cost_usd": 0.421,
            "first_ts": "2026-12-20T13:00:00+00:00", "commits": [one],
            "pull_requests": [], "ci_runs": [], "later_commits": 0, "last_later_at": null,
            "reverted": 1,
        });
        assert_eq!(
            session_text(&session),
            "\
Session s1
  2026-12-20, claude-opus-5-5, $0.42

  1a2b3c4d5e  2026-12-20  1.00  fix: the total  (taken back on 2026-12-24)

  1 commit taken back
"
        );
        session["commits"] = json!([]);
        assert!(session_text(&session).ends_with("  No commits of it are known.\n"));
    }

    #[test]
    fn a_confidence_is_from_0_to_1() {
        assert_eq!(share("0.7"), Ok(0.7));
        for wrong in ["1.5", "-1", "NaN", "much", ""] {
            assert!(share(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn counts_have_their_plural() {
        assert_eq!(counted(1, "repository"), "1 repository");
        assert_eq!(counted(0, "repository"), "0 repositories");
        assert_eq!(counted(2, "commit"), "2 commits");
    }
}
