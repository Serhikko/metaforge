//! `spawn_sidecar()`: the only way MetaForge starts ExifTool (ADR-007, CONVENTIONS §2).
//!
//! - No shell: the program is started directly with an argument vector.
//! - `-config ""` is always the first ExifTool argument, so no `.ExifTool_config` (arbitrary Perl) is loaded
//!   from the user's home folder, the app folder or the current directory (E3).
//! - The environment is cleared and rebuilt from a short allow-list, so user variables such as EXIFTOOL_HOME
//!   and PERL5DB cannot reach the bundled runtime. Win32 Perl falls back to `HKCU\SOFTWARE\Perl` and
//!   `HKLM\SOFTWARE\Perl` for any `PERL*` variable that is absent, so PERL5LIB, PERLLIB and PERL5OPT are
//!   passed as empty values to stop that fallback. Perl also reads `lib`/`sitelib`/`vendorlib` folders from
//!   those keys (also with its version, such as `sitelib-5.32.1`), which no environment setting can block;
//!   the probe warns when such values exist.
//! - The working directory is an empty, app-private folder.
//! - On Windows: no console at all (`DETACHED_PROCESS`, so no console host process either), and a
//!   kill-on-close job object so the process dies with MetaForge. The job holds a single process, so
//!   ExifTool cannot start another program, and limits its memory to [`RUN_MEMORY_LIMIT`].

use std::ffi::{OsStr, OsString};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::platform::KillOnCloseJob;

/// Most of ExifTool's messages (standard error) that a one-shot run reads.
const MESSAGE_CAP: u64 = 64 * 1024;
/// Memory an ExifTool process may commit: an allocation beyond it fails and ExifTool stops, so data that
/// inflates without end (a compression bomb in a stream it decodes) cannot use up the computer's memory.
/// The same limit as qpdf's.
pub const RUN_MEMORY_LIMIT: usize = 1024 * 1024 * 1024;

/// How to launch ExifTool on this platform: `program leading_args... -config "" args...`.
/// On Windows `leading_args` is empty (exiftool.exe); on macOS/Linux (v1.1) it will hold the script path
/// for a system `perl`.
#[derive(Clone, Debug)]
pub struct SidecarSpec {
    pub program: PathBuf,
    pub leading_args: Vec<OsString>,
    /// Empty, app-private working directory.
    pub work_dir: PathBuf,
    /// App-private TEMP/TMP for the child.
    pub temp_dir: PathBuf,
}

/// A running sidecar. Field order matters: `child` is dropped before `_job`, and closing the job handle kills
/// whatever is still running in it.
pub struct Sidecar {
    pub child: Child,
    _job: KillOnCloseJob,
}

/// The full argument vector after the program name.
pub fn arguments(spec: &SidecarSpec, args: &[&OsStr]) -> Vec<OsString> {
    let mut all = spec.leading_args.clone();
    all.push("-config".into());
    all.push(OsString::new());
    all.extend(args.iter().map(|arg| arg.to_os_string()));
    all
}

/// Perl variables that could load or run code if they reached the bundled Perl from the registry.
#[cfg(windows)]
const PERL_VARIABLES_PINNED_EMPTY: &[&str] = &["PERL5LIB", "PERLLIB", "PERL5OPT"];

/// The complete environment the child sees.
pub fn minimal_env(spec: &SidecarSpec) -> Vec<(OsString, OsString)> {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut env = crate::platform::child_process_env(&spec.temp_dir);
    // Present but empty: Win32 Perl only consults the registry for PERL* variables that are missing.
    // (Not PERL_UNICODE: an empty value there means -CSDL and would change ExifTool's I/O encoding.)
    #[cfg(windows)]
    for name in PERL_VARIABLES_PINNED_EMPTY {
        env.push(((*name).into(), OsString::new()));
    }
    env
}

pub fn spawn_sidecar(spec: &SidecarSpec, args: &[&OsStr]) -> io::Result<Sidecar> {
    spawn_in(
        KillOnCloseJob::single_process(Some(RUN_MEMORY_LIMIT))?,
        spec,
        args,
    )
}

/// [`spawn_sidecar`] with the process put in `job`.
fn spawn_in(job: KillOnCloseJob, spec: &SidecarSpec, args: &[&OsStr]) -> io::Result<Sidecar> {
    let mut command = Command::new(&spec.program);
    command
        .args(arguments(spec, args))
        .env_clear()
        .envs(minimal_env(spec))
        .current_dir(&spec.work_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(crate::platform::DETACHED_PROCESS);
    }
    let mut child = command.spawn()?;
    if let Err(error) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(Sidecar { child, _job: job })
}

/// What a one-shot run ([`run_once`]) returned.
#[derive(Debug)]
pub struct RunOutput {
    /// How ExifTool exited, or `None` when it was stopped at the deadline or cancelled.
    pub status: Option<ExitStatus>,
    /// The run was stopped because its cancel flag was set ([`run_once_until`]).
    pub cancelled: bool,
    /// Standard output: at most the cap, plus one byte when ExifTool wrote more ([`Self::stdout_over_cap`]).
    pub stdout: Vec<u8>,
    /// ExifTool wrote more standard output than the cap allows.
    pub stdout_over_cap: bool,
    /// The first 64 KiB of ExifTool's messages.
    pub stderr: Vec<u8>,
}

/// Runs ExifTool once with `args` as [`spawn_sidecar`] does, with no standard input, and stops it at
/// `timeout`. Both output pipes are
/// drained at once so neither can fill up and stall it; a reader that reaches its cap stops, which closes
/// the pipe, so ExifTool's next write fails and it exits. Errors only when ExifTool cannot be started.
pub fn run_once(
    spec: &SidecarSpec,
    args: &[&OsStr],
    timeout: Duration,
    stdout_cap: usize,
) -> io::Result<RunOutput> {
    run_once_until(spec, args, timeout, stdout_cap, &AtomicBool::new(false))
}

/// [`run_once`], also stopped as soon as `cancel` is set ([`RunOutput::cancelled`]).
pub fn run_once_until(
    spec: &SidecarSpec,
    args: &[&OsStr],
    timeout: Duration,
    stdout_cap: usize,
    cancel: &AtomicBool,
) -> io::Result<RunOutput> {
    let mut sidecar = spawn_sidecar(spec, args)?;
    drop(sidecar.child.stdin.take());
    let stdout = sidecar.child.stdout.take();
    let stderr = sidecar.child.stderr.take();
    // One byte past the cap tells output cut off at the cap apart from output that ends exactly there.
    let stdout_limit = u64::try_from(stdout_cap)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let stdout_reader = thread::spawn(move || read_capped(stdout, stdout_limit));
    let stderr_reader = thread::spawn(move || read_capped(stderr, MESSAGE_CAP));

    let deadline = Instant::now() + timeout;
    let mut cancelled = false;
    let status = loop {
        match sidecar.child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if !cancel.load(Ordering::Relaxed) && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                cancelled = cancel.load(Ordering::Relaxed);
                let _ = sidecar.child.kill();
                let _ = sidecar.child.wait();
                break None;
            }
        }
    };
    // Closing the job kills anything the launcher left behind, which also unblocks the pipe readers.
    drop(sidecar);
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(RunOutput {
        status,
        cancelled,
        stdout_over_cap: stdout.len() > stdout_cap,
        stdout,
        stderr,
    })
}

/// What stops a run that writes a file ([`run_watched`]) before it ends by itself.
pub struct Watch<'a> {
    /// The file the run writes, which need not exist yet: its growth shows the run is making progress.
    pub output: &'a Path,
    /// Most bytes the output may reach.
    pub max_output_bytes: u64,
    /// Longest the output may go without growing.
    pub stall: Duration,
    /// Longest the whole run may take, however it progresses.
    pub ceiling: Duration,
    /// Set elsewhere to stop the run.
    pub cancel: &'a AtomicBool,
}

/// Why a watched run was stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    Cancelled,
    /// The output did not grow for [`Watch::stall`].
    Stalled,
    /// The output grew past [`Watch::max_output_bytes`].
    OutputTooLarge,
    /// The run reached [`Watch::ceiling`].
    TimedOut,
}

/// What a watched run returned.
#[derive(Debug)]
pub struct WatchedOutput {
    /// How ExifTool exited, or why it was stopped.
    pub status: Result<ExitStatus, Stopped>,
    /// The first 64 KiB of its standard output and of its messages.
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// How often a watched run is checked.
const WATCH_INTERVAL: Duration = Duration::from_millis(100);

/// Runs ExifTool once with `args` as [`run_once`] does, for a run that writes `watch.output`: instead of
/// one deadline it is stopped when its output stops growing, grows too large, the whole run takes too long,
/// or `watch.cancel` is set (E5, T5). A large video can take minutes to write while a run that hangs is
/// stopped soon. Errors only when ExifTool cannot be started.
pub fn run_watched(
    spec: &SidecarSpec,
    args: &[&OsStr],
    watch: &Watch,
) -> io::Result<WatchedOutput> {
    let mut sidecar = spawn_sidecar(spec, args)?;
    drop(sidecar.child.stdin.take());
    let stdout = sidecar.child.stdout.take();
    let stderr = sidecar.child.stderr.take();
    let stdout_reader = thread::spawn(move || read_capped(stdout, MESSAGE_CAP));
    let stderr_reader = thread::spawn(move || read_capped(stderr, MESSAGE_CAP));

    let started = Instant::now();
    let mut grown_at = started;
    let mut size = 0u64;
    let status = loop {
        match sidecar.child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(_) => break Err(Stopped::TimedOut),
        }
        let now = Instant::now();
        let current = std::fs::metadata(watch.output).map_or(0, |meta| meta.len());
        if current > size {
            size = current;
            grown_at = now;
        }
        let stopped = if watch.cancel.load(Ordering::Relaxed) {
            Some(Stopped::Cancelled)
        } else if size > watch.max_output_bytes {
            Some(Stopped::OutputTooLarge)
        } else if now.duration_since(grown_at) > watch.stall {
            Some(Stopped::Stalled)
        } else if now.duration_since(started) > watch.ceiling {
            Some(Stopped::TimedOut)
        } else {
            None
        };
        if let Some(why) = stopped {
            break Err(why);
        }
        thread::sleep(WATCH_INTERVAL);
    };
    if status.is_err() {
        let _ = sidecar.child.kill();
        let _ = sidecar.child.wait();
    }
    drop(sidecar);
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(WatchedOutput {
        status,
        stdout,
        stderr,
    })
}

fn read_capped<R: Read>(source: Option<R>, cap: u64) -> Vec<u8> {
    let Some(source) = source else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    let _ = source.take(cap).read_to_end(&mut bytes);
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> SidecarSpec {
        SidecarSpec {
            program: PathBuf::from("exiftool.exe"),
            leading_args: Vec::new(),
            work_dir: std::env::temp_dir(),
            temp_dir: std::env::temp_dir(),
        }
    }

    #[test]
    fn config_disable_comes_first() {
        let args = arguments(&spec(), &[OsStr::new("-ver")]);
        assert_eq!(
            args,
            vec![
                OsString::from("-config"),
                OsString::new(),
                OsString::from("-ver")
            ]
        );

        let mut perl = spec();
        perl.leading_args = vec![OsString::from("/opt/exiftool/exiftool")];
        let args = arguments(&perl, &[OsStr::new("-ver")]);
        assert_eq!(&args[1..3], &[OsString::from("-config"), OsString::new()]);
    }

    #[test]
    fn environment_is_an_allow_list() {
        let env = minimal_env(&spec());
        let names: Vec<String> = env
            .iter()
            .map(|(name, _)| name.to_string_lossy().to_uppercase())
            .collect();
        for forbidden in [
            "EXIFTOOL_HOME",
            "HOME",
            "USERPROFILE",
            "HOMEPATH",
            "APPDATA",
            "PERL5DB",
            "PERL_UNICODE",
        ] {
            assert!(
                !names.iter().any(|name| name == forbidden),
                "{forbidden} must not reach the sidecar"
            );
        }
        assert!(names.iter().any(|name| name == "PATH"));
    }

    #[cfg(windows)]
    #[test]
    fn code_loading_perl_variables_are_pinned_empty() {
        let env = minimal_env(&spec());
        for name in ["PERL5LIB", "PERLLIB", "PERL5OPT"] {
            let value = env
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value);
            assert_eq!(
                value,
                Some(&OsString::new()),
                "{name} must be present and empty"
            );
        }
    }
}
