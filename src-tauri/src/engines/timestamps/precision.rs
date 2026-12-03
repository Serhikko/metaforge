//! Per-producer timestamp precision table and coarser-precision comparison (N2, N10).
//!
//! Empirical testing (`scripts/labs/office-lab.ps1`) proved Word truncates `dcterms:created`/`modified`
//! to the minute (`:00Z`), whereas Excel and PowerPoint preserve seconds and NTFS preserves 100 ns.
//! Comparing any pair at the coarser precision avoids false alarms on genuine Office files.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::platform::VolumeFs;

/// Which format or file system produced a timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimestampProducer {
    Word,
    Excel,
    PowerPoint,
    Pdf,
    ZipArchive,
    Exif,
    QuickTime,
    Ntfs,
    ReFs,
    Fat32,
    ExFat,
    Unknown,
}

/// Resolution granularity of a timestamp producer (ordered finest -> coarsest).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimePrecision {
    /// 100 ns (NTFS, ReFS)
    Nanoseconds100,
    /// 10 ms (exFAT Created/Modified)
    Milliseconds10,
    /// 1 second (Excel, PowerPoint, PDF, EXIF, QuickTime)
    Second,
    /// 2 seconds (ZIP DOS timestamps, FAT32 Modified)
    TwoSeconds,
    /// 1 minute (Microsoft Word `docProps/core.xml` `dcterms` timestamps)
    Minute,
    /// 1 day (FAT32 Last-Access date)
    Day,
}

impl TimestampProducer {
    pub fn from_volume_fs(fs: &VolumeFs) -> Self {
        match fs {
            VolumeFs::Ntfs => Self::Ntfs,
            VolumeFs::ReFs => Self::ReFs,
            VolumeFs::Fat32 => Self::Fat32,
            VolumeFs::ExFat => Self::ExFat,
            VolumeFs::Other(_) | VolumeFs::Unknown => Self::Unknown,
        }
    }

    pub fn precision(self) -> TimePrecision {
        match self {
            Self::Ntfs | Self::ReFs => TimePrecision::Nanoseconds100,
            Self::ExFat => TimePrecision::Milliseconds10,
            Self::Excel | Self::PowerPoint | Self::Pdf | Self::Exif | Self::QuickTime => {
                TimePrecision::Second
            }
            Self::ZipArchive | Self::Fat32 => TimePrecision::TwoSeconds,
            Self::Word => TimePrecision::Minute,
            Self::Unknown => TimePrecision::Second,
        }
    }

    /// Plain-English precision description for the UI (N10).
    pub fn precision_label(self) -> &'static str {
        match self.precision() {
            TimePrecision::Nanoseconds100 => "100 nanoseconds",
            TimePrecision::Milliseconds10 => "10 milliseconds",
            TimePrecision::Second => "1 second",
            TimePrecision::TwoSeconds => "2 seconds",
            TimePrecision::Minute => "1 minute (truncated)",
            TimePrecision::Day => "1 day",
        }
    }
}

/// Returns the coarser of two precisions (the resolution at which a pair must be compared).
pub fn coarser(a: TimePrecision, b: TimePrecision) -> TimePrecision {
    if a >= b { a } else { b }
}

/// Truncates a UTC instant `(secs, nanos)` down to `precision` (matching how Word, ZIP and FAT truncate).
pub fn floor_to_precision(secs: i64, nanos: u32, precision: TimePrecision) -> (i64, u32) {
    match precision {
        TimePrecision::Nanoseconds100 => (secs, (nanos / 100) * 100),
        TimePrecision::Milliseconds10 => (secs, (nanos / 10_000_000) * 10_000_000),
        TimePrecision::Second => (secs, 0),
        TimePrecision::TwoSeconds => (floor_secs(secs, 2), 0),
        TimePrecision::Minute => (floor_secs(secs, 60), 0),
        TimePrecision::Day => (floor_secs(secs, 86_400), 0),
    }
}

/// Rounds `secs` down to a multiple of `step` without overflowing at the ends of the `i64` range.
pub(crate) fn floor_secs(secs: i64, step: i64) -> i64 {
    secs.saturating_sub(secs.rem_euclid(step))
}

/// Compares two UTC instants `(secs, nanos)` at `precision`.
pub fn compare_at_precision(a: (i64, u32), b: (i64, u32), precision: TimePrecision) -> Ordering {
    let fa = floor_to_precision(a.0, a.1, precision);
    let fb = floor_to_precision(b.0, b.1, precision);
    fa.cmp(&fb)
}

/// True when two UTC instants agree at the coarser precision of their producers.
pub fn equal_at_coarser_precision(
    a: (i64, u32),
    pa: TimestampProducer,
    b: (i64, u32),
    pb: TimestampProducer,
) -> bool {
    compare_at_precision(a, b, coarser(pa.precision(), pb.precision())) == Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_minute_truncation_matches_ntfs_save_in_same_minute() {
        // Empirical office-lab.ps1 A.4: Word wrote 20:14:00Z while NTFS wrote 20:14:15.1234567Z.
        let word = (1_796_156_040, 0); // 20:14:00Z
        let ntfs = (1_796_156_055, 123_456_700); // 20:14:15.1234567Z
        assert!(equal_at_coarser_precision(
            word,
            TimestampProducer::Word,
            ntfs,
            TimestampProducer::Ntfs
        ));

        // Excel preserves seconds, so 15 seconds apart is NOT equal for Excel vs NTFS.
        assert!(!equal_at_coarser_precision(
            word,
            TimestampProducer::Excel,
            ntfs,
            TimestampProducer::Ntfs
        ));
    }

    #[test]
    fn flooring_never_overflows_at_the_ends_of_the_range() {
        for precision in [
            TimePrecision::TwoSeconds,
            TimePrecision::Minute,
            TimePrecision::Day,
        ] {
            for secs in [i64::MIN, i64::MIN + 1, -1, 0, 1, i64::MAX - 1, i64::MAX] {
                let (floored, nanos) = floor_to_precision(secs, 999_999_999, precision);
                assert!(floored <= secs);
                assert_eq!(nanos, 0);
            }
        }
        assert_eq!(floor_to_precision(-1, 0, TimePrecision::Minute), (-60, 0));
        assert_eq!(floor_to_precision(119, 5, TimePrecision::Minute), (60, 0));
    }

    #[test]
    fn ntfs_compares_at_100ns_precision() {
        assert_eq!(
            compare_at_precision(
                (1000, 123_456_700),
                (1000, 123_456_799),
                TimePrecision::Nanoseconds100
            ),
            Ordering::Equal
        );
        assert_eq!(
            compare_at_precision(
                (1000, 123_456_700),
                (1000, 123_456_800),
                TimePrecision::Nanoseconds100
            ),
            Ordering::Less
        );
    }
}
