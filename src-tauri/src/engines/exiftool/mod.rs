//! Bundled ExifTool (ADR-007, ADR-012): the launcher (sidecar.rs), the startup probe (probe.rs), the
//! persistent reader (reader.rs), its JSON (tags.rs), the fields a person can change (catalog.rs) and what
//! MetaForge does with each kind of file (capability.rs). The media engine (`engines::media`) uses them.

pub mod capability;
pub mod catalog;
mod probe;
pub mod reader;
pub mod sidecar;
pub mod tags;

use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager};

use crate::error::guard;
use crate::events::{self, EXIFTOOL_STATUS};
use crate::platform;
use sidecar::SidecarSpec;

/// Where the bundle puts ExifTool, relative to the resource directory
/// (tauri.conf.json maps `resources/exiftool/` to `exiftool/`).
pub(crate) const EXIFTOOL_RESOURCE: &str = "exiftool/exiftool.exe";
const PROBE_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ExifToolStatus {
    Checking,
    Ready {
        version: String,
        /// Something about this computer that can change how ExifTool runs.
        #[serde(skip_serializing_if = "Option::is_none")]
        warning: Option<String>,
    },
    Missing,
    Failed {
        reason: String,
    },
}

pub struct ExifToolService {
    status: Mutex<ExifToolStatus>,
}

impl Default for ExifToolService {
    fn default() -> Self {
        Self {
            status: Mutex::new(ExifToolStatus::Checking),
        }
    }
}

impl ExifToolService {
    pub fn status(&self) -> ExifToolStatus {
        self.status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set(&self, status: ExifToolStatus) {
        *self
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = status;
    }
}

/// Runs the probe in the background and reports the result through state and the `exiftool-status` event.
pub fn start_probe(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let status = guard(|| Ok(probe(&app))).unwrap_or_else(|error| ExifToolStatus::Failed {
            reason: error.to_string(),
        });
        if cfg!(debug_assertions) {
            eprintln!("[metaforge] ExifTool startup probe: {status:?}");
        }
        app.state::<Arc<ExifToolService>>().set(status.clone());
        events::emit_to_main(&app, EXIFTOOL_STATUS, status);
    });
}

fn probe(app: &AppHandle) -> ExifToolStatus {
    let Ok(program) = app
        .path()
        .resolve(EXIFTOOL_RESOURCE, BaseDirectory::Resource)
    else {
        return ExifToolStatus::Failed {
            reason: "Could not locate the app's bundled files.".to_owned(),
        };
    };
    let program = dunce::simplified(&program).to_path_buf();
    if !program.is_file() {
        return ExifToolStatus::Missing;
    }
    // App-private working and temp folders under %LOCALAPPDATA%\<identifier>\sidecar.
    let Ok(data_dir) = app.path().app_local_data_dir() else {
        return ExifToolStatus::Failed {
            reason: "Could not locate the app data folder.".to_owned(),
        };
    };
    match launch_spec(&program, &data_dir.join("sidecar")) {
        Ok(spec) => match probe::probe_version(&spec, PROBE_TIMEOUT) {
            ExifToolStatus::Ready { version, .. } => ExifToolStatus::Ready {
                version,
                warning: probe::perl_settings_warning(&platform::perl_registry_settings()),
            },
            other => other,
        },
        Err(reason) => ExifToolStatus::Failed { reason },
    }
}

/// Builds the launch paths: creates the private folders under `sidecar_dir` and converts every path to an
/// ASCII form, because the Windows ExifTool launcher uses ANSI file APIs (see `platform::ascii_path`).
/// The error is a sentence for the user.
pub fn launch_spec(program: &Path, sidecar_dir: &Path) -> Result<SidecarSpec, String> {
    let work_dir = sidecar_dir.join("cwd");
    let temp_dir = sidecar_dir.join("tmp");
    for dir in [&work_dir, &temp_dir] {
        std::fs::create_dir_all(dir).map_err(|error| {
            format!(
                "Could not create a private working folder ({}).",
                error.kind()
            )
        })?;
    }
    let ascii =
        |path: &Path, reason: &str| platform::ascii_path(path).ok_or_else(|| reason.to_owned());
    // The program is in the install folder, which the user chose; the working folders are in MetaForge's
    // data folder inside the Windows user profile, which reinstalling does not move.
    let program_reason = "ExifTool cannot run from a folder whose name contains characters outside the \
                          system's code page, and Windows has no short name for it. Reinstall MetaForge \
                          into a folder with a plain Latin name.";
    let data_reason = "ExifTool cannot work in MetaForge's data folder in your Windows user profile: its \
                       path contains characters outside the system's code page, and Windows has no short \
                       name for it.";
    Ok(SidecarSpec {
        program: ascii(program, program_reason)?,
        leading_args: Vec::new(),
        work_dir: ascii(&work_dir, data_reason)?,
        temp_dir: ascii(&temp_dir, data_reason)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
    }

    /// The ExifTool launcher fails from a folder name outside the ANSI code page (found in the M1 review);
    /// launch_spec must make it work through short names, as long as the volume creates them.
    #[cfg(windows)]
    #[test]
    fn bundled_exiftool_runs_from_a_non_ascii_folder() {
        let bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("exiftool");
        if !bundled.join("exiftool.exe").is_file() {
            eprintln!("skipped: run scripts/fetch-exiftool.ps1 to install the bundled ExifTool");
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "metaforge-\u{0422}\u{0435}\u{0441}\u{0442}-{}",
            std::process::id()
        ));
        let install = root.join("\u{6D4B}\u{8BD5}").join("exiftool");
        copy_dir(&bundled, &install);
        if platform::ascii_path(&install).is_none() {
            let _ = std::fs::remove_dir_all(&root);
            eprintln!("skipped: this volume creates no 8.3 short names");
            return;
        }
        let spec = launch_spec(&install.join("exiftool.exe"), &root.join("data")).unwrap();
        let status = probe::probe_version(&spec, Duration::from_secs(60));
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            matches!(status, ExifToolStatus::Ready { .. }),
            "probe from a non-ASCII folder failed: {status:?}"
        );
    }
}
