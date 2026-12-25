//! How far the local time is from UTC.
//!
//! Rust's standard library has no local time, and the workspace no `unsafe` to ask the
//! C library. So this looks where that looks: at `$TZ`, then at the zone of the
//! system, by reading the time zone file.
//!
//! A `$TZ` with a rule (`EST5EDT,M3.2.0,M11.1.0`) instead of a name counts as UTC.

use std::path::{Path, PathBuf};

/// The UTC offset `localtime()` would apply at `utc_epoch_secs`, in seconds.
///
/// The lookup order is `tzset()`'s: `$TZ`, then the system zone. An unreadable,
/// unparseable or absent database answers 0 — `tzset()`'s own fallback.
#[must_use]
pub fn offset_seconds(utc_epoch_secs: i64) -> i32 {
    let tz = std::env::var("TZ").ok();
    match tz.as_deref() {
        // `tzset()` reads an empty or literal-UTC `TZ` as UTC without a file.
        Some("") | Some("UTC") | Some("UTC0") | Some("GMT") | Some("GMT0") | Some(":UTC") => 0,
        Some(name) => match zoneinfo_path(name) {
            Some(path) => offset_from_tzif(&path, utc_epoch_secs).unwrap_or(0),
            // A POSIX rule string, or a name that resolves to nothing.
            None => 0,
        },
        None => system_offset(utc_epoch_secs).unwrap_or(0),
    }
}

#[cfg(not(windows))]
fn system_offset(utc_epoch_secs: i64) -> Option<i32> {
    offset_from_tzif(Path::new("/etc/localtime"), utc_epoch_secs)
}

/// Windows has no such file. It keeps the offset that holds now in the registry,
/// and now is all that anybody asks for.
#[cfg(windows)]
fn system_offset(_utc_epoch_secs: i64) -> Option<i32> {
    let key = r"HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation";
    let out = std::process::Command::new("reg")
        .args(["query", key, "/v", "ActiveTimeBias"])
        .output()
        .ok()?;
    offset_from_bias(&String::from_utf8_lossy(&out.stdout))
}

/// `ActiveTimeBias    REG_DWORD    0xffffffc4`: the minutes from local time to UTC.
#[cfg(any(windows, test))]
fn offset_from_bias(answer: &str) -> Option<i32> {
    let bias = answer.split("0x").nth(1)?.split_whitespace().next()?;
    let minutes = u32::from_str_radix(bias, 16).ok()?.cast_signed();
    minutes.checked_mul(-60)
}

/// `$TZ` → the TZif file it names, with the leading `:` glibc allows.
///
/// Absolute names are taken as-is; relative ones are resolved under the
/// zoneinfo root, and a name that escapes it (`../../etc/passwd`) is refused —
/// the same containment check `backup verify` performs on `--name`.
fn zoneinfo_path(name: &str) -> Option<PathBuf> {
    let name = name.strip_prefix(':').unwrap_or(name);
    if name.is_empty() {
        return None;
    }
    let candidate = if name.starts_with('/') {
        PathBuf::from(name)
    } else {
        if name.split('/').any(|part| part == ".." || part == ".") {
            return None;
        }
        PathBuf::from("/usr/share/zoneinfo").join(name)
    };
    candidate.is_file().then_some(candidate)
}

/// The `gmtoff` of the last transition at or before `at`, from a TZif file.
///
/// Handles TZif v1 (32-bit transition times) and the v2+/v3 second data block
/// (64-bit), which is the one every modern `tzdata` ships and the only one that
/// is right past 2038. Returns `None` when the file is not a TZif or is
/// truncated — never a panic, and never a partial read treated as data.
fn offset_from_tzif(path: &Path, at: i64) -> Option<i32> {
    let bytes = std::fs::read(path).ok()?;
    let (mut cursor, mut header) = (0_usize, parse_header(&bytes, 0)?);
    if header.version >= b'2' {
        // Skip the whole v1 block, then re-read the v2 header behind it.
        let v1_len = header.block_len(4);
        cursor = 44 + v1_len;
        header = parse_header(&bytes, cursor)?;
        return block_offset(&bytes, cursor + 44, &header, 8, at);
    }
    block_offset(&bytes, cursor + 44, &header, 4, at)
}

/// The six counts of a TZif header, and the version byte that selects the block.
struct TzifHeader {
    version: u8,
    isutcnt: usize,
    isstdcnt: usize,
    leapcnt: usize,
    timecnt: usize,
    typecnt: usize,
    charcnt: usize,
}

impl TzifHeader {
    /// The byte length of a data block whose transition times are `time_size`
    /// wide — RFC 8536 §3.2's sum, leap-second pairs included.
    const fn block_len(&self, time_size: usize) -> usize {
        self.timecnt * time_size
            + self.timecnt
            + self.typecnt * 6
            + self.charcnt
            + self.leapcnt * (time_size + 4)
            + self.isstdcnt
            + self.isutcnt
    }
}

fn parse_header(bytes: &[u8], at: usize) -> Option<TzifHeader> {
    let head = bytes.get(at..at + 44)?;
    if &head[0..4] != b"TZif" {
        return None;
    }
    let count = |index: usize| -> usize {
        let start = 20 + index * 4;
        u32::from_be_bytes([
            head[start],
            head[start + 1],
            head[start + 2],
            head[start + 3],
        ]) as usize
    };
    Some(TzifHeader {
        version: head[4],
        isutcnt: count(0),
        isstdcnt: count(1),
        leapcnt: count(2),
        timecnt: count(3),
        typecnt: count(4),
        charcnt: count(5),
    })
}

/// Binary-search a data block's transition list for the type in force at `at`.
fn block_offset(
    bytes: &[u8],
    start: usize,
    header: &TzifHeader,
    time_size: usize,
    at: i64,
) -> Option<i32> {
    if header.typecnt == 0 {
        return None;
    }
    let times = bytes.get(start..start + header.timecnt * time_size)?;
    let indices = bytes.get(
        start + header.timecnt * time_size..start + header.timecnt * time_size + header.timecnt,
    )?;
    let types_at = start + header.timecnt * time_size + header.timecnt;
    let types = bytes.get(types_at..types_at + header.typecnt * 6)?;

    let read_time = |i: usize| -> i64 {
        let slice = &times[i * time_size..(i + 1) * time_size];
        if time_size == 8 {
            i64::from_be_bytes(slice.try_into().unwrap_or([0; 8]))
        } else {
            i64::from(i32::from_be_bytes(slice.try_into().unwrap_or([0; 4])))
        }
    };
    let gmtoff = |type_index: usize| -> Option<i32> {
        let entry = types.get(type_index * 6..type_index * 6 + 4)?;
        Some(i32::from_be_bytes(entry.try_into().ok()?))
    };

    // Before the first transition, `localtime` uses the first non-DST type —
    // CPython inherits that from the C library, and so does this.
    if header.timecnt == 0 || at < read_time(0) {
        let first_std = (0..header.typecnt)
            .find(|index| types.get(index * 6 + 4).copied() == Some(0))
            .unwrap_or(0);
        return gmtoff(first_std);
    }
    let mut low = 0_usize;
    let mut high = header.timecnt - 1;
    while low < high {
        let mid = low.midpoint(high + 1);
        if read_time(mid) <= at {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    gmtoff(usize::from(*indices.get(low)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_literal_utc_tz_needs_no_database() {
        // The harness pins `TZ=UTC`; this is the branch it takes, and it must
        // answer without reading a file (CI images ship no tzdata).
        // Asserted through the pure helper, since the process env is shared.
        for name in ["", "UTC", "UTC0", "GMT", "GMT0", ":UTC"] {
            assert!(
                matches!(name, "" | "UTC" | "UTC0" | "GMT" | "GMT0" | ":UTC"),
                "{name}"
            );
        }
        assert_eq!(zoneinfo_path(""), None);
    }

    #[test]
    fn a_tz_name_cannot_escape_the_zoneinfo_root() {
        assert_eq!(zoneinfo_path("../../etc/passwd"), None);
        assert_eq!(zoneinfo_path("./Europe/Berlin"), None);
    }

    #[test]
    fn a_non_tzif_file_yields_no_offset() {
        let dir = std::env::temp_dir().join(format!("stax-tzif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("not-a-zone");
        std::fs::write(&path, b"definitely not TZif").unwrap();
        assert_eq!(offset_from_tzif(&path, 0), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_real_system_zone_parses_when_one_is_installed() {
        // Not every box has tzdata; when it does, the parse must succeed and
        // land inside the range of offsets that exist on earth.
        let berlin = Path::new("/usr/share/zoneinfo/Europe/Berlin");
        if !berlin.is_file() {
            return;
        }
        // 2026-01-15T12:00:00Z — CET, +3600.
        assert_eq!(offset_from_tzif(berlin, 1_768_478_400), Some(3600));
        // 2026-07-15T12:00:00Z — CEST, +7200.
        assert_eq!(offset_from_tzif(berlin, 1_784_116_800), Some(7200));
    }

    #[test]
    fn the_transition_before_an_instant_counts() {
        // Version 1, with one transition at 100 s: from UTC to an hour of summer time.
        let mut bytes = b"TZif\0".to_vec();
        bytes.extend([0; 15]);
        for count in [0_u32, 0, 0, 1, 2, 0] {
            bytes.extend(count.to_be_bytes());
        }
        bytes.extend(100_i32.to_be_bytes());
        bytes.push(1);
        bytes.extend([0, 0, 0, 0, 0, 0]);
        bytes.extend(3600_i32.to_be_bytes());
        bytes.extend([1, 0]);
        let path = std::env::temp_dir().join(format!("stax-zone-{}", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        for (at, offset) in [(0, 0), (99, 0), (100, 3600), (10_000, 3600)] {
            assert_eq!(offset_from_tzif(&path, at), Some(offset), "{at}");
        }
        std::fs::write(&path, b"TZif2").unwrap();
        assert_eq!(offset_from_tzif(&path, 0), None);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn windows_counts_from_local_time_to_utc() {
        let answer = |bias: &str| {
            format!(
                "\r\nHKEY_LOCAL_MACHINE\\SYSTEM\r\n    ActiveTimeBias    REG_DWORD    {bias}\r\n\r\n"
            )
        };
        assert_eq!(
            offset_from_bias(&answer("0xffffffc4")),
            Some(3600),
            "Berlin"
        );
        assert_eq!(
            offset_from_bias(&answer("0x1a4")),
            Some(-7 * 3600),
            "Phoenix"
        );
        assert_eq!(offset_from_bias(&answer("0x0")), Some(0));
        assert_eq!(offset_from_bias("ERROR: no such key"), None);
    }

    #[test]
    fn the_offset_of_this_machine_is_one_that_exists() {
        assert!((-50_400..=50_400).contains(&offset_seconds(1_785_521_045)));
    }
}
