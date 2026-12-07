//! The media engine as the app runs it: the bundled ExifTool, its persistent reader, the file types it can
//! write (read once from `-listwf`), one save at a time, and a way to cancel that save.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager};

use crate::engines::exiftool::capability::{WritableTypes, parse_listwf};
use crate::engines::exiftool::reader::{ReadError, ReadOutput, Reader};
use crate::engines::exiftool::sidecar::{SidecarSpec, run_once};
use crate::engines::exiftool::{self, launch_spec};
use crate::error::AppError;
use crate::platform;

/// How ExifTool is run for the media engine.
#[derive(Clone, Debug)]
pub struct Tools {
    /// Works in the private folder (as an ASCII path), so files are named there by their bare names.
    pub spec: SidecarSpec,
    /// MetaForge's private folder, swept when the app starts.
    pub private_dir: PathBuf,
}

pub struct MediaService {
    tools: Result<Tools, AppError>,
    reader: Mutex<Option<Reader>>,
    writable: OnceLock<Result<WritableTypes, AppError>>,
    turn: Mutex<()>,
    cancel: AtomicBool,
}

impl MediaService {
    /// Finds the bundled ExifTool in the app's resources (in a development build, beside the program).
    pub fn from_app(app: &AppHandle, sidecar_dir: &Path) -> Self {
        let program = app
            .path()
            .resolve(exiftool::EXIFTOOL_RESOURCE, BaseDirectory::Resource)
            .ok()
            .map(|path| dunce::simplified(&path).to_path_buf());
        Self::new(program, sidecar_dir)
    }

    /// `sidecar_dir` is the app's private `sidecar` folder; ExifTool works in its `tmp` folder. Without
    /// the program every job is refused with [`AppError::MediaToolUnavailable`]; with a program that
    /// cannot run here, with [`AppError::ToolCannotRun`], which says why.
    pub fn new(exiftool_program: Option<PathBuf>, sidecar_dir: &Path) -> Self {
        let private_dir = sidecar_dir.join("tmp");
        let tools = match exiftool_program.filter(|program| program.is_file()) {
            None => Err(AppError::MediaToolUnavailable),
            Some(program) => tools(&program, sidecar_dir, &private_dir),
        };
        Self {
            tools,
            reader: Mutex::new(None),
            writable: OnceLock::new(),
            turn: Mutex::new(()),
            cancel: AtomicBool::new(false),
        }
    }

    pub fn tools(&self) -> Result<&Tools, AppError> {
        self.tools.as_ref().map_err(Clone::clone)
    }

    /// Refuses at once, without waiting for a turn, when no save can succeed.
    pub fn check_can_save(&self) -> Result<(), AppError> {
        self.tools().map(drop)
    }

    /// Runs one command on the persistent reader (started on first use, restarted after any failure).
    pub fn read(&self, args: &[&str], timeout: Duration) -> Result<ReadOutput, AppError> {
        let tools = self.tools()?;
        let mut reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        let reader = reader.get_or_insert_with(|| Reader::new(tools.spec.clone()));
        reader.run(args, timeout).map_err(read_error)
    }

    /// The file types the bundled ExifTool can write, read the first time they are needed.
    pub fn writable(&self) -> Result<&WritableTypes, AppError> {
        let tools = self.tools()?;
        self.writable
            .get_or_init(|| {
                let ran = run_once(
                    &tools.spec,
                    &[OsStr::new("-listwf")],
                    Duration::from_secs(60),
                    64 * 1024,
                )
                .map_err(|_| AppError::MediaToolUnavailable)?;
                parse_listwf(&ran.stdout).ok_or_else(|| {
                    AppError::MediaToolFailed(
                        "it did not list the file types it can write".to_owned(),
                    )
                })
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Waits until the save before this one has finished; the save is this job's until the guard is
    /// dropped. Clears any cancel request left from before, and returns the flag [`Self::cancel`] sets.
    pub fn job(&self) -> (MutexGuard<'_, ()>, &AtomicBool) {
        let turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
        self.cancel.store(false, Ordering::Relaxed);
        (turn, &self.cancel)
    }

    /// Asks the save that is running, if any, to stop.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn tools(program: &Path, sidecar_dir: &Path, private_dir: &Path) -> Result<Tools, AppError> {
    let mut spec = launch_spec(program, sidecar_dir).map_err(AppError::ToolCannotRun)?;
    std::fs::create_dir_all(private_dir).map_err(|error| {
        AppError::ToolCannotRun(format!(
            "MetaForge could not create its private working folder ({}), so it cannot read or change media files.",
            error.kind()
        ))
    })?;
    spec.work_dir = platform::ascii_path(private_dir).ok_or_else(|| {
        AppError::ToolCannotRun(
            "ExifTool cannot work in MetaForge's data folder in your Windows user profile: its path contains \
             characters outside the system's code page, and Windows has no short name for it."
                .to_owned(),
        )
    })?;
    Ok(Tools {
        spec,
        private_dir: private_dir.to_path_buf(),
    })
}

fn read_error(error: ReadError) -> AppError {
    match error {
        ReadError::Start(_) => AppError::MediaToolUnavailable,
        ReadError::TimedOut => AppError::MediaToolFailed("it did not finish in time".to_owned()),
        ReadError::OverCap => AppError::MediaTooMuchMetadata,
        ReadError::Desync => AppError::MediaToolFailed("it stopped unexpectedly".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "metaforge-media-service-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn without_exiftool_every_job_is_refused() {
        let dir = scratch("none");
        for program in [None, Some(dir.join("no-such-exiftool.exe"))] {
            let service = MediaService::new(program, &dir);
            assert_eq!(
                service.check_can_save(),
                Err(AppError::MediaToolUnavailable)
            );
            assert!(matches!(
                service.read(&["-ver"], Duration::from_secs(1)),
                Err(AppError::MediaToolUnavailable)
            ));
            assert!(matches!(
                service.writable(),
                Err(AppError::MediaToolUnavailable)
            ));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_private_folder_that_cannot_be_made_is_named_as_the_reason() {
        let dir = scratch("folder");
        let program = dir.join("exiftool.exe");
        std::fs::write(&program, b"").unwrap();
        let sidecar = dir.join("sidecar");
        std::fs::create_dir_all(&sidecar).unwrap();
        std::fs::write(sidecar.join("tmp"), b"a file where the folder should be").unwrap();
        let service = MediaService::new(Some(program), &sidecar);
        match service.check_can_save() {
            Err(AppError::ToolCannotRun(why)) => {
                assert!(why.contains("private working folder"), "{why}");
            }
            other => panic!("expected a reason, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_requests_do_not_outlive_their_job() {
        let dir = scratch("cancel");
        let service = MediaService::new(None, &dir);
        service.cancel();
        let (turn, cancel) = service.job();
        assert!(!cancel.load(Ordering::Relaxed));
        service.cancel();
        assert!(cancel.load(Ordering::Relaxed));
        drop(turn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
