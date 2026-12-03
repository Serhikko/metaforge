//! Lossless timestamp representation that crosses IPC as strings (N6, N11).
//!
//! JavaScript `number` cannot represent NTFS FILETIME ticks without precision loss, JS `Date` truncates to
//! milliseconds, and EXIF / ZIP timestamps often carry no timezone. `TypedTime` keeps all three forms distinct
//! and formats/parses them without external date crates.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::precision::floor_secs;
use crate::error::AppError;
use crate::platform::{self, CivilDateTime, LocalTimeResolution};

const SECONDS_PER_DAY: i64 = 86_400;

/// Longest text accepted: date, time, nine fraction digits and an offset fit in 35 bytes.
const MAX_ISO_LEN: usize = 64;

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
    /// The `kind` label this value carries across IPC.
    pub fn kind_name(self) -> &'static str {
        match self {
            Self::Instant { .. } => "instant",
            Self::Local { .. } => "local",
            Self::WithOffset { .. } => "withOffset",
        }
    }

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
    /// Returns `None` for zone-less `Local` values (use [`Self::resolve_to_instant`] with historical DST).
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

    /// Turns any form into a UTC `Instant`. A zone-less `Local` value is read as local time on this
    /// computer and resolved with the OS's historical DST rules for that date (N11).
    ///
    /// A local time that Windows' time-zone data maps to no instant (normally one a clock change
    /// skipped) is rejected with [`AppError::LocalTimeSkipped`]. One it maps to two instants (normally
    /// one a clock change repeated) is resolved to the instant Windows picks, with `ambiguous_local` set
    /// so the caller can tell the user instead of silently choosing.
    pub fn resolve_to_instant(self) -> Result<ResolvedInstant, AppError> {
        let Self::Local {
            year,
            month,
            day,
            hour,
            minute,
            second,
            nanos,
        } = self
        else {
            let (secs, nanos) = self.to_utc_instant().ok_or(AppError::InvalidTimestamp)?;
            return Ok(ResolvedInstant {
                instant: Self::Instant { secs, nanos },
                ambiguous_local: false,
            });
        };
        let local = CivilDateTime {
            year,
            month,
            day,
            hour,
            minute,
            second,
            nanos,
        };
        let (utc, ambiguous_local) = utc_from_resolution(platform::local_to_utc_historical(local))?;
        let secs = civil_to_unix_secs(
            utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second,
        )
        .ok_or(AppError::InvalidTimestamp)?;
        Ok(ResolvedInstant {
            instant: Self::Instant {
                secs,
                nanos: utc.nanos,
            },
            ambiguous_local,
        })
    }

    /// The civil date and time fields read as if they were UTC, in Unix seconds, ignoring any offset.
    /// For a zone-less `Local` value the real instant lies within 14 hours before to 12 hours after this.
    pub fn civil_as_utc_secs(self) -> Option<i64> {
        match self {
            Self::Instant { secs, .. } => Some(secs),
            Self::Local {
                year,
                month,
                day,
                hour,
                minute,
                second,
                ..
            }
            | Self::WithOffset {
                year,
                month,
                day,
                hour,
                minute,
                second,
                ..
            } => civil_to_unix_secs(year, month, day, hour, minute, second),
        }
    }

    /// True for a zone-less value, whose instant is only known to within about a day.
    pub fn is_zoneless(self) -> bool {
        matches!(self, Self::Local { .. })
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
                secs: floor_secs(secs, 60),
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
        // Minimum length: "YYYY-MM-DDTHH:MM:SS" = 19 bytes. Every valid form is plain ASCII, and checking
        // that first is what makes the fixed-position slicing below safe: in non-ASCII text a byte offset
        // can fall inside a character, and slicing there would panic on input that came from JavaScript.
        if !s.is_ascii() || !(19..=MAX_ISO_LEN).contains(&bytes.len()) {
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

    /// Recognises the "zero" dates that software writes when a field was never set or was reset:
    /// midnight on 1 January of 1601 (Windows), 1904 (QuickTime / classic Mac), 1970 (Unix) or 1980 (DOS, ZIP).
    ///
    /// A value with civil fields matches on those fields. A UTC instant matches the first three exactly.
    /// The 1980 date is different: DOS and FAT store local time, so "midnight, 1 January 1980" on a FAT
    /// volume reaches us as a UTC instant shifted by the time zone the file was read in. An instant
    /// therefore counts as the 1980 placeholder if it is that midnight in any time zone.
    pub fn epoch_sentinel(self) -> Option<EpochSentinel> {
        const ALL: [EpochSentinel; 4] = [
            EpochSentinel::Windows1601,
            EpochSentinel::Mac1904,
            EpochSentinel::Unix1970,
            EpochSentinel::Dos1980,
        ];
        match self {
            Self::Instant { secs, nanos } => {
                if nanos != 0 {
                    return None;
                }
                ALL.into_iter().find(|epoch| {
                    let distance = secs.saturating_sub(epoch.utc_secs());
                    if *epoch == EpochSentinel::Dos1980 {
                        // UTC offsets run from -12:00 to +14:00 in steps of 15 minutes.
                        (-14 * 3600..=12 * 3600).contains(&distance) && distance % 900 == 0
                    } else {
                        distance == 0
                    }
                })
            }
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
                let is_midnight_new_year =
                    (month, day, hour, minute, second, nanos) == (1, 1, 0, 0, 0, 0);
                let by_fields = ALL
                    .into_iter()
                    .find(|epoch| is_midnight_new_year && epoch.year() == year);
                // "1970-01-01T01:00:00+01:00" is the Unix epoch too.
                by_fields.or_else(|| {
                    let (secs, nanos) = self.to_utc_instant()?;
                    Self::Instant { secs, nanos }.epoch_sentinel()
                })
            }
        }
    }
}

/// A "zero" date that stands for "not set" rather than for a real moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpochSentinel {
    Windows1601,
    Mac1904,
    Unix1970,
    Dos1980,
}

impl EpochSentinel {
    pub fn year(self) -> i32 {
        match self {
            Self::Windows1601 => 1601,
            Self::Mac1904 => 1904,
            Self::Unix1970 => 1970,
            Self::Dos1980 => 1980,
        }
    }

    fn utc_secs(self) -> i64 {
        match self {
            Self::Windows1601 => -11_644_473_600,
            Self::Mac1904 => -2_082_844_800,
            Self::Unix1970 => 0,
            Self::Dos1980 => 315_532_800,
        }
    }
}

/// The outcome of [`TypedTime::resolve_to_instant`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedInstant {
    pub instant: TypedTime,
    /// The value was a local time that Windows' time-zone data maps to two instants (normally because
    /// the clocks were set back over it); `instant` is the one Windows picks.
    pub ambiguous_local: bool,
}

/// What a resolved local time means for the caller: the UTC value and whether a second one was possible.
fn utc_from_resolution(resolution: LocalTimeResolution) -> Result<(CivilDateTime, bool), AppError> {
    match resolution {
        LocalTimeResolution::Unique { utc, .. } => Ok((utc, false)),
        LocalTimeResolution::Ambiguous { utc, .. } => Ok((utc, true)),
        LocalTimeResolution::Nonexistent => Err(AppError::LocalTimeSkipped),
        LocalTimeResolution::Unavailable => Err(AppError::InvalidTimestamp),
    }
}

impl fmt::Display for TypedTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_iso_string())
    }
}

impl Serialize for TypedTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("TypedTime", 2)?;
        state.serialize_field("kind", self.kind_name())?;
        state.serialize_field("iso", &self.to_iso_string())?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for TypedTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            kind: String,
            iso: String,
        }
        let wire = Wire::deserialize(deserializer)?;
        let parsed = Self::parse_iso(&wire.iso).map_err(serde::de::Error::custom)?;
        // The two fields must tell the same story. A value labelled "local" whose text ends in "Z" (or the
        // reverse) means the sender and this code disagree about which moment is meant; guessing would
        // write a time up to a day off.
        if wire.kind != parsed.kind_name() {
            return Err(serde::de::Error::custom(AppError::InvalidTimestamp));
        }
        Ok(parsed)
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
    fn a_skipped_local_time_gets_its_own_error_and_a_repeated_one_is_flagged() {
        let utc = CivilDateTime {
            year: 2024,
            month: 10,
            day: 27,
            hour: 0,
            minute: 30,
            second: 0,
            nanos: 0,
        };
        assert_eq!(
            utc_from_resolution(LocalTimeResolution::Unique {
                utc,
                offset_minutes: 60
            }),
            Ok((utc, false))
        );
        assert_eq!(
            utc_from_resolution(LocalTimeResolution::Ambiguous {
                utc,
                offset_minutes: 60
            }),
            Ok((utc, true))
        );
        // "Invalid or out of range" would be untrue for a well-formed time the zone's rules skip.
        assert_eq!(
            utc_from_resolution(LocalTimeResolution::Nonexistent),
            Err(AppError::LocalTimeSkipped)
        );
        assert_eq!(
            utc_from_resolution(LocalTimeResolution::Unavailable),
            Err(AppError::InvalidTimestamp)
        );
        let message = AppError::LocalTimeSkipped.to_string();
        assert!(
            message.contains("Windows' time-zone data") && message.contains("usually"),
            "{message}"
        );
        assert_eq!(AppError::LocalTimeSkipped.code(), "local_time_skipped");
    }

    #[test]
    fn truncates_word_dates_to_minute() {
        let t = TypedTime::parse_iso("2026-12-01T20:14:15.1234567Z").unwrap();
        assert_eq!(
            t.truncate_to_minute().to_iso_string(),
            "2026-12-01T20:14:00Z"
        );
        // The ends of the range must not overflow.
        for secs in [i64::MIN, i64::MAX] {
            let _ = TypedTime::Instant { secs, nanos: 5 }.truncate_to_minute();
        }
    }

    /// Text from the frontend is untrusted: nothing in it may panic the parser (CONVENTIONS §3).
    #[test]
    fn non_ascii_and_oversized_text_is_rejected_without_panicking() {
        let e_acute = char::from_u32(0xE9).unwrap(); // 2 bytes in UTF-8
        let fullwidth_two = char::from_u32(0xFF12).unwrap(); // 3 bytes
        let emoji = char::from_u32(0x1F600).unwrap(); // 4 bytes
        let valid = "2024-07-15T14:30:05";
        let mut cases: Vec<String> = Vec::new();
        // Put each multi-byte character at every position of an otherwise valid value, both replacing
        // the character there and inserted before it, so a character straddles every fixed slice offset.
        for wide in [e_acute, fullwidth_two, emoji] {
            for at in 0..=valid.len() {
                let mut inserted = valid.to_owned();
                inserted.insert(at, wide);
                cases.push(inserted);
                if at < valid.len() {
                    let mut replaced = valid.to_owned();
                    replaced.replace_range(at..=at, &wide.to_string());
                    cases.push(replaced);
                }
            }
        }
        cases.push(format!("2024-07-15T14:30:05+0{e_acute}:00"));
        cases.push(format!("2024-07-15T14:30:05.{fullwidth_two}Z"));
        cases.push(format!("{valid}.{}Z", "1".repeat(100)));
        cases.push(" ".repeat(10_000));
        for case in &cases {
            assert_eq!(
                TypedTime::parse_iso(case),
                Err(AppError::InvalidTimestamp),
                "{case:?}"
            );
        }
    }

    /// A deterministic pseudo-random walk over byte strings near the valid forms: parsing must never
    /// panic, and whatever it accepts must print back to something it accepts as the same value.
    #[test]
    fn parsing_arbitrary_text_never_panics_and_accepted_values_round_trip() {
        let seeds = [
            "2024-07-15T14:30:05",
            "2024-07-15T14:30:05Z",
            "2024-02-29T23:59:59.1234567+05:30",
            "1601-01-01T00:00:00.000000001-12:00",
        ];
        let alphabet: Vec<char> = "0123456789-:.TtZz+ "
            .chars()
            .chain([
                char::from_u32(0xE9).unwrap(),
                char::from_u32(0x1F600).unwrap(),
            ])
            .collect();
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut accepted = 0u32;
        for round in 0..20_000 {
            let mut chars: Vec<char> = seeds[round % seeds.len()].chars().collect();
            for _ in 0..=(next() % 3) {
                let at = (next() as usize) % (chars.len() + 1);
                let pick = alphabet[(next() as usize) % alphabet.len()];
                match next() % 3 {
                    0 if at < chars.len() => chars[at] = pick,
                    1 if at < chars.len() => {
                        chars.remove(at);
                    }
                    _ => chars.insert(at, pick),
                }
            }
            let text: String = chars.into_iter().collect();
            if let Ok(value) = TypedTime::parse_iso(&text) {
                accepted += 1;
                assert_eq!(
                    TypedTime::parse_iso(&value.to_iso_string()),
                    Ok(value),
                    "{text:?}"
                );
            }
        }
        assert!(accepted > 100, "the walk should also produce valid values");
    }

    #[test]
    fn a_kind_that_contradicts_the_text_is_rejected() {
        let ok: TypedTime =
            serde_json::from_str(r#"{"kind":"local","iso":"2024-07-15T14:30:05"}"#).unwrap();
        assert!(ok.is_zoneless());
        for bad in [
            r#"{"kind":"local","iso":"2024-07-15T14:30:05Z"}"#,
            r#"{"kind":"instant","iso":"2024-07-15T14:30:05"}"#,
            r#"{"kind":"instant","iso":"2024-07-15T14:30:05+02:00"}"#,
            r#"{"kind":"withOffset","iso":"2024-07-15T14:30:05Z"}"#,
            r#"{"kind":"Instant","iso":"2024-07-15T14:30:05Z"}"#,
            r#"{"iso":"2024-07-15T14:30:05Z"}"#,
        ] {
            assert!(serde_json::from_str::<TypedTime>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn recognises_placeholder_dates_in_every_form() {
        let sentinel = |text: &str| TypedTime::parse_iso(text).unwrap().epoch_sentinel();
        assert_eq!(
            sentinel("1601-01-01T00:00:00Z"),
            Some(EpochSentinel::Windows1601)
        );
        assert_eq!(
            sentinel("1904-01-01T00:00:00Z"),
            Some(EpochSentinel::Mac1904)
        );
        assert_eq!(
            sentinel("1970-01-01T00:00:00Z"),
            Some(EpochSentinel::Unix1970)
        );
        assert_eq!(
            sentinel("1980-01-01T00:00:00Z"),
            Some(EpochSentinel::Dos1980)
        );
        assert_eq!(
            sentinel("1980-01-01T00:00:00"),
            Some(EpochSentinel::Dos1980)
        );
        assert_eq!(
            sentinel("1970-01-01T00:00:00"),
            Some(EpochSentinel::Unix1970)
        );
        assert_eq!(
            sentinel("1970-01-01T01:00:00+01:00"),
            Some(EpochSentinel::Unix1970)
        );
        // Midnight on 1 January 1980 as stored by FAT, read in zones behind and ahead of UTC.
        assert_eq!(
            sentinel("1980-01-01T05:00:00Z"),
            Some(EpochSentinel::Dos1980)
        );
        assert_eq!(
            sentinel("1979-12-31T22:00:00Z"),
            Some(EpochSentinel::Dos1980)
        );
        assert_eq!(
            sentinel("1979-12-31T18:30:00Z"),
            Some(EpochSentinel::Dos1980)
        );
        // Real moments near the placeholders are not placeholders.
        assert_eq!(sentinel("1980-01-01T05:00:01Z"), None);
        assert_eq!(sentinel("1980-01-01T05:07:00Z"), None);
        assert_eq!(sentinel("1980-01-02T00:00:00Z"), None);
        assert_eq!(sentinel("1970-01-01T05:00:00Z"), None);
        assert_eq!(sentinel("1980-01-01T00:00:00.5Z"), None);
        assert_eq!(sentinel("2024-01-01T00:00:00Z"), None);
    }

    #[test]
    fn instants_and_offsets_resolve_without_consulting_the_time_zone() {
        let instant = TypedTime::parse_iso("2024-07-15T14:30:05Z").unwrap();
        assert_eq!(
            instant.resolve_to_instant(),
            Ok(ResolvedInstant {
                instant,
                ambiguous_local: false
            })
        );
        let offset = TypedTime::parse_iso("2024-07-15T16:30:05+02:00").unwrap();
        assert_eq!(offset.resolve_to_instant().unwrap().instant, instant);
        assert_eq!(
            TypedTime::parse_iso("2024-07-15T14:30:05")
                .unwrap()
                .civil_as_utc_secs(),
            instant.to_utc_instant().map(|(secs, _)| secs)
        );
    }
}
