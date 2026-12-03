//! OOXML W3CDTF date parsing and formatting without inventing precision (N2, HANDOFF Notes for M3).
//!
//! `TypedTime::parse_iso` requires at least seconds, whereas OOXML `docProps/core.xml` permits
//! date-only (`2020-01-01`) and minute-precision (`2026-12-01T20:14Z`, `2026-12-01T20:14+02:00`) W3CDTF
//! values alongside second and fractional-second forms (verified in `scripts/labs/office-lab.ps1` W9–W11).

use serde::{Deserialize, Serialize};

use crate::engines::timestamps::precision::TimestampProducer;
use crate::engines::timestamps::typed_time::{TypedTime, civil_to_unix_secs};
use crate::error::AppError;

/// Precision actually present in an OOXML W3CDTF string, preserved so MetaForge never invents seconds
/// or time zones that were not in the document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum W3cdtfPrecision {
    /// `YYYY-MM-DD` (no time-of-day, no time zone).
    DateOnly,
    /// `YYYY-MM-DDTHH:MMZ` or `YYYY-MM-DDTHH:MM±HH:MM` (or zone-less `YYYY-MM-DDTHH:MM`).
    Minute,
    /// `YYYY-MM-DDTHH:MM:SS...` (whole seconds).
    Second,
    /// `YYYY-MM-DDTHH:MM:SS.frac...` (sub-second digits present).
    Subsecond,
}

/// A parsed OOXML W3CDTF date that retains its original text and precision alongside a [`TypedTime`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OoxmlDate {
    /// Original string as read from `docProps/core.xml` (written back verbatim if untouched).
    pub raw: String,
    pub precision: W3cdtfPrecision,
    /// Structured timestamp for rule-engine comparisons. For [`W3cdtfPrecision::DateOnly`], this is
    /// `TypedTime::Local` at `00:00:00` so the rule engine treats it as a zone-less range rather than
    /// inventing midnight UTC.
    pub typed: TypedTime,
}

impl OoxmlDate {
    /// Parses a W3CDTF string (`YYYY-MM-DD`, minute-precision, second-precision, or sub-second).
    pub fn parse(text: &str) -> Result<Self, AppError> {
        let trimmed = text.trim();
        // Every W3CDTF form is plain ASCII. Rejecting anything else up front also keeps the
        // fixed-position slicing below on character boundaries (a non-ASCII byte at a field
        // position would otherwise panic when the `&str` is sliced).
        if !trimmed.is_ascii() {
            return Err(AppError::InvalidTimestamp);
        }
        let bytes = trimmed.as_bytes();
        if bytes.len() < 10 || bytes.len() > 64 {
            return Err(AppError::InvalidTimestamp);
        }

        // Case 1: Date-only `YYYY-MM-DD` (10 bytes).
        if bytes.len() == 10 {
            if bytes[4] != b'-' || bytes[7] != b'-' {
                return Err(AppError::InvalidTimestamp);
            }
            let year: i32 = parse_u_digits(&trimmed[0..4])?;
            let month: u8 = parse_u_digits(&trimmed[5..7])?;
            let day: u8 = parse_u_digits(&trimmed[8..10])?;
            // Validate Gregorian calendar day (rejects 2023-02-29, month 13, etc.).
            civil_to_unix_secs(year, month, day, 0, 0, 0).ok_or(AppError::InvalidTimestamp)?;
            return Ok(Self {
                raw: trimmed.to_owned(),
                precision: W3cdtfPrecision::DateOnly,
                typed: TypedTime::Local {
                    year,
                    month,
                    day,
                    hour: 0,
                    minute: 0,
                    second: 0,
                    nanos: 0,
                },
            });
        }

        // Case 2: Minute-precision without seconds: `YYYY-MM-DDTHH:MM` + (`""` | `Z` | `±HH:MM`).
        if bytes.len() >= 16
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && matches!(bytes[10], b'T' | b't')
            && bytes[13] == b':'
            && (bytes.len() == 16 || bytes[16] != b':')
        {
            let year: i32 = parse_u_digits(&trimmed[0..4])?;
            let month: u8 = parse_u_digits(&trimmed[5..7])?;
            let day: u8 = parse_u_digits(&trimmed[8..10])?;
            let hour: u8 = parse_u_digits(&trimmed[11..13])?;
            let minute: u8 = parse_u_digits(&trimmed[14..16])?;
            let rest = &trimmed[16..];
            // Validate calendar & parse via synthetic `:00` ONLY to validate zone/instant math,
            // while recording `W3cdtfPrecision::Minute` and keeping `raw` untouched.
            let synthetic = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:00{rest}");
            let typed = TypedTime::parse_iso(&synthetic)?;
            return Ok(Self {
                raw: trimmed.to_owned(),
                precision: W3cdtfPrecision::Minute,
                typed,
            });
        }

        // Case 3: Standard second or sub-second ISO-8601 / W3CDTF (`TypedTime::parse_iso`).
        let typed = TypedTime::parse_iso(trimmed)?;
        let has_fraction = trimmed[19..].starts_with('.');
        let precision = if has_fraction {
            W3cdtfPrecision::Subsecond
        } else {
            W3cdtfPrecision::Second
        };
        Ok(Self {
            raw: trimmed.to_owned(),
            precision,
            typed,
        })
    }

    /// Creates an [`OoxmlDate`] from a user-chosen [`TypedTime`] formatted for `producer`:
    /// - Word: truncates to the minute (`YYYY-MM-DDTHH:MM:00Z`, matching Microsoft 365 Word, N2).
    /// - Excel / PowerPoint / other: whole seconds UTC (`YYYY-MM-DDTHH:MM:SSZ`).
    pub fn from_typed_for_producer(
        time: TypedTime,
        producer: TimestampProducer,
    ) -> Result<Self, AppError> {
        let resolved = time.resolve_to_instant()?.instant;
        let truncated = match producer {
            TimestampProducer::Word => resolved.truncate_to_minute(),
            _ => resolved.truncate_to_second(),
        };
        let raw = truncated.to_iso_string();
        let precision = match producer {
            TimestampProducer::Word => W3cdtfPrecision::Minute,
            _ => W3cdtfPrecision::Second,
        };
        Ok(Self {
            raw,
            precision,
            typed: truncated,
        })
    }

    /// Creates a date-only [`OoxmlDate`] (`YYYY-MM-DD`) without inventing a time-of-day.
    pub fn from_date_only(year: i32, month: u8, day: u8) -> Result<Self, AppError> {
        Self::parse(&format!("{year:04}-{month:02}-{day:02}"))
    }
}

fn parse_u_digits<T: std::str::FromStr>(s: &str) -> Result<T, AppError> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::InvalidTimestamp);
    }
    s.parse::<T>().map_err(|_| AppError::InvalidTimestamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_date_only_without_inventing_utc_or_seconds() {
        let d = OoxmlDate::parse("2020-01-01").unwrap();
        assert_eq!(d.raw, "2020-01-01");
        assert_eq!(d.precision, W3cdtfPrecision::DateOnly);
        assert!(matches!(
            d.typed,
            TypedTime::Local {
                year: 2020,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
                second: 0,
                nanos: 0
            }
        ));
    }

    #[test]
    fn parses_minute_precision_with_z_and_offset_without_mutating_raw() {
        let d1 = OoxmlDate::parse("2026-12-01T20:14Z").unwrap();
        assert_eq!(d1.raw, "2026-12-01T20:14Z");
        assert_eq!(d1.precision, W3cdtfPrecision::Minute);
        assert!(matches!(d1.typed, TypedTime::Instant { .. }));

        let d2 = OoxmlDate::parse("2026-12-01T20:14+02:00").unwrap();
        assert_eq!(d2.raw, "2026-12-01T20:14+02:00");
        assert_eq!(d2.precision, W3cdtfPrecision::Minute);
        assert!(matches!(
            d2.typed,
            TypedTime::WithOffset {
                offset_minutes: 120,
                ..
            }
        ));
    }

    #[test]
    fn parses_full_second_and_subsecond_and_rejects_invalid_dates() {
        let s = OoxmlDate::parse("2020-01-01T10:00:00+02:00").unwrap();
        assert_eq!(s.precision, W3cdtfPrecision::Second);

        let sub = OoxmlDate::parse("2020-01-01T10:00:00.1234567Z").unwrap();
        assert_eq!(sub.precision, W3cdtfPrecision::Subsecond);

        for bad in [
            "not-a-date",
            "2023-02-29",
            "2020-13-01",
            "2020-01-01T25:00Z",
            // Non-ASCII characters in fixed positions must be rejected without panicking.
            "2020-01-01T10:0\u{e9}",
            "2020-01-01T1\u{e9}:00Z",
            "2020-01-\u{e9}1",
        ] {
            assert_eq!(
                OoxmlDate::parse(bad),
                Err(AppError::InvalidTimestamp),
                "{bad}"
            );
        }
    }

    #[test]
    fn formats_word_dates_truncated_to_minute_and_excel_to_second() {
        let t = TypedTime::parse_iso("2026-12-01T20:14:37.5000000Z").unwrap();
        let w = OoxmlDate::from_typed_for_producer(t, TimestampProducer::Word).unwrap();
        assert_eq!(w.raw, "2026-12-01T20:14:00Z");

        let x = OoxmlDate::from_typed_for_producer(t, TimestampProducer::Excel).unwrap();
        assert_eq!(x.raw, "2026-12-01T20:14:37Z");
    }
}
