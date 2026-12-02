//! 3-Layer Timestamp Inspector, OS Timestamp Reader/Writer & Explanation Rule Engine
//! (ADR-002, N1–N11, E9, E10).

pub mod precision;
pub mod rules;
pub mod typed_time;

use std::path::Path;
use std::time::SystemTime;

use crate::error::AppError;
use crate::platform;
use precision::TimestampProducer;
use rules::{
    ArchiveTimestampSummary, CloudSyncInfo, InternalTimestampEntry, OsTimestampReport,
    TimestampReport, analyze_timestamps,
};
use typed_time::TypedTime;

/// Reads all four OS file-system timestamps (Created, Modified, Accessed, Changed), volume file system,
/// cloud-sync folder status and cloud-placeholder flags without modifying the file's last-access time (N5).
pub fn read_os_timestamps(path: &Path) -> Result<OsTimestampReport, AppError> {
    let file = platform::open_attributes_only(path)?;
    let raw = platform::read_basic_times(&file)?;
    let attrs = platform::read_attributes_info(&file)?;
    let volume_fs = platform::volume_filesystem(path);
    let producer = TimestampProducer::from_volume_fs(&volume_fs);

    Ok(OsTimestampReport {
        created: raw.created.map(TypedTime::from_system_time),
        modified: TypedTime::from_system_time(raw.modified),
        accessed: raw.accessed.map(TypedTime::from_system_time),
        changed: raw.changed.map(TypedTime::from_system_time),
        volume_fs,
        precision_label: producer.precision_label(),
        cloud_sync: detect_cloud_sync(path),
        cloud_placeholder: attrs.cloud_placeholder,
    })
}

/// Builds a complete 3-layer [`TimestampReport`] with explained findings for `path`.
pub fn build_timestamp_report(
    path: &Path,
    internal: Vec<InternalTimestampEntry>,
    archive: Option<ArchiveTimestampSummary>,
) -> Result<TimestampReport, AppError> {
    let os = read_os_timestamps(path)?;
    let now_secs = TypedTime::from_system_time(SystemTime::now())
        .to_utc_instant()
        .map_or(0, |(s, _)| s);
    let findings = analyze_timestamps(&internal, archive.as_ref(), &os, now_secs);
    Ok(TimestampReport {
        internal,
        archive,
        os,
        findings,
    })
}

/// Applies OS Created and/or Modified timestamps to `path` (N7).
///
/// Converts `WithOffset` to UTC and resolves `Local` using historical OS DST rules (N11).
/// Must be called strictly AFTER final file placement so the OS does not overwrite `LastWriteTime`.
pub fn apply_os_timestamps(
    path: &Path,
    created: Option<TypedTime>,
    modified: Option<TypedTime>,
) -> Result<(), AppError> {
    let created_sys = match created {
        Some(t) => Some(resolve_to_system_time(t)?),
        None => None,
    };
    let modified_sys = match modified {
        Some(t) => Some(resolve_to_system_time(t)?),
        None => None,
    };
    platform::set_os_timestamps(path, created_sys, modified_sys)
}

fn resolve_to_system_time(time: TypedTime) -> Result<SystemTime, AppError> {
    let instant = match time {
        TypedTime::Local { .. } => time
            .resolve_local_to_instant()
            .ok_or(AppError::InvalidTimestamp)?,
        other => other,
    };
    instant.to_system_time().ok_or(AppError::InvalidTimestamp)
}

/// Detects common cloud-synced folders (OneDrive, Dropbox, Google Drive, iCloud Drive) so MetaForge can warn
/// that the sync provider retains version history and may restamp OS times (N10, F5).
pub fn detect_cloud_sync(path: &Path) -> Option<CloudSyncInfo> {
    let env_roots: Vec<(&str, String)> = [
        ("OneDrive", "OneDrive"),
        ("OneDriveConsumer", "OneDrive"),
        ("OneDriveCommercial", "OneDrive"),
    ]
    .into_iter()
    .filter_map(|(var, label)| {
        std::env::var_os(var).map(|v| (label, v.to_string_lossy().into_owned()))
    })
    .collect();
    detect_cloud_sync_with_roots(path, &env_roots)
}

/// Pure helper for deterministic unit tests without mutating process environment variables.
pub fn detect_cloud_sync_with_roots(
    path: &Path,
    env_roots: &[(&str, String)],
) -> Option<CloudSyncInfo> {
    let path_lower = path.to_string_lossy().to_ascii_lowercase();
    for (provider, root) in env_roots {
        if root.is_empty() {
            continue;
        }
        let root_lower = root.to_ascii_lowercase();
        let trimmed = root_lower.trim_end_matches(['\\', '/']);
        if path_lower == trimmed
            || path_lower.starts_with(&format!("{trimmed}\\"))
            || path_lower.starts_with(&format!("{trimmed}/"))
        {
            return Some(CloudSyncInfo {
                provider: (*provider).to_owned(),
            });
        }
    }
    for component in path.components() {
        let seg = component.as_os_str().to_string_lossy();
        let lower = seg.to_ascii_lowercase();
        if lower == "onedrive" || lower.starts_with("onedrive - ") {
            return Some(CloudSyncInfo {
                provider: "OneDrive".to_owned(),
            });
        }
        if lower == "dropbox" {
            return Some(CloudSyncInfo {
                provider: "Dropbox".to_owned(),
            });
        }
        if lower == "google drive" || lower == "googledrive" {
            return Some(CloudSyncInfo {
                provider: "Google Drive".to_owned(),
            });
        }
        if lower == "iclouddrive" || lower == "icloud drive" {
            return Some(CloudSyncInfo {
                provider: "iCloud Drive".to_owned(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn detects_cloud_folders_by_env_root_and_path_segment() {
        let roots = vec![("OneDrive", r"C:\Users\student\SyncedDocs".to_owned())];
        assert_eq!(
            detect_cloud_sync_with_roots(
                &PathBuf::from(r"C:\Users\student\SyncedDocs\essay.docx"),
                &roots
            )
            .map(|c| c.provider),
            Some("OneDrive".to_owned())
        );
        assert_eq!(
            detect_cloud_sync_with_roots(
                &PathBuf::from(r"C:\Users\student\OneDrive - University\lab.docx"),
                &[]
            )
            .map(|c| c.provider),
            Some("OneDrive".to_owned())
        );
        assert_eq!(
            detect_cloud_sync_with_roots(&PathBuf::from(r"D:\Dropbox\contract.pdf"), &[])
                .map(|c| c.provider),
            Some("Dropbox".to_owned())
        );
        assert_eq!(
            detect_cloud_sync_with_roots(&PathBuf::from(r"C:\Projects\local.docx"), &[]),
            None
        );
    }
}
