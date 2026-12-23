//! Logs that an agent packs once nothing is added to them.
//!
//! Codex makes `rollout-….jsonl` into `rollout-….jsonl.zst` after some days. The
//! lines stay the same, so the store goes on knowing the log by the name and the
//! size it has unpacked, and one that was read isn't read again for being packed.

use std::fs::{File, Metadata};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, copy, sink};
use std::path::{Path, PathBuf};

use ruzstd::decoding::{FrameDecoder, StreamingDecoder};

use crate::base::mtime_seconds;
use crate::jsonl::{JsonlLines, MAX_UNREAD_JSONL_BYTES};

const PACKED: &str = ".zst";

/// The most a log's first line may hold.
const FIRST_LINE: u64 = 16 * 1024 * 1024;

/// The header of something packed whose text refers back no further than 128 KiB,
/// which is one block.
const NEAR: &[u8] = &[0x28, 0xb5, 0x2f, 0xfd, 0x00, 7 << 3];

/// The log `file` holds: its own name, or without the ending if it is packed.
/// `None` for any other file.
#[must_use]
pub fn log_in(file: &Path) -> Option<PathBuf> {
    let name = file.file_name()?.to_str()?;
    let name = name.strip_suffix(PACKED).unwrap_or(name);
    name.ends_with(".jsonl").then(|| file.with_file_name(name))
}

/// A log open for reading, packed or not.
struct Log {
    text: Text,
    /// How long it is, unpacked.
    size: u64,
    changed: f64,
}

enum Text {
    Plain(BufReader<File>),
    Packed(Box<Unpacking>),
}

type Unpacking = StreamingDecoder<BufReader<File>, FrameDecoder>;

impl Log {
    fn open(log: &Path) -> Option<Self> {
        if let Some((file, about)) = open_file(log) {
            return Some(Self {
                size: about.len(),
                changed: mtime_seconds(&about),
                text: Text::Plain(BufReader::new(file)),
            });
        }
        let mut name = log.file_name()?.to_owned();
        name.push(PACKED);
        let packed = log.with_file_name(name);
        let (file, about) = open_file(&packed)?;
        let text = unpack(file)?;
        let size = match text.decoder.content_size() {
            // It doesn't say.
            0 => copy(&mut unpack(File::open(packed).ok()?)?, &mut sink()).ok()?,
            size => size,
        };
        Some(Self {
            size,
            changed: mtime_seconds(&about),
            text: Text::Packed(Box::new(text)),
        })
    }

    /// The rest of it, from byte `at` on.
    fn from(self, at: u64) -> Option<Box<dyn BufRead>> {
        match self.text {
            Text::Plain(mut text) => {
                if at > 0 {
                    text.seek(SeekFrom::Start(at)).ok()?;
                }
                Some(Box::new(text))
            }
            Text::Packed(mut text) => {
                copy(&mut text.by_ref().take(at), &mut sink()).ok()?;
                Some(Box::new(BufReader::with_capacity(128 * 1024, text)))
            }
        }
    }

    fn first_line(self) -> Option<Vec<u8>> {
        let text: Box<dyn Read> = match self.text {
            Text::Plain(text) => Box::new(text),
            // Unpacking gives out nothing before it has as much as the text may
            // refer back to, mostly 2 MiB. The first blocks can't refer back so far.
            Text::Packed(text) => {
                Box::new(StreamingDecoder::new(NEAR.chain((*text).into_inner())).ok()?)
            }
        };
        let mut line = Vec::new();
        let mut text = BufReader::new(text.take(FIRST_LINE));
        text.read_until(b'\n', &mut line).ok()?;
        Some(line)
    }
}

/// A regular file and what the system says of it.
fn open_file(path: &Path) -> Option<(File, Metadata)> {
    // Asked before it is opened: a pipe would wait for its other end.
    let about = std::fs::metadata(path).ok().filter(Metadata::is_file)?;
    Some((File::open(path).ok()?, about))
}

fn unpack(packed: File) -> Option<Unpacking> {
    StreamingDecoder::new(BufReader::new(packed)).ok()
}

/// The first line of `log`, when it was last changed and how long it is.
#[must_use]
pub fn first_line(log: &Path) -> Option<(Vec<u8>, f64, u64)> {
    let open = Log::open(log)?;
    let (changed, size) = (open.changed, open.size);
    let line = open.first_line();
    // One that is longer than a few blocks takes them all.
    let line = line.or_else(|| Some(lines(log, 0).next()?.1))?;
    Some((line, changed, size))
}

/// The lines of `log` from byte `at` on. None if it can't be read, or if more is
/// left of it than [`MAX_UNREAD_JSONL_BYTES`].
#[must_use]
pub fn lines(log: &Path, at: u64) -> JsonlLines {
    let text = Log::open(log)
        .filter(|log| log.size.saturating_sub(at) <= MAX_UNREAD_JSONL_BYTES)
        .and_then(|log| log.from(at));
    JsonlLines::of(text, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `aa`, `bbbb` and `c`, a line each: packed with its size in the header, and
    /// as a stream without.
    const SIZED: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x0a, 0x51, 0x00, 0x00, b'a', b'a', b'\n', b'b', b'b', b'b',
        b'b', b'\n', b'c', b'\n',
    ];
    const STREAMED: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x58, 0x51, 0x00, 0x00, b'a', b'a', b'\n', b'b', b'b', b'b',
        b'b', b'\n', b'c', b'\n',
    ];

    fn folder(name: &str) -> PathBuf {
        let name = format!("stax-packed-{}-{name}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn all(log: &Path, at: u64) -> Vec<(i64, Vec<u8>)> {
        lines(log, at).collect()
    }

    #[test]
    fn a_packed_log_has_the_lines_the_name_and_the_size_it_had() {
        let folder = folder("same");
        let plain = folder.join("plain.jsonl");
        std::fs::write(&plain, "aa\nbbbb\nc\n").unwrap();
        for (name, packed) in [("sized", SIZED), ("streamed", STREAMED)] {
            let file = folder.join(format!("{name}.jsonl.zst"));
            std::fs::write(&file, packed).unwrap();
            let log = log_in(&file).unwrap();
            assert_eq!(log, folder.join(format!("{name}.jsonl")));
            let (first, _, size) = first_line(&log).unwrap();
            assert_eq!((&*first, size), (&b"aa\n"[..], 10), "{name}");
            for at in [0, 3, 5, 8, 10] {
                assert_eq!(all(&log, at), all(&plain, at), "{name} from {at}");
            }
        }
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_log_that_is_there_unpacked_is_read_as_it_is() {
        let folder = folder("both");
        std::fs::write(folder.join("a.jsonl"), "new\n").unwrap();
        std::fs::write(folder.join("a.jsonl.zst"), SIZED).unwrap();
        assert_eq!(all(&folder.join("a.jsonl"), 0), [(0, b"new\n".to_vec())]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_is_no_log_or_cannot_be_unpacked_has_no_lines() {
        assert_eq!(log_in(Path::new("/a/notes.txt")), None);
        assert_eq!(log_in(Path::new("/a/notes.zst")), None);
        let folder = folder("broken");
        std::fs::write(folder.join("cut.jsonl.zst"), &SIZED[..7]).unwrap();
        std::fs::write(folder.join("text.jsonl.zst"), "aa\n").unwrap();
        for name in ["cut", "text", "missing"] {
            assert_eq!(all(&folder.join(format!("{name}.jsonl")), 0), [], "{name}");
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
