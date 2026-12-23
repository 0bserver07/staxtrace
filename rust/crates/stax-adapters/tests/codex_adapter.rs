//! Codex's logs on disk: which there are, and what is read from them now and later.
//!
//! What the lines mean is tested beside the reader.

mod support;

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use stax_adapters::base::{Record, SessionRef, SourceAdapter};
use stax_adapters::codex::CodexAdapter;
use stax_adapters::contract::assert_contract;
use support::TempDir;

/// The first line of a session's log.
fn first(id: &str, cwd: &str) -> String {
    let about = json!({"id": id, "cwd": cwd, "originator": "codex-tui"});
    line("session_meta", about)
}

fn line(kind: &str, payload: Value) -> String {
    let line = json!({"timestamp": "2026-10-01T08:00:00Z", "type": kind, "payload": payload});
    format!("{line}\n")
}

fn message(role: &str, text: &str) -> String {
    let content = json!([{"type": "output_text", "text": text}]);
    let item = json!({"type": "message", "role": role, "content": content});
    line("response_item", item)
}

fn tokens(input: i64) -> String {
    let usage = json!({"input_tokens": input, "output_tokens": 5});
    line("token_usage_record", json!({"usage": usage}))
}

/// A log of three requests: with two calls that are answered before the tokens
/// come, with a failure in the background, and with nothing but text.
fn session(id: &str) -> Vec<String> {
    let call = |id: &str, command: &str| {
        let given = json!({"cmd": command}).to_string();
        let item = json!({"type": "function_call", "name": "exec_command", "call_id": id, "arguments": given});
        line("response_item", item)
    };
    let answer = |id: &str, text: &str| {
        let item = json!({"type": "function_call_output", "call_id": id, "output": text});
        line("response_item", item)
    };
    let end = |command: &str, code: i64| {
        let item = json!({"type": "CommandExecution", "id": "item", "command": ["sh", "-c", command],
            "exit_code": code, "aggregated_output": "out"});
        line("event_msg", json!({"type": "item_completed", "item": item}))
    };
    let running =
        "Chunk ID: 1\nWall time: 10 seconds\nProcess running with session ID 7\nOutput:\n";
    vec![
        first(id, "/srv/shop"),
        line(
            "turn_context",
            json!({"cwd": "/srv/shop", "model": "gpt-6-sol"}),
        ),
        message("user", "Check the shop."),
        message("assistant", "I look."),
        call("c1", "ls"),
        call("c2", "make"),
        end("ls", 0),
        answer(
            "c1",
            "Chunk ID: 1\nWall time: 0 seconds\nProcess exited with code 0\nOutput:\nout",
        ),
        answer("c2", running),
        tokens(100),
        message("assistant", "It builds."),
        end("make", 2),
        tokens(200),
        message("user", "Thanks."),
        message("assistant", "You're welcome."),
        tokens(300),
    ]
}

/// Say that `file` was changed so long ago.
fn age(file: &Path, seconds: u64) {
    let then = SystemTime::now() - Duration::from_secs(seconds);
    let file = File::options().write(true).open(file).unwrap();
    file.set_modified(then).unwrap();
}

const NOW: u64 = 0;
const HOURS_AGO: u64 = 7_300;

/// `text` packed, though not made smaller.
fn packed(text: &str) -> Vec<u8> {
    let size = u32::try_from(text.len()).unwrap();
    let mut packed = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    packed.extend(size.to_le_bytes());
    let mut blocks = text.as_bytes().chunks(100_000).peekable();
    while let Some(block) = blocks.next() {
        let is_last = u32::from(blocks.peek().is_none());
        let header = (u32::try_from(block.len()).unwrap() << 3) | is_last;
        packed.extend(&header.to_le_bytes()[..3]);
        packed.extend(block);
    }
    packed
}

/// The folder Codex keeps its logs in.
struct Home(TempDir);

impl Home {
    fn new() -> Self {
        Self(TempDir::new("codex"))
    }

    fn adapter(&self) -> CodexAdapter {
        CodexAdapter::with_home(self.0.path())
    }

    /// Write a log of today's folder.
    fn write(&self, name: &str, text: &str, seconds_ago: u64) -> PathBuf {
        let file = self.0.write(&format!("sessions/2026/10/01/{name}"), text);
        age(&file, seconds_ago);
        file
    }
}

fn ids(sessions: &[SessionRef]) -> Vec<&str> {
    sessions
        .iter()
        .map(|session| &*session.session_id)
        .collect()
}

/// Who said each message, what, and the input it took.
fn said(messages: &[Record]) -> Vec<(&str, &str, i64)> {
    messages
        .iter()
        .map(|message| (&*message.role, &*message.content_text, message.input_tokens))
        .collect()
}

#[test]
fn every_log_is_found_with_its_session() {
    let home = Home::new();
    let log = session("s1").concat();
    let file = home.write("rollout-1-s1.jsonl", &log, NOW);
    home.write("rollout-2-s2.jsonl", &first("s2", ""), NOW);
    // An app's, and one of 2025, which wasn't wrapped yet.
    let app = first("s3", "/srv/docs").replace("codex-tui", "a browser extension");
    home.write("rollout-3-s3.jsonl", &app, NOW);
    let old = json!({"id": "s4", "timestamp": "2025-08-01T08:00:00Z", "instructions": null});
    home.write("rollout-4-s4.jsonl", &format!("{old}\n"), NOW);
    // The user puts sessions away.
    home.0.write(
        "archived_sessions/rollout-5-s5.jsonl",
        &first("s5", "/srv/shop"),
    );

    // None of these is a log.
    home.write("rollout-6.jsonl", "[1, 2, 3]\n", NOW);
    home.write("rollout-7.jsonl", &message("user", "no first line"), NOW);
    home.write("rollout-8.jsonl", "", NOW);
    home.write("notes.jsonl", &first("s9", "/srv/shop"), NOW);
    home.write("rollout-10.txt", &first("s10", "/srv/shop"), NOW);

    let sessions = home.adapter().enumerate();
    assert_eq!(ids(&sessions), ["s5", "s1", "s2", "s3", "s4"]);
    let projects = sessions.iter().map(|session| &*session.project_slug);
    assert_eq!(
        projects.collect::<Vec<_>>(),
        [
            "-srv-shop",
            "-srv-shop",
            "codex-s2",
            "-srv-docs",
            "codex-s4"
        ]
    );
    let first = &sessions[1];
    assert_eq!((&*first.provider, &first.file_path), ("codex", &file));
    assert_eq!(first.file_size, u64::try_from(log.len()).unwrap());
    assert!(first.file_mtime > 0.0);
}

#[test]
fn nothing_is_found_where_codex_was_never_used() {
    let home = Home::new();
    let adapter = home.adapter();
    assert!(adapter.enumerate().is_empty());
    let folders = ["sessions", "archived_sessions"].map(|name| home.0.path().join(name));
    assert_eq!(adapter.watch_paths(), folders);
    assert_eq!(adapter.source_roots(), folders);
}

#[test]
fn a_packed_log_is_the_same_as_before() {
    let home = Home::new();
    let log = session("s1").concat();
    let file = home.write("rollout-1-s1.jsonl", &log, HOURS_AGO);
    let adapter = home.adapter();
    let before = adapter.enumerate().remove(0);
    let messages = adapter.read(&before, 0);

    let name = file.with_extension("jsonl.zst");
    std::fs::write(&name, packed(&log)).unwrap();
    age(&name, HOURS_AGO);
    // Both are there for a moment, and are one log.
    assert_eq!(adapter.enumerate().len(), 1);
    std::fs::remove_file(&file).unwrap();
    let after = adapter.enumerate().remove(0);
    assert_eq!(after.file_path, before.file_path);
    assert_eq!(after.file_size, before.file_size);
    assert!((after.file_mtime - before.file_mtime).abs() < 2.0);
    assert_eq!(adapter.read(&after, 0), messages);
    let since = messages[3].seq;
    assert_eq!(adapter.read(&after, since), messages[4..]);
}

#[test]
fn changed_files_are_named_as_in_the_whole_list() {
    let home = Home::new();
    let one = home.write("rollout-1-s1.jsonl", &session("s1").concat(), NOW);
    home.write("rollout-2-s2.jsonl", &session("s2").concat(), NOW);
    let text = home.write("notes.txt", "", NOW);
    let adapter = home.adapter();
    let gone = one.with_file_name("rollout-3-s3.jsonl");
    // The system names them with links resolved, and a log may be packed by now.
    let resolved = |file: &Path| {
        let folder = file.parent().unwrap().canonicalize().unwrap();
        folder.join(file.file_name().unwrap())
    };
    let zst = resolved(&one).with_extension("jsonl.zst");
    let changed = [
        resolved(&one),
        zst,
        resolved(&text),
        resolved(&gone),
        PathBuf::from("/srv"),
    ];
    let all = adapter.enumerate();
    assert_eq!(adapter.sessions_in(&changed), all[..1]);
    assert!(adapter.sessions_in(&[]).is_empty());
}

#[test]
fn reading_can_go_on_from_any_message() {
    let home = Home::new();
    home.write("rollout-1-s1.jsonl", &session("s1").concat(), HOURS_AGO);
    let adapter = home.adapter();
    let log = adapter.enumerate().remove(0);
    let all = adapter.read(&log, 0);
    assert_eq!(all.len(), 7);
    for (nth, message) in all.iter().enumerate() {
        assert_eq!(
            adapter.read(&log, message.seq),
            all[nth + 1..],
            "after {nth}"
        );
    }
}

/// Read a log as it grows, at each of `lengths`, with the adapter that `adapter`
/// gives for each reading, and once more when nothing has been added for hours.
fn read_growing(
    text: &str,
    lengths: &[usize],
    mut adapter: impl FnMut(&Home) -> CodexAdapter,
) -> Vec<Record> {
    let home = Home::new();
    let file = home.write("rollout-1-s1.jsonl", "", NOW);
    let mut messages: Vec<Record> = Vec::new();
    let mut read = |home: &Home| {
        let adapter = adapter(home);
        let since = messages.last().map_or(0, |last| last.seq);
        for log in adapter.enumerate() {
            messages.extend(adapter.read(&log, since));
        }
    };
    let mut from = 0;
    for &length in lengths {
        let mut open = OpenOptions::new().append(true).open(&file).unwrap();
        open.write_all(&text.as_bytes()[from..length]).unwrap();
        from = length;
        read(&home);
    }
    age(&file, HOURS_AGO);
    read(&home);
    messages
}

#[test]
fn a_log_that_grows_gives_the_same_messages_as_a_finished_one() {
    let lines = session("s1");
    let text = lines.concat();
    let expected = read_growing(&text, &[text.len()], Home::adapter);
    assert_eq!(expected.len(), 7);

    let ends: Vec<usize> = lines
        .iter()
        .scan(0, |at, line| {
            *at += line.len();
            Some(*at)
        })
        .collect();
    // It may be read while a line is being written.
    let halves: Vec<usize> = ends.iter().flat_map(|end| [end - 20, *end]).collect();
    for lengths in [&ends, &halves] {
        // The dashboard has one adapter for all readings.
        let mut kept = None;
        let one = |home: &Home| kept.get_or_insert_with(|| home.adapter()).clone();
        assert_eq!(read_growing(&text, lengths, one), expected);
        // Every command has its own.
        assert_eq!(read_growing(&text, lengths, Home::adapter), expected);
    }
}

#[test]
fn a_reply_waits_for_its_tokens_until_nothing_more_can_come() {
    let home = Home::new();
    let text = [
        first("s1", "/srv/shop"),
        message("user", "Hi"),
        message("assistant", "Hello."),
    ];
    let file = home.write("rollout-1-s1.jsonl", &text.concat(), NOW);
    let adapter = home.adapter();
    let log = adapter.enumerate().remove(0);
    assert!(!adapter.is_unfinished(&log), "it hasn't been read");
    let messages = adapter.read(&log, 0);
    assert_eq!(said(&messages), [("user", "Hi", 0)]);
    assert!(adapter.is_unfinished(&log));

    age(&file, HOURS_AGO);
    let log = adapter.enumerate().remove(0);
    let rest = adapter.read(&log, messages[0].seq);
    assert_eq!(said(&rest), [("assistant", "Hello.", 0)]);
    assert!(!adapter.is_unfinished(&log));

    // They came after all: the user slept over it.
    let mut open = OpenOptions::new().append(true).open(&file).unwrap();
    open.write_all(tokens(100).as_bytes()).unwrap();
    let log = adapter.enumerate().remove(0);
    let late = adapter.read(&log, rest[0].seq);
    assert_eq!(said(&late), [("assistant", "", 100)]);
}

#[test]
fn a_log_that_was_replaced_is_read_from_its_beginning() {
    let home = Home::new();
    let adapter = home.adapter();
    home.write("rollout-1-s1.jsonl", &session("s1").concat(), NOW);
    let log = adapter.enumerate().remove(0);
    assert_eq!(adapter.read(&log, 0).len(), 7);
    let text = [
        first("s1", "/srv/shop"),
        message("assistant", "Hi."),
        tokens(9),
    ];
    home.write("rollout-1-s1.jsonl", &text.concat(), NOW);
    let log = adapter.enumerate().remove(0);
    assert_eq!(said(&adapter.read(&log, 0)), [("assistant", "Hi.", 9)]);
}

#[test]
fn it_keeps_what_every_adapter_promises() {
    let home = Home::new();
    home.write("rollout-1-s1.jsonl", &session("s1").concat(), HOURS_AGO);
    assert_contract(&home.adapter());
}

/// The logs in the repository, one with a damaged line.
#[test]
fn the_fixtures_are_read_whole() {
    let read = |folder: &str| {
        let adapter = CodexAdapter::with_sessions_root(support::fixture(folder));
        let sessions = adapter.enumerate();
        assert_eq!(sessions.len(), 1);
        adapter.read(&sessions[0], 0)
    };
    let messages = read("tests/mock-data/codex-sessions");
    assert_eq!(
        said(&messages),
        [
            ("user", "Hello, please help me refactor this function.", 0),
            ("assistant", "Here is the refactor.", 1_000),
            ("assistant", "Done with the second step.", 700),
            ("user", "Thanks, that worked.", 0),
        ]
    );
    assert_eq!(messages[1].tools, ["Read", "Bash"]);
    assert_eq!(
        (messages[1].cache_read_tokens, messages[1].output_tokens),
        (200, 350)
    );
    assert_eq!(
        (messages[2].cache_read_tokens, messages[2].output_tokens),
        (100, 200)
    );

    let messages = read("tests/fixtures/beta_normalizers/codex");
    assert_eq!(
        said(&messages),
        [
            ("user", "do the thing", 0),
            ("assistant", "thing one done", 1_000),
            ("assistant", "thing two done", 800),
        ]
    );
}
