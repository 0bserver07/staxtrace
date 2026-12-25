//! `stax analyze` — `cli.py`'s static-analysis group (Spec 21), the last
//! parked node family, translated 2026-08-06 on the maintainer's
//! translate-first order.
//!
//! `session` and `backfill` need Playback v2 and the analyzer runner, which
//! live in `stax-server` — a crate this one may not link (DIV-279/308). Same
//! answer as `ingest webhook serve`: spawn the sibling binary. The bin's
//! `--analyze <json>` runs one verb without binding and answers one JSON
//! object on stdout; this module renders click's text from it. `quality` is in
//! [`crate::grade`].
//!
//! `analyze session --language` repeats where click uses `multiple=True` — clap's
//! `action=Append` is the same surface.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

use crate::click::{Output, UsageError};
use crate::compare::sort_keys;

/// `stax analyze [VERB]`.
#[derive(Debug, Args)]
pub struct AnalyzeArgs {
    /// Which analyze verb to run.
    #[command(subcommand)]
    pub verb: AnalyzeVerb,
}

/// The `analyze` subcommands.
#[derive(Debug, Subcommand)]
pub enum AnalyzeVerb {
    /// Run analyzers on every file SESSION_ID touched; persist findings.
    Session(SessionArgs),
    /// Analyze every recent session lacking static_analysis_findings rows.
    Backfill(BackfillArgs),
    /// Have a local model grade how sessions went.
    Quality(crate::grade::QualityArgs),
}

/// `analyze session`'s surface.
#[derive(Debug, Args)]
pub struct SessionArgs {
    /// The session UUID (matches sessions.session_id).
    pub session_id: String,
    /// Restrict to these languages (repeatable). Default: all supported.
    #[arg(long = "language", value_parser = ["python", "typescript", "go"])]
    pub languages: Vec<String>,
    /// Output format.
    #[arg(long = "format", default_value = "text", value_parser = ["text", "json"])]
    pub format: String,
}

/// `analyze backfill`'s surface.
#[derive(Debug, Args)]
pub struct BackfillArgs {
    /// Only sessions whose last activity is newer than this.
    /// '7d', '1w', '1m', '24h', or an ISO date.
    #[arg(long, default_value = "30d")]
    pub since: String,
    /// Cap on candidates analyzed (default: no cap).
    #[arg(short = 'N', long, value_parser = clap::value_parser!(i64).range(1..))]
    pub limit: Option<i64>,
    /// Worker count (default: min(4, cpu_count); analyzers fork shell processes).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=16))]
    pub concurrency: Option<u64>,
    /// Output format.
    #[arg(long = "format", default_value = "text", value_parser = ["text", "json"])]
    pub format: String,
}

/// Run the requested `analyze` verb.
///
/// # Errors
/// Store failures from the `quality` path; spawn failures from the others.
pub fn run_analyze(args: &AnalyzeArgs) -> Result<Output> {
    match &args.verb {
        AnalyzeVerb::Session(session) => run_session(session),
        AnalyzeVerb::Backfill(backfill) => run_backfill(backfill),
        AnalyzeVerb::Quality(quality) => crate::grade::run_quality(quality),
    }
}

// ── the spawn plumbing ───────────────────────────────────────────────────────

/// The `stax-server` sitting next to this binary, or the bare name — the
/// `ingest webhook serve` resolution, verbatim.
fn server_binary() -> PathBuf {
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("stax-server")));
    match sibling {
        Some(path) if path.is_file() => path,
        _ => PathBuf::from("stax-server"),
    }
}

/// Spawn `stax-server --analyze <request>` and parse its one-object answer.
fn spawn_analyze(request: &Value) -> Result<(Value, i32)> {
    let output = std::process::Command::new(server_binary())
        .arg("--analyze")
        .arg(stax_memory::pyjson::dumps_compact(request))
        .arg("--data-dir")
        .arg(stax_core::settings::app_dir())
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let payload = serde_json::from_str::<Value>(stdout.trim()).unwrap_or_else(
        |_| json!({"error": {"kind": "spawn", "message": stdout.trim().to_owned()}}),
    );
    Ok((payload, output.status.code().unwrap_or(1)))
}

/// Map the bin's error envelope onto click's rendering.
fn render_bin_error(payload: &Value, command_path: &str, arg_spec: &str) -> Output {
    let error = payload.get("error");
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("analyze failed");
    let kind = error
        .and_then(|e| e.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if kind == "bad_parameter" {
        let error = UsageError::bad_parameter(command_path, arg_spec, "SESSION_ID", message);
        return Output::usage(&error, crate::click::PROGRAM);
    }
    Output {
        stdout: String::new(),
        stderr: format!("Error: {message}\n"),
        code: 1,
    }
}

// ── session ──────────────────────────────────────────────────────────────────

fn run_session(args: &SessionArgs) -> Result<Output> {
    let request = json!({
        "verb": "session",
        "session_id": args.session_id,
        "languages": args.languages,
    });
    let (payload, code) = spawn_analyze(&request)?;
    if code != 0 || payload.get("error").is_some() {
        return Ok(render_bin_error(
            &payload,
            "analyze session",
            "[OPTIONS] SESSION_ID",
        ));
    }

    if args.format == "json" {
        // `json.dumps(..., indent=2, sort_keys=True)`.
        return Ok(Output::ok(format!(
            "{}\n",
            stax_memory::pyjson::dumps_pretty(&sort_keys(&payload))
        )));
    }

    let text = |key: &str| payload.get(key).cloned().unwrap_or(Value::Null);
    let list = |key: &str| -> Vec<String> {
        payload
            .get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|v| v.as_str().unwrap_or_default().to_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out = String::new();
    out.push_str(&format!(
        "Session: {}\n",
        text("session_id").as_str().unwrap_or_default()
    ));
    out.push_str(&format!(
        "  files analyzed: {}\n",
        text("files_analyzed").as_i64().unwrap_or_default()
    ));
    out.push_str(&format!(
        "  rows written:   {}\n",
        text("rows_written").as_i64().unwrap_or_default()
    ));
    let languages = list("languages");
    out.push_str(&format!(
        "  languages:      {}\n",
        if languages.is_empty() {
            "(none)".to_owned()
        } else {
            languages.join(", ")
        }
    ));
    let skipped = list("skipped_files");
    if !skipped.is_empty() {
        out.push_str("  skipped:\n");
        for entry in &skipped {
            out.push_str(&format!("    - {entry}\n"));
        }
    }
    let warnings = list("warnings");
    if !warnings.is_empty() {
        out.push_str("  warnings:\n");
        for entry in warnings.iter().take(10) {
            out.push_str(&format!("    - {entry}\n"));
        }
        if warnings.len() > 10 {
            out.push_str(&format!("    ...and {} more\n", warnings.len() - 10));
        }
    }
    Ok(Output::ok(out))
}

// ── backfill ─────────────────────────────────────────────────────────────────

fn run_backfill(args: &BackfillArgs) -> Result<Output> {
    // `_parse_analyze_since_arg` — empty/whitespace ⇒ no bound; a bad value is
    // `click.BadParameter(..., param_hint="--since")`.
    let since_iso = if args.since.trim().is_empty() {
        None
    } else {
        match stax_core::queries::pytime::parse_since(Some(&args.since)) {
            Ok(parsed) => parsed,
            Err(error) => {
                let usage = UsageError::bad_parameter(
                    "analyze backfill",
                    "[OPTIONS]",
                    "'--since'",
                    error.to_string(),
                );
                return Ok(Output::usage(&usage, crate::click::PROGRAM));
            }
        }
    };

    let request = json!({
        "verb": "backfill",
        "since": since_iso,
        "limit": args.limit,
        "concurrency": args.concurrency,
    });
    let (payload, code) = spawn_analyze(&request)?;
    if code != 0 || payload.get("error").is_some() {
        return Ok(render_bin_error(&payload, "analyze backfill", "[OPTIONS]"));
    }

    if args.format == "json" {
        return Ok(Output::ok(format!(
            "{}\n",
            stax_memory::pyjson::dumps_pretty(&sort_keys(&payload))
        )));
    }
    let get = |key: &str| payload.get(key).and_then(Value::as_i64).unwrap_or_default();
    Ok(Output::ok(format!(
        "Backfill complete:\n  candidates:    {}\n  analyzed:      {}\n  rows written:  {}\n  warnings:      {}\n",
        get("candidates"),
        get("analyzed"),
        get("rows_written"),
        get("warnings_count"),
    )))
}
