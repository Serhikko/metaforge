//! Runs the bundled qpdf, MetaForge's PDF reader and writer (ADR-008 outcome, PLAN §5.2).
//!
//! qpdf runs as a separate program so that a crash, a hang or runaway memory use on a hostile file stays in
//! that process. The launch follows the same rules as ExifTool's (CONVENTIONS §2):
//!
//! - No shell: the program is started directly with an argument vector.
//! - The environment is cleared and rebuilt from a short allow-list ([`platform::child_process_env`]).
//! - qpdf only ever sees MetaForge's own private copies: the working folder is the app-private temp folder
//!   and every file is passed by its bare name, so neither the user's folders nor the Windows user name
//!   (which is part of the app data path) appear in its arguments, its messages or the files it writes.
//! - On Windows: no console window, and a job object that kills qpdf when MetaForge drops it, exits or
//!   crashes, and that caps qpdf's memory.
//! - Every run has a deadline and caps the output it reads.
//!
//! [`judge`] then reads qpdf's messages line by line: qpdf repairs damaged files silently where it can,
//! and the engine must refuse a file rather than write qpdf's guess at it (`docs/M4_PDF_SPIKE.md`).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::engines::exiftool::sidecar::SidecarSpec;
use crate::error::AppError;
use crate::platform::{self, KillOnCloseJob};

/// One qpdf run may take this long on a file of up to [`TIMEOUT_STEP_BYTES`]. The slowest file in the M4
/// corpus took under 18 seconds to write.
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
/// A save's runs on a larger file may take [`RUN_TIMEOUT`] for each part of this size, whole or begun
/// ([`Qpdf::for_file_of`]): `qpdf --check` decodes every picture, JPEG ones too, so checking a copy takes
/// longer the more picture data it holds (ADR-016).
const TIMEOUT_STEP_BYTES: u64 = 128 * 1024 * 1024;
/// Memory one qpdf process may commit. qpdf peaked at 74.7 MB on the M4 corpus.
const PROCESS_MEMORY_LIMIT: usize = 1024 * 1024 * 1024;
/// qpdf's messages are short; anything beyond this is cut off.
const STDERR_CAP: u64 = 256 * 1024;

/// The messages qpdf adds after warnings when it still finished: the long form after a write, the short
/// form after a JSON read (both seen with qpdf 12.4.2).
const SUCCEEDED_WITH_WARNINGS: [&str; 2] = [
    "qpdf: operation succeeded with warnings; resulting file may have some problems",
    "qpdf: operation succeeded with warnings",
];
/// qpdf's message when it has to rebuild a damaged cross-reference table.
const RECONSTRUCTS: &str = "Attempting to reconstruct cross-reference table";

/// Where the bundled qpdf is, the private folder it works in, and the bundled ExifTool that cross-checks
/// each written copy.
#[derive(Clone, Debug)]
pub struct Qpdf {
    program: PathBuf,
    private_dir: PathBuf,
    exiftool: Option<SidecarSpec>,
    /// How long one run may take: [`RUN_TIMEOUT`], shorter only in tests.
    run_timeout: Duration,
}

impl Qpdf {
    /// `private_dir` must be an empty-at-start folder that belongs to MetaForge alone (the app's
    /// `sidecar/tmp`): it is qpdf's working and temporary folder and holds the copies it reads and writes.
    pub fn new(program: PathBuf, private_dir: PathBuf) -> Self {
        Self {
            program,
            private_dir,
            exiftool: None,
            run_timeout: RUN_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_run_timeout(mut self, run_timeout: Duration) -> Self {
        self.run_timeout = run_timeout;
        self
    }

    /// This runner with each run's deadline set for a file of `bytes` bytes: its deadline once for each
    /// [`TIMEOUT_STEP_BYTES`], whole or begun.
    pub(crate) fn for_file_of(&self, bytes: u64) -> Self {
        let steps = u32::try_from(bytes.div_ceil(TIMEOUT_STEP_BYTES).max(1)).unwrap_or(u32::MAX);
        let mut runner = self.clone();
        runner.run_timeout = self.run_timeout.saturating_mul(steps);
        runner
    }

    /// The bundled ExifTool, whose PDF reader checks every written copy before it is saved (PLAN §5.2,
    /// check 6). It reads the copy in the private folder, which is its working folder for that run. Without
    /// it, files can be inspected but every save is refused ([`AppError::PdfToolUnavailable`]).
    pub fn with_exiftool(mut self, exiftool: SidecarSpec) -> Self {
        self.exiftool = Some(exiftool);
        self
    }

    pub fn private_dir(&self) -> &Path {
        &self.private_dir
    }

    pub(crate) fn exiftool(&self) -> Option<&SidecarSpec> {
        self.exiftool.as_ref()
    }

    /// Runs qpdf with `args` (file names relative to the private folder) and returns its exit code,
    /// standard output (at most `stdout_cap` bytes) and messages.
    pub(crate) fn run(&self, args: &[&str], stdout_cap: usize) -> Result<Ran, AppError> {
        let job = KillOnCloseJob::with_process_memory_limit(PROCESS_MEMORY_LIMIT)
            .map_err(|_| AppError::PdfToolUnavailable)?;
        let mut command = Command::new(&self.program);
        command
            .args(args.iter().map(OsStr::new))
            .env_clear()
            .envs(platform::child_process_env(&self.private_dir))
            .current_dir(&self.private_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(platform::CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|_| AppError::PdfToolUnavailable)?;
        if job.assign(&child).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AppError::PdfToolUnavailable);
        }

        // Both pipes are drained at once so that neither can fill up and stall qpdf. A reader that reaches
        // its cap stops, which closes the pipe: qpdf's next write then fails and it exits.
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_limit = u64::try_from(stdout_cap)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        let stdout_reader = thread::spawn(move || read_capped(stdout, stdout_limit));
        // One byte past the cap tells a cut-off message stream apart from one that ends exactly there.
        let stderr_reader = thread::spawn(move || read_capped(stderr, STDERR_CAP + 1));

        let deadline = Instant::now() + self.run_timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        // Closing the job kills anything still running in it, which also ends the pipe readers.
        drop(job);
        let stdout = stdout_reader.join().unwrap_or_default();
        let mut stderr = stderr_reader.join().unwrap_or_default();
        let stderr_truncated = stderr.len() as u64 > STDERR_CAP;
        stderr.truncate(usize::try_from(STDERR_CAP).unwrap_or(usize::MAX));
        let stderr = String::from_utf8_lossy(&stderr).into_owned();

        let Some(code) = status.and_then(|status| status.code()) else {
            return Err(AppError::PdfToolFailed);
        };
        if stdout.len() > stdout_cap {
            return Err(AppError::ArchiveLimitExceeded);
        }
        if cfg!(debug_assertions) && !stderr.is_empty() {
            // File names are MetaForge's private temp names, never the user's.
            eprintln!("[metaforge] qpdf exit {code}: {}", first_lines(&stderr, 5));
        }
        Ok(Ran {
            code,
            stdout,
            stderr,
            stderr_truncated,
        })
    }
}

/// What one qpdf run returned.
#[derive(Clone, Debug)]
pub(crate) struct Ran {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: String,
    /// qpdf wrote more messages than were read; the ones not read may be repairs.
    pub stderr_truncated: bool,
}

fn read_capped<R: Read>(source: Option<R>, cap: u64) -> Vec<u8> {
    let Some(source) = source else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    let _ = source.take(cap).read_to_end(&mut bytes);
    bytes
}

fn first_lines(text: &str, count: usize) -> String {
    text.lines()
        .take(count)
        .map(|line| line.chars().take(200).collect::<String>())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// How qpdf got on with a file, from its exit code and every line of its messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Judgement {
    /// Warnings outside the short list of harmless ones: qpdf decided something the file does not say.
    pub refused_warnings: usize,
    /// qpdf rebuilt the cross-reference table, so object positions are its guess.
    pub reconstructed: bool,
}

impl Judgement {
    /// Whether qpdf had to repair or guess at anything.
    pub fn needs_repair(&self) -> bool {
        self.refused_warnings > 0 || self.reconstructed
    }
}

/// Reads a finished run. `names` are the private file names the run was given, which qpdf puts at the
/// start of its warnings.
///
/// Exit 2 (errors) is refused outright, as encrypted when qpdf asked for a password. Exits 0 and 3 return
/// the [`Judgement`]; callers that write refuse any file that [`Judgement::needs_repair`].
///
/// A run that ran out of memory is a tool failure whatever its exit code: under the job object's memory
/// cap qpdf reports a failed allocation as an ordinary warning (it reads the object as null and exits 3)
/// or as an error (exit 2), so the file would otherwise be called damaged when it is only too large.
pub(crate) fn judge(ran: &Ran, names: &[&str]) -> Result<Judgement, AppError> {
    if ran.stderr.lines().any(out_of_memory) {
        return Err(AppError::PdfToolFailed);
    }
    match ran.code {
        0 | 3 => {}
        2 if ran
            .stderr
            .lines()
            .any(|line| line.ends_with(": invalid password")) =>
        {
            return Err(AppError::PdfEncrypted);
        }
        2 => return Err(AppError::PdfDamaged),
        _ => return Err(AppError::PdfToolFailed),
    }
    let mut judgement = Judgement::default();
    // Messages that were cut off are not known to be harmless.
    if ran.stderr_truncated {
        judgement.refused_warnings += 1;
    }
    for line in ran.stderr.lines().map(str::trim_end) {
        if line.is_empty() || SUCCEEDED_WITH_WARNINGS.contains(&line) {
            continue;
        }
        if line.contains(RECONSTRUCTS) {
            judgement.reconstructed = true;
        }
        if !harmless_warning(line, names) {
            judgement.refused_warnings += 1;
        }
    }
    // Exit 3 means qpdf warned; a run that says so without any message is not trusted either.
    if ran.code == 3 && judgement == Judgement::default() && !ran.stderr.contains("WARNING: ") {
        judgement.refused_warnings = 1;
    }
    Ok(judgement)
}

/// Whether a qpdf message says an allocation failed: the text of `std::bad_alloc` (MSVC's "bad allocation"),
/// after "qpdf: " or after a warning's location ("...: treating object as null because of error during
/// parsing: bad allocation", "error decoding stream data for object 4 0: bad allocation").
fn out_of_memory(line: &str) -> bool {
    let line = line.trim_end();
    line.ends_with(": bad allocation") || line.contains("std::bad_alloc")
}

/// Whether a qpdf message is one of the structural slips that qpdf itself calls harmless or common and
/// that leave every object's value unchanged: an xref stream without its own entry, a wrong object count in
/// the trailer, or odd whitespace after the `stream` keyword (a stream this shifts also gets a length
/// warning, which is not accepted).
///
/// "object has offset 0" is not accepted although qpdf calls it common: qpdf then reads that object as
/// null even when the object is in the file, so a page can lose its content. Anything else (a guessed
/// stream length, a duplicated key, an emptied stream, a token read as a string, a rebuilt
/// cross-reference table...) means qpdf decided what the file says.
pub(crate) fn harmless_warning(line: &str, names: &[&str]) -> bool {
    // "WARNING: <name>: message" or "WARNING: <name> (location): message"
    let Some(rest) = line.strip_prefix("WARNING: ") else {
        return false;
    };
    let Some(rest) = names.iter().find_map(|name| rest.strip_prefix(name)) else {
        return false;
    };
    let message = if let Some(located) = rest.strip_prefix(" (") {
        match located.split_once("): ") {
            Some((_, message)) => message,
            None => return false,
        }
    } else if let Some(message) = rest.strip_prefix(": ") {
        message
    } else {
        return false;
    };
    const COMMON: &str = " - a common error handled correctly by qpdf and most other applications";
    match message {
        "stream keyword followed by carriage return only"
        | "stream keyword followed by extraneous whitespace" => true,
        _ if message.strip_suffix(COMMON)
            == Some("xref entry for the xref stream itself is missing") =>
        {
            true
        }
        _ => {
            // "reported number of objects (N) is not one plus the highest object number (M)"
            message
                .strip_prefix("reported number of objects (")
                .and_then(|m| m.split_once(") is not one plus the highest object number ("))
                .is_some_and(|(reported, highest)| {
                    is_number(reported) && highest.strip_suffix(')').is_some_and(is_number)
                })
        }
    }
}

fn is_number(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Whether a `qpdf --check` of a saved copy (`output`) reports only problems that the same check of the original
/// (`input`) also reports, at least as often.
///
/// The copy is written with `--stream-data=preserve`, so every stream keeps its bytes: damage inside a stream
/// (a picture whose data cannot be decoded, a page whose drawing commands are malformed) and parts qpdf
/// checks but copies unchanged (an unsorted name tree) are reported again for the copy without the copy
/// having caused them. Lines are compared with the file names, offsets and object numbers taken out,
/// because qpdf renumbers objects when it writes. Never accepted: a check that did not finish with warnings
/// (exit other than 3), a rebuilt cross-reference table, messages cut off at the cap, or a warning with no
/// message (the "exit 3 without any line" case of [`judge`]).
pub(crate) fn only_inherited_warnings(
    output: &Ran,
    output_name: &str,
    input: &Ran,
    input_name: &str,
) -> bool {
    if output.code != 3
        || !matches!(input.code, 0 | 3)
        || output.stderr_truncated
        || input.stderr_truncated
    {
        return false;
    }
    let (Some(after), Some(before)) = (
        warning_kinds(output, output_name),
        warning_kinds(input, input_name),
    ) else {
        return false;
    };
    !after.is_empty()
        && after
            .iter()
            .all(|(kind, count)| before.get(kind).is_some_and(|seen| count <= seen))
}

/// The lines of a run other than harmless warnings and the closing summary, each with the file's name
/// replaced and every run of digits replaced by `#`, and how often each occurs; `None` when qpdf rebuilt the
/// cross-reference table or ran out of memory (a check that did not read everything).
fn warning_kinds(ran: &Ran, name: &str) -> Option<BTreeMap<String, usize>> {
    let mut kinds = BTreeMap::new();
    for line in ran.stderr.lines().map(str::trim_end) {
        if line.is_empty()
            || SUCCEEDED_WITH_WARNINGS.contains(&line)
            || harmless_warning(line, &[name])
        {
            continue;
        }
        if line.contains(RECONSTRUCTS) || out_of_memory(line) {
            return None;
        }
        let mut kind = String::with_capacity(line.len());
        let mut in_number = false;
        for c in line.replace(name, "<file>").chars() {
            if c.is_ascii_digit() {
                if !in_number {
                    kind.push('#');
                }
                in_number = true;
            } else {
                kind.push(c);
                in_number = false;
            }
        }
        *kinds.entry(kind).or_insert(0) += 1;
    }
    Some(kinds)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "pdf-input.metaforge.tmp.0123456789abcdef";

    fn ran(code: i32, stderr: &str) -> Ran {
        Ran {
            code,
            stdout: Vec::new(),
            stderr: stderr.to_owned(),
            stderr_truncated: false,
        }
    }

    #[test]
    fn a_larger_file_gets_a_deadline_for_each_part_of_it() {
        let qpdf = Qpdf::new(PathBuf::from("qpdf.exe"), PathBuf::from("private"));
        let deadline = |bytes| qpdf.for_file_of(bytes).run_timeout;
        assert_eq!(deadline(0), RUN_TIMEOUT);
        assert_eq!(deadline(TIMEOUT_STEP_BYTES), RUN_TIMEOUT);
        assert_eq!(deadline(TIMEOUT_STEP_BYTES + 1), RUN_TIMEOUT * 2);
        assert_eq!(deadline(4 * TIMEOUT_STEP_BYTES), RUN_TIMEOUT * 4);
        assert_eq!(deadline(u64::MAX), RUN_TIMEOUT.saturating_mul(u32::MAX));
        // A test's shorter deadline is scaled the same way.
        let short = qpdf.with_run_timeout(Duration::from_secs(1));
        assert_eq!(
            short.for_file_of(3 * TIMEOUT_STEP_BYTES).run_timeout,
            Duration::from_secs(3)
        );
    }

    /// A run that passes its deadline is stopped and reported as a tool failure, never waited for. PING
    /// stands in for a qpdf that hangs: it runs with the cleared environment and takes about 30 seconds.
    #[cfg(windows)]
    #[test]
    fn a_run_past_its_deadline_is_stopped() {
        let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let program = PathBuf::from(system_root).join("System32").join("PING.EXE");
        let private_dir =
            std::env::temp_dir().join(format!("metaforge-qpdf-deadline-{}", std::process::id()));
        std::fs::create_dir_all(&private_dir).unwrap();
        let qpdf = Qpdf::new(program, private_dir.clone()).with_run_timeout(Duration::from_secs(1));

        let started = Instant::now();
        let result = qpdf.run(&["-n", "30", "127.0.0.1"], 64 * 1024);
        let took = started.elapsed();
        assert!(matches!(result, Err(AppError::PdfToolFailed)), "{result:?}");
        assert!(
            took >= Duration::from_secs(1) && took < Duration::from_secs(15),
            "{took:?}"
        );
        let _ = std::fs::remove_dir_all(&private_dir);
    }

    #[test]
    fn accepts_only_the_harmless_warnings() {
        for harmless in [
            format!(
                "WARNING: {NAME}: reported number of objects (12) is not one plus the highest object number (14)"
            ),
            format!(
                "WARNING: {NAME} (offset 1234): stream keyword followed by carriage return only"
            ),
            format!(
                "WARNING: {NAME} (object 5 0, offset 99): stream keyword followed by extraneous whitespace"
            ),
            format!(
                "WARNING: {NAME}: xref entry for the xref stream itself is missing - a common error handled correctly by qpdf and most other applications"
            ),
        ] {
            assert!(harmless_warning(&harmless, &[NAME]), "{harmless}");
        }
        for refused in [
            format!("WARNING: {NAME}: file is damaged"),
            format!("WARNING: {NAME}: Attempting to reconstruct cross-reference table"),
            format!(
                "WARNING: {NAME} (object 7 0): object has offset 0 - a common error handled correctly by qpdf and most other applications"
            ),
            format!(
                "WARNING: {NAME} (object 4 0, offset 443): attempting to recover stream length"
            ),
            format!(
                "WARNING: {NAME}: reported number of objects (x) is not one plus the highest object number (14)"
            ),
            // Another file's name, or none.
            "WARNING: other.pdf: stream keyword followed by carriage return only".to_owned(),
            "stream keyword followed by carriage return only".to_owned(),
        ] {
            assert!(!harmless_warning(&refused, &[NAME]), "{refused}");
        }
    }

    #[test]
    fn judges_exit_codes_and_every_line() {
        assert_eq!(judge(&ran(0, ""), &[NAME]), Ok(Judgement::default()));
        assert_eq!(
            judge(
                &ran(2, &format!("qpdf: {NAME}: invalid password\n")),
                &[NAME]
            ),
            Err(AppError::PdfEncrypted)
        );
        assert_eq!(
            judge(&ran(2, "qpdf: something failed\n"), &[NAME]),
            Err(AppError::PdfDamaged)
        );
        assert_eq!(judge(&ran(1, ""), &[NAME]), Err(AppError::PdfToolFailed));

        // Both summary forms: after a write, and after a JSON read.
        for summary in SUCCEEDED_WITH_WARNINGS {
            let harmless = format!(
                "WARNING: {NAME}: reported number of objects (2) is not one plus the highest object number (3)\n{summary}\n"
            );
            let judged = judge(&ran(3, &harmless), &[NAME]).unwrap();
            assert!(!judged.needs_repair(), "{summary}");
        }
        // Messages cut off at the cap are not trusted, even if what was read is harmless.
        let mut cut = ran(
            3,
            &format!("WARNING: {NAME}: stream keyword followed by carriage return only\n"),
        );
        cut.stderr_truncated = true;
        assert!(judge(&cut, &[NAME]).unwrap().needs_repair());

        let rebuilt = format!(
            "WARNING: {NAME}: file is damaged\nWARNING: {NAME}: Attempting to reconstruct cross-reference table\n{}\n",
            SUCCEEDED_WITH_WARNINGS[0]
        );
        let judged = judge(&ran(3, &rebuilt), &[NAME]).unwrap();
        assert!(judged.reconstructed);
        assert_eq!(judged.refused_warnings, 2);

        // A failed allocation (qpdf under the memory cap) is a tool failure, not damage, in both forms seen
        // with qpdf 12.4.2.
        let nulled = format!(
            "WARNING: {NAME} (object 6 0, offset 15945252): treating object as null because of error during parsing: bad allocation\n{}\n",
            SUCCEEDED_WITH_WARNINGS[1]
        );
        assert_eq!(
            judge(&ran(3, &nulled), &[NAME]),
            Err(AppError::PdfToolFailed)
        );
        assert_eq!(
            judge(&ran(2, "qpdf: bad allocation\n"), &[NAME]),
            Err(AppError::PdfToolFailed)
        );

        // Exit 3 without a single message is not trusted.
        assert!(judge(&ran(3, ""), &[NAME]).unwrap().needs_repair());
        // A line qpdf does not normally print counts against the file.
        assert!(
            judge(&ran(0, "unexpected text\n"), &[NAME])
                .unwrap()
                .needs_repair()
        );
    }

    #[test]
    fn accepts_check_warnings_only_when_the_original_has_them_too() {
        const OUT: &str = "pdf-output.metaforge.tmp.fedcba9876543210";
        let summary = SUCCEEDED_WITH_WARNINGS[1];
        // As seen on the M4 corpus: a picture whose data cannot be decoded, and a page's drawing commands.
        let original = ran(
            3,
            &format!(
                "WARNING: {NAME} (offset 184415): error decoding stream data for object 11 0: Not a JPEG file\n\
                 WARNING: {NAME} (offset 184415): stream will be re-processed without filtering to avoid data loss\n\
                 WARNING: page object 4 0 stream 5 0 (content, offset 309): expected dictionary key but found non-name object; inserting key /QPDFFake1\n\
                 WARNING: page object 4 0 stream 5 0 (content, offset 1782): expected dictionary key but found non-name object; inserting key /QPDFFake2\n\
                 WARNING: {NAME}: xref entry for the xref stream itself is missing - a common error handled correctly by qpdf and most other applications\n\
                 {summary}\n"
            ),
        );
        // The copy: other offsets and object numbers, one fewer content warning, and a harmless line the
        // original does not have.
        let copy = ran(
            3,
            &format!(
                "WARNING: {OUT} (offset 99): error decoding stream data for object 7 0: Not a JPEG file\n\
                 WARNING: {OUT} (offset 99): stream will be re-processed without filtering to avoid data loss\n\
                 WARNING: page object 2 0 stream 3 0 (content, offset 12): expected dictionary key but found non-name object; inserting key /QPDFFake1\n\
                 WARNING: {OUT}: reported number of objects (5) is not one plus the highest object number (6)\n\
                 {summary}\n"
            ),
        );
        assert!(judge(&copy, &[OUT]).unwrap().needs_repair());
        assert!(only_inherited_warnings(&copy, OUT, &original, NAME));

        // A problem the original does not have, or has less often, is the copy's own.
        let new_kind = ran(
            3,
            &format!("WARNING: {OUT} (offset 99): stream length mismatch\n{summary}\n"),
        );
        assert!(!only_inherited_warnings(&new_kind, OUT, &original, NAME));
        let more_often = ran(
            3,
            &format!(
                "WARNING: page object 2 0 stream 3 0 (content, offset 12): expected dictionary key but found non-name object; inserting key /QPDFFake1\n\
                 WARNING: page object 2 0 stream 3 0 (content, offset 40): expected dictionary key but found non-name object; inserting key /QPDFFake1\n\
                 WARNING: page object 2 0 stream 3 0 (content, offset 60): expected dictionary key but found non-name object; inserting key /QPDFFake1\n\
                 {summary}\n"
            ),
        );
        assert!(!only_inherited_warnings(&more_often, OUT, &original, NAME));

        // Never accepted: errors, a rebuilt table, cut-off messages, a warning with no line, a clean original.
        let failed = ran(2, &format!("qpdf: {OUT}: unable to find trailer\n"));
        assert!(!only_inherited_warnings(&failed, OUT, &original, NAME));
        let rebuilt = ran(
            3,
            &format!(
                "WARNING: {OUT}: Attempting to reconstruct cross-reference table\n{summary}\n"
            ),
        );
        let rebuilt_original = ran(
            3,
            &format!(
                "WARNING: {NAME}: Attempting to reconstruct cross-reference table\n{summary}\n"
            ),
        );
        assert!(!only_inherited_warnings(
            &rebuilt,
            OUT,
            &rebuilt_original,
            NAME
        ));
        let mut cut = copy.clone();
        cut.stderr_truncated = true;
        assert!(!only_inherited_warnings(&cut, OUT, &original, NAME));
        assert!(!only_inherited_warnings(&ran(3, ""), OUT, &original, NAME));
        assert!(!only_inherited_warnings(&copy, OUT, &ran(0, ""), NAME));

        // The same messages with the wrong exit code, on either side, or an original whose messages were
        // cut off or whose check ran out of memory.
        let mut errors = copy.clone();
        errors.code = 2;
        assert!(!only_inherited_warnings(&errors, OUT, &original, NAME));
        let mut original_errors = original.clone();
        original_errors.code = 2;
        assert!(!only_inherited_warnings(&copy, OUT, &original_errors, NAME));
        let mut original_cut = original.clone();
        original_cut.stderr_truncated = true;
        assert!(!only_inherited_warnings(&copy, OUT, &original_cut, NAME));
        let mut original_oom = original.clone();
        original_oom.stderr.insert_str(
            0,
            &format!(
                "WARNING: {NAME} (offset 5): error decoding stream data for object 9 0: bad allocation\n"
            ),
        );
        assert!(!only_inherited_warnings(&copy, OUT, &original_oom, NAME));
    }
}
