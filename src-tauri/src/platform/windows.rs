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
    ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_INVALID_NAME, ERROR_NOT_SUPPORTED,
    FILETIME, HANDLE, SYSTEMTIME,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetFileSecurityW, SECURITY_DESCRIPTOR, SetFileSecurityW,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    FILE_ATTRIBUTE_SYSTEM, FILE_ATTRIBUTE_UNPINNED, FILE_BASIC_INFO, FILE_ID_INFO,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FileBasicInfo, FileIdInfo, GetDiskFreeSpaceExW, GetFileAttributesW,
    GetFileInformationByHandle, GetFileInformationByHandleEx, GetShortPathNameW,
    GetVolumeInformationW, GetVolumePathNameW, INVALID_FILE_ATTRIBUTES, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACEFILE_WRITE_THROUGH, ReplaceFileW,
    SetFileAttributesW, SetFileTime,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation,
    SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_ID_INVALID, TzSpecificLocalTimeToSystemTimeEx,
};

use super::{
    CivilDateTime, FileAttributesInfo, FileIdentity, RawOsTimes, VolumeFs,
    filetime_ticks_to_system_time, system_time_to_filetime_ticks,
};
use crate::error::AppError;

/// Process creation flag that stops a console window flashing up when a GUI app starts a console program.
pub const CREATE_NO_WINDOW: u32 = windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

/// Cap for reading `Zone.Identifier` alternate data streams so a hostile stream cannot exhaust memory.
const MAX_ZONE_IDENTIFIER_BYTES: u64 = 64 * 1024;

/// Documented Win32 sentinel passed to `SetFileTime` for `LastAccessTime` to prevent reads through this
/// handle from updating the file's last-access timestamp (N5).
static DO_NOT_UPDATE_ACCESS_TIME: FILETIME = FILETIME {
    dwLowDateTime: u32::MAX,
    dwHighDateTime: u32::MAX,
};

fn wide_null(os: &OsStr) -> Vec<u16> {
    os.encode_wide().chain(Some(0)).collect()
}

/// Opens a file for attribute access only (no data access, so the last-access time is unaffected)
/// and with full sharing, so Word or Excel can keep the file open and still save it.
pub fn open_attributes_only(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)
}

/// Opens a file for reading with full sharing and disables last-access-time updates on the handle (N5, F6).
///
/// If the caller lacks `FILE_WRITE_ATTRIBUTES` (for example on a restricted share), falls back to a normal
/// read handle with full sharing so inspection still works.
pub fn open_read_no_atime(path: &Path) -> io::Result<File> {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    match OpenOptions::new()
        .access_mode(FILE_READ_DATA | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)
        .share_mode(share)
        .open(path)
    {
        Ok(file) => {
            // SAFETY: `file` owns a valid open handle with `FILE_WRITE_ATTRIBUTES`; passing the documented
            // (-1, -1) FILETIME sentinel disables last-access updates for reads through this handle.
            let _ = unsafe {
                SetFileTime(
                    file.as_raw_handle() as HANDLE,
                    std::ptr::null(),
                    &raw const DO_NOT_UPDATE_ACCESS_TIME,
                    std::ptr::null(),
                )
            };
            Ok(file)
        }
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => OpenOptions::new()
            .access_mode(FILE_READ_DATA | FILE_READ_ATTRIBUTES)
            .share_mode(share)
            .open(path),
        Err(error) => Err(error),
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
pub fn read_basic_times(file: &File) -> io::Result<RawOsTimes> {
    let basic = query_basic_info(file)?;
    let modified = filetime_ticks_to_system_time(basic.LastWriteTime)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid modified timestamp"))?;
    Ok(RawOsTimes {
        created: filetime_ticks_to_system_time(basic.CreationTime),
        modified,
        accessed: filetime_ticks_to_system_time(basic.LastAccessTime),
        changed: filetime_ticks_to_system_time(basic.ChangeTime),
    })
}

/// Reads attributes, hard-link count and cloud-placeholder flags from an open handle.
pub fn read_attributes_info(file: &File) -> io::Result<FileAttributesInfo> {
    // SAFETY: valid handle owned by `file`; BY_HANDLE_FILE_INFORMATION is a plain C struct.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let attrs = info.dwFileAttributes;
    let placeholder_mask = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_UNPINNED;
    Ok(FileAttributesInfo {
        read_only: (attrs & FILE_ATTRIBUTE_READONLY) != 0,
        hidden: (attrs & FILE_ATTRIBUTE_HIDDEN) != 0,
        system: (attrs & FILE_ATTRIBUTE_SYSTEM) != 0,
        hard_link_count: info.nNumberOfLinks,
        cloud_placeholder: (attrs & placeholder_mask) != 0,
        raw_attributes: attrs,
    })
}

/// Sets OS Created and/or Modified timestamps using an attributes-only handle with full sharing (N7).
///
/// Works even on read-only files without clearing the read-only attribute. Rejects zero/negative FILETIMEs.
pub fn set_os_timestamps(
    path: &Path,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
) -> Result<(), AppError> {
    if created.is_none() && modified.is_none() {
        return Ok(());
    }
    let mut times = FileTimes::new();
    if let Some(c) = created {
        if system_time_to_filetime_ticks(c).is_none() {
            return Err(AppError::InvalidTimestamp);
        }
        times = times.set_created(c);
    }
    if let Some(m) = modified {
        if system_time_to_filetime_ticks(m).is_none() {
            return Err(AppError::InvalidTimestamp);
        }
        times = times.set_modified(m);
    }
    let file = OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(path)?;
    file.set_times(times)?;
    Ok(())
}

/// Replaces `target` with `replacement` via `ReplaceFileW` (preserving Created time, ACLs, ADS and attributes).
pub fn replace_file_w(target: &Path, replacement: &Path) -> io::Result<()> {
    let target_w = wide_null(target.as_os_str());
    let replacement_w = wide_null(replacement.as_os_str());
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

/// Fallback replacement via `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`.
pub fn move_file_ex_replace(replacement: &Path, target: &Path) -> io::Result<()> {
    let replacement_w = wide_null(replacement.as_os_str());
    let target_w = wide_null(target.as_os_str());
    // SAFETY: both pointers are valid NUL-terminated UTF-16 paths.
    let ok = unsafe {
        MoveFileExW(
            replacement_w.as_ptr(),
            target_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn read_file_attributes(path: &Path) -> io::Result<u32> {
    let wide = wide_null(path.as_os_str());
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        Err(io::Error::last_os_error())
    } else {
        Ok(attrs)
    }
}

pub fn write_file_attributes(path: &Path, attrs: u32) -> io::Result<()> {
    let wide = wide_null(path.as_os_str());
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string.
    if unsafe { SetFileAttributesW(wide.as_ptr(), attrs) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Reads the self-relative DACL security descriptor bytes of `path` (used for the `MoveFileEx` fallback).
pub fn read_dacl_descriptor(path: &Path) -> io::Result<Vec<u8>> {
    let wide = wide_null(path.as_os_str());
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
    let wide = wide_null(path.as_os_str());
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

/// Reads the NTFS `Zone.Identifier` alternate data stream (Mark-of-the-Web) if present, capped at 64 KB.
pub fn read_zone_identifier(path: &Path) -> io::Result<Option<String>> {
    let ads = zone_identifier_path(path);
    let file = match open_read_no_atime(&ads) {
        Ok(file) => file,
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
    file.take(MAX_ZONE_IDENTIFIER_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Writes the NTFS `Zone.Identifier` alternate data stream onto `path`.
pub fn write_zone_identifier(path: &Path, content: &str) -> io::Result<()> {
    let ads = zone_identifier_path(path);
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(ads)?;
    file.write_all(content.as_bytes())?;
    file.flush()
}

/// Identifies the file system type (`NTFS`, `ReFS`, `FAT32`, `exFAT`, ...) of the volume containing `path`.
pub fn volume_filesystem(path: &Path) -> VolumeFs {
    let wide = wide_null(path.as_os_str());
    let mut root = vec![0u16; 512];
    // SAFETY: `wide` is NUL-terminated; `root` is writable for `root.len()` UTF-16 code units.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return VolumeFs::Unknown;
    }
    let mut fs_name = [0u16; 64];
    // SAFETY: `root` is NUL-terminated from GetVolumePathNameW; `fs_name` has length 64.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return VolumeFs::Unknown;
    }
    let len = fs_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(fs_name.len());
    let name = OsString::from_wide(&fs_name[..len])
        .to_string_lossy()
        .into_owned();
    match name.to_ascii_uppercase().as_str() {
        "NTFS" => VolumeFs::Ntfs,
        "REFS" => VolumeFs::ReFs,
        "FAT32" | "FAT" => VolumeFs::Fat32,
        "EXFAT" => VolumeFs::ExFat,
        "" => VolumeFs::Unknown,
        _ => VolumeFs::Other(name),
    }
}

/// Free bytes available to the calling user on the volume containing `dir`.
pub fn available_disk_space(dir: &Path) -> io::Result<u64> {
    let wide = wide_null(dir.as_os_str());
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

/// Heuristic check for default Windows Controlled Folder Access protected user folders (W9).
pub fn is_protected_user_folder(path: &Path) -> bool {
    let Some(profile) = std::env::var_os("USERPROFILE") else {
        return false;
    };
    let profile = PathBuf::from(profile);
    let protected = [
        "Documents",
        "Pictures",
        "Desktop",
        "Videos",
        "Music",
        "Favorites",
    ];
    let path_lower = path.to_string_lossy().to_ascii_lowercase();
    for folder in protected {
        let candidate = profile.join(folder).to_string_lossy().to_ascii_lowercase();
        if path_lower == candidate
            || path_lower.starts_with(&format!("{candidate}\\"))
            || path_lower.starts_with(&format!("{candidate}/"))
        {
            return true;
        }
    }
    false
}

/// Converts a UTC `CivilDateTime` to local civil date/time + UTC offset minutes using the OS's
/// historical DST rules for that exact date (N11).
pub fn utc_to_local_historical(utc: CivilDateTime) -> Option<(CivilDateTime, i16)> {
    // SAFETY: `tz` is a plain C struct; GetDynamicTimeZoneInformation initializes it.
    let mut tz: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { zeroed() };
    if unsafe { GetDynamicTimeZoneInformation(&raw mut tz) } == TIME_ZONE_ID_INVALID {
        return None;
    }
    utc_to_local_in_dynamic_tz(&tz, utc)
}

/// Converts a local `CivilDateTime` to UTC `CivilDateTime` + UTC offset minutes using historical OS DST rules.
pub fn local_to_utc_historical(local: CivilDateTime) -> Option<(CivilDateTime, i16)> {
    // SAFETY: `tz` is a plain C struct; GetDynamicTimeZoneInformation initializes it.
    let mut tz: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { zeroed() };
    if unsafe { GetDynamicTimeZoneInformation(&raw mut tz) } == TIME_ZONE_ID_INVALID {
        return None;
    }
    local_to_utc_in_dynamic_tz(&tz, local)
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic historical DST test using UK GMT/BST rules (independent of CI runner timezone, N11).
    #[test]
    fn historical_dst_distinguishes_winter_and_summer_offsets() {
        // UK timezone ("GMT Standard Time"): GMT (+0) in winter, BST (+60 min) in summer.
        // Populating TimeZoneKeyName exercises Windows's real historical DST lookup table.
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
        // wYear = 0 means recurring nth-weekday rule (wDay = 5 = last Sunday of month).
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
}
