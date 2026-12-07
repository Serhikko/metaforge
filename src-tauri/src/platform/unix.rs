//! Unix counterparts, kept in step with the Windows module for the v1.1 macOS/Linux ports.
//! Not compiled or exercised in v1 CI: every signature here mirrors `windows.rs` by hand.

use std::ffi::OsStr;
use std::fs::{File, FileTimes};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{
    AlternateStream, CivilDateTime, FileAttributesInfo, FileIdentity, FolderProtection,
    LocalTimeResolution, RawOsTimes, ReplaceFailure, VolumeFs,
};
use crate::error::AppError;

pub fn open_attributes_only(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub fn open_for_attribute_update(path: &Path) -> io::Result<File> {
    File::open(path)
}

/// No per-handle access-time switch here yet, so the protection flag is always `false`.
pub fn open_read_no_atime(path: &Path) -> io::Result<(File, bool)> {
    Ok((File::open(path)?, false))
}

pub fn is_in_use(_path: &Path) -> bool {
    false
}

pub fn is_open_elsewhere(_path: &Path) -> bool {
    false
}

pub fn read_identity(file: &File) -> io::Result<FileIdentity> {
    let metadata = file.metadata()?;
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&metadata.ino().to_le_bytes());
    Ok(FileIdentity {
        volume: metadata.dev(),
        file: id,
    })
}

pub fn read_change_time(file: &File) -> io::Result<i64> {
    let metadata = file.metadata()?;
    Ok(metadata
        .ctime()
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.ctime_nsec()))
}

pub fn read_basic_times(file: &File) -> io::Result<RawOsTimes> {
    let metadata = file.metadata()?;
    let ctime_secs = metadata.ctime();
    let changed = if ctime_secs >= 0 {
        UNIX_EPOCH.checked_add(Duration::new(
            ctime_secs as u64,
            u32::try_from(metadata.ctime_nsec()).unwrap_or(0),
        ))
    } else {
        None
    };
    Ok(RawOsTimes {
        created: metadata.created().ok(),
        modified: metadata.modified().ok(),
        accessed: metadata.accessed().ok(),
        changed,
    })
}

pub fn attributes_indicate_online_only(_attrs: u32) -> bool {
    false
}

pub fn without_read_only(attrs: u32) -> u32 {
    attrs
}

/// `attrs` is the file's mode here: read-only when nobody may write it.
pub fn attributes_indicate_read_only(attrs: u32) -> bool {
    attrs & 0o222 == 0
}

pub fn read_attributes_info(file: &File) -> io::Result<FileAttributesInfo> {
    let metadata = file.metadata()?;
    Ok(FileAttributesInfo {
        read_only: metadata.permissions().readonly(),
        hidden: false,
        system: false,
        hard_link_count: u32::try_from(metadata.nlink()).unwrap_or(u32::MAX),
        cloud_placeholder: false,
        cloud_managed: false,
        raw_attributes: metadata.mode(),
    })
}

pub fn validate_os_timestamps(
    _created: Option<SystemTime>,
    _modified: Option<SystemTime>,
) -> Result<(), AppError> {
    Ok(())
}

pub fn set_os_timestamps(
    path: &Path,
    _created: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> Result<RawOsTimes, AppError> {
    if let Some(modified) = modified {
        let file = File::options().write(true).open(path)?;
        file.set_times(FileTimes::new().set_modified(modified))?;
    }
    Ok(read_basic_times(&File::open(path)?)?)
}

pub fn set_os_timestamps_checked(
    path: &Path,
    check: impl FnOnce(&File) -> Result<(), AppError>,
    _created: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> Result<(RawOsTimes, super::Snapshot), AppError> {
    let file = File::options().write(true).open(path)?;
    check(&file)?;
    if let Some(modified) = modified {
        file.set_times(FileTimes::new().set_modified(modified))?;
    }
    Ok((read_basic_times(&file)?, super::snapshot_handle(&file)?))
}

pub fn replace_file_w(target: &Path, replacement: &Path) -> io::Result<()> {
    std::fs::rename(replacement, target)
}

pub fn classify_replace_error(_error: &io::Error) -> ReplaceFailure {
    ReplaceFailure::Other
}

pub fn move_file_ex_replace(replacement: &Path, target: &Path) -> io::Result<()> {
    std::fs::rename(replacement, target)
}

/// A hard link fails if the new name exists, which makes the move safe against overwriting.
pub fn move_file_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::hard_link(from, to)?;
    std::fs::remove_file(from)
}

pub fn read_file_attributes(path: &Path) -> io::Result<u32> {
    Ok(std::fs::metadata(path)?.mode())
}

pub fn write_file_attributes(_path: &Path, _attrs: u32) -> io::Result<()> {
    Ok(())
}

pub fn write_file_attributes_by_handle(_file: &File, _attrs: u32) -> io::Result<()> {
    Ok(())
}

pub fn list_alternate_streams(_file: &File) -> io::Result<Vec<AlternateStream>> {
    Ok(Vec::new())
}

/// There are no named data streams to delete here: none is ever listed.
pub fn delete_alternate_stream(
    _path: &Path,
    _name: &str,
    _identity: FileIdentity,
) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

pub fn read_dacl_descriptor(_path: &Path) -> io::Result<Vec<u8>> {
    Ok(Vec::new())
}

pub fn write_dacl_descriptor(_path: &Path, _descriptor: &[u8]) -> io::Result<()> {
    Ok(())
}

pub fn read_zone_identifier(_path: &Path) -> io::Result<Option<Vec<u8>>> {
    Ok(None)
}

pub fn write_zone_identifier(_path: &Path, _content: &[u8]) -> io::Result<()> {
    Ok(())
}

pub fn volume_filesystem(_path: &Path) -> VolumeFs {
    VolumeFs::Unknown
}

pub fn volume_label(_path: &Path) -> Option<String> {
    None
}

pub fn available_disk_space(_dir: &Path) -> io::Result<u64> {
    Ok(u64::MAX)
}

pub fn is_protected_user_folder(_path: &Path) -> bool {
    false
}

pub fn controlled_folder_access() -> FolderProtection {
    FolderProtection::Off
}

pub fn encode_path(path: &Path) -> Vec<u8> {
    path.as_os_str().as_bytes().to_vec()
}

pub fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    Some(PathBuf::from(OsStr::from_bytes(bytes)))
}

pub fn utc_to_local_historical(utc: CivilDateTime) -> Option<(CivilDateTime, i16)> {
    Some((utc, 0))
}

pub fn local_to_utc_historical(local: CivilDateTime) -> LocalTimeResolution {
    LocalTimeResolution::Unique {
        utc: local,
        offset_minutes: 0,
    }
}

/// Unix programs take paths as bytes; no conversion is needed.
pub fn ascii_path(path: &Path) -> Option<PathBuf> {
    Some(path.to_path_buf())
}

/// Only Windows Perl reads settings from the registry.
pub fn perl_registry_settings() -> Vec<String> {
    Vec::new()
}

/// No job objects on Unix; v1.1 will use a process group instead.
pub struct KillOnCloseJob;

impl KillOnCloseJob {
    pub fn new() -> io::Result<Self> {
        Ok(Self)
    }

    pub fn with_process_memory_limit(_bytes: usize) -> io::Result<Self> {
        Ok(Self)
    }

    pub fn single_process(_process_memory_limit: Option<usize>) -> io::Result<Self> {
        Ok(Self)
    }

    pub fn assign(&self, _child: &Child) -> io::Result<()> {
        Ok(())
    }
}
