//! 3-Layer Timestamp Inspector, OS Timestamp Reader/Writer & Explanation Rule Engine
//! (ADR-002, N1–N11, E9, E10).

pub mod precision;
pub mod rules;
pub mod typed_time;

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use crate::error::AppError;
use crate::platform::{self, RawOsTimes, Snapshot};
use crate::registry::compare_snapshots;
use precision::TimestampProducer;
use rules::{
    ArchiveTimestampSummary, CloudEvidence, CloudSyncInfo, InternalTimestampEntry,
    OsTimestampReport, TimestampReport, UNNAMED_CLOUD_PROVIDER, analyze_timestamps,
};
use typed_time::TypedTime;

/// Largest Dropbox `info.json` worth reading; the real file is a few hundred bytes.
const MAX_DROPBOX_INFO_BYTES: u64 = 64 * 1024;

/// Reads all four OS file-system timestamps (Created, Modified, Accessed, Changed), volume file system,
/// cloud-sync status and the online-only flag through an attributes-only handle.
///
/// Call this before the file's content is read. Reading content can update the last-access time, so a
/// report taken afterwards would show a time MetaForge itself caused (N5).
pub fn read_os_timestamps(path: &Path) -> Result<OsTimestampReport, AppError> {
    let file = platform::open_attributes_only(path)?;
    let raw = platform::read_basic_times(&file)?;
    let attrs = platform::read_attributes_info(&file)?;
    let volume_fs = platform::volume_filesystem(path);
    let producer = TimestampProducer::from_volume_fs(&volume_fs);

    Ok(OsTimestampReport {
        created: raw.created.map(TypedTime::from_system_time),
        modified: raw.modified.map(TypedTime::from_system_time),
        accessed: raw.accessed.map(TypedTime::from_system_time),
        changed: raw.changed.map(TypedTime::from_system_time),
        volume_fs,
        precision_label: producer.precision_label(),
        cloud_sync: detect_cloud_sync(path, attrs.cloud_managed),
        cloud_placeholder: attrs.cloud_placeholder,
    })
}

/// Builds a complete 3-layer [`TimestampReport`] with explained findings.
///
/// `os` must come from [`read_os_timestamps`] taken before the engine read the file's content to produce
/// `internal` and `archive`; taking it as a value (instead of re-reading here) is what guarantees that.
pub fn build_timestamp_report(
    os: OsTimestampReport,
    internal: Vec<InternalTimestampEntry>,
    archive: Option<ArchiveTimestampSummary>,
) -> TimestampReport {
    let now_secs = TypedTime::from_system_time(SystemTime::now())
        .to_utc_instant()
        .map_or(0, |(secs, _)| secs);
    let findings = analyze_timestamps(&internal, archive.as_ref(), &os, now_secs);
    TimestampReport {
        internal,
        archive,
        os,
        findings,
    }
}

/// What [`apply_os_timestamps`] left on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedOsTimestamps {
    /// The Created and Modified times as stored afterwards, read back from the file. On a drive with
    /// coarse timestamps (FAT: 2 seconds) these differ from the request; show these, not the request.
    pub created: Option<TypedTime>,
    pub modified: Option<TypedTime>,
    /// Things the user should know about how the request was interpreted or stored.
    pub notes: Vec<String>,
}

/// Applies OS Created and/or Modified timestamps to `path` (N7).
///
/// Converts `WithOffset` to UTC and resolves `Local` using historical OS DST rules (N11). A local time
/// that Windows' time-zone data maps to no moment (normally one skipped by a clock change) is rejected
/// with [`AppError::LocalTimeSkipped`]; one it maps to two moments is applied and noted. Must be called
/// strictly AFTER final file placement so the OS does not overwrite `LastWriteTime`.
pub fn apply_os_timestamps(
    path: &Path,
    created: Option<TypedTime>,
    modified: Option<TypedTime>,
) -> Result<AppliedOsTimestamps, AppError> {
    apply(created, modified, |created, modified| {
        platform::set_os_timestamps(path, created, modified)
    })
}

/// As [`apply_os_timestamps`] for a file the user added: nothing is set unless the file at `path` still
/// matches `expected` on the very handle the times are set through. Also returns the file's snapshot
/// through that handle afterwards, which is the file as this change left it.
pub fn apply_os_timestamps_to(
    path: &Path,
    expected: Snapshot,
    created: Option<TypedTime>,
    modified: Option<TypedTime>,
) -> Result<(AppliedOsTimestamps, Snapshot), AppError> {
    let mut after = None;
    let applied = apply(created, modified, |created, modified| {
        let (times, snapshot) = platform::set_os_timestamps_checked(
            path,
            |file| compare_snapshots(expected, platform::snapshot_handle(file)?),
            created,
            modified,
        )?;
        after = Some(snapshot);
        Ok(times)
    })?;
    Ok((applied, after.ok_or(AppError::Internal)?))
}

fn apply(
    created: Option<TypedTime>,
    modified: Option<TypedTime>,
    set: impl FnOnce(Option<SystemTime>, Option<SystemTime>) -> Result<RawOsTimes, AppError>,
) -> Result<AppliedOsTimestamps, AppError> {
    let mut notes = Vec::new();
    let mut resolve = |label: &str, value: Option<TypedTime>| {
        let Some(value) = value else {
            return Ok(None);
        };
        let resolved = value.resolve_to_instant()?;
        if resolved.ambiguous_local {
            notes.push(format!(
                "Windows' time-zone data gives two possible moments for the {label} time {value} on this computer, usually because the clocks were set back. It was stored as {}.",
                resolved.instant
            ));
        }
        resolved
            .instant
            .to_system_time()
            .map(Some)
            .ok_or(AppError::InvalidTimestamp)
    };
    let created_wanted = resolve("Created", created)?;
    let modified_wanted = resolve("Modified", modified)?;
    let stored = set(created_wanted, modified_wanted)?;
    let differs =
        |wanted: Option<SystemTime>, got: Option<SystemTime>| wanted.is_some() && wanted != got;
    if differs(created_wanted, stored.created) || differs(modified_wanted, stored.modified) {
        notes.push(
            "This drive stores file dates less precisely than requested, so the stored dates differ slightly from the ones asked for."
                .to_owned(),
        );
    }
    Ok(AppliedOsTimestamps {
        created: stored.created.map(TypedTime::from_system_time),
        modified: stored.modified.map(TypedTime::from_system_time),
        notes,
    })
}

/// What is known about cloud syncing around a file, gathered from the system so that
/// [`detect_cloud_sync_with`] itself stays a pure function.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudHints {
    /// Folders that sync programs themselves report as their sync folders: `(provider, folder)`.
    pub sync_roots: Vec<(String, PathBuf)>,
    /// The label of the volume the file is on.
    pub volume_label: Option<String>,
    /// Windows marks the file as managed by a cloud provider.
    pub cloud_managed: bool,
}

/// Detects whether a cloud-sync provider manages `path`, so MetaForge can say that the provider may keep
/// version history and may restamp OS times (N10, F5). `cloud_managed` comes from the file's attributes.
pub fn detect_cloud_sync(path: &Path, cloud_managed: bool) -> Option<CloudSyncInfo> {
    let mut sync_roots: Vec<(String, PathBuf)> =
        ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(|root| ("OneDrive".to_owned(), PathBuf::from(root)))
            .collect();
    sync_roots.extend(
        dropbox_roots()
            .into_iter()
            .map(|root| ("Dropbox".to_owned(), root)),
    );
    detect_cloud_sync_with(
        path,
        &CloudHints {
            sync_roots,
            volume_label: platform::volume_label(path),
            cloud_managed,
        },
    )
}

/// Dropbox records where it syncs to in `info.json` under the user's application data folders.
fn dropbox_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for variable in ["APPDATA", "LOCALAPPDATA"] {
        let Some(base) = std::env::var_os(variable) else {
            continue;
        };
        let info = PathBuf::from(base).join("Dropbox").join("info.json");
        let Ok(file) = std::fs::File::open(info) else {
            continue;
        };
        let mut text = String::new();
        if file
            .take(MAX_DROPBOX_INFO_BYTES)
            .read_to_string(&mut text)
            .is_ok()
        {
            roots.extend(parse_dropbox_info(&text));
        }
    }
    roots
}

/// Extracts the sync folders from Dropbox's `info.json`: `{"personal": {"path": "..."}, "business": {...}}`.
fn parse_dropbox_info(json: &str) -> Vec<PathBuf> {
    let Ok(serde_json::Value::Object(accounts)) = serde_json::from_str::<serde_json::Value>(json)
    else {
        return Vec::new();
    };
    accounts
        .values()
        .filter_map(|account| account.get("path")?.as_str())
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// A reported sync folder is believed only if it is an absolute path that names at least one folder.
/// An empty value or a bare drive root would otherwise "contain" every file.
fn is_usable_sync_root(root: &Path) -> bool {
    root.is_absolute()
        && root
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
}

/// A provider whose default folder name appears among the folders leading to the file. The file's own
/// name is never looked at: a document called "Dropbox" is not in Dropbox.
fn provider_named_in_folders(path: &Path) -> Option<&'static str> {
    path.parent()?.components().find_map(|part| {
        let Component::Normal(name) = part else {
            return None;
        };
        let name = name.to_string_lossy().to_lowercase();
        if name == "onedrive" || name.starts_with("onedrive - ") {
            Some("OneDrive")
        } else if name == "dropbox" {
            Some("Dropbox")
        } else if name == "google drive" || name == "googledrive" {
            Some("Google Drive")
        } else if name == "iclouddrive" || name == "icloud drive" {
            Some("iCloud Drive")
        } else {
            None
        }
    })
}

/// Decides from `hints` whether a cloud provider appears to manage `path`, and on what evidence, so the
/// wording can stay honest. The sync program's own settings come first because they also name the
/// provider. A cloud-sync mark on the file comes next; a drive label or a folder name can then only
/// suggest a name, and the wording for that kind of evidence presents it as a suggestion.
pub fn detect_cloud_sync_with(path: &Path, hints: &CloudHints) -> Option<CloudSyncInfo> {
    let found = |provider: &str, evidence| {
        Some(CloudSyncInfo {
            provider: provider.to_owned(),
            evidence,
        })
    };
    for (provider, root) in &hints.sync_roots {
        if is_usable_sync_root(root) && platform::path_is_within(path, root) {
            return found(provider, CloudEvidence::SyncRoot);
        }
    }
    let on_labelled_drive = hints
        .volume_label
        .as_deref()
        .is_some_and(|label| label.trim().eq_ignore_ascii_case("Google Drive"))
        .then_some("Google Drive");
    let in_named_folder = provider_named_in_folders(path);
    if hints.cloud_managed {
        let suggested = on_labelled_drive
            .or(in_named_folder)
            .unwrap_or(UNNAMED_CLOUD_PROVIDER);
        return found(suggested, CloudEvidence::FileAttributes);
    }
    if let Some(provider) = on_labelled_drive {
        return found(provider, CloudEvidence::VolumeLabel);
    }
    in_named_folder.and_then(|provider| found(provider, CloudEvidence::FolderName))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn detect(path: &str, hints: &CloudHints) -> Option<(String, CloudEvidence)> {
        detect_cloud_sync_with(Path::new(path), hints).map(|info| (info.provider, info.evidence))
    }

    fn roots(pairs: &[(&str, &str)]) -> CloudHints {
        CloudHints {
            sync_roots: pairs
                .iter()
                .map(|(provider, root)| ((*provider).to_owned(), PathBuf::from(root)))
                .collect(),
            ..CloudHints::default()
        }
    }

    #[test]
    fn a_configured_sync_folder_comes_first_and_a_mark_on_the_file_never_names_a_provider_for_sure()
    {
        let hints = CloudHints {
            cloud_managed: true,
            volume_label: Some("Google Drive".to_owned()),
            ..roots(&[("Dropbox", r"C:\Users\student\Synced")])
        };
        // Inside the folder the sync program itself names: that is what is reported, by that name,
        // whatever folder names lie below it.
        assert_eq!(
            detect(r"C:\Users\student\Synced\OneDrive\essay.docx", &hints),
            Some(("Dropbox".to_owned(), CloudEvidence::SyncRoot))
        );
        // Outside it, the mark on the file is the evidence. A drive label or a folder name then only
        // suggests a name, and the wording for this kind of evidence presents it as a suggestion.
        assert_eq!(
            detect(r"G:\My Drive\essay.docx", &hints),
            Some(("Google Drive".to_owned(), CloudEvidence::FileAttributes))
        );
        let marked_only = CloudHints {
            cloud_managed: true,
            ..CloudHints::default()
        };
        assert_eq!(
            detect(
                r"C:\Users\student\University\Dropbox\essay.docx",
                &marked_only
            ),
            Some(("Dropbox".to_owned(), CloudEvidence::FileAttributes))
        );
        assert_eq!(
            detect(r"C:\Users\student\University\essay.docx", &marked_only),
            Some((
                UNNAMED_CLOUD_PROVIDER.to_owned(),
                CloudEvidence::FileAttributes
            ))
        );
        // Without the mark the same locations are reported as what they are.
        let unmarked = CloudHints {
            cloud_managed: false,
            ..hints
        };
        assert_eq!(
            detect(r"G:\OneDrive\essay.docx", &unmarked),
            Some(("Google Drive".to_owned(), CloudEvidence::VolumeLabel))
        );
    }

    #[test]
    fn a_reported_sync_folder_counts_for_everything_inside_it_and_nothing_beside_it() {
        let hints = roots(&[("OneDrive", r"C:\Users\student\SyncedDocs")]);
        assert_eq!(
            detect(r"C:\Users\student\SyncedDocs\essay.docx", &hints),
            Some(("OneDrive".to_owned(), CloudEvidence::SyncRoot))
        );
        assert_eq!(
            detect(r"c:\users\STUDENT\synceddocs\sub\essay.docx", &hints),
            Some(("OneDrive".to_owned(), CloudEvidence::SyncRoot)),
            "Windows paths are compared without regard to case"
        );
        assert_eq!(
            detect(r"C:\Users\student\SyncedDocsOld\essay.docx", &hints),
            None,
            "a folder whose name merely starts the same way is a different folder"
        );
    }

    #[test]
    fn empty_relative_and_root_only_sync_folders_are_ignored() {
        for bad_root in ["", r"\", "/", r"C:\", "relative\\folder", "   "] {
            let hints = roots(&[("OneDrive", bad_root)]);
            assert_eq!(
                detect(r"C:\Projects\local.docx", &hints),
                None,
                "{bad_root:?}"
            );
        }
    }

    #[test]
    fn a_folder_name_is_weak_evidence_and_the_file_name_is_none() {
        let none = CloudHints::default();
        assert_eq!(
            detect(r"C:\Users\student\OneDrive - University\lab.docx", &none),
            Some(("OneDrive".to_owned(), CloudEvidence::FolderName))
        );
        assert_eq!(
            detect(r"D:\Dropbox\contract.pdf", &none),
            Some(("Dropbox".to_owned(), CloudEvidence::FolderName))
        );
        assert_eq!(detect(r"C:\Projects\local.docx", &none), None);
        // Documents that are merely named after a provider.
        assert_eq!(detect(r"C:\Projects\Dropbox", &none), None);
        assert_eq!(detect(r"C:\Projects\OneDrive - notes", &none), None);
        assert_eq!(detect(r"C:\Projects\Google Drive", &none), None);
    }

    #[test]
    fn volume_labels_and_file_attributes_count_as_evidence() {
        let labelled = CloudHints {
            volume_label: Some("Google Drive".to_owned()),
            ..CloudHints::default()
        };
        assert_eq!(
            detect(r"G:\My Drive\thesis.docx", &labelled),
            Some(("Google Drive".to_owned(), CloudEvidence::VolumeLabel))
        );
        let managed = CloudHints {
            cloud_managed: true,
            ..CloudHints::default()
        };
        assert_eq!(
            detect(r"C:\Users\student\Box\plan.xlsx", &managed),
            Some((
                UNNAMED_CLOUD_PROVIDER.to_owned(),
                CloudEvidence::FileAttributes
            ))
        );
        assert_eq!(
            detect(r"C:\Users\student\OneDrive\plan.xlsx", &managed),
            Some(("OneDrive".to_owned(), CloudEvidence::FileAttributes))
        );
    }

    #[test]
    fn dropbox_info_json_is_parsed_defensively() {
        let info = r#"{"personal": {"path": "C:\\Users\\student\\Dropbox", "host": 1},
                       "business": {"path": "D:\\Work Dropbox"}, "odd": 7, "empty": {"path": ""}}"#;
        let mut found = parse_dropbox_info(info);
        found.sort();
        assert_eq!(
            found,
            [
                PathBuf::from(r"C:\Users\student\Dropbox"),
                PathBuf::from(r"D:\Work Dropbox")
            ]
        );
        for junk in ["", "[]", "not json", r#"{"personal": "text"}"#, "null"] {
            assert!(parse_dropbox_info(junk).is_empty(), "{junk:?}");
        }
    }
}
