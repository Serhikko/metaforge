//! IPC commands: thin, async, panic-guarded wrappers (CONVENTIONS §3). No command accepts a file path;
//! files are addressed by the opaque ids that Rust minted (ADR-009).

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::engines::exiftool::{ExifToolService, ExifToolStatus};
use crate::engines::pdf::service::PdfService;
use crate::engines::pdf::{self, PdfEditRequest, PdfReport, PdfStripRequest};
use crate::error::{AppError, guard};
use crate::ingest::{AddFilesResult, RejectedFile, ingest_paths};
use crate::registry::{FileCheckStatus, FileId, FileRegistry, FileSummary};
use crate::safety::replace::{
    DEFAULT_COPY_SUFFIX, ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps, derive_copy_path,
};
use crate::safety::staging::StagingJournal;

/// Every command in the invoke handler. build.rs and capabilities/main.json must list exactly these
/// (enforced by the capability audit test).
#[cfg_attr(not(test), allow(dead_code))]
pub const COMMAND_NAMES: &[&str] = &[
    "pick_files",
    "list_files",
    "forget_file",
    "check_file",
    "exiftool_status",
    "inspect_pdf",
    "strip_pdf",
    "edit_pdf",
];

/// Added to the entry of a file a save replaced when MetaForge could not read it back afterwards.
const NOT_READ_BACK: &str = "The original was replaced, but MetaForge could not check the saved file afterwards, so it now counts as changed on disk. Add it again before changing it further.";

async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tauri::async_runtime::spawn_blocking(move || guard(work))
        .await
        .map_err(|_| AppError::Internal)?
}

/// Opens the native file picker from Rust. JavaScript has no dialog permission, so the chosen paths never
/// pass through the webview.
#[tauri::command]
pub async fn pick_files(
    window: WebviewWindow,
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<AddFilesResult, AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || {
        let Some(picked) = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Add files to MetaForge")
            .blocking_pick_files()
        else {
            return Ok(AddFilesResult::default());
        };
        let mut paths: Vec<PathBuf> = Vec::with_capacity(picked.len());
        let mut unusable = Vec::new();
        for file in picked {
            match file.into_path() {
                Ok(path) => paths.push(path),
                Err(_) => unusable.push(RejectedFile {
                    name: "Selected item".into(),
                    reason: "This item is not a file on this computer.".into(),
                }),
            }
        }
        let mut result = ingest_paths(&registry, &paths);
        result.rejected.extend(unusable);
        Ok(result)
    })
    .await
}

#[tauri::command]
pub async fn list_files(
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<Vec<FileSummary>, AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || Ok(registry.list())).await
}

#[tauri::command]
pub async fn forget_file(
    id: String,
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<(), AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || registry.forget(FileId::parse(&id)?)).await
}

/// Re-checks a file's identity, size and modified time against what was recorded when it was added.
#[tauri::command]
pub async fn check_file(
    id: String,
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<FileCheckStatus, AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || registry.check(FileId::parse(&id)?)).await
}

#[tauri::command]
pub async fn exiftool_status(
    service: State<'_, Arc<ExifToolService>>,
) -> Result<ExifToolStatus, AppError> {
    Ok(service.status())
}

/// Reads what a PDF carries (PLAN §5.2). A file stored online only is read, which makes its sync program
/// download it, only when `allow_cloud_recall` is `true` (the user confirmed that).
#[tauri::command]
pub async fn inspect_pdf(
    id: String,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
    service: State<'_, Arc<PdfService>>,
) -> Result<PdfReport, AppError> {
    let registry = Arc::clone(&registry);
    let service = Arc::clone(&service);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        let (_turn, qpdf) = service.job()?;
        pdf::inspect_pdf(qpdf, &registry, id, allow_cloud_recall)
    })
    .await
}

/// Strip (PLAN §5.2): saves the PDF without its document information, XMP packets, application data and
/// page thumbnails, with new random `/ID` strings. `None` when the user cancelled the Save As dialog.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn strip_pdf(
    window: WebviewWindow,
    id: String,
    request: PdfStripRequest,
    save: SaveChoice,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
    journal: State<'_, Arc<StagingJournal>>,
    service: State<'_, Arc<PdfService>>,
) -> Result<Option<SaveResult>, AppError> {
    let registry = Arc::clone(&registry);
    let journal = Arc::clone(&journal);
    let service = Arc::clone(&service);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        let Some(mode) = save_mode(&window, &registry, id, save)? else {
            return Ok(None);
        };
        let in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
        let (_turn, qpdf) = service.job()?;
        let saved = pdf::save_pdf_strip(
            qpdf,
            &journal,
            &registry,
            id,
            &request,
            mode,
            TargetOsTimestamps::default(),
            allow_cloud_recall,
        );
        finish_save(&registry, id, in_place, saved).map(Some)
    })
    .await
}

/// Edit (PLAN §5.2): saves the PDF with the requested document information and an XMP packet that
/// matches it. `None` when the user cancelled the Save As dialog.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn edit_pdf(
    window: WebviewWindow,
    id: String,
    request: PdfEditRequest,
    save: SaveChoice,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
    journal: State<'_, Arc<StagingJournal>>,
    service: State<'_, Arc<PdfService>>,
) -> Result<Option<SaveResult>, AppError> {
    let registry = Arc::clone(&registry);
    let journal = Arc::clone(&journal);
    let service = Arc::clone(&service);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        let Some(mode) = save_mode(&window, &registry, id, save)? else {
            return Ok(None);
        };
        let in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
        let (_turn, qpdf) = service.job()?;
        let saved = pdf::save_pdf_edit(
            qpdf,
            &journal,
            &registry,
            id,
            &request,
            mode,
            TargetOsTimestamps::default(),
            allow_cloud_recall,
        );
        finish_save(&registry, id, in_place, saved).map(Some)
    })
    .await
}

/// Where a save goes, as the frontend asks for it (ADR-004). It never sends a path (ADR-009): for Save As,
/// Rust opens the native dialog itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum SaveChoice {
    /// A new copy beside the original, named with the default suffix (`report_clean.pdf`, or
    /// `report_clean_2.pdf` if that name is taken).
    Copy,
    /// A file the user chooses in the native Save As dialog.
    SaveAs,
    /// Replaces the original. This cannot be undone.
    #[serde(rename_all = "camelCase")]
    Overwrite {
        /// Must be `true`: the user confirmed that the original is replaced for good.
        confirmed_irreversible: bool,
        /// Must be `true` to save over a read-only original (the attribute is cleared and put back).
        allow_readonly: bool,
    },
}

/// What a save command returns.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    pub outcome: ReplaceOutcome,
    /// The file's entry as it is now, after a save that replaced the original; `None` after a copy.
    pub file: Option<FileSummary>,
}

/// The save mode for `choice`; `None` when the user cancels the Save As dialog, which opens in the
/// original's folder and suggests the name a copy would get.
fn save_mode(
    window: &WebviewWindow,
    registry: &FileRegistry,
    id: FileId,
    choice: SaveChoice,
) -> Result<Option<SaveMode>, AppError> {
    let mode = match choice {
        SaveChoice::Copy => SaveMode::Copy {
            suffix: DEFAULT_COPY_SUFFIX.to_owned(),
        },
        SaveChoice::Overwrite {
            confirmed_irreversible,
            allow_readonly,
        } => SaveMode::OverwriteInPlace {
            confirmed_irreversible,
            allow_readonly,
        },
        SaveChoice::SaveAs => {
            let (original, _) = registry.lookup(id)?;
            let mut dialog = window
                .dialog()
                .file()
                .set_parent(window)
                .set_title("Save the changed PDF as")
                .add_filter("PDF document", &["pdf"]);
            if let Some(folder) = original.parent() {
                dialog = dialog.set_directory(folder);
            }
            let suggested = derive_copy_path(&original, DEFAULT_COPY_SUFFIX)
                .ok()
                .and_then(|copy| copy.file_name()?.to_str().map(str::to_owned));
            if let Some(name) = suggested {
                dialog = dialog.set_file_name(name);
            }
            let Some(chosen) = dialog.blocking_save_file() else {
                return Ok(None);
            };
            let destination = chosen.into_path().map_err(|_| {
                AppError::SaveFailed("the chosen place is not a folder on this computer".to_owned())
            })?;
            SaveMode::CopyToPath(destination)
        }
    };
    Ok(Some(mode))
}

/// After a save that replaced the original, the registry takes the saved file as the one it holds; after a
/// failed one, the original as the attempt left it. Either way the user can carry on, or try again, without
/// adding the file anew.
fn finish_save(
    registry: &FileRegistry,
    id: FileId,
    in_place: bool,
    saved: Result<ReplaceOutcome, SaveError>,
) -> Result<SaveResult, AppError> {
    match saved {
        Ok(mut outcome) => {
            // A copy is not in the list. A saved file that could not be read back already carries the
            // pipeline's own warning saying so.
            let file = match (in_place, outcome.placed) {
                (true, Some(placed)) => match registry.refresh_after_save(id, placed) {
                    Ok(summary) => Some(summary),
                    Err(_) => {
                        outcome.warnings.push(NOT_READ_BACK.to_owned());
                        None
                    }
                },
                _ => None,
            };
            Ok(SaveResult { outcome, file })
        }
        Err(SaveError {
            error,
            original_after,
        }) => {
            if let Some(after) = original_after {
                let _ = registry.refresh_after_save(id, after);
            }
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_choices_come_as_the_frontend_sends_them() {
        let parse = |text: &str| serde_json::from_str::<SaveChoice>(text);
        assert_eq!(parse(r#"{"mode":"copy"}"#).unwrap(), SaveChoice::Copy);
        assert_eq!(parse(r#"{"mode":"saveAs"}"#).unwrap(), SaveChoice::SaveAs);
        assert_eq!(
            parse(r#"{"mode":"overwrite","confirmedIrreversible":true,"allowReadonly":false}"#)
                .unwrap(),
            SaveChoice::Overwrite {
                confirmed_irreversible: true,
                allow_readonly: false
            }
        );
        // An overwrite must say both things; a path is not a choice.
        assert!(parse(r#"{"mode":"overwrite"}"#).is_err());
        assert!(parse(r#"{"mode":"copyToPath","path":"C:\\x.pdf"}"#).is_err());
    }

    #[test]
    fn strip_options_are_off_unless_asked_for() {
        let request: PdfStripRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(request, PdfStripRequest::default());
        let request: PdfStripRequest = serde_json::from_str(
            r#"{"anonymiseCommentAuthors":true,"allowBreakingSignature":true}"#,
        )
        .unwrap();
        assert!(request.anonymise_comment_authors && request.allow_breaking_signature);
    }

    #[test]
    fn edit_requests_come_as_the_frontend_sends_them() {
        use crate::engines::FieldEdit;
        use crate::engines::timestamps::typed_time::TypedTime;

        // As src/components/pdf/EditForm.tsx and PdfPanel.tsx build it.
        let request: PdfEditRequest = serde_json::from_str(
            r#"{"title":{"op":"set","value":"Report"},"author":{"op":"clear"},"subject":{"op":"leave"},
                "keywords":{"op":"leave"},"creator":{"op":"leave"},"producer":{"op":"leave"},
                "created":{"op":"set","value":{"kind":"local","iso":"2024-07-15T14:30:00"}},
                "modified":{"op":"leave"},"removeOtherEntries":true,"newDocumentId":false,
                "allowBreakingSignature":false}"#,
        )
        .unwrap();
        assert_eq!(
            request.title,
            FieldEdit::Set {
                value: "Report".to_owned()
            }
        );
        assert_eq!(request.author, FieldEdit::Clear);
        assert_eq!(request.subject, FieldEdit::Leave);
        assert_eq!(
            request.created,
            FieldEdit::Set {
                value: TypedTime::Local {
                    year: 2024,
                    month: 7,
                    day: 15,
                    hour: 14,
                    minute: 30,
                    second: 0,
                    nanos: 0
                }
            }
        );
        assert_eq!(request.modified, FieldEdit::Leave);
        assert!(request.remove_other_entries);
        assert!(!request.new_document_id && !request.allow_breaking_signature);

        // A datetime-local input leaves out seconds that are zero; the form adds them, because Rust
        // refuses the time without them.
        let without_seconds =
            r#"{"created":{"op":"set","value":{"kind":"local","iso":"2024-07-15T14:30"}}}"#;
        assert!(serde_json::from_str::<PdfEditRequest>(without_seconds).is_err());
    }
}
