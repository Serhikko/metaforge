// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // The uninstallers run `metaforge.exe --sweep-journal` before they delete MetaForge's data folder
    // (ADR-023): it deletes the staged copies a crash left beside documents and exits, without a window.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len() == 1 && args[0] == "--sweep-journal" {
        metaforge_lib::sweep_journal();
        return;
    }
    if let Err(error) = metaforge_lib::run() {
        eprintln!("MetaForge could not start: {error}");
        std::process::exit(1);
    }
}
