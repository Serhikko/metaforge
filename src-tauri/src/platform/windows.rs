//! Win32 calls. This is the only module allowed to use `unsafe`; every block states what it relies on.
#![allow(unsafe_code)]

use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::SystemTime;

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION,
    ERROR_INVALID_NAME, ERROR_INVALID_PARAMETER, ERROR_LOCK_VIOLATION, ERROR_MORE_DATA,
    ERROR_NOT_SUPPORTED, ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_SUCCESS,
    ERROR_UNABLE_TO_MOVE_REPLACEMENT, ERROR_UNABLE_TO_MOVE_REPLACEMENT_2, ERROR_USER_MAPPED_FILE,
    ERROR_WRITE_PROTECT, FILETIME, HANDLE, SYSTEMTIME,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetFileSecurityW, SECURITY_DESCRIPTOR, SetFileSecurityW,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_ATTRIBUTE_SYSTEM,
    FILE_ATTRIBUTE_UNPINNED, FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_ID_INFO,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FileBasicInfo, FileDispositionInfo, FileIdInfo, FileStreamInfo,
    GetDiskFreeSpaceExW, GetFileAttributesW, GetFileInformationByHandle,
    GetFileInformationByHandleEx, GetShortPathNameW, GetVolumeInformationW, GetVolumePathNameW,
    INVALID_FILE_ATTRIBUTES, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    REPLACEFILE_WRITE_THROUGH, ReplaceFileW, SetFileAttributesW, SetFileInformationByHandle,
    SetFileTime,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, RRF_RT_REG_DWORD, RegCloseKey,
    RegEnumValueW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation,
    SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_ID_INVALID, TzSpecificLocalTimeToSystemTimeEx,
};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Favorites, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
};
use windows_sys::core::GUID;

use super::{
    AlternateStream, CivilDateTime, FileAttributesInfo, FileIdentity, FolderProtection,
    LocalTimeResolution, RawOsTimes, ReplaceFailure, VolumeFs, filetime_ticks_to_system_time,
    path_is_within, system_time_to_filetime_ticks,
};
use crate::error::AppError;

/// Process creation flag that stops a console window flashing up when a GUI app starts a console program.
pub const CREATE_NO_WINDOW: u32 = windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// Process creation flag that starts a console program with no console at all, so Windows starts no
/// console host (conhost.exe) for it either: ExifTool then runs as a single process.
pub const DETACHED_PROCESS: u32 = windows_sys::Win32::System::Threading::DETACHED_PROCESS;

/// Cap for reading `Zone.Identifier` alternate data streams so a hostile stream cannot exhaust memory.
const MAX_ZONE_IDENTIFIER_BYTES: u64 = 64 * 1024;

/// Sharing that never blocks another program from reading, saving, renaming or deleting the file.
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// Attributes by which Windows marks a file's contents as not on this disk, so that reading them may
/// start a download or a recall from remote storage. They are a mark, not a measurement:
/// `FILE_ATTRIBUTE_OFFLINE` can be set by hand. The mark is reason enough to ask before opening.
/// `FILE_ATTRIBUTE_UNPINNED` is deliberately absent: it marks a file that may be freed later, while its
/// contents are still stored locally.
const ONLINE_ONLY_ATTRIBUTES: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN;

/// Attributes that cloud sync providers put on the files they manage, whether or not the contents are
/// on this disk. They are ordinary attribute bits: the pinned and unpinned ones can be set by hand and
/// stay on a file that is copied or renamed (measured), so they are a mark on the file and no proof
/// that it is being synced where it is.
const CLOUD_MANAGED_ATTRIBUTES: u32 = FILE_ATTRIBUTE_PINNED
    | FILE_ATTRIBUTE_UNPINNED
    | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    | FILE_ATTRIBUTE_RECALL_ON_OPEN;

/// Paths this long or longer get the `\\?\` prefix before a raw Win32 call (the same rule std applies).
const VERBATIM_FROM_LEN: usize = 248;

/// Documented Win32 sentinel passed to `SetFileTime` for `LastAccessTime` to prevent reads through this
/// handle from updating the file's last-access timestamp (N5).
static DO_NOT_UPDATE_ACCESS_TIME: FILETIME = FILETIME {
    dwLowDateTime: u32::MAX,
    dwHighDateTime: u32::MAX,
};

fn wide_null(os: &OsStr) -> Vec<u16> {
    os.encode_wide().chain(Some(0)).collect()
}

fn has_device_prefix(wide: &[u16]) -> bool {
    let sep = u16::from(b'\\');
    wide.len() >= 4
        && wide[0] == sep
        && wide[1] == sep
        && (wide[2] == u16::from(b'?') || wide[2] == u16::from(b'.'))
        && wide[3] == sep
}

/// Converts a path for a raw Win32 call, NUL-terminated.
///
/// The app does not opt in to long paths system-wide, so raw calls stop working at `MAX_PATH` while std's
/// own calls keep working. Long paths are therefore made absolute and given the `\\?\` (or `\\?\UNC\`)
/// prefix, exactly as std does for the calls it makes.
fn wide_path(path: &Path) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path contains a NUL character",
        ));
    }
    if wide.len() >= VERBATIM_FROM_LEN && !has_device_prefix(&wide) {
        let absolute = std::path::absolute(path)?;
        let full: Vec<u16> = absolute.as_os_str().encode_wide().collect();
        let sep = u16::from(b'\\');
        wide = if has_device_prefix(&full) {
            full
        } else if full.len() >= 2 && full[0] == sep && full[1] == sep {
            r"\\?\UNC\"
                .encode_utf16()
                .chain(full[2..].iter().copied())
                .collect()
        } else if full.len() >= 3 && full[1] == u16::from(b':') && full[2] == sep {
            r"\\?\".encode_utf16().chain(full).collect()
        } else {
            full
        };
    }
    wide.push(0);
    Ok(wide)
}

fn is_sharing_code(code: u32) -> bool {
    matches!(
        code,
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_USER_MAPPED_FILE
    )
}

/// Opens a file for attribute access only (no data access, so the last-access time is unaffected)
/// and with full sharing, so Word or Excel can keep the file open and still save it.
pub fn open_attributes_only(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(path)
}

/// Opens a file so its attributes can be read and changed through the handle, with full sharing.
/// The handle keeps pointing at the same file even if it is renamed or replaced under its name.
pub fn open_for_attribute_update(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(path)
}

/// Opens a file for reading with full sharing and asks Windows not to update the last-access time for
/// reads through the handle (N5, F6).
///
/// The flag says whether that protection is active. It is not when the caller may not change attributes
/// (for example on a restricted share or write-protected media); the file is then opened for plain
/// reading so inspection still works, and callers must not claim the access time was left alone.
pub fn open_read_no_atime(path: &Path) -> io::Result<(File, bool)> {
    match OpenOptions::new()
        .access_mode(FILE_READ_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(path)
    {
        Ok(file) => {
            // SAFETY: `file` owns a valid open handle with `FILE_WRITE_ATTRIBUTES`; passing the documented
            // (-1, -1) FILETIME sentinel disables last-access updates for reads through this handle.
            let protected = unsafe {
                SetFileTime(
                    file.as_raw_handle() as HANDLE,
                    std::ptr::null(),
                    &raw const DO_NOT_UPDATE_ACCESS_TIME,
                    std::ptr::null(),
                )
            } != 0;
            Ok((file, protected))
        }
        Err(error)
            if error.kind() == io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(ERROR_WRITE_PROTECT as i32) =>
        {
            let file = OpenOptions::new()
                .access_mode(FILE_READ_DATA | FILE_READ_ATTRIBUTES)
                .share_mode(SHARE_ALL)
                .open(path)?;
            Ok((file, false))
        }
        Err(error) => Err(error),
    }
}

/// True when another program holds the file open without allowing others to delete or rename it. That is
/// what makes `ReplaceFileW` fail with a sharing violation.
///
/// Asks for delete access (which changes nothing by itself) while sharing everything: that open fails
/// with a sharing violation exactly when some other handle does not share delete.
pub fn is_in_use(path: &Path) -> bool {
    match OpenOptions::new()
        .access_mode(DELETE)
        .share_mode(SHARE_ALL)
        .open(path)
    {
        Ok(_) => false,
        Err(error) => error
            .raw_os_error()
            .is_some_and(|code| is_sharing_code(code as u32)),
    }
}

/// True when some other handle has the file open for reading, writing or deleting, however generously it
/// shares. `MoveFileExW` cannot replace such a file and reports plain "access denied", so this is how
/// that case is told apart from a real permission problem.
///
/// Asks to read while sharing nothing, which fails with a sharing violation if any such handle exists.
/// A handle that was opened only for attributes is not seen. Nothing is read through the probe.
pub fn is_open_elsewhere(path: &Path) -> bool {
    match OpenOptions::new()
        .access_mode(FILE_READ_DATA)
        .share_mode(0)
        .open(path)
    {
        Ok(_) => false,
        Err(error) => error
            .raw_os_error()
            .is_some_and(|code| is_sharing_code(code as u32)),
    }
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

fn query_basic_info(file: &File) -> io::Result<FILE_BASIC_INFO> {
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
    Ok(basic)
}

/// NTFS change time (FILETIME ticks): updated by any write or metadata change, including a timestamp edit,
/// and not settable through the ordinary SetFileTime path. Reading a file does not change it.
pub fn read_change_time(file: &File) -> io::Result<i64> {
    Ok(query_basic_info(file)?.ChangeTime)
}

/// Reads all four NTFS timestamps (Created, Modified, Accessed, Changed) at 100 ns precision.
/// A time the file system does not store, or stores as zero, is reported as `None`.
pub fn read_basic_times(file: &File) -> io::Result<RawOsTimes> {
    let basic = query_basic_info(file)?;
    Ok(RawOsTimes {
        created: filetime_ticks_to_system_time(basic.CreationTime),
        modified: filetime_ticks_to_system_time(basic.LastWriteTime),
        accessed: filetime_ticks_to_system_time(basic.LastAccessTime),
        changed: filetime_ticks_to_system_time(basic.ChangeTime),
    })
}

/// True when the attributes mark the file's contents as online-only, so that reading them may start a
/// download.
pub fn attributes_indicate_online_only(attrs: u32) -> bool {
    (attrs & ONLINE_ONLY_ATTRIBUTES) != 0
}

/// The same attributes with the Read-only bit cleared.
pub fn without_read_only(attrs: u32) -> u32 {
    attrs & !FILE_ATTRIBUTE_READONLY
}

/// True when the attributes mark the file read-only.
pub fn attributes_indicate_read_only(attrs: u32) -> bool {
    (attrs & FILE_ATTRIBUTE_READONLY) != 0
}

/// Reads attributes, hard-link count and cloud flags from an open handle.
pub fn read_attributes_info(file: &File) -> io::Result<FileAttributesInfo> {
    // SAFETY: valid handle owned by `file`; BY_HANDLE_FILE_INFORMATION is a plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let attrs = info.dwFileAttributes;
    Ok(FileAttributesInfo {
        read_only: (attrs & FILE_ATTRIBUTE_READONLY) != 0,
        hidden: (attrs & FILE_ATTRIBUTE_HIDDEN) != 0,
        system: (attrs & FILE_ATTRIBUTE_SYSTEM) != 0,
        hard_link_count: info.nNumberOfLinks,
        cloud_placeholder: attributes_indicate_online_only(attrs),
        cloud_managed: (attrs & CLOUD_MANAGED_ATTRIBUTES) != 0,
        raw_attributes: attrs,
    })
}

/// Checks that the requested times can be stored at all, before anything on disk is changed.
pub fn validate_os_timestamps(
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> Result<(), AppError> {
    for time in [created, modified].into_iter().flatten() {
        if system_time_to_filetime_ticks(time).is_none() {
            return Err(AppError::InvalidTimestamp);
        }
    }
    Ok(())
}

/// Sets OS Created and/or Modified timestamps through an attributes-only handle with full sharing (N7),
/// then reads back through the same handle what the file system actually stored.
///
/// Works on read-only files without clearing the attribute. A file system may store a coarser value than
/// requested (FAT keeps 2-second Modified times), so callers report the returned times, not the request.
pub fn set_os_timestamps(
    path: &Path,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> Result<RawOsTimes, AppError> {
    validate_os_timestamps(created, modified)?;
    if created.is_none() && modified.is_none() {
        return Ok(read_basic_times(&open_attributes_only(path)?)?);
    }
    set_os_timestamps_checked(path, |_| Ok(()), created, modified).map(|(times, _)| times)
}

/// As [`set_os_timestamps`], but nothing is set unless `check` accepts the handle the times are set
/// through (that it is still the file the caller means: a path can lead to another file by then). Also
/// returns the file's snapshot through that handle afterwards, so the caller can tell its own change from
/// a later one by another program.
pub fn set_os_timestamps_checked(
    path: &Path,
    check: impl FnOnce(&File) -> Result<(), AppError>,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> Result<(RawOsTimes, super::Snapshot), AppError> {
    validate_os_timestamps(created, modified)?;
    let file = open_for_attribute_update(path)?;
    check(&file)?;
    if created.is_some() || modified.is_some() {
        let mut times = FileTimes::new();
        if let Some(created) = created {
            times = times.set_created(created);
        }
        if let Some(modified) = modified {
            times = times.set_modified(modified);
        }
        file.set_times(times).map_err(|error| {
            // The file system rejected the value itself (FAT stores only 1980 to 2107).
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                AppError::InvalidTimestamp
            } else {
                AppError::from(error)
            }
        })?;
    }
    Ok((read_basic_times(&file)?, super::snapshot_handle(&file)?))
}

/// Replaces `target` with `replacement` via `ReplaceFileW`, which keeps the target's Created time,
/// permissions, attributes and named data streams.
///
/// No backup name is passed: a backup would be an un-cleaned copy of the document left beside it
/// (ADR-004). `REPLACEFILE_WRITE_THROUGH` is passed although the documentation calls the flag "not
/// supported", so durability does not depend on it: the staged file is flushed to disk before this call.
pub fn replace_file_w(target: &Path, replacement: &Path) -> io::Result<()> {
    let target_w = wide_path(target)?;
    let replacement_w = wide_path(replacement)?;
    // SAFETY: both pointers are valid NUL-terminated UTF-16 paths; unused optional parameters are null.
    let ok = unsafe {
        ReplaceFileW(
            target_w.as_ptr(),
            replacement_w.as_ptr(),
            std::ptr::null(),
            REPLACEFILE_WRITE_THROUGH,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// How a failed [`replace_file_w`] left things, judged from its error code alone.
pub fn classify_replace_error(error: &io::Error) -> ReplaceFailure {
    match error.raw_os_error().map(|code| code as u32) {
        Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => ReplaceFailure::Unsupported,
        Some(ERROR_UNABLE_TO_MOVE_REPLACEMENT | ERROR_UNABLE_TO_MOVE_REPLACEMENT_2) => {
            ReplaceFailure::PartiallyDone
        }
        Some(code) if is_sharing_code(code) => ReplaceFailure::Busy,
        _ => ReplaceFailure::Other,
    }
}

fn move_file_ex(from: &Path, to: &Path, flags: u32) -> io::Result<()> {
    let from_w = wide_path(from)?;
    let to_w = wide_path(to)?;
    // SAFETY: both pointers are valid NUL-terminated UTF-16 paths.
    if unsafe { MoveFileExW(from_w.as_ptr(), to_w.as_ptr(), flags) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Moves `replacement` onto `target` on the same volume, replacing `target` if it exists
/// (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`).
pub fn move_file_ex_replace(replacement: &Path, target: &Path) -> io::Result<()> {
    move_file_ex(
        replacement,
        target,
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
    )
}

/// Moves `from` to `to` on the same volume and fails with `AlreadyExists` if `to` exists, so a file
/// another program created in the meantime is never overwritten. Fails across volumes.
pub fn move_file_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    move_file_ex(from, to, MOVEFILE_WRITE_THROUGH)
}

pub fn read_file_attributes(path: &Path) -> io::Result<u32> {
    let wide = wide_path(path)?;
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        Err(io::Error::last_os_error())
    } else {
        Ok(attrs)
    }
}

pub fn write_file_attributes(path: &Path, attrs: u32) -> io::Result<()> {
    let wide = wide_path(path)?;
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
    if unsafe { SetFileAttributesW(wide.as_ptr(), attrs) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Sets the attributes of the file behind an open handle (opened with [`open_for_attribute_update`]),
/// leaving its timestamps alone. Unlike the path form, this still reaches the same file after it was
/// renamed or replaced under its old name.
pub fn write_file_attributes_by_handle(file: &File, attrs: u32) -> io::Result<()> {
    // SAFETY: FILE_BASIC_INFO is a plain C struct for which all-zero bytes are valid.
    let mut info: FILE_BASIC_INFO = unsafe { zeroed() };
    // Zero times mean "leave unchanged"; zero attributes would mean the same, so use NORMAL for "none".
    info.FileAttributes = if attrs == 0 {
        FILE_ATTRIBUTE_NORMAL
    } else {
        attrs
    };
    // SAFETY: valid handle owned by `file`; the pointer and size describe `info` exactly.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as HANDLE,
            FileBasicInfo,
            (&raw const info).cast::<c_void>(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Lists the named data streams a file carries besides its main content (for example `Zone.Identifier`).
/// File systems without streams (FAT, exFAT, most network shares) report none.
pub fn list_alternate_streams(file: &File) -> io::Result<Vec<AlternateStream>> {
    const MAX_WORDS: usize = 128 * 1024; // 1 MiB of stream records is far beyond any real file
    let handle = file.as_raw_handle() as HANDLE;
    let mut words = 512usize;
    loop {
        // u64 elements give the 8-byte alignment FILE_STREAM_INFO needs.
        let mut buffer = vec![0u64; words];
        let byte_len = words * size_of::<u64>();
        // SAFETY: valid handle owned by `file`; `buffer` is writable for `byte_len` bytes.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileStreamInfo,
                buffer.as_mut_ptr().cast::<c_void>(),
                byte_len as u32,
            )
        };
        if ok != 0 {
            let bytes: Vec<u8> = buffer.iter().flat_map(|word| word.to_ne_bytes()).collect();
            return Ok(parse_stream_records(&bytes));
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_MORE_DATA) if words < MAX_WORDS => words *= 4,
            Some(
                ERROR_HANDLE_EOF
                | ERROR_INVALID_PARAMETER
                | ERROR_INVALID_FUNCTION
                | ERROR_NOT_SUPPORTED,
            ) => return Ok(Vec::new()),
            _ => return Err(error),
        }
    }
}

/// Deletes the named data stream `name` of the file at `path`, only if that file is `identity`: the stream
/// is opened by its full name (`path:name:$DATA`) with delete access, its file's identity is read on that
/// handle, and only then is the stream marked for deletion through the same handle, so a file put in
/// `path`'s place in the meantime keeps its streams. A name that is empty (the file's own content) or that
/// holds a colon or a NUL is refused.
pub fn delete_alternate_stream(path: &Path, name: &str, identity: FileIdentity) -> io::Result<()> {
    if name.is_empty() || name.contains([':', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not the name of a named data stream",
        ));
    }
    let mut full = path.as_os_str().to_os_string();
    full.push(":");
    full.push(name);
    full.push(":$DATA");
    let stream = OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .open(PathBuf::from(full))?;
    if read_identity(&stream)? != identity {
        return Err(io::Error::other(
            "another file has taken this name since it was saved",
        ));
    }
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: valid handle owned by `stream`, opened with DELETE access; the pointer and size describe
    // `info` exactly. Marking a named stream's handle deletes that stream only, when the handle closes.
    let ok = unsafe {
        SetFileInformationByHandle(
            stream.as_raw_handle() as HANDLE,
            FileDispositionInfo,
            (&raw const info).cast::<c_void>(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Decodes a chain of `FILE_STREAM_INFO` records with bounds-checked reads: `NextEntryOffset: u32`,
/// `StreamNameLength: u32` (bytes), `StreamSize: i64`, `StreamAllocationSize: i64`, then the UTF-16 name.
fn parse_stream_records(bytes: &[u8]) -> Vec<AlternateStream> {
    const NAME_OFFSET: usize = 24;
    let read_u32 = |at: usize| -> Option<u32> {
        Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    let mut streams = Vec::new();
    let mut offset = 0usize;
    while let (Some(next), Some(name_len), Some(size_bytes)) = (
        read_u32(offset),
        read_u32(offset + 4),
        bytes.get(offset + 8..offset + 16),
    ) {
        let size = <[u8; 8]>::try_from(size_bytes).map_or(0, i64::from_ne_bytes);
        let name_start = offset + NAME_OFFSET;
        let Some(name_bytes) = bytes.get(name_start..name_start + name_len as usize) else {
            break;
        };
        let units: Vec<u16> = name_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_ne_bytes(*pair))
            .collect();
        // Names look like ":Zone.Identifier:$DATA"; the main content is "::$DATA".
        let full = String::from_utf16_lossy(&units);
        let name = full.strip_prefix(':').unwrap_or(&full);
        let name = name.strip_suffix(":$DATA").unwrap_or(name);
        if !name.is_empty() {
            streams.push(AlternateStream {
                name: name.to_owned(),
                size: u64::try_from(size).unwrap_or(0),
            });
        }
        if next == 0 {
            break;
        }
        offset += next as usize;
    }
    streams
}

/// Reads the self-relative DACL security descriptor bytes of `path` (used for the `MoveFileEx` fallback).
pub fn read_dacl_descriptor(path: &Path) -> io::Result<Vec<u8>> {
    let wide = wide_path(path)?;
    let mut needed: u32 = 0;
    // SAFETY: querying required buffer size with null output pointer is documented for GetFileSecurityW.
    let ok = unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            0,
            &raw mut needed,
        )
    };
    if ok != 0 {
        return Ok(Vec::new());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || needed == 0 {
        return Err(err);
    }
    // Allocate as u64-aligned words so the buffer satisfies SECURITY_DESCRIPTOR alignment.
    let mut buf = vec![0u8; needed as usize];
    let mut written: u32 = 0;
    // SAFETY: `wide` is NUL-terminated; `buf` is writable for `needed` bytes.
    let ok = unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            DACL_SECURITY_INFORMATION,
            buf.as_mut_ptr().cast::<c_void>(),
            needed,
            &raw mut written,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(buf)
}

/// Applies a previously captured self-relative DACL security descriptor onto `path`.
pub fn write_dacl_descriptor(path: &Path, descriptor: &[u8]) -> io::Result<()> {
    if descriptor.is_empty() {
        return Ok(());
    }
    let wide = wide_path(path)?;
    // Copy into an aligned buffer because SetFileSecurityW expects a SECURITY_DESCRIPTOR pointer.
    let words = descriptor.len().div_ceil(size_of::<u64>());
    let mut aligned = vec![0u64; words];
    let bytes = aligned.as_mut_ptr().cast::<u8>();
    // SAFETY: `aligned` has at least `descriptor.len()` bytes of uniquely owned memory.
    unsafe {
        std::ptr::copy_nonoverlapping(descriptor.as_ptr(), bytes, descriptor.len());
    }
    // SAFETY: `wide` is NUL-terminated; `aligned` holds a valid self-relative SECURITY_DESCRIPTOR from GetFileSecurityW.
    let ok = unsafe {
        SetFileSecurityW(
            wide.as_ptr(),
            DACL_SECURITY_INFORMATION,
            aligned
                .as_mut_ptr()
                .cast::<SECURITY_DESCRIPTOR>()
                .cast::<c_void>(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn zone_identifier_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(":Zone.Identifier");
    PathBuf::from(os)
}

/// Reads the raw bytes of the NTFS `Zone.Identifier` stream (the Windows download marker) if present.
///
/// The bytes are returned untouched so the marker can be carried over exactly. A stream larger than
/// 64 KiB is not a genuine marker and is reported as an error instead of being silently cut short.
pub fn read_zone_identifier(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let ads = zone_identifier_path(path);
    let file = match open_read_no_atime(&ads) {
        Ok((file, _)) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error)
            if matches!(
                error.raw_os_error().map(|c| c as u32),
                Some(ERROR_INVALID_NAME | ERROR_NOT_SUPPORTED | ERROR_INVALID_FUNCTION)
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_ZONE_IDENTIFIER_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ZONE_IDENTIFIER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "download marker stream is too large",
        ));
    }
    Ok(Some(bytes))
}

/// Writes the NTFS `Zone.Identifier` alternate data stream onto `path`, byte for byte.
pub fn write_zone_identifier(path: &Path, content: &[u8]) -> io::Result<()> {
    let ads = zone_identifier_path(path);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(SHARE_ALL)
        .open(ads)?;
    file.write_all(content)?;
    file.flush()
}

fn nul_terminated_to_string(buffer: &[u16]) -> String {
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    OsString::from_wide(&buffer[..len])
        .to_string_lossy()
        .into_owned()
}

/// Volume label and file system name of the volume containing `path`.
fn volume_info(path: &Path) -> Option<(String, String)> {
    let wide = wide_path(path).ok()?;
    let mut root = vec![0u16; wide.len().max(512)];
    // SAFETY: `wide` is NUL-terminated; `root` is writable for `root.len()` UTF-16 code units.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return None;
    }
    let mut label = [0u16; 262];
    let mut fs_name = [0u16; 64];
    // SAFETY: `root` is NUL-terminated from GetVolumePathNameW; the buffers have the lengths passed.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((
        nul_terminated_to_string(&label),
        nul_terminated_to_string(&fs_name),
    ))
}

/// Identifies the file system type (`NTFS`, `ReFS`, `FAT32`, `exFAT`, ...) of the volume containing `path`.
pub fn volume_filesystem(path: &Path) -> VolumeFs {
    let Some((_, name)) = volume_info(path) else {
        return VolumeFs::Unknown;
    };
    match name.to_ascii_uppercase().as_str() {
        "NTFS" => VolumeFs::Ntfs,
        "REFS" => VolumeFs::ReFs,
        "FAT32" | "FAT" => VolumeFs::Fat32,
        "EXFAT" => VolumeFs::ExFat,
        "" => VolumeFs::Unknown,
        _ => VolumeFs::Other(name),
    }
}

/// The label of the volume containing `path` (a virtual cloud drive names itself there), if it has one.
pub fn volume_label(path: &Path) -> Option<String> {
    volume_info(path)
        .map(|(label, _)| label)
        .filter(|label| !label.is_empty())
}

/// Free bytes available to the calling user on the volume containing `dir`.
pub fn available_disk_space(dir: &Path) -> io::Result<u64> {
    let wide = wide_path(dir)?;
    let mut free_available: u64 = 0;
    // SAFETY: `wide` is NUL-terminated; `free_available` is a valid local pointer.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &raw mut free_available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(free_available)
    }
}

/// Where Windows says a per-user folder currently is. This follows a folder the user or OneDrive
/// relocated, which joining a fixed name onto the profile folder does not.
fn known_folder(id: &GUID) -> Option<PathBuf> {
    let mut raw: *mut u16 = std::ptr::null_mut();
    // SAFETY: `id` points to a valid GUID; a null token means the current user; `raw` receives a buffer
    // allocated by the shell that is released below on every path, as the documentation requires.
    let status = unsafe {
        SHGetKnownFolderPath(
            id,
            KF_FLAG_DEFAULT as u32,
            std::ptr::null_mut(),
            &raw mut raw,
        )
    };
    let folder = if status >= 0 && !raw.is_null() {
        let mut len = 0usize;
        // SAFETY: on success `raw` is a valid NUL-terminated UTF-16 string, so every unit up to and
        // including the terminator may be read.
        while unsafe { *raw.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: the `len` units before the terminator were just read and are initialized.
        let units = unsafe { std::slice::from_raw_parts(raw, len) };
        Some(PathBuf::from(OsString::from_wide(units)))
    } else {
        None
    };
    // SAFETY: `raw` is either null (allowed) or the allocation returned above, freed exactly once.
    unsafe { CoTaskMemFree(raw.cast::<c_void>()) };
    folder.filter(|path| !path.as_os_str().is_empty())
}

/// True when `path` is inside one of the per-user folders that Windows Controlled Folder Access
/// protects by default (Documents, Pictures, Desktop, Videos, Music, Favorites) (W9).
pub fn is_protected_user_folder(path: &Path) -> bool {
    let ids = [
        (&FOLDERID_Documents, "Documents"),
        (&FOLDERID_Pictures, "Pictures"),
        (&FOLDERID_Desktop, "Desktop"),
        (&FOLDERID_Videos, "Videos"),
        (&FOLDERID_Music, "Music"),
        (&FOLDERID_Favorites, "Favorites"),
    ];
    let profile = std::env::var_os("USERPROFILE").map(PathBuf::from);
    ids.into_iter().any(|(id, default_name)| {
        known_folder(id)
            .or_else(|| profile.as_ref().map(|profile| profile.join(default_name)))
            .is_some_and(|folder| path_is_within(path, &folder))
    })
}

fn read_local_machine_dword(subkey: &str, value: &str) -> io::Result<Option<u32>> {
    let subkey_w = wide_null(OsStr::new(subkey));
    let value_w = wide_null(OsStr::new(value));
    let mut data: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: both names are NUL-terminated; `data` is writable for `size` bytes; the type pointer may be null.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut data).cast::<c_void>(),
            &raw mut size,
        )
    };
    match status {
        ERROR_SUCCESS => Ok(Some(data)),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
        other => Err(io::Error::from_raw_os_error(other as i32)),
    }
}

/// Whether Windows Controlled Folder Access is blocking writes, read from the Defender settings
/// (policy first). Only the value 1 blocks; absent, 0 and the audit modes do not. Reading needs no
/// administrator rights; if it fails anyway the answer is `Unknown`.
pub fn controlled_folder_access() -> FolderProtection {
    const VALUE: &str = "EnableControlledFolderAccess";
    const KEYS: [&str; 2] = [
        r"SOFTWARE\Policies\Microsoft\Windows Defender\Windows Defender Exploit Guard\Controlled Folder Access",
        r"SOFTWARE\Microsoft\Windows Defender\Windows Defender Exploit Guard\Controlled Folder Access",
    ];
    let mut unknown = false;
    for key in KEYS {
        match read_local_machine_dword(key, VALUE) {
            Ok(Some(1)) => return FolderProtection::On,
            Ok(_) => {}
            Err(_) => unknown = true,
        }
    }
    if unknown {
        FolderProtection::Unknown
    } else {
        FolderProtection::Off
    }
}

/// The values under `HKCU\SOFTWARE\Perl` and `HKLM\SOFTWARE\Perl` that a Windows Perl reads whatever its
/// environment ([`is_perl_setting`]). Each is given as `HKCU\name` or `HKLM\name`; none when the keys are
/// absent.
pub fn perl_registry_settings() -> Vec<String> {
    let subkey: Vec<u16> = r"SOFTWARE\Perl".encode_utf16().chain(Some(0)).collect();
    let mut found = Vec::new();
    for (root, label) in [(HKEY_CURRENT_USER, "HKCU"), (HKEY_LOCAL_MACHINE, "HKLM")] {
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: a predefined root key, a NUL-terminated name and a valid out pointer.
        let status = unsafe { RegOpenKeyExW(root, subkey.as_ptr(), 0, KEY_QUERY_VALUE, &mut key) };
        if status != ERROR_SUCCESS {
            continue;
        }
        // Value names are at most 16,383 characters.
        let mut name = vec![0u16; 16_384];
        for index in 0..4096 {
            let mut length = name.len() as u32;
            // SAFETY: `key` is open; the name buffer and its length describe each other; the other
            // pointers may be null.
            let status = unsafe {
                RegEnumValueW(
                    key,
                    index,
                    name.as_mut_ptr(),
                    &mut length,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if status != ERROR_SUCCESS {
                break;
            }
            let value = String::from_utf16_lossy(&name[..length as usize]);
            if is_perl_setting(&value) {
                found.push(format!(r"{label}\{value}"));
            }
        }
        // SAFETY: `key` was opened above and is closed once.
        unsafe { RegCloseKey(key) };
    }
    found
}

/// Whether a Windows Perl reads the registry value `name` (in any case): `lib`, `sitelib` and
/// `vendorlib`, which name folders it loads modules from, also with a version after a hyphen (such as
/// `sitelib-5.32.1`, read before the plain name), and any name starting with `PERL` (read as the
/// environment variable of that name when the variable is not set).
fn is_perl_setting(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let folder = |base: &str| {
        lower
            .strip_prefix(base)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    };
    folder("lib") || folder("sitelib") || folder("vendorlib") || lower.starts_with("perl")
}

/// Encodes a path for the staging journal without losing any character (UTF-16 little-endian).
pub fn encode_path(path: &Path) -> Vec<u8> {
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Reverses [`encode_path`]; `None` if the bytes are not whole UTF-16 units.
pub fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    Some(PathBuf::from(OsString::from_wide(&units)))
}

fn current_dynamic_tz() -> Option<DYNAMIC_TIME_ZONE_INFORMATION> {
    // SAFETY: `tz` is a plain C struct; GetDynamicTimeZoneInformation initializes it.
    let mut tz: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { zeroed() };
    if unsafe { GetDynamicTimeZoneInformation(&raw mut tz) } == TIME_ZONE_ID_INVALID {
        return None;
    }
    Some(tz)
}

/// Converts a UTC `CivilDateTime` to local civil date/time + UTC offset minutes using the OS's
/// historical DST rules for that exact date (N11).
pub fn utc_to_local_historical(utc: CivilDateTime) -> Option<(CivilDateTime, i16)> {
    utc_to_local_in_dynamic_tz(&current_dynamic_tz()?, utc)
}

/// Resolves a zone-less local date and time to UTC with the OS's historical DST rules, saying whether
/// that local time maps to one instant, two (normally clocks set back) or none (normally clocks set
/// forward). See [`LocalTimeResolution`] for where Windows' answer can differ from what happened.
pub fn local_to_utc_historical(local: CivilDateTime) -> LocalTimeResolution {
    match current_dynamic_tz() {
        Some(tz) => resolve_local_in_dynamic_tz(&tz, local),
        None => LocalTimeResolution::Unavailable,
    }
}

fn same_wall_clock(a: CivilDateTime, b: CivilDateTime) -> bool {
    (a.year, a.month, a.day, a.hour, a.minute, a.second)
        == (b.year, b.month, b.day, b.hour, b.minute, b.second)
}

pub(crate) fn resolve_local_in_dynamic_tz(
    tz: &DYNAMIC_TIME_ZONE_INFORMATION,
    local: CivilDateTime,
) -> LocalTimeResolution {
    let Some((utc, offset_minutes)) = local_to_utc_in_dynamic_tz(tz, local) else {
        return LocalTimeResolution::Unavailable;
    };
    // Windows returns an answer even for a wall-clock time that a clock change skipped; such a time
    // does not convert back to itself.
    match utc_to_local_in_dynamic_tz(tz, utc) {
        Some((back, _)) if same_wall_clock(back, local) => {}
        Some(_) => return LocalTimeResolution::Nonexistent,
        None => return LocalTimeResolution::Unavailable,
    }
    // A wall-clock time repeated by a clock change is reached from a second instant as well.
    let utc_minutes = civil_to_epoch_minutes(utc);
    for shift in [-120i64, -60, -30, 30, 60, 120] {
        let Some(other) = epoch_minutes_to_civil(utc_minutes + shift, utc.second, utc.nanos) else {
            continue;
        };
        if utc_to_local_in_dynamic_tz(tz, other)
            .is_some_and(|(other_local, _)| same_wall_clock(other_local, local))
        {
            return LocalTimeResolution::Ambiguous {
                utc,
                offset_minutes,
            };
        }
    }
    LocalTimeResolution::Unique {
        utc,
        offset_minutes,
    }
}

/// Inverse of [`civil_to_epoch_minutes`] (proleptic Gregorian), keeping the given seconds and nanoseconds.
fn epoch_minutes_to_civil(minutes: i64, second: u8, nanos: u32) -> Option<CivilDateTime> {
    let days = minutes.div_euclid(1440);
    let minute_of_day = minutes.rem_euclid(1440);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Some(CivilDateTime {
        year: i32::try_from(year).ok()?,
        month: u8::try_from(month).ok()?,
        day: u8::try_from(day).ok()?,
        hour: u8::try_from(minute_of_day / 60).ok()?,
        minute: u8::try_from(minute_of_day % 60).ok()?,
        second,
        nanos,
    })
}

fn to_systemtime(dt: CivilDateTime) -> Option<SYSTEMTIME> {
    let year = u16::try_from(dt.year).ok()?;
    if !(1601..=30827).contains(&year) {
        return None;
    }
    Some(SYSTEMTIME {
        wYear: year,
        wMonth: u16::from(dt.month),
        wDayOfWeek: 0,
        wDay: u16::from(dt.day),
        wHour: u16::from(dt.hour),
        wMinute: u16::from(dt.minute),
        wSecond: u16::from(dt.second),
        wMilliseconds: u16::try_from(dt.nanos / 1_000_000).ok()?,
    })
}

fn civil_to_epoch_minutes(dt: CivilDateTime) -> i64 {
    let y = i64::from(dt.year) - i64::from(dt.month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(dt.month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(dt.day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 1440 + i64::from(dt.hour) * 60 + i64::from(dt.minute)
}

pub(crate) fn utc_to_local_in_dynamic_tz(
    tz: &DYNAMIC_TIME_ZONE_INFORMATION,
    utc: CivilDateTime,
) -> Option<(CivilDateTime, i16)> {
    let st_utc = to_systemtime(utc)?;
    // SAFETY: plain C structs passed by pointer to SystemTimeToTzSpecificLocalTimeEx.
    let mut st_local: SYSTEMTIME = unsafe { zeroed() };
    let ok = unsafe { SystemTimeToTzSpecificLocalTimeEx(tz, &raw const st_utc, &raw mut st_local) };
    if ok == 0 {
        return None;
    }
    let local = CivilDateTime {
        year: i32::from(st_local.wYear),
        month: u8::try_from(st_local.wMonth).ok()?,
        day: u8::try_from(st_local.wDay).ok()?,
        hour: u8::try_from(st_local.wHour).ok()?,
        minute: u8::try_from(st_local.wMinute).ok()?,
        second: u8::try_from(st_local.wSecond).ok()?,
        nanos: utc.nanos,
    };
    let offset = i16::try_from(civil_to_epoch_minutes(local) - civil_to_epoch_minutes(utc)).ok()?;
    Some((local, offset))
}

pub(crate) fn local_to_utc_in_dynamic_tz(
    tz: &DYNAMIC_TIME_ZONE_INFORMATION,
    local: CivilDateTime,
) -> Option<(CivilDateTime, i16)> {
    let st_local = to_systemtime(local)?;
    // SAFETY: plain C structs passed by pointer to TzSpecificLocalTimeToSystemTimeEx.
    let mut st_utc: SYSTEMTIME = unsafe { zeroed() };
    let ok = unsafe { TzSpecificLocalTimeToSystemTimeEx(tz, &raw const st_local, &raw mut st_utc) };
    if ok == 0 {
        return None;
    }
    let utc = CivilDateTime {
        year: i32::from(st_utc.wYear),
        month: u8::try_from(st_utc.wMonth).ok()?,
        day: u8::try_from(st_utc.wDay).ok()?,
        hour: u8::try_from(st_utc.wHour).ok()?,
        minute: u8::try_from(st_utc.wMinute).ok()?,
        second: u8::try_from(st_utc.wSecond).ok()?,
        nanos: local.nanos,
    };
    let offset = i16::try_from(civil_to_epoch_minutes(local) - civil_to_epoch_minutes(utc)).ok()?;
    Some((utc, offset))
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
    let wide = wide_null(path.as_os_str());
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
/// crashes included, so no ExifTool or qpdf process outlives the app holding file handles (W4).
pub struct KillOnCloseJob(OwnedHandle);

impl KillOnCloseJob {
    pub fn new() -> io::Result<Self> {
        Self::create(None, false)
    }

    /// Like [`Self::new`], and Windows also stops any process in the job from committing more than
    /// `bytes` of memory: an allocation beyond that fails inside the process, which then exits.
    pub fn with_process_memory_limit(bytes: usize) -> io::Result<Self> {
        Self::create(Some(bytes), false)
    }

    /// A job that holds one process: no process in it can start another, because Windows refuses to create
    /// a process that would make the job hold two (E12). For ExifTool, which runs Perl inside its own
    /// process and, started with [`DETACHED_PROCESS`], has no console host either: a file that made it try to
    /// start a program would fail there. With `process_memory_limit`, as [`Self::with_process_memory_limit`].
    pub fn single_process(process_memory_limit: Option<usize>) -> io::Result<Self> {
        Self::create(process_memory_limit, true)
    }

    fn create(process_memory_limit: Option<usize>, single_process: bool) -> io::Result<Self> {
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
        if let Some(bytes) = process_memory_limit {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            limits.ProcessMemoryLimit = bytes;
        }
        if single_process {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
        }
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

    /// Puts `child` in the job. The child runs from its start, so the job does not cover the moment before
    /// this call: a process started then would be outside it, but ExifTool starts none (its process tree
    /// was checked in M5). A one-shot run's file names are already on its command line, yet the call comes
    /// microseconds after the start, while ExifTool is still loading Perl (some 150 ms), before it opens
    /// any file.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perl_reads_library_folders_with_or_without_its_version() {
        for read in [
            "lib",
            "SiteLib",
            "vendorlib",
            "lib-5.32.1",
            "sitelib-5.32.1",
            "VENDORLIB-5.32",
            "PERL5LIB",
            "perl5opt",
            "PerlLib",
        ] {
            assert!(is_perl_setting(read), "{read}");
        }
        for ignored in [
            "library", "sitelibs", "mylib", "lib5.32", "vendor", "", "-lib",
        ] {
            assert!(!is_perl_setting(ignored), "{ignored}");
        }
    }

    /// The UK zone ("GMT Standard Time"): GMT (+0) in winter, BST (+60 min) in summer. Building it here
    /// keeps the tests independent of the machine's own time zone (N11). Populating TimeZoneKeyName makes
    /// Windows use its real historical DST table.
    fn uk_zone() -> DYNAMIC_TIME_ZONE_INFORMATION {
        let mut uk: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { zeroed() };
        uk.Bias = 0;
        uk.StandardBias = 0;
        uk.DaylightBias = -60;
        uk.DynamicDaylightTimeDisabled = false;
        for (dst, src) in uk
            .TimeZoneKeyName
            .iter_mut()
            .zip("GMT Standard Time".encode_utf16())
        {
            *dst = src;
        }
        // wYear = 0 means a recurring nth-weekday rule (wDay = 5 = last Sunday of the month).
        uk.DaylightDate = SYSTEMTIME {
            wYear: 0,
            wMonth: 3,
            wDayOfWeek: 0,
            wDay: 5,
            wHour: 1,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        uk.StandardDate = SYSTEMTIME {
            wYear: 0,
            wMonth: 10,
            wDayOfWeek: 0,
            wDay: 5,
            wHour: 2,
            wMinute: 0,
            wSecond: 0,
            wMilliseconds: 0,
        };
        uk
    }

    fn civil(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> CivilDateTime {
        CivilDateTime {
            year,
            month,
            day,
            hour,
            minute,
            second: 0,
            nanos: 0,
        }
    }

    #[test]
    fn historical_dst_distinguishes_winter_and_summer_offsets() {
        let uk = uk_zone();

        let winter_utc = CivilDateTime {
            year: 2024,
            month: 1,
            day: 15,
            hour: 12,
            minute: 30,
            second: 0,
            nanos: 0,
        };
        let (winter_local, winter_off) = utc_to_local_in_dynamic_tz(&uk, winter_utc).unwrap();
        assert_eq!(winter_off, 0);
        assert_eq!(winter_local.hour, 12);

        let summer_utc = CivilDateTime {
            year: 2024,
            month: 7,
            day: 15,
            hour: 12,
            minute: 30,
            second: 0,
            nanos: 0,
        };
        let (summer_local, summer_off) = utc_to_local_in_dynamic_tz(&uk, summer_utc).unwrap();
        assert_eq!(summer_off, 60);
        assert_eq!(summer_local.hour, 13);

        let (round_trip_utc, rt_off) = local_to_utc_in_dynamic_tz(&uk, summer_local).unwrap();
        assert_eq!(rt_off, 60);
        assert_eq!(round_trip_utc, summer_utc);
    }

    #[test]
    fn local_times_skipped_or_repeated_by_a_clock_change_are_reported() {
        let uk = uk_zone();
        // 2024-03-31: clocks went from 01:00 straight to 02:00, so 01:30 never happened.
        assert_eq!(
            resolve_local_in_dynamic_tz(&uk, civil(2024, 3, 31, 1, 30)),
            LocalTimeResolution::Nonexistent
        );
        // 2024-10-27: clocks went back from 02:00 to 01:00, so 01:30 happened twice.
        assert!(matches!(
            resolve_local_in_dynamic_tz(&uk, civil(2024, 10, 27, 1, 30)),
            LocalTimeResolution::Ambiguous { .. }
        ));
        // An ordinary summer afternoon happened exactly once, one hour ahead of UTC.
        assert_eq!(
            resolve_local_in_dynamic_tz(&uk, civil(2024, 7, 15, 13, 30)),
            LocalTimeResolution::Unique {
                utc: civil(2024, 7, 15, 12, 30),
                offset_minutes: 60,
            }
        );
    }

    #[test]
    fn epoch_minutes_round_trip() {
        for value in [
            civil(1601, 1, 1, 0, 0),
            civil(1970, 1, 1, 0, 0),
            civil(2000, 2, 29, 23, 59),
            civil(2024, 12, 31, 12, 34),
        ] {
            assert_eq!(
                epoch_minutes_to_civil(civil_to_epoch_minutes(value), 0, 0),
                Some(value)
            );
        }
    }

    fn wide_to_string(wide: &[u16]) -> String {
        String::from_utf16_lossy(&wide[..wide.len() - 1])
    }

    #[test]
    fn long_paths_get_the_verbatim_prefix_and_short_ones_are_left_alone() {
        let short = Path::new(r"C:\Users\student\report.docx");
        assert_eq!(
            wide_to_string(&wide_path(short).unwrap()),
            r"C:\Users\student\report.docx"
        );

        let long = PathBuf::from(format!(r"C:\Users\student\{}\report.docx", "a".repeat(260)));
        let converted = wide_to_string(&wide_path(&long).unwrap());
        assert!(
            converted.starts_with(r"\\?\C:\Users\student\"),
            "{converted}"
        );
        assert!(converted.ends_with(r"\report.docx"));

        let share = PathBuf::from(format!(r"\\server\share\{}\report.docx", "b".repeat(260)));
        let converted = wide_to_string(&wide_path(&share).unwrap());
        assert!(
            converted.starts_with(r"\\?\UNC\server\share\"),
            "{converted}"
        );

        let already = PathBuf::from(format!(r"\\?\C:\{}\report.docx", "c".repeat(260)));
        assert_eq!(
            wide_to_string(&wide_path(&already).unwrap()),
            already.to_string_lossy()
        );
        let with_nul: String = ['b', 'a', 'd', char::from(0), 'x'].iter().collect();
        assert!(wide_path(Path::new(&with_nul)).is_err());
    }

    #[test]
    fn stream_records_are_decoded_and_the_main_stream_is_skipped() {
        fn record(name: &str, size: i64, last: bool) -> Vec<u8> {
            let units: Vec<u16> = name.encode_utf16().collect();
            let name_bytes = units.len() * 2;
            let total = (24 + name_bytes).div_ceil(8) * 8;
            let mut out = Vec::new();
            out.extend_from_slice(&(if last { 0u32 } else { total as u32 }).to_ne_bytes());
            out.extend_from_slice(&(name_bytes as u32).to_ne_bytes());
            out.extend_from_slice(&size.to_ne_bytes());
            out.extend_from_slice(&size.to_ne_bytes());
            for unit in units {
                out.extend_from_slice(&unit.to_ne_bytes());
            }
            out.resize(total, 0);
            out
        }
        let mut bytes = record("::$DATA", 1000, false);
        bytes.extend(record(":Zone.Identifier:$DATA", 26, false));
        bytes.extend(record(":notes:$DATA", 5, true));
        assert_eq!(
            parse_stream_records(&bytes),
            vec![
                AlternateStream {
                    name: "Zone.Identifier".to_owned(),
                    size: 26
                },
                AlternateStream {
                    name: "notes".to_owned(),
                    size: 5
                },
            ]
        );
        // A truncated or nonsensical buffer ends the walk instead of reading out of bounds.
        assert_eq!(parse_stream_records(&bytes[..10]), Vec::new());
        let mut lying = record(":x:$DATA", 1, true);
        lying[4..8].copy_from_slice(&4096u32.to_ne_bytes());
        assert_eq!(parse_stream_records(&lying), Vec::new());
    }

    #[test]
    fn journal_paths_round_trip_exactly() {
        let path = Path::new(r"C:\Users\student\Docs\essay.metaforge.tmp.0123456789abcdef");
        assert_eq!(decode_path(&encode_path(path)).as_deref(), Some(path));
        assert_eq!(decode_path(&[1, 2, 3]), None);
    }
}
