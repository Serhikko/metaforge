//! IPC commands: thin, async, panic-guarded wrappers (CONVENTIONS §3). No command accepts a file path;
//! files are addressed by the opaque ids that Rust minted (ADR-009).

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::engines::exiftool::catalog::MediaEditRequest;
use crate::engines::exiftool::{ExifToolService, ExifToolStatus};
use crate::engines::media::{self, MediaReport, MediaService, MediaStripRequest};
use crate::engines::pdf::service::PdfService;
use crate::engines::pdf::{self, PdfEditRequest, PdfReport, PdfStripRequest};
use crate::error::{AppError, guard};
use crate::ingest::{AddFilesResult, RejectedFile, ingest_paths};
use crate::platform::{self, AlternateStream};
use crate::registry::{FileCheckStatus, FileId, FileRegistry, FileSummary};
use crate::safety::replace::{
    self, DEFAULT_COPY_SUFFIX, ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps,
    derive_copy_path, is_the_original,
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
    "list_other_streams",
    "inspect_media",
    "strip_media",
    "edit_media",
    "cancel_media_save",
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

/// The named data streams a file carries besides its content and the Windows download marker: what
/// replacing it keeps unless the user asks to remove them (ADR-021). Their names come from the file system
/// and are shown through visibleText().
#[tauri::command]
pub async fn list_other_streams(
    id: String,
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<Vec<AlternateStream>, AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || {
        let (path, recorded) = registry.lookup(FileId::parse(&id)?)?;
        replace::other_streams(&path, recorded)
    })
    .await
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
        refuse_early(
            service.check_can_save(),
            &registry,
            id,
            save,
            allow_cloud_recall,
        )?;
        let Some(mode) = save_mode(&window, &registry, id, save, SaveKind::Pdf)? else {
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
        refuse_early(
            service.check_can_save(),
            &registry,
            id,
            save,
            allow_cloud_recall,
        )?;
        let Some(mode) = save_mode(&window, &registry, id, save, SaveKind::Pdf)? else {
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

/// Reads what an image or video carries (PLAN §5.3). A file stored online only is read, which makes its
/// sync program download it, only when `allow_cloud_recall` is `true` (the user confirmed that).
/// `deep_scan` also reads embedded and timed metadata, which takes longer on a long video.
#[tauri::command]
pub async fn inspect_media(
    id: String,
    allow_cloud_recall: bool,
    deep_scan: bool,
    registry: State<'_, Arc<FileRegistry>>,
    service: State<'_, Arc<MediaService>>,
) -> Result<MediaReport, AppError> {
    let registry = Arc::clone(&registry);
    let service = Arc::clone(&service);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        media::inspect_media(&service, &registry, id, allow_cloud_recall, deep_scan)
    })
    .await
}

/// Strip (PLAN §5.3): saves the image without the metadata ExifTool can remove, keeping how it is shown,
/// or the video without its container tags and with its header dates set to zero. `None` when the user
/// cancelled the Save As dialog. `job` names this save for [`cancel_media_save`].
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn strip_media(
    window: WebviewWindow,
    id: String,
    request: MediaStripRequest,
    save: SaveChoice,
    allow_cloud_recall: bool,
    job: String,
    registry: State<'_, Arc<FileRegistry>>,
    journal: State<'_, Arc<StagingJournal>>,
    service: State<'_, Arc<MediaService>>,
) -> Result<Option<SaveResult>, AppError> {
    let registry = Arc::clone(&registry);
    let journal = Arc::clone(&journal);
    let service = Arc::clone(&service);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        refuse_early(
            service.check_can_save(),
            &registry,
            id,
            save,
            allow_cloud_recall,
        )?;
        let Some(mode) = save_mode(&window, &registry, id, save, SaveKind::Media)? else {
            return Ok(None);
        };
        let in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
        let turn = service.job(&job)?;
        let saved = media::save_media_strip(
            &service,
            &journal,
            &registry,
            id,
            &request,
            mode,
            TargetOsTimestamps::default(),
            allow_cloud_recall,
            turn.cancel(),
        );
        finish_save(&registry, id, in_place, saved).map(Some)
    })
    .await
}

/// Edit (PLAN §5.3): saves the image with the requested fields written. `None` when the user cancelled
/// the Save As dialog. `job` names this save for [`cancel_media_save`].
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn edit_media(
    window: WebviewWindow,
    id: String,
    request: MediaEditRequest,
    save: SaveChoice,
    allow_cloud_recall: bool,
    job: String,
    registry: State<'_, Arc<FileRegistry>>,
    journal: State<'_, Arc<StagingJournal>>,
    service: State<'_, Arc<MediaService>>,
) -> Result<Option<SaveResult>, AppError> {
    let registry = Arc::clone(&registry);
    let journal = Arc::clone(&journal);
    let service = Arc::clone(&service);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        refuse_early(
            service.check_can_save(),
            &registry,
            id,
            save,
            allow_cloud_recall,
        )?;
        let Some(mode) = save_mode(&window, &registry, id, save, SaveKind::Media)? else {
            return Ok(None);
        };
        let in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
        let turn = service.job(&job)?;
        let saved = media::save_media_edit(
            &service,
            &journal,
            &registry,
            id,
            &request,
            mode,
            TargetOsTimestamps::default(),
            allow_cloud_recall,
            turn.cancel(),
        );
        finish_save(&registry, id, in_place, saved).map(Some)
    })
    .await
}

/// Asks the media save started with `job` to stop, whether it is running or still waiting for its turn.
/// It then ends with [`AppError::SaveCancelled`] and leaves the original as it was, unless it had already
/// reached the replace itself, which completes. Other saves are not affected.
#[tauri::command]
pub async fn cancel_media_save(
    job: String,
    service: State<'_, Arc<MediaService>>,
) -> Result<(), AppError> {
    service.cancel(&job)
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
        /// Also remove the named data streams the original carried, other than the download marker
        /// (ADR-021). Off unless the request says otherwise.
        #[serde(default)]
        remove_other_streams: bool,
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

/// Which engine a save belongs to, for the Save As dialog's title and file type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveKind {
    Pdf,
    Media,
}

impl SaveKind {
    fn dialog_title(self) -> &'static str {
        match self {
            Self::Pdf => "Save the changed PDF as",
            Self::Media => "Save the changed file as",
        }
    }

    /// The Save As dialog's file type: a PDF, or a media file of the original's own type (named by its
    /// extension, when that is plain letters and digits).
    fn dialog_filter(self, original: &std::path::Path) -> Option<(String, String)> {
        match self {
            Self::Pdf => Some(("PDF document".to_owned(), "pdf".to_owned())),
            Self::Media => original
                .extension()
                .and_then(|extension| extension.to_str())
                .filter(|extension| {
                    (1..=8).contains(&extension.len())
                        && extension.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                .map(|extension| {
                    (
                        format!("{} file", extension.to_ascii_uppercase()),
                        extension.to_owned(),
                    )
                }),
        }
    }
}

/// The save mode for `choice`; `None` when the user cancels the Save As dialog, which opens in the
/// original's folder and suggests the name a copy would get.
fn save_mode(
    window: &WebviewWindow,
    registry: &FileRegistry,
    id: FileId,
    choice: SaveChoice,
    kind: SaveKind,
) -> Result<Option<SaveMode>, AppError> {
    let mode = match choice {
        SaveChoice::Copy => SaveMode::Copy {
            suffix: DEFAULT_COPY_SUFFIX.to_owned(),
        },
        SaveChoice::Overwrite {
            confirmed_irreversible,
            allow_readonly,
            remove_other_streams,
        } => SaveMode::OverwriteInPlace {
            confirmed_irreversible,
            allow_readonly,
            remove_other_streams,
        },
        SaveChoice::SaveAs => {
            let (original, _) = registry.lookup(id)?;
            let mut dialog = window
                .dialog()
                .file()
                .set_parent(window)
                .set_title(kind.dialog_title());
            if let Some((name, extension)) = kind.dialog_filter(&original) {
                dialog = dialog.add_filter(name, &[extension.as_str()]);
            }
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
            save_as_mode(registry, id, destination)?
        }
    };
    Ok(Some(mode))
}

/// The mode for the place the user chose in the Save As dialog. The original itself, under any name, is
/// refused here, before any work: replacing it takes "Replace the original" and its confirmation. The
/// commit refuses it again, in case the file at that name changes in between.
fn save_as_mode(
    registry: &FileRegistry,
    id: FileId,
    destination: PathBuf,
) -> Result<SaveMode, AppError> {
    let (original, recorded) = registry.lookup(id)?;
    if is_the_original(&destination, &original, recorded.identity) {
        return Err(AppError::SaveAsOriginal);
    }
    Ok(SaveMode::CopyToPath(destination))
}

/// Refuses at once what would refuse the save later anyway, whatever its destination: no tools to save
/// with (`can_save`, the engine's own check); a file that changed, or that is online-only while its
/// download was not allowed; an overwrite that is not confirmed, or that would replace a read-only original
/// the user did not allow. This runs before the Save As dialog asks the user anything and before the job
/// waits for its turn. The save checks all of it again where it acts (ADR-009).
fn refuse_early(
    can_save: Result<(), AppError>,
    registry: &FileRegistry,
    id: FileId,
    save: SaveChoice,
    allow_cloud_recall: bool,
) -> Result<(), AppError> {
    if let SaveChoice::Overwrite {
        confirmed_irreversible: false,
        ..
    } = save
    {
        return Err(AppError::OverwriteNotConfirmed);
    }
    can_save?;
    let attributes = registry.check_before_open(id, allow_cloud_recall)?;
    if let SaveChoice::Overwrite {
        allow_readonly: false,
        ..
    } = save
        && platform::attributes_indicate_read_only(attributes)
    {
        return Err(AppError::ReadOnlyFile);
    }
    Ok(())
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
                allow_readonly: false,
                remove_other_streams: false
            }
        );
        assert_eq!(
            parse(
                r#"{"mode":"overwrite","confirmedIrreversible":true,"allowReadonly":true,"removeOtherStreams":true}"#
            )
            .unwrap(),
            SaveChoice::Overwrite {
                confirmed_irreversible: true,
                allow_readonly: true,
                remove_other_streams: true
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
    fn media_requests_come_as_the_frontend_sends_them() {
        use crate::engines::exiftool::catalog::{FieldChange, MediaField};

        let strip: MediaStripRequest = serde_json::from_str("{}").unwrap();
        assert!(!strip.remove_colour_profile);
        let strip: MediaStripRequest =
            serde_json::from_str(r#"{"removeColourProfile":true}"#).unwrap();
        assert!(strip.remove_colour_profile);
        assert!(
            serde_json::from_str::<MediaStripRequest>(r#"{"removeColorProfile":true}"#).is_err()
        );

        let edit: MediaEditRequest = serde_json::from_str(
            r#"{"changes":[{"action":"set","field":"title","value":"Holiday"},
                {"action":"setList","field":"keywords","values":["a","b"]},
                {"action":"clear","field":"dateTaken"}]}"#,
        )
        .unwrap();
        assert_eq!(
            edit.changes,
            [
                FieldChange::Set {
                    field: MediaField::Title,
                    value: "Holiday".to_owned()
                },
                FieldChange::SetList {
                    field: MediaField::Keywords,
                    values: vec!["a".to_owned(), "b".to_owned()]
                },
                FieldChange::Clear {
                    field: MediaField::DateTaken
                },
            ]
        );
        // No tag names: only the fields MetaForge offers.
        assert!(
            serde_json::from_str::<MediaEditRequest>(
                r#"{"changes":[{"action":"set","field":"EXIF:Make","value":"x"}]}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<MediaEditRequest>(
                r#"{"changes":[{"action":"set","field":"title","value":"x","tag":"Make"}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn the_save_as_dialog_offers_the_original_type() {
        let filter = |kind: SaveKind, path: &str| kind.dialog_filter(std::path::Path::new(path));
        assert_eq!(
            filter(SaveKind::Pdf, "D:/a/report.pdf"),
            Some(("PDF document".to_owned(), "pdf".to_owned()))
        );
        assert_eq!(
            filter(SaveKind::Media, "D:/a/photo.jpeg"),
            Some(("JPEG file".to_owned(), "jpeg".to_owned()))
        );
        assert_eq!(filter(SaveKind::Media, "D:/a/photo"), None);
        assert_eq!(filter(SaveKind::Media, "D:/a/photo.j;pg"), None);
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

    /// A scratch folder with a registered stand-in PDF, removed afterwards.
    struct Scratch {
        dir: PathBuf,
        original: PathBuf,
        registry: FileRegistry,
        id: FileId,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("metaforge-commands-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let original = dir.join("report.pdf");
            std::fs::write(&original, b"%PDF-1.7 stand-in").unwrap();
            let registry = FileRegistry::default();
            let id = register(&registry, &original);
            Self {
                dir,
                original,
                registry,
                id,
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn register(registry: &FileRegistry, path: &std::path::Path) -> FileId {
        match registry.register(path).unwrap() {
            crate::registry::Registration::Added(summary) => FileId::parse(&summary.id).unwrap(),
            other => panic!("expected a new registration, got {other:?}"),
        }
    }

    fn overwrite(confirmed_irreversible: bool, allow_readonly: bool) -> SaveChoice {
        SaveChoice::Overwrite {
            confirmed_irreversible,
            allow_readonly,
            remove_other_streams: false,
        }
    }

    /// Choosing the original in the Save As dialog, under any name, is refused as soon as the dialog
    /// returns, with a message that says what to do instead.
    #[test]
    fn save_as_onto_the_original_is_refused_before_any_work() {
        let scratch = Scratch::new("save-as");
        let other_link = scratch.dir.join("same-file.pdf");
        std::fs::hard_link(&scratch.original, &other_link).unwrap();
        for destination in [
            scratch.original.clone(),
            scratch.dir.join("REPORT.PDF"),
            scratch.dir.join(".").join("report.pdf"),
            other_link,
        ] {
            assert_eq!(
                save_as_mode(&scratch.registry, scratch.id, destination.clone()),
                Err(AppError::SaveAsOriginal),
                "{destination:?}"
            );
        }
        let elsewhere = scratch.dir.join("report_clean.pdf");
        assert_eq!(
            save_as_mode(&scratch.registry, scratch.id, elsewhere.clone()),
            Ok(SaveMode::CopyToPath(elsewhere))
        );
        assert!(
            AppError::SaveAsOriginal
                .to_string()
                .contains("Replace the original")
        );
    }

    /// What would refuse a save whatever its destination is refused before the user is asked where to
    /// save, and before the job waits for its turn.
    #[cfg(windows)]
    #[test]
    fn saves_that_cannot_succeed_are_refused_before_the_dialog() {
        const READ_ONLY: u32 = 0x1; // FILE_ATTRIBUTE_READONLY
        let scratch = Scratch::new("early");
        let stand_in = |name: &str| {
            let program = scratch.dir.join(name);
            std::fs::write(&program, b"").unwrap();
            Some(program)
        };
        let sidecar = scratch.dir.join("sidecar");
        let service = PdfService::new(stand_in("qpdf.exe"), stand_in("exiftool.exe"), &sidecar);
        let without_tools = PdfService::new(None, None, &sidecar);
        let early = |service: &PdfService, id: FileId, save: SaveChoice| {
            refuse_early(service.check_can_save(), &scratch.registry, id, save, false)
        };
        let every_choice = [
            SaveChoice::Copy,
            SaveChoice::SaveAs,
            overwrite(true, false),
            overwrite(true, true),
        ];

        for save in every_choice {
            assert_eq!(early(&service, scratch.id, save), Ok(()), "{save:?}");
            assert_eq!(
                early(&without_tools, scratch.id, save),
                Err(AppError::PdfToolUnavailable),
                "{save:?}"
            );
        }
        assert_eq!(
            early(&service, scratch.id, overwrite(false, true)),
            Err(AppError::OverwriteNotConfirmed)
        );

        // A read-only original: only replacing it needs the user's leave.
        let locked = scratch.dir.join("locked.pdf");
        std::fs::write(&locked, b"%PDF-1.7 stand-in").unwrap();
        let attributes = platform::read_file_attributes(&locked).unwrap();
        platform::write_file_attributes(&locked, attributes | READ_ONLY).unwrap();
        let locked_id = register(&scratch.registry, &locked);
        assert_eq!(
            early(&service, locked_id, overwrite(true, false)),
            Err(AppError::ReadOnlyFile)
        );
        for save in [SaveChoice::Copy, SaveChoice::SaveAs, overwrite(true, true)] {
            assert_eq!(early(&service, locked_id, save), Ok(()), "{save:?}");
        }
        // So that the folder can be removed afterwards.
        platform::write_file_attributes(&locked, attributes).unwrap();

        // A file that changed since it was added.
        std::fs::write(&scratch.original, b"changed").unwrap();
        for save in every_choice {
            assert_eq!(
                early(&service, scratch.id, save),
                Err(AppError::FileChanged),
                "{save:?}"
            );
        }
    }
}
