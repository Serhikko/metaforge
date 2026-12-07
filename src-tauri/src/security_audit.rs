//! Capability and configuration audit (PLAN §7: "Capability & IPC audit in M1 + unit tests").
//!
//! These tests read the real config files at compile time and fail the build if a later change quietly widens
//! the IPC surface or weakens a security setting. Changing an assertion here is a security decision:
//! record it in docs/DECISIONS.md first.

use serde_json::Value;

use crate::commands::COMMAND_NAMES;

const CAPABILITY: &str = include_str!("../capabilities/main.json");
const CONFIG: &str = include_str!("../tauri.conf.json");
const BUILD_SCRIPT: &str = include_str!("../build.rs");
const LIB: &str = include_str!("lib.rs");

const EVENT_PERMISSIONS: &[&str] = &["core:event:allow-listen", "core:event:allow-unlisten"];

fn json(text: &str) -> Value {
    serde_json::from_str(text).expect("valid JSON")
}

fn permission_for(command: &str) -> String {
    format!("allow-{}", command.replace('_', "-"))
}

#[test]
fn the_capability_grants_only_app_commands_and_event_listening() {
    let capability = json(CAPABILITY);
    assert_eq!(
        capability["windows"],
        serde_json::json!(["main"]),
        "the capability must apply to the main window only"
    );
    assert!(
        capability.get("remote").is_none(),
        "no remote origins may call commands"
    );
    assert!(capability.get("webviews").is_none());

    let granted: Vec<&str> = capability["permissions"]
        .as_array()
        .expect("permissions array")
        .iter()
        .map(|permission| {
            permission
                .as_str()
                .expect("permissions are plain identifiers, without scopes")
        })
        .collect();
    let expected: Vec<String> = EVENT_PERMISSIONS
        .iter()
        .map(|p| (*p).to_owned())
        .chain(COMMAND_NAMES.iter().map(|c| permission_for(c)))
        .collect();
    let mut granted_sorted: Vec<&str> = granted.clone();
    granted_sorted.sort_unstable();
    let mut expected_sorted: Vec<&str> = expected.iter().map(String::as_str).collect();
    expected_sorted.sort_unstable();
    assert_eq!(
        granted_sorted, expected_sorted,
        "the capability must grant exactly the app commands plus event listening"
    );

    for permission in granted {
        for forbidden in [
            "fs:",
            "shell:",
            "opener:",
            "http:",
            "dialog:",
            "process:",
            "core:default",
            "core:webview",
            "core:window",
            "core:path",
        ] {
            assert!(
                !permission.starts_with(forbidden),
                "{permission} must not be granted to JavaScript"
            );
        }
        assert_ne!(
            permission, "core:event:allow-emit",
            "JavaScript must not emit events"
        );
        assert_ne!(
            permission, "core:event:allow-emit-to",
            "JavaScript must not emit events"
        );
    }
}

#[test]
fn every_command_is_declared_in_build_rs_and_registered_in_the_handler() {
    let handler = LIB
        .split("generate_handler![")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .expect("invoke handler in lib.rs");
    let registered: Vec<&str> = handler
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(|entry| entry.trim_start_matches("commands::"))
        .collect();
    let mut registered_sorted = registered.clone();
    registered_sorted.sort_unstable();
    let mut known: Vec<&str> = COMMAND_NAMES.to_vec();
    known.sort_unstable();
    assert_eq!(
        registered_sorted, known,
        "COMMAND_NAMES must match the invoke handler"
    );

    let declared = BUILD_SCRIPT
        .split("const COMMANDS")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .expect("COMMANDS in build.rs");
    for command in COMMAND_NAMES {
        assert!(
            declared.contains(&format!("\"{command}\"")),
            "{command} must be declared in build.rs AppManifest::commands"
        );
    }
    assert_eq!(
        declared.matches('"').count(),
        COMMAND_NAMES.len() * 2,
        "build.rs declares a command that is not registered"
    );
}

#[test]
fn the_config_keeps_the_security_settings() {
    let config = json(CONFIG);
    let app = &config["app"];
    assert_eq!(
        app["withGlobalTauri"], false,
        "window.__TAURI__ must not be injected"
    );

    let windows = app["windows"].as_array().expect("windows array");
    assert_eq!(windows.len(), 1);
    let main = &windows[0];
    assert_eq!(main["label"], "main");
    assert_eq!(
        main["create"], false,
        "the main window must be created in Rust so the navigation guard is attached"
    );
    assert_eq!(
        main["incognito"], true,
        "the webview must not keep a profile"
    );
    assert_ne!(main["devtools"], true, "devtools must not be forced on");
    // MetaForge creates the WebView2 environment (webview_env.rs, ADR-024) with the window's browser flags
    // and its own fixed choices for these, so a value set here would be ignored.
    for unapplied in [
        "dataDirectory",
        "data-directory",
        "browserExtensionsEnabled",
        "browser-extensions-enabled",
        "scrollBarStyle",
        "scroll-bar-style",
        "proxyUrl",
        "proxy-url",
    ] {
        assert!(
            main.get(unapplied).is_none(),
            "the main window sets {unapplied}, which its WebView2 environment does not apply"
        );
    }

    // Setting additionalBrowserArgs replaces wry's defaults, so they are repeated verbatim, followed by the
    // switches that stop WebView2's component updater and other background requests (verified with a NetLog
    // in M1; see docs/HANDOFF.md). WebView2's own required diagnostic data cannot be disabled by an app.
    let args: Vec<&str> = main["additionalBrowserArgs"]
        .as_str()
        .expect("additionalBrowserArgs")
        .split_whitespace()
        .collect();
    for required in [
        "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-domain-reliability",
        "--no-pings",
    ] {
        assert!(
            args.contains(&required),
            "additionalBrowserArgs must include {required}"
        );
    }
    assert!(
        !args.iter().any(|arg| arg.starts_with("--remote-debugging")),
        "no debugging port in shipped config"
    );

    let security = &app["security"];
    assert_eq!(security["capabilities"], serde_json::json!(["main-window"]));
    assert_ne!(security["dangerousDisableAssetCspModification"], true);
    let csp = security["csp"]
        .as_str()
        .expect("production CSP must be set");
    let directive = |name: &str| {
        csp.split(';')
            .map(str::trim)
            .find(|d| d.starts_with(&format!("{name} ")))
            .unwrap_or_default()
            .to_owned()
    };
    assert_eq!(
        directive("script-src"),
        "script-src 'self'",
        "no inline or eval scripts in production"
    );
    assert_eq!(directive("object-src"), "object-src 'none'");
    assert_eq!(directive("base-uri"), "base-uri 'none'");
    assert_eq!(directive("form-action"), "form-action 'none'");
    assert!(directive("default-src").starts_with("default-src 'self'"));
    assert!(!csp.contains("unsafe-eval"));
    // Every source of every directive, tokenized per directive so the last source keeps no ';'.
    for directive in csp.split(';') {
        let mut tokens = directive.split_whitespace();
        let Some(name) = tokens.next() else { continue };
        for source in tokens {
            if name == "connect-src" && (source == "ipc:" || source == "http://ipc.localhost") {
                continue;
            }
            let lowered = source.to_lowercase();
            assert!(
                !lowered.contains('*'),
                "{name} must not use wildcards: {source}"
            );
            for scheme in [
                "http:",
                "https:",
                "ws:",
                "wss:",
                "data:",
                "blob:",
                "filesystem:",
                "javascript:",
            ] {
                assert!(
                    !lowered.starts_with(scheme),
                    "{name} must not allow {source}"
                );
            }
            if name == "script-src" {
                assert!(
                    !lowered.contains("unsafe"),
                    "script-src must not allow {source}"
                );
            }
        }
    }

    let bundle = &config["bundle"];
    let resources = &bundle["resources"];
    assert_eq!(
        resources["resources/exiftool/"], "exiftool/",
        "ExifTool must be bundled from the fetched resources"
    );
    // qpdf (ADR-008): the program, its library and the three Microsoft runtime DLLs they import, side by side
    // so that Windows loads them from qpdf.exe's own folder, and the licence texts fetch-qpdf.ps1 adds. The
    // rest of the official build (headers, the 50 MB static library, other tools) stays out.
    for file in [
        "qpdf.exe",
        "qpdf30.dll",
        "msvcp140.dll",
        "vcruntime140.dll",
        "vcruntime140_1.dll",
    ] {
        assert_eq!(
            resources[format!("resources/qpdf/bin/{file}")],
            format!("qpdf/{file}"),
            "qpdf's {file} must be bundled from the fetched resources"
        );
    }
    assert_eq!(
        resources["resources/qpdf/licences/"], "qpdf/licences/",
        "qpdf's licence texts must be bundled with it"
    );
    // MetaForge's licence, the notices for the bundled programs and fonts, and the generated licence list
    // of the compiled-in crates and packages (scripts/gen-licences.mjs).
    for (source, target) in [
        ("../LICENSE", "LICENSE.txt"),
        ("../THIRD-PARTY-NOTICES", "THIRD-PARTY-NOTICES.txt"),
        ("../THIRD-PARTY-LICENSES.txt", "THIRD-PARTY-LICENSES.txt"),
    ] {
        assert_eq!(
            resources[source], target,
            "{source} must be installed as {target}"
        );
    }
    assert_eq!(
        resources.as_object().map(serde_json::Map::len),
        Some(10),
        "nothing else may be bundled"
    );
    let targets: Vec<&str> = bundle["targets"]
        .as_array()
        .expect("targets")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        targets.contains(&"nsis") && targets.contains(&"msi"),
        "ADR-005 ships both installers"
    );
}

#[test]
fn no_command_accepts_a_path() {
    // ADR-009: file paths never cross from JavaScript to Rust. Every command lives in commands.rs, and no
    // command signature (all lines up to its body) may mention a path-like type or argument.
    let source = include_str!("commands.rs");
    let commands: Vec<&str> = source.split("#[tauri::command]").skip(1).collect();
    assert_eq!(
        commands.len(),
        COMMAND_NAMES.len(),
        "every command must be defined in commands.rs"
    );
    for command in commands {
        let signature = command.split('{').next().unwrap_or_default();
        let lowered = signature.to_lowercase();
        for forbidden in ["path", "osstr", "url", "uri"] {
            assert!(
                !lowered.contains(forbidden),
                "a command takes a path-like argument: {signature}"
            );
        }
    }
}

#[test]
fn the_main_window_denies_downloads_and_new_windows() {
    let window = include_str!("window.rs");
    assert!(
        window.contains(".on_download(|_webview, _event| false)"),
        "every download must be cancelled"
    );
    assert!(window.contains(".on_new_window(|_url, _features| NewWindowResponse::Deny)"));
    assert!(window.contains(".on_navigation("));
}

#[test]
fn the_main_window_keeps_crash_reports_on_the_computer() {
    let window = include_str!("window.rs");
    assert!(
        window.contains(".with_environment(crate::webview_env::create_environment("),
        "the main window must use the WebView2 environment MetaForge creates (ADR-024)"
    );
    let environment = include_str!("webview_env.rs");
    assert!(environment.contains("options.set_is_custom_crash_reporting_enabled(true);"));
    assert!(environment.contains("options.set_are_browser_extensions_enabled(false);"));
}

#[test]
fn both_installers_delete_the_data_folder_on_uninstall() {
    // ADR-023: the NSIS uninstaller (a hook) and the MSI (a WiX fragment) delete
    // %LOCALAPPDATA%\org.metaforge.desktop, and the NSIS uninstaller's confirm page says so.
    let config = json(CONFIG);
    let windows = &config["bundle"]["windows"];
    assert_eq!(
        config["identifier"], "org.metaforge.desktop",
        "the hook and the fragment name the data folder after the identifier"
    );
    // ADR-022: before deleting it, both uninstallers run `metaforge.exe --sweep-journal`, which finds the
    // data folder without Tauri (lib.rs, data_dir), so it must be where Tauri puts it.
    assert_eq!(config["identifier"], crate::IDENTIFIER);
    assert!(
        config["app"].get("appDirectoriesOverride").is_none(),
        "the data folder must stay %LOCALAPPDATA%\\<identifier>, where the journal sweep looks"
    );
    let main = include_str!("main.rs");
    assert!(main.contains(r#"if args.len() == 1 && args[0] == "--sweep-journal" {"#));
    assert!(main.contains("metaforge_lib::sweep_journal();"));

    let nsis = &windows["nsis"];
    assert_eq!(nsis["installMode"], "currentUser");
    assert_eq!(nsis["installerHooks"], "./windows/installer-hooks.nsh");
    assert_eq!(
        nsis["customLanguageFiles"]["English"],
        "./windows/English.nsh"
    );
    let hooks = include_str!("../windows/installer-hooks.nsh");
    assert!(hooks.contains("!macro NSIS_HOOK_PREUNINSTALL"));
    assert!(hooks.contains(r#"ExecWait '"$INSTDIR\${MAINBINARYNAME}.exe" --sweep-journal'"#));
    assert!(hooks.contains("!macro NSIS_HOOK_POSTUNINSTALL"));
    assert!(hooks.contains(r#"RMDir /r "$LOCALAPPDATA\${BUNDLEID}""#));
    assert!(hooks.contains(r#"!define MUI_UNCONFIRMPAGE_TEXT_TOP "$(metaforgeUninstallConfirm)""#));
    let english = include_str!("../windows/English.nsh");
    assert!(english.contains(r"LangString metaforgeUninstallConfirm ${LANG_ENGLISH}"));
    assert!(english.contains(r"%LOCALAPPDATA%\${BUNDLEID}, is deleted too"));

    let wix = &windows["wix"];
    assert_eq!(
        wix["fragmentPaths"],
        serde_json::json!(["./windows/data-folder.wxs"])
    );
    assert_eq!(
        wix["componentRefs"],
        serde_json::json!(["MetaForgeDataFolder"])
    );
    let fragment = include_str!("../windows/data-folder.wxs");
    assert!(fragment.contains(
        r#"<SetProperty Id="METAFORGEDATAFOLDER" Value="[LocalAppDataFolder]org.metaforge.desktop""#
    ));
    assert!(fragment.contains(r#"<Component Id="MetaForgeDataFolder""#));
    assert!(
        fragment
            .contains(r#"<util:RemoveFolderEx On="uninstall" Property="METAFORGEDATAFOLDER" />"#)
    );
    // "Path" is the File Id of metaforge.exe in Tauri's MSI template; the sweep runs before the files go.
    assert!(fragment.contains(
        r#"<CustomAction Id="MetaForgeSweepJournal" FileKey="Path" ExeCommand="--sweep-journal" Execute="deferred" Impersonate="yes" Return="ignore" />"#
    ));
    assert!(fragment.contains(
        r#"<Custom Action="MetaForgeSweepJournal" Before="RemoveFiles">REMOVE~="ALL"</Custom>"#
    ));
}

#[test]
fn the_msi_does_not_install_into_the_setups_folder() {
    // Tauri's MSI template takes INSTALLDIR from the folder the per-user setup remembers under
    // HKCU\Software\<publisher>\<productName>. The per-machine MSI clears it when it came from there.
    let config = json(CONFIG);
    let key = format!(
        r"Software\{}\{}",
        config["bundle"]["publisher"].as_str().expect("publisher"),
        config["productName"].as_str().expect("productName")
    );
    let fragment = include_str!("../windows/data-folder.wxs");
    assert!(fragment.contains(&format!(
        r#"<RegistrySearch Id="MetaForgeSetupDir" Root="HKCU" Key="{key}" Type="raw" />"#
    )));
    assert!(fragment.contains(
        r#"<SetProperty Id="INSTALLDIR" Value="{}" After="AppSearch" Sequence="both">NOT Installed AND METAFORGESETUPDIR AND INSTALLDIR = METAFORGESETUPDIR</SetProperty>"#
    ));
}
