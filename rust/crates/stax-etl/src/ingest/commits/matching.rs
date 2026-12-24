//! Who made a commit, by what sessions ran and edited, and what became of it.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};

use super::history::{Commit, History};

/// Below this a link is a guess, and nothing shows it unless it is asked for.
pub const SURE: f64 = 0.5;

/// A link less likely than this isn't kept.
const LEAST: f64 = 0.2;

/// The most sessions that a commit is linked to by the files they edited.
const MOST_BY_FILES: usize = 5;

/// A command was running when a commit was made, and nothing else says it made it.
const RAN: f64 = 0.95;
/// The same, and it was told another message than the commit has.
const RAN_WITH_ANOTHER: f64 = 0.6;
/// All files of a commit were last edited in one session.
const EDITED: f64 = 0.8;

const DAY: i64 = 86_400;

/// How long before a commit an edit may be.
const EDITED_BEFORE: i64 = 7 * DAY;

/// How long after a commit others count as what became of it.
pub(super) const LATER: i64 = 30 * DAY;

/// The most later commits that are kept.
const MOST_LATER: usize = 50;

/// Clocks and whole seconds.
const SLACK: i64 = 3;

/// How far from its command a commit with the same message may be.
const FAR: i64 = 120;

/// A command that makes commits.
#[derive(Debug, Clone, Default)]
pub(super) struct Run {
    pub(super) session: String,
    pub(super) message: i64,
    /// When it started, and when its answer was there.
    pub(super) from: i64,
    pub(super) to: i64,
    /// Its letters and digits.
    pub(super) said: String,
    /// It has a message for the commit in it.
    pub(super) has_message: bool,
    /// The hashes in what git answered.
    pub(super) answered: Vec<String>,
}

/// A file that a session wrote to.
#[derive(Debug, Clone)]
pub(super) struct Edit {
    pub(super) session: String,
    pub(super) at: i64,
    pub(super) path: String,
}

/// What sessions did in one repository.
#[derive(Debug, Default)]
pub(super) struct Work {
    pub(super) runs: Vec<Run>,
    pub(super) edits: Vec<Edit>,
    /// Edits in a folder that is gone. Their paths are whole.
    pub(super) elsewhere: Vec<Edit>,
}

/// A session that a commit is from.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Link {
    pub(super) session: String,
    pub(super) kind: &'static str,
    pub(super) confidence: f64,
    pub(super) evidence: Value,
}

/// The letters and digits of `text`: quotes and line ends are written in many ways
/// in a command.
pub(super) fn squeeze(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The hashes in what `git commit` answers: `[main 1a2b3c4] fix: it`.
pub(super) fn answered(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for part in text.split('[').skip(1) {
        let Some((inside, _)) = part.split_once(']') else {
            continue;
        };
        let hash = inside.rsplit(' ').next().unwrap_or_default();
        let is_one = (7..=40).contains(&hash.len()) && hash.chars().all(|c| c.is_ascii_hexdigit());
        if is_one && inside.contains(' ') && inside.len() < 200 {
            found.push(hash.to_owned());
        }
    }
    found
}

/// The sessions of each commit, in the order of `history.commits`.
pub(super) fn links(history: &History, work: &Work) -> Vec<Vec<Link>> {
    let mut links = authored(&history.commits, &work.runs);
    // A commit of somebody else that changes the same files is not a session's.
    let mut own: HashSet<&str> = history.own.iter().map(String::as_str).collect();
    let made_here = history.commits.iter().zip(&links);
    own.extend(
        made_here
            .filter(|(_, links)| !links.is_empty())
            .map(|(commit, _)| commit.email.as_str()),
    );
    let edits = Edits::of(work);
    let mut changed: HashMap<&str, i64> = HashMap::new();
    let mut same_time: Vec<&str> = Vec::new();
    let mut time = i64::MIN;
    for (commit, links) in history.commits.iter().zip(&mut links) {
        if commit.written > time {
            changed.extend(same_time.drain(..).map(|file| (file, time)));
            time = commit.written;
        }
        if own.contains(commit.email.as_str()) {
            let by_files = edits.last_before(commit, &changed);
            links.extend(
                by_files
                    .into_iter()
                    .filter_map(|link| {
                        let authors = links.iter().filter(|link| link.confidence >= SURE);
                        let mut authors = authors.map(|link| &link.session).peekable();
                        let kind = match authors.peek() {
                            Some(_) => "co-authored",
                            None => "inferred-by-touch",
                        };
                        let known = links.iter().any(|known| known.session == link.session);
                        (!known).then_some(Link { kind, ..link })
                    })
                    .collect::<Vec<_>>(),
            );
        }
        same_time.extend(commit.files.iter().map(String::as_str));
    }
    links
}

/// The commits that were made while a command ran that makes them.
fn authored(commits: &[Commit], runs: &[Run]) -> Vec<Vec<Link>> {
    struct Claim<'a> {
        run: &'a Run,
        by: &'static str,
        confidence: f64,
    }
    let mut times: Vec<(i64, usize)> = Vec::new();
    for (index, commit) in commits.iter().enumerate() {
        times.push((commit.written, index));
        if commit.made != commit.written {
            times.push((commit.made, index));
        }
    }
    times.sort_unstable();

    let mut claims: BTreeMap<usize, Vec<Claim<'_>>> = BTreeMap::new();
    for run in runs {
        let start = times.partition_point(|(time, _)| *time < run.from - FAR);
        let near = times[start..]
            .iter()
            .take_while(|(time, _)| *time <= run.to + FAR);
        let mut done = HashSet::new();
        for (time, index) in near {
            let commit = &commits[*index];
            let subject = squeeze(&commit.subject);
            let while_running = (run.from - SLACK..=run.to + SLACK).contains(time);
            let (by, confidence) = if run.answered.iter().any(|sha| commit.sha.starts_with(sha)) {
                ("answer", 1.0)
            } else if subject.len() >= 8 && run.said.contains(&subject) {
                ("message", 1.0)
            } else if while_running && run.has_message {
                ("time", RAN_WITH_ANOTHER)
            } else if while_running {
                ("time", RAN)
            } else {
                continue;
            };
            if done.insert(*index) {
                claims.entry(*index).or_default().push(Claim {
                    run,
                    by,
                    confidence,
                });
            }
        }
    }

    let mut links = vec![Vec::new(); commits.len()];
    for (index, claims) in claims {
        let certain = claims.iter().any(|claim| claim.by != "time");
        // Of two that ran at the time, the one that took a second is more likely
        // to be the one than the one that took ten minutes.
        let weight = |run: &Run| {
            #[allow(clippy::cast_precision_loss, reason = "seconds of a command")]
            let seconds = (run.to - run.from).max(0) as f64;
            1.0 / (seconds + 2.0)
        };
        let whole: f64 = claims.iter().map(|claim| weight(claim.run)).sum();
        let mut of_commit: Vec<Link> = Vec::new();
        for claim in &claims {
            if certain && claim.by == "time" {
                continue;
            }
            let share = if certain {
                1.0
            } else {
                weight(claim.run) / whole
            };
            let confidence = rounded(claim.confidence * share);
            let session = &claim.run.session;
            if let Some(known) = of_commit.iter_mut().find(|link| link.session == *session) {
                known.confidence = rounded(known.confidence + confidence).min(1.0);
                continue;
            }
            of_commit.push(Link {
                session: session.clone(),
                kind: "authored",
                confidence,
                evidence: json!({"by": claim.by, "message_id": claim.run.message}),
            });
        }
        of_commit.retain(|link| link.confidence >= LEAST);
        links[index] = of_commit;
    }
    links
}

/// The edits in a repository, to look a file up in.
struct Edits<'a> {
    by_path: HashMap<&'a str, Vec<&'a Edit>>,
    by_name: HashMap<&'a str, Vec<&'a Edit>>,
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl<'a> Edits<'a> {
    fn of(work: &'a Work) -> Self {
        let mut by_path: HashMap<_, Vec<_>> = HashMap::new();
        for edit in &work.edits {
            by_path.entry(edit.path.as_str()).or_default().push(edit);
        }
        let mut by_name: HashMap<_, Vec<_>> = HashMap::new();
        for edit in &work.elsewhere {
            by_name.entry(name(&edit.path)).or_default().push(edit);
        }
        Self { by_path, by_name }
    }

    /// The last edit of `file` in that time.
    fn last(&self, file: &str, after: i64, until: i64) -> Option<&'a Edit> {
        let here = self.by_path.get(file).into_iter().flatten();
        let elsewhere = self.by_name.get(name(file)).into_iter().flatten();
        let elsewhere = elsewhere.filter(|edit| {
            let folder = edit.path.strip_suffix(file);
            folder.is_some_and(|folder| folder.ends_with('/'))
        });
        here.chain(elsewhere)
            .filter(|edit| edit.at > after && edit.at <= until)
            .max_by_key(|edit| edit.at)
            .copied()
    }

    /// The sessions that were the last to edit files of `commit` before it, since
    /// the commit before that `changed` them.
    fn last_before(&self, commit: &Commit, changed: &HashMap<&str, i64>) -> Vec<Link> {
        let mut sessions: BTreeMap<&str, (Vec<&str>, i64)> = BTreeMap::new();
        for file in &commit.files {
            let before = changed.get(file.as_str()).copied().unwrap_or(i64::MIN);
            let after = before.max(commit.written - EDITED_BEFORE);
            if let Some(edit) = self.last(file, after, commit.written + SLACK) {
                let (files, at) = sessions.entry(&edit.session).or_default();
                files.push(file);
                *at = edit.at.max(*at);
            }
        }
        #[allow(clippy::cast_precision_loss, reason = "a number of files")]
        let count = |files: usize| files as f64;
        let edited: usize = sessions.values().map(|(files, _)| files.len()).sum();
        // A file that no session edited may be made by a tool, or by hand.
        let whole = count(edited) + count(commit.files.len() - edited) / 2.0;
        let mut links: Vec<Link> = sessions
            .into_iter()
            .map(|(session, (files, at))| {
                let old = if commit.written - at > DAY { 0.8 } else { 1.0 };
                Link {
                    session: session.to_owned(),
                    kind: "inferred-by-touch",
                    confidence: rounded(EDITED * count(files.len()) / whole * old),
                    evidence: json!({
                        "by": "files",
                        "files": files.iter().take(10).collect::<Vec<_>>(),
                        "edited": files.len(),
                        "of": commit.files.len(),
                    }),
                }
            })
            .filter(|link| link.confidence >= LEAST)
            .collect();
        links.sort_by(|a, b| b.confidence.total_cmp(&a.confidence));
        links.truncate(MOST_BY_FILES);
        links
    }
}

fn rounded(confidence: f64) -> f64 {
    (confidence * 100.0).round() / 100.0
}

/// What became of a commit.
#[derive(Debug, Default, Clone, PartialEq)]
pub(super) struct Later {
    /// The commits of others in the next [`LATER`] that changed one of its files.
    pub(super) commits: Vec<usize>,
    /// The one that took it back.
    pub(super) reverted_by: Option<usize>,
}

/// Files that change with nearly every commit, whatever it is about.
fn always_changes(file: &str) -> bool {
    let name = name(file).to_ascii_lowercase();
    let lock = [".lock", "-lock.json", "-lock.yaml", "go.sum"];
    name.starts_with("changelog") || lock.iter().any(|end| name.ends_with(end))
}

/// What became of the commits that have a session.
pub(super) fn later(history: &History, links: &[Vec<Link>]) -> HashMap<usize, Later> {
    let commits = &history.commits;
    let sessions = |index: usize| {
        let sure = links[index].iter().filter(|link| link.confidence >= SURE);
        sure.map(|link| link.session.as_str())
    };
    let mut by_file: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, commit) in commits.iter().enumerate() {
        for file in commit.files.iter().filter(|file| !always_changes(file)) {
            by_file.entry(file).or_default().push(index);
        }
    }
    let mut found: HashMap<usize, Later> = HashMap::new();
    for (index, commit) in commits.iter().enumerate() {
        if links[index].is_empty() {
            continue;
        }
        let mine: HashSet<&str> = sessions(index).collect();
        let mut after = BTreeMap::new();
        for file in &commit.files {
            let changed = by_file.get(file.as_str()).map_or(&[][..], Vec::as_slice);
            let start = changed.partition_point(|other| commits[*other].written <= commit.written);
            for other in &changed[start..] {
                let next = &commits[*other];
                if next.written > commit.written + LATER {
                    break;
                }
                if next.subject != commit.subject && !sessions(*other).any(|s| mine.contains(s)) {
                    // Once, if it is there as it was before a rebase too.
                    after.insert((next.written, next.subject.as_str()), *other);
                }
            }
        }
        found.insert(
            index,
            Later {
                commits: after.into_values().take(MOST_LATER).collect(),
                reverted_by: None,
            },
        );
    }
    for (index, by) in reverts(history) {
        if let Some(later) = found.get_mut(&index) {
            later.reverted_by = Some(by);
        }
    }
    found
}

/// The commits that were taken back, and by which.
fn reverts(history: &History) -> Vec<(usize, usize)> {
    let commits = &history.commits;
    let position = |sha: &str| {
        commits
            .iter()
            .position(|commit| commit.sha.starts_with(sha))
    };
    let mut found: Vec<(usize, usize)> = Vec::new();
    for (sha, by) in &history.reverts {
        found.extend(position(sha).zip(position(by)));
    }
    // GitHub's button names the pull request, and no hash.
    for (by, commit) in commits.iter().enumerate() {
        let title = commit.subject.strip_prefix("Revert \"");
        let Some((title, _)) = title.and_then(|title| title.rsplit_once('"')) else {
            continue;
        };
        let of = commits[..by]
            .iter()
            .rposition(|commit| commit.subject == title);
        found.extend(
            of.filter(|of| !found.iter().any(|(known, _)| known == of))
                .map(|of| (of, by)),
        );
    }
    found
}

/// The commits that came in with a pull request whose branch had `head` on top of
/// `base`, and that was put in as `merged`.
pub(super) fn of_pull_request(
    commits: &[Commit],
    head: &str,
    base: &str,
    merged: &str,
) -> Vec<usize> {
    let by_sha: HashMap<&str, usize> = commits
        .iter()
        .enumerate()
        .map(|(index, commit)| (commit.sha.as_str(), index))
        .collect();
    let walk = |from: &str, stop: &HashSet<usize>| {
        let mut seen = HashSet::new();
        let mut next: Vec<usize> = by_sha.get(from).copied().into_iter().collect();
        while let Some(index) = next.pop() {
            if !stop.contains(&index) && seen.insert(index) {
                let parents = commits[index].parents.iter();
                next.extend(parents.filter_map(|sha| by_sha.get(sha.as_str())));
            }
        }
        seen
    };
    let mut found: Vec<usize> = if by_sha.contains_key(base) {
        walk(head, &walk(base, &HashSet::new()))
            .into_iter()
            .collect()
    } else {
        // Where the branch began isn't known, only where it ends.
        by_sha.get(head).copied().into_iter().collect()
    };
    found.extend(by_sha.get(merged));
    found.sort_unstable();
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_760_000_000;

    fn commit(sha: &str, at: i64, subject: &str, files: &[&str]) -> Commit {
        Commit {
            sha: sha.repeat(20),
            parents: Vec::new(),
            written: T + at,
            made: T + at,
            email: "me@example.com".to_owned(),
            subject: subject.to_owned(),
            files: files.iter().map(|&file| file.to_owned()).collect(),
        }
    }

    fn history(commits: Vec<Commit>) -> History {
        History {
            commits,
            own: HashSet::from(["me@example.com".to_owned()]),
            reverts: Vec::new(),
        }
    }

    fn run(session: &str, from: i64, to: i64, command: &str) -> Run {
        Run {
            session: session.to_owned(),
            from: T + from,
            to: T + to,
            said: squeeze(command),
            has_message: command.contains("-m"),
            ..Run::default()
        }
    }

    fn edit(session: &str, at: i64, path: &str) -> Edit {
        let (session, path) = (session.to_owned(), path.to_owned());
        Edit {
            session,
            at: T + at,
            path,
        }
    }

    /// Session, kind and confidence of each link of each commit.
    fn found(history: &History, work: &Work) -> Vec<Vec<(String, &'static str, f64)>> {
        let of = |link: Link| (link.session, link.kind, link.confidence);
        links(history, work)
            .into_iter()
            .map(|links| links.into_iter().map(of).collect())
            .collect()
    }

    fn link(session: &str, kind: &'static str, confidence: f64) -> (String, &'static str, f64) {
        (session.to_owned(), kind, confidence)
    }

    #[test]
    fn a_session_that_commits_with_that_message_is_the_author() {
        let history = history(vec![commit("aa", 5, "fix: the cart's total", &["a.rs"])]);
        let command = r"git commit -m 'fix: the cart'\''s total'";
        let runs = vec![
            run("s", 0, 6, command),
            run("other", 0, 9, "git commit -F x"),
        ];
        let work = Work {
            runs,
            ..Work::default()
        };
        assert_eq!(found(&history, &work), [[link("s", "authored", 1.0)]]);
    }

    #[test]
    fn the_answer_of_git_names_the_commit() {
        let history = history(vec![commit("ab", 5, "wip", &["a.rs"])]);
        let answered = answered(r#"{"stdout":"[main (root-commit) abababa] wip\n 1 file [x]"}"#);
        assert_eq!(answered, ["abababa"]);
        let runs = vec![Run {
            answered,
            ..run("s", 0, 6, "git commit -m x")
        }];
        let work = Work {
            runs,
            ..Work::default()
        };
        assert_eq!(found(&history, &work), [[link("s", "authored", 1.0)]]);
    }

    #[test]
    fn a_commit_made_while_the_command_ran_is_nearly_as_sure() {
        let history = history(vec![
            commit("aa", 5, "fix: total", &["a.rs"]),
            commit("bb", 300, "docs: later", &["b.rs"]),
        ]);
        let work = Work {
            runs: vec![run("s", 0, 6, "git commit -F msg")],
            ..Work::default()
        };
        assert_eq!(
            found(&history, &work),
            [vec![link("s", "authored", 0.95)], vec![]]
        );
        // It said what it commits, and this is something else.
        let work = Work {
            runs: vec![run("s", 0, 6, "git commit -m nope")],
            ..Work::default()
        };
        assert_eq!(found(&history, &work)[0], [link("s", "authored", 0.6)]);
    }

    #[test]
    fn of_two_commands_at_the_time_the_shorter_one_did_it() {
        let history = history(vec![commit("aa", 300, "fix: total", &["a.rs"])]);
        let long = run("long", 0, 600, "make test && git commit -F msg");
        let runs = vec![long.clone(), run("short", 299, 301, "git commit -F msg")];
        let links = found(
            &history,
            &Work {
                runs,
                ..Work::default()
            },
        );
        assert_eq!(links, [[link("short", "authored", 0.94)]]);
        // Nothing tells two of the same length apart.
        let runs = vec![
            long.clone(),
            Run {
                session: "twin".to_owned(),
                ..long
            },
        ];
        let links = found(
            &history,
            &Work {
                runs,
                ..Work::default()
            },
        );
        let both = [
            link("long", "authored", 0.48),
            link("twin", "authored", 0.48),
        ];
        assert_eq!(links, [both]);
    }

    #[test]
    fn a_rebased_commit_keeps_its_session() {
        let mut moved = commit("bb", 5, "fix: total", &["a.rs"]);
        moved.made = T + 90_000;
        let history = history(vec![commit("aa", 5, "fix: total", &["a.rs"]), moved]);
        let work = Work {
            runs: vec![run("s", 0, 6, "git commit -F msg")],
            ..Work::default()
        };
        let author = [link("s", "authored", 0.95)];
        assert_eq!(found(&history, &work), [author.clone(), author]);
    }

    #[test]
    fn whoever_edited_the_files_last_is_the_likely_one() {
        let history = history(vec![commit("aa", 300, "by hand", &["src/a.rs"])]);
        let edits = vec![edit("early", 0, "src/a.rs"), edit("s", 10, "src/a.rs")];
        let work = Work {
            edits,
            ..Work::default()
        };
        assert_eq!(
            found(&history, &work),
            [[link("s", "inferred-by-touch", 0.8)]]
        );
        // After the commit, or long before.
        let edits = vec![edit("s", 310, "src/a.rs"), edit("s", -8 * DAY, "src/a.rs")];
        assert_eq!(
            found(
                &history,
                &Work {
                    edits,
                    ..Work::default()
                }
            ),
            [[]]
        );
        let edits = vec![edit("s", -2 * DAY, "src/a.rs")];
        let links = found(
            &history,
            &Work {
                edits,
                ..Work::default()
            },
        );
        assert_eq!(links, [[link("s", "inferred-by-touch", 0.64)]]);
    }

    #[test]
    fn a_share_of_the_files_is_a_share_of_the_commit() {
        let files = ["a.rs", "b.rs", "c.rs", "d.rs"];
        let history = history(vec![commit("aa", 300, "by hand", &files)]);
        let edits = vec![
            edit("s", 1, "a.rs"),
            edit("s", 2, "b.rs"),
            edit("t", 3, "c.rs"),
        ];
        let links = found(
            &history,
            &Work {
                edits,
                ..Work::default()
            },
        );
        let both = [
            link("s", "inferred-by-touch", 0.46),
            link("t", "inferred-by-touch", 0.23),
        ];
        assert_eq!(links, [both]);
    }

    #[test]
    fn an_edit_belongs_to_the_next_commit_only() {
        let history = history(vec![
            commit("aa", 100, "one", &["a.rs"]),
            commit("bb", 200, "two", &["a.rs"]),
        ]);
        let edits = vec![edit("s", 50, "a.rs")];
        let links = found(
            &history,
            &Work {
                edits,
                ..Work::default()
            },
        );
        assert_eq!(links, [vec![link("s", "inferred-by-touch", 0.8)], vec![]]);
    }

    #[test]
    fn who_edited_what_another_session_committed_had_a_part_in_it() {
        let history = history(vec![commit("aa", 100, "one", &["a.rs"])]);
        let work = Work {
            runs: vec![run("s", 98, 101, "git commit -F msg")],
            edits: vec![edit("t", 50, "a.rs")],
            elsewhere: Vec::new(),
        };
        let both = [link("s", "authored", 0.95), link("t", "co-authored", 0.8)];
        assert_eq!(found(&history, &work), [both]);
    }

    #[test]
    fn a_commit_of_somebody_else_is_not_linked_by_its_files() {
        let mut theirs = commit("aa", 100, "one", &["a.rs"]);
        theirs.email = "you@example.com".to_owned();
        let work = Work {
            edits: vec![edit("s", 50, "a.rs")],
            ..Work::default()
        };
        assert_eq!(found(&history(vec![theirs]), &work), [[]]);
    }

    #[test]
    fn edits_in_a_worktree_that_is_gone_count() {
        let history = history(vec![commit("aa", 100, "one", &["src/a.rs"])]);
        let elsewhere = vec![
            edit("s", 50, "/tmp/fix/src/a.rs"),
            edit("t", 60, "/tmp/notsrc/a.rs"),
        ];
        let links = found(
            &history,
            &Work {
                elsewhere,
                ..Work::default()
            },
        );
        assert_eq!(links, [[link("s", "inferred-by-touch", 0.8)]]);
    }

    #[test]
    fn what_became_of_a_commit() {
        let day = |day: i64| day * DAY;
        let mut history = history(vec![
            commit("aa", 0, "feat: cart", &["cart.rs", "CHANGELOG.md"]),
            commit("ab", day(1), "feat: more cart", &["cart.rs"]),
            commit("ac", day(2), "fix: cart", &["cart.rs"]),
            commit("ad", day(3), "docs", &["CHANGELOG.md"]),
            commit("ae", day(4), "Revert \"feat: cart\"", &["cart.rs"]),
            commit("af", day(40), "much later", &["cart.rs"]),
        ]);
        // As it was before a rebase.
        history
            .commits
            .insert(3, commit("b0", day(2), "fix: cart", &["cart.rs"]));
        let mine = |confidence| {
            vec![Link {
                session: "s".to_owned(),
                kind: "authored",
                confidence,
                evidence: Value::Null,
            }]
        };
        let mut links = vec![mine(1.0), mine(1.0)];
        links.resize(history.commits.len(), Vec::new());
        let later = later(&history, &links);
        let subjects = |index: usize| -> Vec<&str> {
            let commits = later[&index].commits.iter();
            commits
                .map(|other| history.commits[*other].subject.as_str())
                .collect()
        };
        assert_eq!(subjects(0), ["fix: cart", "Revert \"feat: cart\""]);
        assert_eq!(later[&0].reverted_by, Some(5));
        assert_eq!(later[&1].reverted_by, None);
        assert_eq!(later.len(), 2, "only what has a session");
    }

    #[test]
    fn a_pull_request_is_what_its_branch_added() {
        let mut commits: Vec<Commit> = ["a0", "a1", "b0", "b1", "a2", "fe"]
            .iter()
            .zip(0..)
            .map(|(sha, at)| commit(sha, at, sha, &[]))
            .collect();
        for (child, parents) in [
            (1, vec![0]),
            (2, vec![0]),
            (3, vec![2]),
            (4, vec![1]),
            (5, vec![4, 3]),
        ] {
            commits[child].parents = parents
                .into_iter()
                .map(|p: usize| commits[p].sha.clone())
                .collect();
        }
        let sha = |index: usize| commits[index].sha.as_str();
        assert_eq!(of_pull_request(&commits, sha(3), sha(1), sha(5)), [2, 3, 5]);
        // It began before what was read.
        assert_eq!(of_pull_request(&commits, sha(3), "ff", ""), [3]);
        assert!(of_pull_request(&commits, "ff", "ff", "").is_empty());
    }
}
