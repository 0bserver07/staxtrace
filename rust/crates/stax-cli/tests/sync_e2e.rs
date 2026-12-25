//! Two machines that add up their totals: the real binary, and a stand-in for
//! `ssh` that runs the command here instead of on another machine.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// The place the machines share, and their homes.
struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("stax-sync-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        let ssh = root.join("bin/ssh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\nfor last; do :; done\nexec sh -c \"$last\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(root)
    }

    fn bucket(&self) -> String {
        format!("ssh://box{}", self.0.join("shared").display())
    }

    /// A machine with one session of `tokens` tokens, read into its store.
    fn machine(&self, name: &str, tokens: u32) -> Machine<'_> {
        let machine = Machine {
            place: self,
            home: self.0.join(name),
        };
        let line = format!(
            r#"{{"type":"assistant","uuid":"u-{name}","sessionId":"{name}","cwd":"/code/shop","timestamp":"2026-12-01T10:00:00Z","message":{{"role":"assistant","content":"Done","id":"msg_{name}","model":"claude-opus-4-6","usage":{{"input_tokens":{tokens},"output_tokens":1}}}}}}"#
        );
        let logs = machine.home.join(".claude/projects/-code-shop");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join(format!("{name}.jsonl")), line + "\n").unwrap();
        machine.ok(&["status"]);
        machine
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Machine<'a> {
    place: &'a Place,
    home: PathBuf,
}

impl Machine<'_> {
    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_stax"))
            .args(args)
            .env_clear()
            .env("HOME", &self.home)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.place.0.join("bin").display()),
            )
            .stdin(Stdio::null())
            .output()
            .expect("spawn stax")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success(), "{args:?}: {text}{out:?}");
        text
    }

    fn refused(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn key_file(&self) -> PathBuf {
        self.home.join(".staxtrace/sync-identity")
    }

    fn fingerprint(&self) -> String {
        let status: serde_json::Value =
            serde_json::from_str(&self.ok(&["sync", "status", "--json"])).unwrap();
        status["fingerprint"].as_str().unwrap().to_owned()
    }

    /// What the Devices tab shows for all machines.
    fn all_input_tokens(&self) -> i64 {
        let conn = stax_sync::runner::open_store(&self.home.join(".staxtrace/store.db")).unwrap();
        let merged = stax_sync::merge::merged_overview(&conn).unwrap();
        merged["totals"]["input_tokens"].as_i64().unwrap()
    }
}

#[test]
fn a_second_machine_joins_with_the_key_of_the_first() {
    let place = Place::new("join");
    let bucket = place.bucket();
    let laptop = place.machine("laptop", 100);
    let made = laptop.ok(&["sync", "init", "--bucket", &bucket]);
    assert!(made.contains("--key FILE"), "{made}");
    assert!(!made.contains("AGE-SECRET-KEY-"), "not into a log: {made}");
    assert!(laptop.ok(&["sync", "push"]).contains("Pushed"));

    let desk = place.machine("desk", 20);
    let key = laptop.key_file();
    let joined = desk.ok(&[
        "sync",
        "init",
        "--bucket",
        &bucket,
        "--key",
        key.to_str().unwrap(),
    ]);
    assert!(joined.contains("the same key"), "{joined}");
    assert_eq!(desk.fingerprint(), laptop.fingerprint());
    assert_eq!(
        std::fs::metadata(desk.key_file())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let pulled = desk.ok(&["sync", "pull"]);
    assert!(pulled.contains("from 1 peer(s)"), "{pulled}");
    assert_eq!(desk.all_input_tokens(), 120);

    desk.ok(&["sync", "push"]);
    laptop.ok(&["sync", "pull"]);
    assert_eq!(laptop.all_input_tokens(), 120);
    assert!(laptop.ok(&["sync", "pull"]).contains("nothing new"));
}

#[test]
fn a_key_that_is_here_already_is_not_replaced() {
    let place = Place::new("keep-key");
    let bucket = place.bucket();
    let laptop = place.machine("laptop", 100);
    laptop.ok(&["sync", "init", "--bucket", &bucket]);
    let first = laptop.fingerprint();
    let key = std::fs::read(laptop.key_file()).unwrap();

    // The store is lost, the key isn't.
    std::fs::remove_file(laptop.home.join(".staxtrace/store.db")).unwrap();
    laptop.ok(&["sync", "init", "--bucket", &bucket]);
    assert_eq!(laptop.fingerprint(), first);

    // Another key only when it is asked for.
    let desk = place.machine("desk", 20);
    desk.ok(&["sync", "init", "--bucket", &bucket]);
    let own = desk.fingerprint();
    std::fs::remove_file(desk.home.join(".staxtrace/store.db")).unwrap();
    let given = laptop.key_file();
    let join = ["sync", "init", "--bucket", &bucket, "--key"];
    let join = [&join[..], &[given.to_str().unwrap()]].concat();
    let said = desk.refused(&join);
    assert!(said.contains(&own) && said.contains("--force"), "{said}");
    desk.ok(&[&join[..], &["--force"]].concat());
    assert_eq!(std::fs::read(desk.key_file()).unwrap(), key);
    assert_eq!(desk.fingerprint(), first);
}

#[test]
fn a_store_made_anew_does_not_count_twice() {
    let place = Place::new("anew");
    let bucket = place.bucket();
    let laptop = place.machine("laptop", 100);
    laptop.ok(&["sync", "init", "--bucket", &bucket]);
    laptop.ok(&["sync", "push"]);
    let desk = place.machine("desk", 20);
    let key = laptop.key_file();
    let key = key.to_str().unwrap();
    desk.ok(&["sync", "init", "--bucket", &bucket, "--key", key]);
    desk.ok(&["sync", "pull"]);
    assert_eq!(desk.all_input_tokens(), 120);

    std::fs::remove_file(laptop.home.join(".staxtrace/store.db")).unwrap();
    laptop.ok(&["status"]);
    laptop.ok(&["sync", "init", "--bucket", &bucket]);
    laptop.ok(&["sync", "push"]);
    let pulled = desk.ok(&["sync", "pull"]);
    assert!(pulled.contains("1 peer(s)"), "{pulled}");
    assert_eq!(desk.all_input_tokens(), 120);
}

#[test]
fn another_key_reads_nothing() {
    let place = Place::new("other-key");
    let bucket = place.bucket();
    let laptop = place.machine("laptop", 100);
    laptop.ok(&["sync", "init", "--bucket", &bucket]);
    laptop.ok(&["sync", "push"]);
    let stranger = place.machine("stranger", 20);
    stranger.ok(&["sync", "init", "--bucket", &bucket]);
    let said = stranger.ok(&["sync", "pull"]);
    assert!(said.contains("not encrypted for your key"), "{said}");
    assert_eq!(stranger.all_input_tokens(), 20);
}

#[test]
fn a_place_that_cannot_be_reached_is_said_and_can_be_tried_again() {
    let place = Place::new("offline");
    let laptop = place.machine("laptop", 100);
    laptop.ok(&["sync", "init", "--bucket", &place.bucket()]);
    let ssh = place.0.join("bin/ssh");
    let works = std::fs::read(&ssh).unwrap();
    std::fs::write(
        &ssh,
        "#!/bin/sh\necho 'connect: No route to host' >&2; exit 255\n",
    )
    .unwrap();
    let said = laptop.refused(&["sync", "push"]);
    assert!(said.contains("No route to host"), "{said}");
    std::fs::write(&ssh, works).unwrap();
    assert!(laptop.ok(&["sync", "push"]).contains("Pushed"));
}

#[test]
fn syncing_by_itself_is_switched_on_and_off() {
    let place = Place::new("auto");
    let laptop = place.machine("laptop", 100);
    let enable = ["sync", "auto", "--enable", "--every", "60"];
    assert!(laptop.refused(&enable).contains("stax sync init"));
    laptop.ok(&["sync", "init", "--bucket", &place.bucket()]);
    assert!(
        laptop
            .ok(&["sync", "auto"])
            .contains("doesn't sync by itself")
    );
    let on = laptop.ok(&[&enable[..], &["--keep-months", "6"]].concat());
    assert!(on.contains("every 60 minutes"), "{on}");
    assert!(on.contains("before the last 6"), "{on}");
    assert!(on.contains("The dashboard isn't running"), "{on}");
    let status = laptop.ok(&["sync", "status"]);
    assert!(status.contains("every 60 minutes; not yet"), "{status}");
    laptop.ok(&["sync", "auto", "--disable"]);
    assert!(
        laptop
            .ok(&["sync", "status"])
            .contains("by itself:       no")
    );
}

#[test]
fn a_place_it_does_not_know_is_refused_before_a_key_is_made() {
    let place = Place::new("where");
    let laptop = place.machine("laptop", 100);
    for (url, why) in [
        ("gs://totals", "expected one of: s3://, ssh://"),
        ("ssh://box", "needs an absolute remote directory"),
        ("s3://--profile", "can't be the name of a bucket"),
    ] {
        let said = laptop.refused(&["sync", "init", "--bucket", url]);
        assert!(said.contains(why), "{url}: {said}");
    }
    assert!(!laptop.key_file().exists());
}
