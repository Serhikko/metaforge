//! The media engine as the app runs it: the bundled ExifTool, its persistent reader, the file types it can
//! write (read from `-listwf` the first time that succeeds), one inspection and one save at a time, and a
//! way to cancel a save by the job id the frontend gave it.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::thread;
use std::time::Duration;

use tauri::path::BaseDirectory;
use tauri::{AppHandle, Manager};

use crate::engines::exiftool::capability::{WritableTypes, parse_listwf};
use crate::engines::exiftool::reader::{ReadError, ReadOutput, Reader};
use crate::engines::exiftool::sidecar::{SidecarSpec, run_once};
use crate::engines::exiftool::{self, launch_spec};
use crate::error::AppError;
use crate::platform;

/// Cancel requests kept for saves that do not hold the turn: ones still waiting for it, ones that have
/// not asked for it yet, and ones that have ended. The oldest is forgotten first.
const CANCELS_KEPT: usize = 32;
/// How often a save waiting for its turn, or a read waiting for the reader, looks for a cancel request.
const WAIT_POLL: Duration = Duration::from_millis(20);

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
    writable: OnceLock<WritableTypes>,
    inspection: Mutex<()>,
    turn: Mutex<()>,
    jobs: Mutex<Jobs>,
}

/// The save that holds the turn, and cancel requests for saves that do not.
#[derive(Default)]
struct Jobs {
    running: Option<(String, Arc<AtomicBool>)>,
    /// Newest last, at most [`CANCELS_KEPT`].
    cancelled: VecDeque<String>,
}

/// One save's turn, which lasts until this is dropped.
pub struct JobTurn<'a> {
    jobs: &'a Mutex<Jobs>,
    cancel: Arc<AtomicBool>,
    _turn: MutexGuard<'a, ()>,
}

impl JobTurn<'_> {
    /// Set when the user cancels this save.
    pub fn cancel(&self) -> &AtomicBool {
        &self.cancel
    }
}

impl Drop for JobTurn<'_> {
    fn drop(&mut self) {
        lock(self.jobs).running = None;
    }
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
            inspection: Mutex::new(()),
            turn: Mutex::new(()),
            jobs: Mutex::new(Jobs::default()),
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
    /// Waiting for the reader and the command itself both end with [`AppError::SaveCancelled`] when
    /// `cancel` is set.
    pub fn read(
        &self,
        args: &[&str],
        timeout: Duration,
        cancel: &AtomicBool,
    ) -> Result<ReadOutput, AppError> {
        let tools = self.tools()?;
        let mut reader = wait_for(&self.reader, || cancel.load(Ordering::Relaxed))?;
        let reader = reader.get_or_insert_with(|| Reader::new(tools.spec.clone()));
        reader.run(args, timeout, cancel).map_err(read_error)
    }

    /// The file types the bundled ExifTool can write, read the first time they are needed. A reading that
    /// failed is not kept: the next call tries again.
    pub fn writable(&self) -> Result<&WritableTypes, AppError> {
        let tools = self.tools()?;
        if let Some(types) = self.writable.get() {
            return Ok(types);
        }
        let ran = run_once(
            &tools.spec,
            &[OsStr::new("-listwf")],
            Duration::from_secs(60),
            64 * 1024,
        )
        .map_err(|_| AppError::MediaToolUnavailable)?;
        let listed = match ran.status {
            None => {
                return Err(AppError::MediaToolFailed(
                    "it did not finish in time".to_owned(),
                ));
            }
            Some(status) if status.success() && !ran.stdout_over_cap => parse_listwf(&ran.stdout),
            Some(_) => None,
        };
        let types = listed.ok_or_else(|| {
            AppError::MediaToolFailed("it did not list the file types it can write".to_owned())
        })?;
        Ok(self.writable.get_or_init(|| types))
    }

    /// Waits until the inspection before this one has finished; this one lasts until the guard is
    /// dropped. One at a time, so inspections cannot fill the drive with private copies all at once.
    pub fn inspection(&self) -> MutexGuard<'_, ()> {
        lock(&self.inspection)
    }

    /// Waits until the save before this one has finished, then gives the save the frontend named `id`
    /// its turn, which lasts until the returned guard is dropped. Ends with [`AppError::SaveCancelled`]
    /// instead when `id` was cancelled before it took its turn.
    pub fn job(&self, id: &str) -> Result<JobTurn<'_>, AppError> {
        check_job_id(id)?;
        let turn = wait_for(&self.turn, || take(&mut lock(&self.jobs).cancelled, id))?;
        let mut jobs = lock(&self.jobs);
        // A request that arrived after the last look.
        if take(&mut jobs.cancelled, id) {
            return Err(AppError::SaveCancelled);
        }
        let cancel = Arc::new(AtomicBool::new(false));
        jobs.running = Some((id.to_owned(), Arc::clone(&cancel)));
        drop(jobs);
        Ok(JobTurn {
            jobs: &self.jobs,
            cancel,
            _turn: turn,
        })
    }

    /// Asks the save named `id` to stop: at once when it holds the turn, or before it starts when it has
    /// not taken its turn yet. A save that has ended, and every other save, is not affected.
    pub fn cancel(&self, id: &str) -> Result<(), AppError> {
        check_job_id(id)?;
        let mut jobs = lock(&self.jobs);
        let jobs = &mut *jobs;
        if let Some((running, flag)) = &jobs.running
            && running == id
        {
            flag.store(true, Ordering::Relaxed);
        } else if !jobs.cancelled.iter().any(|cancelled| cancelled == id) {
            if jobs.cancelled.len() == CANCELS_KEPT {
                jobs.cancelled.pop_front();
            }
            jobs.cancelled.push_back(id.to_owned());
        }
        Ok(())
    }
}

/// A job id as the frontend makes them: 32 lowercase hexadecimal digits.
fn check_job_id(id: &str) -> Result<(), AppError> {
    if id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(AppError::Internal)
    }
}

/// Removes `id` from `cancelled`; whether it was there.
fn take(cancelled: &mut VecDeque<String>, id: &str) -> bool {
    match cancelled.iter().position(|request| request == id) {
        Some(at) => {
            cancelled.remove(at);
            true
        }
        None => false,
    }
}

/// Takes `mutex` once it is free, or ends with [`AppError::SaveCancelled`] as soon as `cancelled` says so.
fn wait_for<T>(
    mutex: &Mutex<T>,
    cancelled: impl Fn() -> bool,
) -> Result<MutexGuard<'_, T>, AppError> {
    loop {
        if cancelled() {
            return Err(AppError::SaveCancelled);
        }
        match mutex.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => thread::sleep(WAIT_POLL),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
        ReadError::Cancelled => AppError::SaveCancelled,
        ReadError::OverCap => AppError::MediaTooMuchMetadata,
        ReadError::Desync => AppError::MediaToolFailed("it stopped unexpectedly".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";
    const C: &str = "00000000000000000000000000000000";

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
                service.read(&["-ver"], Duration::from_secs(1), &AtomicBool::new(false)),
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
    fn a_cancel_reaches_only_the_save_it_names() {
        let dir = scratch("cancel");
        let service = MediaService::new(None, &dir);
        let turn = service.job(A).unwrap();
        service.cancel(B).unwrap();
        assert!(!turn.cancel().load(Ordering::Relaxed));
        service.cancel(A).unwrap();
        assert!(turn.cancel().load(Ordering::Relaxed));
        drop(turn);
        // B was cancelled before it asked for its turn, so it never starts.
        assert_eq!(service.job(B).err(), Some(AppError::SaveCancelled));
        // A cancel that arrives after its save ended does not reach the next one.
        service.cancel(A).unwrap();
        let next = service.job(C).unwrap();
        assert!(!next.cancel().load(Ordering::Relaxed));
        drop(next);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_cancelled_while_it_waits_never_takes_its_turn() {
        let dir = scratch("waiting");
        let service = MediaService::new(None, &dir);
        let first = service.job(A).unwrap();
        let seen = thread::scope(|scope| {
            let waiting = scope.spawn(|| service.job(B).map(drop));
            thread::sleep(Duration::from_millis(200));
            let was_waiting = !waiting.is_finished();
            service.cancel(B).unwrap();
            let asked = Instant::now();
            while !waiting.is_finished() && asked.elapsed() < Duration::from_secs(5) {
                thread::sleep(Duration::from_millis(10));
            }
            let stopped_waiting = waiting.is_finished();
            let first_cancelled = first.cancel().load(Ordering::Relaxed);
            // Ends A's turn, so B cannot wait forever if it was not stopped.
            drop(first);
            (
                was_waiting,
                stopped_waiting,
                first_cancelled,
                waiting.join().unwrap(),
            )
        });
        assert_eq!(seen, (true, true, false, Err(AppError::SaveCancelled)));
        // The turn is free again.
        drop(service.job(C).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_requests_kept_for_saves_not_running_are_bounded() {
        let dir = scratch("bounded");
        let service = MediaService::new(None, &dir);
        let ids: Vec<String> = (0..=CANCELS_KEPT).map(|n| format!("{n:032x}")).collect();
        for id in &ids {
            service.cancel(id).unwrap();
        }
        // The oldest request was forgotten; the others are kept.
        drop(service.job(&ids[0]).unwrap());
        assert_eq!(service.job(&ids[1]).err(), Some(AppError::SaveCancelled));
        assert_eq!(
            service.job(&ids[CANCELS_KEPT]).err(),
            Some(AppError::SaveCancelled)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn job_ids_must_be_what_the_frontend_makes() {
        let dir = scratch("ids");
        let service = MediaService::new(None, &dir);
        for bad in [
            "",
            "abc",
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef0123456789abcdef0",
            "0123456789abcdef0123456789abcdeg",
        ] {
            assert_eq!(service.job(bad).err(), Some(AppError::Internal), "{bad}");
            assert_eq!(service.cancel(bad), Err(AppError::Internal), "{bad}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
