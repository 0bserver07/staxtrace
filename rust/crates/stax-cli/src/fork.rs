//! `stax fork`: what another model would have done at a point of a session.

use std::io::IsTerminal as _;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::{Args, Subcommand};
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::{Value, json};
use stax_core::ollama::{CONTEXT_TOKENS, Server};
use stax_core::title::session_title;
use stax_reports::render::render_json;
use stax_reports::session_forks::{ForkError, Question, fork, stored};

use crate::click::Output;
use crate::reports::open_store;

/// `stax fork`.
#[derive(Debug, Args)]
pub struct ForkArgs {
    /// The subcommand.
    #[command(subcommand)]
    pub verb: ForkVerb,
}

/// Its subcommands.
#[derive(Debug, Subcommand)]
pub enum ForkVerb {
    /// Ask another model what it would do at one point of a session.
    ///
    /// It reads what the session's own model had read by then, and answers once. The
    /// tools it asks for are not run.
    Session(ForkSessionArgs),
    /// The answers other models gave for a session, next to what the session did.
    List(ForkListArgs),
}

/// `stax fork session`.
#[derive(Debug, Args)]
pub struct ForkSessionArgs {
    /// The id of the session
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
    /// The number of the message to go on from, as `stax replay` and the Playback tab
    /// show it. If the agent wrote that message, the model answers in its place
    #[arg(long = "at-message", value_name = "N", value_parser = clap::value_parser!(i64).range(0..))]
    pub at_message: i64,
    /// The model to ask, by its name in Ollama. Default: the newest one that runs on
    /// this computer
    #[arg(long = "swap-model", alias = "model", value_name = "NAME")]
    pub swap_model: Option<String>,
    /// A file with what to tell the model first. The logs don't have what the agent was
    /// told. Default: that it is a coding agent, and the folder it works in
    #[arg(long = "swap-system-prompt", value_name = "FILE")]
    pub swap_system_prompt: Option<PathBuf>,
    /// A note for the list
    #[arg(
        long = "reason",
        value_name = "TEXT",
        default_value = "",
        hide_default_value = true
    )]
    pub reason: String,
    /// How many tokens the model may read and write. More takes more memory. If a
    /// session is longer, what the tools gave back in its oldest steps is left out
    #[arg(long = "context", value_name = "TOKENS", default_value_t = CONTEXT_TOKENS,
          value_parser = clap::value_parser!(u32).range(2_048..))]
    pub context: u32,
    /// Ask again if there is an answer already
    #[arg(long = "force")]
    pub force: bool,
    /// Also take a model that runs on Ollama's servers. The session is sent there
    #[arg(long = "allow-cloud")]
    pub allow_cloud: bool,
    /// Output format
    #[arg(long = "format", value_name = "FMT", default_value = "text",
          value_parser = ["text", "json"])]
    pub format: String,
}

/// `stax fork list`.
#[derive(Debug, Args)]
pub struct ForkListArgs {
    /// The id of the session
    #[arg(value_name = "SESSION_ID")]
    pub session_id: String,
    /// Output format
    #[arg(long = "format", value_name = "FMT", default_value = "text",
          value_parser = ["text", "json"])]
    pub format: String,
}

/// Run `stax fork`.
///
/// # Errors
/// When the store can't be opened, read or written.
pub fn run_fork(args: &ForkArgs) -> Result<Output> {
    let conn = open_store()?;
    match &args.verb {
        ForkVerb::Session(args) => ask(args, &conn, &Server::from_env()),
        ForkVerb::List(args) => list(args, &conn),
    }
}

fn failed(why: &str) -> Output {
    let end = if why.ends_with(['.', '?']) { "" } else { "." };
    Output {
        stdout: String::new(),
        stderr: format!("{why}{end}\n"),
        code: 1,
    }
}

fn ask(args: &ForkSessionArgs, conn: &Connection, server: &Server) -> Result<Output> {
    let system_prompt = match &args.swap_system_prompt {
        Some(file) => Some(
            std::fs::read_to_string(file)
                .with_context(|| format!("{} can't be read", file.display()))?,
        ),
        None => None,
    };
    let question = Question {
        model: args.swap_model.clone(),
        system_prompt,
        reason: args.reason.clone(),
        context: args.context,
        elsewhere_too: args.allow_cloud,
        again: args.force,
        ..Question::new(&args.session_id, args.at_message)
    };
    if std::io::stderr().is_terminal() {
        eprintln!("The model reads the session. That can take minutes...");
    }
    let answer = match fork(conn, server, &question, &|| false) {
        Ok(answer) => answer,
        Err(ForkError::Store(err)) => return Err(err.into()),
        Err(why) => return Ok(failed(&why.to_string())),
    };
    Ok(Output::ok(if args.format == "json" {
        format!("{}\n", render_json(&answer))
    } else {
        let title = title_of(conn, &args.session_id)?;
        format!("{title}{}", text_of(&answer))
    }))
}

fn list(args: &ForkListArgs, conn: &Connection) -> Result<Output> {
    let forks = stored(conn, &args.session_id)?;
    if args.format == "json" {
        let found = json!({"session_id": args.session_id, "forks": forks});
        return Ok(Output::ok(format!("{}\n", render_json(&found))));
    }
    if forks.is_empty() {
        return Ok(Output::ok(
            "No other model was asked about this session. `stax fork session` does it.\n",
        ));
    }
    let answers: Vec<String> = forks.iter().map(text_of).collect();
    let title = title_of(conn, &args.session_id)?;
    Ok(Output::ok(format!("{title}{}", answers.join("\n"))))
}

fn title_of(conn: &Connection, session: &str) -> rusqlite::Result<String> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT id FROM sessions WHERE session_id = ? ORDER BY last_ts DESC LIMIT 1",
            [session],
            |row| row.get(0),
        )
        .optional()?;
    let title = match id {
        Some(id) => session_title(conn, id)?,
        None => None,
    };
    Ok(title.map_or_else(String::new, |title| format!("{title}\n\n")))
}

fn text_of(fork: &Value) -> String {
    let text = |key: &str| fork[key].as_str().unwrap_or_default();
    let number = |key: &str| fork[key].as_i64().unwrap_or_default();
    let mut out = format!("After message {}", number("at_message"));
    if !text("reason").is_empty() {
        out.push_str(&format!(" ({})", text("reason")));
    }
    out.push('\n');
    let did = &fork["session_did"];
    if did.is_object() {
        let model = did["model"].as_str().unwrap_or("the session's model");
        out.push_str(&format!("\n{model} did this:\n{}", steps_of(did)));
    }
    out.push_str(&format!(
        "\n{} would do this:\n{}",
        text("model"),
        steps_of(fork)
    ));
    out.push_str(&format!(
        "\nIt read {} tokens and wrote {} in {} seconds.",
        number("input_tokens"),
        number("output_tokens"),
        fork["seconds"].as_f64().unwrap_or_default()
    ));
    if fork["calls"]
        .as_array()
        .is_some_and(|calls| !calls.is_empty())
    {
        out.push_str(" The tools it asks for were not run.");
    }
    if fork["cut"] == true {
        out.push_str(" It had no room to finish its answer.");
    }
    out.push('\n');
    match number("shortened") {
        0 => {}
        1 => out.push_str("One earlier step was shortened to make it fit.\n"),
        steps => out.push_str(&format!(
            "{steps} earlier steps were shortened to make it fit.\n"
        )),
    }
    out
}

/// What was said, then the tools with what they were given.
fn steps_of(answer: &Value) -> String {
    let said = answer["answer"].as_str().unwrap_or_default();
    let calls = answer["calls"].as_array().into_iter().flatten();
    let mut lines: Vec<String> = said.lines().map(str::to_owned).collect();
    for call in calls {
        let input = &call["input"];
        let step = match input["command"].as_str() {
            Some(command) => format!("$ {command}"),
            None => format!("{} {input}", call["name"].as_str().unwrap_or_default()),
        };
        let start: String = step.chars().take(MOST).collect();
        let more = if start.len() < step.len() { "…" } else { "" };
        lines.extend(format!("{start}{more}").lines().map(str::to_owned));
    }
    if lines.is_empty() {
        lines.push("(nothing it said or did is in the log)".to_owned());
    }
    lines.iter().map(|line| format!("  {line}\n")).collect()
}

/// So much of a call is shown. `--format json` has it all.
const MOST: usize = 600;

#[cfg(test)]
mod tests {
    use clap::Parser;
    use stax_core::ollama::stand_in::{StandIn, lines};

    use super::*;

    #[derive(Parser)]
    struct Line {
        #[command(flatten)]
        args: ForkArgs,
    }

    fn store() -> Connection {
        let conn = Connection::open_in_memory().expect("a store");
        stax_core::schema::apply(&conn).expect("its tables");
        conn.execute_batch(
            r#"INSERT INTO projects (id, provider, slug, display_name, first_seen, last_modified)
               VALUES (1, 'claude', '-shop', 'shop', 0, 0);
               INSERT INTO sessions (id, project_id, session_id, last_ts, message_count)
               VALUES (1, 1, 's1', '2026-12-02T10:00:00Z', 2);
               INSERT INTO messages (session_fk, seq, timestamp, role, model, content_text, raw_json)
               VALUES (1, 0, '2026-12-02T10:00:00Z', 'user', NULL, 'Fix the cart',
                       '{"message": {"role": "user", "content": "Fix the cart"}}'),
                      (1, 1, '2026-12-02T10:00:01Z', 'assistant', 'claude-opus-5-5', '',
                       '{"message": {"id": "a", "content": [{"type": "tool_use", "id": "1",
                         "name": "Bash", "input": {"command": "pytest -q"}}]}}');"#,
        )
        .expect("a session");
        conn
    }

    fn run(conn: &Connection, server: &Server, line: &[&str]) -> Output {
        let line = Line::try_parse_from([&["fork"], line].concat()).expect("a good line");
        match &line.args.verb {
            ForkVerb::Session(args) => ask(args, conn, server),
            ForkVerb::List(args) => list(args, conn),
        }
        .expect("no trouble with the store")
    }

    #[test]
    fn both_answers_are_shown_next_to_each_other() {
        let conn = store();
        let wants = json!({"message": {"content": "", "tool_calls": [{"function":
            {"name": "Read", "arguments": {"file_path": "cart.py"}}}]}});
        let answer = format!("{wants}\n{}", lines("I look first."));
        let models = json!([{"name": "small:1b", "capabilities": ["completion", "tools"]}]);
        let ollama = StandIn::new(&models, vec![(200, answer)]);
        let server = Server::at(&ollama.base);

        let none = run(&conn, &server, &["list", "s1"]);
        assert!(none.stdout.starts_with("No other model"), "{}", none.stdout);
        let line = ["session", "s1", "--at-message", "1", "--reason", "what-if"];
        let out = run(&conn, &server, &line);
        assert_eq!(
            out.stdout,
            "Fix the cart\n\nAfter message 0 (what-if)\n\nclaude-opus-5-5 did this:\n  \
             $ pytest -q\n\nsmall:1b would do this:\n  I look first.\n  \
             Read {\"file_path\":\"cart.py\"}\n\nIt read 1200 tokens and wrote 34 in 0 seconds. \
             The tools it asks for were not run.\n"
        );
        assert_eq!(run(&conn, &server, &["list", "s1"]).stdout, out.stdout);
        let json = run(&conn, &server, &["list", "s1", "--format", "json"]).stdout;
        let json: Value = serde_json::from_str(&json).expect("JSON");
        assert_eq!(json["forks"][0]["calls"][0]["name"], "Read");
    }

    #[test]
    fn what_goes_wrong_is_one_line() {
        let conn = store();
        let nobody = Server::at("http://127.0.0.1:1");
        for (session, message, why) in [
            (
                "s1",
                "1",
                "Nothing answers at http://127.0.0.1:1. Is Ollama running?\n",
            ),
            ("s1", "7", "They go from 0 to 1.\n"),
            ("s2", "0", "No session s2 is known.\n"),
        ] {
            let out = run(
                &conn,
                &nobody,
                &["session", session, "--at-message", message],
            );
            assert_eq!((out.code, out.stdout.as_str()), (1, ""));
            assert!(out.stderr.ends_with(why), "{}", out.stderr);
        }
    }
}
