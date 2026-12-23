//! What a user typed, out of the messages in their name.
//!
//! Codex puts more there: the project's instructions, the date and the folder, the
//! plugins there are. That is left out. As titles of sessions, in searches and in
//! the count of prompts it would pass for the user's words.

use serde_json::Value;

/// How the parts begin that the user didn't write. One that isn't known stays.
const NOT_TYPED: [&str; 11] = [
    "<codex_internal_context",
    "<environment_context>",
    "<user_instructions>",
    "<turn_context>",
    "# AGENTS.md instructions",
    "<recommended_plugins",
    "<turn_aborted",
    "<skill>",
    "<external_codex_apps_open_page>",
    // Around a picture.
    "<image",
    "</image>",
];

/// The texts of a message or of an answer.
pub(super) fn texts(content: Option<&Value>) -> Vec<&str> {
    match content {
        Some(Value::String(text)) => vec![text],
        Some(Value::Array(parts)) => {
            let texts = parts.iter().map(|part| part.get("text").unwrap_or(part));
            texts.filter_map(Value::as_str).collect()
        }
        _ => Vec::new(),
    }
}

/// What the user typed. `None` if the message is none of theirs.
pub(super) fn typed(content: Option<&Value>) -> Option<String> {
    let typed: Vec<_> = texts(content).into_iter().filter_map(own_words).collect();
    let typed = typed.join("\n");
    if !typed.trim().is_empty() {
        return Some(typed);
    }
    let parts = content.and_then(Value::as_array)?;
    let is_picture = |part: &Value| part.get("type").and_then(Value::as_str) == Some("input_image");
    parts.iter().any(is_picture).then(|| "[Image]".to_owned())
}

/// The user's words in a part of a message.
fn own_words(part: &str) -> Option<String> {
    let start = part.trim_start();
    if NOT_TYPED.iter().any(|other| start.starts_with(other)) {
        return None;
    }
    // Said aloud, and passed on.
    if start.starts_with("<realtime_delegation>") {
        let (_, said) = start.split_once("<input>")?;
        return Some(said.split("</input>").next()?.to_owned());
    }
    // Answers to questions of the model.
    if let Some(answers) = start.strip_prefix("<send_user_message_question_reply>") {
        let answers = answers
            .split("</send_user_message_question_reply>")
            .next()?;
        let answers: Vec<Value> = serde_json::from_str(answers.trim()).ok()?;
        let answers = answers
            .iter()
            .filter_map(|answer| answer.get("answer")?.as_str());
        return Some(answers.collect::<Vec<_>>().join("\n"));
    }
    // The app lists the files and windows that come with it first.
    let first = start.lines().next().unwrap_or_default();
    if first.starts_with("# ") && first.contains(" mentioned by the user") {
        let (_, request) = start.rsplit_once("\n## My request")?;
        return Some(request.split_once('\n')?.1.to_owned());
    }
    Some(part.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn of(parts: &[&str]) -> Option<String> {
        let parts = parts
            .iter()
            .map(|text| json!({"type": "input_text", "text": text}));
        typed(Some(&parts.collect()))
    }

    #[test]
    fn what_codex_adds_is_not_what_the_user_typed() {
        for text in [
            "<codex_internal_context source=\"goal\"> Continue working toward the goal.",
            "<environment_context>\n  <cwd>/x</cwd>\n</environment_context>",
            "<user_instructions>\nbe terse\n</user_instructions>",
            "<turn_context>\nmodel: gpt-5.6\n</turn_context>",
            "# AGENTS.md instructions for /x\n\n<contents…>",
            "<recommended_plugins>\nHere is a list</recommended_plugins>",
            "<turn_aborted>\nThe user interrupted</turn_aborted>",
            "<skill>\n<name>a</name></skill>",
        ] {
            assert_eq!(of(&[text]), None, "{text}");
            assert_eq!(of(&[text, "fix it"]).unwrap(), "fix it");
        }
        for text in [
            "can you tell me what we can borrow as inspiration",
            "## plan for today",
            "why does <environment_context> appear in my titles?",
            "# AGENTS review: read the file and summarise",
        ] {
            assert_eq!(of(&[text]).unwrap(), text);
        }
        assert_eq!(typed(Some(&json!("plain"))).unwrap(), "plain");
        assert_eq!(typed(None), None);
    }

    #[test]
    fn the_users_words_are_found_in_what_is_around_them() {
        assert_eq!(
            of(&[
                "<image name=[Image #1] path=\"/a.png\">",
                "</image>",
                "why?\n[Image #1]"
            ])
            .unwrap(),
            "why?\n[Image #1]"
        );
        assert_eq!(
            of(&["<realtime_delegation>\n  <input>ship it</input>\n  <transcript_delta>…"])
                .unwrap(),
            "ship it"
        );
        let reply = r#"<send_user_message_question_reply>
            [{"question": "Which?", "answer": "both"}, {"answer": "now"}]
            </send_user_message_question_reply>"#;
        assert_eq!(of(&[reply]).unwrap(), "both\nnow");
        let app =
            "\n# Files mentioned by the user:\n\n## a.png: /a.png\n\n## My request:\nwhy?\nsay";
        assert_eq!(of(&[app]).unwrap(), "why?\nsay");
        let picture = json!([{"type": "input_text", "text": "<image>"}, {"type": "input_image"}]);
        assert_eq!(typed(Some(&picture)).unwrap(), "[Image]");
    }
}
