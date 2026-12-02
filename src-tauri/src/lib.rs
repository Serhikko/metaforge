//! MetaForge desktop backend.
#![deny(unsafe_code)]

mod commands;
mod engines;
mod error;
mod events;
mod ingest;
mod navigation;
mod platform;
mod registry;
#[cfg(test)]
mod security_audit;
mod time_fmt;
mod window;

use std::sync::Arc;

use engines::exiftool::ExifToolService;
use registry::FileRegistry;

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
            engines::exiftool::start_probe(app.handle());
            Ok(())
        })
        .run(tauri::generate_context!())
}
