//! What the user typed, among all that a log has in the user's name.

use std::borrow::Cow;

use serde_json::Value;

use crate::queries::outcome::is_injected_user_text;

/// What a slash command starts with that the model answers, like `/review`. One
/// that the program answers itself, like `/clear`, starts with its name.
const ASKS_THE_MODEL: &str = "<command-message>";

/// Whether the user typed a line of a log. It has the role of the user and no
/// tool's result, and says `text`.
#[must_use]
pub fn is_typed(line: &Value, text: &str) -> bool {
    is_typed_text(text) && !is_marked(line)
}

/// [`is_typed`] for a row of `messages`.
#[must_use]
pub fn is_typed_row(text: &str, raw_json: Option<&str>) -> bool {
    is_typed_text(text)
        && !raw_json
            .filter(|raw| MARKS.iter().any(|mark| raw.contains(mark)))
            .and_then(|raw| serde_json::from_str(raw).ok())
            .is_some_and(|line| is_marked(&line))
}

fn is_typed_text(text: &str) -> bool {
    text.trim_start().starts_with(ASKS_THE_MODEL) || !is_injected_user_text(text)
}

/// One of these is in every line that [`is_marked`] can be true for.
const MARKS: [&str; 3] = ["\"isMeta\"", "\"isCompactSummary\"", "\"origin\""];

/// Whether Claude Code says that the line is not from the user: text it added, the
/// summary of what came before, or a message from somewhere else.
fn is_marked(line: &Value) -> bool {
    let is = |mark: &str| line.get(mark).and_then(Value::as_bool) == Some(true);
    let from = line.pointer("/origin/kind").and_then(Value::as_str);
    is("isMeta") || is("isCompactSummary") || from.is_some_and(|from| from != "human")
}

/// `text` without what an agent put around the user's words. Droid adds notes: on
/// the system before the first prompt, on a folder after one that names it. Grok
/// puts each prompt between two tags.
#[must_use]
pub fn own_words(text: &str) -> &str {
    const NOTE: (&str, &str) = ("<system-reminder>", "</system-reminder>");
    let mut text = text.trim();
    while let Some(end) = text.strip_prefix(NOTE.0).and_then(|note| note.find(NOTE.1)) {
        text = text[NOTE.0.len() + end + NOTE.1.len()..].trim_start();
    }
    while let Some(start) = text
        .strip_suffix(NOTE.1)
        .and_then(|note| note.rfind(NOTE.0))
    {
        text = text[..start].trim_end();
    }
    text.strip_prefix("<user_query>")
        .and_then(|text| text.strip_suffix("</user_query>"))
        .map_or(text, str::trim)
}

/// A prompt the way the user saw it. The log has a slash command as tags, and a
/// pasted text between two.
#[must_use]
pub fn as_typed(text: &str) -> Cow<'_, str> {
    let text = own_words(text);
    if !text.starts_with('<') {
        return Cow::Borrowed(text);
    }
    if let Some(command) = inside(text, "command-name") {
        return match inside(text, "command-args") {
            Some(told) if !told.is_empty() => Cow::Owned(format!("{command} {told}")),
            _ => Cow::Borrowed(command),
        };
    }
    Cow::Borrowed(inside(text, "pasted_content").unwrap_or(text))
}

/// What stands in the first `<tag …>` of `text`.
pub(crate) fn inside<'t>(text: &'t str, tag: &str) -> Option<&'t str> {
    let (_, rest) = text.split_once(&format!("<{tag}"))?;
    let (_, rest) = rest.split_once('>')?;
    let end = rest.find(&format!("</{tag}>")).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const REVIEW: &str = "<command-message>review</command-message>\n\
         <command-name>/review</command-name>\n<command-args>the parser</command-args>";
    const CLEAR: &str = "<command-name>/clear</command-name>\n\
         <command-message>clear</command-message>\n<command-args></command-args>";

    #[test]
    fn what_the_program_wrote_is_not_typed() {
        let typed = |marks: Value, text: &str| {
            let raw = marks.to_string();
            let by_row = is_typed_row(text, Some(&raw));
            assert_eq!(by_row, is_typed(&marks, text), "{marks} {text}");
            by_row
        };
        assert!(typed(json!({}), "fix it"));
        assert!(typed(
            json!({"isMeta": false, "origin": {"kind": "human"}}),
            "fix it"
        ));
        assert!(!typed(json!({"isMeta": true}), "# How to review"));
        assert!(!typed(json!({"isCompactSummary": true}), "So far: …"));
        assert!(!typed(json!({"origin": {"kind": "peer"}}), "I'm done"));
        assert!(!typed(
            json!({}),
            "<task-notification>\n<task-id>1</task-id>"
        ));
        // It says so in a prompt, which doesn't make it so.
        assert!(typed(
            json!({"message": {"content": "\"isMeta\": true"}}),
            "\"isMeta\": true"
        ));
        assert!(is_typed_row("fix it", None));
        assert!(is_typed_row("fix it", Some("\"isMeta\" in no JSON")));
    }

    #[test]
    fn a_slash_command_is_a_prompt_if_the_model_answers_it() {
        assert!(is_typed(&json!({}), REVIEW));
        assert!(!is_typed(&json!({}), CLEAR));
    }

    #[test]
    fn notes_of_the_agent_are_not_part_of_a_prompt() {
        let note = "<system-reminder>\nToday is Monday\n</system-reminder>\n";
        for (text, said) in [
            (format!("{note}{note}fix it"), "fix it"),
            (format!("fix it\n{note}{note}"), "fix it"),
            (format!("{note}fix it\n\n{note}"), "fix it"),
            ("<user_query>\nfix it\n</user_query>".to_owned(), "fix it"),
            (format!("{note}<user_query>fix it</user_query>"), "fix it"),
        ] {
            assert!(is_typed(&json!({}), &text), "{text}");
            assert_eq!(as_typed(&text), said, "{text}");
        }
        for text in [
            format!("{note}{note}"),
            format!("{note}<task-notification>done</task-notification>"),
            "<system-reminder>cut off".to_owned(),
        ] {
            assert!(!is_typed(&json!({}), &text), "{text}");
        }
        // In the middle it is what the user wrote about.
        let about = "why does <system-reminder>x</system-reminder> show up?";
        assert_eq!(own_words(about), about);
    }

    #[test]
    fn a_prompt_is_shown_as_it_was_typed() {
        assert_eq!(as_typed(" fix it\n"), "fix it");
        assert_eq!(as_typed(REVIEW), "/review the parser");
        assert_eq!(as_typed(CLEAR), "/clear");
        assert_eq!(
            as_typed("<pasted_content id=\"5b14\">\nthe log\n</pasted_content>\nwhy?"),
            "the log"
        );
        assert_eq!(as_typed("<div> is not closed"), "<div> is not closed");
        assert_eq!(as_typed("see <command-name>x"), "see <command-name>x");
    }
}
