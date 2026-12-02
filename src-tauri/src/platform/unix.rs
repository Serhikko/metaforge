//! Unix counterparts, kept compiling for the v1.1 macOS/Linux ports. Not exercised in v1 CI.

use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Child;

use super::FileIdentity;

pub fn open_attributes_only(path: &Path) -> io::Result<File> {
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
