//! The PDF engine as the app runs it: the bundled qpdf and ExifTool, found when the app starts, and one PDF
//! job at a time.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager};

use super::Qpdf;
use crate::engines::exiftool;
use crate::error::AppError;

/// Where the bundle puts qpdf, relative to the resource directory. tauri.conf.json copies `qpdf.exe`, its
/// library and the three Microsoft runtime DLLs they need into `qpdf/`, so Windows loads them from the
/// program's own folder.
const QPDF_RESOURCE: &str = "qpdf/qpdf.exe";

/// The engine, and a turn for each job. Every job runs qpdf and ExifTool (each allowed 1 GiB of memory) and
/// reads what they write, so jobs side by side could need several gigabytes: they take turns instead.
pub struct PdfService {
    qpdf: Option<Qpdf>,
    turn: Mutex<()>,
}

impl PdfService {
    /// Finds the bundled programs in the app's resources (in a development build, beside the program).
    pub fn from_app(app: &AppHandle, sidecar_dir: &Path) -> Self {
        let resource = |name: &str| {
            app.path()
                .resolve(name, BaseDirectory::Resource)
                .ok()
                .map(|path| dunce::simplified(&path).to_path_buf())
        };
        Self::new(
            resource(QPDF_RESOURCE),
            resource(exiftool::EXIFTOOL_RESOURCE),
            sidecar_dir,
        )
    }

    /// `sidecar_dir` is the app's private `sidecar` folder: qpdf works in its `tmp` folder (swept when the
    /// app starts), and ExifTool is launched as the startup probe launches it. Without qpdf every job is
    /// refused with [`AppError::PdfToolUnavailable`]; without a usable ExifTool, files can still be
    /// inspected but every save is refused with that error (the engine cross-checks each copy with it).
    pub fn new(
        qpdf_program: Option<PathBuf>,
        exiftool_program: Option<PathBuf>,
        sidecar_dir: &Path,
    ) -> Self {
        let private_dir = sidecar_dir.join("tmp");
        let qpdf = match qpdf_program {
            Some(program) if program.is_file() && std::fs::create_dir_all(&private_dir).is_ok() => {
                let exiftool = exiftool_program
                    .filter(|program| program.is_file())
                    .and_then(|program| exiftool::launch_spec(&program, sidecar_dir).ok());
                let qpdf = Qpdf::new(program, private_dir);
                Some(match exiftool {
                    Some(spec) => qpdf.with_exiftool(spec),
                    None => qpdf,
                })
            }
            _ => None,
        };
        Self {
            qpdf,
            turn: Mutex::new(()),
        }
    }

    /// Waits until the jobs before this one have finished and returns the engine, which is this job's to use
    /// until the guard is dropped.
    pub fn job(&self) -> Result<(MutexGuard<'_, ()>, &Qpdf), AppError> {
        let qpdf = self.qpdf.as_ref().ok_or(AppError::PdfToolUnavailable)?;
        // A job that panicked leaves nothing behind that the next one depends on.
        let turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        Ok((turn, qpdf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "metaforge-pdf-service-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn without_qpdf_every_job_is_refused() {
        let dir = scratch("none");
        for program in [None, Some(dir.join("no-such-qpdf.exe"))] {
            let service = PdfService::new(program, None, &dir);
            assert!(matches!(service.job(), Err(AppError::PdfToolUnavailable)));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exiftool_decides_whether_copies_can_be_saved() {
        let dir = scratch("exiftool");
        let qpdf = dir.join("qpdf.exe");
        let exiftool = dir.join("exiftool.exe");
        std::fs::write(&qpdf, b"").unwrap();
        std::fs::write(&exiftool, b"").unwrap();
        let sidecar = dir.join("sidecar");

        let missing = PdfService::new(
            Some(qpdf.clone()),
            Some(dir.join("no-such-exiftool.exe")),
            &sidecar,
        );
        let (turn, engine) = missing.job().unwrap();
        assert!(engine.exiftool().is_none());
        assert_eq!(engine.private_dir(), sidecar.join("tmp"));
        assert!(sidecar.join("tmp").is_dir());
        drop(turn);

        let found = PdfService::new(Some(qpdf), Some(exiftool), &sidecar);
        let (_turn, engine) = found.job().unwrap();
        assert!(engine.exiftool().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
