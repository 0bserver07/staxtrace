//! `stax reindex`: read what the agents wrote since the store last did.
//!
//! The dashboard does this when it starts and while it runs, and a report does
//! it when the store is old. This is for a machine on which neither happens. It
//! also brings up to date what those leave for later: agent teams, and what
//! became of a session's commits.

use anyhow::Result;
use clap::Args;
use stax_etl::ingest::hooks::{self, HookEnv};
use stax_etl::ingest::lock::{self, Doing, Reader};

use crate::click::Output;
use crate::reports::{grouped, open_store, read_new_sessions};

/// `stax reindex` takes no options.
#[derive(Debug, Args)]
pub struct ReindexArgs {}

/// Run `reindex`.
///
/// # Errors
/// When the store cannot be opened or brought up to this version, or the logs
/// cannot be read.
pub fn run_reindex(_args: &ReindexArgs) -> Result<Output> {
    let conn = open_store()?;
    let path = stax_core::settings::app_dir().join(lock::FILE_NAME);
    if let Some(reader) = lock::reader(&path) {
        return Ok(Output::ok(somebody_reads(reader)));
    }
    let Some(mut lock) = lock::acquire(&path) else {
        anyhow::bail!("another staxtrace process has just begun to read; try again");
    };
    let report = read_new_sessions(&conn, &mut lock)?;

    let adapters = stax_adapters::registry::registered();
    let names: Vec<&str> = adapters.iter().map(|adapter| adapter.name()).collect();
    let env = HookEnv {
        touched: Some(report.touched_slugs.iter().cloned().collect()),
        ..HookEnv::live()
    };
    for note in report
        .notes
        .iter()
        .chain(&hooks::run_all(&conn, &names, &env))
    {
        eprintln!("{note}");
    }
    Ok(Output::ok(summary(&report.counts)))
}

fn somebody_reads(reader: Reader) -> String {
    let pid = reader
        .pid
        .map_or_else(String::new, |pid| format!(" ({pid})"));
    match reader.doing {
        Doing::Reading { done, files } => format!(
            "Another staxtrace process{pid} is reading new sessions: {} of {} files.\n",
            grouped(done),
            grouped(files)
        ),
        Doing::Correcting => {
            format!("Another staxtrace process{pid} is bringing the store up to date.\n")
        }
        Doing::Watching => {
            format!("The dashboard is running{pid} and reads new sessions by itself.\n")
        }
    }
}

/// How many messages came from which agent, the most first.
fn summary(counts: &[(String, i64)]) -> String {
    let mut counts: Vec<(&str, usize)> = counts
        .iter()
        .filter_map(|(agent, added)| Some((agent.as_str(), usize::try_from(*added).ok()?)))
        .filter(|(_, added)| *added > 0)
        .collect();
    if counts.is_empty() {
        return "Nothing new.\n".to_owned();
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let agents: Vec<String> = counts
        .iter()
        .map(|(agent, added)| format!("{agent} {}", grouped(*added)))
        .collect();
    format!(
        "{} new messages: {}\n",
        grouped(counts.iter().map(|(_, added)| added).sum()),
        agents.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_what_was_read() {
        let of = |agent: &str, added| (agent.to_owned(), added);
        assert_eq!(summary(&[]), "Nothing new.\n");
        assert_eq!(summary(&[of("codex", 0)]), "Nothing new.\n");
        assert_eq!(
            summary(&[of("codex", 104), of("gemini", 0), of("claude", 1100)]),
            "1,204 new messages: claude 1,100, codex 104\n"
        );
    }

    #[test]
    fn it_leaves_the_store_to_whoever_reads_already() {
        let said = |doing| {
            somebody_reads(Reader {
                pid: Some(812),
                doing,
            })
        };
        assert_eq!(
            said(Doing::Watching),
            "The dashboard is running (812) and reads new sessions by itself.\n"
        );
        assert_eq!(
            said(Doing::Reading {
                done: 40,
                files: 9300
            }),
            "Another staxtrace process (812) is reading new sessions: 40 of 9,300 files.\n"
        );
    }
}
