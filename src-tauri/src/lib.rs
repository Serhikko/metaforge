//! MetaForge desktop backend.
#![deny(unsafe_code)]

mod commands;
pub mod engines;
pub mod error;
mod events;
mod ingest;
mod navigation;
pub mod platform;
pub mod registry;
pub mod safety;
#[cfg(test)]
mod security_audit;
mod time_fmt;
mod window;

use std::sync::Arc;

use engines::exiftool::ExifToolService;
use registry::FileRegistry;
use tauri::Manager;

pub fn run() -> tauri::Result<()> {
    tauri::Builder::default()
        // Used from Rust only (commands::pick_files); the capability grants JavaScript no dialog permission.
        .plugin(tauri_plugin_dialog::init())
        .manage(Arc::new(FileRegistry::default()))
        .manage(Arc::new(ExifToolService::default()))
        .invoke_handler(tauri::generate_handler![
            commands::pick_files,
            commands::list_files,
            commands::forget_file,
            commands::check_file,
            commands::exiftool_status,
        ])
        .setup(|app| {
            window::create_main_window(app)?;
            if let Ok(data_dir) = app.path().app_local_data_dir() {
                let sidecar_tmp = data_dir.join("sidecar").join("tmp");
                tauri::async_runtime::spawn_blocking(move || {
                    let _ = safety::staging::sweep_orphan_temps(&[sidecar_tmp.as_path()]);
                });
            }
            engines::exiftool::start_probe(app.handle());
            Ok(())
        })
        .run(tauri::generate_context!())
}
