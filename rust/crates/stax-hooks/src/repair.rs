//! `hooks/_repair.py` — canonicalise stale hook commands, change nothing else.
//!
//! A hook entry that names a program somewhere else (`/old/bin/stax-hooks run …`)
//! or an older spelling still *parses* as ours, so `repair` rewrites exactly that
//! `command` string to the portable form and leaves every byte around it. An
//! entry of ours under the wrong event moves to the right one, and one for a hook
//! that there is no more goes. No hooks added, every entry of another tool
//! untouched, a per-file backup before any mutation, and `--dry-run` reports
//! without writing.
//!
//! # The `$HOME` walk
//!
//! `--scope all` is the only verb in the whole CLI that walks the user's home
//! directory, and it is bounded three ways: never into a symlinked directory,
//! never below eight levels, never into a pruned name. The prune list is data,
//! transcribed exactly — a name missing from it is a slower scan, a name added
//! to it is a settings file the user asked to repair and did not get.
//!
//! It runs only when asked. Nothing here is reachable from an install script or
//! from any other verb.

use std::path::{Path, PathBuf};

use stax_core::queries::pyjson::Value;

use crate::install::{
    Env, atomic_write_json, back_up, count_other_hooks, entry_is_ours, read_settings,
    resolve_settings_path,
};
use crate::templates;

/// `_VALID_REPAIR_SCOPES`.
pub const VALID_REPAIR_SCOPES: [&str; 3] = ["project", "user", "all"];

/// `_PRUNE_DIRS` — transcribed, not summarised.
pub const PRUNE_DIRS: [&str; 30] = [
    "node_modules",
    ".git",
    ".npm",
    ".cache",
    ".nvm",
    ".Trash",
    ".rustup",
    ".cargo",
    ".gradle",
    ".m2",
    ".bun",
    ".deno",
    ".pnpm-store",
    "__pycache__",
    ".venv",
    "venv",
    "env",
    ".tox",
    ".nox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".hatch",
    ".eggs",
    "build",
    "dist",
    "target",
    ".next",
    ".nuxt",
    ".svelte-kit",
];

/// The two names `_PRUNE_DIRS` carries that do not fit the list above.
///
/// `frozenset` is unordered and this port needs a stable one, so the set is
/// split rather than reordered: [`PRUNE_DIRS`] plus these two is the whole set.
/// `.parcel-cache` and `Library` are the remaining members.
pub const PRUNE_DIRS_TAIL: [&str; 2] = [".parcel-cache", "Library"];

/// `_MAX_DEPTH`.
pub const MAX_DEPTH: usize = 8;

/// `RepairReport`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RepairReport {
    /// The scope asked for.
    pub scope: String,
    /// Was this a dry run?
    pub dry_run: bool,
    /// `settings.json` files inspected, in walk order.
    pub scanned_files: Vec<String>,
    /// `(file, hook_id, old, new)` for every rewritten command.
    pub repaired: Vec<RepairedCommand>,
    /// `.bak.<ts>` files written.
    pub backups: Vec<String>,
    /// Directories skipped during the walk (informational).
    pub pruned_dirs: usize,
}

impl RepairReport {
    /// `files_changed` — `len({entry["file"] for entry in repaired})`.
    #[must_use]
    pub fn files_changed(&self) -> usize {
        let mut files: Vec<&str> = self
            .repaired
            .iter()
            .map(|entry| entry.file.as_str())
            .collect();
        files.sort_unstable();
        files.dedup();
        files.len()
    }
}

/// One rewritten `command` string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairedCommand {
    /// The settings file it lives in.
    pub file: String,
    /// The hook id the command names.
    pub hook_id: String,
    /// The command, or `event: command` for one under the wrong event.
    pub old: String,
    /// The same as it is now, or that it was removed.
    pub new: String,
}

fn is_pruned(name: &str) -> bool {
    PRUNE_DIRS.contains(&name) || PRUNE_DIRS_TAIL.contains(&name)
}

/// `_scan_settings_files(root)` — `([…/.claude/settings.json], pruned_count)`.
///
/// `os.walk(topdown=True)` yields directories in `os.scandir` order and prunes
/// by mutating `dirnames` in place; this reproduces the *set* of files and the
/// pruned *count*, and sorts the result so the report is deterministic across
/// filesystems. The reference's own order is `scandir`'s, which is already
/// arbitrary — DIV-258 records the sort as the deliberate difference.
#[must_use]
pub fn scan_settings_files(root: &Path, max_depth: usize) -> (Vec<PathBuf>, usize) {
    let root = stax_core::queries::paths::canonical(root).unwrap_or_else(|_| root.to_path_buf());
    let mut found: Vec<PathBuf> = Vec::new();
    let mut pruned = 0_usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root, 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(reader) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = Vec::new();
        let mut has_settings = false;
        for entry in reader.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                subdirs.push(path);
            } else if meta.is_symlink() && path.is_dir() {
                // Counted as a directory by `os.walk`, then stripped by the
                // `os.path.islink` test below.
                subdirs.push(path);
            } else if path.file_name().is_some_and(|name| name == "settings.json") {
                has_settings = true;
            }
        }
        if depth >= max_depth {
            pruned += subdirs.len();
        } else {
            for path in subdirs {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let is_link = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_symlink());
                if is_pruned(&name) || is_link {
                    pruned += 1;
                    continue;
                }
                stack.push((path, depth + 1));
            }
        }
        if has_settings && dir.file_name().is_some_and(|name| name == ".claude") {
            found.push(dir.join("settings.json"));
        }
    }
    found.sort();
    (found, pruned)
}

/// `_repair_settings_obj(settings)` — `(new_settings, changes)`, a change being
/// the hook, what there was and what there is.
#[must_use]
pub fn repair_settings_obj(settings: &Value) -> (Value, Vec<(String, String, String)>) {
    let mut new = settings.clone();
    let mut changes: Vec<(String, String, String)> = Vec::new();
    let Some(Value::Object(events)) = get_mut(&mut new, "hooks") else {
        return (new, changes);
    };

    let mut moved: Vec<(&'static str, Value)> = Vec::new();
    for (event, groups) in events.iter_mut() {
        let Value::Array(groups) = groups else {
            continue;
        };
        groups.retain_mut(|group| {
            let Some(Value::Array(entries)) = get_mut(group, "hooks") else {
                return true;
            };
            let some = !entries.is_empty();
            entries.retain_mut(|entry| {
                let Some((hook_id, capture_content)) = entry_is_ours(entry) else {
                    return true;
                };
                let Some(Value::Str(command)) = get_mut(entry, "command") else {
                    return true;
                };
                if templates::is_canonical(event, command) {
                    return true;
                }
                let old = command.clone();
                let fixed = templates::canonical_command(&hook_id, capture_content);
                match templates::group_of(&hook_id, capture_content) {
                    Some((right, _)) if right == event => {
                        command.clone_from(&fixed);
                        changes.push((hook_id, old, fixed));
                        true
                    }
                    Some((right, group)) => {
                        moved.push((right, group));
                        let (old, new) = (format!("{event}: {old}"), format!("{right}: {fixed}"));
                        changes.push((hook_id, old, new));
                        false
                    }
                    None => {
                        changes.push((hook_id, old, "removed, there is no such hook now".into()));
                        false
                    }
                }
            });
            !(some && entries.is_empty())
        });
    }

    for (event, group) in moved {
        match events.iter_mut().find(|(name, _)| name == event) {
            Some((_, Value::Array(groups))) if groups.contains(&group) => {}
            Some((_, Value::Array(groups))) => groups.push(group),
            // Not a list, so not ours to change. `install` says so.
            Some(_) => return (settings.clone(), Vec::new()),
            None => events.push((event.to_string(), Value::Array(vec![group]))),
        }
    }
    let had = |event: &str| match settings.get("hooks").and_then(|hooks| hooks.get(event)) {
        Some(Value::Array(groups)) => !groups.is_empty(),
        _ => false,
    };
    events.retain(|(event, groups)| {
        !(matches!(groups, Value::Array(groups) if groups.is_empty()) && had(event))
    });
    (new, changes)
}

fn get_mut<'a>(value: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    let Value::Object(entries) = value else {
        return None;
    };
    let (_, found) = entries.iter_mut().find(|(name, _)| name == key)?;
    Some(found)
}

/// `_repair_one_file(path, dry_run=…)`.
fn repair_one_file(
    path: &Path,
    dry_run: bool,
    now_epoch_secs: i64,
) -> (Vec<(String, String, String)>, Option<String>) {
    if !path.exists() {
        return (Vec::new(), None);
    }
    let Ok(settings) = read_settings(path) else {
        // A broken settings file is the user's to fix; we will not touch it.
        return (Vec::new(), None);
    };
    let (new_settings, changes) = repair_settings_obj(&settings);
    if changes.is_empty() {
        return (Vec::new(), None);
    }
    // The invariant: a repair must never change the count of non-ours hooks.
    if count_other_hooks(&new_settings) != count_other_hooks(&settings) {
        return (Vec::new(), None);
    }
    let mut backup_path = None;
    if !dry_run {
        backup_path = back_up(path, now_epoch_secs)
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
        atomic_write_json(path, &new_settings);
    }
    (changes, backup_path)
}

/// `repair(scope, dry_run=…)`.
///
/// # Errors
/// The `ValueError` an unknown scope raises.
pub fn repair(scope: &str, dry_run: bool, env: &Env) -> Result<RepairReport, String> {
    if !VALID_REPAIR_SCOPES.contains(&scope) {
        return Err(format!(
            "scope must be one of ('project', 'user', 'all'), got '{scope}'"
        ));
    }
    let mut report = RepairReport {
        scope: scope.to_owned(),
        dry_run,
        ..RepairReport::default()
    };

    let targets: Vec<PathBuf> = if scope == "all" {
        let (files, pruned) = scan_settings_files(&env.home, MAX_DEPTH);
        report.pruned_dirs = pruned;
        files
    } else {
        vec![resolve_settings_path(scope, env)?]
    };

    for path in targets {
        report
            .scanned_files
            .push(path.to_string_lossy().into_owned());
        let (changes, backup_path) = repair_one_file(&path, dry_run, env.now_epoch_secs);
        for (hook_id, old, new) in changes {
            report.repaired.push(RepairedCommand {
                file: path.to_string_lossy().into_owned(),
                hook_id,
                old,
                new,
            });
        }
        if let Some(backup) = backup_path {
            report.backups.push(backup);
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stax_core::queries::pyjson;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "stax-hooks-repair-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn env(&self) -> Env {
            Env {
                cwd: self.0.clone(),
                home: self.0.clone(),
                store_path: self.0.join("store.db"),
                now_epoch_secs: 1_785_521_045,
            }
        }
        fn write(&self, relative: &str, text: &str) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    const STALE: &str = r#"{"hooks": {"Stop": [{"hooks": [
        {"type": "command", "command": "/old/venv/bin/stax hooks run staxtrace-stop"},
        {"type": "command", "command": "someone-elses-tool"}
    ]}]}}"#;

    #[test]
    fn a_stale_absolute_path_becomes_the_portable_form() {
        let scratch = Scratch::new("basic");
        scratch.write(".claude/settings.json", STALE);
        let report = repair("project", false, &scratch.env()).unwrap();
        assert_eq!(report.repaired.len(), 1);
        assert_eq!(report.files_changed(), 1);
        assert_eq!(report.repaired[0].new, "stax-hooks run staxtrace-stop");
        assert_eq!(report.backups.len(), 1);
        let text = std::fs::read_to_string(scratch.0.join(".claude/settings.json")).unwrap();
        assert!(text.contains("someone-elses-tool"), "{text}");
        assert!(!text.contains("/old/venv"), "{text}");
    }

    /// Claude Code runs `PostToolUse` after a tool that worked, so there the hook
    /// for failures never had one to record.
    #[test]
    fn an_entry_under_the_wrong_event_moves_and_a_retired_one_goes() {
        let scratch = Scratch::new("moves");
        let path = scratch.write(
            ".claude/settings.json",
            r#"{"model": "opus", "hooks": {
                "PostToolUse": [
                    {"matcher": "Bash", "hooks": [{"type": "command", "command": "/old/bin/stax-hooks run stackunderflow-post-tool-use --capture-content"}]},
                    {"matcher": "Bash", "hooks": [{"type": "command", "command": "stax-hooks run staxtrace-posttool-nudge"}]}
                ],
                "Stop": [{"hooks": [{"type": "command", "command": "someone-elses-tool"}]}, {"hooks": []}]
            }}"#,
        );
        let report = repair("project", false, &scratch.env()).unwrap();
        let said: Vec<(&str, &str)> = report
            .repaired
            .iter()
            .map(|it| (it.old.as_str(), it.new.as_str()))
            .collect();
        assert_eq!(
            said,
            [
                (
                    "PostToolUse: /old/bin/stax-hooks run stackunderflow-post-tool-use --capture-content",
                    "PostToolUseFailure: stax-hooks run staxtrace-post-tool-use --capture-content",
                ),
                (
                    "stax-hooks run staxtrace-posttool-nudge",
                    "removed, there is no such hook now",
                ),
            ]
        );
        assert_eq!(
            pyjson::dumps_default(&read_settings(&path).unwrap()),
            concat!(
                r#"{"model": "opus", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "someone-elses-tool"}]}, {"hooks": []}], "#,
                r#""PostToolUseFailure": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "stax-hooks run staxtrace-post-tool-use --capture-content"}]}]}}"#
            )
        );
        let again = repair("project", false, &scratch.env()).unwrap();
        assert!(again.repaired.is_empty() && again.backups.is_empty());
    }

    #[test]
    fn an_entry_that_is_already_there_is_not_doubled() {
        let settings = pyjson::loads(
            r#"{"hooks": {
                "PostToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "stax-hooks run staxtrace-post-tool-use"}]}],
                "PostToolUseFailure": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "stax-hooks run staxtrace-post-tool-use"}]}]
            }}"#,
        )
        .unwrap();
        let (new, changes) = repair_settings_obj(&settings);
        assert_eq!(changes.len(), 1);
        assert_eq!(crate::install::detect_our_hooks(&new).len(), 1);
    }

    #[test]
    fn a_dry_run_reports_and_writes_nothing() {
        let scratch = Scratch::new("dry");
        let path = scratch.write(".claude/settings.json", STALE);
        let before = std::fs::read_to_string(&path).unwrap();
        let report = repair("project", true, &scratch.env()).unwrap();
        assert_eq!(report.repaired.len(), 1);
        assert!(report.backups.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn a_canonical_file_is_left_alone() {
        let scratch = Scratch::new("clean");
        scratch.write(
            ".claude/settings.json",
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "stax-hooks run staxtrace-stop"}]}]}}"#,
        );
        let report = repair("project", false, &scratch.env()).unwrap();
        assert!(report.repaired.is_empty());
        assert!(report.backups.is_empty());
    }

    #[test]
    fn the_pre_cutover_python_form_is_stale_and_repaired() {
        // Bare-name `stackunderflow hooks run …` was the reference's canonical;
        // after the split it names a program a Rust-only install does not have,
        // so `repair` rewrites it like any other stale spelling.
        let scratch = Scratch::new("python-form");
        scratch.write(
            ".claude/settings.json",
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "stax hooks run staxtrace-stop"}]}]}}"#,
        );
        let report = repair("project", false, &scratch.env()).unwrap();
        assert_eq!(report.repaired.len(), 1);
        assert_eq!(report.repaired[0].new, "stax-hooks run staxtrace-stop");
    }

    #[test]
    fn the_capture_content_choice_survives_the_rewrite() {
        let scratch = Scratch::new("capture");
        scratch.write(
            ".claude/settings.json",
            r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "/x/stackunderflow hook run staxtrace-stop --capture-content"}]}]}}"#,
        );
        let report = repair("project", false, &scratch.env()).unwrap();
        assert_eq!(
            report.repaired[0].new,
            "stax-hooks run staxtrace-stop --capture-content"
        );
    }

    #[test]
    fn an_unparseable_settings_file_is_skipped_not_rewritten() {
        let scratch = Scratch::new("broken");
        let path = scratch.write(".claude/settings.json", "{not json");
        let report = repair("project", false, &scratch.env()).unwrap();
        assert!(report.repaired.is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
    }

    #[test]
    fn the_home_walk_finds_nested_settings_and_prunes_by_name() {
        let scratch = Scratch::new("walk");
        scratch.write("a/.claude/settings.json", STALE);
        scratch.write("node_modules/pkg/.claude/settings.json", STALE);
        scratch.write("b/c/d/.claude/settings.json", STALE);
        let (found, pruned) = scan_settings_files(&scratch.0, MAX_DEPTH);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(pruned >= 1, "node_modules was not pruned");
        assert!(
            found
                .iter()
                .all(|path| !path.to_string_lossy().contains("node_modules"))
        );
    }

    #[test]
    fn the_home_walk_stops_at_the_depth_budget() {
        let scratch = Scratch::new("depth");
        scratch.write("1/2/3/4/5/6/7/8/9/.claude/settings.json", STALE);
        let (found, pruned) = scan_settings_files(&scratch.0, MAX_DEPTH);
        assert!(found.is_empty(), "{found:?}");
        assert!(pruned > 0);
    }

    #[test]
    fn scope_all_repairs_every_file_it_finds() {
        let scratch = Scratch::new("all");
        scratch.write("a/.claude/settings.json", STALE);
        scratch.write("b/.claude/settings.json", STALE);
        let report = repair("all", false, &scratch.env()).unwrap();
        assert_eq!(report.scanned_files.len(), 2);
        assert_eq!(report.repaired.len(), 2);
        assert_eq!(report.files_changed(), 2);
    }

    #[test]
    fn an_unknown_scope_is_the_reference_message() {
        let scratch = Scratch::new("scope");
        let err = repair("everywhere", false, &scratch.env()).unwrap_err();
        assert_eq!(
            err,
            "scope must be one of ('project', 'user', 'all'), got 'everywhere'"
        );
    }

    #[test]
    fn the_prune_list_is_the_reference_set() {
        // 32 names, and `.claude` is deliberately NOT one of them — pruning it
        // would make `--scope all` find nothing at all.
        assert_eq!(PRUNE_DIRS.len() + PRUNE_DIRS_TAIL.len(), 32);
        assert!(!is_pruned(".claude"));
        assert!(is_pruned("Library") && is_pruned(".parcel-cache"));
    }
}
