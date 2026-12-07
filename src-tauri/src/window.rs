//! Main window creation: navigation guard, no pop-up windows, and native drag-drop ingress.

use std::error::Error;
use std::sync::Arc;

use tauri::webview::NewWindowResponse;
use tauri::{App, AppHandle, DragDropEvent, Manager, WebviewWindowBuilder, WindowEvent};

use crate::error::guard;
use crate::events::{self, DRAG_STATE, DragState, FILES_ADDED, MAIN_WINDOW};
use crate::ingest::{AddFilesResult, ingest_paths};
use crate::navigation::is_app_origin;
use crate::registry::FileRegistry;

/// The window is declared in tauri.conf.json with `"create": false` so it can be built here with the
/// guards attached before it loads anything.
pub fn create_main_window(app: &App) -> Result<(), Box<dyn Error>> {
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == MAIN_WINDOW)
        .cloned()
        .ok_or("tauri.conf.json has no window labelled \"main\"")?;
    // The dev server is a legitimate origin only in debug builds; release builds have none.
    let dev_url = if cfg!(debug_assertions) {
        app.config().build.dev_url.clone()
    } else {
        None
    };

    let app_scheme = if config.use_https_scheme {
        "https"
    } else {
        "http"
    };

    #[cfg(windows)]
    let guard_dev_url = dev_url.clone();
    let builder = WebviewWindowBuilder::from_config(app.handle(), &config)?;
    // MetaForge creates the WebView2 environment so that crash reports stay on the computer (ADR-024), in
    // the data folder Tauri would give the window, with the window's browser flags.
    #[cfg(windows)]
    let builder = builder.with_environment(crate::webview_env::create_environment(
        &app.path().app_local_data_dir()?,
        config
            .additional_browser_args
            .as_deref()
            .ok_or("tauri.conf.json sets no browser flags for the main window")?,
    )?);
    let window = builder
        .on_navigation(move |url| is_app_origin(url, app_scheme, dev_url.as_ref()))
        .on_new_window(|_url, _features| NewWindowResponse::Deny)
        // Without a handler WebView2 saves any download (data:, blob:, same-origin) to the user's Downloads
        // folder; MetaForge never downloads anything, so every download is cancelled.
        .on_download(|_webview, _event| false)
        .build()?;
    // The builder's guard does not see URLs that cannot be parsed: a native handler refuses them too.
    #[cfg(windows)]
    crate::webview_guard::add_navigation_guard(&window, app_scheme, guard_dev_url)?;

    let handle = app.handle().clone();
    window.on_window_event(move |event| {
        if let WindowEvent::DragDrop(drag) = event {
            on_drag_drop(&handle, drag);
        }
    });
    Ok(())
}

fn on_drag_drop(app: &AppHandle, event: &DragDropEvent) {
    match event {
        DragDropEvent::Enter { .. } => {
            events::emit_to_main(app, DRAG_STATE, DragState { active: true })
        }
        DragDropEvent::Leave => events::emit_to_main(app, DRAG_STATE, DragState { active: false }),
        DragDropEvent::Drop { paths, .. } => {
            events::emit_to_main(app, DRAG_STATE, DragState { active: false });
            let app = app.clone();
            let paths = paths.clone();
            // Off the UI thread via Tauri's bounded blocking pool: a drop from a slow network share must not
            // freeze the window or spawn unbounded OS threads.
            tauri::async_runtime::spawn_blocking(move || {
                let registry = Arc::clone(app.state::<Arc<FileRegistry>>().inner());
                let result = guard(|| Ok(ingest_paths(&registry, &paths)))
                    .unwrap_or_else(|error| AddFilesResult::failed(&error));
                events::emit_to_main(&app, FILES_ADDED, result);
            });
        }
        _ => {}
    }
}
