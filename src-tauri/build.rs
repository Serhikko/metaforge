// Declaring the app's commands here makes Tauri generate an `allow-<command>` permission for each one and
// reject any command that no capability allows (ADR-009). Keep this list identical to
// `commands::COMMAND_NAMES` and to the invoke handler in lib.rs; the capability audit test enforces it.
const COMMANDS: &[&str] = &[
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

fn main() {
    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS));
    if let Err(error) = tauri_build::try_build(attributes) {
        panic!("tauri-build failed: {error:#}");
    }
}
