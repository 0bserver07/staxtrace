//! Runs `git`, and tells which commands of a session made a commit.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use stax_core::queries::paths;

/// Config overrides for every `git` this crate spawns. The verbs are read-only,
/// but a repository's own `.git/config` can still make them run programs: the
/// fsmonitor hook on `status`/`log`, hooks, and GPG through
/// `log.showSignature`. Disabled up front, before any repo config is consulted
/// (L6/L7 of the 2026-11-13 review).
const SAFE_CONFIG: [&str; 8] = [
    "-c",
    "core.fsmonitor=",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "log.showSignature=false",
    // Names of files as they are, not `"caf\303\251"`.
    "-c",
    "core.quotePath=false",
];

/// What `git -C dir <args>` prints. None if it fails, or takes longer than
/// `limit`.
///
/// The pipe is drained on a thread of its own: a long log is more than it holds,
/// and `git` would wait for a reader that waits for `git`.
pub(crate) fn output(dir: &Path, args: &[&str], limit: Duration) -> Option<String> {
    let mut child = Command::new("git")
        .args(SAFE_CONFIG)
        .arg("-C")
        .arg(dir)
        .args(args)
        // Nothing here may wait for an answer, for the network or for a lock.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut printed = Vec::new();
        let _ = stdout.read_to_end(&mut printed);
        printed
    });

    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let printed = reader.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&printed).into_owned())
}

/// The folder with the files of the repository that `dir` is in, and the folder
/// where its history is, which all its worktrees share. None if it is in none.
///
/// Read from the disk instead of asked of `git`: this is done for every folder
/// that a session edited in.
pub(crate) fn repository(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let top = dir.ancestors().find(|dir| dir.join(".git").exists())?;
    let link = top.join(".git");
    if link.is_dir() {
        return Some((top.to_path_buf(), link));
    }
    // A worktree has a file there: `gitdir: /shop/.git/worktrees/fix`.
    let text = std::fs::read_to_string(&link).ok()?;
    let to = top.join(text.trim().strip_prefix("gitdir:")?.trim());
    let history = match to.parent() {
        Some(up) if up.ends_with("worktrees") => up.parent()?.to_path_buf(),
        // A submodule has a history of its own.
        _ => to,
    };
    Some((top.to_path_buf(), history))
}

/// What makes a commit out of what is there. A rebase makes them anew, for whoever
/// made them first.
const COMMITTING: [&str; 5] = ["commit", "merge", "revert", "cherry-pick", "am"];

/// What can stand before a command and changes nothing about it.
const BEFORE: [&str; 14] = [
    "if", "then", "else", "elif", "do", "while", "until", "!", "time", "command", "exec", "env",
    "nice", "sudo",
];

/// Whether a shell line has a command in it that makes a commit.
pub(crate) fn makes_commit(line: &str) -> bool {
    line.contains("git")
        && COMMITTING.iter().any(|verb| line.contains(verb))
        && !commit_folders(line, Path::new("/")).is_empty()
}

/// Whether a shell line has the message for its commit in it.
pub(crate) fn has_message(line: &str) -> bool {
    let commands = commands(line);
    let commits = commands
        .iter()
        .filter(|words| words.iter().any(|word| word == "commit"));
    commits.flatten().any(|word| {
        // `-m`, `-am`, `-qm"fix"`, `--message=fix`.
        let short = word
            .strip_prefix('-')
            .filter(|short| !short.starts_with('-'));
        let letters = short.map(|short| short.split(' ').next().unwrap_or_default());
        word.starts_with("--message") || letters.is_some_and(|letters| letters.contains('m'))
    })
}

/// The folders in which a shell line makes commits, if it starts in `from`. Those
/// that only the shell knew, as after `cd "$(mktemp -d)"`, are None.
pub(crate) fn commit_folders(line: &str, from: &Path) -> Vec<Option<PathBuf>> {
    let mut variables = HashMap::new();
    let mut here = Some(from.to_path_buf());
    let mut found = Vec::new();
    for command in commands(line) {
        let mut words = command
            .iter()
            .map(|word| expand(word, &variables))
            .peekable();
        let mut set = Vec::new();
        while let Some(word) = words.peek() {
            let number = word.parse::<f64>().is_ok();
            if let Some((name, value)) = assignment(word) {
                set.push((name.to_owned(), value.to_owned()));
            } else if !BEFORE.contains(&word.as_str()) && !word.starts_with('-') && !number {
                break;
            }
            words.next();
        }
        let Some(program) = words.next() else {
            // Without a command after it, the variable is there for the rest.
            variables.extend(set);
            continue;
        };
        match program.as_str() {
            "export" => {
                let words: Vec<String> = words.collect();
                let set = words.iter().filter_map(|word| assignment(word));
                variables.extend(set.map(|(name, value)| (name.to_owned(), value.to_owned())));
            }
            "cd" | "pushd" => {
                let to = words.find(|word| !word.starts_with('-'));
                here = to.map_or_else(paths::home_dir, |to| folder(here.as_deref(), &to));
            }
            _ if program == "git" || program.ends_with("/git") => {
                let mut dir = here.clone();
                while let Some(option) = words.next_if(|word| word.starts_with('-')) {
                    match option.as_str() {
                        "-C" => dir = words.next().and_then(|to| folder(dir.as_deref(), &to)),
                        "-c" | "--git-dir" | "--work-tree" => drop(words.next()),
                        _ => {}
                    }
                }
                if words
                    .next()
                    .is_some_and(|verb| COMMITTING.contains(&verb.as_str()))
                {
                    found.push(dir);
                }
            }
            _ => {}
        }
    }
    found
}

fn home_text() -> Option<String> {
    paths::home_dir().map(|home| paths::path_to_string(&home))
}

/// `to` as seen from `from`. None if it has something in it that is not known.
fn folder(from: Option<&Path>, to: &str) -> Option<PathBuf> {
    if to.contains(['$', '`']) || to == "-" {
        return None;
    }
    let to = match to.strip_prefix('~') {
        Some("") => return paths::home_dir(),
        Some(rest) => paths::join(&home_text()?, rest.strip_prefix('/')?),
        None => to.to_owned(),
    };
    let from = from.map(paths::path_to_string);
    let windows = from.as_ref().is_some_and(|from| from.contains('\\'));
    let to = match drive_of_git_bash(&to).filter(|_| windows) {
        Some(path) => path,
        None if paths::is_absolute(&to) => to,
        None => paths::join(&from?, &to),
    };
    Some(PathBuf::from(paths::tidy(&to)))
}

/// Git Bash, where agents on Windows run their commands, writes `C:\code` as
/// `/c/code`.
fn drive_of_git_bash(path: &str) -> Option<String> {
    let mut parts = path.strip_prefix('/')?.splitn(2, '/');
    let drive = parts.next().filter(|drive| {
        drive.len() == 1 && drive.starts_with(|ch: char| ch.is_ascii_alphabetic())
    })?;
    let rest = parts.next().unwrap_or_default().replace('/', r"\");
    Some(format!(r"{}:\{rest}", drive.to_ascii_uppercase()))
}

/// `NAME=value`.
fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let mut letters = name.chars();
    let first = letters.next()?;
    let named = first.is_ascii_alphabetic() || first == '_';
    (named && letters.all(|c| c.is_ascii_alphanumeric() || c == '_')).then_some((name, value))
}

/// `word`, with `$NAME` and `${NAME}` replaced where the line said what they are.
fn expand(word: &str, variables: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut rest = word;
    while let Some((before, after)) = rest.split_once('$') {
        out.push_str(before);
        let braced = after
            .strip_prefix('{')
            .and_then(|after| after.split_once('}'));
        let end = after
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(after.len());
        let (name, left) = braced.unwrap_or_else(|| after.split_at(end));
        let known = variables.get(name).cloned();
        match known.or_else(|| (name == "HOME").then(home_text).flatten()) {
            Some(value) => {
                out.push_str(&value);
                rest = left;
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out + rest
}

/// The commands of a shell line, as words. What is in quotes is one word, and the
/// text of a here-document is left out: both can say "git commit" and not mean it.
fn commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut ends = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next().filter(|next| *next != '\n') {
                    word.get_or_insert_default().push(next);
                }
            }
            '\'' => {
                let quoted = chars.by_ref().take_while(|c| *c != '\'');
                word.get_or_insert_default().extend(quoted);
            }
            '"' => {
                let word = word.get_or_insert_default();
                while let Some(c) = chars.next().filter(|c| *c != '"') {
                    match c {
                        '\\' => word.extend(chars.next()),
                        c => word.push(c),
                    }
                }
            }
            '$' if chars.peek() == Some(&'{') => {
                let word = word.get_or_insert_default();
                word.push('$');
                for c in chars.by_ref() {
                    word.push(c);
                    if c == '}' {
                        break;
                    }
                }
            }
            '#' if word.is_none() => while chars.next_if(|c| *c != '\n').is_some() {},
            '<' if chars.next_if_eq(&'<').is_some() => {
                // `<<<` gives a line, not a document.
                if chars.next_if_eq(&'<').is_none() {
                    ends.push(here_document(&mut chars));
                }
            }
            '\n' | ';' | '&' | '|' | '(' | ')' | '`' => {
                let last = commands.last_mut().expect("there is always one");
                last.extend(word.take());
                if !last.is_empty() {
                    commands.push(Vec::new());
                }
                if c == '\n' {
                    for end in ends.drain(..) {
                        skip_to(&mut chars, &end);
                    }
                }
            }
            c if c.is_whitespace() => {
                let last = commands.last_mut().expect("there is always one");
                last.extend(word.take());
            }
            c => word.get_or_insert_default().push(c),
        }
    }
    let last = commands.last_mut().expect("there is always one");
    last.extend(word);
    commands
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// What ends the document that `<<` announces.
fn here_document(chars: &mut Chars<'_>) -> String {
    while chars
        .next_if(|c| matches!(c, '-' | ' ' | '\'' | '"' | '\\'))
        .is_some()
    {}
    let mut end = String::new();
    while let Some(c) = chars.next_if(|c| c.is_alphanumeric() || *c == '_') {
        end.push(c);
    }
    while chars.next_if(|c| matches!(c, '\'' | '"')).is_some() {}
    end
}

fn skip_to(chars: &mut Chars<'_>, end: &str) {
    while chars.peek().is_some() {
        let line: String = chars.by_ref().take_while(|c| *c != '\n').collect();
        if line.trim() == end {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(line: &str) -> Vec<String> {
        commit_folders(line, Path::new("/shop"))
            .into_iter()
            .map(|dir| dir.map_or("?".to_owned(), |dir| dir.display().to_string()))
            .collect()
    }

    #[test]
    fn a_command_that_commits_is_found_wherever_it_stands_in_the_line() {
        for line in [
            "git commit -m fix",
            "git add -A && git commit -qm 'fix: a; b'",
            "cargo test 2>&1 | tail -3; git commit -F msg",
            "if cargo test; then git commit -m x; fi",
            "nice -n 5 git -c user.name=me --no-pager commit -m x",
            "GIT_AUTHOR_NAME=me /usr/bin/git commit -m x",
            "out=$(git commit -m x)",
            "git \\\n  commit -m x",
            "cat > msg <<'EOF'\nfix: it's done\nEOF\ngit commit -F msg",
            "git cherry-pick abc && echo done",
            "git merge --no-ff topic",
        ] {
            assert_eq!(folders(line), ["/shop"], "{line}");
            assert!(makes_commit(line), "{line}");
        }
    }

    #[test]
    fn a_message_is_seen_however_it_is_given() {
        for line in [
            "git commit -m x",
            "git commit -qam 'x y'",
            "git commit --message=x",
        ] {
            assert!(has_message(line), "{line}");
        }
        for line in [
            "git commit -F msg",
            "git commit --amend --no-edit",
            "python -m pytest && git commit -F msg",
        ] {
            assert!(!has_message(line), "{line}");
        }
    }

    #[test]
    fn what_only_mentions_a_commit_makes_none() {
        for line in [
            "git log --grep commit",
            "git merge-base main HEAD",
            "git commit-tree abc",
            "git show commit",
            "echo 'git commit -m x'",
            "echo git commit",
            "grep -rn \"git commit\" docs",
            "cat > notes.md <<EOF\ngit commit -m x\nEOF",
            "# git commit -m x",
            "git stash && git rebase main",
            "gh pr merge 12",
        ] {
            assert!(!makes_commit(line), "{line}");
        }
    }

    #[test]
    fn the_folder_is_the_one_the_line_went_to() {
        for (line, folder) in [
            ("cd web && git commit -m x", "/shop/web"),
            ("cd /srv/docs; git commit -m x", "/srv/docs"),
            ("cd ../docs && git commit -m x", "/docs"),
            ("git -C /srv/docs commit -m x", "/srv/docs"),
            ("cd /srv && git -C docs commit -m x", "/srv/docs"),
            ("S=/tmp/x; cd $S/rc && git commit -m x", "/tmp/x/rc"),
            (
                "export S=/tmp/x\ncd \"${S}/a b\"\ngit commit -m x",
                "/tmp/x/a b",
            ),
            ("cd \"$(mktemp -d)\" && git commit -m x", "?"),
            ("cd $NOWHERE_SET && git commit -m x", "?"),
            ("cd $NOWHERE_SET && cd /srv && git commit -m x", "/srv"),
        ] {
            assert_eq!(folders(line), [folder], "{line}");
        }
        let twice = "git commit -m x && cd /srv && git commit -m y";
        assert_eq!(folders(twice), ["/shop", "/srv"]);
    }

    #[test]
    fn git_bash_has_its_own_name_for_a_drive() {
        let shop = Path::new(r"C:\code\shop");
        for (to, found) in [
            ("/d/docs", r"D:\docs"),
            ("/c", r"C:\"),
            ("../docs", r"C:\code\docs"),
            (r"D:\docs", r"D:\docs"),
            ("/tmp/x", "/tmp/x"),
        ] {
            assert_eq!(folder(Some(shop), to), Some(PathBuf::from(found)), "{to}");
        }
        let unix = folder(Some(Path::new("/shop")), "/d/docs");
        assert_eq!(unix, Some(PathBuf::from("/d/docs")));
    }

    #[test]
    fn a_line_cut_off_anywhere_is_read_to_its_end() {
        let line =
            "cd \"$S/${x}\" && cat <<-'EOF' > a\nit's\nEOF\ngit -C \\\n b commit -m \"$(c)\" # é";
        for (end, _) in line.char_indices() {
            let _ = folders(&line[..end]);
        }
    }

    #[test]
    fn worktrees_share_the_history_of_their_repository() {
        let dir = std::env::temp_dir().join(format!("stax-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shop = dir.join("shop");
        std::fs::create_dir_all(shop.join(".git/worktrees/fix")).unwrap();
        std::fs::create_dir_all(shop.join("src/a")).unwrap();
        std::fs::create_dir_all(dir.join("fix/src")).unwrap();
        std::fs::create_dir_all(shop.join("lib")).unwrap();
        let to = shop.join(".git/worktrees/fix");
        std::fs::write(dir.join("fix/.git"), format!("gitdir: {}\n", to.display())).unwrap();
        std::fs::write(shop.join("lib/.git"), "gitdir: ../.git/modules/lib\n").unwrap();

        let history = shop.join(".git");
        let of = |dir: PathBuf| repository(&dir);
        assert_eq!(
            of(shop.join("src/a")),
            Some((shop.clone(), history.clone()))
        );
        assert_eq!(
            of(shop.join("src/gone/b")),
            Some((shop.clone(), history.clone()))
        );
        assert_eq!(of(dir.join("fix/src")), Some((dir.join("fix"), history)));
        let library = of(shop.join("lib")).unwrap();
        assert!(library.1.ends_with(".git/modules/lib"), "{library:?}");
        assert_eq!(of(dir.join("elsewhere")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
