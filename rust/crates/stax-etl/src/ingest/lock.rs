//! One process at a time reads the agents' logs into a store.
//!
//! Two watchers on one store would race on ingest and mart refresh. The fence is
//! an advisory lock on `<data dir>/server.lock`, held as long as its process
//! reads or watches and released by the system when that process ends, however
//! it does.
//!
//! The file says who holds it and what it is doing, for the dashboard and the
//! commands to show: `<pid>`, the time it began, and while there is something to
//! wait for a third line, `reading <files done> <files>` or `correcting`. Only
//! the lock itself says that somebody runs; what a process that is gone left in
//! the file is not looked at.
//!
//! On Windows nobody else can read a file that is locked, so there it says so in
//! `server.doing` next to it.

use std::fs::{File, OpenOptions, TryLockError};
#[cfg(not(windows))]
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::Path;
use std::time::Duration;

use stax_core::queries::pytime;

/// The name of the lock file in the data directory.
pub const FILE_NAME: &str = "server.lock";

/// What the process that holds the lock is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    /// Reading what was written while nothing watched.
    Reading {
        /// Logs looked at so far.
        done: usize,
        /// Logs there are.
        files: usize,
    },
    /// Putting right what an earlier version stored.
    Correcting,
    /// Waiting for a log to grow.
    Watching,
}

/// The process that keeps a store current.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reader {
    /// Its process id; `None` for the instant in which it writes the file.
    pub pid: Option<u32>,
    /// What it is doing.
    pub doing: Doing,
}

/// The held lock. Dropping it lets the next process read.
#[derive(Debug)]
pub struct LockHandle {
    file: File,
    since: String,
    #[cfg(windows)]
    doing: std::path::PathBuf,
}

/// The file that says what is going on.
fn told_in(lock: &Path) -> std::path::PathBuf {
    if cfg!(windows) {
        lock.with_extension("doing")
    } else {
        lock.to_path_buf()
    }
}

impl LockHandle {
    /// Say in the file what this process is doing.
    pub fn say(&mut self, doing: Doing) {
        let what = match doing {
            Doing::Reading { done, files } => format!("reading {done} {files}\n"),
            Doing::Correcting => "correcting\n".to_owned(),
            Doing::Watching => String::new(),
        };
        self.write(&format!("{}\n{}\n{what}", std::process::id(), self.since));
    }

    /// Over what is there and only then cut to length, so that whoever reads the
    /// file meanwhile finds something. Not being able to write is no reason to
    /// give up the lock.
    #[cfg(not(windows))]
    fn write(&mut self, text: &str) {
        let _ = self
            .file
            .seek(SeekFrom::Start(0))
            .and_then(|_| self.file.write_all(text.as_bytes()))
            .and_then(|()| self.file.set_len(text.len() as u64));
    }

    #[cfg(windows)]
    fn write(&mut self, text: &str) {
        let _ = std::fs::write(&self.doing, text);
    }
}

impl Drop for LockHandle {
    /// The file stays: removing it could take away the one the next process has
    /// just locked. Closing it is not enough while a program this process has just
    /// started, like `git`, still has a copy of it.
    fn drop(&mut self) {
        self.write("");
        let _ = self.file.unlock();
    }
}

/// Take the lock at `path`, or `None` while another process has it.
///
/// A file that cannot be made or locked counts as taken, with the reason on
/// stderr: rather nobody reads than two.
#[must_use]
pub fn acquire(path: &Path) -> Option<LockHandle> {
    let failed =
        |err: std::io::Error| eprintln!("  watcher: cannot lock {}: {err}", path.display());
    if let Some(dir) = path.parent()
        && let Err(err) = std::fs::create_dir_all(dir)
    {
        failed(err);
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(failed)
        .ok()?;
    // Whoever asks for the reader has the lock for an instant.
    for _ in 0..5 {
        match file.try_lock() {
            Ok(()) => {
                let since = pytime::isoformat_utc(pytime::now_micros());
                let mut lock = LockHandle {
                    file,
                    since,
                    #[cfg(windows)]
                    doing: told_in(path),
                };
                lock.say(Doing::Watching);
                return Some(lock);
            }
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            Err(TryLockError::Error(err)) => {
                failed(err);
                return None;
            }
        }
    }
    None
}

/// The process that reads new sessions into the store of this lock file, if any.
#[must_use]
pub fn reader(path: &Path) -> Option<Reader> {
    let file = File::open(path).ok()?;
    if !matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return None;
    }
    let text = std::fs::read_to_string(told_in(path)).unwrap_or_default();
    let line = |n| text.lines().nth(n).unwrap_or_default();
    let doing = match line(2).split(' ').collect::<Vec<_>>()[..] {
        ["correcting"] => Doing::Correcting,
        ["reading", done, files] => Doing::Reading {
            done: done.parse().unwrap_or(0),
            files: files.parse().unwrap_or(0),
        },
        _ => Doing::Watching,
    };
    Some(Reader {
        pid: line(0).parse().ok(),
        doing,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            Self(std::env::temp_dir().join(format!("stax-lock-{}-{name}", std::process::id())))
        }

        fn lock(&self) -> PathBuf {
            self.0.join(FILE_NAME)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn one_process_has_the_lock_at_a_time() {
        let dir = Dir::new("contend");
        // A lock belongs to the open file, so a second one in this process
        // stands in for a second process.
        let first = acquire(&dir.lock()).expect("nobody has it");
        assert!(acquire(&dir.lock()).is_none());
        drop(first);
        assert!(acquire(&dir.lock()).is_some());
    }

    #[test]
    fn the_reader_says_what_it_is_doing() {
        let dir = Dir::new("doing");
        let path = dir.lock();
        assert_eq!(reader(&path), None, "no file");
        let mut lock = acquire(&path).expect("nobody has it");
        let pid = Some(std::process::id());
        for doing in [
            Doing::Watching,
            Doing::Reading {
                done: 12,
                files: 9368,
            },
            Doing::Correcting,
            Doing::Watching,
        ] {
            lock.say(doing);
            assert_eq!(reader(&path), Some(Reader { pid, doing }));
        }
        drop(lock);
        assert_eq!(reader(&path), None);
    }

    #[test]
    fn what_a_killed_process_left_is_not_believed() {
        let dir = Dir::new("stale");
        std::fs::create_dir_all(&dir.0).unwrap();
        std::fs::write(dir.lock(), "").unwrap();
        let left = "4242\n2026-12-01T00:00:00+00:00\nreading 1 2\n";
        std::fs::write(told_in(&dir.lock()), left).unwrap();
        assert_eq!(reader(&dir.lock()), None);
        let _lock = acquire(&dir.lock()).expect("nobody has it");
        let pid = Some(std::process::id());
        let doing = Doing::Watching;
        assert_eq!(reader(&dir.lock()), Some(Reader { pid, doing }));
    }

    #[test]
    fn asking_does_not_get_in_the_way_of_taking() {
        let dir = Dir::new("ask");
        drop(acquire(&dir.lock()));
        let asked = File::open(dir.lock()).unwrap();
        asked.try_lock_shared().unwrap();
        std::thread::scope(|scope| {
            let taken = scope.spawn(|| acquire(&dir.lock()).is_some());
            std::thread::sleep(Duration::from_millis(15));
            drop(asked);
            assert!(taken.join().unwrap());
        });
    }
}
