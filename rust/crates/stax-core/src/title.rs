//! What a session is about, for lists: the first thing its user typed.

use crate::queries::outcome::is_injected_user_text;

/// Finds a session's title in what was said in the user's name, given in order.
///
/// Where the user typed nothing, it is the slash command or the message of
/// another agent that the session began with. The rest of what a harness says in
/// the user's name is no title.
#[derive(Debug, Default)]
pub struct Title {
    typed: Option<String>,
    began_with: Option<String>,
}

impl Title {
    /// Looks at the next text. `true` once no later one can be the title.
    pub fn read(&mut self, text: &str) -> bool {
        if self.typed.is_some() {
            return true;
        }
        let text = text.trim();
        if !is_injected_user_text(text) {
            let pasted = inside(text, "pasted_content").filter(|_| text.starts_with('<'));
            let title = pasted.unwrap_or(text);
            if !title.is_empty() {
                self.typed = Some(title.to_owned());
            }
        } else if let Some(command) = inside(text, "command-name") {
            match inside(text, "command-args") {
                // Told to do something, unlike with `/clear` or `/model`.
                Some(told) if !told.is_empty() => self.typed = Some(format!("{command} {told}")),
                _ => self.began(command),
            }
        } else if let Some(told) = inside(text, "teammate-message") {
            self.began(told);
        }
        self.typed.is_some()
    }

    fn began(&mut self, with: &str) {
        self.began_with.get_or_insert_with(|| with.to_owned());
    }

    /// The title, or `None` when nothing read makes one.
    #[must_use]
    pub fn found(self) -> Option<String> {
        self.typed.or(self.began_with)
    }
}

/// What stands in the first `<tag …>` of `text`.
fn inside<'t>(text: &'t str, tag: &str) -> Option<&'t str> {
    let (_, rest) = text.split_once(&format!("<{tag}"))?;
    let (_, rest) = rest.split_once('>')?;
    let end = rest.find(&format!("</{tag}>")).unwrap_or(rest.len());
    Some(rest[..end].trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn title(texts: &[&str]) -> Option<String> {
        let mut title = Title::default();
        let _ = texts.iter().any(|text| title.read(text));
        title.found()
    }

    const CLEAR: &str = "<command-name>/clear</command-name>\n<command-args></command-args>";
    const REVIEW: &str = "<command-message>review</command-message>\n\
         <command-name>/review</command-name>\n<command-args>the parser</command-args>";

    #[test]
    fn a_session_is_called_by_what_its_user_typed_first() {
        assert_eq!(title(&[]), None);
        assert_eq!(title(&["fix it", "and test it"]).as_deref(), Some("fix it"));
        assert_eq!(
            title(&["<environment_context>…", CLEAR, "", " \n", "fix it"]).as_deref(),
            Some("fix it")
        );
        assert_eq!(
            title(&[REVIEW, "thanks"]).as_deref(),
            Some("/review the parser")
        );
        assert_eq!(
            title(&["<pasted_content id=\"5b14\">\nthe log\n</pasted_content>\nwhy?"]).as_deref(),
            Some("the log")
        );
    }

    #[test]
    fn without_one_it_is_called_by_what_it_began_with() {
        let mate = "<teammate-message teammate_id=\"lead\">\nWrite the docs\n</teammate-message>";
        assert_eq!(title(&[mate, CLEAR]).as_deref(), Some("Write the docs"));
        assert_eq!(title(&[CLEAR, mate]).as_deref(), Some("/clear"));
        assert_eq!(title(&["<system-reminder>\nnotes"]), None);
    }
}
