// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if let Err(error) = metaforge_lib::run() {
        eprintln!("MetaForge could not start: {error}");
        std::process::exit(1);
    }
}
