// Declaring the app's commands here makes Tauri generate an `allow-<command>` permission for each one and
// reject any command that no capability allows (ADR-009). Keep this list identical to
// `commands::COMMAND_NAMES` and to the invoke handler in lib.rs; the capability audit test enforces it.
const COMMANDS: &[&str] = &[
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

fn main() {
    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS));
    if let Err(error) = tauri_build::try_build(attributes) {
        panic!("tauri-build failed: {error:#}");
    }
}
