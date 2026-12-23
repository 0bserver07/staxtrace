//! Codex's tool calls in the words of Claude Code.
//!
//! The rest of staxtrace knows one set of tools: a command is `Bash` with a
//! `command`, a change is an `Edit` of a `file_path` from an `old_string` to a
//! `new_string`. Tools that have no counterpart keep their own names.

use std::path::Path;

use serde_json::{Map, Value, json};

use super::script;

/// The most that is kept of a script that calls no tool.
const SCRIPT: usize = 2_000;

/// A tool call.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Call {
    pub(super) name: String,
    pub(super) input: Map<String, Value>,
}

impl Call {
    fn new(name: &str, input: Value) -> Self {
        let input = match input {
            Value::Object(fields) => fields,
            _ => Map::new(),
        };
        let name = name.to_owned();
        Self { name, input }
    }

    /// What tells the call from others of the same tool: its command or file.
    pub(super) fn subject(&self) -> &str {
        let subject = self.input.get("command").or(self.input.get("file_path"));
        subject.and_then(Value::as_str).unwrap_or_default()
    }
}

/// The calls that an item of a reply stands for, with `dir` as the folder that
/// the session works in. None if the item is no call.
pub(super) fn of_item(item: &Map<String, Value>, dir: &str) -> Vec<Call> {
    let text = |key: &str| item.get(key).and_then(Value::as_str).unwrap_or_default();
    match text("type") {
        "function_call" => {
            let name = match text("namespace") {
                // The tools of an MCP server.
                space if space.starts_with("mcp__") => {
                    format!("{}__{}", space.trim_end_matches('_'), text("name"))
                }
                _ => text("name").to_owned(),
            };
            let given = serde_json::from_str(text("arguments")).unwrap_or_default();
            of_tool(&name, given, dir)
        }
        "custom_tool_call" if text("name") == "exec" => of_script(text("input"), dir),
        "custom_tool_call" => of_tool(text("name"), text("input").into(), dir),
        "local_shell_call" => {
            let given = item.get("action").cloned().unwrap_or_default();
            of_tool("shell", given, dir)
        }
        "web_search_call" => vec![web(item.get("action").unwrap_or(&Value::Null))],
        "tool_search_call" => {
            let given = item.get("arguments").cloned().unwrap_or_default();
            vec![Call::new("tool_search", given)]
        }
        "image_generation_call" => vec![Call::new("image_generation", Value::Null)],
        _ => Vec::new(),
    }
}

fn of_script(script: &str, dir: &str) -> Vec<Call> {
    let mut calls = Vec::new();
    for call in script::calls(script) {
        calls.extend(of_tool(call.name, call.given, dir));
    }
    if calls.is_empty() {
        let start: String = script.chars().take(SCRIPT).collect();
        calls.push(Call::new("exec", json!({"script": start})));
    }
    // A patch put together in the script: at least which files it changes.
    if let Some(at) = calls.iter().position(|call| call.name == "apply_patch") {
        let files = files_in(script, dir);
        if !files.is_empty() {
            calls.retain(|call| call.name != "apply_patch");
            let edits = files
                .into_iter()
                .map(|(name, file)| Call::new(name, json!({"file_path": file})));
            calls.splice(at..at, edits);
        }
    }
    calls
}

fn of_tool(name: &str, given: Value, dir: &str) -> Vec<Call> {
    let text = |key: &str| given.get(key).and_then(Value::as_str);
    match name {
        "exec_command" | "shell" | "shell_command" | "container.exec" => {
            let command = command(given.get("cmd").or(given.get("command")));
            if command.contains(BEGIN) {
                let calls = of_patch(&command, dir);
                if !calls.is_empty() {
                    return calls;
                }
            }
            let mut call = Call::new("Bash", json!({"command": command}));
            let workdir = text("workdir").filter(|workdir| *workdir != dir);
            if let Some(workdir) = workdir {
                call.input.insert("workdir".to_owned(), workdir.into());
            }
            vec![call]
        }
        "apply_patch" => {
            let patch = given.as_str().or(text("input")).or(text("patch"));
            let calls = of_patch(patch.unwrap_or_default(), dir);
            if calls.is_empty() {
                return vec![Call::new(name, given)];
            }
            calls
        }
        "view_image" | "read_file" => {
            let file = text("path").or(text("file_path")).unwrap_or_default();
            vec![Call::new("Read", json!({"file_path": absolute(file, dir)}))]
        }
        "web__run" | "web_search" => vec![web(&given)],
        "spawn_agent" => {
            let task = text("task_name").unwrap_or_default();
            // What the agent is told is encrypted in recent versions.
            let told = text("message").filter(|message| !is_encrypted(message));
            let mut call = Call::new(
                "Agent",
                json!({"description": task, "prompt": told.unwrap_or(task)}),
            );
            if let Some(kind) = text("agent_type") {
                call.input.insert("subagent_type".to_owned(), kind.into());
            }
            vec![call]
        }
        _ => {
            let mut given = match given {
                Value::Object(fields) => fields,
                Value::Null => Map::new(),
                other => Map::from_iter([("input".to_owned(), other)]),
            };
            given.retain(|_, value| !value.as_str().is_some_and(is_encrypted));
            let name = name.to_owned();
            vec![Call { name, input: given }]
        }
    }
}

/// A command as it is typed: `ls -l` for `["bash", "-lc", "ls -l"]`.
fn command(given: Option<&Value>) -> String {
    match given {
        Some(Value::String(command)) => command.clone(),
        Some(Value::Array(words)) => {
            let words: Vec<&str> = words.iter().filter_map(Value::as_str).collect();
            match &words[..] {
                [_, flag, command] if matches!(*flag, "-c" | "-lc" | "-ic") => {
                    (*command).to_owned()
                }
                words => words.join(" "),
            }
        }
        _ => String::new(),
    }
}

/// A search of the web, or the page it opens.
fn web(given: &Value) -> Call {
    let first = |list: &str, key: &str| given.get(list)?.get(0)?.get(key)?.as_str();
    let text = |key: &str| given.get(key).and_then(Value::as_str);
    if let Some(query) = text("query").or(first("search_query", "q")) {
        return Call::new("WebSearch", json!({"query": query}));
    }
    match text("url").or(first("open", "ref_id")) {
        Some(page) => Call::new("WebFetch", json!({"url": page})),
        None => Call::new("WebSearch", given.clone()),
    }
}

fn is_encrypted(text: &str) -> bool {
    text.len() > 80 && text.starts_with("gAAAA")
}

const BEGIN: &str = "*** Begin Patch";

/// The tools that change files.
pub(super) const CHANGES: [&str; 4] = ["Edit", "MultiEdit", "Write", "Delete"];

/// What a line of a patch says it does to a file, by the tool that does it.
const FILES: [(&str, &str); 3] = [
    ("*** Update File: ", "Edit"),
    ("*** Add File: ", "Write"),
    ("*** Delete File: ", "Delete"),
];

/// The file a line of a patch begins with, and the tool that does this to one.
fn file_in(line: &str, dir: &str) -> Option<(&'static str, String)> {
    let (tool, file) = FILES
        .iter()
        .find_map(|(start, tool)| Some((*tool, line.strip_prefix(start)?)))?;
    Some((tool, absolute(file.trim(), dir)))
}

/// The files that the patches in a script change, however it writes them.
fn files_in(script: &str, dir: &str) -> Vec<(&'static str, String)> {
    let mut files = Vec::new();
    for (at, _) in script.match_indices("*** ") {
        let line = &script[at..];
        let ends = ["\\n", "\\r", "\n", "\"", "'", "`"];
        let end = ends.iter().filter_map(|end| line.find(end)).min();
        let file = file_in(&line[..end.unwrap_or(line.len())], dir);
        files.extend(file.filter(|file| !files.contains(file)));
    }
    files
}

/// A patch as a call for each file it changes.
fn of_patch(patch: &str, dir: &str) -> Vec<Call> {
    let mut calls = Vec::new();
    let mut lines = patch.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((tool, file)) = file_in(line, dir) else {
            continue;
        };
        let mut call = Call::new(tool, json!({"file_path": file}));
        let mut edits = vec![(String::new(), String::new())];
        while let Some(line) = lines.next_if(|line| !line.starts_with("*** ") || is_inside(line)) {
            if let Some(new_name) = line.strip_prefix("*** Move to: ") {
                let new_name = absolute(new_name.trim(), dir);
                call.input.insert("move_to".to_owned(), new_name.into());
            } else if line.starts_with("@@") {
                edits.push(Default::default());
            } else if line.starts_with(END) {
                // It says where the change is, and is no text of the file.
            } else if let Some((before, after)) = edits.last_mut() {
                let (sign, text) = line.split_at_checked(1).unwrap_or((" ", ""));
                if sign != "+" {
                    before.push_str(text);
                    before.push('\n');
                }
                if sign != "-" {
                    after.push_str(text);
                    after.push('\n');
                }
            }
        }
        edits.retain(|(before, after)| before != after);
        if tool == "Write" {
            let content: String = edits.into_iter().map(|(_, after)| after).collect();
            call.input.insert("content".to_owned(), content.into());
        } else if edits.len() == 1 {
            let (before, after) = edits.remove(0);
            call.input.insert("old_string".to_owned(), before.into());
            call.input.insert("new_string".to_owned(), after.into());
        } else if !edits.is_empty() {
            call.name = "MultiEdit".to_owned();
            let edits = edits
                .into_iter()
                .map(|(before, after)| json!({"old_string": before, "new_string": after}));
            call.input.insert("edits".to_owned(), edits.collect());
        }
        calls.push(call);
    }
    calls
}

const END: &str = "*** End of File";

/// Whether a line that begins like the next file belongs to the last one.
fn is_inside(line: &str) -> bool {
    line.starts_with("*** Move to: ") || line.starts_with(END)
}

fn absolute(file: &str, dir: &str) -> String {
    if file.is_empty() || file.starts_with("${") {
        return file.to_owned();
    }
    Path::new(dir).join(file).to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The calls of an item in a session that works in `/srv/shop`.
    fn calls(item: Value) -> Vec<(String, Value)> {
        let Value::Object(item) = item else {
            panic!("an item is an object");
        };
        let calls = of_item(&item, "/srv/shop").into_iter();
        calls.map(|call| (call.name, call.input.into())).collect()
    }

    fn function(name: &str, given: Value) -> Vec<(String, Value)> {
        calls(json!({"type": "function_call", "name": name, "arguments": given.to_string()}))
    }

    fn script(script: &str) -> Vec<(String, Value)> {
        calls(json!({"type": "custom_tool_call", "name": "exec", "input": script}))
    }

    fn one(name: &str, input: Value) -> Vec<(String, Value)> {
        vec![(name.to_owned(), input)]
    }

    #[test]
    fn a_command_is_bash_however_it_is_given() {
        let expected = one("Bash", json!({"command": "ls -l"}));
        for (name, given) in [
            (
                "exec_command",
                json!({"cmd": "ls -l", "workdir": "/srv/shop"}),
            ),
            ("shell_command", json!({"command": "ls -l"})),
            ("shell", json!({"command": ["bash", "-lc", "ls -l"]})),
            ("shell", json!({"command": ["ls", "-l"]})),
            (
                "container.exec",
                json!({"command": ["/bin/zsh", "-c", "ls -l"], "timeout": 5}),
            ),
        ] {
            assert_eq!(function(name, given), expected, "{name}");
        }
        let action = json!({"type": "exec", "command": ["bash", "-lc", "ls -l"]});
        assert_eq!(
            calls(json!({"type": "local_shell_call", "action": action})),
            expected
        );
        assert_eq!(
            script("text(await tools.exec_command({cmd: 'ls -l'}))"),
            expected
        );
        assert_eq!(
            function("exec_command", json!({"cmd": "ls", "workdir": "/srv/docs"})),
            one("Bash", json!({"command": "ls", "workdir": "/srv/docs"}))
        );
        assert_eq!(
            function("shell", json!(null)),
            one("Bash", json!({"command": ""}))
        );
    }

    const PATCH: &str = "*** Begin Patch\n*** Update File: shop.py\n*** Move to: till.py\n@@ def total\n \
                         a = 1\n-b = 2\n+b = 3\n*** Update File: /srv/two.py\n@@\n-x\n+y\n@@\n-p\n+q\n\
                         *** End of File\n*** Add File: new.py\n+one\n+two\n*** Delete File: old.py\n*** End Patch";

    #[test]
    fn a_patch_is_a_call_for_each_file() {
        let expected = [
            (
                "Edit",
                json!({"file_path": "/srv/shop/shop.py", "move_to": "/srv/shop/till.py",
                    "old_string": "a = 1\nb = 2\n", "new_string": "a = 1\nb = 3\n"}),
            ),
            (
                "MultiEdit",
                json!({"file_path": "/srv/two.py", "edits": [
                    {"old_string": "x\n", "new_string": "y\n"},
                    {"old_string": "p\n", "new_string": "q\n"},
                ]}),
            ),
            (
                "Write",
                json!({"file_path": "/srv/shop/new.py", "content": "one\ntwo\n"}),
            ),
            ("Delete", json!({"file_path": "/srv/shop/old.py"})),
        ]
        .map(|(name, input)| (name.to_owned(), input));
        let direct = json!({"type": "custom_tool_call", "name": "apply_patch", "input": PATCH});
        assert_eq!(calls(direct), expected);
        assert_eq!(function("apply_patch", json!({"input": PATCH})), expected);
        let typed = format!("apply_patch <<'EOF'\n{PATCH}\nEOF\n");
        assert_eq!(function("exec_command", json!({"cmd": typed})), expected);
        let scripted = format!("text(await tools.apply_patch({}));", json!(PATCH));
        assert_eq!(script(&scripted), expected);
    }

    #[test]
    fn of_a_patch_that_a_script_puts_together_the_files_are_known() {
        let calls = script(
            r#"
                const parts = files.map(f => change(f)).join("\n");
                await tools.apply_patch("*** Begin Patch\n*** Update File: a.py\n" + parts
                    + "\n*** Delete File: b.py\n*** End Patch");
                await tools.exec_command({cmd: "make"});
            "#,
        );
        assert_eq!(
            calls,
            [
                ("Edit", json!({"file_path": "/srv/shop/a.py"})),
                ("Delete", json!({"file_path": "/srv/shop/b.py"})),
                ("Bash", json!({"command": "make"})),
            ]
            .map(|(name, input)| (name.to_owned(), input))
        );
    }

    #[test]
    fn a_patch_that_cannot_be_read_stays_what_it_is() {
        let item = json!({"type": "custom_tool_call", "name": "apply_patch", "input": "?"});
        assert_eq!(calls(item), [("apply_patch".to_owned(), json!({}))]);
        let command = "grep '*** Begin Patch' notes";
        assert_eq!(
            function("exec_command", json!({"cmd": command})),
            one("Bash", json!({"command": command}))
        );
    }

    #[test]
    fn a_script_without_a_call_is_kept_itself() {
        let long = format!("text(1);{}", " ".repeat(5_000));
        let calls = script(&long);
        assert_eq!(calls[0].0, "exec");
        assert_eq!(calls[0].1["script"].as_str().map(str::len), Some(SCRIPT));
    }

    #[test]
    fn searches_and_pages_are_told_by_what_they_look_for() {
        let action = json!({"type": "search", "query": "rust zstd"});
        assert_eq!(
            calls(json!({"type": "web_search_call", "action": action})),
            one("WebSearch", json!({"query": "rust zstd"}))
        );
        let action = json!({"type": "open_page", "url": "https://example.org/"});
        assert_eq!(
            calls(json!({"type": "web_search_call", "action": action})),
            one("WebFetch", json!({"url": "https://example.org/"}))
        );
        assert_eq!(
            calls(json!({"type": "web_search_call"})),
            one("WebSearch", json!({}))
        );
        assert_eq!(
            script(r#"await tools.web__run({search_query: [{q: "rust zstd"}]})"#),
            one("WebSearch", json!({"query": "rust zstd"}))
        );
    }

    #[test]
    fn what_an_agent_is_told_is_kept_if_it_can_be_read() {
        let secret = format!("gAAAA{}", "x".repeat(100));
        assert_eq!(
            function(
                "spawn_agent",
                json!({"task_name": "check_prices", "message": secret})
            ),
            one(
                "Agent",
                json!({"description": "check_prices", "prompt": "check_prices"})
            )
        );
        assert_eq!(
            function(
                "spawn_agent",
                json!({"message": "Check it", "agent_type": "explorer"})
            ),
            one(
                "Agent",
                json!({"description": "", "prompt": "Check it", "subagent_type": "explorer"})
            )
        );
        assert_eq!(
            function(
                "send_message",
                json!({"target": "check_prices", "message": secret})
            ),
            one("send_message", json!({"target": "check_prices"}))
        );
    }

    #[test]
    fn other_tools_keep_their_names() {
        let item = json!({
            "type": "function_call", "namespace": "mcp__maps__", "name": "find", "arguments": "{\"q\":1}",
        });
        assert_eq!(calls(item), one("mcp__maps__find", json!({"q": 1})));
        assert_eq!(
            function("brand_new", json!([1])),
            one("brand_new", json!({"input": [1]}))
        );
        assert_eq!(
            function("view_image", json!({"path": "a.png"})),
            one("Read", json!({"file_path": "/srv/shop/a.png"}))
        );
        assert!(calls(json!({"type": "reasoning"})).is_empty());
        assert!(calls(json!({})).is_empty());
    }
}
