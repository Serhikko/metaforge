//! Plain-English timestamp explanation rule engine (ADR-002, N1–N4, N9, N10, E9, E10).
//!
//! Instead of flagging normal real-world files with noisy pairwise mismatch alarms, each finding has a
//! stable id, severity (`info`, `notable`, `anomaly`) and plain-English explanation.
//!
//! Two kinds of value need care so that a finding is never a guess (ADR-013):
//! - A date without a time zone (most EXIF dates, ZIP entry dates) can be up to 14 hours earlier or 12
//!   hours later than it reads. Such a value is compared as that whole range, and a difference is reported
//!   as a fact only if it holds wherever in the range the real moment lies. Two such dates in one file
//!   that merely read the wrong way round are reported as worth a look, in words that say why.
//! - A placeholder "zero" date (1601, 1904, 1970, 1980) is not a moment at all. It is reported once as a
//!   placeholder and kept out of the earlier/later comparisons.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use super::precision::{TimePrecision, TimestampProducer, coarser, compare_at_precision};
use super::typed_time::TypedTime;
use crate::platform::VolumeFs;

/// Grace window before flagging a timestamp as "in the future" (accounts for mild clock skew).
const FUTURE_GRACE_SECS: i64 = 5 * 60;

/// Threshold (24 hours) for flagging an internal timestamp that is materially newer than the OS timestamp.
const MATERIAL_SKEW_SECS: i64 = 24 * 3600;

/// UTC offsets in use run from -12:00 to +14:00, which bounds how far a zone-less value can be off.
const MAX_OFFSET_EAST_SECS: i64 = 14 * 3600;
const MAX_OFFSET_WEST_SECS: i64 = 12 * 3600;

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

/// What a cloud-sync detection rests on. Each kind is an observation about the file or about where it
/// lies; none proves that the file is being synced now. The wording shown to the user follows the kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudEvidence {
    /// The file is inside the folder a sync program's own settings name as its sync folder. Those
    /// settings can outlive the syncing (signed out, paused, uninstalled).
    SyncRoot,
    /// The file carries an attribute that cloud sync programs put on the files they manage (pinned,
    /// unpinned, recall on access). It is an ordinary attribute: it can be set by hand and it stays on a
    /// file that is copied or moved elsewhere. A mark on the file, not proof of where it is synced.
    FileAttributes,
    /// The drive's own label names the provider (a virtual cloud drive). A label is free text.
    VolumeLabel,
    /// Only a folder name in the location looks like a provider's default folder name.
    FolderName,
}

/// Provider name used when a file carries a cloud-sync mark and nothing about its location names one.
pub const UNNAMED_CLOUD_PROVIDER: &str = "cloud storage";

/// A cloud-sync provider that appears to manage the file, and how that was established (N10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudSyncInfo {
    pub provider: String,
    pub evidence: CloudEvidence,
}

/// Layer 3 OS file-system timestamp report (N5, N10). A time the file system does not store is `None`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OsTimestampReport {
    pub created: Option<TypedTime>,
    pub modified: Option<TypedTime>,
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

/// The earliest and latest instant a value can denote: one point for a value with a zone, a range of
/// about a day for a zone-less one.
fn instant_range(value: TypedTime) -> Option<((i64, u32), (i64, u32))> {
    if let Some(instant) = value.to_utc_instant() {
        return Some((instant, instant));
    }
    let civil = value.civil_as_utc_secs()?;
    Some((
        (civil.saturating_sub(MAX_OFFSET_EAST_SECS), 0),
        (civil.saturating_add(MAX_OFFSET_WEST_SECS), 0),
    ))
}

/// True only if `a` is later than `b` at `precision` whatever time zones the two were written in. For two
/// zone-less values that takes a difference of more than 26 hours: nothing says they share a zone.
fn certainly_later(a: TypedTime, b: TypedTime, precision: TimePrecision) -> bool {
    match (instant_range(a), instant_range(b)) {
        (Some((a_earliest, _)), Some((_, b_latest))) => {
            compare_at_precision(a_earliest, b_latest, precision) == Ordering::Greater
        }
        _ => false,
    }
}

/// True if two zone-less values read with `a` later than `b` at `precision`. That is a fact about how they
/// are written, not about which moment came first: a camera and an editing program set to different
/// time zones write such a pair for a photo that was edited after it was taken.
fn reads_later(a: TypedTime, b: TypedTime, precision: TimePrecision) -> bool {
    if !(a.is_zoneless() && b.is_zoneless()) {
        return false;
    }
    match (a.civil_as_utc_secs(), b.civil_as_utc_secs()) {
        (Some(a), Some(b)) => compare_at_precision((a, 0), (b, 0), precision) == Ordering::Greater,
        _ => false,
    }
}

/// By how many seconds `a` is later than `b` in every case (zero or negative if it may not be later).
fn certain_lead_secs(a: TypedTime, b: TypedTime) -> i64 {
    match (instant_range(a), instant_range(b)) {
        (Some((a_earliest, _)), Some((_, b_latest))) => a_earliest.0.saturating_sub(b_latest.0),
        _ => 0,
    }
}

fn is_real_moment(value: &TypedTime) -> bool {
    value.epoch_sentinel().is_none()
}

/// The entry of `kind` to compare other layers against: one that is a real moment, preferring a value
/// that carries its time zone over one that does not (a file often holds both, e.g. XMP beside EXIF).
fn primary_entry(
    internal: &[InternalTimestampEntry],
    kind: TimestampKind,
) -> Option<&InternalTimestampEntry> {
    let candidates = || {
        internal
            .iter()
            .filter(move |entry| entry.kind == kind && is_real_moment(&entry.value))
    };
    candidates()
        .find(|entry| !entry.value.is_zoneless())
        .or_else(|| candidates().next())
}

fn entry_label(entry: &InternalTimestampEntry) -> String {
    format!("{}:{}", entry.group, entry.tag)
}

/// Evaluates all timestamp explanation rules deterministically against `now_utc_secs` (N1–N4, N9, N10, E9).
pub fn analyze_timestamps(
    internal: &[InternalTimestampEntry],
    archive: Option<&ArchiveTimestampSummary>,
    os: &OsTimestampReport,
    now_utc_secs: i64,
) -> Vec<TimestampFinding> {
    let mut findings = Vec::new();
    let os_prec = TimestampProducer::from_volume_fs(&os.volume_fs).precision();
    // Placeholder dates are reported by rule 4 and take no part in earlier/later comparisons.
    let os_created = os.created.filter(is_real_moment);
    let os_modified = os.modified.filter(is_real_moment);
    let internal_created = primary_entry(internal, TimestampKind::Created);
    let internal_modified = primary_entry(internal, TimestampKind::Modified);
    // Labels of zone-less values that a comparison against an exact moment had to treat as a range.
    let mut zoneless_compared: Vec<String> = Vec::new();
    let mut note_zoneless = |entry: &InternalTimestampEntry| {
        let label = entry_label(entry);
        if entry.value.is_zoneless() && !zoneless_compared.contains(&label) {
            zoneless_compared.push(label);
        }
    };

    // Rule 1: OS Created > OS Modified is normal for copied/downloaded files (N3 -> Info, not an alarm).
    if let (Some(created), Some(modified)) = (os_created, os_modified)
        && certainly_later(created, modified, os_prec)
    {
        findings.push(TimestampFinding {
            id: "os_created_after_modified",
            severity: FindingSeverity::Info,
            title: "File-system Created is later than Modified".to_owned(),
            explanation: "This is normal when a file was copied, downloaded, or moved onto this drive: Windows assigns a new Created date while preserving the Modified date.".to_owned(),
        });
    }

    // Rule 2: Internal Created > Internal Modified. An anomaly (inconsistent inside the file itself) when
    // it holds whatever time zones the two were written in. When neither records a zone and they only
    // read that way round, it is worth a look and no more.
    if let (Some(created), Some(modified)) = (internal_created, internal_modified) {
        note_zoneless(created);
        note_zoneless(modified);
        let precision = coarser(created.producer.precision(), modified.producer.precision());
        if certainly_later(created.value, modified.value, precision) {
            findings.push(TimestampFinding {
                id: "internal_created_after_modified",
                severity: FindingSeverity::Anomaly,
                title: "Internal Created date is later than Internal Modified".to_owned(),
                explanation: format!(
                    "{} ({}) is later than {} ({}). In an unedited document, Created is normally earlier than or equal to Modified.",
                    created.tag, created.value, modified.tag, modified.value
                ),
            });
        } else if reads_later(created.value, modified.value, precision) {
            findings.push(TimestampFinding {
                id: "internal_created_reads_after_modified",
                severity: FindingSeverity::Notable,
                title: "Internal Created date reads later than Internal Modified".to_owned(),
                explanation: format!(
                    "{} ({}) reads later than {} ({}). Neither records its time zone, so the file does not say which moment came first. If both were written in the same time zone, this is an inconsistency. A camera and an editing program set to different time zones can produce the same reading for a photo that was edited after it was taken.",
                    created.tag, created.value, modified.tag, modified.value
                ),
            });
        }
    }

    // Rule 3: Future timestamps (beyond 5-minute clock-skew grace).
    let future_limit = now_utc_secs.saturating_add(FUTURE_GRACE_SECS);
    let is_future = |value: TypedTime, limit: i64| {
        instant_range(value).is_some_and(|(earliest, _)| earliest.0 > limit)
    };
    let mut future_labels: Vec<String> = Vec::new();
    if os_created.is_some_and(|created| is_future(created, future_limit)) {
        future_labels.push("OS Created".to_owned());
    }
    if os_modified.is_some_and(|modified| is_future(modified, future_limit)) {
        future_labels.push("OS Modified".to_owned());
    }
    for entry in internal.iter().filter(|entry| is_real_moment(&entry.value)) {
        note_zoneless(entry);
        // QuickTime timestamps are often written in local time with UTC tags (E9); allow for that so only
        // values that are in the future in any reading are flagged.
        let limit = if entry.producer == TimestampProducer::QuickTime {
            future_limit.saturating_add(MAX_OFFSET_EAST_SECS)
        } else {
            future_limit
        };
        if is_future(entry.value, limit) {
            future_labels.push(entry_label(entry));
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

    // Rule 4: Placeholder "zero" dates on OS or internal fields (NEVER on Office ZIP entries, where
    // 1980-01-01 is what Office itself writes; those are rule 5's business).
    let mut sentinel_labels: Vec<String> = Vec::new();
    let mut note_sentinel = |label: String, value: Option<TypedTime>| {
        if let Some(epoch) = value.and_then(TypedTime::epoch_sentinel) {
            sentinel_labels.push(format!("{label} ({})", epoch.year()));
        }
    };
    note_sentinel("OS Created".to_owned(), os.created);
    note_sentinel("OS Modified".to_owned(), os.modified);
    for entry in internal {
        note_sentinel(entry_label(entry), Some(entry.value));
    }
    if !sentinel_labels.is_empty() {
        findings.push(TimestampFinding {
            id: "sentinel_timestamp",
            severity: FindingSeverity::Notable,
            title: "Placeholder date detected".to_owned(),
            explanation: format!(
                "These fields hold a default \"zero\" date rather than a real one: {}. This usually means the field was never set or was reset.",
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
            explanation: "Microsoft Office writes 1980-01-01 into every ZIP entry. Non-1980 dates inside this archive can reveal when another tool processed or re-zipped the file.".to_owned(),
        });
    }

    // Rule 6: Internal Modified materially later (> 24h) than OS Modified (skip QuickTime per E9).
    if let (Some(modified), Some(os_m)) = (internal_modified, os_modified)
        && modified.producer != TimestampProducer::QuickTime
        && certain_lead_secs(modified.value, os_m) > MATERIAL_SKEW_SECS
    {
        findings.push(TimestampFinding {
            id: "internal_modified_later_than_os",
            severity: FindingSeverity::Notable,
            title: "Internal Modified is more than a day later than file-system Modified".to_owned(),
            explanation: format!(
                "{} ({}) is more than 24 hours later than the file-system Modified time. This can happen after a clock mismatch or manual file-system timestamp edit.",
                modified.tag, modified.value
            ),
        });
    }

    // Rule 7: Internal Created materially later (> 24h) than OS Created (skip QuickTime per E9).
    if let (Some(created), Some(os_c)) = (internal_created, os_created)
        && created.producer != TimestampProducer::QuickTime
        && certain_lead_secs(created.value, os_c) > MATERIAL_SKEW_SECS
    {
        findings.push(TimestampFinding {
            id: "internal_created_later_than_os",
            severity: FindingSeverity::Notable,
            title: "Internal Created is more than a day later than file-system Created".to_owned(),
            explanation: format!(
                "{} ({}) is more than 24 hours later than the file-system Created time.",
                created.tag, created.value
            ),
        });
    }

    // Rule 8: OS Created materially newer (> 24h) than Internal Created (Info — typical copy/migration!).
    if let (Some(created), Some(os_c)) = (internal_created, os_created)
        && created.producer != TimestampProducer::QuickTime
        && certain_lead_secs(os_c, created.value) > MATERIAL_SKEW_SECS
    {
        findings.push(TimestampFinding {
            id: "os_created_newer_than_internal",
            severity: FindingSeverity::Info,
            title: "File-system Created is newer than the document's internal Created date".to_owned(),
            explanation: "Typical when a document was copied, downloaded, or migrated from an older copy. Note that file-system dates stay local and do not travel over email or web uploads.".to_owned(),
        });
    }

    // Rule 9: Cloud syncing (N10, F5). Every kind of evidence is something observed about the file or
    // where it lies. None of them proves that the file is being synced now, and the wording says so.
    if let Some(cloud) = &os.cloud_sync {
        let provider = &cloud.provider;
        let consequence = format!(
            "{provider} may keep earlier versions of this file in the cloud and may change its file-system dates while syncing."
        );
        let (title, explanation) = match cloud.evidence {
            CloudEvidence::SyncRoot => (
                format!("In the folder {provider} is set up to sync"),
                format!(
                    "This file is inside the folder that {provider}'s settings on this computer name as its sync folder. If it is still being synced, {consequence}"
                ),
            ),
            CloudEvidence::FileAttributes => {
                // Here the provider's name, if there is one, is only what a drive label or a folder
                // name suggests.
                let suggested = if provider.as_str() == UNNAMED_CLOUD_PROVIDER {
                    String::new()
                } else {
                    format!(" The file's location suggests {provider}.")
                };
                (
                    "Carries a cloud-sync mark".to_owned(),
                    format!(
                        "Windows shows a mark on this file that cloud sync programs put on the files they manage. The mark can stay on a file that is copied or moved out of a synced folder, so it does not prove the file is synced where it is now.{suggested} If it is being synced, the sync program may keep earlier versions of this file in the cloud and may change its file-system dates while syncing."
                    ),
                )
            }
            CloudEvidence::VolumeLabel => (
                format!("On a drive labelled {provider}"),
                format!(
                    "The drive this file is on is labelled {provider}. If it is {provider}'s cloud drive, {consequence}"
                ),
            ),
            CloudEvidence::FolderName => (
                format!("May be in a folder synced by {provider}"),
                format!(
                    "A folder in this file's location has the name {provider} gives its sync folder. If it is synced, {consequence}"
                ),
            ),
        };
        findings.push(TimestampFinding {
            id: "cloud_synced_folder",
            severity: FindingSeverity::Info,
            title,
            explanation,
        });
    }

    // Rule 10: marked as online-only (T5). This is what Windows reports about the file, and what makes
    // MetaForge ask before opening it; whether a download would really follow is not known in advance.
    if os.cloud_placeholder {
        findings.push(TimestampFinding {
            id: "cloud_placeholder",
            severity: FindingSeverity::Notable,
            title: "Marked as online-only".to_owned(),
            explanation: "Windows marks this file's contents as not stored on this computer. Reading or editing it may make Windows fetch the full file from cloud or remote storage first.".to_owned(),
        });
    }

    // Rule 11: say so when dates without a time zone limited what the rules above could conclude.
    if !zoneless_compared.is_empty() {
        findings.push(TimestampFinding {
            id: "internal_time_zone_unknown",
            severity: FindingSeverity::Info,
            title: "Some dates inside the file have no time zone".to_owned(),
            explanation: format!(
                "No time zone is recorded for: {}. Such a value can be up to 14 hours earlier or 12 hours later than it reads, so a difference from another date is reported as certain only when it holds in every time zone.",
                zoneless_compared.join(", ")
            ),
        });
    }

    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(iso: &str) -> TypedTime {
        TypedTime::parse_iso(iso).unwrap()
    }

    fn now() -> i64 {
        time("2026-12-02T12:00:00Z").to_utc_instant().unwrap().0
    }

    fn base_os(created: &str, modified: &str) -> OsTimestampReport {
        OsTimestampReport {
            created: Some(time(created)),
            modified: Some(time(modified)),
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
            value: time(iso),
            writable: true,
        }
    }

    fn exif(kind: TimestampKind, tag: &str, iso: &str) -> InternalTimestampEntry {
        InternalTimestampEntry {
            group: "EXIF".to_owned(),
            tag: tag.to_owned(),
            kind,
            producer: TimestampProducer::Exif,
            value: time(iso),
            writable: true,
        }
    }

    fn ids(findings: &[TimestampFinding]) -> Vec<&'static str> {
        findings.iter().map(|finding| finding.id).collect()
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
            min: Some(time("1980-01-01T00:00:00")),
            max: Some(time("1980-01-01T00:00:00")),
            all_office_1980: true,
        };
        let os = base_os(
            "2026-12-01T20:14:15.1234567Z",
            "2026-12-01T20:14:15.1234567Z",
        );
        let findings = analyze_timestamps(&internal, Some(&archive), &os, now());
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
        let findings = analyze_timestamps(&internal, None, &os, now());
        assert_eq!(
            ids(&findings),
            [
                "os_created_after_modified",
                "os_created_newer_than_internal"
            ]
        );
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
            min: Some(time("1980-01-01T00:00:00")),
            max: Some(time("2026-12-01T10:00:00")),
            all_office_1980: false,
        };
        let os = base_os("1980-01-01T00:00:00Z", "2026-11-20T10:00:00Z");
        let findings = analyze_timestamps(&internal, Some(&archive), &os, now());
        assert_eq!(
            ids(&findings),
            [
                "internal_created_after_modified",
                "future_timestamp",
                "sentinel_timestamp",
                "archive_non_1980_timestamps",
                "internal_modified_later_than_os",
            ]
        );
        // The finding is shown for files MetaForge only inspects too, so it offers no change; the
        // Timestamps tab says which actions store the dates as Office does, for files it can change.
        let archive_finding = findings
            .iter()
            .find(|f| f.id == "archive_non_1980_timestamps")
            .unwrap();
        assert!(!archive_finding.explanation.contains("normalise"));

        // QuickTime timestamps must stay out of naive cross-layer mismatch rules (E9).
        let qt = vec![internal_entry(
            TimestampKind::Modified,
            TimestampProducer::QuickTime,
            "2026-12-01T10:00:00Z",
        )];
        let qt_os = base_os("2026-11-01T10:00:00Z", "2026-11-01T10:00:00Z");
        assert!(analyze_timestamps(&qt, None, &qt_os, now()).is_empty());
    }

    #[test]
    fn a_zone_less_date_is_compared_as_a_range_never_as_if_it_were_utc() {
        let os = base_os("2026-11-30T10:00:00Z", "2026-11-30T10:00:00Z");

        // Reads 20 hours after the file-system date. In a zone 14 hours ahead of UTC that is 6 hours, so
        // "more than a day later" cannot be claimed; the old code skipped the comparison entirely.
        let near = vec![exif(
            TimestampKind::Created,
            "DateTimeOriginal",
            "2026-12-01T06:00:00",
        )];
        assert_eq!(
            ids(&analyze_timestamps(&near, None, &os, now())),
            ["internal_time_zone_unknown"]
        );

        // Reads 27 hours later: in a zone 14 hours ahead that is still only 13 hours. Not certain either.
        let closer = vec![exif(
            TimestampKind::Created,
            "DateTimeOriginal",
            "2026-12-01T13:00:00",
        )];
        assert_eq!(
            ids(&analyze_timestamps(&closer, None, &os, now())),
            ["internal_time_zone_unknown"]
        );

        // Reads 39 hours later: more than a day later in every time zone.
        let far = vec![exif(
            TimestampKind::Created,
            "DateTimeOriginal",
            "2026-12-02T01:00:00",
        )];
        let findings = analyze_timestamps(&far, None, &os, now());
        assert_eq!(
            ids(&findings),
            [
                "internal_created_later_than_os",
                "internal_time_zone_unknown"
            ]
        );
        assert!(
            findings[1]
                .explanation
                .starts_with("No time zone is recorded for: EXIF:DateTimeOriginal. Such a value")
        );

        // The other direction: a photo taken long before the file was copied here.
        let old = vec![exif(
            TimestampKind::Created,
            "DateTimeOriginal",
            "2020-05-01T09:00:00",
        )];
        assert_eq!(
            ids(&analyze_timestamps(&old, None, &os, now())),
            [
                "os_created_newer_than_internal",
                "internal_time_zone_unknown"
            ]
        );
    }

    #[test]
    fn zone_less_dates_are_future_only_if_future_in_every_zone() {
        let os = base_os("2026-12-01T10:00:00Z", "2026-12-01T10:00:00Z");
        // "Now" is 2026-12-02 12:00 UTC. A camera clock reading 22:00 that day is 10 hours ahead as
        // written, but it is the present or the past for anyone 10 or more hours ahead of UTC.
        let plausible = vec![exif(
            TimestampKind::Digitized,
            "CreateDate",
            "2026-12-02T22:00:00",
        )];
        assert_eq!(
            ids(&analyze_timestamps(&plausible, None, &os, now())),
            ["internal_time_zone_unknown"]
        );
        let impossible = vec![exif(
            TimestampKind::Digitized,
            "CreateDate",
            "2026-12-03T03:00:00",
        )];
        assert_eq!(
            ids(&analyze_timestamps(&impossible, None, &os, now())),
            ["future_timestamp", "internal_time_zone_unknown"]
        );
    }

    #[test]
    fn two_zone_less_dates_that_read_the_wrong_way_round_are_an_anomaly_only_when_certain() {
        let os = base_os("2026-06-02T12:00:00Z", "2026-06-02T12:00:00Z");
        let findings_for = |created: &str, modified: &str| {
            let pair = vec![
                exif(TimestampKind::Created, "DateTimeOriginal", created),
                exif(TimestampKind::Modified, "ModifyDate", modified),
            ];
            analyze_timestamps(&pair, None, &os, now())
        };

        // Taken at 20:00 in Tokyo and edited three hours later on a laptop still set to London time: the
        // edit reads five hours before the photo. Nothing is wrong with this file.
        let travelled = findings_for("2026-06-01T20:00:00", "2026-06-01T15:00:00");
        assert_eq!(
            ids(&travelled),
            [
                "internal_created_reads_after_modified",
                "internal_time_zone_unknown"
            ]
        );
        assert_eq!(travelled[0].severity, FindingSeverity::Notable);
        assert_eq!(
            travelled[0].explanation,
            "DateTimeOriginal (2026-06-01T20:00:00) reads later than ModifyDate (2026-06-01T15:00:00). Neither records its time zone, so the file does not say which moment came first. If both were written in the same time zone, this is an inconsistency. A camera and an editing program set to different time zones can produce the same reading for a photo that was edited after it was taken."
        );
        assert!(
            travelled[1].explanation.starts_with(
                "No time zone is recorded for: EXIF:DateTimeOriginal, EXIF:ModifyDate."
            )
        );

        // Exactly 26 hours apart can still be one moment (14 hours ahead of UTC against 12 behind).
        assert_eq!(
            ids(&findings_for("2026-06-02T17:00:00", "2026-06-01T15:00:00")),
            [
                "internal_created_reads_after_modified",
                "internal_time_zone_unknown"
            ]
        );

        // A second more than that is later whatever zones the two were written in.
        let certain = findings_for("2026-06-02T17:00:01", "2026-06-01T15:00:00");
        assert_eq!(
            ids(&certain),
            [
                "internal_created_after_modified",
                "internal_time_zone_unknown"
            ]
        );
        assert_eq!(certain[0].severity, FindingSeverity::Anomaly);

        // The right way round, or equal: nothing to say about the pair.
        for (created, modified) in [
            ("2026-06-01T15:00:00", "2026-06-01T20:00:00"),
            ("2026-06-01T15:00:00", "2026-06-01T15:00:00"),
        ] {
            assert_eq!(
                ids(&findings_for(created, modified)),
                ["internal_time_zone_unknown"],
                "{created} / {modified}"
            );
        }
    }

    #[test]
    fn a_zone_less_date_against_one_with_a_zone_is_never_compared_as_written() {
        let os = base_os("2026-06-02T12:00:00Z", "2026-06-02T12:00:00Z");
        let modified = InternalTimestampEntry {
            group: "XMP".to_owned(),
            tag: "ModifyDate".to_owned(),
            kind: TimestampKind::Modified,
            producer: TimestampProducer::Exif,
            value: time("2026-06-01T15:00:00+01:00"),
            writable: true,
        };
        // Reads five hours later than the zoned value; in a zone nine hours ahead it is the earlier moment.
        let near = vec![
            exif(
                TimestampKind::Created,
                "DateTimeOriginal",
                "2026-06-01T20:00:00",
            ),
            modified.clone(),
        ];
        assert_eq!(
            ids(&analyze_timestamps(&near, None, &os, now())),
            ["internal_time_zone_unknown"]
        );
        // 14:00 UTC is the zoned moment; the zone-less one is later than that in every zone only when it
        // reads after 04:00 the next day.
        let far = vec![
            exif(
                TimestampKind::Created,
                "DateTimeOriginal",
                "2026-06-02T04:00:01",
            ),
            modified,
        ];
        assert_eq!(
            ids(&analyze_timestamps(&far, None, &os, now())),
            [
                "internal_created_after_modified",
                "internal_time_zone_unknown"
            ]
        );
    }

    #[test]
    fn a_value_with_a_known_zone_is_preferred_over_a_zone_less_one() {
        let os = base_os("2026-11-30T10:00:00Z", "2026-11-30T10:00:00Z");
        let internal = vec![
            exif(
                TimestampKind::Created,
                "DateTimeOriginal",
                "2026-12-02T08:00:00",
            ),
            InternalTimestampEntry {
                group: "XMP".to_owned(),
                tag: "CreateDate".to_owned(),
                kind: TimestampKind::Created,
                producer: TimestampProducer::Exif,
                value: time("2026-12-02T08:00:00+02:00"),
                writable: true,
            },
        ];
        let findings = analyze_timestamps(&internal, None, &os, now());
        let later = findings
            .iter()
            .find(|f| f.id == "internal_created_later_than_os")
            .expect("44 hours later with a known zone is certain");
        assert!(
            later
                .explanation
                .starts_with("CreateDate (2026-12-02T08:00:00+02:00)")
        );
    }

    #[test]
    fn placeholder_dates_are_reported_once_and_kept_out_of_comparisons() {
        // A FAT "zero" date read in a zone 5 hours behind UTC, and Unix / QuickTime zero dates inside.
        let os = OsTimestampReport {
            created: Some(time("1980-01-01T05:00:00Z")),
            modified: Some(time("2026-11-20T10:00:00Z")),
            ..base_os("2026-11-20T10:00:00Z", "2026-11-20T10:00:00Z")
        };
        let internal = vec![
            internal_entry(
                TimestampKind::Created,
                TimestampProducer::Pdf,
                "2026-11-19T10:00:00Z",
            ),
            internal_entry(
                TimestampKind::Modified,
                TimestampProducer::Pdf,
                "1970-01-01T00:00:00Z",
            ),
            InternalTimestampEntry {
                group: "QuickTime".to_owned(),
                tag: "CreateDate".to_owned(),
                kind: TimestampKind::Other,
                producer: TimestampProducer::QuickTime,
                value: time("1904-01-01T00:00:00Z"),
                writable: true,
            },
        ];
        let findings = analyze_timestamps(&internal, None, &os, now());
        // Without the exclusion this would also claim "created after modified" (2026 vs 1970) and
        // "file-system Created is newer/older than internal" against a date that is not a date.
        assert_eq!(ids(&findings), ["sentinel_timestamp"]);
        assert_eq!(
            findings[0].explanation,
            "These fields hold a default \"zero\" date rather than a real one: OS Created (1980), OOXML:dcterms:modified (1970), QuickTime:CreateDate (1904). This usually means the field was never set or was reset."
        );
    }

    #[test]
    fn a_missing_file_system_time_is_skipped_not_invented() {
        let os = OsTimestampReport {
            created: None,
            modified: None,
            ..base_os("2026-11-20T10:00:00Z", "2026-11-20T10:00:00Z")
        };
        let internal = vec![internal_entry(
            TimestampKind::Modified,
            TimestampProducer::Excel,
            "2026-11-25T10:00:00Z",
        )];
        assert!(analyze_timestamps(&internal, None, &os, now()).is_empty());
    }

    #[test]
    fn cloud_wording_follows_the_evidence() {
        let finding_for = |provider: &str, evidence| {
            let os = OsTimestampReport {
                cloud_sync: Some(CloudSyncInfo {
                    provider: provider.to_owned(),
                    evidence,
                }),
                ..base_os("2026-11-20T10:00:00Z", "2026-11-20T10:00:00Z")
            };
            let mut findings = analyze_timestamps(&[], None, &os, now());
            assert_eq!(ids(&findings), ["cloud_synced_folder"]);
            findings.remove(0)
        };
        let consequence = "Dropbox may keep earlier versions of this file in the cloud and may change its file-system dates while syncing.";

        // A sync program's settings can outlive the syncing.
        let configured = finding_for("Dropbox", CloudEvidence::SyncRoot);
        assert_eq!(configured.title, "In the folder Dropbox is set up to sync");
        assert_eq!(
            configured.explanation,
            format!(
                "This file is inside the folder that Dropbox's settings on this computer name as its sync folder. If it is still being synced, {consequence}"
            )
        );

        // A mark on the file is not proof of where it is synced: it can be set by hand and it travels
        // with a copy. Nothing here names a provider as fact.
        let marked = finding_for(UNNAMED_CLOUD_PROVIDER, CloudEvidence::FileAttributes);
        assert_eq!(marked.title, "Carries a cloud-sync mark");
        assert_eq!(
            marked.explanation,
            "Windows shows a mark on this file that cloud sync programs put on the files they manage. The mark can stay on a file that is copied or moved out of a synced folder, so it does not prove the file is synced where it is now. If it is being synced, the sync program may keep earlier versions of this file in the cloud and may change its file-system dates while syncing."
        );
        let marked_in_named_folder = finding_for("Dropbox", CloudEvidence::FileAttributes);
        assert_eq!(marked_in_named_folder.title, "Carries a cloud-sync mark");
        assert!(
            marked_in_named_folder
                .explanation
                .contains("where it is now. The file's location suggests Dropbox. If it is being synced, the sync program may keep"),
            "{}",
            marked_in_named_folder.explanation
        );

        let labelled = finding_for("Google Drive", CloudEvidence::VolumeLabel);
        assert_eq!(labelled.title, "On a drive labelled Google Drive");
        assert!(labelled.explanation.starts_with(
            "The drive this file is on is labelled Google Drive. If it is Google Drive's cloud drive, Google Drive may keep"
        ));

        let guess = finding_for("Dropbox", CloudEvidence::FolderName);
        assert_eq!(guess.title, "May be in a folder synced by Dropbox");
        assert_eq!(
            guess.explanation,
            format!(
                "A folder in this file's location has the name Dropbox gives its sync folder. If it is synced, {consequence}"
            )
        );

        // No wording puts an article in front of a provider's name or changes its spelling.
        for evidence in [
            CloudEvidence::SyncRoot,
            CloudEvidence::FileAttributes,
            CloudEvidence::VolumeLabel,
            CloudEvidence::FolderName,
        ] {
            let finding = finding_for("iCloud Drive", evidence);
            let text = format!("{} {}", finding.title, finding.explanation);
            assert!(
                !text.contains("a iCloud") && !text.contains("ICloud"),
                "{text}"
            );
        }
    }

    #[test]
    fn the_online_only_finding_reports_the_mark_and_does_not_promise_a_download() {
        let os = OsTimestampReport {
            cloud_placeholder: true,
            ..base_os("2026-11-20T10:00:00Z", "2026-11-20T10:00:00Z")
        };
        let findings = analyze_timestamps(&[], None, &os, now());
        assert_eq!(ids(&findings), ["cloud_placeholder"]);
        assert_eq!(findings[0].severity, FindingSeverity::Notable);
        assert_eq!(findings[0].title, "Marked as online-only");
        assert!(
            findings[0]
                .explanation
                .starts_with("Windows marks this file's contents as")
        );
        assert!(findings[0].explanation.contains("may make Windows fetch"));
    }
}
