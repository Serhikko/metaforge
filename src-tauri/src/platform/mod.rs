//! Operating-system specifics: file identity and child-process containment.
//!
//! Windows is the v1 target; the Unix module keeps the crate compiling for the v1.1 ports (ADR-005).

use std::path::Path;
use std::time::SystemTime;

use crate::error::AppError;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    CREATE_NO_WINDOW, KillOnCloseJob, ascii_path, open_attributes_only, read_change_time,
    read_identity,
};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{KillOnCloseJob, ascii_path, open_attributes_only, read_change_time, read_identity};

/// Identifies a file independently of its path: the volume plus the file system's own file id.
///
/// On NTFS and ReFS a file that is deleted and recreated gets a new id. FAT and exFAT derive the id from the
/// directory-entry position, so a recreated file can reuse it; the size, modified time and change time in
/// [`Snapshot`] still catch most such cases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub volume: u64,
    pub file: [u8; 16],
}

impl FileIdentity {
    /// Some redirectors and virtual file systems report no file id at all.
    pub fn is_known(&self) -> bool {
        self.file != [0; 16]
    }
}

/// What MetaForge recorded about a file when it was added, and re-checks before every use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub identity: FileIdentity,
    pub size: u64,
    pub modified: SystemTime,
    /// Opaque change-time token (NTFS change time on Windows, ctime on Unix).
    pub changed: i64,
}

/// Reads a file's identity, size, modified time and change time without reading its contents, so the
/// last-access time is not touched (N5), and with full sharing so Office is never blocked from saving.
pub fn snapshot(path: &Path) -> Result<Snapshot, AppError> {
    // Following std::fs::metadata semantics (symlinks resolved), reject anything that is not a file.
    let kind = std::fs::metadata(path)?;
    if kind.is_dir() {
        return Err(AppError::IsDirectory);
    }
    if !kind.is_file() {
        return Err(AppError::NotARegularFile);
    }
    let file = open_attributes_only(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(AppError::NotARegularFile);
    }
    Ok(Snapshot {
        identity: read_identity(&file)?,
        size: metadata.len(),
        modified: metadata.modified()?,
        changed: read_change_time(&file)?,
    })
}
