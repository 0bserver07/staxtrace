//! The repositories that sessions worked in, and the commits in them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use stax_core::queries::paths::{flatten, path_to_string};

use crate::git;

/// The most commits that are looked at in one repository, the latest.
const MOST: &str = "--max-count=20000";

const LOG_TIME: Duration = Duration::from_secs(60);
const CONFIG_TIME: Duration = Duration::from_secs(5);

/// A repository, by what its remote is called. Two clones of one are the same.
pub(super) struct Repo {
    /// `owner/name`, or the folder it is in if it has no remote.
    pub(super) slug: String,
    /// A folder of each clone.
    clones: Vec<PathBuf>,
}

/// Which repository a folder is in.
#[derive(Default)]
pub(super) struct Places {
    /// By folder: the repository and the top folder of its files there.
    folders: HashMap<PathBuf, Option<(usize, PathBuf)>>,
    histories: HashMap<PathBuf, usize>,
    pub(super) repos: Vec<Repo>,
}

/// A file, as the repository calls it.
pub(super) struct Placed {
    pub(super) repo: usize,
    pub(super) path: String,
}

impl Places {
    pub(super) fn of(&mut self, dir: &Path) -> Option<(usize, PathBuf)> {
        if let Some(known) = self.folders.get(dir) {
            return known.clone();
        }
        let found = git::repository(dir).map(|(top, history)| (self.repo(&top, history), top));
        self.folders.insert(dir.to_path_buf(), found.clone());
        found
    }

    fn repo(&mut self, top: &Path, history: PathBuf) -> usize {
        let history = stax_core::queries::paths::canonical(&history).unwrap_or(history);
        if let Some(known) = self.histories.get(&history) {
            return *known;
        }
        let slug = remote_name(top).unwrap_or_else(|| {
            let main = history.parent().filter(|_| history.ends_with(".git"));
            flatten(&path_to_string(main.unwrap_or(&history)))
        });
        let index = match self.repos.iter().position(|repo| repo.slug == slug) {
            Some(index) => index,
            None => {
                let clones = Vec::new();
                self.repos.push(Repo { slug, clones });
                self.repos.len() - 1
            }
        };
        self.repos[index].clones.push(top.to_path_buf());
        self.histories.insert(history, index);
        index
    }

    /// Where a file is, if the folder it was in or one above is in a repository.
    pub(super) fn file(&mut self, file: &Path) -> Option<Placed> {
        let (repo, top) = self.of(file.parent()?)?;
        let path = path_to_string(file.strip_prefix(top).ok()?).replace('\\', "/");
        // In a worktree of an agent that is gone, so its files look like the main
        // folder's.
        let path = [".claude/worktrees/", ".worktrees/"]
            .iter()
            .find_map(|gone| path.strip_prefix(gone)?.split_once('/'))
            .map_or(path.as_str(), |(_, rest)| rest)
            .to_owned();
        Some(Placed { repo, path })
    }
}

/// `owner/name` out of the address of `origin`.
fn remote_name(dir: &Path) -> Option<String> {
    let asked = ["config", "--get", "remote.origin.url"];
    let url = git::output(dir, &asked, CONFIG_TIME)?;
    name_in(url.trim())
}

fn name_in(url: &str) -> Option<String> {
    let url = url.trim_end_matches('/');
    let url = url.strip_suffix(".git").unwrap_or(url);
    let mut parts = url.rsplit(['/', ':']).filter(|part| !part.is_empty());
    let (name, owner) = (parts.next()?, parts.next()?);
    Some(format!("{owner}/{name}"))
}

/// A commit.
#[derive(Debug, Clone, Default)]
pub(super) struct Commit {
    pub(super) sha: String,
    pub(super) parents: Vec<String>,
    /// When it was written. A rebase leaves this as it is.
    pub(super) written: i64,
    /// When it was made as it is now.
    pub(super) made: i64,
    pub(super) email: String,
    pub(super) subject: String,
    pub(super) files: Vec<String>,
}

/// What a repository has.
#[derive(Debug, Default)]
pub(super) struct History {
    /// By when they were written.
    pub(super) commits: Vec<Commit>,
    /// Who commits here.
    pub(super) own: HashSet<String>,
    /// The hash of a commit that was taken back, and of the one that did it.
    pub(super) reverts: Vec<(String, String)>,
}

/// The commits of `repo` since then. None if git doesn't say.
pub(super) fn read(repo: &Repo, since: Option<&str>) -> Option<History> {
    let since = since.map(|since| format!("--since={since}"));
    let mut history = History::default();
    let mut seen = HashSet::new();
    for clone in &repo.clones {
        let log = |more: &[&str]| {
            // What `git stash` puts away is not a commit anybody made.
            let mut asked = vec!["log", "--exclude=refs/stash", "--all", MOST];
            asked.extend(since.as_deref());
            asked.extend(more);
            git::output(clone, &asked, LOG_TIME)
        };
        // A clone without a commit fails.
        let commits = log(&[
            "--no-renames",
            "--name-only",
            "--format=%x1e%H%x1f%P%x1f%at%x1f%ct%x1f%ae%x1f%s",
        ]);
        let commits = commits.unwrap_or_default();
        let commits = commits.split('\x1e').filter_map(commit);
        history
            .commits
            .extend(commits.filter(|commit| seen.insert(commit.sha.clone())));
        let reverts = log(&["--grep=^This reverts commit ", "--format=%x1e%H%x1f%b"]);
        for revert in reverts.unwrap_or_default().split('\x1e') {
            history.reverts.extend(reverted_by(revert));
        }
        if let Some(own) = git::output(clone, &["config", "user.email"], CONFIG_TIME) {
            history.own.insert(own.trim().to_owned());
        }
    }
    if history.commits.is_empty() {
        return None;
    }
    history.commits.sort_by_key(|commit| commit.written);
    Some(history)
}

fn commit(text: &str) -> Option<Commit> {
    let mut lines = text.lines();
    let mut fields = lines.next()?.splitn(6, '\x1f');
    let mut next = || fields.next().map(str::to_owned);
    Some(Commit {
        sha: next()?,
        parents: next()?.split(' ').map(str::to_owned).collect(),
        written: next()?.parse().ok()?,
        made: next()?.parse().ok()?,
        email: next()?,
        subject: next()?,
        files: lines
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
    })
}

fn reverted_by(text: &str) -> Vec<(String, String)> {
    let Some((by, said)) = text.split_once('\x1f') else {
        return Vec::new();
    };
    said.split("This reverts commit ")
        .skip(1)
        .map(|rest| rest.chars().take_while(char::is_ascii_hexdigit).collect())
        .filter(|sha: &String| sha.len() >= 7)
        .map(|sha| (sha, by.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_is_called_as_its_remote_is() {
        for url in [
            "git@github.com:owner/shop.git",
            "https://github.com/owner/shop",
            "https://github.com/owner/shop.git/",
            "ssh://git@example.com:2222/owner/shop.git",
        ] {
            assert_eq!(name_in(url).as_deref(), Some("owner/shop"), "{url}");
        }
        assert_eq!(name_in("/srv/git/shop.git").as_deref(), Some("git/shop"));
        assert_eq!(name_in("shop"), None);
    }

    #[test]
    fn a_commit_is_read_with_its_files() {
        let text = "aa\x1fbb cc\x1f10\x1f20\x1fme@example.com\x1ffix: it\n\na.rs\ncafé/b c.rs\n";
        let read = commit(text).unwrap();
        assert_eq!(read.parents, ["bb", "cc"]);
        assert_eq!((read.written, read.made), (10, 20));
        assert_eq!(read.subject, "fix: it");
        assert_eq!(read.files, ["a.rs", "café/b c.rs"]);
        assert!(commit("").is_none());
        assert!(commit("aa\x1f").is_none());
    }

    #[test]
    fn a_revert_says_what_it_takes_back() {
        let body =
            "dd\x1fThis reverts commit 0123456789abcdef, and\nThis reverts commit fedcba98.\n";
        let of = |sha: &str| (sha.to_owned(), "dd".to_owned());
        assert_eq!(reverted_by(body), [of("0123456789abcdef"), of("fedcba98")]);
        assert!(reverted_by("dd\x1fThis reverts commit it").is_empty());
    }
}
