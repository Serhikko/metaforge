//! M4 corpus spike (ADR-008, `docs/PLAN.md` §5.2): load, prune and save every PDF in a folder with
//! lopdf, then check each output against its input.
//!
//! For each PDF, a worker process (this program with `--worker`) loads the file under
//! `catch_unwind`, removes the trailer's `/Prev` and `/XRefStm`, calls `prune_objects()`, resets
//! `max_id` (otherwise the saved `/Size` still counts the pruned objects), saves the result, reloads
//! it in strict mode and reports its own peak memory. Encrypted files and files whose
//! cross-reference table had to be rebuilt are loaded but not saved, because ADR-008 refuses them.
//! The worker also counts three things that ADR-008 does not cover but that showed up as losses:
//! streams without `/Length` (lopdf can truncate them), cross-reference entries whose object lopdf
//! did not load, and references to objects that are not loaded (a save drops those references).
//! The summary shows what refusing such files would change.
//!
//! The driver then runs `qpdf --check` on the input and the output, compares page counts, and
//! renders sampled pages (first, second, last) of both with `pdftoppm` to compare them pixel by
//! pixel. Results go to `<work-dir>/results.jsonl` and `<work-dir>/summary.txt`; local paths are
//! replaced with `<input>` / `<output>` in the qpdf messages they quote.
//!
//! With `--writer qpdf`, the worker has qpdf write the output instead (`qpdf [--writer-arg ...] <in>
//! <out>`, run by the qpdf given with `--writer-qpdf`, or by `--qpdf` when that is not given). It
//! refuses encrypted files (`qpdf --is-encrypted`) and files whose cross-reference table qpdf had to
//! rebuild (qpdf says "Attempting to reconstruct cross-reference table"), and it counts an abnormal
//! qpdf exit as a crash. The memory figures are then those of the qpdf process, and the output is
//! still reloaded with lopdf in strict mode, as a parser independent of qpdf.
//!
//! This is evidence for the lopdf / qpdf decision, not part of the app. The corpus is listed in
//! `scripts/labs/pdf-corpus-manifest.tsv`, and the findings are in `docs/M4_PDF_SPIKE.md`.
//!
//! ```text
//! cargo run --release --example pdf_corpus_spike -- <corpus-dir> <work-dir> --qpdf <qpdf.exe> --pdftoppm <pdftoppm.exe> [--jobs N]
//!     [--writer lopdf|qpdf] [--writer-qpdf <qpdf.exe>] [--writer-arg <qpdf option>]...
//! ```

use std::collections::{BTreeSet, VecDeque};
use std::error::Error;
use std::fs;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lopdf::{Document, LoadOptions};
use serde::{Deserialize, Serialize};

type AnyResult<T> = Result<T, Box<dyn Error>>;

const REPORT_PREFIX: &str = "SPIKE_WORKER_REPORT ";
const WORKER_TIMEOUT: Duration = Duration::from_secs(180);
const TOOL_TIMEOUT: Duration = Duration::from_secs(120);
/// Time for all qpdf runs of one qpdf worker together. It is shorter than the worker's limit, so the
/// worker stops a qpdf that hangs and reports it. If the driver killed the worker instead, its qpdf
/// would keep running and hold the driver's pipes open (Windows children inherit them).
const QPDF_WORKER_BUDGET: Duration = Duration::from_secs(150);
const RENDER_DPI: &str = "50";
/// What qpdf prints when it rebuilds a cross-reference table by scanning the file.
const QPDF_RECONSTRUCTS: &str = "Attempting to reconstruct cross-reference table";

// ------------------------------------------------------------------------------------------------
// Worker: one PDF per process
// ------------------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Default, Debug, Clone)]
struct WorkerReport {
    /// `lopdf` or `qpdf`: which library wrote the output.
    writer: String,
    /// The qpdf writer's exit code and its warning or error lines (local paths replaced).
    writer_exit: Option<i32>,
    writer_note: Option<String>,
    /// `WARNING:` lines of the qpdf write (local paths replaced): at most 60, those that
    /// `harmless_warning` does not accept first. The two counts cover every line.
    #[serde(default)]
    writer_warnings: Vec<String>,
    #[serde(default)]
    writer_warning_count: usize,
    #[serde(default)]
    writer_other_warning_count: usize,
    load: String,
    load_error: Option<String>,
    encrypted: bool,
    xref_recovery: Option<String>,
    version: Option<String>,
    pages: Option<usize>,
    objects: Option<usize>,
    pruned: Option<usize>,
    streams_without_length: Option<usize>,
    unloaded_objects: Option<usize>,
    missing_references: Option<usize>,
    save: String,
    save_error: Option<String>,
    out_bytes: Option<u64>,
    reload_strict: Option<String>,
    load_ms: u64,
    save_ms: u64,
    baseline_working_set: Option<u64>,
    peak_working_set: Option<u64>,
    peak_private: Option<u64>,
}

fn short(text: &str) -> String {
    text.replace(['\r', '\n'], " ").chars().take(240).collect()
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        short(s)
    } else if let Some(s) = payload.downcast_ref::<String>() {
        short(s)
    } else {
        "panic without a message".to_owned()
    }
}

fn millis(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Reloads a written file with lopdf in strict mode and says how that went.
fn strict_reload(buffer: &[u8]) -> String {
    let strict = LoadOptions {
        strict: true,
        ..LoadOptions::default()
    };
    let reloaded = catch_unwind(AssertUnwindSafe(|| {
        Document::load_mem_with_options(buffer, strict)
    }));
    match reloaded {
        Err(payload) => format!("panic: {}", panic_text(payload.as_ref())),
        Ok(Err(e)) => format!("error: {}", short(&e.to_string())),
        Ok(Ok(again)) if again.xref_recovery.is_some() => "ok-with-recovery".to_owned(),
        Ok(Ok(_)) => "ok".to_owned(),
    }
}

fn run_worker(input: &Path, output: &Path) -> WorkerReport {
    let mut report = WorkerReport {
        writer: "lopdf".to_owned(),
        save: "skipped".to_owned(),
        ..WorkerReport::default()
    };
    let bytes = match fs::read(input) {
        Ok(bytes) => bytes,
        Err(e) => {
            report.load = "read-error".to_owned();
            report.load_error = Some(short(&e.to_string()));
            return report;
        }
    };

    let started = Instant::now();
    let loaded = catch_unwind(AssertUnwindSafe(|| {
        Document::load_mem_with_options(&bytes, LoadOptions::default())
    }));
    report.load_ms = millis(started);
    let mut doc = match loaded {
        Err(payload) => {
            report.load = "panic".to_owned();
            report.load_error = Some(panic_text(payload.as_ref()));
            return report;
        }
        Ok(Err(e)) => {
            report.load = "error".to_owned();
            report.load_error = Some(short(&e.to_string()));
            return report;
        }
        Ok(Ok(doc)) => doc,
    };
    report.load = "ok".to_owned();
    report.encrypted = doc.is_encrypted() || doc.was_encrypted();
    report.xref_recovery = doc.xref_recovery.as_ref().map(|r| format!("{r:?}"));
    report.version = Some(doc.version.clone());
    report.pages = catch_unwind(AssertUnwindSafe(|| doc.get_pages().len())).ok();
    report.objects = Some(doc.objects.len());
    // A stream whose dictionary has no /Length is one lopdf could not delimit reliably (seen to
    // lose its data). Counted here so the report can show what refusing such files would change.
    report.streams_without_length = Some(
        doc.objects
            .values()
            .filter(|o| matches!(o, lopdf::Object::Stream(s) if s.dict.get(b"Length").is_err()))
            .count(),
    );
    report.unloaded_objects = Some(unloaded_objects(&doc, &bytes));
    report.missing_references = Some(missing_references(&doc));
    if report.encrypted {
        report.save = "skipped-encrypted".to_owned();
        return report;
    }
    if report.xref_recovery.as_deref() == Some("Reconstructed") {
        report.save = "skipped-reconstructed".to_owned();
        return report;
    }

    let started = Instant::now();
    let saved = catch_unwind(AssertUnwindSafe(|| {
        doc.trailer.remove(b"Prev");
        doc.trailer.remove(b"XRefStm");
        let pruned = doc.prune_objects().len();
        // prune_objects() leaves max_id alone, and the writer sets the trailer's /Size from it, so
        // without this the saved /Size still counts the removed objects (qpdf warns about that).
        doc.max_id = doc.objects.keys().map(|id| id.0).max().unwrap_or(0);
        let mut buffer = Vec::new();
        doc.save_to(&mut buffer).map(|()| (pruned, buffer))
    }));
    report.save_ms = millis(started);
    match saved {
        Err(payload) => {
            report.save = "panic".to_owned();
            report.save_error = Some(panic_text(payload.as_ref()));
        }
        Ok(Err(e)) => {
            report.save = "error".to_owned();
            report.save_error = Some(short(&e.to_string()));
        }
        Ok(Ok((pruned, buffer))) => {
            report.pruned = Some(pruned);
            report.out_bytes = Some(buffer.len() as u64);
            match fs::write(output, &buffer) {
                Ok(()) => report.save = "ok".to_owned(),
                Err(e) => {
                    report.save = "write-error".to_owned();
                    report.save_error = Some(short(&e.to_string()));
                }
            }
            report.reload_strict = Some(strict_reload(&buffer));
        }
    }
    report
}

/// The qpdf writer. Refuses encrypted files and files whose cross-reference table qpdf had to
/// rebuild, as ADR-008 does for lopdf, and keeps every other file qpdf writes (with or without
/// warnings; the summary shows what refusing those with warnings would change). The memory figures
/// are those of the qpdf process that writes the file.
fn run_qpdf_worker(input: &Path, output: &Path, qpdf: &Path, extra: &[String]) -> WorkerReport {
    let mut report = WorkerReport {
        writer: "qpdf".to_owned(),
        save: "skipped".to_owned(),
        ..WorkerReport::default()
    };
    let labels = [(input, "<input>"), (output, "<output>")];

    let deadline = Instant::now() + QPDF_WORKER_BUDGET;
    let time_left = || deadline.saturating_duration_since(Instant::now());

    // `--is-encrypted` exits with 0 for an encrypted file and 2 otherwise.
    let started = Instant::now();
    let encrypted = run(
        Command::new(qpdf).arg("--is-encrypted").arg(input),
        time_left().min(TOOL_TIMEOUT),
    );
    report.load_ms = millis(started);
    match &encrypted {
        Ok(ran) if ran.code == Some(0) => {
            report.load = "ok".to_owned();
            report.encrypted = true;
            report.save = "skipped-encrypted".to_owned();
            return report;
        }
        Ok(ran) if ran.timed_out => {
            report.load = "timeout".to_owned();
            report.save = "error".to_owned();
            report.save_error = Some("qpdf --is-encrypted timed out".to_owned());
            return report;
        }
        _ => {}
    }

    let started = Instant::now();
    let written = run(
        Command::new(qpdf).args(extra).arg(input).arg(output),
        time_left(),
    );
    report.save_ms = millis(started);
    let ran = match written {
        Ok(ran) => ran,
        Err(e) => {
            report.load = "error".to_owned();
            report.load_error = Some(short(&e.to_string()));
            return report;
        }
    };
    report.peak_working_set = ran.peak_working_set;
    report.peak_private = ran.peak_private;
    report.writer_exit = ran.code;
    report.writer_note = qpdf_note(&ran, &labels);
    (
        report.writer_warnings,
        report.writer_warning_count,
        report.writer_other_warning_count,
    ) = warning_lines(&ran, &labels);
    if ran.stdout.contains(QPDF_RECONSTRUCTS) || ran.stderr.contains(QPDF_RECONSTRUCTS) {
        report.xref_recovery = Some("Reconstructed".to_owned());
    }
    let refuse = |report: &mut WorkerReport, save: &str| {
        let _ = fs::remove_file(output);
        report.save = save.to_owned();
    };
    if ran.timed_out {
        report.load = "timeout".to_owned();
        report.save_error = Some("qpdf timed out".to_owned());
        refuse(&mut report, "error");
        return report;
    }
    match ran.code {
        Some(0 | 3) if report.xref_recovery.is_some() => {
            report.load = "ok".to_owned();
            refuse(&mut report, "skipped-reconstructed");
            return report;
        }
        Some(0 | 3) => report.load = "ok".to_owned(),
        Some(2) => {
            report.load = "error".to_owned();
            // qpdf's own last word ("qpdf: <file>: reason") first, then its warnings.
            report.load_error = match (qpdf_fatal(&ran, &labels), report.writer_note.clone()) {
                (Some(fatal), Some(note)) => Some(short(&format!("{fatal} | {note}"))),
                (fatal, note) => fatal.or(note),
            };
            refuse(&mut report, "skipped");
            return report;
        }
        other => {
            report.load = "crash".to_owned();
            report.load_error = Some(format!("qpdf ended with exit code {other:?}"));
            refuse(&mut report, "skipped");
            return report;
        }
    }
    match fs::read(output) {
        Ok(buffer) => {
            report.out_bytes = Some(buffer.len() as u64);
            report.save = "ok".to_owned();
            report.reload_strict = Some(strict_reload(&buffer));
        }
        Err(e) => {
            report.save = "write-error".to_owned();
            report.save_error = Some(short(&e.to_string()));
        }
    }
    report
}

/// Counts the in-use cross-reference entries whose object lopdf did not load. lopdf can skip an object
/// it fails to parse without reporting an error, and a save then drops every reference to it.
/// Object-stream containers and cross-reference streams are not counted: lopdf consumes them while
/// loading.
fn unloaded_objects(doc: &Document, bytes: &[u8]) -> usize {
    use lopdf::xref::XrefEntry;
    let containers: BTreeSet<u32> = doc
        .reference_table
        .entries
        .values()
        .filter_map(|e| match e {
            XrefEntry::Compressed { container, .. } => Some(*container),
            _ => None,
        })
        .collect();
    doc.reference_table
        .entries
        .iter()
        .filter(|(id, entry)| {
            let key = match entry {
                XrefEntry::Normal { generation, .. } => (**id, *generation),
                XrefEntry::Compressed { .. } => (**id, 0),
                _ => return false,
            };
            if doc.objects.contains_key(&key) || containers.contains(id) {
                return false;
            }
            if let XrefEntry::Normal { offset, .. } = entry {
                // Look at the object's own dictionary only: up to its `stream` or `endobj`.
                let start = usize::try_from(*offset).unwrap_or(usize::MAX);
                let window = bytes
                    .get(start..start.saturating_add(4096).min(bytes.len()))
                    .unwrap_or_default();
                let end = [b"stream".as_slice(), b"endobj".as_slice()]
                    .iter()
                    .filter_map(|t| window.windows(t.len()).position(|w| w == *t))
                    .min()
                    .unwrap_or(window.len());
                let head = window.get(..end).unwrap_or_default();
                if head.windows(5).any(|w| w == b"/XRef")
                    || head.windows(7).any(|w| w == b"/ObjStm")
                {
                    return false;
                }
            }
            true
        })
        .count()
}

/// Counts references, in the loaded objects and the trailer, to objects that are not loaded.
fn missing_references(doc: &Document) -> usize {
    fn walk(object: &lopdf::Object, doc: &Document, found: &mut usize) {
        match object {
            lopdf::Object::Reference(id) if !doc.objects.contains_key(id) => *found += 1,
            lopdf::Object::Array(items) => items.iter().for_each(|o| walk(o, doc, found)),
            lopdf::Object::Dictionary(dict) => dict.iter().for_each(|(_, o)| walk(o, doc, found)),
            lopdf::Object::Stream(stream) => {
                stream.dict.iter().for_each(|(_, o)| walk(o, doc, found));
            }
            _ => {}
        }
    }
    let mut found = 0;
    for object in doc.objects.values() {
        walk(object, doc, &mut found);
    }
    doc.trailer
        .iter()
        .for_each(|(_, o)| walk(o, doc, &mut found));
    found
}

#[cfg(windows)]
fn peak_memory() -> (Option<u64>, Option<u64>) {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap_or(u32::MAX);
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..PROCESS_MEMORY_COUNTERS::default()
    };
    // SAFETY: `counters` is a writable PROCESS_MEMORY_COUNTERS whose `cb` holds its size, and the
    // pseudo-handle returned by GetCurrentProcess is always valid for the calling process.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) };
    if ok == 0 {
        (None, None)
    } else {
        (
            Some(counters.PeakWorkingSetSize as u64),
            Some(counters.PeakPagefileUsage as u64),
        )
    }
}

#[cfg(not(windows))]
fn peak_memory() -> (Option<u64>, Option<u64>) {
    (None, None)
}

/// Peak working set and peak private bytes of a child process. The counters cover the process's whole
/// life and can still be read after it has exited, as long as its handle is open.
#[cfg(windows)]
fn child_memory(child: &std::process::Child) -> (Option<u64>, Option<u64>) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };

    let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap_or(u32::MAX);
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        ..PROCESS_MEMORY_COUNTERS::default()
    };
    // SAFETY: `child` owns its process handle and is borrowed for the whole call, so the handle is
    // open; `counters` is a writable PROCESS_MEMORY_COUNTERS whose `cb` holds its size.
    let ok = unsafe { GetProcessMemoryInfo(child.as_raw_handle(), &mut counters, size) };
    if ok == 0 {
        (None, None)
    } else {
        (
            Some(counters.PeakWorkingSetSize as u64),
            Some(counters.PeakPagefileUsage as u64),
        )
    }
}

#[cfg(not(windows))]
fn child_memory(_child: &std::process::Child) -> (Option<u64>, Option<u64>) {
    (None, None)
}

// ------------------------------------------------------------------------------------------------
// Driver
// ------------------------------------------------------------------------------------------------

struct Tools {
    qpdf: PathBuf,
    pdftoppm: PathBuf,
    writer: Writer,
}

/// Which library writes the outputs: `lopdf` in the worker itself, or `qpdf` run by the worker.
struct Writer {
    name: String,
    qpdf: PathBuf,
    args: Vec<String>,
}

impl Writer {
    fn is_lopdf(&self) -> bool {
        self.name == "lopdf"
    }
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
    peak_working_set: Option<u64>,
    peak_private: Option<u64>,
}

fn run(command: &mut Command, timeout: Duration) -> AnyResult<Ran> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut out = child.stdout.take().ok_or("no stdout pipe")?;
    let mut err = child.stderr.take().ok_or("no stderr pipe")?;
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err.read_to_end(&mut buf);
        buf
    });
    let started = Instant::now();
    // The peak counters only grow, so the largest value read is the peak; reading them while the
    // process runs as well as after it exits keeps a figure even if the last read fails.
    let mut memory = (None, None);
    let mut measure = |child: &std::process::Child| {
        let (working_set, private) = child_memory(child);
        memory = (memory.0.max(working_set), memory.1.max(private));
    };
    let status = loop {
        measure(&child);
        if let Some(status) = child.try_wait()? {
            measure(&child);
            break Some(status);
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let stdout = out_reader.join().map_err(|_| "stdout reader failed")?;
    let stderr = err_reader.join().map_err(|_| "stderr reader failed")?;
    Ok(Ran {
        code: status.and_then(|s| s.code()),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        timed_out: status.is_none(),
        peak_working_set: memory.0,
        peak_private: memory.1,
    })
}

#[derive(Serialize, Clone)]
struct PageCheck {
    page: u64,
    status: String,
    differing_pixels: Option<u64>,
    pixels: Option<u64>,
}

#[derive(Serialize, Clone)]
struct FileResult {
    file: String,
    output: String,
    bytes: u64,
    worker_status: String,
    worker: Option<WorkerReport>,
    qpdf_in: Option<i32>,
    qpdf_in_note: Option<String>,
    qpdf_encrypted: Option<bool>,
    qpdf_out: Option<i32>,
    qpdf_out_note: Option<String>,
    pages_in: Option<u64>,
    pages_out: Option<u64>,
    raster: Vec<PageCheck>,
    seconds: f64,
}

/// The first three warning or error lines of a qpdf run, with each file's path (which qpdf repeats in
/// its messages) replaced by its label, so the results hold no local paths.
fn qpdf_note(ran: &Ran, paths: &[(&Path, &str)]) -> Option<String> {
    let lines: Vec<&str> = ran
        .stdout
        .lines()
        .chain(ran.stderr.lines())
        .filter(|l| {
            let lower = l.to_ascii_lowercase();
            // `qpdf --check` ends a clean report with these two lines.
            (lower.contains("error") || lower.contains("warning"))
                && !lower.starts_with("no syntax or stream encoding errors found")
                && !lower.starts_with("errors that qpdf cannot detect")
        })
        .take(3)
        .collect();
    if lines.is_empty() {
        return None;
    }
    let mut text = lines.join(" | ");
    for (path, label) in paths {
        text = text.replace(&path.display().to_string(), label);
    }
    Some(short(&text))
}

/// The `WARNING:` lines of a qpdf run, with local paths replaced by their labels: at most 60 of
/// them, those `harmless_warning` does not accept first, plus the number of all lines and of those
/// it does not accept. Classifying every line, not only the stored ones, keeps a harmful warning
/// after many harmless ones from being missed.
fn warning_lines(ran: &Ran, paths: &[(&Path, &str)]) -> (Vec<String>, usize, usize) {
    const KEEP: usize = 60;
    let lines: Vec<String> = ran
        .stdout
        .lines()
        .chain(ran.stderr.lines())
        .filter(|l| l.starts_with("WARNING:"))
        .map(|l| {
            let mut text = l.to_owned();
            for (path, label) in paths {
                text = text.replace(&path.display().to_string(), label);
            }
            text
        })
        .collect();
    let (harmless, other): (Vec<&String>, Vec<&String>) =
        lines.iter().partition(|l| harmless_warning(l));
    let kept = other
        .iter()
        .chain(harmless.iter())
        .take(KEEP)
        .map(|l| short(l))
        .collect();
    (kept, lines.len(), other.len())
}

/// The lines in which qpdf says why it stopped (`qpdf: <file>: reason`, `qpdf: unrecognized
/// argument ...`), with local paths replaced by their labels.
fn qpdf_fatal(ran: &Ran, paths: &[(&Path, &str)]) -> Option<String> {
    let lines: Vec<&str> = ran
        .stdout
        .lines()
        .chain(ran.stderr.lines())
        .filter(|l| l.starts_with("qpdf: ") && !l.starts_with("qpdf: operation succeeded"))
        .take(3)
        .collect();
    if lines.is_empty() {
        return None;
    }
    let mut text = lines.join(" | ");
    for (path, label) in paths {
        text = text.replace(&path.display().to_string(), label);
    }
    Some(short(&text))
}

/// Whether a qpdf warning is one of the structural slips that qpdf itself calls harmless or common
/// and that leave every object's value unchanged: an xref stream without its own entry, a wrong
/// object count in the trailer, or odd whitespace after the `stream` keyword (a stream that this
/// shifts also gets a length warning, which is not accepted). "object has offset 0" is not accepted
/// although qpdf calls it common: qpdf then reads that object as null, even when the object is in
/// the file, so a page can lose its content. Anything else (a guessed stream length, a duplicated key, an emptied stream, a token read as a
/// string, a rebuilt cross-reference table...) means qpdf decided what the file says, so the
/// engine should refuse the file rather than write qpdf's reading of it.
fn harmless_warning(line: &str) -> bool {
    // "WARNING: <input>: message" or "WARNING: <input> (location): message"
    let Some(rest) = line.strip_prefix("WARNING: <input>") else {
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
        _ if message == format!("xref entry for the xref stream itself is missing{COMMON}") => true,
        _ => {
            // "reported number of objects (N) is not one plus the highest object number (M)"
            message
                .strip_prefix("reported number of objects (")
                .and_then(|m| m.split_once(") is not one plus the highest object number ("))
                .is_some_and(|(reported, highest)| {
                    reported.chars().all(|c| c.is_ascii_digit())
                        && highest
                            .strip_suffix(')')
                            .is_some_and(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_digit()))
                })
        }
    }
}

fn qpdf_check(tools: &Tools, pdf: &Path, label: &str) -> (Option<i32>, Option<String>) {
    match run(
        Command::new(&tools.qpdf).arg("--check").arg(pdf),
        TOOL_TIMEOUT,
    ) {
        Ok(ran) if ran.timed_out => (None, Some("qpdf timed out".to_owned())),
        Ok(ran) => {
            let note = qpdf_note(&ran, &[(pdf, label)]);
            (ran.code, note)
        }
        Err(e) => (None, Some(short(&e.to_string()))),
    }
}

fn qpdf_pages(tools: &Tools, pdf: &Path) -> Option<u64> {
    let ran = run(
        Command::new(&tools.qpdf).arg("--show-npages").arg(pdf),
        TOOL_TIMEOUT,
    )
    .ok()?;
    // Exit 3 means the count was printed but qpdf also had warnings.
    if !matches!(ran.code, Some(0) | Some(3)) {
        return None;
    }
    ran.stdout.lines().next()?.trim().parse().ok()
}

fn qpdf_is_encrypted(tools: &Tools, pdf: &Path) -> Option<bool> {
    let ran = run(
        Command::new(&tools.qpdf).arg("--is-encrypted").arg(pdf),
        TOOL_TIMEOUT,
    )
    .ok()?;
    match ran.code {
        Some(0) => Some(true),
        Some(2) => Some(false),
        _ => None,
    }
}

/// Renders one page to a PPM file and returns its bytes, or `None` when pdftoppm fails.
fn render(tools: &Tools, pdf: &Path, page: u64, prefix: &Path) -> Option<Vec<u8>> {
    let page_text = page.to_string();
    let ran = run(
        Command::new(&tools.pdftoppm)
            .args([
                "-r",
                RENDER_DPI,
                "-f",
                &page_text,
                "-l",
                &page_text,
                "-singlefile",
            ])
            .arg(pdf)
            .arg(prefix),
        TOOL_TIMEOUT,
    )
    .ok()?;
    let ppm = PathBuf::from(format!("{}.ppm", prefix.display()));
    let data = if ran.code == Some(0) {
        fs::read(&ppm).ok()
    } else {
        None
    };
    let _ = fs::remove_file(&ppm);
    data
}

fn parse_ppm(data: &[u8]) -> Option<(usize, usize, &[u8])> {
    if !data.starts_with(b"P6") {
        return None;
    }
    let mut i = 2;
    let mut numbers = [0usize; 3];
    for number in &mut numbers {
        while data.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        let start = i;
        while data.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        *number = std::str::from_utf8(data.get(start..i)?)
            .ok()?
            .parse()
            .ok()?;
    }
    let pixels = data.get(i + 1..)?;
    let [width, height, max] = numbers;
    if max != 255 || pixels.len() != width.checked_mul(height)?.checked_mul(3)? {
        return None;
    }
    Some((width, height, pixels))
}

fn compare_page(
    tools: &Tools,
    input: &Path,
    output: &Path,
    page: u64,
    scratch: &Path,
) -> PageCheck {
    let a = render(tools, input, page, &scratch.join(format!("in_p{page}")));
    let b = render(tools, output, page, &scratch.join(format!("out_p{page}")));
    let mut check = PageCheck {
        page,
        status: String::new(),
        differing_pixels: None,
        pixels: None,
    };
    check.status = match (a, b) {
        (None, None) => "render-failed-both".to_owned(),
        (None, Some(_)) => "render-failed-input".to_owned(),
        (Some(_), None) => "render-failed-output".to_owned(),
        (Some(a), Some(b)) => match (parse_ppm(&a), parse_ppm(&b)) {
            (Some((wa, ha, pa)), Some((wb, hb, pb))) if wa == wb && ha == hb => {
                let differing = pa
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(pb.as_chunks::<3>().0)
                    .filter(|(x, y)| x != y)
                    .count() as u64;
                check.differing_pixels = Some(differing);
                check.pixels = Some((wa * ha) as u64);
                if differing == 0 {
                    "identical".to_owned()
                } else {
                    "differs".to_owned()
                }
            }
            (Some(_), Some(_)) => "size-differs".to_owned(),
            _ => "unreadable-image".to_owned(),
        },
    };
    check
}

fn check_file(index: usize, file: &Path, corpus: &Path, work: &Path, tools: &Tools) -> FileResult {
    let started = Instant::now();
    let relative = file
        .strip_prefix(corpus)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/");
    let bytes = fs::metadata(file).map(|m| m.len()).unwrap_or(0);
    let output = work.join("out").join(format!("{index:05}.pdf"));
    let scratch = work.join("render").join(format!("{index:05}"));
    let _ = fs::create_dir_all(&scratch);

    let mut result = FileResult {
        file: relative,
        output: format!("{index:05}.pdf"),
        bytes,
        worker_status: String::new(),
        worker: None,
        qpdf_in: None,
        qpdf_in_note: None,
        qpdf_encrypted: None,
        qpdf_out: None,
        qpdf_out_note: None,
        pages_in: None,
        pages_out: None,
        raster: Vec::new(),
        seconds: 0.0,
    };

    let worker = match std::env::current_exe() {
        Ok(exe) => {
            let mut command = Command::new(exe);
            if tools.writer.is_lopdf() {
                command.arg("--worker").arg(file).arg(&output);
            } else {
                command
                    .arg("--worker-qpdf")
                    .arg(file)
                    .arg(&output)
                    .arg(&tools.writer.qpdf)
                    .args(&tools.writer.args);
            }
            run(&mut command, WORKER_TIMEOUT).map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    };
    match worker {
        Err(e) => result.worker_status = format!("spawn-failed: {}", short(&e)),
        Ok(ran) if ran.timed_out => result.worker_status = "timeout".to_owned(),
        Ok(ran) => {
            let report = ran
                .stdout
                .lines()
                .find_map(|l| l.strip_prefix(REPORT_PREFIX))
                .and_then(|json| serde_json::from_str::<WorkerReport>(json).ok());
            result.worker_status = match (&report, ran.code) {
                (Some(_), Some(0)) => "ok".to_owned(),
                (Some(_), code) => format!("reported-then-exit-{code:?}"),
                (None, code) => format!("crash-exit-{code:?}: {}", short(ran.stderr.trim())),
            };
            result.worker = report;
        }
    }

    let (code, note) = qpdf_check(tools, file, "<input>");
    result.qpdf_in = code;
    result.qpdf_in_note = note;
    result.qpdf_encrypted = qpdf_is_encrypted(tools, file);
    result.pages_in = qpdf_pages(tools, file);

    let saved = result.worker.as_ref().is_some_and(|w| w.save == "ok") && output.is_file();
    if saved {
        let (code, note) = qpdf_check(tools, &output, "<output>");
        result.qpdf_out = code;
        result.qpdf_out_note = note;
        result.pages_out = qpdf_pages(tools, &output);
        let mut sample = BTreeSet::new();
        match result.pages_in {
            Some(n) if n > 0 => {
                sample.insert(1);
                if n >= 2 {
                    sample.insert(2);
                }
                sample.insert(n);
            }
            _ => {
                sample.insert(1);
            }
        }
        for page in sample {
            result
                .raster
                .push(compare_page(tools, file, &output, page, &scratch));
        }
    }
    let _ = fs::remove_dir_all(&scratch);
    result.seconds = started.elapsed().as_secs_f64();
    result
}

fn collect_pdfs(dir: &Path, found: &mut Vec<PathBuf>) -> AnyResult<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_pdfs(&path, found)?;
        } else if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
        {
            found.push(path);
        }
    }
    Ok(())
}

fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn summarise(results: &[FileResult], tools: &Tools) -> String {
    let mut s = String::new();
    let mut line = |text: String| {
        s.push_str(&text);
        s.push('\n');
    };
    let total = results.len();
    fn worker(r: &FileResult) -> Option<&WorkerReport> {
        r.worker.as_ref()
    }
    let count = |f: &dyn Fn(&FileResult) -> bool| results.iter().filter(|r| f(r)).count();

    let name = tools.writer.name.as_str();
    line(format!("files: {total}"));
    // Versions rather than paths, so the summary holds no local paths.
    line(format!(
        "tools: checker {}, renderer {}, render {RENDER_DPI} dpi",
        tool_version(&tools.qpdf, "--version"),
        tool_version(&tools.pdftoppm, "-v")
    ));
    if tools.writer.is_lopdf() {
        line("writer: lopdf 0.47.0".to_owned());
    } else {
        line(format!(
            "writer: {} with arguments [{}]",
            tool_version(&tools.writer.qpdf, "--version"),
            tools.writer.args.join(" ")
        ));
    }
    line(String::new());

    // Load
    let load_ok = count(&|r| worker(r).is_some_and(|w| w.load == "ok"));
    let load_err = count(&|r| worker(r).is_some_and(|w| w.load == "error"));
    let load_panic = count(&|r| worker(r).is_some_and(|w| w.load == "panic"));
    let crashed = count(&|r| {
        r.worker_status.starts_with("crash") || r.worker_status.starts_with("reported-then")
    });
    // A qpdf writer that ends abnormally (an exit code other than 0, 2 or 3) is the counterpart of an
    // escaping panic.
    let tool_crashed = count(&|r| worker(r).is_some_and(|w| w.load == "crash"));
    let timeouts =
        count(&|r| r.worker_status == "timeout" || worker(r).is_some_and(|w| w.load == "timeout"));
    let encrypted =
        |r: &FileResult| worker(r).is_some_and(|w| w.encrypted) || r.qpdf_encrypted == Some(true);
    if tools.writer.is_lopdf() {
        line(format!(
            "lopdf load: ok {load_ok}, error {load_err}, caught panic {load_panic}; worker crash {crashed}, timeout {timeouts}"
        ));
    } else {
        line(format!(
            "qpdf write: read ok {load_ok}, error {load_err}, qpdf crash {tool_crashed}; worker crash {crashed}, timeout {timeouts}"
        ));
    }
    let recovered = |r: &FileResult, kind: &str| {
        worker(r).is_some_and(|w| w.xref_recovery.as_deref() == Some(kind))
    };
    line(format!(
        "cross-reference repaired on load: offset corrected {}, rebuilt by scanning {}",
        count(&|r| recovered(r, "OffsetCorrected")),
        count(&|r| recovered(r, "Reconstructed"))
    ));
    line(format!(
        "encrypted (lopdf or qpdf): {}",
        count(&|r| encrypted(r))
    ));

    // Criterion 1: clean load on valid unencrypted PDFs. "Valid" is what qpdf --check passes without
    // errors (exit 0). Files it passes only with warnings (exit 3, often a repaired cross-reference)
    // are counted separately, because the plan's target is about valid files.
    let is_clean = |r: &FileResult| {
        r.worker_status == "ok"
            && worker(r).is_some_and(|w| {
                w.load == "ok" && w.xref_recovery.as_deref() != Some("Reconstructed")
            })
    };
    line(String::new());
    for (label, exit, target) in [
        (
            format!("[1] clean {name} load on valid unencrypted PDFs (qpdf --check exit 0)"),
            0,
            " (target >= 98%)",
        ),
        (
            format!(
                "    also: clean {name} load on unencrypted PDFs that qpdf passes with warnings (exit 3)"
            ),
            3,
            "",
        ),
    ] {
        let group: Vec<&FileResult> = results
            .iter()
            .filter(|r| !encrypted(r) && r.qpdf_in == Some(exit))
            .collect();
        let clean = group.iter().filter(|r| is_clean(r)).count();
        let percent = if group.is_empty() {
            0.0
        } else {
            100.0 * clean as f64 / group.len() as f64
        };
        line(format!(
            "{label}: {clean}/{} = {percent:.1}%{target}",
            group.len()
        ));
        for r in group.iter().filter(|r| !is_clean(r)) {
            line(format!(
                "    not clean: {} [{}] {}",
                r.file,
                r.worker_status,
                worker(r)
                    .map(|w| format!(
                        "load={} recovery={:?} {}",
                        w.load,
                        w.xref_recovery,
                        w.load_error.clone().unwrap_or_default()
                    ))
                    .unwrap_or_default()
            ));
        }
    }
    line(format!(
        "    not counted: qpdf --check errors on input {}, qpdf did not finish {}",
        count(&|r| !encrypted(r) && r.qpdf_in == Some(2)),
        count(&|r| !encrypted(r) && !matches!(r.qpdf_in, Some(0) | Some(2) | Some(3)))
    ));
    for r in results
        .iter()
        .filter(|r| !encrypted(r) && r.qpdf_in == Some(2) && is_clean(r))
    {
        line(format!(
            "    qpdf --check reports errors but {name} loads it: {} {}",
            r.file,
            r.qpdf_in_note.clone().unwrap_or_default()
        ));
    }

    // Criterion 2: panics.
    let caught = count(&|r| {
        worker(r).is_some_and(|w| {
            w.load == "panic"
                || w.save == "panic"
                || w.reload_strict
                    .as_deref()
                    .is_some_and(|x| x.starts_with("panic"))
        })
    });
    if tools.writer.is_lopdf() {
        line(format!(
            "[2] escaping panics or crashes (worker died without a report): {crashed} (target 0); panics caught by catch_unwind: {caught}"
        ));
    } else {
        line(format!(
            "[2] crashes (worker died without a report, or qpdf ended abnormally): {} (target 0); timeouts {timeouts}; panics caught by catch_unwind in the strict reload: {caught}",
            crashed + tool_crashed
        ));
    }
    for r in results.iter().filter(|r| {
        r.worker_status.starts_with("crash") || r.worker_status.starts_with("reported-then")
    }) {
        line(format!("    crash: {} [{}]", r.file, r.worker_status));
    }
    for r in results
        .iter()
        .filter(|r| worker(r).is_some_and(|w| w.load == "crash" || w.load == "timeout"))
    {
        if let Some(w) = worker(r) {
            line(format!(
                "    qpdf {}: {} {}",
                w.load,
                r.file,
                w.load_error
                    .clone()
                    .or(w.save_error.clone())
                    .unwrap_or_default()
            ));
        }
    }
    for r in results.iter().filter(|r| {
        worker(r).is_some_and(|w| {
            w.load == "panic"
                || w.save == "panic"
                || w.reload_strict
                    .as_deref()
                    .is_some_and(|x| x.starts_with("panic"))
        })
    }) {
        if let Some(w) = worker(r) {
            line(format!(
                "    caught panic: {} load={} save={} reload={:?} {}",
                r.file,
                w.load,
                w.save,
                w.reload_strict,
                w.load_error
                    .clone()
                    .or(w.save_error.clone())
                    .unwrap_or_default()
            ));
        }
    }

    // Saves and criterion 3: qpdf --check on outputs.
    let saved = count(&|r| worker(r).is_some_and(|w| w.save == "ok"));
    let save_err =
        count(&|r| worker(r).is_some_and(|w| w.save == "error" || w.save == "write-error"));
    line(format!(
        "saved: {saved}; save error {save_err}; skipped encrypted {}, skipped rebuilt cross-reference {}",
        count(&|r| worker(r).is_some_and(|w| w.save == "skipped-encrypted")),
        count(&|r| worker(r).is_some_and(|w| w.save == "skipped-reconstructed"))
    ));
    for r in results
        .iter()
        .filter(|r| worker(r).is_some_and(|w| w.save == "error" || w.save == "write-error"))
    {
        if let Some(w) = worker(r) {
            line(format!(
                "    save error: {} {}",
                r.file,
                w.save_error.clone().unwrap_or_default()
            ));
        }
    }
    let out_errors: Vec<&FileResult> = results.iter().filter(|r| r.qpdf_out == Some(2)).collect();
    let out_errors_new: Vec<&&FileResult> =
        out_errors.iter().filter(|r| r.qpdf_in != Some(2)).collect();
    line(format!(
        "[3] qpdf --check errors on outputs: {} (target 0), of which the input had none: {}; outputs with warnings only: {}; outputs not checked (qpdf failed or timed out): {}",
        out_errors.len(),
        out_errors_new.len(),
        count(&|r| r.qpdf_out == Some(3)),
        count(&|r| worker(r).is_some_and(|w| w.save == "ok")
            && !matches!(r.qpdf_out, Some(0) | Some(2) | Some(3)))
    ));
    for r in &out_errors {
        line(format!(
            "    output error: {} (input exit {:?}) {}",
            r.file,
            r.qpdf_in,
            r.qpdf_out_note.clone().unwrap_or_default()
        ));
    }
    let new_warnings: Vec<&FileResult> = results
        .iter()
        .filter(|r| r.qpdf_in == Some(0) && r.qpdf_out == Some(3))
        .collect();
    line(format!(
        "    outputs with warnings whose input qpdf passed cleanly: {}",
        new_warnings.len()
    ));
    for r in &new_warnings {
        line(format!(
            "    new warning: {} {}",
            r.file,
            r.qpdf_out_note.clone().unwrap_or_default()
        ));
    }
    let reload_bad = count(&|r| {
        worker(r).is_some_and(|w| w.reload_strict.as_deref().is_some_and(|x| x != "ok"))
    });
    line(format!(
        "outputs that lopdf cannot reload in strict mode: {reload_bad}"
    ));
    for r in results.iter().filter(|r| {
        worker(r).is_some_and(|w| w.reload_strict.as_deref().is_some_and(|x| x != "ok"))
    }) {
        if let Some(w) = worker(r) {
            line(format!(
                "    strict reload: {} {}",
                r.file,
                w.reload_strict.clone().unwrap_or_default()
            ));
        }
    }
    let page_mismatch: Vec<&FileResult> = results
        .iter()
        .filter(|r| matches!((r.pages_in, r.pages_out), (Some(a), Some(b)) if a != b))
        .collect();
    line(format!("page count changed: {}", page_mismatch.len()));
    for r in &page_mismatch {
        line(format!(
            "    pages: {} {:?} -> {:?}",
            r.file, r.pages_in, r.pages_out
        ));
    }

    // Criterion 4: raster.
    let pages: Vec<(&FileResult, &PageCheck)> = results
        .iter()
        .flat_map(|r| r.raster.iter().map(move |p| (r, p)))
        .collect();
    let identical = pages
        .iter()
        .filter(|(_, p)| p.status == "identical")
        .count();
    let differ: Vec<&(&FileResult, &PageCheck)> = pages
        .iter()
        .filter(|(_, p)| p.status == "differs" || p.status == "size-differs")
        .collect();
    let render_fail_out = pages
        .iter()
        .filter(|(_, p)| p.status == "render-failed-output")
        .count();
    let render_fail_other = pages.len() - identical - differ.len() - render_fail_out;
    line(format!(
        "[4] sampled pages rendered and compared: {}; identical {identical}; differing {} (target 0); output failed to render where input rendered {render_fail_out}; other render failures {render_fail_other}",
        pages.len(),
        differ.len()
    ));
    for (r, p) in &differ {
        line(format!(
            "    differs: {} page {} {} {:?}/{:?} pixels",
            r.file, p.page, p.status, p.differing_pixels, p.pixels
        ));
    }
    for (r, p) in pages
        .iter()
        .filter(|(_, p)| p.status == "render-failed-output")
    {
        line(format!(
            "    output render failed: {} page {}",
            r.file, p.page
        ));
    }
    if tools.writer.is_lopdf() {
        lopdf_losses(results, &mut line);
    } else {
        qpdf_warnings(results, &mut line);
    }

    // Criterion 5: memory. For lopdf, "growth" is the worker's peak working set minus its working set
    // before it read the file, so it measures what loading, pruning, saving and reloading cost. For
    // qpdf, it is the peak working set of the qpdf process that wrote the file.
    let mut memory: Vec<(u64, u64, u64, &str)> = results
        .iter()
        .filter_map(|r| {
            let w = worker(r)?;
            let peak = w.peak_working_set?;
            let growth = peak.saturating_sub(w.baseline_working_set.unwrap_or(0));
            Some((growth, peak, r.bytes, r.file.as_str()))
        })
        .collect();
    memory.sort_unstable_by_key(|m| std::cmp::Reverse(m.0));
    let mut ratios: Vec<f64> = memory
        .iter()
        .filter(|(_, _, b, _)| *b >= 1024 * 1024)
        .map(|(g, _, b, _)| *g as f64 / *b as f64)
        .collect();
    ratios.sort_unstable_by(|a, b| a.total_cmp(b));
    let median = ratios.get(ratios.len() / 2).copied().unwrap_or(0.0);
    let p95 = ratios.get(ratios.len() * 95 / 100).copied().unwrap_or(0.0);
    let ratio_max = ratios.last().copied().unwrap_or(0.0);
    let (whose, growth) = if tools.writer.is_lopdf() {
        ("", "growth while handling one file")
    } else {
        (" of the qpdf process", "qpdf peak")
    };
    line(format!(
        "[5] peak working set{whose}: max {:.1} MB, max {growth} {:.1} MB; {growth} / file size for the {} files of 1 MB or more: median {median:.1}x, 95th percentile {p95:.1}x, max {ratio_max:.1}x",
        memory.iter().map(|m| m.1).max().map_or(0.0, megabytes),
        memory.first().map_or(0.0, |m| megabytes(m.0)),
        ratios.len()
    ));
    for (g, p, b, f) in memory.iter().take(5) {
        line(format!(
            "    {growth} {:.1} MB (peak {:.1} MB) for {:.1} MB file: {f}",
            megabytes(*g),
            megabytes(*p),
            megabytes(*b)
        ));
    }
    let largest = results.iter().max_by_key(|r| r.bytes);
    if let Some(r) = largest {
        line(format!(
            "largest input: {:.1} MB ({}), peak {:.1} MB",
            megabytes(r.bytes),
            r.file,
            worker(r)
                .and_then(|w| w.peak_working_set)
                .map_or(0.0, megabytes)
        ));
    }
    let slowest = results
        .iter()
        .max_by(|a, b| a.seconds.total_cmp(&b.seconds));
    if let Some(r) = slowest {
        line(format!(
            "slowest file (all checks): {:.1} s ({})",
            r.seconds, r.file
        ));
    }

    // Per source: the first folder under the corpus directory.
    line(String::new());
    line("by source: files, valid unencrypted (qpdf exit 0), clean load of those, saved, output qpdf errors, sampled pages differing, caught panics, crashes or timeouts".to_owned());
    let mut sources: Vec<&str> = results.iter().map(|r| source_of(&r.file)).collect();
    sources.sort_unstable();
    sources.dedup();
    for source in sources {
        let group: Vec<&FileResult> = results
            .iter()
            .filter(|r| source_of(&r.file) == source)
            .collect();
        let in_group = |f: &dyn Fn(&FileResult) -> bool| group.iter().filter(|r| f(r)).count();
        let valid = in_group(&|r| !encrypted(r) && r.qpdf_in == Some(0));
        let clean = in_group(&|r| !encrypted(r) && r.qpdf_in == Some(0) && is_clean(r));
        let saved = in_group(&|r| worker(r).is_some_and(|w| w.save == "ok"));
        let out_errors = in_group(&|r| r.qpdf_out == Some(2));
        let differing: usize = group
            .iter()
            .map(|r| {
                r.raster
                    .iter()
                    .filter(|p| p.status == "differs" || p.status == "size-differs")
                    .count()
            })
            .sum();
        let panics = in_group(&|r| {
            worker(r).is_some_and(|w| {
                w.load == "panic"
                    || w.save == "panic"
                    || w.reload_strict
                        .as_deref()
                        .is_some_and(|x| x.starts_with("panic"))
            })
        });
        let died = in_group(&|r| {
            r.worker_status != "ok"
                || worker(r).is_some_and(|w| w.load == "crash" || w.load == "timeout")
        });
        line(format!(
            "    {source}: {}, {valid}, {clean}, {saved}, {out_errors}, {differing}, {panics}, {died}",
            group.len()
        ));
    }
    s
}

/// The first line a tool prints for its version option (qpdf prints it to standard output, pdftoppm
/// to the error stream).
fn tool_version(exe: &Path, flag: &str) -> String {
    run(Command::new(exe).arg(flag), TOOL_TIMEOUT)
        .ok()
        .and_then(|ran| {
            ran.stdout
                .lines()
                .chain(ran.stderr.lines())
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "unknown version".to_owned())
}

fn differing_pages(r: &FileResult) -> usize {
    r.raster
        .iter()
        .filter(|p| p.status == "differs" || p.status == "size-differs")
        .count()
}

/// What qpdf warned about while writing, split into the warnings `harmless_warning` accepts and the
/// rest, and what each refusal rule would leave.
fn qpdf_warnings(results: &[FileResult], line: &mut impl FnMut(String)) {
    let written = |r: &&FileResult| r.worker.as_ref().is_some_and(|w| w.save == "ok");
    let warnings = |r: &FileResult| -> Vec<String> {
        r.worker
            .as_ref()
            .map(|w| w.writer_warnings.clone())
            .unwrap_or_default()
    };
    let warned: Vec<&FileResult> = results
        .iter()
        .filter(written)
        .filter(|r| r.worker.as_ref().is_some_and(|w| w.writer_exit == Some(3)))
        .collect();
    // A write with exit 3 but no WARNING line it could classify counts as "other".
    let only_harmless = |r: &FileResult| {
        r.worker
            .as_ref()
            .is_some_and(|w| w.writer_warning_count > 0 && w.writer_other_warning_count == 0)
    };
    let warning_count = |r: &FileResult| r.worker.as_ref().map_or(0, |w| w.writer_warning_count);
    let input_exit = |code: i32| warned.iter().filter(|r| r.qpdf_in == Some(code)).count();
    line(format!(
        "written with qpdf warnings: {} (qpdf --check on their inputs: exit 0 {}, 3 {}, 2 {}); of these, output qpdf errors {}, sampled pages differing {}",
        warned.len(),
        input_exit(0),
        input_exit(3),
        input_exit(2),
        warned.iter().filter(|r| r.qpdf_out == Some(2)).count(),
        warned.iter().map(|r| differing_pages(r)).sum::<usize>()
    ));
    line(format!(
        "    only warnings qpdf calls harmless (missing xref-stream entry, wrong object count, whitespace after `stream`; not offset 0): {}; other warnings: {}",
        warned.iter().filter(|r| only_harmless(r)).count(),
        warned.iter().filter(|r| !only_harmless(r)).count()
    ));
    for r in &warned {
        let lines = warnings(r);
        let shown: Vec<&String> = if only_harmless(r) {
            lines.iter().take(1).collect()
        } else {
            lines
                .iter()
                .filter(|l| !harmless_warning(l))
                .take(3)
                .collect()
        };
        line(format!(
            "    {}: {} (input check exit {:?}, {} warning line(s)) {}",
            if only_harmless(r) {
                "harmless"
            } else {
                "other"
            },
            r.file,
            r.qpdf_in,
            warning_count(r),
            shown
                .iter()
                .map(|l| l.as_str())
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    let leaves = |label: &str, kept: &[&FileResult], line: &mut dyn FnMut(String)| {
        line(format!(
            "{label}: saved {}; of the saved, output qpdf errors {}, outputs with warnings {}, sampled pages differing {}",
            kept.len(),
            kept.iter().filter(|r| r.qpdf_out == Some(2)).count(),
            kept.iter().filter(|r| r.qpdf_out == Some(3)).count(),
            kept.iter().map(|r| differing_pages(r)).sum::<usize>()
        ));
    };
    let exit_zero: Vec<&FileResult> = results
        .iter()
        .filter(written)
        .filter(|r| r.worker.as_ref().is_some_and(|w| w.writer_exit == Some(0)))
        .collect();
    leaves(
        "if every write with warnings were refused",
        &exit_zero,
        &mut *line,
    );
    let allowed: Vec<&FileResult> = results
        .iter()
        .filter(written)
        .filter(|r| {
            r.worker.as_ref().is_some_and(|w| {
                w.writer_exit == Some(0) || (w.writer_exit == Some(3) && only_harmless(r))
            })
        })
        .collect();
    leaves(
        "if writes with other warnings were refused",
        &allowed,
        &mut *line,
    );
    // The engine's verification step runs `qpdf --check` on its output; an output it reports errors
    // in (exit 2) is not saved.
    let checked: Vec<&FileResult> = allowed
        .iter()
        .copied()
        .filter(|r| r.qpdf_out != Some(2))
        .collect();
    leaves(
        "    and outputs that qpdf --check reports errors in were refused too",
        &checked,
        &mut *line,
    );
}

/// The lopdf-specific losses the spike found: streams without /Length, objects lopdf did not load,
/// and references to them, with what two further refusal rules would change.
fn lopdf_losses(results: &[FileResult], line: &mut impl FnMut(String)) {
    fn worker(r: &FileResult) -> Option<&WorkerReport> {
        r.worker.as_ref()
    }
    let count = |f: &dyn Fn(&FileResult) -> bool| results.iter().filter(|r| f(r)).count();
    let encrypted =
        |r: &FileResult| worker(r).is_some_and(|w| w.encrypted) || r.qpdf_encrypted == Some(true);
    let no_length: Vec<&FileResult> = results
        .iter()
        .filter(|r| worker(r).is_some_and(|w| w.streams_without_length.unwrap_or(0) > 0))
        .collect();
    line(format!(
        "files with a stream that has no /Length: {} (saved {})",
        no_length.len(),
        no_length
            .iter()
            .filter(|r| worker(r).is_some_and(|w| w.save == "ok"))
            .count()
    ));
    for r in &no_length {
        line(format!(
            "    no /Length: {} save={} qpdf in {:?} out {:?} pages {}",
            r.file,
            worker(r).map(|w| w.save.as_str()).unwrap_or_default(),
            r.qpdf_in,
            r.qpdf_out,
            r.raster
                .iter()
                .map(|p| format!("{}:{}", p.page, p.status))
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    let unloaded: Vec<&FileResult> = results
        .iter()
        .filter(|r| worker(r).is_some_and(|w| w.unloaded_objects.unwrap_or(0) > 0))
        .collect();
    line(format!(
        "files with cross-reference entries whose object lopdf did not load: {} (saved {})",
        unloaded.len(),
        unloaded
            .iter()
            .filter(|r| worker(r).is_some_and(|w| w.save == "ok"))
            .count()
    ));
    for r in &unloaded {
        line(format!(
            "    not loaded: {} {} object(s), references to them after loading {}, save={} qpdf in {:?} out {:?}",
            r.file,
            worker(r)
                .and_then(|w| w.unloaded_objects)
                .unwrap_or_default(),
            worker(r)
                .and_then(|w| w.missing_references)
                .unwrap_or_default(),
            worker(r).map(|w| w.save.as_str()).unwrap_or_default(),
            r.qpdf_in,
            r.qpdf_out
        ));
    }
    let dangling =
        |r: &FileResult| worker(r).is_some_and(|w| w.missing_references.unwrap_or(0) > 0);
    line(format!(
        "files whose loaded objects reference an object that is not loaded: {} (saved {}, encrypted {})",
        count(&dangling),
        count(&|r| dangling(r) && worker(r).is_some_and(|w| w.save == "ok")),
        count(&|r| dangling(r) && encrypted(r))
    ));
    for r in results.iter().filter(|r| dangling(r) && !encrypted(r)) {
        line(format!(
            "    missing reference: {} {} reference(s), save={}",
            r.file,
            worker(r)
                .and_then(|w| w.missing_references)
                .unwrap_or_default(),
            worker(r).map(|w| w.save.as_str()).unwrap_or_default()
        ));
    }
    // What two further refusal rules would change: refuse a file with a stream that has no /Length,
    // or one whose objects reference an object lopdf did not load (neither rule is in ADR-008 yet).
    let refused = |r: &FileResult| {
        worker(r).is_some_and(|w| {
            w.streams_without_length.unwrap_or(0) > 0 || w.missing_references.unwrap_or(0) > 0
        })
    };
    let kept: Vec<&FileResult> = results
        .iter()
        .filter(|r| worker(r).is_some_and(|w| w.save == "ok") && !refused(r))
        .collect();
    let kept_differing = kept
        .iter()
        .flat_map(|r| r.raster.iter())
        .filter(|p| p.status == "differs" || p.status == "size-differs")
        .count();
    line(format!(
        "with both further refusal rules: saved {}, refused in addition {}; of the saved, output qpdf errors {}, sampled pages differing {}",
        kept.len(),
        count(&|r| worker(r).is_some_and(|w| w.save == "ok") && refused(r)),
        kept.iter().filter(|r| r.qpdf_out == Some(2)).count(),
        kept_differing
    ));
}

fn source_of(file: &str) -> &str {
    file.split_once('/').map_or(file, |(first, _)| first)
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

/// Every value given after `name` (for options that can be repeated).
fn arg_values(args: &[String], name: &str) -> Vec<String> {
    args.windows(2)
        .filter(|pair| pair.first().is_some_and(|a| a == name))
        .filter_map(|pair| pair.get(1).cloned())
        .collect()
}

fn main() -> AnyResult<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--worker-qpdf") {
        let input = PathBuf::from(args.get(2).ok_or("missing input")?);
        let output = PathBuf::from(args.get(3).ok_or("missing output")?);
        let qpdf = PathBuf::from(args.get(4).ok_or("missing qpdf")?);
        let extra = args.get(5..).unwrap_or_default();
        let report = run_qpdf_worker(&input, &output, &qpdf, extra);
        println!("{REPORT_PREFIX}{}", serde_json::to_string(&report)?);
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("--worker") {
        let input = PathBuf::from(args.get(2).ok_or("missing input")?);
        let output = PathBuf::from(args.get(3).ok_or("missing output")?);
        let (baseline, _) = peak_memory();
        let mut report = run_worker(&input, &output);
        report.baseline_working_set = baseline;
        let (peak, private) = peak_memory();
        report.peak_working_set = peak;
        report.peak_private = private;
        println!("{REPORT_PREFIX}{}", serde_json::to_string(&report)?);
        return Ok(());
    }

    let corpus = PathBuf::from(args.get(1).ok_or(
        "usage: pdf_corpus_spike <corpus-dir> <work-dir> --qpdf <exe> --pdftoppm <exe> [--jobs N]",
    )?);
    let work = PathBuf::from(args.get(2).ok_or("missing work dir")?);
    let qpdf = PathBuf::from(arg_value(&args, "--qpdf").ok_or("missing --qpdf")?);
    let writer = Writer {
        name: arg_value(&args, "--writer").unwrap_or_else(|| "lopdf".to_owned()),
        qpdf: arg_value(&args, "--writer-qpdf").map_or_else(|| qpdf.clone(), PathBuf::from),
        args: arg_values(&args, "--writer-arg"),
    };
    if !matches!(writer.name.as_str(), "lopdf" | "qpdf") {
        return Err("--writer must be lopdf or qpdf".into());
    }
    if writer.is_lopdf() && !writer.args.is_empty() {
        return Err("--writer-arg only applies to --writer qpdf".into());
    }
    let tools = Arc::new(Tools {
        qpdf,
        pdftoppm: PathBuf::from(arg_value(&args, "--pdftoppm").ok_or("missing --pdftoppm")?),
        writer,
    });
    let jobs: usize = arg_value(&args, "--jobs")
        .and_then(|j| j.parse().ok())
        .unwrap_or(6)
        .max(1);

    let mut files = Vec::new();
    collect_pdfs(&corpus, &mut files)?;
    files.sort();
    fs::create_dir_all(work.join("out"))?;
    fs::create_dir_all(work.join("render"))?;
    eprintln!("{} PDF files, {jobs} at a time", files.len());

    let queue: Arc<Mutex<VecDeque<(usize, PathBuf)>>> =
        Arc::new(Mutex::new(files.into_iter().enumerate().collect()));
    let results: Arc<Mutex<Vec<FileResult>>> = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for _ in 0..jobs {
        let queue = Arc::clone(&queue);
        let results = Arc::clone(&results);
        let tools = Arc::clone(&tools);
        let corpus = corpus.clone();
        let work = work.clone();
        handles.push(std::thread::spawn(move || {
            loop {
                let next = match queue.lock() {
                    Ok(mut q) => q.pop_front(),
                    Err(_) => None,
                };
                let Some((index, file)) = next else { break };
                let result = check_file(index, &file, &corpus, &work, &tools);
                if let Ok(mut all) = results.lock() {
                    all.push(result);
                    if all.len() % 25 == 0 {
                        eprintln!("{} done", all.len());
                    }
                }
            }
        }));
    }
    for handle in handles {
        handle.join().map_err(|_| "a worker thread failed")?;
    }

    let mut results = results.lock().map_err(|_| "results lock poisoned")?.clone();
    results.sort_by(|a, b| a.file.cmp(&b.file));
    let mut jsonl = String::new();
    for r in &results {
        jsonl.push_str(&serde_json::to_string(r)?);
        jsonl.push('\n');
    }
    fs::write(work.join("results.jsonl"), jsonl)?;
    let summary = summarise(&results, &tools);
    fs::write(work.join("summary.txt"), &summary)?;
    print!("{summary}");
    Ok(())
}
