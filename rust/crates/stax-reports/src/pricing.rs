//! The price table a request prices with.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rusqlite::Connection;
use stax_etl::pricing::costs::{PricingEngine, configured_aliases};

/// Where a package dir keeps its price table.
#[must_use]
pub fn manifest_path(package_dir: &Path) -> PathBuf {
    package_dir.join("data").join("models.toml")
}

/// The table in `package_dir`, or the compiled-in one if there is none, with the
/// aliases of the `config.json` next to the store.
///
/// # Errors
/// When the package dir has a table that cannot be used.
pub fn engine(conn: &Connection, package_dir: &Path) -> Result<PricingEngine> {
    // A store in memory has no folder.
    let app_dir = conn.path().map(Path::new).and_then(Path::parent);
    engine_in(Some(package_dir), app_dir)
}

/// [`engine`] for the command line, which knows both folders before it has a
/// store open.
///
/// # Errors
/// When the package dir has a table that cannot be used.
pub fn engine_in(package_dir: Option<&Path>, app_dir: Option<&Path>) -> Result<PricingEngine> {
    let table = package_dir.map(manifest_path).filter(|path| path.is_file());
    let engine = match table {
        Some(path) => PricingEngine::from_manifest_path(&path)
            .with_context(|| format!("loading {}", path.display()))?,
        None => PricingEngine::embedded(),
    };
    Ok(match app_dir {
        Some(app_dir) => engine.with_aliases(configured_aliases(app_dir)),
        None => engine,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repo_keeps_its_table_where_a_package_dir_does() {
        let package = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let path = manifest_path(&package);
        assert!(path.is_file(), "missing {}", path.display());
        let conn = Connection::open_in_memory().expect("in-memory");
        assert!(engine(&conn, &package).is_ok());
        assert!(engine(&conn, Path::new("/nonexistent")).is_ok());
        assert!(engine_in(None, None).is_ok());
    }
}
