//! The documentation says what this binary does.
//!
//! Every `stax` command the README, the docs and the shipped skills name is one
//! it has: a skill that calls a missing command fails on each use, on somebody
//! else's machine. And the tables of options in `docs/cli-reference.md` are the
//! program's own. After a change to a command, write them anew with
//!
//! ```sh
//! UPDATE_DOCS=1 cargo test -p stax-cli --test docs_commands
//! ```
//!
//! That also writes the website's copies of the two references.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Arg, ArgAction, Command, CommandFactory as _, Parser};

/// The guides people follow. Design notes and the changelog may name commands
/// that are gone.
const GUIDES: [&str; 14] = [
    "README.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
    "docs/adapters.md",
    "docs/agent-skill-install.md",
    "docs/api-reference.md",
    "docs/backup.md",
    "docs/chat.md",
    "docs/cli-reference.md",
    "docs/history-source-format.md",
    "docs/hooks.md",
    "docs/meta-agent.md",
    "docs/multi-provider.md",
    "docs/skills.md",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn markdown_in(dir: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![root().join(dir)];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder).expect("a folder").flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|kind| kind == "md") {
                found.push(path);
            }
        }
    }
    found
}

/// The commands of one page: the lines of its code blocks and its inline code.
/// What the program wrote there itself is no command to type.
fn commands(page: &str) -> Vec<String> {
    let page: String = page
        .split("<!-- options")
        .map(|part| part.split_once("<!-- end -->").map_or(part, |(_, own)| own))
        .collect();
    let mut found = Vec::new();
    let mut in_block = false;
    let mut continued = String::new();
    for line in page.lines() {
        if line.trim_start().starts_with("```") {
            in_block = !in_block;
            continue;
        }
        if in_block {
            let line = line.trim();
            if let Some(start) = line.strip_suffix('\\') {
                continued.push_str(start);
                continue;
            }
            let whole = std::mem::take(&mut continued) + line;
            found.push(whole.trim_start_matches("$ ").to_owned());
        } else {
            found.extend(line.split('`').skip(1).step_by(2).map(str::to_owned));
        }
    }
    found.retain(|text| text.starts_with("stax "));
    found
}

/// The words a shell would pass on, up to a comment, a pipe or a redirection.
/// Usage notation reads as if it were typed: `[--json]` as `--json`, and
/// `--enable|--disable` as its first choice.
fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut chosen = false;
    for letter in command.chars() {
        match (quote, letter) {
            (Some(open), _) if letter == open => quote = None,
            (Some(_), _) => word.push(letter),
            (None, '"' | '\'') => {
                quote = Some(letter);
                word.push('\u{200b}');
            }
            (None, '#') if word.is_empty() => break,
            (None, _) if letter.is_whitespace() => {
                chosen = false;
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            (None, '[' | ']') => {}
            (None, '|') if !word.is_empty() => {
                words.push(std::mem::take(&mut word));
                chosen = true;
            }
            (None, _) if chosen && !letter.is_whitespace() => {}
            (None, _) => word.push(letter),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    let end = words
        .iter()
        .position(|word| matches!(word.as_str(), "|" | "&&" | ";" | ">" | ">>" | "&" | "2>&1"))
        .unwrap_or(words.len());
    words.truncate(end);
    words
}

#[test]
fn the_guides_and_skills_name_only_commands_that_exist() {
    let mut pages: Vec<PathBuf> = GUIDES.iter().map(|name| root().join(name)).collect();
    pages.extend(markdown_in("rust/assets/skills"));
    pages.extend(markdown_in("skills"));
    pages.extend(markdown_in("docs-site/src/content/docs"));

    let mut wrong = Vec::new();
    let mut checked = 0;
    for page in &pages {
        let text = std::fs::read_to_string(page).unwrap_or_else(|err| panic!("{page:?}: {err}"));
        for command in commands(&text) {
            checked += 1;
            if let Err(err) = stax_cli::Cli::try_parse_from(words(&command))
                && let Some(ContextValue::String(unknown)) = match err.kind() {
                    ErrorKind::InvalidSubcommand => err.get(ContextKind::InvalidSubcommand),
                    ErrorKind::UnknownArgument => err.get(ContextKind::InvalidArg),
                    _ => None,
                }
                && !unknown.starts_with(['<', '{', '…'])
            {
                let why = err.to_string();
                wrong.push(format!(
                    "{}: `{command}`: {}",
                    page.file_name().unwrap_or_default().to_string_lossy(),
                    why.lines().next().unwrap_or_default()
                ));
            }
        }
    }
    assert!(checked > 100, "only {checked} commands found");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Options that many commands have. They are in a table of their own.
const SHARED: [(&str, &str, &[&str]); 2] = [
    (
        "stax memory ",
        "the [options of every memory search](#options-of-every-memory-search)",
        &[
            "at",
            "context-budget",
            "format",
            "json",
            "limit",
            "project",
            "since",
        ],
    ),
    (
        "stax ",
        "`--ingest`, `--auto-ingest` and `--no-auto-ingest` (see [Reading new sessions](#reading-new-sessions))",
        &["ingest", "auto-ingest", "no-auto-ingest"],
    ),
];

/// Commands the reference leaves out: the list of commands, what Claude Code
/// runs, and `cfg` by its older name.
const LEFT_OUT: [&str; 5] = [
    "stax advanced",
    "stax hooks run",
    "stax config show",
    "stax config set",
    "stax config unset",
];

fn shared(path: &str) -> Option<(&'static str, &'static [&'static str])> {
    SHARED
        .iter()
        .find(|(start, _, _)| path.starts_with(start))
        .map(|(_, text, options)| (*text, *options))
}

fn is_shared(path: &str, arg: &Arg) -> bool {
    shared(path).is_some_and(|(_, options)| arg.get_long().is_some_and(|l| options.contains(&l)))
}

/// Every command that does something itself, by its full name.
fn leaves(command: &Command, path: &str, found: &mut Vec<(String, Command)>) {
    let mut own = command.get_subcommands().filter(|c| c.get_name() != "help");
    let first = own.next();
    if first.is_none() || !command.is_subcommand_required_set() {
        found.push((path.to_owned(), command.clone()));
    }
    for sub in first.into_iter().chain(own) {
        leaves(sub, &format!("{path} {}", sub.get_name()), found);
    }
}

fn all_commands() -> Vec<(String, Command)> {
    let mut root = stax_cli::Cli::command();
    root.build();
    let mut found = Vec::new();
    leaves(&root, "stax", &mut found);
    found.retain(|(path, _)| path != "stax" && !LEFT_OUT.contains(&path.as_str()));
    found
}

/// A line of help as a cell of a table.
fn cell(help: &str) -> String {
    let line = help.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut in_code = false;
    let mut out = String::new();
    for letter in line.chars() {
        in_code ^= letter == '`';
        match letter {
            '|' => out.push_str("\\|"),
            '<' if !in_code => out.push_str("&lt;"),
            '*' if !in_code => out.push_str("\\*"),
            _ => out.push(letter),
        }
    }
    out
}

fn row(arg: &Arg) -> String {
    let values: Vec<String> = arg
        .get_value_names()
        .unwrap_or_default()
        .iter()
        .map(ToString::to_string)
        .collect();
    let takes_value = matches!(arg.get_action(), ArgAction::Set | ArgAction::Append);
    let mut name = String::new();
    if arg.is_positional() {
        name = values.join(" ");
        if arg.get_num_args().is_some_and(|n| n.max_values() > 1) {
            name.push_str("...");
        }
        if !arg.is_required_set() {
            name = format!("[{name}]");
        }
        name = format!("`{name}`");
    } else {
        if let Some(short) = arg.get_short() {
            write!(name, "`-{short}`, ").unwrap();
        }
        write!(name, "`--{}", arg.get_long().unwrap_or_default()).unwrap();
        if takes_value {
            write!(name, " {}", values.join(" ")).unwrap();
        }
        name.push('`');
    }

    let help = arg.get_help().map(ToString::to_string).unwrap_or_default();
    let mut help = cell(&help);
    if takes_value {
        let choices: Vec<String> = arg
            .get_possible_values()
            .iter()
            .filter(|value| !value.is_hide_set())
            .map(|value| format!("`{}`", value.get_name()))
            .collect();
        if !choices.is_empty() {
            write!(help, ". One of {}", choices.join(", ")).unwrap();
        }
        let default: Vec<_> = arg
            .get_default_values()
            .iter()
            .map(|value| value.to_string_lossy())
            .collect();
        if !default.is_empty() && !arg.is_hide_default_value_set() {
            write!(help, ". Default: `{}`", default.join(" ")).unwrap();
        }
        if arg.is_required_set() && !arg.is_positional() {
            help.push_str(". Required");
        }
    }
    format!("| {name} | {help} |\n")
}

fn table<'a>(args: impl Iterator<Item = &'a Arg>) -> String {
    let rows: String = args.map(row).collect();
    if rows.is_empty() {
        return rows;
    }
    format!("| Option | What it does |\n| --- | --- |\n{rows}")
}

fn described(command: &Command) -> impl Iterator<Item = &Arg> {
    command
        .get_arguments()
        .filter(|arg| !arg.is_hide_set() && !["help", "version"].contains(&arg.get_id().as_str()))
}

/// What stands between the two marks of a command.
fn block(path: &str, command: &Command) -> String {
    let usage = command.clone().render_usage().to_string();
    let usage = usage.trim_start_matches("Usage: ").trim();
    let own = table(described(command).filter(|arg| !is_shared(path, arg)));
    let mut out = String::new();
    if own.is_empty() || usage != format!("{path} [OPTIONS]") {
        writeln!(out, "```text\n{usage}\n```").unwrap();
    }
    if !own.is_empty() {
        write!(out, "\n{own}").unwrap();
    }
    if described(command).any(|arg| is_shared(path, arg)) {
        write!(out, "\nIt also takes {}.\n", shared(path).unwrap().0).unwrap();
    }
    out
}

/// The reference with its tables as the program has them, and the commands that
/// have none.
fn with_options(page: &str) -> (String, Vec<String>) {
    let commands = all_commands();
    let mut missing: Vec<String> = commands.iter().map(|(path, _)| path.clone()).collect();
    let mut out = String::new();
    let mut rest = page;
    while let Some((before, after)) = rest.split_once("<!-- options") {
        let (mark, old) = after.split_once("-->").expect("the end of the mark");
        let (_, after) = old.split_once("<!-- end -->").expect("the mark at the end");
        let new = if let Some(path) = mark.strip_prefix(" shared by") {
            let command = named(&commands, path.trim());
            table(described(command).filter(|arg| is_shared(path.trim(), arg)))
        } else {
            missing.retain(|path| path != mark.trim());
            block(mark.trim(), named(&commands, mark.trim()))
        };
        write!(out, "{before}<!-- options{mark}-->\n{new}<!-- end -->").unwrap();
        rest = after;
    }
    (out + rest, missing)
}

fn named<'a>(commands: &'a [(String, Command)], path: &str) -> &'a Command {
    commands
        .iter()
        .find(|(name, _)| name == path)
        .map_or_else(|| panic!("no command `{path}`"), |(_, command)| command)
}

#[test]
fn the_reference_has_every_command_with_its_options() {
    let path = root().join("docs/cli-reference.md");
    let page = std::fs::read_to_string(&path).expect("the reference");
    let (current, missing) = with_options(&page);
    assert!(missing.is_empty(), "not in the reference: {missing:?}");
    if std::env::var_os("UPDATE_DOCS").is_some() {
        std::fs::write(&path, current).expect("the reference is writable");
    } else {
        assert!(
            page == current,
            "docs/cli-reference.md is not what the program says; run this test with UPDATE_DOCS=1"
        );
    }
}

/// The pages of `docs/` that the website has: file, address there, title,
/// description.
const ON_THE_WEBSITE: [(&str, &str, &str, &str); 4] = [
    (
        "cli-reference",
        "cli-reference",
        "CLI reference",
        "Every stax command, with its options and an example.",
    ),
    (
        "api-reference",
        "api-reference",
        "HTTP API reference",
        "Every endpoint of the dashboard's API, with a real answer.",
    ),
    (
        "claude-logs",
        "internals/logs",
        "Claude Code's logs",
        "What Claude Code writes down about a session, and what staxtrace makes of it.",
    ),
    (
        "store",
        "internals/store",
        "The store",
        "The tables and columns of the database that staxtrace keeps.",
    ),
];

/// A page of `docs/` as a page of the website: its title goes to the front
/// matter, and links to pages that the website doesn't have go to GitHub.
fn for_the_website(page: &str, title: &str, description: &str) -> String {
    let (_, text) = page.split_once("\n\n").expect("a title");
    let mut out = format!("---\ntitle: {title}\ndescription: {description}\n---\n\n");
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("](") {
        let (target, after) = after.split_once(')').expect("the end of a link");
        let (file, place) = target.split_once('#').map_or((target, ""), |(f, p)| (f, p));
        let place = if target.contains('#') {
            format!("#{place}")
        } else {
            String::new()
        };
        let known = ON_THE_WEBSITE
            .iter()
            .find(|(name, ..)| file.strip_suffix(".md") == Some(*name));
        let target = match known {
            Some((_, address, ..)) => format!("/staxtrace/{address}/{place}"),
            None if file.is_empty() || file.contains("://") => target.to_owned(),
            None => {
                format!("https://github.com/0bserver07/staxtrace/blob/main/docs/{file}{place}")
            }
        };
        write!(out, "{before}]({target})").unwrap();
        rest = after;
    }
    out + rest
}

#[test]
fn the_website_has_the_same_references() {
    for (name, address, title, description) in ON_THE_WEBSITE {
        let page =
            std::fs::read_to_string(root().join(format!("docs/{name}.md"))).expect("the reference");
        // The other test may be writing this page at the same moment.
        let page = if name == "cli-reference" {
            with_options(&page).0
        } else {
            page
        };
        let copy = for_the_website(&page, title, description);
        let path = root().join(format!("docs-site/src/content/docs/{address}.md"));
        if std::env::var_os("UPDATE_DOCS").is_some() {
            std::fs::write(&path, copy).expect("the website is writable");
        } else {
            assert!(
                std::fs::read_to_string(&path).is_ok_and(|now| now == copy),
                "the website's {name} differs from docs/{name}.md; \
                 run this test with UPDATE_DOCS=1"
            );
        }
    }
}
