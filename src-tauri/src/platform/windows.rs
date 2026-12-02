//! Win32 calls. This is the only module allowed to use `unsafe`; every block states what it relies on.
#![allow(unsafe_code)]

use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Child;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileBasicInfo, FileIdInfo,
    GetFileInformationByHandle, GetFileInformationByHandleEx, GetShortPathNameW,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

use super::FileIdentity;

/// Process creation flag that stops a console window flashing up when a GUI app starts a console program.
pub const CREATE_NO_WINDOW: u32 = windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// Opens a file for attribute access only (no data access, so the last-access time is unaffected)
/// and with full sharing, so Word or Excel can keep the file open and still save it.
pub fn open_attributes_only(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
}

/// Reads the 64-bit volume serial and 128-bit file id (FileIdInfo, which ReFS needs), falling back to the
/// 32-bit serial and 64-bit file index on file systems that do not support FileIdInfo.
pub fn read_identity(file: &File) -> io::Result<FileIdentity> {
    let handle = file.as_raw_handle() as HANDLE;

    // SAFETY: `handle` is a valid open handle owned by `file` for the duration of the call; FILE_ID_INFO is a
    // plain C struct for which all-zero bytes are valid, and the size passed matches the buffer.
    let mut id_info: FILE_ID_INFO = unsafe { zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut id_info).cast::<c_void>(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok != 0 {
        return Ok(FileIdentity {
            volume: id_info.VolumeSerialNumber,
            file: id_info.FileId.Identifier,
        });
    }

    // SAFETY: as above; BY_HANDLE_FILE_INFORMATION is a plain C struct and the pointer is to a local.
    let mut basic: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    if unsafe { GetFileInformationByHandle(handle, &raw mut basic) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u64::from(basic.nFileIndexHigh) << 32) | u64::from(basic.nFileIndexLow);
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&index.to_le_bytes());
    Ok(FileIdentity {
        volume: u64::from(basic.dwVolumeSerialNumber),
        file: id,
    })
}

/// NTFS change time (FILETIME ticks): updated by any write or metadata change, including a timestamp edit,
/// and not settable through the ordinary SetFileTime path. Reading a file does not change it.
pub fn read_change_time(file: &File) -> io::Result<i64> {
    // SAFETY: valid handle owned by `file`; FILE_BASIC_INFO is a plain C struct and the size matches.
    let mut basic: FILE_BASIC_INFO = unsafe { zeroed() };
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as HANDLE,
            FileBasicInfo,
            (&raw mut basic).cast::<c_void>(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(basic.ChangeTime)
}

/// Returns a form of `path` made only of ASCII characters, for programs that use ANSI Windows APIs.
///
/// The bundled ExifTool launcher locates Perl with ANSI calls, so it fails when its folder name has characters
/// outside the system code page (tested: a Cyrillic or Chinese folder on code page 1252). The 8.3 short name
/// avoids that. Some volumes do not create short names; then this returns `None`.
pub fn ascii_path(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().to_string_lossy().is_ascii() {
        return Some(path.to_path_buf());
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buffer = vec![0u16; 1024];
    loop {
        // SAFETY: `wide` is NUL-terminated; `buffer` is writable for the length passed.
        let written =
            unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) }
                as usize;
        if written == 0 {
            return None;
        }
        if written < buffer.len() {
            let short = PathBuf::from(OsString::from_wide(&buffer[..written]));
            return short
                .as_os_str()
                .to_string_lossy()
                .is_ascii()
                .then_some(short);
        }
        // Too small: `written` is the required size including the terminator.
        buffer.resize(written, 0);
    }
}

/// A Windows job object that kills every process in it when MetaForge drops it or exits for any reason,
/// crashes included, so no ExifTool process outlives the app holding file handles (W4).
pub struct KillOnCloseJob(OwnedHandle);

impl KillOnCloseJob {
    pub fn new() -> io::Result<Self> {
        // SAFETY: null security attributes and a null name are documented as valid for an anonymous job.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a freshly created handle that nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };

        // SAFETY: zeroed is a valid initial state for this C struct; the pointer and size describe it exactly.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw_handle() as HANDLE,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast::<c_void>(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(job))
    }

    /// Puts `child` in the job. A process the child started before this call is not covered; M5 confirms
    /// whether the ExifTool launcher starts one and, if so, switches to creating the child suspended.
    pub fn assign(&self, child: &Child) -> io::Result<()> {
        // SAFETY: both handles are valid and owned for the duration of the call.
        let ok = unsafe {
            AssignProcessToJobObject(
                self.0.as_raw_handle() as HANDLE,
                child.as_raw_handle() as HANDLE,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}
