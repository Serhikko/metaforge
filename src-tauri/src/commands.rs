//! IPC commands: thin, async, panic-guarded wrappers (CONVENTIONS §3). No command accepts a file path;
//! files are addressed by the opaque ids that Rust minted (ADR-009).
//!
//! Every change is saved in two phases (F3, PLAN M6): a `prepare_*` command writes and checks the changed
//! file in MetaForge's private folder and returns the values it changes, under a token; `commit_prepared`
//! saves exactly that file where the user chooses, and `discard_prepared` deletes it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::engines::exiftool::catalog::MediaEditRequest;
use crate::engines::exiftool::{ExifToolService, ExifToolStatus};
use crate::engines::media::{self, MediaReport, MediaService, MediaStripRequest};
use crate::engines::ooxml::presets::OfficeSaveRequest;
use crate::engines::ooxml::{self, OoxmlInspectReport};
use crate::engines::pdf::service::PdfService;
use crate::engines::pdf::{self, PdfEditRequest, PdfReport, PdfStripRequest};
use crate::engines::timestamps::rules::{OsTimestampReport, TimestampReport};
use crate::engines::timestamps::typed_time::TypedTime;
use crate::engines::timestamps::{
    self, AppliedOsTimestamps, build_timestamp_report, read_os_timestamps,
};
use crate::error::{AppError, guard};
use crate::ingest::{AddFilesResult, RejectedFile, ingest_paths};
use crate::platform::{self, AlternateStream, Snapshot};
use crate::preferences::{Preferences, PreferencesStore, Theme};
use crate::prepared::{
    ChangeKind, CheckedChange, Held, PreparedSave, PreparedSaves, PrivateFolder, commit_checked,
};
use crate::registry::{FileCheckStatus, FileId, FileRegistry, FileSummary};
use crate::router::{RouteDecision, route_reader};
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
    "list_other_streams",
    "identify_file",
    "inspect_pdf",
    "inspect_media",
    "inspect_office",
    "inspect_timestamps",
    "set_os_timestamps",
    "prepare_strip_pdf",
    "prepare_edit_pdf",
    "prepare_strip_media",
    "prepare_edit_media",
    "prepare_office_save",
    "cancel_media_save",
    "commit_prepared",
    "discard_prepared",
    "get_preferences",
    "set_theme",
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

/// Which engine reads the file, decided by its content (the magic-byte router), never by its name.
#[tauri::command]
pub async fn identify_file(
    id: String,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<RouteDecision, AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || {
        let mut verified = registry.open_verified(FileId::parse(&id)?, allow_cloud_recall)?;
        route_reader(&mut verified.file)
    })
    .await
}

/// An engine's report, with the file's dates in all three layers (ADR-002).
#[derive(Serialize)]
pub struct Inspected<T: Serialize> {
    #[serde(flatten)]
    report: T,
    timestamps: TimestampReport,
}

/// The file system's dates of a registered file, read through an attributes-only handle before anything
/// reads its content (N5), once the file is known to be still the one that was added.
fn os_times_first(
    registry: &FileRegistry,
    id: FileId,
    allow_cloud_recall: bool,
) -> Result<OsTimestampReport, AppError> {
    registry.check_before_open(id, allow_cloud_recall)?;
    let (path, _) = registry.lookup(id)?;
    read_os_timestamps(&path)
}

/// Reads what a PDF carries (PLAN §5.2). A file stored online only is read, which makes its sync program
/// download it, only when `allow_cloud_recall` is `true` (the user confirmed that).
#[tauri::command]
pub async fn inspect_pdf(
    id: String,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
    service: State<'_, Arc<PdfService>>,
) -> Result<Inspected<PdfReport>, AppError> {
    let registry = Arc::clone(&registry);
    let service = Arc::clone(&service);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        let os = os_times_first(&registry, id, allow_cloud_recall)?;
        let (_turn, qpdf) = service.job()?;
        let report = pdf::inspect_pdf(qpdf, &registry, id, allow_cloud_recall)?;
        let timestamps = build_timestamp_report(os, pdf::internal_timestamps(&report), None);
        Ok(Inspected { report, timestamps })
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
) -> Result<Inspected<MediaReport>, AppError> {
    let registry = Arc::clone(&registry);
    let service = Arc::clone(&service);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        let os = os_times_first(&registry, id, allow_cloud_recall)?;
        let report = media::inspect_media(&service, &registry, id, allow_cloud_recall, deep_scan)?;
        let internal = media::report::internal_timestamps(&report);
        let timestamps = build_timestamp_report(os, internal, None);
        Ok(Inspected { report, timestamps })
    })
    .await
}

/// Reads what an Office document carries (PLAN §5.1), with its dates in all three layers.
#[tauri::command]
pub async fn inspect_office(
    id: String,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<OoxmlInspectReport, AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        let os = os_times_first(&registry, id, allow_cloud_recall)?;
        let mut verified = registry.open_verified(id, allow_cloud_recall)?;
        ooxml::inspect_ooxml_reader(&mut verified.file, os)
    })
    .await
}

/// The file system's dates of a file no engine reads. Only attributes are read, so an online-only file is
/// not downloaded.
#[tauri::command]
pub async fn inspect_timestamps(
    id: String,
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<TimestampReport, AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || {
        let os = os_times_first(&registry, FileId::parse(&id)?, true)?;
        Ok(build_timestamp_report(os, Vec::new(), None))
    })
    .await
}

/// What `set_os_timestamps` returns.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OsTimestampsSet {
    /// The dates as the file system stored them.
    pub applied: AppliedOsTimestamps,
    /// The file's entry as it is now; `None` if the file could not be read again afterwards, which a
    /// note in `applied` says.
    pub file: Option<FileSummary>,
}

const DATES_NOT_READ_BACK: &str = "The dates were changed, but MetaForge could not check the file afterwards, so it now counts as changed on disk. Add it again before changing it further.";

/// Changes the original's Created and/or Modified dates in place (N7), after the user confirmed it in the
/// Timestamps tab. Its content is not touched. The dates are set only through a handle on which the file
/// is still the one that was added, and the registry then takes the file as this change left it.
#[tauri::command]
pub async fn set_os_timestamps(
    id: String,
    created: Option<TypedTime>,
    modified: Option<TypedTime>,
    registry: State<'_, Arc<FileRegistry>>,
) -> Result<OsTimestampsSet, AppError> {
    let registry = Arc::clone(&registry);
    run_blocking(move || set_dates(&registry, FileId::parse(&id)?, created, modified)).await
}

fn set_dates(
    registry: &FileRegistry,
    id: FileId,
    created: Option<TypedTime>,
    modified: Option<TypedTime>,
) -> Result<OsTimestampsSet, AppError> {
    if created.is_none() && modified.is_none() {
        return Err(AppError::InvalidProperty(
            "Choose a Created or a Modified date to set.".to_owned(),
        ));
    }
    // Only attributes are read: an online-only file is not downloaded.
    registry.check_before_open(id, true)?;
    let (path, recorded) = registry.lookup(id)?;
    let (mut applied, after) =
        timestamps::apply_os_timestamps_to(&path, recorded, created, modified)?;
    let file = entry_after_dates(registry, id, after, &mut applied);
    Ok(OsTimestampsSet { applied, file })
}

/// The file's entry once its dates are set. A sync program or scanner that touches the file in the moment
/// after does not make the change a failure: it was made, and a note says the file must be added again.
fn entry_after_dates(
    registry: &FileRegistry,
    id: FileId,
    after: Snapshot,
    applied: &mut AppliedOsTimestamps,
) -> Option<FileSummary> {
    match registry.refresh_after_save(id, after) {
        Ok(summary) => Some(summary),
        Err(_) => {
            applied.notes.push(DATES_NOT_READ_BACK.to_owned());
            None
        }
    }
}

/// Strip (PLAN §5.2), prepared: the PDF without its document information, XMP packets, application data
/// and page thumbnails, with new random `/ID` strings, written and checked privately.
#[tauri::command]
pub async fn prepare_strip_pdf(
    id: String,
    request: PdfStripRequest,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
    service: State<'_, Arc<PdfService>>,
    prepared: State<'_, Arc<PreparedSaves>>,
) -> Result<PreparedSave, AppError> {
    let registry = Arc::clone(&registry);
    let service = Arc::clone(&service);
    let prepared = Arc::clone(&prepared);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        service.check_can_save()?;
        registry.check_before_open(id, allow_cloud_recall)?;
        let (_turn, qpdf) = service.job()?;
        let change = pdf::prepare_pdf_strip(qpdf, &registry, id, &request, allow_cloud_recall)?;
        prepared.hold(ChangeKind::Pdf, change)
    })
    .await
}

/// Edit (PLAN §5.2), prepared: the requested document information and an XMP packet that matches it.
#[tauri::command]
pub async fn prepare_edit_pdf(
    id: String,
    request: PdfEditRequest,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
    service: State<'_, Arc<PdfService>>,
    prepared: State<'_, Arc<PreparedSaves>>,
) -> Result<PreparedSave, AppError> {
    let registry = Arc::clone(&registry);
    let service = Arc::clone(&service);
    let prepared = Arc::clone(&prepared);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        service.check_can_save()?;
        registry.check_before_open(id, allow_cloud_recall)?;
        let (_turn, qpdf) = service.job()?;
        let change = pdf::prepare_pdf_edit(qpdf, &registry, id, &request, allow_cloud_recall)?;
        prepared.hold(ChangeKind::Pdf, change)
    })
    .await
}

/// Strip (PLAN §5.3), prepared: the image without the metadata ExifTool can remove, keeping how it is
/// shown, or the video without its container tags and with its header dates set to zero. `job` names this
/// preparation for [`cancel_media_save`].
#[tauri::command]
pub async fn prepare_strip_media(
    id: String,
    request: MediaStripRequest,
    allow_cloud_recall: bool,
    job: String,
    registry: State<'_, Arc<FileRegistry>>,
    service: State<'_, Arc<MediaService>>,
    prepared: State<'_, Arc<PreparedSaves>>,
) -> Result<PreparedSave, AppError> {
    let registry = Arc::clone(&registry);
    let service = Arc::clone(&service);
    let prepared = Arc::clone(&prepared);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        service.check_can_save()?;
        registry.check_before_open(id, allow_cloud_recall)?;
        let turn = service.job(&job)?;
        let change = media::prepare_media_strip(
            &service,
            &registry,
            id,
            &request,
            allow_cloud_recall,
            turn.cancel(),
        )?;
        prepared.hold(ChangeKind::Media, change)
    })
    .await
}

/// Edit (PLAN §5.3), prepared: the image with the requested fields written. `job` names this preparation
/// for [`cancel_media_save`].
#[tauri::command]
pub async fn prepare_edit_media(
    id: String,
    request: MediaEditRequest,
    allow_cloud_recall: bool,
    job: String,
    registry: State<'_, Arc<FileRegistry>>,
    service: State<'_, Arc<MediaService>>,
    prepared: State<'_, Arc<PreparedSaves>>,
) -> Result<PreparedSave, AppError> {
    let registry = Arc::clone(&registry);
    let service = Arc::clone(&service);
    let prepared = Arc::clone(&prepared);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        service.check_can_save()?;
        registry.check_before_open(id, allow_cloud_recall)?;
        let turn = service.job(&job)?;
        let change = media::prepare_media_edit(
            &service,
            &registry,
            id,
            &request,
            allow_cloud_recall,
            turn.cancel(),
        )?;
        prepared.hold(ChangeKind::Media, change)
    })
    .await
}

/// A Corporate Clean, a Fresh Document or a custom edit of an Office document (PLAN §5.1), prepared.
#[tauri::command]
pub async fn prepare_office_save(
    id: String,
    request: OfficeSaveRequest,
    allow_cloud_recall: bool,
    registry: State<'_, Arc<FileRegistry>>,
    private: State<'_, Arc<PrivateFolder>>,
    prepared: State<'_, Arc<PreparedSaves>>,
) -> Result<PreparedSave, AppError> {
    let registry = Arc::clone(&registry);
    let private = Arc::clone(&private);
    let prepared = Arc::clone(&prepared);
    run_blocking(move || {
        let id = FileId::parse(&id)?;
        registry.check_before_open(id, allow_cloud_recall)?;
        let change = ooxml::prepare_ooxml_save(
            &registry,
            &private.0,
            id,
            &request,
            allow_cloud_recall,
            SystemTime::now(),
        )?;
        prepared.hold(ChangeKind::Office, change)
    })
    .await
}

/// Asks the media preparation started with `job` to stop, whether it is running or still waiting for its
/// turn. It then ends with [`AppError::SaveCancelled`] and leaves nothing behind. Other preparations are
/// not affected.
#[tauri::command]
pub async fn cancel_media_save(
    job: String,
    service: State<'_, Arc<MediaService>>,
) -> Result<(), AppError> {
    service.cancel(&job)
}

/// Saves the prepared change `token` names, exactly as it was checked, where `save` says (ADR-004).
/// `keep_original_dates` gives the saved file the original's Created and Modified dates. `None` when the
/// user cancelled the Save As dialog: the change stays prepared, as after any failure that may pass on a
/// second try. After a failure that means the change no longer fits the original (changed, replaced, gone
/// or no longer listed) the change is deleted, and must be prepared again.
#[tauri::command]
pub async fn commit_prepared(
    window: WebviewWindow,
    token: String,
    save: SaveChoice,
    keep_original_dates: bool,
    registry: State<'_, Arc<FileRegistry>>,
    journal: State<'_, Arc<StagingJournal>>,
    prepared: State<'_, Arc<PreparedSaves>>,
) -> Result<Option<SaveResult>, AppError> {
    let registry = Arc::clone(&registry);
    let journal = Arc::clone(&journal);
    let prepared = Arc::clone(&prepared);
    run_blocking(move || {
        commit_token(
            &registry,
            &journal,
            &prepared,
            &token,
            save,
            keep_original_dates,
            |original, kind| ask_in_dialog(&window, original, kind),
        )
    })
    .await
}

/// Deletes a prepared change that will not be saved. A token no longer held is ignored.
#[tauri::command]
pub async fn discard_prepared(
    token: String,
    prepared: State<'_, Arc<PreparedSaves>>,
) -> Result<(), AppError> {
    let prepared = Arc::clone(&prepared);
    run_blocking(move || {
        prepared.discard(&token);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn get_preferences(
    store: State<'_, Arc<PreferencesStore>>,
) -> Result<Preferences, AppError> {
    let store = Arc::clone(&store);
    run_blocking(move || Ok(store.get())).await
}

#[tauri::command]
pub async fn set_theme(
    theme: Theme,
    store: State<'_, Arc<PreferencesStore>>,
) -> Result<(), AppError> {
    let store = Arc::clone(&store);
    run_blocking(move || store.set_theme(theme)).await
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

/// What a commit returns.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    pub outcome: ReplaceOutcome,
    /// The file's entry as it is now, after a save that replaced the original; `None` after a copy.
    pub file: Option<FileSummary>,
}

/// The failures after which a prepared change no longer fits the original, or is no longer held: it is
/// deleted. The frontend's `STALE` set (src/hooks/useSaveFlow.ts) lists the same codes.
fn is_stale(error: &AppError) -> bool {
    matches!(
        error,
        AppError::FileChanged
            | AppError::FileReplaced
            | AppError::FileMissing
            | AppError::UnknownFile
            | AppError::PreparedChangeGone
    )
}

/// [`commit_prepared`]'s work. `ask_where` is the Save As dialog: the place the user chose for a change
/// of the original at the given path, or `None` when they cancelled.
fn commit_token(
    registry: &FileRegistry,
    journal: &Arc<StagingJournal>,
    prepared: &PreparedSaves,
    token: &str,
    save: SaveChoice,
    keep_original_dates: bool,
    ask_where: impl FnOnce(&Path, ChangeKind) -> Result<Option<PathBuf>, AppError>,
) -> Result<Option<SaveResult>, AppError> {
    let mut held = prepared.take(token)?;
    let result = commit_held(
        registry,
        journal,
        &mut held,
        save,
        keep_original_dates,
        ask_where,
    );
    match &result {
        // Saved: the change is deleted with `held`.
        Ok(Some(_)) => {}
        Err(error) if is_stale(error) => {}
        Ok(None) | Err(_) => prepared.restore(held),
    }
    result
}

fn commit_held(
    registry: &FileRegistry,
    journal: &Arc<StagingJournal>,
    held: &mut Held,
    save: SaveChoice,
    keep_original_dates: bool,
    ask_where: impl FnOnce(&Path, ChangeKind) -> Result<Option<PathBuf>, AppError>,
) -> Result<Option<SaveResult>, AppError> {
    let id = held.change.id;
    refuse_before_dialog(registry, &held.change, save)?;
    let Some(mode) = save_mode(registry, id, save, held.kind, ask_where)? else {
        return Ok(None);
    };
    let final_os_times = if keep_original_dates {
        original_dates(&held.change.original)?
    } else {
        TargetOsTimestamps::default()
    };
    let in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
    // A commit is not cancelled: it is a copy of a file already written and checked.
    let saved = commit_checked(
        &held.change,
        journal,
        registry,
        mode,
        final_os_times,
        &AtomicBool::new(false),
    );
    if let Err(SaveError {
        original_after: Some(after),
        ..
    }) = &saved
    {
        // The attempt touched the original (its change time moved) but left its content as it was: the
        // change still fits it, for a second try.
        held.change.snapshot = *after;
    }
    finish_save(registry, id, in_place, saved).map(Some)
}

/// Refuses at once what would refuse the save anyway, before the Save As dialog asks the user anything:
/// an overwrite that is not confirmed; an original that is no longer the file the change was made from
/// (changed, replaced or gone, or added again since); a read-only original whose replacement was not
/// allowed. Only attributes are read, so an online-only original is not downloaded. The commit checks the
/// original again where it acts (ADR-009).
fn refuse_before_dialog(
    registry: &FileRegistry,
    change: &CheckedChange,
    save: SaveChoice,
) -> Result<(), AppError> {
    if let SaveChoice::Overwrite {
        confirmed_irreversible: false,
        ..
    } = save
    {
        return Err(AppError::OverwriteNotConfirmed);
    }
    let attributes = registry.check_before_open(change.id, true)?;
    let (path, recorded) = registry.lookup(change.id)?;
    if path != change.original || recorded != change.snapshot {
        return Err(AppError::FileChanged);
    }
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

/// The original's Created and Modified dates, for a saved file that keeps them.
fn original_dates(original: &Path) -> Result<TargetOsTimestamps, AppError> {
    let file = platform::open_attributes_only(original)?;
    let times = platform::read_basic_times(&file)?;
    Ok(TargetOsTimestamps {
        created: times.created,
        modified: times.modified,
    })
}

fn dialog_title(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Pdf => "Save the changed PDF as",
        ChangeKind::Media => "Save the changed file as",
        ChangeKind::Office => "Save the changed document as",
    }
}

/// The Save As dialog's file type: a PDF, or a file of the original's own type (named by its extension,
/// when that is plain letters and digits).
fn dialog_filter(kind: ChangeKind, original: &Path) -> Option<(String, String)> {
    match kind {
        ChangeKind::Pdf => Some(("PDF document".to_owned(), "pdf".to_owned())),
        ChangeKind::Media | ChangeKind::Office => original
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

/// The native Save As dialog, in the original's folder, suggesting the name a copy would get.
fn ask_in_dialog(
    window: &WebviewWindow,
    original: &Path,
    kind: ChangeKind,
) -> Result<Option<PathBuf>, AppError> {
    let mut dialog = window
        .dialog()
        .file()
        .set_parent(window)
        .set_title(dialog_title(kind));
    if let Some((name, extension)) = dialog_filter(kind, original) {
        dialog = dialog.add_filter(name, &[extension.as_str()]);
    }
    if let Some(folder) = original.parent() {
        dialog = dialog.set_directory(folder);
    }
    let suggested = derive_copy_path(original, DEFAULT_COPY_SUFFIX)
        .ok()
        .and_then(|copy| copy.file_name()?.to_str().map(str::to_owned));
    if let Some(name) = suggested {
        dialog = dialog.set_file_name(name);
    }
    let Some(chosen) = dialog.blocking_save_file() else {
        return Ok(None);
    };
    chosen.into_path().map(Some).map_err(|_| {
        AppError::SaveFailed("the chosen place is not a folder on this computer".to_owned())
    })
}

/// The save mode for `choice`; `None` when the user cancels the Save As dialog.
fn save_mode(
    registry: &FileRegistry,
    id: FileId,
    choice: SaveChoice,
    kind: ChangeKind,
    ask_where: impl FnOnce(&Path, ChangeKind) -> Result<Option<PathBuf>, AppError>,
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
            let Some(destination) = ask_where(&original, kind)? else {
                return Ok(None);
            };
            save_as_mode(registry, id, destination)?
        }
    };
    Ok(Some(mode))
}

/// The mode for the place the user chose in the Save As dialog. The original itself, under any name, is
/// refused here: replacing it takes "Replace the original" and its confirmation. The commit refuses it
/// again, in case the file at that name changes in between.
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
    use crate::engines::FieldEdit;
    use crate::prepared::{DiffValue, SaveDiff};
    use crate::safety::staging::PrivateTempFile;
    use std::io::Write;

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

    /// As src/components/office/OfficeActions.tsx builds them.
    #[test]
    fn office_requests_come_as_the_frontend_sends_them() {
        use crate::engines::ooxml::parts::OoxmlKind;
        use crate::engines::ooxml::presets::OoxmlEditRequest;

        let parse = |text: &str| serde_json::from_str::<OfficeSaveRequest>(text);
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let clean =
            parse(r#"{"preset":"corporateClean","anonymiseTrackedChanges":false}"#).unwrap();
        assert_eq!(
            clean.to_edit_request(OoxmlKind::Docx, now).unwrap(),
            OoxmlEditRequest::corporate_clean(false)
        );
        let fresh = parse(
            r#"{"preset":"freshDocument","clearAuthors":true,"removeRsidsAndDocIds":false,"anonymiseTrackedChanges":false}"#,
        )
        .unwrap();
        assert_eq!(
            fresh.to_edit_request(OoxmlKind::Xlsx, now).unwrap(),
            OoxmlEditRequest::fresh_document(OoxmlKind::Xlsx, now, true, false).unwrap()
        );
        // The answer to tracked changes, as FlowStatus sends it after a refusal.
        let answered = parse(
            r#"{"preset":"freshDocument","clearAuthors":true,"removeRsidsAndDocIds":true,"anonymiseTrackedChanges":true}"#,
        )
        .unwrap()
        .to_edit_request(OoxmlKind::Docx, now)
        .unwrap();
        assert!(answered.anonymise_tracked_changes_override);
        assert!(answered.remove_rsids_and_doc_ids);
        assert!(
            parse(r#"{"preset":"freshDocument","clearAuthors":true,"removeRsidsAndDocIds":false}"#)
                .is_err(),
            "the answer is always sent"
        );

        let custom = |edit: &str| format!(r#"{{"preset":"custom","edit":{edit}}}"#);
        let edit = r#"{"title":{"op":"set","value":"Plan"},"subject":{"op":"leave"},
            "creator":{"op":"clear"},"keywords":{"op":"leave"},"description":{"op":"set","value":""},
            "lastModifiedBy":{"op":"leave"},"company":{"op":"leave"},"manager":{"op":"leave"},
            "created":{"op":"set","value":{"kind":"instant","iso":"2024-07-15T14:30:45Z"}},
            "modified":{"op":"leave"},"removeCommentsAndAuthors":true,"removeCustomProperties":false,
            "removeThumbnail":false,"removeRsidsAndDocIds":false,"removeExcelAbsPath":false,
            "removeSharepointCustomXml":false,"removeUnreferencedParts":false,
            "anonymiseTrackedChanges":false,"normaliseZipTimestamps1980":true}"#;
        let request = parse(&custom(edit))
            .unwrap()
            .to_edit_request(OoxmlKind::Docx, now)
            .unwrap();
        assert_eq!(
            request.title,
            FieldEdit::Set {
                value: "Plan".to_owned()
            }
        );
        assert_eq!(request.creator, FieldEdit::Clear);
        // An empty value clears the field.
        assert_eq!(request.description, FieldEdit::Clear);
        // Word keeps its dates to the minute.
        let FieldEdit::Set { value: created } = &request.created else {
            panic!("the created date is set");
        };
        assert_eq!(created.raw, "2024-07-15T14:30:00Z");
        assert!(request.remove_comments_and_authors && request.normalise_zip_timestamps_1980);
        assert!(!request.anonymise_tracked_changes_override);

        // Every field must be there, and nothing else may be.
        assert!(parse(&custom(r#"{"title":{"op":"leave"}}"#)).is_err());
        let with_extra = edit.replacen('{', r#"{"removeEverything":true,"#, 1);
        assert!(parse(&custom(&with_extra)).is_err());
        assert!(
            parse(r#"{"preset":"corporateClean","anonymiseTrackedChanges":false,"x":1}"#).is_err()
        );
        assert!(parse(r#"{"preset":"wipe"}"#).is_err());

        // Values XML cannot hold, or too long, are refused before anything is written.
        let control = edit.replace("Plan", "Pl\\u0007an");
        assert!(matches!(
            parse(&custom(&control)).unwrap().to_edit_request(OoxmlKind::Docx, now),
            Err(AppError::InvalidProperty(message)) if message.contains("title")
        ));
        let long = edit.replace("Plan", &"x".repeat(4097));
        assert!(matches!(
            parse(&custom(&long)).unwrap().to_edit_request(OoxmlKind::Docx, now),
            Err(AppError::InvalidProperty(message)) if message.contains("too long")
        ));
    }

    #[test]
    fn preferences_come_and_go_as_the_frontend_has_them() {
        assert_eq!(
            serde_json::to_string(&Preferences::default()).unwrap(),
            r#"{"theme":"dark"}"#
        );
        assert_eq!(
            serde_json::from_str::<Theme>(r#""light""#).unwrap(),
            Theme::Light
        );
        assert!(serde_json::from_str::<Theme>(r#""Light""#).is_err());
    }

    #[test]
    fn the_save_as_dialog_offers_the_original_type() {
        let filter = |kind: ChangeKind, path: &str| dialog_filter(kind, Path::new(path));
        assert_eq!(
            filter(ChangeKind::Pdf, "D:/a/report.pdf"),
            Some(("PDF document".to_owned(), "pdf".to_owned()))
        );
        assert_eq!(
            filter(ChangeKind::Media, "D:/a/photo.jpeg"),
            Some(("JPEG file".to_owned(), "jpeg".to_owned()))
        );
        assert_eq!(
            filter(ChangeKind::Office, "D:/a/plan.docx"),
            Some(("DOCX file".to_owned(), "docx".to_owned()))
        );
        assert_eq!(filter(ChangeKind::Media, "D:/a/photo"), None);
        assert_eq!(filter(ChangeKind::Media, "D:/a/photo.j;pg"), None);
    }

    #[test]
    fn edit_requests_come_as_the_frontend_sends_them() {
        // As src/components/pdf/EditForm.tsx builds it.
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

    /// A scratch folder with a registered stand-in file and a private folder, removed afterwards.
    struct Scratch {
        dir: PathBuf,
        original: PathBuf,
        registry: FileRegistry,
        id: FileId,
        journal: Arc<StagingJournal>,
        prepared: PreparedSaves,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("metaforge-commands-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("docs")).unwrap();
            std::fs::create_dir_all(dir.join("private")).unwrap();
            let original = dir.join("docs").join("report.pdf");
            std::fs::write(&original, b"%PDF-1.7 stand-in").unwrap();
            let registry = FileRegistry::default();
            let id = register(&registry, &original);
            let journal = Arc::new(StagingJournal::open(dir.join("journal")));
            Self {
                dir,
                original,
                registry,
                id,
                journal,
                prepared: PreparedSaves::default(),
            }
        }

        /// Holds a checked change of the registered file whose output is `bytes`; returns its token.
        fn prepare(&self, bytes: &[u8]) -> String {
            let (path, snapshot) = self.registry.lookup(self.id).unwrap();
            let (output, mut writer) =
                PrivateTempFile::create(&self.dir.join("private"), "change").unwrap();
            writer.write_all(bytes).unwrap();
            drop(writer);
            let change = CheckedChange {
                id: self.id,
                original: path,
                snapshot,
                output,
                notes: vec!["A note.".to_owned()],
                diff: SaveDiff::compare(
                    &[DiffValue::new("Document information", "Author", "Alex")],
                    &[],
                ),
            };
            self.prepared.hold(ChangeKind::Pdf, change).unwrap().token
        }

        fn commit(
            &self,
            token: &str,
            save: SaveChoice,
            keep_original_dates: bool,
            chosen: Option<PathBuf>,
        ) -> Result<Option<SaveResult>, AppError> {
            commit_token(
                &self.registry,
                &self.journal,
                &self.prepared,
                token,
                save,
                keep_original_dates,
                |_, _| Ok(chosen),
            )
        }

        fn private_files(&self) -> usize {
            std::fs::read_dir(self.dir.join("private")).unwrap().count()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn register(registry: &FileRegistry, path: &Path) -> FileId {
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

    /// A commit saves the prepared file as it is, once; what it refuses keeps the change for another try,
    /// unless the change no longer fits the original.
    #[test]
    fn a_prepared_change_is_saved_once_or_kept_for_another_try() {
        let scratch = Scratch::new("commit");
        let token = scratch.prepare(b"the changed file");

        // An overwrite must be confirmed; nothing is asked or saved, and the change stays.
        assert_eq!(
            scratch
                .commit(&token, overwrite(false, false), false, None)
                .err(),
            Some(AppError::OverwriteNotConfirmed)
        );
        // Save As cancelled: nothing saved, the change stays.
        assert!(
            scratch
                .commit(&token, SaveChoice::SaveAs, false, None)
                .unwrap()
                .is_none()
        );
        // Save As onto the original, under another name: refused, the change stays.
        assert_eq!(
            scratch
                .commit(
                    &token,
                    SaveChoice::SaveAs,
                    false,
                    Some(scratch.dir.join("docs").join("REPORT.PDF"))
                )
                .err(),
            Some(AppError::SaveAsOriginal)
        );
        assert_eq!(scratch.private_files(), 1);

        // Saved as a copy, with the change's notes; then the change is gone.
        let saved = scratch
            .commit(&token, SaveChoice::Copy, false, None)
            .unwrap()
            .unwrap();
        let copy = scratch.dir.join("docs").join("report_clean.pdf");
        assert_eq!(std::fs::read(&copy).unwrap(), b"the changed file");
        assert!(saved.outcome.warnings.contains(&"A note.".to_owned()));
        assert!(saved.file.is_none());
        assert_eq!(
            std::fs::read(&scratch.original).unwrap(),
            b"%PDF-1.7 stand-in"
        );
        assert_eq!(scratch.private_files(), 0);
        assert_eq!(
            scratch.commit(&token, SaveChoice::Copy, false, None).err(),
            Some(AppError::PreparedChangeGone)
        );

        // Saved in place: the registry takes the saved file.
        let token = scratch.prepare(b"replaced");
        let saved = scratch
            .commit(&token, overwrite(true, false), false, None)
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read(&scratch.original).unwrap(), b"replaced");
        assert_eq!(saved.file.unwrap().size_bytes, 8);
        assert!(scratch.registry.verify(scratch.id).is_ok());
    }

    /// A change made from a file that changed since is deleted, whatever the destination.
    #[test]
    fn a_change_that_no_longer_fits_the_original_is_deleted() {
        let scratch = Scratch::new("stale");
        let token = scratch.prepare(b"the changed file");
        std::fs::write(&scratch.original, b"edited elsewhere").unwrap();
        assert_eq!(
            scratch
                .commit(&token, SaveChoice::SaveAs, false, None)
                .err(),
            Some(AppError::FileChanged)
        );
        assert_eq!(scratch.private_files(), 0);
        assert_eq!(
            scratch.commit(&token, SaveChoice::Copy, false, None).err(),
            Some(AppError::PreparedChangeGone)
        );

        // Added again after the change was prepared: the change was made from the older file.
        let scratch = Scratch::new("readded");
        let token = scratch.prepare(b"the changed file");
        std::fs::write(&scratch.original, b"a newer version").unwrap();
        scratch.registry.register(&scratch.original).unwrap();
        assert_eq!(
            scratch.commit(&token, SaveChoice::Copy, false, None).err(),
            Some(AppError::FileChanged)
        );
        assert!(!scratch.dir.join("docs").join("report_clean.pdf").exists());
    }

    /// A saved copy can keep the original's Created and Modified dates.
    #[test]
    fn a_saved_copy_can_keep_the_originals_dates() {
        let scratch = Scratch::new("dates");
        let old = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
        let file = std::fs::File::options()
            .write(true)
            .open(&scratch.original)
            .unwrap();
        file.set_modified(old).unwrap();
        drop(file);
        scratch.registry.register(&scratch.original).unwrap();

        let token = scratch.prepare(b"kept dates");
        scratch
            .commit(&token, SaveChoice::Copy, true, None)
            .unwrap()
            .unwrap();
        let copy = scratch.dir.join("docs").join("report_clean.pdf");
        assert_eq!(std::fs::metadata(&copy).unwrap().modified().unwrap(), old);

        let token = scratch.prepare(b"new dates");
        let elsewhere = scratch.dir.join("docs").join("other.pdf");
        scratch
            .commit(&token, SaveChoice::SaveAs, false, Some(elsewhere.clone()))
            .unwrap()
            .unwrap();
        assert_ne!(
            std::fs::metadata(&elsewhere).unwrap().modified().unwrap(),
            old
        );
    }

    /// Choosing the original in the Save As dialog, under any name, is refused as soon as the dialog
    /// returns, with a message that says what to do instead.
    #[test]
    fn save_as_onto_the_original_is_refused_before_any_work() {
        let scratch = Scratch::new("save-as");
        let other_link = scratch.dir.join("docs").join("same-file.pdf");
        std::fs::hard_link(&scratch.original, &other_link).unwrap();
        for destination in [
            scratch.original.clone(),
            scratch.dir.join("docs").join("REPORT.PDF"),
            scratch.dir.join("docs").join(".").join("report.pdf"),
            other_link,
        ] {
            assert_eq!(
                save_as_mode(&scratch.registry, scratch.id, destination.clone()),
                Err(AppError::SaveAsOriginal),
                "{destination:?}"
            );
        }
        let elsewhere = scratch.dir.join("docs").join("report_clean.pdf");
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
    /// save.
    #[cfg(windows)]
    #[test]
    fn saves_that_cannot_succeed_are_refused_before_the_dialog() {
        const READ_ONLY: u32 = 0x1; // FILE_ATTRIBUTE_READONLY
        let scratch = Scratch::new("early");
        let token = scratch.prepare(b"changed");
        let held = scratch.prepared.take(&token).unwrap();
        let every_choice = [
            SaveChoice::Copy,
            SaveChoice::SaveAs,
            overwrite(true, false),
            overwrite(true, true),
        ];
        for save in every_choice {
            assert_eq!(
                refuse_before_dialog(&scratch.registry, &held.change, save),
                Ok(()),
                "{save:?}"
            );
        }
        assert_eq!(
            refuse_before_dialog(&scratch.registry, &held.change, overwrite(false, true)),
            Err(AppError::OverwriteNotConfirmed)
        );

        // A read-only original: only replacing it needs the user's leave.
        let attributes = platform::read_file_attributes(&scratch.original).unwrap();
        platform::write_file_attributes(&scratch.original, attributes | READ_ONLY).unwrap();
        scratch.registry.register(&scratch.original).unwrap();
        let token = scratch.prepare(b"changed");
        let locked = scratch.prepared.take(&token).unwrap();
        assert_eq!(
            refuse_before_dialog(&scratch.registry, &locked.change, overwrite(true, false)),
            Err(AppError::ReadOnlyFile)
        );
        for save in [SaveChoice::Copy, SaveChoice::SaveAs, overwrite(true, true)] {
            assert_eq!(
                refuse_before_dialog(&scratch.registry, &locked.change, save),
                Ok(()),
                "{save:?}"
            );
        }
        // So that the folder can be removed afterwards.
        platform::write_file_attributes(&scratch.original, attributes).unwrap();

        // A file that changed since it was added.
        std::fs::write(&scratch.original, b"changed").unwrap();
        for save in every_choice {
            assert_eq!(
                refuse_before_dialog(&scratch.registry, &locked.change, save),
                Err(AppError::FileChanged),
                "{save:?}"
            );
        }
    }

    /// The original's dates are changed only while it is the file that was added, and the registry then
    /// takes it as that change left it.
    #[test]
    fn the_originals_dates_change_only_on_the_file_that_was_added() {
        let scratch = Scratch::new("set-dates");
        let wanted = TypedTime::parse_iso("2020-02-03T04:05:06Z").unwrap();
        let set = set_dates(&scratch.registry, scratch.id, None, Some(wanted)).unwrap();
        assert_eq!(set.applied.modified, Some(wanted));
        assert_eq!(
            std::fs::metadata(&scratch.original)
                .unwrap()
                .modified()
                .unwrap(),
            wanted.to_system_time().unwrap()
        );
        assert!(scratch.registry.verify(scratch.id).is_ok());
        assert_eq!(
            set.file.as_ref().unwrap().modified_utc,
            "2020-02-03T04:05:06.0000000Z"
        );

        // A program that touches the file in the moment after does not make the change a failure.
        let (_, recorded) = scratch.registry.lookup(scratch.id).unwrap();
        std::fs::write(&scratch.original, b"touched right after").unwrap();
        let mut applied = set.applied.clone();
        assert!(entry_after_dates(&scratch.registry, scratch.id, recorded, &mut applied).is_none());
        assert_eq!(
            applied.notes.last().map(String::as_str),
            Some(DATES_NOT_READ_BACK)
        );

        assert!(matches!(
            set_dates(&scratch.registry, scratch.id, None, None),
            Err(AppError::InvalidProperty(_))
        ));
        std::fs::write(&scratch.original, b"edited elsewhere").unwrap();
        let before = std::fs::metadata(&scratch.original)
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            set_dates(&scratch.registry, scratch.id, None, Some(wanted)).err(),
            Some(AppError::FileChanged)
        );
        assert_eq!(
            std::fs::metadata(&scratch.original)
                .unwrap()
                .modified()
                .unwrap(),
            before
        );
    }
}
