//! Same-volume temporary file staging, disk-space pre-checks, pre-replace verification hooks and
//! startup orphan-temp cleanup (T5, F2, F4, E5).

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use crate::error::AppError;
use crate::platform;

/// Extra free-space headroom required beyond the estimated output file size when staging (1 MiB).
pub const DISK_HEADROOM_BYTES: u64 = 1024 * 1024;

/// Marker embedded in every MetaForge staging file name so crash cleanup identifies only our own temps.
pub const STAGING_MARKER: &str = ".metaforge.tmp.";

/// Suffix left by ExifTool if a write is killed mid-flight (E5).
pub const EXIFTOOL_TMP_SUFFIX: &str = "_exiftool_tmp";

/// A temporary output file staged on the target volume.
///
/// Automatically deletes the staged file when dropped unless explicitly committed or disarmed, so failed
/// or cancelled operations leave no un-scrubbed temporary files behind.
pub struct StagedFile {
    path: PathBuf,
    armed: bool,
}

impl StagedFile {
    /// Checks free space on `dir`'s volume and creates a unique new staging file in `dir` with `create_new`
    /// (never overwriting or following an existing file).
    pub fn create_in(
        dir: &Path,
        name_hint: &str,
        estimated_bytes: u64,
    ) -> Result<(Self, File), AppError> {
        check_free_space(dir, estimated_bytes)?;
        let stem = sanitize_hint(name_hint);
        for _ in 0..16 {
            let token = random_hex_8()?;
            let candidate = dir.join(format!("{stem}{STAGING_MARKER}{token}"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    return Ok((
                        Self {
                            path: candidate,
                            armed: true,
                        },
                        file,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(map_dir_write_error(error, dir)),
            }
        }
        Err(AppError::Internal)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs an engine-provided integrity check on the staged output before committing (F2).
    /// Returns `AppError::VerificationFailed` if the verifier reports a failure.
    pub fn verify_with<F, E>(&self, verifier: F) -> Result<(), AppError>
    where
        F: FnOnce(&Path) -> Result<(), E>,
    {
        verifier(&self.path).map_err(|_| AppError::VerificationFailed)
    }

    /// Disarms automatic deletion on drop after the file has been moved or renamed into its final location.
    pub fn disarm(mut self) -> PathBuf {
        self.armed = false;
        self.path.clone()
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Ensures the volume containing `dir` has enough free space for `estimated_bytes` plus headroom (T5).
pub fn check_free_space(dir: &Path, estimated_bytes: u64) -> Result<(), AppError> {
    let required = estimated_bytes.saturating_add(DISK_HEADROOM_BYTES);
    match platform::available_disk_space(dir) {
        Ok(available) if available < required => Err(AppError::InsufficientDiskSpace),
        Ok(_) => Ok(()),
        // If the volume query is unsupported (e.g. a virtual share), let the actual write report any space error.
        Err(_) => Ok(()),
    }
}

/// Maps write-time permission errors in default Windows protected folders to a Controlled Folder Access hint (W9).
pub fn map_dir_write_error(error: io::Error, target_or_dir: &Path) -> AppError {
    if error.kind() == io::ErrorKind::PermissionDenied
        && platform::is_protected_user_folder(target_or_dir)
    {
        return AppError::ProtectedFolderDenied;
    }
    AppError::from(error)
}

/// Summary of stray temporary files deleted during a startup or post-error sweep.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub deleted: usize,
    pub failed: usize,
}

/// True when a file name matches MetaForge's staging pattern or ExifTool's temporary suffix.
pub fn is_orphan_temp_name(name: &str) -> bool {
    name.contains(STAGING_MARKER) || name.ends_with(EXIFTOOL_TMP_SUFFIX)
}

/// Deletes leftover `*.metaforge.tmp.*` and `*_exiftool_tmp` regular files in the given directories (W5, E5).
/// Never recurses into subdirectories and never follows symlinks.
pub fn sweep_orphan_temps(dirs: &[&Path]) -> SweepReport {
    let mut report = SweepReport::default();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            if !is_orphan_temp_name(name_str) {
                continue;
            }
            match std::fs::remove_file(entry.path()) {
                Ok(()) => report.deleted += 1,
                Err(_) => report.failed += 1,
            }
        }
    }
    report
}

fn sanitize_hint(hint: &str) -> String {
    let cleaned: String = hint
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "file".to_owned()
    } else {
        cleaned
    }
}

fn random_hex_8() -> Result<String, AppError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|_| AppError::Internal)?;
    let mut out = String::with_capacity(16);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_metaforge_and_exiftool_temp_names() {
        assert!(is_orphan_temp_name("report.metaforge.tmp.0123456789abcdef"));
        assert!(is_orphan_temp_name("photo.jpg_exiftool_tmp"));
        assert!(!is_orphan_temp_name("report.docx"));
        assert!(!is_orphan_temp_name("metaforge.tmp"));
        assert!(!is_orphan_temp_name("photo.jpg_original"));
    }

    #[test]
    fn sanitizes_staging_hint() {
        assert_eq!(sanitize_hint("my report (final).docx"), "myreportfinaldocx");
        assert_eq!(sanitize_hint("..."), "file");
    }
}
