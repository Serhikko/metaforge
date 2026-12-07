//! Operating-system specifics: file identity, no-atime reads, safe replace, volume metadata,
//! historical timezone conversion and child-process containment.
//!
//! Windows is the v1 target; the Unix module keeps the crate compiling for the v1.1 ports (ADR-005).

use std::ffi::OsString;
use std::fs::File;
use std::path::Path;
use std::time::SystemTime;

use serde::Serialize;

use crate::error::AppError;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    CREATE_NO_WINDOW, DETACHED_PROCESS, KillOnCloseJob, ascii_path,
    attributes_indicate_online_only, attributes_indicate_read_only, available_disk_space,
    classify_replace_error, controlled_folder_access, decode_path, delete_alternate_stream,
    encode_path, is_in_use, is_open_elsewhere, is_protected_user_folder, list_alternate_streams,
    local_to_utc_historical, move_file_ex_replace, move_file_no_replace, open_attributes_only,
    open_for_attribute_update, open_read_no_atime, perl_registry_settings, read_attributes_info,
    read_basic_times, read_change_time, read_dacl_descriptor, read_file_attributes, read_identity,
    read_zone_identifier, replace_file_w, set_os_timestamps, set_os_timestamps_checked,
    utc_to_local_historical, validate_os_timestamps, volume_filesystem, volume_label,
    without_read_only, write_dacl_descriptor, write_file_attributes,
    write_file_attributes_by_handle, write_zone_identifier,
};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{
    KillOnCloseJob, ascii_path, attributes_indicate_online_only, attributes_indicate_read_only,
    available_disk_space, classify_replace_error, controlled_folder_access, decode_path,
    delete_alternate_stream, encode_path, is_in_use, is_open_elsewhere, is_protected_user_folder,
    list_alternate_streams, local_to_utc_historical, move_file_ex_replace, move_file_no_replace,
    open_attributes_only, open_for_attribute_update, open_read_no_atime, perl_registry_settings,
    read_attributes_info, read_basic_times, read_change_time, read_dacl_descriptor,
    read_file_attributes, read_identity, read_zone_identifier, replace_file_w, set_os_timestamps,
    set_os_timestamps_checked, utc_to_local_historical, validate_os_timestamps, volume_filesystem,
    volume_label, without_read_only, write_dacl_descriptor, write_file_attributes,
    write_file_attributes_by_handle, write_zone_identifier,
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
/// A time the file system does not store, or stores as zero, is `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawOsTimes {
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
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
    /// The contents are marked online-only: reading them may make Windows download the file.
    pub cloud_placeholder: bool,
    /// The file carries an attribute that cloud sync providers put on the files they manage (whether or
    /// not its contents are on this disk). A mark on the file; it does not prove it is synced now.
    pub cloud_managed: bool,
    pub raw_attributes: u32,
}

/// A named data stream a file carries besides its main content (NTFS alternate data stream).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlternateStream {
    pub name: String,
    pub size: u64,
}

/// Whether Windows Controlled Folder Access is blocking writes to protected folders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderProtection {
    On,
    Off,
    Unknown,
}

/// How a failed safe-replace call left the two files, as far as its error code says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplaceFailure {
    /// The volume cannot do a safe replace at all; nothing was changed.
    Unsupported,
    /// Windows stopped part-way: the original may have been renamed aside or removed.
    PartiallyDone,
    /// One of the two files is open in another program; nothing was changed.
    Busy,
    /// Any other failure; nothing was changed.
    Other,
}

/// The result of resolving a zone-less local date and time with the time-zone rules for that date.
///
/// This is what the operating system's time-zone data says, which is not always what happened. Windows
/// keeps one set of rules per calendar year, so for a zone whose rules changed between two years it can
/// call a local time within hours of 1 January repeated or skipped although it happened exactly once.
/// Messages built on this say what Windows reports and do not assert a clock change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTimeResolution {
    /// The local time maps to exactly one instant.
    Unique {
        utc: CivilDateTime,
        offset_minutes: i16,
    },
    /// The local time maps to two instants, normally because the clocks were set back over it; this is
    /// the instant Windows picks.
    Ambiguous {
        utc: CivilDateTime,
        offset_minutes: i16,
    },
    /// No instant maps to this local time, normally because the clocks were set forward over it.
    Nonexistent,
    /// The time-zone rules could not be read.
    Unavailable,
}

/// The whole environment a bundled helper program (ExifTool, qpdf) is started with: the system folders it
/// needs to load Windows' own libraries, and `temp_dir` (an app-private folder) as its temporary folder.
/// Nothing else from MetaForge's environment reaches it, so user variables cannot change its behaviour.
pub fn child_process_env(temp_dir: &Path) -> Vec<(OsString, OsString)> {
    let mut env = Vec::new();
    #[cfg(windows)]
    {
        let system_root =
            std::env::var_os("SystemRoot").unwrap_or_else(|| OsString::from(r"C:\Windows"));
        let mut path = system_root.clone();
        path.push(r"\System32;");
        path.push(&system_root);
        env.push(("SystemRoot".into(), system_root.clone()));
        env.push(("windir".into(), system_root));
        env.push((
            "SystemDrive".into(),
            std::env::var_os("SystemDrive").unwrap_or_else(|| OsString::from("C:")),
        ));
        env.push(("PATH".into(), path));
        env.push(("TEMP".into(), temp_dir.as_os_str().to_os_string()));
        env.push(("TMP".into(), temp_dir.as_os_str().to_os_string()));
    }
    #[cfg(not(windows))]
    {
        env.push(("PATH".into(), OsString::from("/usr/bin:/bin")));
        env.push(("TMPDIR".into(), temp_dir.as_os_str().to_os_string()));
    }
    env
}

/// True when `path` is `folder` itself or lies inside it, comparing whole path components without
/// regard to letter case (so `C:\Users\student\Documents2` is not inside `...\Documents`).
pub fn path_is_within(path: &Path, folder: &Path) -> bool {
    let path = dunce::simplified(path);
    let folder = dunce::simplified(folder);
    let mut parts = path.components();
    let mut matched_any = false;
    for want in folder.components() {
        let Some(have) = parts.next() else {
            return false;
        };
        let same = have.as_os_str().to_string_lossy().to_lowercase()
            == want.as_os_str().to_string_lossy().to_lowercase();
        if !same {
            return false;
        }
        matched_any = true;
    }
    matched_any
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
