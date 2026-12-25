//! `stax analyze quality`: marks for sessions, from a model in the user's Ollama.

use std::io::{IsTerminal as _, Write as _};

use anyhow::Result;
use clap::Args;
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::{Value, json};
use stax_core::ollama::{Server, Trouble};
use stax_core::queries::pytime;
use stax_core::title::session_title;
use stax_reports::grading::{GradeError, Grader, MARKS, stored, to_grade};
use stax_reports::render::render_json;

use crate::click::{Output, PROGRAM, UsageError};
use crate::reports::open_store;

/// `stax analyze quality`.
#[derive(Debug, Args)]
pub struct QualityArgs {
    /// The id of the session. Leave it out with --all
    pub session_id: Option<String>,
    /// Grade every session that has no marks yet or went on after it got them,
    /// the newest first
    #[arg(long = "all")]
    pub all: bool,
    /// With --all: only sessions with something newer than this. Accepts '7d', '1w',
    /// '1m', '24h', or an ISO date/datetime
    #[arg(long = "since", value_name = "TEXT", allow_hyphen_values = true)]
    pub since: Option<String>,
    /// With --all: stop after so many sessions
    #[arg(short = 'N', long = "limit", value_name = "N",
          value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: Option<u32>,
    /// The model to ask, by its name in Ollama. Default: the newest one that runs on
    /// this computer
    #[arg(long = "model", value_name = "NAME")]
    pub model: Option<String>,
    /// Grade again what has marks
    #[arg(long = "force")]
    pub force: bool,
    /// Also take a model that runs on Ollama's servers. The sessions are sent there
    #[arg(long = "allow-cloud")]
    pub allow_cloud: bool,
    /// Output format
    #[arg(long = "format", value_name = "FMT", default_value = "text",
          value_parser = ["text", "json"])]
    pub format: String,
}

/// Run `stax analyze quality`.
///
/// # Errors
/// When the store can't be opened, read or written.
pub fn run_quality(args: &QualityArgs) -> Result<Output> {
    run_with(args, &open_store()?, Server::from_env())
}

fn run_with(args: &QualityArgs, conn: &Connection, server: Server) -> Result<Output> {
    let wrong = |parameter: &str, why: &str| {
        let error =
            UsageError::bad_parameter("analyze quality", "[OPTIONS] [SESSION_ID]", parameter, why);
        Ok(Output::usage(&error, PROGRAM))
    };
    let grader = || Grader::new(server, args.model.as_deref(), args.allow_cloud);
    match (&args.session_id, args.all) {
        (Some(session), false) => one(args, conn, session, grader),
        (None, true) => {
            let since = match pytime::parse_since(args.since.as_deref()) {
                Ok(since) => since,
                Err(why) => return wrong("--since", &why.to_string()),
            };
            all(args, conn, since.as_deref(), grader)
        }
        _ => wrong("SESSION_ID", "Give the id of a session, or --all."),
    }
}

fn failed(why: &str) -> Output {
    Output {
        stdout: String::new(),
        stderr: format!("{why}\n"),
        code: 1,
    }
}

fn one(
    args: &QualityArgs,
    conn: &Connection,
    session: &str,
    grader: impl FnOnce() -> Result<Grader, Trouble>,
) -> Result<Output> {
    let known: Option<i64> = conn
        .query_row(
            "SELECT id FROM sessions WHERE session_id = ?",
            [session],
            |row| row.get(0),
        )
        .optional()?;
    let Some(known) = known else {
        return Ok(failed(&format!("No session {session} is known.")));
    };
    let has = if args.force {
        None
    } else {
        stored(conn, session)?
    };
    let marks = match has {
        Some(marks) => marks,
        None => {
            let grader = match grader() {
                Ok(grader) => grader,
                Err(why) => return Ok(failed(&why.to_string())),
            };
            if std::io::stderr().is_terminal() {
                eprintln!("{} is reading the session...", grader.model());
            }
            match grader.grade(conn, session, &|| false) {
                Ok(marks) => marks,
                Err(GradeError::Store(err)) => return Err(err.into()),
                Err(why) => return Ok(failed(&format!("Not graded: {why}."))),
            }
        }
    };
    Ok(Output::ok(if args.format == "json" {
        format!("{}\n", render_json(&marks))
    } else {
        text_of(&marks, session_title(conn, known)?.as_deref())
    }))
}

fn all(
    args: &QualityArgs,
    conn: &Connection,
    since: Option<&str>,
    grader: impl FnOnce() -> Result<Grader, Trouble>,
) -> Result<Output> {
    let mut sessions = to_grade(conn, since, args.force)?;
    if let Some(most) = args.limit {
        sessions.truncate(usize::try_from(most)?);
    }
    let (mut graded, mut missed) = (Vec::new(), Vec::new());
    let (mut model, mut ended) = (Value::Null, None);
    if !sessions.is_empty() {
        let grader = match grader() {
            Ok(grader) => grader,
            Err(why) => return Ok(failed(&why.to_string())),
        };
        model = Value::from(grader.model());
        let on_terminal = std::io::stderr().is_terminal();
        for (nth, session) in sessions.iter().enumerate() {
            if on_terminal {
                eprint!(
                    "\r{} grades {} of {}...",
                    grader.model(),
                    nth + 1,
                    sessions.len()
                );
                std::io::stderr().flush()?;
            }
            match grader.grade(conn, session, &|| false) {
                Ok(marks) => graded.push(marks),
                Err(GradeError::Store(err)) => return Err(err.into()),
                // It would say the same about all the others.
                Err(GradeError::Model(Trouble::NoModel(why))) => {
                    ended = Some(why);
                    break;
                }
                Err(GradeError::Empty) => {}
                Err(why) => missed.push(json!({"session_id": session, "reason": why.to_string()})),
            }
        }
        if on_terminal {
            eprintln!();
        }
    }

    let stdout = if args.format == "json" {
        let found = json!({"model": model, "results": graded, "failed": missed});
        format!("{}\n", render_json(&found))
    } else {
        let mut out = String::new();
        for marks in &graded {
            let session = marks["session_id"].as_str().unwrap_or_default();
            out.push_str(&format!(
                "{:>4}  {session}  {}\n",
                mark(&marks["overall_score"]),
                title_of(conn, session)?
            ));
        }
        for miss in &missed {
            out.push_str(&format!(
                "   –  {}  not graded: {}\n",
                miss["session_id"].as_str().unwrap_or_default(),
                miss["reason"].as_str().unwrap_or_default()
            ));
        }
        if out.is_empty() && ended.is_none() {
            out.push_str("There is nothing to grade.\n");
        }
        out
    };
    let code = i32::from(ended.is_some());
    Ok(Output {
        stdout,
        stderr: ended.map_or_else(String::new, |why| format!("Stopped: {why}\n")),
        code,
    })
}

/// The start of a session's title.
fn title_of(conn: &Connection, session: &str) -> rusqlite::Result<String> {
    let id: i64 = conn.query_row(
        "SELECT id FROM sessions WHERE session_id = ?",
        [session],
        |row| row.get(0),
    )?;
    let title = session_title(conn, id)?.unwrap_or_default();
    Ok(title.chars().take(60).collect())
}

/// `8`, `7.5`, or a dash where there is none.
fn mark(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "–".to_owned(), |mark| mark.to_string())
}

fn text_of(marks: &Value, title: Option<&str>) -> String {
    let text = |key: &str| marks[key].as_str().unwrap_or_default();
    let mut out = String::new();
    if let Some(title) = title {
        out.push_str(&format!("{title}\n\n"));
    }
    out.push_str(&format!(
        "Overall           {:>3} of 10\n",
        mark(&marks["overall_score"])
    ));
    for part in &MARKS {
        let value = mark(&marks["grades"][part.name]);
        out.push_str(&format!("  {:<16}{value:>3}", part.label));
        if part.weight == 0.0 {
            out.push_str("  (not in the overall mark)");
        }
        out.push('\n');
    }
    if !text("rationale").is_empty() {
        out.push_str(&format!("\n{}\n", text("rationale")));
    }
    let advice = marks["suggestions"].as_array();
    for (nth, advice) in advice.into_iter().flatten().enumerate() {
        if nth == 0 {
            out.push_str("\nNext time:\n");
        }
        out.push_str(&format!("- {}\n", advice.as_str().unwrap_or_default()));
    }
    out.push_str(&format!(
        "\nGraded by {} on {}. Compare it only with marks of the same model.\n",
        text("grader_model"),
        text("graded_at").get(..10).unwrap_or_default()
    ));
    if marks["outdated"] == true {
        out.push_str("The session went on after that. --force grades it again.\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use stax_core::ollama::stand_in::StandIn;

    use super::*;

    #[derive(Parser)]
    struct Line {
        #[command(flatten)]
        args: QualityArgs,
    }

    const GOOD: &str = r#"{"success": 8, "execution_efficiency": 6, "tests": null,
        "code_quality": 7, "edge_cases": null, "goal_clarity": 9,
        "rationale": "It was done.", "suggestions": ["Name the test to run."]}"#;

    fn store(sessions: &[(&str, &str)]) -> Connection {
        let conn = Connection::open_in_memory().expect("a store");
        stax_core::schema::apply(&conn).expect("its tables");
        conn.execute_batch(
            "INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified) \
             VALUES (1, 'claude', '-shop', 'shop', 0, 0);",
        )
        .expect("a project");
        for (nth, (session, prompt)) in sessions.iter().enumerate() {
            let day = format!("2026-12-{:02}T10:00:00Z", nth + 1);
            conn.execute(
                "INSERT INTO sessions (project_id, session_id, first_ts, last_ts, message_count) \
                 VALUES (1, ?, ?, ?, 1)",
                [*session, &day, &day],
            )
            .expect("a session");
            let id = conn.last_insert_rowid();
            let line = json!({"message": {"role": "user", "content": prompt}}).to_string();
            conn.execute(
                "INSERT INTO messages (session_fk, seq, timestamp, role, content_text, raw_json) \
                 VALUES (?, 0, ?, 'user', ?, ?)",
                rusqlite::params![id, day, prompt, line],
            )
            .expect("a prompt");
        }
        conn
    }

    fn run(conn: &Connection, base: &str, line: &[&str]) -> Output {
        let line = std::iter::once("quality").chain(line.iter().copied());
        let args = Line::try_parse_from(line).expect("the options").args;
        run_with(&args, conn, Server::at(base)).expect("an answer")
    }

    #[test]
    fn a_session_is_graded_once() {
        let conn = store(&[("s1", "Fix the login page")]);
        let ollama = StandIn::saying(&[GOOD]);
        let first = run(&conn, &ollama.base, &["s1"]);
        assert_eq!(first.code, 0, "{}", first.stderr);
        let today = &pytime::isoformat_utc(pytime::now_micros())[..10];
        assert_eq!(
            first.stdout,
            format!(
                "Fix the login page\n\n\
                 Overall           7.3 of 10\n\
                 \u{20} Done and working  8\n\
                 \u{20} Direct way there  6\n\
                 \u{20} Tested            –\n\
                 \u{20} Clear code        7\n\
                 \u{20} Edge cases        –\n\
                 \u{20} Clear request     9  (not in the overall mark)\n\n\
                 It was done.\n\n\
                 Next time:\n\
                 - Name the test to run.\n\n\
                 Graded by stand-in:latest on {today}. Compare it only with marks of the same \
                 model.\n"
            )
        );
        // It has marks now, so nobody is asked.
        let again = run(&conn, "http://127.0.0.1:1", &["s1"]);
        assert_eq!(again.stdout, first.stdout);
        assert_eq!(ollama.asked().len(), 1);
        run(&conn, &ollama.base, &["s1", "--force"]);
        assert_eq!(ollama.asked().len(), 2);
    }

    #[test]
    fn without_ollama_nothing_is_made_up() {
        let conn = store(&[("s1", "Fix it"), ("s2", "And this")]);
        for line in [["s1"], ["--all"]] {
            let out = run(&conn, "http://127.0.0.1:1", &line);
            assert_eq!((out.code, out.stdout.as_str()), (1, ""));
            assert!(
                out.stderr.starts_with("Nothing answers at"),
                "{}",
                out.stderr
            );
        }
        let marks: i64 = conn
            .query_row("SELECT COUNT(*) FROM session_quality_metrics", [], |row| {
                row.get(0)
            })
            .expect("a count");
        assert_eq!(marks, 0);
    }

    #[test]
    fn all_are_graded_the_newest_first() {
        let conn = store(&[("old", "One"), ("bad", "Two"), ("new", "Three")]);
        let ollama = StandIn::saying(&[GOOD, "no marks", GOOD]);
        let out = run(&conn, &ollama.base, &["--all"]);
        assert_eq!(out.code, 0);
        assert_eq!(
            out.stdout,
            " 7.3  new  Three\n 7.3  old  One\n   –  bad  not graded: stand-in:latest did not \
             give marks from 1 to 10. A larger model may\n"
        );
        // Only the one that has none is tried again.
        let out = run(&conn, &ollama.base, &["--all", "--format", "json"]);
        let found: Value = serde_json::from_str(&out.stdout).expect("JSON");
        assert_eq!(found["model"], "stand-in:latest");
        assert_eq!(found["results"][0]["session_id"], "bad");
        assert_eq!(found["failed"], json!([]));
        assert_eq!(
            run(&conn, &ollama.base, &["--all"]).stdout,
            "There is nothing to grade.\n"
        );
        let out = run(
            &conn,
            &ollama.base,
            &["--all", "--force", "--limit", "2", "--since", "2026-12-02"],
        );
        assert_eq!(out.stdout, " 7.3  new  Three\n 7.3  bad  Two\n");
    }

    #[test]
    fn what_cannot_be_done_is_said() {
        let conn = store(&[("s1", "Fix it")]);
        let nobody = "http://127.0.0.1:1";
        assert_eq!(
            run(&conn, nobody, &["gone"]).stderr,
            "No session gone is known.\n"
        );
        assert_eq!(run(&conn, nobody, &[]).code, 2);
        assert_eq!(run(&conn, nobody, &["s1", "--all"]).code, 2);
        assert_eq!(run(&conn, nobody, &["--all", "--since", "soon"]).code, 2);
    }
}
