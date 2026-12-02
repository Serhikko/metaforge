//! Events Rust sends to the frontend (mirrored in src/lib/ipc.ts). The frontend may listen, never emit:
//! the capability grants `core:event:allow-listen` and `allow-unlisten` only.

use serde::Serialize;
use tauri::{AppHandle, Emitter};

pub const MAIN_WINDOW: &str = "main";
pub const FILES_ADDED: &str = "files-added";
pub const DRAG_STATE: &str = "drag-state";
pub const EXIFTOOL_STATUS: &str = "exiftool-status";

#[derive(Clone, Copy, Debug, Serialize)]
pub struct DragState {
    pub active: bool,
}

/// Sends `payload` to the main window only. A failure means the window is gone; there is nobody to tell.
pub fn emit_to_main<S: Serialize + Clone>(app: &AppHandle, event: &str, payload: S) {
    let _ = app.emit_to(MAIN_WINDOW, event, payload);
}
