//! Operating-system specifics: file identity, no-atime reads, safe replace, volume metadata,
//! historical timezone conversion and child-process containment.
//!
//! Windows is the v1 target; the Unix module keeps the crate compiling for the v1.1 ports (ADR-005).

use std::fs::File;
use std::path::Path;
use std::time::SystemTime;

use serde::Serialize;

use crate::error::AppError;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    CREATE_NO_WINDOW, KillOnCloseJob, ascii_path, available_disk_space, is_protected_user_folder,
    local_to_utc_historical, move_file_ex_replace, open_attributes_only, open_read_no_atime,
    read_attributes_info, read_basic_times, read_change_time, read_dacl_descriptor,
    read_file_attributes, read_identity, read_zone_identifier, replace_file_w, set_os_timestamps,
    utc_to_local_historical, volume_filesystem, write_dacl_descriptor, write_file_attributes,
    write_zone_identifier,
};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{
    KillOnCloseJob, ascii_path, available_disk_space, is_protected_user_folder,
    local_to_utc_historical, move_file_ex_replace, open_attributes_only, open_read_no_atime,
    read_attributes_info, read_basic_times, read_change_time, read_dacl_descriptor,
    read_file_attributes, read_identity, read_zone_identifier, replace_file_w, set_os_timestamps,
    utc_to_local_historical, volume_filesystem, write_dacl_descriptor, write_file_attributes,
    write_zone_identifier,
};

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

/// All four OS timestamps read from a single handle without updating last-access time (N5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawOsTimes {
    pub created: Option<SystemTime>,
    pub modified: SystemTime,
    pub accessed: Option<SystemTime>,
    pub changed: Option<SystemTime>,
}

/// File attributes and hard-link count read from an open handle without triggering cloud recall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileAttributesInfo {
    pub read_only: bool,
    pub hidden: bool,
    pub system: bool,
    pub hard_link_count: u32,
    pub cloud_placeholder: bool,
    pub raw_attributes: u32,
}

/// File system type of the volume holding a file, used to select timestamp precision (N10).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VolumeFs {
    Ntfs,
    ReFs,
    Fat32,
    ExFat,
    Other(String),
    Unknown,
}

/// Civil date/time parts used for historical timezone conversions (N11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CivilDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub nanos: u32,
}

/// Reads a file's identity, size, modified time and change time from an already-open handle.
pub fn snapshot_handle(file: &File) -> Result<Snapshot, AppError> {
    let metadata = file.metadata()?;
    if metadata.is_dir() {
        return Err(AppError::IsDirectory);
    }
    if !metadata.is_file() {
        return Err(AppError::NotARegularFile);
    }
    Ok(Snapshot {
        identity: read_identity(file)?,
        size: metadata.len(),
        modified: metadata.modified()?,
        changed: read_change_time(file)?,
    })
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
    snapshot_handle(&file)
}

/// Windows FILETIME ticks (100 ns intervals since 1601-01-01T00:00:00Z) converted to `SystemTime`.
#[cfg(any(windows, test))]
pub const FILETIME_TICKS_PER_SEC: i64 = 10_000_000;
#[cfg(any(windows, test))]
pub const UNIX_EPOCH_FILETIME_SECS: i64 = 11_644_473_600;
#[cfg(any(windows, test))]
pub const UNIX_EPOCH_FILETIME_TICKS: i64 = UNIX_EPOCH_FILETIME_SECS * FILETIME_TICKS_PER_SEC;

#[cfg(any(windows, test))]
pub fn filetime_ticks_to_system_time(ticks: i64) -> Option<SystemTime> {
    if ticks <= 0 {
        return None;
    }
    let delta_ticks = ticks.checked_sub(UNIX_EPOCH_FILETIME_TICKS)?;
    let secs = delta_ticks.div_euclid(FILETIME_TICKS_PER_SEC);
    let rem_ticks = delta_ticks.rem_euclid(FILETIME_TICKS_PER_SEC) as u32;
    let nanos = rem_ticks * 100;
    if secs >= 0 {
        std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(secs as u64, nanos))
    } else {
        // Subtract whole seconds, then add sub-second nanos forward.
        let abs_secs = secs.unsigned_abs();
        std::time::UNIX_EPOCH
            .checked_sub(std::time::Duration::from_secs(abs_secs))?
            .checked_add(std::time::Duration::from_nanos(u64::from(nanos)))
    }
}

#[cfg(any(windows, test))]
pub fn system_time_to_filetime_ticks(time: SystemTime) -> Option<i64> {
    let (secs, nanos) = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => (i64::try_from(after.as_secs()).ok()?, after.subsec_nanos()),
        Err(before) => {
            let d = before.duration();
            let mut s = -i64::try_from(d.as_secs()).ok()?;
            let mut n = d.subsec_nanos();
            if n > 0 {
                s = s.checked_sub(1)?;
                n = 1_000_000_000 - n;
            }
            (s, n)
        }
    };
    let ft_secs = secs.checked_add(UNIX_EPOCH_FILETIME_SECS)?;
    let ticks = ft_secs
        .checked_mul(FILETIME_TICKS_PER_SEC)?
        .checked_add(i64::from(nanos / 100))?;
    (ticks > 0).then_some(ticks)
}
