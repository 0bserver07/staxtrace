//! A session's log grows while it is read. Whatever a read finds, the next one
//! has to go on right behind it.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;

use rusqlite::Connection;
use stax_adapters::base::SourceAdapter;
use stax_adapters::claude::ClaudeAdapter;
use stax_etl::ingest::{FixedClock, ingest_changed};
use stax_etl::normalize::NormalizeContext;
use stax_etl::pricing::PricingEngine;

struct Home {
    dir: PathBuf,
    conn: Connection,
}

impl Home {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("stax-growing-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".claude/projects/-srv-shop")).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        Self { dir, conn }
    }

    fn append(&self, text: &str) {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(".claude/projects/-srv-shop/one.jsonl"))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    /// Read what is new; what the store then holds of the session.
    fn read(&self) -> Vec<String> {
        let adapters: Vec<Box<dyn SourceAdapter>> =
            vec![Box::new(ClaudeAdapter::with_home(self.dir.clone()))];
        let ctx = NormalizeContext::new(PricingEngine::embedded());
        let clock = FixedClock::new(1_800_000_000.0, "2026-12-01T00:00:00+00:00");
        ingest_changed(&self.conn, &adapters, &ctx, &clock, &mut |_, _| {}).unwrap();
        self.conn
            .prepare("SELECT content_text FROM messages ORDER BY seq")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn prompt(text: &str) -> String {
    let line = serde_json::json!({
        "type": "user", "sessionId": "one", "uuid": text, "timestamp": "2026-12-01T00:00:00Z",
        "message": {"role": "user", "content": text},
    });
    format!("{line}\n")
}

const BOOKKEEPING: &str = "{\"type\":\"file-history-snapshot\",\"snapshot\":{}}\n";

#[test]
fn the_line_after_a_read_that_found_no_message_is_not_lost() {
    let home = Home::new("bookkeeping");
    home.append(&prompt("first"));
    assert_eq!(home.read(), ["first"]);
    home.append(BOOKKEEPING);
    assert_eq!(home.read(), ["first"]);
    home.append(&prompt("second"));
    assert_eq!(home.read(), ["first", "second"]);
}

#[test]
fn a_line_read_while_it_is_written_is_read_again_when_it_is_complete() {
    let home = Home::new("half");
    let line = prompt("whole");
    home.append(BOOKKEEPING);
    home.append(&line[..40]);
    assert_eq!(home.read(), [""; 0]);
    home.append(&line[40..]);
    assert_eq!(home.read(), ["whole"]);
}

/// A store whose log moved, or was read by an earlier version, meets lines it has.
#[test]
fn a_log_read_again_from_its_start_goes_on_from_its_end() {
    let home = Home::new("again");
    home.append(&prompt("first"));
    home.append(&prompt("second"));
    home.read();
    home.conn.execute("DELETE FROM ingest_log", []).unwrap();
    assert_eq!(home.read(), ["first", "second"]);
    let resume: i64 = home
        .conn
        .query_row("SELECT processed_offset FROM ingest_log", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(resume, i64::try_from(prompt("first").len()).unwrap());
}
