//! Windows-safe file saving and in-place replacement (ADR-004, ADR-010, F1–F7, W9).
//!
//! - Default mode (`SaveMode::Copy`) never touches the original, derives a non-clobbering filename (configurable
//!   suffix, default `_clean`), and carries the NTFS `Zone.Identifier` stream (Mark-of-the-Web) as a security marker.
//! - Opt-in `SaveMode::OverwriteInPlace` requires explicit irreversible confirmation, uses Windows `ReplaceFileW`
//!   so Created time, explicit ACLs, `Zone.Identifier` and attributes survive, falls back to `MoveFileExW` plus
//!   explicit DACL/attribute/stream copy with a warning when `ReplaceFileW` is unsupported, prompts before touching
//!   read-only originals, and warns when hard-link count > 1.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use crate::error::AppError;
use crate::platform::{self, Snapshot};
use crate::registry::compare_snapshots;
use crate::safety::staging::{StagedFile, map_dir_write_error};

/// Default suffix for Save-as-Copy (F7: configurable; avoids advertising the tool name in shared filenames).
pub const DEFAULT_COPY_SUFFIX: &str = "_clean";

/// Parsed NTFS `Zone.Identifier` stream (Mark-of-the-Web): security marker AND privacy finding (F1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkOfTheWeb {
    pub zone_id: Option<u32>,
    pub host_url: Option<String>,
    pub referrer_url: Option<String>,
    pub raw: String,
}

impl MarkOfTheWeb {
    /// Parses `[ZoneTransfer]` key/value pairs from the `Zone.Identifier` INI text.
    pub fn parse(raw: String) -> Self {
        let mut zone_id = None;
        let mut host_url = None;
        let mut referrer_url = None;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('[') || trimmed.starts_with(';') {
                continue;
            }
            let Some((key, value)) = trimmed.split_once('=') else {
                continue;
            };
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match key.trim().to_ascii_lowercase().as_str() {
                "zoneid" => zone_id = value.parse::<u32>().ok(),
                "hosturl" => host_url = Some(value.to_owned()),
                "referrerurl" => referrer_url = Some(value.to_owned()),
                _ => {}
            }
        }
        Self {
            zone_id,
            host_url,
            referrer_url,
            raw,
        }
    }

    /// Reads and parses `Zone.Identifier` from `path`, returning `Ok(None)` if absent or unsupported.
    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        Ok(platform::read_zone_identifier(path)?.map(Self::parse))
    }
}

/// How a staged file should be committed to disk (ADR-004).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveMode {
    /// Default: write a new copy beside the original using `suffix` (auto-incrementing if taken).
    Copy { suffix: String },
    /// Save to an explicit destination chosen via Rust's native Save As dialog.
    CopyToPath(PathBuf),
    /// Opt-in: replace the original in-place via `ReplaceFileW`. Session Undo is cut in v1 (ADR-004).
    OverwriteInPlace {
        /// Must be `true`; prevents accidental irreversible overwrites.
        confirmed_irreversible: bool,
        /// Must be `true` to temporarily clear & restore the Read-Only attribute on a read-only original (F1).
        allow_readonly: bool,
    },
}

/// Optional OS timestamps to apply strictly AFTER final file placement (N7, N9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TargetOsTimestamps {
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
}

/// Structured result of committing a staged file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceOutcome {
    pub output_path: PathBuf,
    pub used_fallback: bool,
    pub hard_link_count: u32,
    pub carried_mark_of_the_web: bool,
    pub warnings: Vec<String>,
}

/// Validates a user-configured Save-as-Copy filename suffix against Windows naming rules.
pub fn validate_suffix(suffix: &str) -> Result<(), AppError> {
    if suffix.is_empty() || suffix.len() > 64 {
        return Err(AppError::InvalidSuffix);
    }
    if suffix.ends_with('.') || suffix.ends_with(' ') {
        return Err(AppError::InvalidSuffix);
    }
    for ch in suffix.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
            )
        {
            return Err(AppError::InvalidSuffix);
        }
    }
    Ok(())
}

/// Derives a non-clobbering copy path beside `original`, e.g. `report.docx` -> `report_clean.docx`,
/// incrementing to `report_clean_2.docx` if taken.
pub fn derive_copy_path(original: &Path, suffix: &str) -> Result<PathBuf, AppError> {
    validate_suffix(suffix)?;
    let parent = original.parent().ok_or(AppError::Internal)?;
    let stem = original
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_owned());
    let ext = original
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    let first = parent.join(format!("{stem}{suffix}{ext}"));
    if !first.exists() {
        return Ok(first);
    }
    for n in 2..=10_000u32 {
        let candidate = parent.join(format!("{stem}{suffix}_{n}{ext}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(AppError::Internal)
}

/// Commits a verified [`StagedFile`] according to `mode`, re-verifying `original` against `expected_snapshot`
/// immediately before modifying anything, and applying `final_os_times` strictly AFTER placement.
pub fn commit_staged_file(
    staged: StagedFile,
    original: &Path,
    expected_snapshot: Snapshot,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
) -> Result<ReplaceOutcome, AppError> {
    // Re-verify the original immediately before commit (ADR-009).
    let live_snapshot = platform::snapshot(original)?;
    compare_snapshots(expected_snapshot, live_snapshot)?;

    match mode {
        SaveMode::Copy { suffix } => {
            let dest = derive_copy_path(original, &suffix)?;
            commit_as_copy(staged, original, dest, false, final_os_times)
        }
        SaveMode::CopyToPath(dest) => commit_as_copy(staged, original, dest, true, final_os_times),
        SaveMode::OverwriteInPlace {
            confirmed_irreversible,
            allow_readonly,
        } => {
            if !confirmed_irreversible {
                return Err(AppError::OverwriteNotConfirmed);
            }
            commit_in_place(staged, original, allow_readonly, final_os_times)
        }
    }
}

fn commit_as_copy(
    staged: StagedFile,
    original: &Path,
    destination: PathBuf,
    allow_replace_existing_dest: bool,
    final_os_times: TargetOsTimestamps,
) -> Result<ReplaceOutcome, AppError> {
    let mut warnings = Vec::new();
    let motw = MarkOfTheWeb::read(original).ok().flatten();

    // Place staged file into destination without clobbering existing files in default Save-as-Copy mode.
    if !allow_replace_existing_dest {
        // Hard-link into destination atomically fails with AlreadyExists if another process raced in.
        match std::fs::hard_link(staged.path(), &destination) {
            Ok(()) => {
                // Drop staged so the temporary link is removed while `destination` remains.
                drop(staged);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(AppError::FileChanged);
            }
            Err(_) => {
                // Volumes without hard-link support (e.g. FAT32/exFAT) fall back to checking & renaming.
                if destination.exists() {
                    return Err(AppError::FileChanged);
                }
                std::fs::rename(staged.path(), &destination)
                    .map_err(|rename_err| map_dir_write_error(rename_err, &destination))?;
                let _ = staged.disarm();
            }
        }
    } else {
        let place_result = if destination.exists() {
            platform::move_file_ex_replace(staged.path(), &destination)
        } else {
            std::fs::rename(staged.path(), &destination)
        };
        if let Err(err) = place_result {
            // Cross-volume fallback for explicit Save As destinations on another drive.
            if is_cross_device(&err) {
                std::fs::copy(staged.path(), &destination)
                    .map_err(|copy_err| map_dir_write_error(copy_err, &destination))?;
                // Let `staged` drop and delete the source temp file cleanly.
                drop(staged);
            } else {
                return Err(map_dir_write_error(err, &destination));
            }
        } else {
            let _ = staged.disarm();
        }
    }

    let mut carried_motw = false;
    if let Some(motw) = motw {
        match platform::write_zone_identifier(&destination, &motw.raw) {
            Ok(()) => carried_motw = true,
            Err(_) => warnings.push(
                "Could not carry the Windows Mark-of-the-Web (Zone.Identifier) stream onto the copy \
                 (the destination drive may not support alternate data streams)."
                    .to_owned(),
            ),
        }
    }

    // Strictly AFTER placement (N7, N9): Save-as-Copy keeps current OS times unless explicitly requested.
    platform::set_os_timestamps(
        &destination,
        final_os_times.created,
        final_os_times.modified,
    )?;

    Ok(ReplaceOutcome {
        output_path: destination,
        used_fallback: false,
        hard_link_count: 1,
        carried_mark_of_the_web: carried_motw,
        warnings,
    })
}

/// RAII guard that restores the Read-Only attribute on `path` when dropped, even if replacement fails.
struct ReadOnlyRestoreGuard<'a> {
    path: &'a Path,
    original_attrs: u32,
}

impl Drop for ReadOnlyRestoreGuard<'_> {
    fn drop(&mut self) {
        let _ = platform::write_file_attributes(self.path, self.original_attrs);
    }
}

fn commit_in_place(
    staged: StagedFile,
    original: &Path,
    allow_readonly: bool,
    final_os_times: TargetOsTimestamps,
) -> Result<ReplaceOutcome, AppError> {
    let mut warnings = Vec::new();
    let attr_handle = platform::open_attributes_only(original)?;
    let attrs_info = platform::read_attributes_info(&attr_handle)?;
    drop(attr_handle);

    if attrs_info.hard_link_count > 1 {
        warnings.push(format!(
            "This file has {} hard links. Replacing this name leaves the other link(s) pointing to the old content.",
            attrs_info.hard_link_count
        ));
    }

    let _readonly_guard = if attrs_info.read_only {
        if !allow_readonly {
            return Err(AppError::ReadOnlyFile);
        }
        #[cfg(windows)]
        let cleared = attrs_info.raw_attributes & !0x0000_0001; // FILE_ATTRIBUTE_READONLY
        #[cfg(not(windows))]
        let cleared = attrs_info.raw_attributes;
        platform::write_file_attributes(original, cleared)
            .map_err(|err| map_dir_write_error(err, original))?;
        Some(ReadOnlyRestoreGuard {
            path: original,
            original_attrs: attrs_info.raw_attributes,
        })
    } else {
        None
    };

    let mut used_fallback = false;
    match platform::replace_file_w(original, staged.path()) {
        Ok(()) => {
            let _ = staged.disarm();
        }
        Err(err) if should_try_movefileex_fallback(&err) => {
            let fallback_warning = replace_via_movefileex_fallback(
                staged.path(),
                original,
                final_os_times.created.is_none(),
            )?;
            let _ = staged.disarm();
            used_fallback = true;
            warnings.push(fallback_warning);
        }
        Err(err) => {
            return Err(map_dir_write_error(err, original));
        }
    }

    // Drop the read-only restore guard BEFORE setting final OS times — `set_os_timestamps` uses
    // FILE_WRITE_ATTRIBUTES, which succeeds even on read-only files (N7, tested in ntfs-lab.ps1).
    drop(_readonly_guard);

    // Strictly AFTER placement (N7).
    platform::set_os_timestamps(original, final_os_times.created, final_os_times.modified)?;

    Ok(ReplaceOutcome {
        output_path: original.to_path_buf(),
        used_fallback,
        hard_link_count: attrs_info.hard_link_count,
        carried_mark_of_the_web: false,
        warnings,
    })
}

/// Fallback replacement used when `ReplaceFileW` is unsupported by the target volume/redirector (F1).
/// Captures DACL, attributes, `Zone.Identifier` and Created time before `MoveFileExW`, then re-applies them.
fn replace_via_movefileex_fallback(
    staged_path: &Path,
    original: &Path,
    preserve_original_created: bool,
) -> Result<String, AppError> {
    let orig_times = platform::open_attributes_only(original)
        .and_then(|f| platform::read_basic_times(&f))
        .ok();
    let orig_dacl = platform::read_dacl_descriptor(original).ok();
    let orig_attrs = platform::read_file_attributes(original).ok();
    let orig_motw = platform::read_zone_identifier(original).ok().flatten();

    platform::move_file_ex_replace(staged_path, original)
        .map_err(|move_err| map_dir_write_error(move_err, original))?;

    let mut lost = Vec::new();
    if let Some(dacl) = &orig_dacl
        && platform::write_dacl_descriptor(original, dacl).is_err()
    {
        lost.push("permissions (ACL)");
    }
    if let Some(attrs) = orig_attrs
        && platform::write_file_attributes(original, attrs).is_err()
    {
        lost.push("file attributes");
    }
    if let Some(motw) = &orig_motw
        && platform::write_zone_identifier(original, motw).is_err()
    {
        lost.push("Mark-of-the-Web");
    }
    if preserve_original_created && let Some(created) = orig_times.and_then(|t| t.created) {
        let _ = platform::set_os_timestamps(original, Some(created), None);
    }
    if lost.is_empty() {
        Ok(
            "ReplaceFileW was not supported on this drive; used fallback replacement and re-applied metadata."
                .to_owned(),
        )
    } else {
        Ok(format!(
            "ReplaceFileW was not supported on this drive; fallback replacement could not restore: {}.",
            lost.join(", ")
        ))
    }
}

fn should_try_movefileex_fallback(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        // Only fall back when ReplaceFileW itself is unsupported by the target volume/redirector —
        // never on sharing violations (file open in Word) or access denied.
        matches!(
            error.raw_os_error(),
            Some(
                1     // ERROR_INVALID_FUNCTION
                | 50  // ERROR_NOT_SUPPORTED
                | 1175 // ERROR_UNABLE_TO_REMOVE_REPLACED
                | 1176 // ERROR_UNABLE_TO_MOVE_REPLACEMENT
                | 1177 // ERROR_UNABLE_TO_MOVE_REPLACEMENT_2
            )
        )
    }
    #[cfg(not(windows))]
    {
        let _ = error;
        false
    }
}

fn is_cross_device(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
    }
    #[cfg(not(windows))]
    {
        error.kind() == io::ErrorKind::CrossesDevices
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mark_of_the_web_fields() {
        let raw = "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://mail.example.invalid/\r\nHostUrl=https://cdn.example.invalid/doc.docx\r\n";
        let motw = MarkOfTheWeb::parse(raw.to_owned());
        assert_eq!(motw.zone_id, Some(3));
        assert_eq!(
            motw.host_url.as_deref(),
            Some("https://cdn.example.invalid/doc.docx")
        );
        assert_eq!(
            motw.referrer_url.as_deref(),
            Some("https://mail.example.invalid/")
        );
    }

    #[test]
    fn validates_copy_suffixes() {
        assert!(validate_suffix("_clean").is_ok());
        assert!(validate_suffix("-scrubbed").is_ok());
        for bad in [
            "",
            "_bad\\name",
            "_bad/name",
            "_bad:name",
            "_bad*name",
            "_bad.",
            "_bad ",
            "_bad\nline",
        ] {
            assert_eq!(
                validate_suffix(bad),
                Err(AppError::InvalidSuffix),
                "{bad:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn movefileex_fallback_restores_created_dacl_attrs_and_motw() {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "metaforge-fallback-{:02x}{:02x}{:02x}{:02x}",
            bytes[0], bytes[1], bytes[2], bytes[3]
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("doc.docx");
        let staged = dir.join("doc.tmp");
        std::fs::write(&target, b"OLD").unwrap();
        std::fs::write(&staged, b"NEW").unwrap();

        let motw = "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.invalid/f.docx\r\n";
        platform::write_zone_identifier(&target, motw).unwrap();
        let attrs = platform::read_file_attributes(&target).unwrap();
        platform::write_file_attributes(&target, attrs | 0x2).unwrap(); // Hidden
        let created = std::time::UNIX_EPOCH + std::time::Duration::from_secs(978_307_200); // 2001-01-01
        platform::set_os_timestamps(&target, Some(created), None).unwrap();
        let dacl_before = platform::read_dacl_descriptor(&target).unwrap();

        let warning = replace_via_movefileex_fallback(&staged, &target, true).unwrap();
        assert!(warning.contains("fallback replacement"));
        assert_eq!(std::fs::read(&target).unwrap(), b"NEW");
        assert_eq!(
            platform::read_dacl_descriptor(&target).unwrap(),
            dacl_before
        );
        assert_ne!(platform::read_file_attributes(&target).unwrap() & 0x2, 0);
        assert_eq!(
            MarkOfTheWeb::read(&target)
                .unwrap()
                .and_then(|m| m.host_url)
                .as_deref(),
            Some("https://example.invalid/f.docx")
        );
        let times =
            platform::read_basic_times(&platform::open_attributes_only(&target).unwrap()).unwrap();
        assert_eq!(times.created, Some(created));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
