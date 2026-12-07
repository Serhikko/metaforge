//! The WebView2 environment of the main window, on Windows (ADR-024).
//!
//! wry 0.58 creates a window's environment itself unless it is given one, and it cannot turn on
//! `IsCustomCrashReportingEnabled`: without that option WebView2 sends its crash reports to Microsoft
//! whenever Windows' diagnostic data settings allow it. MetaForge creates the environment here with the
//! option on, so crash reports stay in the window's data folder (`EBWebView\Crashpad`), which the
//! uninstallers remove (ADR-023).
//!
//! Given an environment, wry skips its own `create_environment` (`src/webview2/mod.rs`), so this sets
//! what that would have set: the window's browser flags, browser extensions off, the language of Windows'
//! interface, the default scroll bars and the data folder Tauri gives the window. Compare the two again
//! whenever wry is updated. `security_audit.rs` checks that the window's configuration sets nothing else
//! the environment would carry.

#![allow(unsafe_code)]

use std::error::Error;
use std::path::Path;
use std::sync::mpsc;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_SCROLLBAR_STYLE_DEFAULT, CreateCoreWebView2EnvironmentWithOptions,
    ICoreWebView2Environment, ICoreWebView2EnvironmentOptions,
};
use webview2_com::{CoreWebView2EnvironmentOptions, CreateCoreWebView2EnvironmentCompletedHandler};
use windows_core::{HRESULT, HSTRING, PCWSTR};
use windows_sys::Win32::Foundation::E_POINTER;
use windows_sys::Win32::Globalization::{
    GetUserDefaultUILanguage, LCIDToLocaleName, LOCALE_ALLOW_NEUTRAL_NAMES,
};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

/// `LOCALE_NAME_MAX_LENGTH` (winnls.h): the longest locale name, with its terminating null.
const LOCALE_NAME_MAX_LENGTH: usize = 85;

/// Creates the environment of a window whose data folder is `data_dir` and whose browser flags are
/// `browser_args` (`additionalBrowserArgs` in tauri.conf.json, which replaces wry's default flags). Called
/// during setup on the main thread, where wry would create its own: it runs the thread's messages until
/// WebView2 answers.
pub fn create_environment(
    data_dir: &Path,
    browser_args: &str,
) -> Result<ICoreWebView2Environment, Box<dyn Error>> {
    // Tauri creates the window's data folder before wry uses it; here the environment comes first.
    std::fs::create_dir_all(data_dir)?;
    // WebView2 needs a single-threaded COM apartment on this thread, which wry enters just before it would
    // create the environment. Like wry, the result is ignored: an apartment already entered is kept
    // (S_FALSE), and one of another kind makes the creation below fail.
    // SAFETY: a plain call; the reserved pointer is null, as it must be.
    let _ = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };

    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: the setters write the cells the options' COM getters read. The object is new and not shared
    // yet, so nothing reads them while they are written.
    unsafe {
        options.set_additional_browser_arguments(browser_args.to_owned());
        options.set_are_browser_extensions_enabled(false);
        options.set_language(ui_language());
        options.set_scroll_bar_style(COREWEBVIEW2_SCROLLBAR_STYLE_DEFAULT);
        options.set_is_custom_crash_reporting_enabled(true);
    }
    let options = ICoreWebView2EnvironmentOptions::from(options);
    let data_dir = HSTRING::from(data_dir);

    let (sender, receiver) = mpsc::channel();
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |result, environment| {
            let created = result.and_then(|()| {
                environment.ok_or_else(|| {
                    windows_core::Error::new(HRESULT(E_POINTER), "WebView2 returned no environment")
                })
            });
            // The receiver is gone only if the wait below has already failed.
            let _ = sender.send(created);
            Ok(())
        },
    ));
    // SAFETY: the folder name, the options and the handler outlive the call, and WebView2 takes its own
    // references to the options and the handler. It calls the handler on this thread while the wait below
    // runs the thread's messages.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &data_dir, &options, &handler)
    }?;
    let environment = webview2_com::wait_with_pump(receiver)??;
    Ok(environment)
}

/// The language of Windows' interface as a locale name (`en-US`, for example), which wry gives WebView2
/// for its own menus and dialogs and for the Accept-Language header; empty, for WebView2's default, if
/// Windows has no name for it.
fn ui_language() -> String {
    let mut name = [0u16; LOCALE_NAME_MAX_LENGTH];
    // SAFETY: plain calls; `name` is writable for the length given.
    let written = unsafe {
        LCIDToLocaleName(
            u32::from(GetUserDefaultUILanguage()),
            name.as_mut_ptr(),
            LOCALE_NAME_MAX_LENGTH as i32,
            LOCALE_ALLOW_NEUTRAL_NAMES,
        )
    };
    // The count includes the terminating null; 0 means the call failed.
    let length = usize::try_from(written)
        .unwrap_or(0)
        .saturating_sub(1)
        .min(name.len());
    String::from_utf16_lossy(&name[..length])
}

#[cfg(test)]
mod tests {
    use super::ui_language;

    #[test]
    fn the_interface_language_is_a_locale_name_without_nulls() {
        let language = ui_language();
        assert!(!language.is_empty(), "Windows names its interface language");
        assert!(
            language
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "a locale name such as en-US, not {language:?}"
        );
    }
}
