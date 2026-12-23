//! `docs/store.md` describes the store there is.

use std::collections::BTreeSet;

use rusqlite::Connection;

/// What stands between backticks.
fn names(text: &str) -> impl Iterator<Item = &str> {
    text.split('`').skip(1).step_by(2)
}

fn strings(conn: &Connection, sql: &str) -> BTreeSet<String> {
    let mut stmt = conn.prepare(sql).unwrap();
    let rows = stmt.query_map([], |row| row.get(0)).unwrap();
    rows.map(Result::unwrap).collect()
}

#[test]
fn the_page_about_the_store_has_its_tables_and_columns() {
    let page = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../docs/store.md");
    let page = std::fs::read_to_string(page).unwrap();
    let conn = Connection::open_in_memory().unwrap();
    stax_core::schema::apply(&conn).unwrap();

    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert!(page.contains(&format!("the version of the schema, {version} now")));

    for section in page.split("\n### `").skip(1) {
        let (table, text) = section.split_once('`').unwrap();
        let (text, _) = text.split_once("\n## ").unwrap_or((text, ""));
        let described: BTreeSet<String> = text
            .lines()
            .filter(|line| line.starts_with("| `"))
            .flat_map(|line| names(line.split(" |").next().unwrap()))
            .map(str::to_owned)
            .collect();
        let columns = strings(
            &conn,
            &format!("SELECT name FROM pragma_table_info('{table}')"),
        );
        assert_eq!(described, columns, "{table}");
    }

    let named: BTreeSet<&str> = names(&page).collect();
    let tables = strings(
        &conn,
        "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') \
            AND name NOT LIKE 'sqlite_%' AND name <> '_messages_id_seq'",
    );
    for table in tables {
        assert!(
            named.contains(table.as_str()),
            "docs/store.md has no {table}"
        );
    }
}
