//! UTC timestamp formatting without a date library.
//!
//! Times cross IPC as strings (N6): JavaScript numbers and `Date` cannot hold NTFS's 100 ns precision.

use std::time::{SystemTime, UNIX_EPOCH};

const SECONDS_PER_DAY: i64 = 86_400;

/// Formats `time` as `YYYY-MM-DDTHH:MM:SS.fffffffZ` (UTC, 100 ns resolution, like NTFS).
pub fn format_utc(time: SystemTime) -> String {
    let (seconds, nanos) = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => (
            i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
            after.subsec_nanos(),
        ),
        Err(before) => {
            let before = before.duration();
            let mut seconds = -i64::try_from(before.as_secs()).unwrap_or(i64::MAX);
            let mut nanos = before.subsec_nanos();
            if nanos > 0 {
                seconds -= 1;
                nanos = 1_000_000_000 - nanos;
            }
            (seconds, nanos)
        }
    };
    let days = seconds.div_euclid(SECONDS_PER_DAY);
    let second_of_day = seconds.rem_euclid(SECONDS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:07}Z",
        second_of_day / 3600,
        (second_of_day % 3600) / 60,
        second_of_day % 60,
        nanos / 100
    )
}

/// Converts days since 1970-01-01 to a proleptic Gregorian (year, month, day).
/// Algorithm from Howard Hinnant, "chrono-Compatible Low-Level Date Algorithms".
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (
        year,
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(seconds: i64, nanos: u32) -> SystemTime {
        if seconds >= 0 {
            UNIX_EPOCH + Duration::new(seconds as u64, nanos)
        } else {
            UNIX_EPOCH - Duration::from_secs(seconds.unsigned_abs())
                + Duration::from_nanos(u64::from(nanos))
        }
    }

    #[test]
    fn formats_known_instants() {
        assert_eq!(format_utc(UNIX_EPOCH), "1970-01-01T00:00:00.0000000Z");
        assert_eq!(
            format_utc(at(978_307_200, 0)),
            "2001-01-01T00:00:00.0000000Z"
        );
        assert_eq!(
            format_utc(at(1_273_129_689, 123_456_700)),
            "2010-05-06T07:08:09.1234567Z"
        );
        assert_eq!(
            format_utc(at(1_709_164_800, 0)),
            "2024-02-29T00:00:00.0000000Z"
        );
        assert_eq!(
            format_utc(at(315_532_800, 0)),
            "1980-01-01T00:00:00.0000000Z"
        );
    }

    #[test]
    fn formats_instants_before_1970() {
        // 1601-01-01 is the FILETIME epoch.
        assert_eq!(
            format_utc(at(-11_644_473_600, 0)),
            "1601-01-01T00:00:00.0000000Z"
        );
        assert_eq!(
            format_utc(at(-1, 500_000_000)),
            "1969-12-31T23:59:59.5000000Z"
        );
    }
}
