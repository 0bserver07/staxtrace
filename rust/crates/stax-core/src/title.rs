//! What a session is about, for lists: the first thing its user typed.

use rusqlite::Connection;

use crate::prompt::{as_typed, inside};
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
            let title = as_typed(text);
            if !title.is_empty() {
                self.typed = Some(title.into_owned());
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

/// How many of a session's first user texts are looked at.
const LOOK_AT: i64 = 50;

/// The title of a stored session, by `sessions.id`.
///
/// # Errors
/// On a SQLite failure.
pub fn session_title(conn: &Connection, session_fk: i64) -> rusqlite::Result<Option<String>> {
    // `seq` is read so that SQLite can stop at the first row.
    let mut stmt = conn.prepare_cached(
        "SELECT seq, content_text FROM messages \
         WHERE session_fk = ? AND role = 'user' AND content_text != '' \
         ORDER BY seq LIMIT ?",
    )?;
    let mut rows = stmt.query([session_fk, LOOK_AT])?;
    let mut title = Title::default();
    while let Some(row) = rows.next()? {
        if title.read(row.get_ref(1)?.as_str()?) {
            break;
        }
    }
    Ok(title.found())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_text_in_the_users_name_is_read_first() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (session_fk INTEGER, seq INTEGER, role TEXT, content_text TEXT);
             INSERT INTO messages VALUES (1, 900, 'user', 'and test it'), (1, 0, 'assistant', 'hi'),
               (1, 5, 'user', ''), (1, 6, 'user', 'fix it'), (2, 0, 'user', 'other');",
        )
        .unwrap();
        assert_eq!(session_title(&conn, 1).unwrap().as_deref(), Some("fix it"));
        assert_eq!(session_title(&conn, 3).unwrap(), None);
    }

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
