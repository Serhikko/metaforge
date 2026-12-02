//! Lossless timestamp representation that crosses IPC as strings (N6, N11).
//!
//! JavaScript `number` cannot represent NTFS FILETIME ticks without precision loss, JS `Date` truncates to
//! milliseconds, and EXIF / ZIP timestamps often carry no timezone. `TypedTime` keeps all three forms distinct
//! and formats/parses them without external date crates.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::AppError;
use crate::platform::{self, CivilDateTime};

const SECONDS_PER_DAY: i64 = 86_400;

/// Lossless, timezone-explicit timestamp model (N6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypedTime {
    /// Exact UTC instant (100 ns NTFS or full nanosecond resolution).
    Instant { secs: i64, nanos: u32 },
    /// Zone-less civil date/time (EXIF without `OffsetTime*`, ZIP DOS timestamp).
    Local {
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        nanos: u32,
    },
    /// Civil date/time with an explicit UTC offset in minutes (`-840..=+840`).
    WithOffset {
        year: i32,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        nanos: u32,
        offset_minutes: i16,
    },
}

/// Typed edit intent sent by the frontend so untouched timestamps are never round-tripped through JS (N6).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase")]
pub enum TimestampIntent {
    Leave,
    Set {
        value: TypedTime,
    },
    CopyFrom {
        source: TimestampSource,
    },
    /// Sets all OOXML ZIP entry timestamps to Office's `1980-01-01 00:00:00` standard (ADR-002, N1).
    NormaliseArchive1980,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimestampSource {
    OsCreated,
    OsModified,
    InternalCreated,
    InternalModified,
}

impl TypedTime {
    pub fn from_system_time(time: SystemTime) -> Self {
        let (secs, nanos) = match time.duration_since(UNIX_EPOCH) {
            Ok(after) => (
                i64::try_from(after.as_secs()).unwrap_or(i64::MAX),
                after.subsec_nanos(),
            ),
            Err(before) => {
                let d = before.duration();
                let mut s = -i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
                let mut n = d.subsec_nanos();
                if n > 0 {
                    s -= 1;
                    n = 1_000_000_000 - n;
                }
                (s, n)
            }
        };
        Self::Instant { secs, nanos }
    }

    pub fn to_system_time(self) -> Option<SystemTime> {
        let (secs, nanos) = self.to_utc_instant()?;
        if secs >= 0 {
            UNIX_EPOCH.checked_add(Duration::new(secs as u64, nanos))
        } else {
            let abs_secs = secs.unsigned_abs();
            UNIX_EPOCH
                .checked_sub(Duration::from_secs(abs_secs))?
                .checked_add(Duration::from_nanos(u64::from(nanos)))
        }
    }

    /// Returns `(unix_secs, nanos)` for variants that denote an unambiguous instant (`Instant` or `WithOffset`).
    /// Returns `None` for zone-less `Local` values (use [`Self::resolve_local_to_instant`] with historical DST).
    pub fn to_utc_instant(self) -> Option<(i64, u32)> {
        match self {
            Self::Instant { secs, nanos } => Some((secs, nanos)),
            Self::Local { .. } => None,
            Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
                offset_minutes,
            } => {
                let local_secs = civil_to_unix_secs(year, month, day, hour, minute, second)?;
                let utc_secs = local_secs.checked_sub(i64::from(offset_minutes) * 60)?;
                Some((utc_secs, nanos))
            }
        }
    }

    /// Resolves a `Local` timestamp into a UTC `Instant` using the OS's historical DST rules for that date (N11).
    pub fn resolve_local_to_instant(self) -> Option<Self> {
        match self {
            Self::Instant { .. } => Some(self),
            Self::WithOffset { .. } => {
                let (secs, nanos) = self.to_utc_instant()?;
                Some(Self::Instant { secs, nanos })
            }
            Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
            } => {
                let (utc, _offset) = platform::local_to_utc_historical(CivilDateTime {
                    year,
                    month,
                    day,
                    hour,
                    minute,
                    second,
                    nanos,
                })?;
                let secs = civil_to_unix_secs(
                    utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second,
                )?;
                Some(Self::Instant {
                    secs,
                    nanos: utc.nanos,
                })
            }
        }
    }

    /// Converts an unambiguous instant into a local `WithOffset` using historical OS DST rules (N11).
    pub fn to_local_historical(self) -> Option<Self> {
        let (secs, nanos) = self.to_utc_instant()?;
        let (year, month, day, hour, minute, second) = unix_secs_to_civil(secs);
        let (local, offset_minutes) = platform::utc_to_local_historical(CivilDateTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
            nanos,
        })?;
        Some(Self::WithOffset {
            year: local.year,
            month: local.month,
            day: local.day,
            hour: local.hour,
            minute: local.minute,
            second: local.second,
            nanos: local.nanos,
            offset_minutes,
        })
    }

    /// Truncates seconds and sub-second nanos to zero (used when writing Word `docProps/core.xml`, N2).
    pub fn truncate_to_minute(self) -> Self {
        match self {
            Self::Instant { secs, .. } => Self::Instant {
                secs: secs.div_euclid(60) * 60,
                nanos: 0,
            },
            Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                ..
            } => Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second: 0,
                nanos: 0,
            },
            Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                offset_minutes,
                ..
            } => Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                second: 0,
                nanos: 0,
                offset_minutes,
            },
        }
    }

    /// Truncates sub-second nanoseconds to zero (Excel, PowerPoint, PDF, EXIF second precision).
    pub fn truncate_to_second(self) -> Self {
        match self {
            Self::Instant { secs, .. } => Self::Instant { secs, nanos: 0 },
            Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second,
                ..
            } => Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos: 0,
            },
            Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                second,
                offset_minutes,
                ..
            } => Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos: 0,
                offset_minutes,
            },
        }
    }

    /// Formats as an exact ISO-8601 string (preserving full sub-second precision when present).
    pub fn to_iso_string(self) -> String {
        match self {
            Self::Instant { secs, nanos } => {
                let (y, m, d, h, min, s) = unix_secs_to_civil(secs);
                format!(
                    "{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}{}Z",
                    fmt_frac(nanos)
                )
            }
            Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
            } => format!(
                "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{}",
                fmt_frac(nanos)
            ),
            Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
                offset_minutes,
            } => {
                let sign = if offset_minutes >= 0 { '+' } else { '-' };
                let abs = offset_minutes.unsigned_abs();
                format!(
                    "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{}{sign}{:02}:{:02}",
                    fmt_frac(nanos),
                    abs / 60,
                    abs % 60
                )
            }
        }
    }

    /// Parses an ISO-8601 string (`...Z`, `...+HH:MM`, or zone-less `YYYY-MM-DDTHH:MM:SS[.frac]`).
    pub fn parse_iso(text: &str) -> Result<Self, AppError> {
        let s = text.trim();
        let bytes = s.as_bytes();
        // Minimum length: "YYYY-MM-DDTHH:MM:SS" = 19 bytes.
        if bytes.len() < 19 {
            return Err(AppError::InvalidTimestamp);
        }
        if bytes[4] != b'-'
            || bytes[7] != b'-'
            || !matches!(bytes[10], b'T' | b't' | b' ')
            || bytes[13] != b':'
            || bytes[16] != b':'
        {
            return Err(AppError::InvalidTimestamp);
        }
        let year: i32 = parse_ascii_int(&s[0..4])?;
        let month: u8 = parse_ascii_int(&s[5..7])?;
        let day: u8 = parse_ascii_int(&s[8..10])?;
        let hour: u8 = parse_ascii_int(&s[11..13])?;
        let minute: u8 = parse_ascii_int(&s[14..16])?;
        let second: u8 = parse_ascii_int(&s[17..19])?;

        validate_civil(year, month, day, hour, minute, second)?;

        let mut rest = &s[19..];
        let mut nanos: u32 = 0;
        if let Some(after_dot) = rest.strip_prefix('.') {
            let digits_end = after_dot
                .bytes()
                .position(|b| !b.is_ascii_digit())
                .unwrap_or(after_dot.len());
            if digits_end == 0 {
                return Err(AppError::InvalidTimestamp);
            }
            let frac_str = &after_dot[..digits_end];
            // Pad or truncate to 9 digits (nanoseconds).
            let mut scaled: u32 = 0;
            for (idx, b) in frac_str.bytes().take(9).enumerate() {
                let digit = u32::from(b - b'0');
                let factor = 10u32.pow(8 - idx as u32);
                scaled += digit * factor;
            }
            nanos = scaled;
            rest = &after_dot[digits_end..];
        }

        if rest.is_empty() {
            return Ok(Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
            });
        }
        if rest == "Z" || rest == "z" {
            let secs = civil_to_unix_secs(year, month, day, hour, minute, second)
                .ok_or(AppError::InvalidTimestamp)?;
            return Ok(Self::Instant { secs, nanos });
        }
        let (sign, off_str) = if let Some(r) = rest.strip_prefix('+') {
            (1i16, r)
        } else if let Some(r) = rest.strip_prefix('-') {
            (-1i16, r)
        } else {
            return Err(AppError::InvalidTimestamp);
        };
        if off_str.len() != 5 || off_str.as_bytes()[2] != b':' {
            return Err(AppError::InvalidTimestamp);
        }
        let off_h: i16 = parse_ascii_int(&off_str[0..2])?;
        let off_m: i16 = parse_ascii_int(&off_str[3..5])?;
        if off_m >= 60 || off_h > 14 || (off_h == 14 && off_m > 0) {
            return Err(AppError::InvalidTimestamp);
        }
        let offset_minutes = sign * (off_h * 60 + off_m);
        Ok(Self::WithOffset {
            year,
            month,
            day,
            hour,
            minute,
            second,
            nanos,
            offset_minutes,
        })
    }

    /// True if this timestamp represents the Microsoft Office / DOS `1980-01-01 00:00:00` sentinel.
    pub fn is_1980_sentinel(self) -> bool {
        match self {
            Self::Instant { secs, nanos } => secs == 315_532_800 && nanos == 0,
            Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
            }
            | Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
                ..
            } => {
                year == 1980
                    && month == 1
                    && day == 1
                    && hour == 0
                    && minute == 0
                    && second == 0
                    && nanos == 0
            }
        }
    }

    /// True if this timestamp represents the Windows FILETIME `1601-01-01 00:00:00` epoch sentinel.
    pub fn is_1601_sentinel(self) -> bool {
        match self {
            Self::Instant { secs, nanos } => secs == -11_644_473_600 && nanos == 0,
            Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
            }
            | Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                second,
                nanos,
                ..
            } => {
                year == 1601
                    && month == 1
                    && day == 1
                    && hour == 0
                    && minute == 0
                    && second == 0
                    && nanos == 0
            }
        }
    }
}

impl fmt::Display for TypedTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_iso_string())
    }
}

impl Serialize for TypedTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let kind = match self {
            Self::Instant { .. } => "instant",
            Self::Local { .. } => "local",
            Self::WithOffset { .. } => "withOffset",
        };
        let mut state = serializer.serialize_struct("TypedTime", 2)?;
        state.serialize_field("kind", kind)?;
        state.serialize_field("iso", &self.to_iso_string())?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for TypedTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            iso: String,
        }
        let wire = Wire::deserialize(deserializer)?;
        Self::parse_iso(&wire.iso).map_err(serde::de::Error::custom)
    }
}

fn fmt_frac(nanos: u32) -> String {
    if nanos == 0 {
        return String::new();
    }
    if nanos.is_multiple_of(100) {
        // NTFS 100 ns precision: 7 fractional digits.
        format!(".{:07}", nanos / 100)
    } else {
        format!(".{nanos:09}")
    }
}

fn parse_ascii_int<T: std::str::FromStr>(s: &str) -> Result<T, AppError> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::InvalidTimestamp);
    }
    s.parse::<T>().map_err(|_| AppError::InvalidTimestamp)
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn validate_civil(
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
) -> Result<(), AppError> {
    if !(1..=9999).contains(&year) || !(1..=12).contains(&month) {
        return Err(AppError::InvalidTimestamp);
    }
    let max_day = days_in_month(year, month);
    if day == 0 || day > max_day || hour >= 24 || minute >= 60 || second >= 60 {
        return Err(AppError::InvalidTimestamp);
    }
    Ok(())
}

/// Howard Hinnant's civil-to-days algorithm (proleptic Gregorian).
pub fn civil_to_unix_secs(
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
) -> Option<i64> {
    validate_civil(year, month, day, hour, minute, second).ok()?;
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days.checked_mul(SECONDS_PER_DAY)?
        .checked_add(i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second))
}

pub fn unix_secs_to_civil(secs: i64) -> (i32, u8, u8, u8, u8, u8) {
    let days = secs.div_euclid(SECONDS_PER_DAY);
    let sod = secs.rem_euclid(SECONDS_PER_DAY);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year as i32,
        month as u8,
        day as u8,
        (sod / 3600) as u8,
        ((sod % 3600) / 60) as u8,
        (sod % 60) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_100ns_instant_through_iso_and_json() {
        let orig = TypedTime::parse_iso("2010-05-06T07:08:09.1234567Z").unwrap();
        assert_eq!(orig.to_iso_string(), "2010-05-06T07:08:09.1234567Z");
        let sys = orig.to_system_time().unwrap();
        assert_eq!(TypedTime::from_system_time(sys), orig);

        let json = serde_json::to_string(&orig).unwrap();
        assert!(json.contains("\"kind\":\"instant\""));
        assert!(json.contains("2010-05-06T07:08:09.1234567Z"));
        let decoded: TypedTime = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, orig);
    }

    #[test]
    fn distinguishes_local_offset_and_instant_and_rejects_bad_dates() {
        let local = TypedTime::parse_iso("2024-07-15T14:30:05").unwrap();
        assert!(matches!(local, TypedTime::Local { .. }));
        assert_eq!(local.to_utc_instant(), None);

        let off = TypedTime::parse_iso("2024-07-15T15:30:05+01:00").unwrap();
        assert!(matches!(
            off,
            TypedTime::WithOffset {
                offset_minutes: 60,
                ..
            }
        ));
        let expected_utc = TypedTime::parse_iso("2024-07-15T14:30:05Z").unwrap();
        assert_eq!(off.to_utc_instant(), expected_utc.to_utc_instant());

        for bad in [
            "not-a-date",
            "2023-02-29T12:00:00Z", // not a leap year
            "2024-13-01T00:00:00Z",
            "2024-01-01T25:00:00Z",
            "2024-01-01T12:00:00+15:00",
            "2024-01-01T12:00:00.",
        ] {
            assert_eq!(
                TypedTime::parse_iso(bad),
                Err(AppError::InvalidTimestamp),
                "{bad}"
            );
        }
    }

    #[test]
    fn truncates_word_dates_to_minute() {
        let t = TypedTime::parse_iso("2026-12-01T20:14:15.1234567Z").unwrap();
        assert_eq!(
            t.truncate_to_minute().to_iso_string(),
            "2026-12-01T20:14:00Z"
        );
    }
}
