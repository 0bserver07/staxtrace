//! `--project`, by any name a project may have.

use std::path::Path;

use rusqlite::Connection;
use stax_core::queries::paths;
use stax_reports::worktrees::is_worktree_slug;

/// The project that `name` means: as the store has it, as the reports show it,
/// the path of its folder, or of the folder with its logs. An empty name stays
/// empty: every project.
///
/// # Errors
/// What to tell the user if there is no such project.
pub(crate) fn find(
    conn: &Connection,
    name: &str,
    home: Option<&Path>,
    cwd: &Path,
) -> Result<String, String> {
    if name.is_empty() {
        return Ok(String::new());
    }
    let projects = slugs(conn).unwrap_or_default();
    let mut names = paths::names_of(name, home, cwd);
    let logs = Path::new(name).file_name();
    names.extend(logs.map(|name| name.to_string_lossy().into_owned()));
    if let Some(found) = names.into_iter().find(|name| projects.contains(name)) {
        return Ok(found);
    }

    let wanted = paths::flatten(name).to_lowercase();
    let wanted = wanted.trim_matches('-');
    let mut like: Vec<&str> = projects
        .iter()
        .filter(|slug| !wanted.is_empty() && is_worktree_slug(slug).is_none())
        .map(|slug| paths::short_name(slug, home))
        .filter(|shown| shown.to_lowercase().contains(wanted))
        .collect();
    like.sort_by_key(|shown| (shown.len(), *shown));
    like.truncate(3);
    Err(if like.is_empty() {
        format!("no project named '{name}'. `stax report --period all` lists them.")
    } else {
        format!(
            "no project named '{name}'. Did you mean {}?",
            like.join(" or ")
        )
    })
}

/// [`find`] for an option that may be left out, of a command run by a user.
///
/// # Errors
/// As [`find`].
pub(crate) fn given(conn: &Connection, name: Option<&str>) -> Result<Option<String>, String> {
    let cwd = std::env::current_dir().unwrap_or_default();
    name.map(|name| find(conn, name, paths::home_dir().as_deref(), &cwd))
        .transpose()
}

fn slugs(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    conn.prepare("SELECT DISTINCT slug FROM projects")?
        .query_map([], |row| row.get(0))?
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_is_found_by_every_name_it_has() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE projects (slug TEXT);
             INSERT INTO projects VALUES
               ('-Users-anna-code-shop'), ('-Users-anna-code-shop--claude-worktrees-tax'),
               ('-Users-anna-code-shop-docs'), ('-srv-api'), ('cursor');",
        )
        .unwrap();
        let find = |name: &str| {
            let home = Path::new("/Users/anna");
            find(&conn, name, Some(home), &home.join("code/shop"))
        };
        for name in [
            "-Users-anna-code-shop",
            "code-shop",
            "code/shop",
            "~/code/shop",
            "/Users/anna/code/shop",
            "/Users/anna/.claude/projects/-Users-anna-code-shop",
            ".",
        ] {
            assert_eq!(find(name).unwrap(), "-Users-anna-code-shop", "{name}");
        }
        assert_eq!(find("cursor").unwrap(), "cursor");
        assert_eq!(find("/srv/api").unwrap(), "-srv-api");
        assert_eq!(find("").unwrap(), "");
        assert_eq!(
            find("shop").unwrap_err(),
            "no project named 'shop'. Did you mean code-shop or code-shop-docs?"
        );
        assert_eq!(
            find("blog").unwrap_err(),
            "no project named 'blog'. `stax report --period all` lists them."
        );
    }
}
