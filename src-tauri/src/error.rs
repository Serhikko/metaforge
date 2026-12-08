//! Typed errors that cross the IPC boundary as `{ code, message }`.
//!
//! Messages are written for end users and never include folder paths or raw OS text, so they are safe to
//! show as they are. Two recovery messages name a single file in the document's own folder, because the
//! user needs that name to find it. The code is stable and meant for the frontend to branch on.

use serde::ser::{Serialize, SerializeStruct, Serializer};
use std::io;

/// Windows `ERROR_SHARING_VIOLATION`, `ERROR_LOCK_VIOLATION` and `ERROR_USER_MAPPED_FILE`
/// (on Unix, 32 and 33 mean EPIPE and EDOM).
#[cfg(windows)]
const SHARING_VIOLATION_CODES: [i32; 3] = [32, 33, 1224];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AppError {
    #[error("This file is no longer in the list. Add it again.")]
    UnknownFile,
    #[error("The file could not be found. It may have been moved, renamed or deleted.")]
    FileMissing,
    #[error("The file changed on disk after it was added. Add it again to continue.")]
    FileChanged,
    #[error("A different file now has this name. Add it again to continue.")]
    FileReplaced,
    #[error("Folders can't be added yet. Add the files inside it instead.")]
    IsDirectory,
    #[error("This is not a regular file.")]
    NotARegularFile,
    #[error("Windows denied access to this file.")]
    AccessDenied,
    #[error(
        "Windows denied saving to this folder. If Controlled Folder Access (ransomware protection) is turned on, allow MetaForge in Windows Security, or choose another folder."
    )]
    ProtectedFolderDenied,
    #[error(
        "This file is marked read-only. Confirm to temporarily clear the read-only attribute while saving."
    )]
    ReadOnlyFile,
    #[error("Overwriting the original file cannot be undone and requires explicit confirmation.")]
    OverwriteNotConfirmed,
    #[error(
        "You chose the original file itself. To save over it, choose \"Replace the original\" and confirm; otherwise choose another name."
    )]
    SaveAsOriginal,
    #[error("There is not enough free disk space on the target drive to stage this save safely.")]
    InsufficientDiskSpace,
    #[error(
        "The requested timestamp is invalid or outside the range supported by this file system."
    )]
    InvalidTimestamp,
    #[error(
        "Windows' time-zone data has no such local date and time on this computer. It is usually one that was skipped when the clocks moved forward. Choose a different time."
    )]
    LocalTimeSkipped,
    #[error("The filename suffix contains characters that Windows does not allow.")]
    InvalidSuffix,
    #[error(
        "The staged file failed verification before saving. Your original file was not modified."
    )]
    VerificationFailed,
    #[error(
        "This file is marked as online-only: its contents may not be stored on this computer. Confirm before opening to avoid an unexpected download."
    )]
    CloudPlaceholder,
    #[error("Another program is using this file. Close it there and try again.")]
    FileInUse,
    #[error(
        "Another program (often a virus scanner) was using MetaForge's temporary file, so the save did not finish. Your original file was not modified. Try again in a moment."
    )]
    StagedFileBusy,
    #[error("The file could not be saved ({0}). Your original file was not modified.")]
    SaveFailed(String),
    #[error(
        "The save was interrupted because another program created a file with the same name. Your original file is unchanged, but Windows renamed it to \"{name}\" in the same folder. Rename it back to keep using it."
    )]
    OriginalRenamedAside { name: String },
    #[error(
        "The save was interrupted after Windows had already removed the original from its name. The cleaned version was kept as \"{name}\" in the same folder. Rename it to use it."
    )]
    OutputKeptAside { name: String },
    #[error("The file could not be read ({0}).")]
    Io(String),
    #[error("This session already holds the maximum of {0} files. Remove some first.")]
    SessionFull(usize),
    #[error("This file is not a well-formed Office file and cannot be processed safely.")]
    MalformedPackage,
    #[error("This file is too large or has too many internal parts to open safely.")]
    ArchiveLimitExceeded,
    #[error(
        "This file looks like two different kinds of file at once, so MetaForge will not process it."
    )]
    PolyglotFile,
    #[error("{0}")]
    UnsupportedFormat(String),
    #[error(
        "This document contains {count} tracked change(s) ({deleted_text_count} deleted text segment(s)). Accept or reject them in Word first, or enable the explicit override to anonymise authors only."
    )]
    TrackedChangesPresent {
        count: usize,
        deleted_text_count: usize,
    },
    #[error(
        "This workbook keeps a change history from Excel's legacy Track Changes: who changed each cell, when, and what it held before. MetaForge does not change this history, so while it is there the only clean-ups it does are removing unused files and storing the archive as Office does (changing a property still works). Turn off change tracking for the workbook in Excel first (Excel then deletes the history), and try again."
    )]
    ExcelChangeHistoryPresent,
    #[error("{0}")]
    InvalidProperty(String),
    #[error(
        "This PDF is encrypted (it has a password or permission restrictions). MetaForge does not change encrypted PDFs; remove the protection in a PDF program first."
    )]
    PdfEncrypted,
    #[error(
        "This PDF is damaged, or built in a way MetaForge cannot read exactly, so it was not changed. Saving it again from a PDF program may fix this."
    )]
    PdfDamaged,
    #[error(
        "This PDF is digitally signed. A changed copy would no longer carry a valid signature. Confirm to continue anyway."
    )]
    PdfSigned,
    #[error(
        "MetaForge's PDF component is missing or could not be started. Reinstalling MetaForge should fix this."
    )]
    PdfToolUnavailable,
    #[error(
        "MetaForge's PDF component did not finish with this file (it may be too large or too complex). Your original file was not modified."
    )]
    PdfToolFailed,
    /// Larger than the most the PDF engine opens (`engines::pdf::MAX_PDF_BYTES`; "MB" as File Explorer
    /// counts it, 1,048,576 bytes).
    #[error("This PDF is larger than 512 MB, the largest file MetaForge opens.")]
    PdfTooLarge,
    /// The checks of a changed copy before it is saved ran out of their limits: the file opened, but it
    /// holds more than they can read.
    #[error(
        "This PDF holds more text and data than MetaForge can check before saving, so nothing was saved. Your original file was not modified."
    )]
    CheckLimitReached,
    /// A bundled tool is in place but cannot be used on this computer; the text says why.
    #[error("{0}")]
    ToolCannotRun(String),
    #[error(
        "MetaForge's media component (ExifTool) is missing or could not be started. Reinstalling MetaForge should fix this."
    )]
    MediaToolUnavailable,
    /// ExifTool failed on a file; the text says how, in a few words MetaForge wrote or ExifTool's own
    /// message reduced to plain characters.
    #[error(
        "ExifTool could not process this file ({0}). Nothing was saved; your original file was not modified."
    )]
    MediaToolFailed(String),
    #[error(
        "This file holds more metadata than MetaForge can read (over 64 MB of it), so it was not opened."
    )]
    MediaTooMuchMetadata,
    #[error("The save was cancelled. Your original file was not modified.")]
    SaveCancelled,
    /// One of MetaForge's own files in its private folder (a copy a tool reads, a value, an output)
    /// failed: nothing to do with the user's file. The text says how, in a few words MetaForge wrote.
    #[error(
        "MetaForge could not use its own working folder ({0}). Your original file was not modified."
    )]
    PrivateFolder(String),
    /// The change a commit names is no longer held: it was saved, discarded, or replaced by a newer one.
    #[error(
        "This change is no longer prepared, so nothing was saved. Prepare it again. Your original file was not modified."
    )]
    PreparedChangeGone,
    #[error("Something went wrong inside MetaForge. Please report this.")]
    Internal,
}

impl AppError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnknownFile => "unknown_file",
            Self::FileMissing => "file_missing",
            Self::FileChanged => "file_changed",
            Self::FileReplaced => "file_replaced",
            Self::IsDirectory => "is_directory",
            Self::NotARegularFile => "not_a_regular_file",
            Self::AccessDenied => "access_denied",
            Self::ProtectedFolderDenied => "protected_folder_denied",
            Self::ReadOnlyFile => "read_only_file",
            Self::OverwriteNotConfirmed => "overwrite_not_confirmed",
            Self::SaveAsOriginal => "save_as_original",
            Self::InsufficientDiskSpace => "insufficient_disk_space",
            Self::InvalidTimestamp => "invalid_timestamp",
            Self::LocalTimeSkipped => "local_time_skipped",
            Self::InvalidSuffix => "invalid_suffix",
            Self::VerificationFailed => "verification_failed",
            Self::CloudPlaceholder => "cloud_placeholder",
            Self::FileInUse => "file_in_use",
            Self::StagedFileBusy => "staged_file_busy",
            Self::SaveFailed(_) => "save_failed",
            Self::OriginalRenamedAside { .. } => "original_renamed_aside",
            Self::OutputKeptAside { .. } => "output_kept_aside",
            Self::Io(_) => "io",
            Self::SessionFull(_) => "session_full",
            Self::MalformedPackage => "malformed_package",
            Self::ArchiveLimitExceeded => "archive_limit_exceeded",
            Self::PolyglotFile => "polyglot_file",
            Self::UnsupportedFormat(_) => "unsupported_format",
            Self::TrackedChangesPresent { .. } => "tracked_changes_present",
            Self::ExcelChangeHistoryPresent => "excel_change_history_present",
            Self::InvalidProperty(_) => "invalid_property",
            Self::PdfEncrypted => "pdf_encrypted",
            Self::PdfDamaged => "pdf_damaged",
            Self::PdfSigned => "pdf_signed",
            Self::PdfToolUnavailable => "pdf_tool_unavailable",
            Self::PdfToolFailed => "pdf_tool_failed",
            Self::PdfTooLarge => "pdf_too_large",
            Self::CheckLimitReached => "check_limit_reached",
            Self::ToolCannotRun(_) => "tool_cannot_run",
            Self::MediaToolUnavailable => "media_tool_unavailable",
            Self::MediaToolFailed(_) => "media_tool_failed",
            Self::MediaTooMuchMetadata => "media_too_much_metadata",
            Self::SaveCancelled => "save_cancelled",
            Self::PrivateFolder(_) => "private_folder",
            Self::PreparedChangeGone => "prepared_change_gone",
            Self::Internal => "internal",
        }
    }

    /// An I/O error on one of MetaForge's own private files, which says nothing about the user's file
    /// (as [`From<io::Error>`] would).
    pub fn private(error: io::Error) -> Self {
        #[cfg(windows)]
        if error
            .raw_os_error()
            .is_some_and(|code| SHARING_VIOLATION_CODES.contains(&code))
        {
            return Self::PrivateFolder(
                "another program, often a virus scanner, was using one of its files".to_owned(),
            );
        }
        Self::PrivateFolder(match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
                "the drive it is on is full".to_owned()
            }
            // The kind's description is generic; the OS message could contain a path.
            kind => kind.to_string(),
        })
    }
}

impl From<io::Error> for AppError {
    fn from(error: io::Error) -> Self {
        #[cfg(windows)]
        if error
            .raw_os_error()
            .is_some_and(|code| SHARING_VIOLATION_CODES.contains(&code))
        {
            return Self::FileInUse;
        }
        match error.kind() {
            io::ErrorKind::NotFound => Self::FileMissing,
            io::ErrorKind::PermissionDenied => Self::AccessDenied,
            io::ErrorKind::IsADirectory => Self::IsDirectory,
            // The kind's description is generic ("invalid data"); the OS message could contain a path.
            kind => Self::Io(kind.to_string()),
        }
    }
}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("AppError", 2)?;
        state.serialize_field("code", self.code())?;
        state.serialize_field("message", &self.to_string())?;
        state.end()
    }
}

/// Runs `work` and turns a panic into [`AppError::Internal`] instead of unwinding into Tauri.
/// A panic is still a bug to fix (CONVENTIONS §3); this only keeps the app alive and the UI answered.
pub fn guard<T>(work: impl FnOnce() -> Result<T, AppError>) -> Result<T, AppError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or(Err(AppError::Internal))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_as_code_and_message() {
        let json = serde_json::to_value(AppError::FileMissing).unwrap();
        assert_eq!(json["code"], "file_missing");
        assert!(
            json["message"]
                .as_str()
                .unwrap()
                .starts_with("The file could not be found")
        );
    }

    #[test]
    fn maps_io_errors_without_leaking_os_text() {
        assert_eq!(
            AppError::from(io::Error::from(io::ErrorKind::NotFound)),
            AppError::FileMissing
        );
        assert_eq!(
            AppError::from(io::Error::from(io::ErrorKind::PermissionDenied)),
            AppError::AccessDenied
        );
        #[cfg(windows)]
        assert_eq!(
            AppError::from(io::Error::from_raw_os_error(32)),
            AppError::FileInUse
        );
        let other = AppError::from(io::Error::other("C:\\secret\\path.docx"));
        assert!(!other.to_string().contains("secret"));
    }

    #[test]
    fn guard_turns_panics_into_internal_errors() {
        let result: Result<(), AppError> = guard(|| panic!("boom"));
        assert_eq!(result, Err(AppError::Internal));
        assert_eq!(guard(|| Ok(7)), Ok(7));
    }
}
