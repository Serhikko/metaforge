//! MetaForge desktop backend.
#![deny(unsafe_code)]

mod commands;
pub mod engines;
pub mod error;
mod events;
mod ingest;
mod navigation;
pub mod platform;
mod preferences;
pub mod prepared;
pub mod registry;
pub mod router;
pub mod safety;
#[cfg(test)]
mod security_audit;
mod time_fmt;
#[cfg(windows)]
mod webview_env;
#[cfg(windows)]
mod webview_guard;
mod window;

use std::path::PathBuf;
use std::sync::Arc;

use engines::exiftool::ExifToolService;
use engines::media::MediaService;
use engines::pdf::service::PdfService;
use preferences::PreferencesStore;
use prepared::{PreparedSaves, PrivateFolder};
use registry::FileRegistry;
use safety::staging::StagingJournal;
use tauri::Manager;

/// The identifier in tauri.conf.json. MetaForge's data folder is %LOCALAPPDATA%\<identifier>, the folder
/// Tauri's app_local_data_dir() gives and WebView2's data goes to (a test checks that they agree).
pub(crate) const IDENTIFIER: &str = "org.metaforge.desktop";

/// MetaForge's data folder, found as Tauri finds it, or a folder in the system temp folder if Windows
/// cannot say where %LOCALAPPDATA% is. The crash journal and the private working folder live in it.
fn data_dir() -> PathBuf {
    dirs::data_local_dir()
        .map(|dir| dir.join(IDENTIFIER))
        .unwrap_or_else(|| std::env::temp_dir().join("metaforge"))
}

/// `metaforge.exe --sweep-journal`, which the uninstallers run before they delete the data folder
/// (ADR-023). It sweeps the crash journal as a start does, so the staged copies a crash left beside
/// documents are deleted (ADR-022) before the journal that names them goes, and returns. It opens no
/// window and starts no WebView2; the entries of a save that a running copy of MetaForge is making are
/// skipped, as at a start.
pub fn sweep_journal() {
    let _ = StagingJournal::open(data_dir().join("staging-journal")).sweep();
}

pub fn run() -> tauri::Result<()> {
    tauri::Builder::default()
        // Used from Rust only (commands::pick_files); the capability grants JavaScript no dialog permission.
        .plugin(tauri_plugin_dialog::init())
        .manage(Arc::new(FileRegistry::default()))
        .manage(Arc::new(ExifToolService::default()))
        .manage(Arc::new(PreparedSaves::default()))
        .invoke_handler(tauri::generate_handler![
            commands::pick_files,
            commands::list_files,
            commands::forget_file,
            commands::check_file,
            commands::exiftool_status,
            commands::list_other_streams,
            commands::identify_file,
            commands::inspect_pdf,
            commands::inspect_media,
            commands::inspect_office,
            commands::inspect_timestamps,
            commands::set_os_timestamps,
            commands::prepare_strip_pdf,
            commands::prepare_edit_pdf,
            commands::prepare_strip_media,
            commands::prepare_edit_media,
            commands::prepare_office_save,
            commands::cancel_media_save,
            commands::commit_prepared,
            commands::discard_prepared,
            commands::get_preferences,
            commands::set_theme,
        ])
        .setup(|app| {
            window::create_main_window(app)?;
            // Every staged temporary file is journalled here first, so the files a crash or power cut
            // left beside users' documents can be found and removed on the next start (or by the
            // uninstallers, through sweep_journal). If the data folder cannot be resolved the journal
            // sits in the system temp folder; a save then still fails cleanly if even that cannot be
            // written.
            let data_dir = data_dir();
            let journal = Arc::new(StagingJournal::open(data_dir.join("staging-journal")));
            app.manage(Arc::clone(&journal));
            app.manage(Arc::new(PreferencesStore::new(
                data_dir.join("preferences.json"),
            )));
            // The private folder the bundled programs work in is swept before the PDF and media engines
            // can use it, so the sweep never removes a copy a job of this run is working on; and only
            // when no other copy of MetaForge is running, so never one of theirs either. This copy then
            // holds its claim until it exits. It is one local folder, so this is quick; the journal,
            // which can name files in many folders, is swept in the background.
            let sidecar_dir = data_dir.join("sidecar");
            let (claim, _) = safety::staging::claim_private_dirs(
                &sidecar_dir.join("tmp.lock"),
                &[sidecar_dir.join("tmp").as_path()],
            );
            app.manage(claim);
            let pdf = PdfService::from_app(app.handle(), &sidecar_dir);
            app.manage(Arc::new(pdf));
            let media = MediaService::from_app(app.handle(), &sidecar_dir);
            app.manage(Arc::new(media));
            // The Office engine prepares its changes in the same private folder, after the sweep.
            app.manage(Arc::new(PrivateFolder(sidecar_dir.join("tmp"))));
            tauri::async_runtime::spawn_blocking(move || {
                let _ = journal.sweep();
            });
            engines::exiftool::start_probe(app.handle());
            Ok(())
        })
        .run(tauri::generate_context!())
}
