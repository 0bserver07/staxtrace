//! `datetime.now()` — the *naive local* clock, and the UTC one next to it.
//!
//! Wave 8 tranche 2 is the first port of a `datetime.now()` with **no `tz=`
//! argument**. Everything before it used `datetime.now(UTC)`
//! ([`stax_reports::scope::Instant::now_utc`],
//! [`stax_adapters::pytime::Clock`]), and Rust's standard library stops at
//! `SystemTime` — it has no local time at all. Two call sites need the
//! difference:
//!
//! * `backup create` names its directory `datetime.now().strftime("%Y%m%d-%H%M%S")`
//!   — **local**, so on a UTC+2 machine the port would have named every backup
//!   two hours in the past. That is a silent, permanent, user-visible artifact
//!   difference, which is why this module exists rather than a recorded
//!   divergence.
//! * `hooks install` / `guide install` name their backups
//!   `datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")` — **UTC**, and that one is
//!   free.
//!
//! The offset comes from [`stax_core::localtime`].

use stax_core::localtime::offset_seconds;

/// Seconds since the Unix epoch, as `time.time()` would report them.
#[must_use]
pub fn now_epoch_secs() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(delta) => i64::try_from(delta.as_secs()).unwrap_or(i64::MAX),
        Err(err) => -i64::try_from(err.duration().as_secs()).unwrap_or(i64::MAX),
    }
}

/// `datetime.now().strftime("%Y%m%d-%H%M%S")` — `backup create`'s directory name.
#[must_use]
pub fn local_stamp(utc_epoch_secs: i64) -> String {
    let offset = i64::from(offset_seconds(utc_epoch_secs));
    let (year, month, day, hour, minute, second) = civil(utc_epoch_secs + offset);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// `datetime.now(UTC).strftime("%Y%m%dT%H%M%SZ")` — the `.bak.<ts>` suffix
/// `hooks/_install._backup_path_for` and `agentsmd._backup_path_for` share.
#[must_use]
pub fn utc_backup_stamp(utc_epoch_secs: i64) -> String {
    let (year, month, day, hour, minute, second) = civil(utc_epoch_secs);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// `time.strftime("%Y-%m-%dT%H:%M:%S%z")` — the agent telephone's message stamp.
///
/// Local time with the numeric, colon-free UTC offset `%z` produces (`-0400`).
/// It goes on the wire in every `msg send` payload and is read back verbatim by
/// the peer's `msg inbox`, so it is transcribed rather than converted to
/// `isoformat()`'s `-04:00`.
///
/// `%z` on a *naive* `strftime` is `localtime()`'s offset — the same chain
/// [`offset_seconds`] walks — so a zone-less machine prints `+0000`,
/// matching `tzset()`'s fallback.
#[must_use]
pub fn local_iso_offset_stamp(utc_epoch_secs: i64) -> String {
    let offset = offset_seconds(utc_epoch_secs);
    let (year, month, day, hour, minute, second) = civil(utc_epoch_secs + i64::from(offset));
    let sign = if offset < 0 { '-' } else { '+' };
    let magnitude = offset.unsigned_abs();
    format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}\
         {sign}{:02}{:02}",
        magnitude / 3600,
        (magnitude % 3600) / 60
    )
}

/// Epoch seconds → `(year, month, day, hour, minute, second)`.
///
/// The date half is Howard Hinnant's `civil_from_days`, which is what CPython's
/// `datetime` ord-to-date conversion computes; the time half is plain
/// Euclidean division so a pre-epoch instant lands on the right day.
fn civil(epoch_secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = epoch_secs.div_euclid(86_400);
    let secs_of_day = epoch_secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "month/day/time components are bounded by construction"
    )]
    (
        year,
        month as u32,
        day as u32,
        (secs_of_day / 3600) as u32,
        ((secs_of_day % 3600) / 60) as u32,
        (secs_of_day % 60) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_utc_backup_stamp_is_the_shape_the_installers_write() {
        // 2026-07-31T18:04:05Z.
        assert_eq!(utc_backup_stamp(1_785_521_045), "20260731T180405Z");
    }

    #[test]
    fn the_local_stamp_has_the_backup_directory_shape() {
        let stamp = local_stamp(1_785_521_045);
        assert_eq!(stamp.len(), 15, "{stamp}");
        assert_eq!(&stamp[8..9], "-", "{stamp}");
        assert!(
            stamp
                .chars()
                .enumerate()
                .all(|(i, c)| i == 8 || c.is_ascii_digit())
        );
    }

    #[test]
    fn civil_matches_python_on_the_epoch_and_a_leap_day() {
        assert_eq!(civil(0), (1970, 1, 1, 0, 0, 0));
        // 2024-02-29T23:59:59Z — a leap day, last second.
        assert_eq!(civil(1_709_251_199), (2024, 2, 29, 23, 59, 59));
        // Pre-epoch: 1969-12-31T23:59:59Z.
        assert_eq!(civil(-1), (1969, 12, 31, 23, 59, 59));
    }

    #[test]
    fn the_epoch_second_is_monotonic_with_the_stamp() {
        let a = local_stamp(1_785_521_045);
        let b = local_stamp(1_785_866_646);
        assert!(a <= b, "{a} {b}");
    }
}
