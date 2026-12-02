//! Unix counterparts, kept compiling for the v1.1 macOS/Linux ports. Not exercised in v1 CI.

use std::fs::{File, FileTimes};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Child;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{CivilDateTime, FileAttributesInfo, FileIdentity, RawOsTimes, VolumeFs};
use crate::error::AppError;

pub fn open_attributes_only(path: &Path) -> io::Result<File> {
    File::open(path)
}

pub fn open_read_no_atime(path: &Path) -> io::Result<File> {
    File::open(path)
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
        modified: metadata.modified()?,
        accessed: metadata.accessed().ok(),
        changed,
    })
}

pub fn read_attributes_info(file: &File) -> io::Result<FileAttributesInfo> {
    let metadata = file.metadata()?;
    Ok(FileAttributesInfo {
        read_only: metadata.permissions().readonly(),
        hidden: false,
        system: false,
        hard_link_count: u32::try_from(metadata.nlink()).unwrap_or(u32::MAX),
        cloud_placeholder: false,
        raw_attributes: metadata.mode(),
    })
}

pub fn set_os_timestamps(
    path: &Path,
    _created: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> Result<(), AppError> {
    let Some(m) = modified else {
        return Ok(());
    };
    let file = File::options().write(true).open(path)?;
    file.set_times(FileTimes::new().set_modified(m))?;
    Ok(())
}

pub fn replace_file_w(target: &Path, replacement: &Path) -> io::Result<()> {
    std::fs::rename(replacement, target)
}

pub fn move_file_ex_replace(replacement: &Path, target: &Path) -> io::Result<()> {
    std::fs::rename(replacement, target)
}

pub fn read_file_attributes(path: &Path) -> io::Result<u32> {
    Ok(std::fs::metadata(path)?.mode())
}

pub fn write_file_attributes(_path: &Path, _attrs: u32) -> io::Result<()> {
    Ok(())
}

pub fn read_dacl_descriptor(_path: &Path) -> io::Result<Vec<u8>> {
    Ok(Vec::new())
}

pub fn write_dacl_descriptor(_path: &Path, _descriptor: &[u8]) -> io::Result<()> {
    Ok(())
}

pub fn read_zone_identifier(_path: &Path) -> io::Result<Option<String>> {
    Ok(None)
}

pub fn write_zone_identifier(_path: &Path, _content: &str) -> io::Result<()> {
    Ok(())
}

pub fn volume_filesystem(_path: &Path) -> VolumeFs {
    VolumeFs::Unknown
}

pub fn available_disk_space(_dir: &Path) -> io::Result<u64> {
    Ok(u64::MAX)
}

pub fn is_protected_user_folder(_path: &Path) -> bool {
    false
}

pub fn utc_to_local_historical(utc: CivilDateTime) -> Option<(CivilDateTime, i16)> {
    Some((utc, 0))
}

pub fn local_to_utc_historical(local: CivilDateTime) -> Option<(CivilDateTime, i16)> {
    Some((local, 0))
}

/// Unix programs take paths as bytes; no conversion is needed.
pub fn ascii_path(path: &Path) -> Option<std::path::PathBuf> {
    Some(path.to_path_buf())
}

/// No job objects on Unix; v1.1 will use a process group instead.
pub struct KillOnCloseJob;

impl KillOnCloseJob {
    pub fn new() -> io::Result<Self> {
        Ok(Self)
    }

    pub fn assign(&self, _child: &Child) -> io::Result<()> {
        Ok(())
    }
}
