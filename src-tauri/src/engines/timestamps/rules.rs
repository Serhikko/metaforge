//! Plain-English timestamp explanation rule engine (ADR-002, N1–N4, N9, N10, E9, E10).
//!
//! Instead of flagging normal real-world files with noisy pairwise mismatch alarms, each finding has a
//! stable id, severity (`info`, `notable`, `anomaly`) and plain-English explanation.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use super::precision::{TimestampProducer, coarser, compare_at_precision};
use super::typed_time::TypedTime;
use crate::platform::VolumeFs;

/// Grace window before flagging a timestamp as "in the future" (accounts for mild clock skew).
const FUTURE_GRACE_SECS: i64 = 5 * 60;

/// Threshold (24 hours) for flagging an internal timestamp that is materially newer than the OS timestamp.
const MATERIAL_SKEW_SECS: i64 = 24 * 3600;

/// Semantic category of an internal metadata timestamp entry (E10).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimestampKind {
    Created,
    Modified,
    LastPrinted,
    Digitized,
    MetadataModified,
    Other,
}

/// One internal metadata timestamp entry (Layer 1 — supports multiple tags per file, E10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InternalTimestampEntry {
    pub group: String,
    pub tag: String,
    pub kind: TimestampKind,
    pub producer: TimestampProducer,
    pub value: TypedTime,
    pub writable: bool,
}

/// Layer 2 summary for OOXML ZIP archive entries (ADR-002, N1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveTimestampSummary {
    pub entry_count: usize,
    pub min: Option<TypedTime>,
    pub max: Option<TypedTime>,
    /// True when every entry matches Microsoft 365's `1980-01-01 00:00:00` convention.
    pub all_office_1980: bool,
}

/// Cloud-sync provider detected from the file's path (N10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSyncInfo {
    pub provider: String,
}

/// Layer 3 OS file-system timestamp report (N5, N10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OsTimestampReport {
    pub created: Option<TypedTime>,
    pub modified: TypedTime,
    /// Read-only in UI (N5).
    pub accessed: Option<TypedTime>,
    /// Read-only in UI; NTFS change time (N4, N5).
    pub changed: Option<TypedTime>,
    pub volume_fs: VolumeFs,
    pub precision_label: &'static str,
    pub cloud_sync: Option<CloudSyncInfo>,
    pub cloud_placeholder: bool,
}

/// Complete 3-layer timestamp report fed into the rule analyzer and UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimestampReport {
    pub internal: Vec<InternalTimestampEntry>,
    pub archive: Option<ArchiveTimestampSummary>,
    pub os: OsTimestampReport,
    pub findings: Vec<TimestampFinding>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    Info,
    Notable,
    Anomaly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimestampFinding {
    pub id: &'static str,
    pub severity: FindingSeverity,
    pub title: String,
    pub explanation: String,
}

/// Evaluates all timestamp explanation rules deterministically against `now_utc_secs` (N1–N4, N9, N10, E9).
pub fn analyze_timestamps(
    internal: &[InternalTimestampEntry],
    archive: Option<&ArchiveTimestampSummary>,
    os: &OsTimestampReport,
    now_utc_secs: i64,
) -> Vec<TimestampFinding> {
    let mut findings = Vec::new();
    let os_producer = TimestampProducer::from_volume_fs(&os.volume_fs);
    let os_prec = os_producer.precision();
    let os_created_utc = os.created.and_then(TypedTime::to_utc_instant);
    let os_modified_utc = os.modified.to_utc_instant();

    // Rule 1: OS Created > OS Modified is normal for copied/downloaded files (N3 -> Info, not an alarm).
    if let (Some(c), Some(m)) = (os_created_utc, os_modified_utc)
        && compare_at_precision(c, m, os_prec) == Ordering::Greater
    {
        findings.push(TimestampFinding {
            id: "os_created_after_modified",
            severity: FindingSeverity::Info,
            title: "File-system Created is later than Modified".to_owned(),
            explanation: "This is normal when a file was copied, downloaded, or moved onto this drive: Windows assigns a new Created date while preserving the Modified date.".to_owned(),
        });
    }

    // Rule 2: Internal Created > Internal Modified (Anomaly — inconsistent inside the file itself).
    let primary_internal_created = internal.iter().find(|e| e.kind == TimestampKind::Created);
    let primary_internal_modified = internal.iter().find(|e| e.kind == TimestampKind::Modified);

    if let (Some(ic), Some(im)) = (primary_internal_created, primary_internal_modified)
        && let (Some(ic_utc), Some(im_utc)) = (ic.value.to_utc_instant(), im.value.to_utc_instant())
    {
        let p = coarser(ic.producer.precision(), im.producer.precision());
        if compare_at_precision(ic_utc, im_utc, p) == Ordering::Greater {
            findings.push(TimestampFinding {
                id: "internal_created_after_modified",
                severity: FindingSeverity::Anomaly,
                title: "Internal Created date is later than Internal Modified".to_owned(),
                explanation: format!(
                    "{} ({}) is later than {} ({}). In an unedited document, Created is normally earlier than or equal to Modified.",
                    ic.tag, ic.value, im.tag, im.value
                ),
            });
        }
    }

    // Rule 3: Future timestamps (beyond 5-minute clock-skew grace).
    let future_limit = now_utc_secs.saturating_add(FUTURE_GRACE_SECS);
    let mut future_labels: Vec<String> = Vec::new();
    if let Some((secs, _)) = os_created_utc
        && secs > future_limit
    {
        future_labels.push("OS Created".to_owned());
    }
    if let Some((secs, _)) = os_modified_utc
        && secs > future_limit
    {
        future_labels.push("OS Modified".to_owned());
    }
    for entry in internal {
        // QuickTime timestamps are often written in local time with UTC tags (E9); avoid noisy false positives
        // only for cross-layer checks, still flag clearly future values (> 14h + grace) or normal UTC tags.
        let limit = if entry.producer == TimestampProducer::QuickTime {
            future_limit.saturating_add(14 * 3600)
        } else {
            future_limit
        };
        if let Some((secs, _)) = entry.value.to_utc_instant()
            && secs > limit
        {
            future_labels.push(format!("{}:{}", entry.group, entry.tag));
        }
    }
    if !future_labels.is_empty() {
        findings.push(TimestampFinding {
            id: "future_timestamp",
            severity: FindingSeverity::Anomaly,
            title: "Timestamp is in the future".to_owned(),
            explanation: format!(
                "One or more timestamps ({}) are ahead of the current system clock.",
                future_labels.join(", ")
            ),
        });
    }

    // Rule 4: Epoch sentinel dates (1601 FILETIME or 1980 DOS on OS/internal fields — NEVER on Office ZIP entries!).
    let mut sentinel_labels: Vec<String> = Vec::new();
    if let Some(c) = os.created
        && (c.is_1601_sentinel() || c.is_1980_sentinel())
    {
        sentinel_labels.push("OS Created".to_owned());
    }
    if os.modified.is_1601_sentinel() || os.modified.is_1980_sentinel() {
        sentinel_labels.push("OS Modified".to_owned());
    }
    for entry in internal {
        if entry.value.is_1601_sentinel() || entry.value.is_1980_sentinel() {
            sentinel_labels.push(format!("{}:{}", entry.group, entry.tag));
        }
    }
    if !sentinel_labels.is_empty() {
        findings.push(TimestampFinding {
            id: "sentinel_timestamp",
            severity: FindingSeverity::Notable,
            title: "Epoch sentinel date detected (1980 or 1601)".to_owned(),
            explanation: format!(
                "Contains a default epoch placeholder date in {}. This usually indicates an unset or reset field.",
                sentinel_labels.join(", ")
            ),
        });
    }

    // Rule 5: Archive (Layer 2) non-1980 timestamps in OOXML (N1 — 1980 is standard; non-1980 is a leak).
    if let Some(arch) = archive
        && arch.entry_count > 0
        && !arch.all_office_1980
    {
        findings.push(TimestampFinding {
            id: "archive_non_1980_timestamps",
            severity: FindingSeverity::Notable,
            title: "Archive entries carry processing timestamps".to_owned(),
            explanation: "Microsoft Office writes 1980-01-01 into every ZIP entry. Non-1980 dates inside this archive can reveal when another tool processed or re-zipped the file. You can normalise them to 1980-01-01.".to_owned(),
        });
    }

    // Rule 6: Internal Modified materially later (> 24h) than OS Modified (skip QuickTime per E9).
    if let (Some(im), Some(os_m)) = (primary_internal_modified, os_modified_utc)
        && im.producer != TimestampProducer::QuickTime
        && let Some(im_utc) = im.value.to_utc_instant()
        && im_utc.0.saturating_sub(os_m.0) > MATERIAL_SKEW_SECS
    {
        findings.push(TimestampFinding {
            id: "internal_modified_later_than_os",
            severity: FindingSeverity::Notable,
            title: "Internal Modified is more than a day later than file-system Modified".to_owned(),
            explanation: format!(
                "{} ({}) is more than 24 hours later than the file-system Modified time. This can happen after a clock mismatch or manual file-system timestamp edit.",
                im.tag, im.value
            ),
        });
    }

    // Rule 7: Internal Created materially later (> 24h) than OS Created (skip QuickTime per E9).
    if let (Some(ic), Some(os_c)) = (primary_internal_created, os_created_utc)
        && ic.producer != TimestampProducer::QuickTime
        && let Some(ic_utc) = ic.value.to_utc_instant()
        && ic_utc.0.saturating_sub(os_c.0) > MATERIAL_SKEW_SECS
    {
        findings.push(TimestampFinding {
            id: "internal_created_later_than_os",
            severity: FindingSeverity::Notable,
            title: "Internal Created is more than a day later than file-system Created".to_owned(),
            explanation: format!(
                "{} ({}) is more than 24 hours later than the file-system Created time.",
                ic.tag, ic.value
            ),
        });
    }

    // Rule 8: OS Created materially newer (> 24h) than Internal Created (Info — typical copy/migration!).
    if let (Some(ic), Some(os_c)) = (primary_internal_created, os_created_utc)
        && ic.producer != TimestampProducer::QuickTime
        && let Some(ic_utc) = ic.value.to_utc_instant()
        && os_c.0.saturating_sub(ic_utc.0) > MATERIAL_SKEW_SECS
    {
        findings.push(TimestampFinding {
            id: "os_created_newer_than_internal",
            severity: FindingSeverity::Info,
            title: "File-system Created is newer than the document's internal Created date".to_owned(),
            explanation: "Typical when a document was copied, downloaded, or migrated from an older copy. Note that file-system dates stay local and do not travel over email or web uploads.".to_owned(),
        });
    }

    // Rule 9: Cloud-synced folder warning (N10, F5).
    if let Some(cloud) = &os.cloud_sync {
        findings.push(TimestampFinding {
            id: "cloud_synced_folder",
            severity: FindingSeverity::Info,
            title: format!("Stored in a {} synced folder", cloud.provider),
            explanation: format!(
                "{} may keep earlier version history of this file in the cloud and update local file-system timestamps during sync.",
                cloud.provider
            ),
        });
    }

    // Rule 10: Cloud placeholder warning (T5).
    if os.cloud_placeholder {
        findings.push(TimestampFinding {
            id: "cloud_placeholder",
            severity: FindingSeverity::Notable,
            title: "Online-only cloud placeholder file".to_owned(),
            explanation: "This file's contents are not stored locally on disk yet. Reading or editing it will cause Windows to download the full file.".to_owned(),
        });
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_os(created: &str, modified: &str) -> OsTimestampReport {
        OsTimestampReport {
            created: Some(TypedTime::parse_iso(created).unwrap()),
            modified: TypedTime::parse_iso(modified).unwrap(),
            accessed: None,
            changed: None,
            volume_fs: VolumeFs::Ntfs,
            precision_label: "100 nanoseconds",
            cloud_sync: None,
            cloud_placeholder: false,
        }
    }

    fn internal_entry(
        kind: TimestampKind,
        producer: TimestampProducer,
        iso: &str,
    ) -> InternalTimestampEntry {
        InternalTimestampEntry {
            group: "OOXML".to_owned(),
            tag: match kind {
                TimestampKind::Created => "dcterms:created",
                TimestampKind::Modified => "dcterms:modified",
                _ => "other",
            }
            .to_owned(),
            kind,
            producer,
            value: TypedTime::parse_iso(iso).unwrap(),
            writable: true,
        }
    }

    #[test]
    fn genuine_word_document_produces_zero_findings() {
        // Empirical office-lab.ps1 A.4: Word truncates dcterms to the minute and writes 1980 ZIP times.
        let internal = vec![
            internal_entry(
                TimestampKind::Created,
                TimestampProducer::Word,
                "2026-12-01T20:14:00Z",
            ),
            internal_entry(
                TimestampKind::Modified,
                TimestampProducer::Word,
                "2026-12-01T20:14:00Z",
            ),
        ];
        let archive = ArchiveTimestampSummary {
            entry_count: 16,
            min: Some(TypedTime::parse_iso("1980-01-01T00:00:00").unwrap()),
            max: Some(TypedTime::parse_iso("1980-01-01T00:00:00").unwrap()),
            all_office_1980: true,
        };
        let os = base_os(
            "2026-12-01T20:14:15.1234567Z",
            "2026-12-01T20:14:15.1234567Z",
        );
        let now = TypedTime::parse_iso("2026-12-02T12:00:00Z")
            .unwrap()
            .to_utc_instant()
            .unwrap()
            .0;

        let findings = analyze_timestamps(&internal, Some(&archive), &os, now);
        assert!(
            findings.is_empty(),
            "genuine Word file should produce no findings, got {findings:?}"
        );
    }

    #[test]
    fn copied_file_explains_split_as_info_not_anomaly() {
        let internal = vec![
            internal_entry(
                TimestampKind::Created,
                TimestampProducer::Word,
                "2025-03-10T09:00:00Z",
            ),
            internal_entry(
                TimestampKind::Modified,
                TimestampProducer::Word,
                "2025-03-12T15:30:00Z",
            ),
        ];
        let os = base_os("2026-12-01T10:00:00Z", "2025-03-12T15:30:22Z");
        let now = TypedTime::parse_iso("2026-12-02T12:00:00Z")
            .unwrap()
            .to_utc_instant()
            .unwrap()
            .0;

        let findings = analyze_timestamps(&internal, None, &os, now);
        let ids: Vec<&str> = findings.iter().map(|f| f.id).collect();
        assert!(ids.contains(&"os_created_after_modified"));
        assert!(ids.contains(&"os_created_newer_than_internal"));
        assert!(findings.iter().all(|f| f.severity == FindingSeverity::Info));
    }

    #[test]
    fn detects_anomalies_sentinels_archive_leaks_and_quicktime_exemption() {
        let internal = vec![
            internal_entry(
                TimestampKind::Created,
                TimestampProducer::Excel,
                "2026-12-05T10:00:00Z", // future & after modified
            ),
            internal_entry(
                TimestampKind::Modified,
                TimestampProducer::Excel,
                "2026-12-01T10:00:00Z",
            ),
        ];
        let archive = ArchiveTimestampSummary {
            entry_count: 13,
            min: Some(TypedTime::parse_iso("1980-01-01T00:00:00").unwrap()),
            max: Some(TypedTime::parse_iso("2026-12-01T10:00:00").unwrap()),
            all_office_1980: false,
        };
        let os = base_os("1980-01-01T00:00:00Z", "2026-11-20T10:00:00Z");
        let now = TypedTime::parse_iso("2026-12-02T12:00:00Z")
            .unwrap()
            .to_utc_instant()
            .unwrap()
            .0;

        let findings = analyze_timestamps(&internal, Some(&archive), &os, now);
        let ids: Vec<&str> = findings.iter().map(|f| f.id).collect();
        assert!(ids.contains(&"internal_created_after_modified"));
        assert!(ids.contains(&"future_timestamp"));
        assert!(ids.contains(&"sentinel_timestamp"));
        assert!(ids.contains(&"archive_non_1980_timestamps"));
        assert!(ids.contains(&"internal_modified_later_than_os"));

        // QuickTime timestamps must stay out of naive cross-layer mismatch rules (E9).
        let qt = vec![internal_entry(
            TimestampKind::Modified,
            TimestampProducer::QuickTime,
            "2026-12-01T10:00:00Z",
        )];
        let qt_os = base_os("2026-11-01T10:00:00Z", "2026-11-01T10:00:00Z");
        let qt_findings = analyze_timestamps(&qt, None, &qt_os, now);
        assert!(
            !qt_findings
                .iter()
                .any(|f| f.id == "internal_modified_later_than_os")
        );
    }
}
