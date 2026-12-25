//! Where the programs are that staxtrace calls: its own three, and others that may
//! be installed.

use std::path::{Path, PathBuf};

/// `name` on the `PATH`, as the file to start.
#[must_use]
pub fn find(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| in_folder(&dir, name))
}

/// One of staxtrace's own: the one next to the program that runs, else whichever
/// the `PATH` has.
#[must_use]
pub fn own(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| in_folder(exe.parent()?, name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The program `name` in `dir`.
#[cfg(unix)]
#[must_use]
pub fn in_folder(dir: &Path, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    let file = dir.join(name);
    std::fs::metadata(&file)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .then_some(file)
}

/// The program `name` in `dir`. It has an ending on Windows, and only `.exe` may be
/// left out when starting one: what npm installs is a `.cmd`.
#[cfg(not(unix))]
#[must_use]
pub fn in_folder(dir: &Path, name: &str) -> Option<PathBuf> {
    ["exe", "cmd", "bat"]
        .iter()
        .map(|ending| dir.join(format!("{name}.{ending}")))
        .find(|file| file.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_is_found_and_other_files_are_not() {
        let dir = std::env::temp_dir().join(format!("stax-programs-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        std::fs::write(dir.join("notes"), "").unwrap();
        let file = dir.join(if cfg!(windows) { "tool.cmd" } else { "tool" });
        std::fs::write(&file, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(in_folder(&dir, "tool"), None, "it can't be run yet");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(in_folder(&dir, "tool"), Some(file));
        for other in ["notes", "folder", "missing"] {
            assert_eq!(in_folder(&dir, other), None, "{other}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn its_own_programs_are_next_to_each_other() {
        assert_eq!(own("stax-not-there"), Path::new("stax-not-there"));
        let this = std::env::current_exe().unwrap();
        let name = this.file_stem().unwrap().to_str().unwrap();
        assert_eq!(own(name), this);
    }
}
