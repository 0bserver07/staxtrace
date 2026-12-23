//! A session's title, read from the store.

use rusqlite::Connection;
use stax_core::title::Title;

/// How many of a session's first user texts are looked at.
const LOOK_AT: i64 = 50;

/// The title of a stored session, see [`Title`].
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
}
