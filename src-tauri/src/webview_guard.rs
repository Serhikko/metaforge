//! The fail-closed half of the navigation guard (ADR-009), on Windows: a second WebView2
//! `NavigationStarting` handler on the main webview.
//!
//! The guard given to the window builder ([`crate::navigation::is_app_origin`]) only sees the URLs that
//! `url::Url` can parse: tauri-runtime-wry 2.13 lets every other navigation through. WebView2 calls an
//! event's handlers in the order they were added, and the navigation is cancelled if `Cancel` is set when
//! the last one returns. This handler, added after wry's, cancels every navigation that
//! [`may_navigate`] refuses, parsed or not, and never clears `Cancel`: what wry's handler cancelled stays
//! cancelled. A navigation whose URL cannot be read is cancelled too.

#![allow(unsafe_code)]

use std::error::Error;
use std::sync::mpsc;

use tauri::{Url, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2NavigationStartingEventArgs,
};
use webview2_com::{NavigationStartingEventHandler, take_pwstr};
use windows_core::PWSTR;

use crate::navigation::may_navigate;

/// Adds the handler to `window`'s webview. Called during setup, on the main thread, where Tauri runs
/// `with_webview` at once, before the window's page is served. If the handler cannot be added, MetaForge
/// does not start: no window is shown without it.
pub fn add_navigation_guard(
    window: &WebviewWindow,
    app_scheme: &'static str,
    dev_url: Option<Url>,
) -> Result<(), Box<dyn Error>> {
    let (sender, receiver) = mpsc::channel();
    window.with_webview(move |webview| {
        let controller = webview.controller();
        // SAFETY: the controller is the main webview's, live while its window is, and used on the main
        // thread that created it, where with_webview runs this closure.
        let added = unsafe { controller.CoreWebView2() }
            .and_then(|core| add_handler(&core, app_scheme, dev_url))
            .map_err(|error| error.to_string());
        let _ = sender.send(added);
    })?;
    match receiver.try_recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(format!("the navigation guard could not be added: {error}").into()),
        Err(_) => Err("the navigation guard was not added before the window opened".into()),
    }
}

fn add_handler(
    webview: &ICoreWebView2,
    app_scheme: &'static str,
    dev_url: Option<Url>,
) -> windows_core::Result<()> {
    let handler = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let allowed =
            navigation_uri(&args).is_ok_and(|uri| may_navigate(&uri, app_scheme, dev_url.as_ref()));
        if !allowed {
            // SAFETY: `args` is the arguments object of the event being raised, valid for this call.
            unsafe { args.SetCancel(true) }?;
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: `webview` is the main webview's live ICoreWebView2, on the thread that owns it; `token`
    // outlives the call. The handler stays registered for the webview's lifetime.
    unsafe { webview.add_NavigationStarting(&handler, &mut token) }
}

/// The URL WebView2 is about to navigate to.
fn navigation_uri(args: &ICoreWebView2NavigationStartingEventArgs) -> windows_core::Result<String> {
    let mut uri = PWSTR::null();
    // SAFETY: `args` is valid for this call. On success `Uri` stores a string WebView2 allocated with
    // CoTaskMemAlloc, which take_pwstr copies and frees.
    unsafe { args.Uri(&mut uri) }?;
    Ok(take_pwstr(uri))
}
