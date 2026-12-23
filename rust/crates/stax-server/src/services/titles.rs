//! What a session is about, for lists: the first thing its user typed.

use rusqlite::Connection;
use stax_core::queries::outcome::is_injected_user_text;

/// How many of a session's first user texts are looked at.
const LOOK_AT: i64 = 50;

/// The first text the user typed in a session.
///
/// Where there is none, the slash command or the message of another agent that
/// the session began with. The rest of what a harness says in the user's name
/// is no title.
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
    let mut began_with = None;
    while let Some(row) = rows.next()? {
        let text: String = row.get(1)?;
        let text = text.trim();
        if !is_injected_user_text(text) {
            let pasted = inside(text, "pasted_content").filter(|_| text.starts_with('<'));
            let title = pasted.unwrap_or(text);
            if !title.is_empty() {
                return Ok(Some(title.to_owned()));
            }
        } else if let Some(command) = inside(text, "command-name") {
            match inside(text, "command-args") {
                // Told to do something, unlike with `/clear` or `/model`.
                Some(told) if !told.is_empty() => return Ok(Some(format!("{command} {told}"))),
                _ => began_with = began_with.or_else(|| Some(command.to_owned())),
            }
        } else if let Some(told) = inside(text, "teammate-message") {
            began_with = began_with.or_else(|| Some(told.to_owned()));
        }
    }
    Ok(began_with)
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
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (session_fk INTEGER, seq INTEGER, role TEXT, content_text TEXT);
             INSERT INTO messages VALUES (1, 900, 'assistant', 'done'), (2, 0, 'user', 'other');",
        )
        .unwrap();
        for (seq, text) in texts.iter().enumerate() {
            let sql = "INSERT INTO messages VALUES (1, ?, 'user', ?)";
            conn.execute(sql, (i64::try_from(seq).unwrap(), text))
                .unwrap();
        }
        session_title(&conn, 1).unwrap()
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
