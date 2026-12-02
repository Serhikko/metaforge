//! Navigation guard for the main webview (ADR-009): the window may only show MetaForge's own pages.
//! A link in metadata, a dropped file or injected script must not be able to load another origin.
//!
//! Known gap (M1 review): tauri-runtime-wry 2.13 calls this guard only for URLs that `url::Url` can parse and
//! allows the rest. The CSP blocks inline and eval'd script, which any such navigation would first need;
//! a fail-closed native WebView2 handler is planned for M6 hardening.

use tauri::Url;

/// True for the bundled app origin and, in debug builds only, the Vite dev server.
///
/// `app_scheme` is the scheme WebView2 serves the app from: `http`, or `https` when `useHttpsScheme` is set.
/// Tauri serves only that one; the other scheme would reach whatever listens on 127.0.0.1.
pub fn is_app_origin(url: &Url, app_scheme: &str, dev_url: Option<&Url>) -> bool {
    let plain = url.username().is_empty() && url.password().is_none() && url.port().is_none();
    // macOS and Linux serve the bundled frontend from tauri://localhost; WebView2 on Windows never does.
    if url.scheme() == "tauri" {
        return cfg!(not(windows)) && plain && url.host_str() == Some("localhost");
    }
    if url.scheme() == app_scheme && plain && url.host_str() == Some("tauri.localhost") {
        return true;
    }
    dev_url.is_some_and(|dev| same_origin(url, dev))
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn allows_the_bundled_app_on_its_served_scheme_only() {
        assert!(is_app_origin(&url("http://tauri.localhost/"), "http", None));
        assert!(is_app_origin(
            &url("http://tauri.localhost/index.html#files"),
            "http",
            None
        ));
        assert!(!is_app_origin(
            &url("https://tauri.localhost/"),
            "http",
            None
        ));
        assert!(is_app_origin(
            &url("https://tauri.localhost/"),
            "https",
            None
        ));
        assert!(!is_app_origin(
            &url("http://tauri.localhost/"),
            "https",
            None
        ));
    }

    #[test]
    fn tauri_scheme_is_only_an_app_origin_off_windows() {
        assert_eq!(
            is_app_origin(&url("tauri://localhost/"), "http", None),
            cfg!(not(windows))
        );
    }

    #[test]
    fn allows_the_dev_server_only_when_configured() {
        let dev = url("http://localhost:1420");
        assert!(is_app_origin(
            &url("http://localhost:1420/src/main.tsx"),
            "http",
            Some(&dev)
        ));
        assert!(!is_app_origin(&url("http://localhost:1420/"), "http", None));
        assert!(!is_app_origin(
            &url("http://localhost:1421/"),
            "http",
            Some(&dev)
        ));
        assert!(!is_app_origin(
            &url("https://localhost:1420/"),
            "http",
            Some(&dev)
        ));
    }

    #[test]
    fn blocks_everything_else() {
        let dev = url("http://localhost:1420");
        for blocked in [
            "https://example.com/",
            "http://tauri.localhost.example.com/",
            "http://tauri.localhost:8080/",
            "http://user@tauri.localhost/",
            "tauri://localhost:9000/",
            "tauri://evil/",
            "file:///C:/Users/someone/Documents/report.docx",
            "data:text/html,<script>alert(1)</script>",
            "javascript:alert(1)",
            "about:blank",
            "ftp://tauri.localhost/",
            "\\\\server\\share\\file.html",
        ] {
            let Ok(parsed) = Url::parse(blocked) else {
                continue;
            };
            assert!(
                !is_app_origin(&parsed, "http", Some(&dev)),
                "{blocked} must be blocked"
            );
        }
    }
}
