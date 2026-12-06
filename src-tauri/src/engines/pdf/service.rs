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
    /// The engine, or why there is none.
    qpdf: Result<Qpdf, AppError>,
    /// Why every save is refused although files can be inspected (no usable ExifTool), or `None`.
    no_saves: Option<AppError>,
    turn: Mutex<()>,
}

/// Added to why ExifTool cannot be used, when that is why a save is refused.
const SAVES_NEED_EXIFTOOL: &str = "MetaForge can show what a PDF carries, but it saves no PDF without checking the saved file with ExifTool.";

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
    /// refused; without a usable ExifTool, files can still be inspected but every save is refused (the
    /// engine cross-checks each copy with it). A program file that is missing is refused with
    /// [`AppError::PdfToolUnavailable`], whose advice is to reinstall; a program that is in place but
    /// cannot be used here with [`AppError::ToolCannotRun`], which says why.
    pub fn new(
        qpdf_program: Option<PathBuf>,
        exiftool_program: Option<PathBuf>,
        sidecar_dir: &Path,
    ) -> Self {
        let private_dir = sidecar_dir.join("tmp");
        let qpdf = match qpdf_program.filter(|program| program.is_file()) {
            None => Err(AppError::PdfToolUnavailable),
            Some(program) => match std::fs::create_dir_all(&private_dir) {
                Ok(()) => Ok(Qpdf::new(program, private_dir)),
                Err(error) => Err(AppError::ToolCannotRun(format!(
                    "MetaForge could not create its private working folder ({}), so it cannot read or change PDFs.",
                    error.kind()
                ))),
            },
        };
        let exiftool = match exiftool_program.filter(|program| program.is_file()) {
            None => Err(AppError::PdfToolUnavailable),
            Some(program) => exiftool::launch_spec(&program, sidecar_dir).map_err(|reason| {
                AppError::ToolCannotRun(format!("{reason} {SAVES_NEED_EXIFTOOL}"))
            }),
        };
        let (qpdf, no_saves) = match (qpdf, exiftool) {
            (Ok(qpdf), Ok(spec)) => (Ok(qpdf.with_exiftool(spec)), None),
            (Ok(qpdf), Err(why)) => (Ok(qpdf), Some(why)),
            (Err(why), _) => (Err(why), None),
        };
        Self {
            qpdf,
            no_saves,
            turn: Mutex::new(()),
        }
    }

    /// Waits until the jobs before this one have finished and returns the engine, which is this job's to use
    /// until the guard is dropped.
    pub fn job(&self) -> Result<(MutexGuard<'_, ()>, &Qpdf), AppError> {
        let qpdf = self.qpdf.as_ref().map_err(Clone::clone)?;
        // A job that panicked leaves nothing behind that the next one depends on.
        let turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        Ok((turn, qpdf))
    }

    /// Refuses at once, without waiting for a turn, when no save can succeed: there is no engine, or no
    /// ExifTool to check the saved file with. Meant for before the user is asked anything about a save.
    pub fn check_can_save(&self) -> Result<(), AppError> {
        self.qpdf.as_ref().map_err(Clone::clone)?;
        self.no_saves.clone().map_or(Ok(()), Err)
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
            assert_eq!(service.check_can_save(), Err(AppError::PdfToolUnavailable));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Programs that are in place but cannot work here are refused with why, not with advice to reinstall,
    /// which would not help.
    #[test]
    fn working_folders_that_cannot_be_made_are_named_as_the_reason() {
        let dir = scratch("folders");
        let qpdf = dir.join("qpdf.exe");
        let exiftool = dir.join("exiftool.exe");
        std::fs::write(&qpdf, b"").unwrap();
        std::fs::write(&exiftool, b"").unwrap();
        let reason = |result: Result<(), AppError>| match result {
            Err(AppError::ToolCannotRun(reason)) => reason,
            other => panic!("expected a reason, got {other:?}"),
        };

        // No private folder for qpdf: nothing can be read or saved.
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, b"a file where the folder should be").unwrap();
        let service = PdfService::new(Some(qpdf.clone()), Some(exiftool.clone()), &blocked);
        let why = reason(service.job().map(drop));
        assert!(
            why.contains("private working folder") && !why.contains("Reinstall"),
            "{why}"
        );
        assert_eq!(reason(service.check_can_save()), why);

        // No working folder for ExifTool: files can be inspected, but no save is started.
        let sidecar = dir.join("sidecar");
        std::fs::create_dir_all(&sidecar).unwrap();
        std::fs::write(sidecar.join("cwd"), b"a file where the folder should be").unwrap();
        let service = PdfService::new(Some(qpdf), Some(exiftool), &sidecar);
        let (turn, engine) = service.job().unwrap();
        assert!(engine.exiftool().is_none());
        drop(turn);
        let why = reason(service.check_can_save());
        assert!(
            why.contains("private working folder") && why.ends_with(SAVES_NEED_EXIFTOOL),
            "{why}"
        );
        assert!(!why.contains("Reinstall"), "{why}");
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
        assert_eq!(missing.check_can_save(), Err(AppError::PdfToolUnavailable));

        let found = PdfService::new(Some(qpdf), Some(exiftool), &sidecar);
        let (turn, engine) = found.job().unwrap();
        assert!(engine.exiftool().is_some());
        drop(turn);
        assert_eq!(found.check_can_save(), Ok(()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
