//! IPC commands: thin, async, panic-guarded wrappers (CONVENTIONS §3). No command accepts a file path;
//! files are addressed by the opaque ids that Rust minted (ADR-009).

use std::path::PathBuf;
use std::sync::Arc;

use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::engines::exiftool::{ExifToolService, ExifToolStatus};
use crate::error::{AppError, guard};
use crate::ingest::{AddFilesResult, RejectedFile, ingest_paths};
use crate::registry::{FileCheckStatus, FileId, FileRegistry, FileSummary};

/// Every command in the invoke handler. build.rs and capabilities/main.json must list exactly these
/// (enforced by the capability audit test).
#[cfg_attr(not(test), allow(dead_code))]
pub const COMMAND_NAMES: &[&str] = &[
    "pick_files",
    "list_files",
    "forget_file",
    "check_file",
    "exiftool_status",
];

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
