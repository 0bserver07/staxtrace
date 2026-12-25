//! Linking in a real repository, from messages as they are stored.

use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use stax_core::queries::paths::{flatten, path_to_string};

use super::{Linked, Named, iso, link, link_new};

const T: i64 = 1_760_000_000;
const DAY: i64 = 86_400;

/// A repository, and a store with one project in its folder.
struct Shop {
    dir: PathBuf,
    conn: Connection,
}

impl Drop for Shop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Shop {
    fn open(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("stax-commits-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("shop")).unwrap();
        let dir = stax_core::queries::paths::canonical(&dir).unwrap();
        std::fs::write(dir.join("gitconfig"), "").unwrap();
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        let shop = Self { dir, conn };
        shop.git(0, "shop", &["init", "-q", "-b", "main"]);
        shop.git(0, "shop", &["config", "user.email", "me@example.com"]);
        shop.git(0, "shop", &["config", "user.name", "me"]);
        shop.project(1, "shop");
        shop
    }

    fn at(&self, path: &str) -> String {
        path_to_string(&self.dir.join(path)).replace('\\', "/")
    }

    fn git(&self, at: i64, dir: &str, args: &[&str]) -> String {
        let when = format!("{} +0000", T + at);
        let done = Command::new("git")
            .arg("-C")
            .arg(self.dir.join(dir))
            .args(args)
            // Not the hooks and settings of whoever runs this.
            .env("GIT_CONFIG_GLOBAL", self.dir.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_DATE", &when)
            .env("GIT_COMMITTER_DATE", &when)
            .output()
            .unwrap();
        assert!(done.status.success(), "{args:?}: {done:?}");
        String::from_utf8(done.stdout).unwrap().trim().to_owned()
    }

    /// Change `files` and commit them. The hash of it.
    fn commit(&self, at: i64, dir: &str, subject: &str, files: &[&str]) -> String {
        for file in files {
            let path = self.dir.join(dir).join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("{subject} {at}")).unwrap();
        }
        self.git(at, dir, &["add", "-A"]);
        self.git(at, dir, &["commit", "-q", "-m", subject]);
        self.git(at, dir, &["rev-parse", "HEAD"])
    }

    fn project(&self, id: i64, dir: &str) {
        let slug = flatten(&self.at(dir));
        self.conn
            .execute(
                "INSERT INTO projects (id, provider, slug, display_name, first_seen, \
                 last_modified) VALUES (?, 'claude', ?, 'shop', 0, 0)",
                params![id, slug],
            )
            .unwrap();
    }

    /// A tool call in `session`, and its answer after `took` seconds.
    fn call(&self, session: &str, at: i64, took: i64, tool: &str, input: &Value) {
        self.call_in(1, &self.at("shop"), session, at, took, tool, input);
    }

    #[allow(clippy::too_many_arguments)]
    fn call_in(
        &self,
        project: i64,
        cwd: &str,
        session: &str,
        at: i64,
        took: i64,
        tool: &str,
        input: &Value,
    ) {
        let count = |sql: &str| {
            self.conn
                .query_row(sql, [], |row| row.get::<_, i64>(0))
                .unwrap()
        };
        let id = count("SELECT COALESCE(MAX(id), 0) + 1 FROM messages");
        self.conn
            .execute(
                "INSERT INTO sessions (project_id, session_id, first_ts, last_ts, message_count) \
                 VALUES (?, ?, ?, ?, 0) ON CONFLICT DO NOTHING",
                params![project, session, iso(T + at), iso(T + at)],
            )
            .unwrap();
        let call = json!({"cwd": cwd, "message": {"content": [
            {"type": "tool_use", "id": format!("call_{id}"), "name": tool, "input": input}]}});
        let answer = json!({"cwd": cwd, "message": {"content": [
            {"type": "tool_result", "tool_use_id": format!("call_{id}"), "content": "done"}]}});
        for (id, at, role, line) in [
            (id, at, "assistant", call),
            (id + 1, at + took, "user", answer),
        ] {
            self.conn
                .execute(
                    "INSERT INTO messages_unknown (id, session_fk, seq, timestamp, role, \
                     content_text, tools_json, raw_json, input_tokens, output_tokens) \
                     SELECT ?1, id, ?1, ?2, ?3, '', '[]', ?4, 1, 1 FROM sessions \
                     WHERE session_id = ?5",
                    params![id, iso(T + at), role, line.to_string(), session],
                )
                .unwrap();
        }
        self.conn
            .execute(
                "INSERT INTO usage_events (source_message_fk, provider, project_id, session_id, \
                 ts, day, model, role) VALUES (?, 'claude', ?, ?, ?, ?, 'm', 'assistant')",
                params![id, project, session, iso(T + at), &iso(T + at)[..10]],
            )
            .unwrap();
    }

    fn run(&self, session: &str, at: i64, took: i64, command: &str) {
        self.call(session, at, took, "Bash", &json!({"command": command}));
    }

    fn edit(&self, session: &str, at: i64, file: &str) {
        let input = json!({"file_path": self.at(file), "old_string": "a", "new_string": "b"});
        self.call(session, at, 0, "Edit", &input);
    }

    #[allow(clippy::cast_precision_loss)]
    fn link_new(&self, at: i64) -> Linked {
        crate::marts::watermark::refresh_all_marts(&self.conn, "").unwrap();
        link_new(&self.conn, (T + at) as f64, &|| true).unwrap()
    }

    /// Subject, session, kind and confidence of all links, as they were committed.
    fn links(&self) -> Vec<(String, String, String, f64)> {
        self.conn
            .prepare(
                "SELECT o.subject, l.session_id, l.link_type, l.confidence \
                 FROM commit_session_link l JOIN commit_outcomes o USING (repo_slug, commit_sha) \
                 ORDER BY l.committed_at, l.confidence DESC",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }
}

fn is(subject: &str, session: &str, kind: &str, confidence: f64) -> (String, String, String, f64) {
    (
        subject.to_owned(),
        session.to_owned(),
        kind.to_owned(),
        confidence,
    )
}

#[test]
fn a_commit_is_linked_to_the_session_that_ran_it() {
    let shop = Shop::open("ran");
    // Longer than what the mart keeps of a command.
    let long = format!(
        "echo {}\ngit add -A\ngit commit -m 'fix: the total'",
        "x".repeat(900)
    );
    shop.run("s", 0, 6, &long);
    shop.commit(4, "shop", "fix: the total", &["cart.rs"]);
    shop.run("s", 100, 2, "git commit -F msg");
    shop.commit(101, "shop", "docs: the total", &["README.md"]);
    shop.commit(5_000, "shop", "by hand", &["notes.md"]);
    let done = shop.link_new(6_000);
    assert_eq!(
        done,
        Linked {
            repositories: 1,
            commits: 2,
            links: 2
        }
    );
    let both = [
        is("fix: the total", "s", "authored", 1.0),
        is("docs: the total", "s", "authored", 0.95),
    ];
    assert_eq!(shop.links(), both);
}

#[test]
fn a_commit_by_hand_is_linked_to_who_edited_its_files() {
    let shop = Shop::open("edited");
    shop.edit("s", 0, "shop/src/cart.rs");
    shop.run("s", 10, 1, "cargo test");
    shop.commit(300, "shop", "cart", &["src/cart.rs"]);
    shop.link_new(400);
    assert_eq!(shop.links(), [is("cart", "s", "inferred-by-touch", 0.8)]);
}

#[test]
fn looking_again_changes_nothing_and_new_commits_are_added() {
    let shop = Shop::open("again");
    shop.run("s", 0, 6, "git commit -m 'fix: the total'");
    shop.commit(4, "shop", "fix: the total", &["cart.rs"]);
    shop.link_new(10);
    let first = shop.links();
    assert_eq!(
        shop.link_new(20),
        Linked::default(),
        "nothing was done since"
    );
    #[allow(clippy::cast_precision_loss)]
    link(&shop.conn, None, None, (T + 30) as f64, &|| true).unwrap();
    assert_eq!(shop.links(), first);

    shop.run("t", DAY, 6, "git commit -m 'feat: a discount'");
    shop.commit(DAY + 4, "shop", "feat: a discount", &["cart.rs"]);
    shop.link_new(DAY + 10);
    let both = [
        first[0].clone(),
        is("feat: a discount", "t", "authored", 1.0),
    ];
    assert_eq!(shop.links(), both);
    let later: String = shop
        .conn
        .query_row(
            "SELECT later_json FROM commit_outcomes WHERE subject = 'fix: the total'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let head = shop.git(0, "shop", &["rev-parse", "HEAD"]);
    assert_eq!(later, json!([head]).to_string());
}

#[test]
fn what_was_rebased_away_is_forgotten() {
    let shop = Shop::open("rebased");
    shop.commit(-10, "shop", "start", &["a.rs"]);
    shop.run("s", 0, 6, "git commit -m 'fix: the total'");
    shop.commit(4, "shop", "fix: the total", &["cart.rs"]);
    shop.link_new(10);
    shop.run("s", 100, 2, "git commit --amend -m 'fix: the whole total'");
    shop.git(
        101,
        "shop",
        &["commit", "-q", "--amend", "-m", "fix: the whole total"],
    );
    shop.link_new(200);
    assert_eq!(
        shop.links(),
        [is("fix: the whole total", "s", "authored", 1.0)]
    );
}

#[test]
fn worktrees_and_other_folders_are_found() {
    let shop = Shop::open("worktree");
    shop.commit(-10, "shop", "start", &["a.rs"]);
    let there = shop.at("fix");
    shop.git(0, "shop", &["worktree", "add", "-q", "-b", "fix", &there]);
    // The session runs in the shop, and commits in the worktree.
    let command = format!("W={there}; cd $W && git commit -m 'fix: the total'");
    shop.run("s", 10, 2, &command);
    shop.commit(11, "fix", "fix: the total", &["cart.rs"]);
    shop.edit("t", 20, "fix/src/tax.rs");
    shop.commit(30, "fix", "by hand", &["src/tax.rs"]);
    // Another agent's, which is gone.
    shop.edit("u", 40, "shop/.claude/worktrees/agent-1/src/new.rs");
    shop.commit(50, "shop", "by hand too", &["src/new.rs"]);
    shop.git(60, "shop", &["worktree", "remove", "--force", &there]);
    shop.link_new(100);
    let all = [
        is("fix: the total", "s", "authored", 1.0),
        is("by hand", "t", "inferred-by-touch", 0.8),
        is("by hand too", "u", "inferred-by-touch", 0.8),
    ];
    assert_eq!(shop.links(), all);
}

#[test]
fn a_file_of_the_same_name_in_another_repository_is_not_it() {
    let shop = Shop::open("other");
    std::fs::create_dir_all(shop.dir.join("docs")).unwrap();
    shop.git(0, "docs", &["init", "-q"]);
    shop.git(0, "docs", &["config", "user.email", "me@example.com"]);
    shop.git(0, "docs", &["config", "user.name", "me"]);
    shop.edit("s", 0, "docs/README.md");
    shop.commit(10, "shop", "shop", &["README.md"]);
    shop.commit(20, "docs", "docs", &["README.md"]);
    shop.link_new(100);
    assert_eq!(shop.links(), [is("docs", "s", "inferred-by-touch", 0.8)]);
}

#[test]
fn a_commit_knows_its_pull_request_and_that_it_was_taken_back() {
    let shop = Shop::open("pull");
    let base = shop.commit(-10, "shop", "start", &["a.rs"]);
    shop.git(0, "shop", &["switch", "-q", "-c", "topic"]);
    shop.run("s", 0, 6, "git commit -m 'feat: a discount'");
    shop.commit(4, "shop", "feat: a discount", &["cart.rs"]);
    let head = shop.commit(5, "shop", "feat: a discount, tested", &["tests.rs"]);
    shop.git(20, "shop", &["switch", "-q", "main"]);
    shop.git(
        20,
        "shop",
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Merge pull request #7",
            "topic",
        ],
    );
    let first = shop.git(20, "shop", &["rev-parse", &format!("{head}~1")]);
    shop.git(2 * DAY, "shop", &["revert", "--no-edit", &first]);
    let pull = json!({"pull_request": {"head": {"sha": head}, "base": {"sha": base}}});
    let slug = flatten(&shop.at("shop"));
    shop.conn
        .execute(
            "INSERT INTO pr_outcomes (provider, repo_slug, pr_number, state, raw_json) \
             VALUES ('github', ?, 7, 'merged', ?)",
            params![slug, pull.to_string()],
        )
        .unwrap();
    shop.link_new(3 * DAY);
    let known = |subject: &str| -> (Option<i64>, Option<String>, i64) {
        shop.conn
            .query_row(
                "SELECT pr_number, reverted_at, json_array_length(later_json) \
                 FROM commit_outcomes WHERE subject = ?",
                [subject],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    };
    assert_eq!(
        known("feat: a discount"),
        (Some(7), Some(iso(T + 2 * DAY)), 1)
    );
}

#[test]
fn what_was_stopped_is_done_the_next_time() {
    let shop = Shop::open("stopped");
    shop.run("s", 0, 6, "git commit -m 'fix: the total'");
    shop.commit(4, "shop", "fix: the total", &["cart.rs"]);
    crate::marts::watermark::refresh_all_marts(&shop.conn, "").unwrap();
    #[allow(clippy::cast_precision_loss)]
    let stopped = link_new(&shop.conn, (T + 10) as f64, &|| false).unwrap();
    assert_eq!(stopped, Linked::default());
    assert_eq!(shop.link_new(20).links, 1);
}

#[test]
fn a_pull_request_names_its_commits() {
    let named = |head: &str, base: &str, merged: &str| Named {
        head: head.to_owned(),
        base: base.to_owned(),
        merged: merged.to_owned(),
    };
    let pull = json!({"head": {"sha": "a"}, "base": {"sha": "b"}, "merge_commit_sha": "c"});
    assert_eq!(Named::read(&pull.to_string()), named("a", "b", "c"));
    let hook = json!({"action": "closed", "pull_request": pull});
    assert_eq!(Named::read(&hook.to_string()), named("a", "b", "c"));
    let gitlab = json!({"object_attributes": {
        "last_commit": {"id": "a"}, "oldrev": "b", "merge_commit_sha": "c"}});
    assert_eq!(Named::read(&gitlab.to_string()), named("a", "b", "c"));
    for nothing in [
        "",
        "[1, 2]",
        "null",
        r#"{"head": "x", "pull_request": null}"#,
    ] {
        assert_eq!(Named::read(nothing), Named::default(), "{nothing}");
    }
}

#[test]
fn a_folder_that_is_no_repository_is_no_error() {
    let shop = Shop::open("none");
    std::fs::create_dir_all(shop.dir.join("plain")).unwrap();
    shop.project(2, "plain");
    let input = json!({"command": "git commit -m x"});
    shop.call_in(2, &shop.at("plain"), "s", 0, 1, "Bash", &input);
    shop.call_in(2, "/nowhere/at/all", "s", 5, 1, "Bash", &input);
    let edit = json!({"file_path": "/nowhere/at/all/a.rs"});
    shop.call_in(2, "/nowhere/at/all", "s", 9, 1, "Edit", &edit);
    assert_eq!(shop.link_new(10), Linked::default());
    assert!(Path::new(&shop.at("plain")).is_dir());
}
