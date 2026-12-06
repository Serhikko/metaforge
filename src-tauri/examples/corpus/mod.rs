//! Shared by the PDF corpus runs `pdf_strip_corpus` and `pdf_edit_corpus`: the engine's tools for a worker
//! ([`engine`]), running a program with a deadline ([`run`]), the checks every saved copy gets from qpdf and
//! pdftoppm rather than from the engine ([`check_copy`]), the pool of worker processes ([`run_all`]), the
//! summary lines both runs print, the comparison with a plain qpdf spike run ([`baseline_lines`]) and the
//! masking of local paths in anything recorded ([`masked`]).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use metaforge_lib::engines::exiftool::launch_spec;
use metaforge_lib::engines::pdf::Qpdf;
use serde::Serialize;
use serde::de::DeserializeOwned;

pub type AnyResult<T> = Result<T, Box<dyn Error>>;

/// The engine runs qpdf several times per file, each run with its own 120 s deadline; no file of the
/// spike corpus comes near this limit.
const WORKER_TIMEOUT: Duration = Duration::from_secs(600);
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(120);
pub const RENDER_DPI: &str = "50";
/// Pages rendered for a copy saved with `qpdf --check` warnings (all of them, up to this many).
pub const MAX_PAGES_RENDERED: u64 = 300;

/// The tools, with absolute paths (the worker processes run in other folders): qpdf, which the engine runs
/// and which also checks each copy, pdftoppm, and the ExifTool the engine reads each copy with.
pub struct Tools {
    pub qpdf: PathBuf,
    pub pdftoppm: PathBuf,
    pub exiftool: PathBuf,
}

impl Tools {
    /// The tools named by `--qpdf`, `--pdftoppm` and `--exiftool`.
    pub fn from_args(args: &[String], usage: &str) -> AnyResult<Self> {
        Ok(Self {
            qpdf: std::path::absolute(arg_value(args, "--qpdf").ok_or(usage)?)?,
            pdftoppm: std::path::absolute(arg_value(args, "--pdftoppm").ok_or(usage)?)?,
            exiftool: std::path::absolute(arg_value(args, "--exiftool").ok_or(usage)?)?,
        })
    }

    /// The tools' versions, for a summary's first line.
    pub fn versions(&self) -> String {
        format!(
            "qpdf: {}; pdftoppm: {}; ExifTool: {}",
            tool_version(&self.qpdf, "--version"),
            tool_version(&self.pdftoppm, "-v"),
            tool_version(&self.exiftool, "-ver")
        )
    }
}

/// The engine's tools in a worker, as the app sets them up: qpdf with `<scratch>/private` as its private
/// folder, and ExifTool, which reads every copy before it is saved, with its own folders under
/// `<scratch>/sidecar`.
pub fn engine(qpdf: &Path, exiftool: &Path, scratch: &Path) -> AnyResult<Qpdf> {
    let exiftool = launch_spec(exiftool, &scratch.join("sidecar"))?;
    Ok(Qpdf::new(qpdf.to_path_buf(), scratch.join("private")).with_exiftool(exiftool))
}

/// Whether `note` is one MetaForge gives when a value the save removed is still found elsewhere in the
/// copy (check 5 of the structural verifier). Such notes say where, never the value.
pub fn is_found_note(note: &str) -> bool {
    note.contains(" still appears in ") || note.contains(" still appear in ")
}

/// `note` with each run of digits made `N`, so that notes naming pages and counts are counted by kind.
pub fn note_kind(note: &str) -> String {
    let mut kind = String::with_capacity(note.len());
    let mut digits = false;
    for c in note.chars() {
        if c.is_ascii_digit() {
            if !digits {
                kind.push('N');
            }
            digits = true;
        } else {
            kind.push(c);
            digits = false;
        }
    }
    kind
}

/// The value given after `name` on the command line.
pub fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

pub fn short(text: &str) -> String {
    text.replace(['\r', '\n'], " ").chars().take(240).collect()
}

/// `text` with the scratch folder and the user profile replaced by labels.
pub fn mask_paths(text: &str, scratch: &Path) -> String {
    let mut text = text.to_owned();
    let scratch = scratch.display().to_string();
    text = text
        .replace(&scratch, "<scratch>")
        .replace(&scratch.replace('\\', "/"), "<scratch>");
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let profile = profile.to_string_lossy().into_owned();
        if !profile.is_empty() {
            text = text
                .replace(&profile, "<profile>")
                .replace(&profile.replace('\\', "/"), "<profile>");
        }
    }
    text
}

/// `text` with the scratch folder and the user profile replaced by labels, shortened.
pub fn masked(text: &str, scratch: &Path) -> String {
    short(&mask_paths(text, scratch))
}

pub fn millis(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// This process's peak working set and peak private memory, in bytes.
#[cfg(windows)]
pub fn peak_memory() -> (Option<u64>, Option<u64>) {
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
pub fn peak_memory() -> (Option<u64>, Option<u64>) {
    (None, None)
}

pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Runs `command` with no input, reading both outputs, and kills it after `timeout`.
pub fn run(command: &mut Command, timeout: Duration) -> AnyResult<Ran> {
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
    let status = loop {
        if let Some(status) = child.try_wait()? {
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
    })
}

/// Runs this program again as a worker process with `args` and reads the report the worker prints on a
/// line starting with `prefix`. Returns the worker's status (`ok`, `timeout`, `spawn-failed: ...`,
/// `reported-then-exit-...`, or `crash-exit-...` with the line saying where it panicked or that it
/// overflowed its stack, masked, or `no panic location`) and the report.
pub fn run_worker_process<R: DeserializeOwned>(
    args: &[&OsStr],
    prefix: &str,
    scratch: &Path,
) -> (String, Option<R>) {
    let ran = match std::env::current_exe() {
        Ok(exe) => run(Command::new(exe).args(args), WORKER_TIMEOUT).map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    match ran {
        Err(e) => (format!("spawn-failed: {}", short(&e)), None),
        Ok(ran) if ran.timed_out => ("timeout".to_owned(), None),
        Ok(ran) => {
            let report = ran
                .stdout
                .lines()
                .find_map(|l| l.strip_prefix(prefix))
                .and_then(|json| serde_json::from_str::<R>(json).ok());
            let status = match (&report, ran.code) {
                (Some(_), Some(0)) => "ok".to_owned(),
                (Some(_), code) => format!("reported-then-exit-{code:?}"),
                // Only the line that says where the worker panicked, or that it overflowed its stack:
                // the message can quote the text being worked on (a string cut at the wrong place, for
                // example). A panic's line names a source file, which for a dependency is under the
                // user profile (Cargo's registry). Any other crash leaves no such line.
                (None, code) => format!(
                    "crash-exit-{code:?}: {}",
                    ran.stderr
                        .lines()
                        .find(|line| line.starts_with("thread '"))
                        .map_or_else(
                            || "no panic location".to_owned(),
                            |line| masked(line.trim(), scratch)
                        )
                ),
            };
            (status, report)
        }
    }
}

/// qpdf's first three message lines about `pdf`, with its path replaced by `label`.
pub fn qpdf_note(ran: &Ran, pdf: &Path, label: &str) -> Option<String> {
    let path = pdf.display().to_string();
    let lines: Vec<String> = ran
        .stderr
        .lines()
        .chain(ran.stdout.lines())
        .filter(|line| line.contains("WARNING") || line.contains("error") || line.contains("qpdf:"))
        .take(3)
        .map(|line| line.replace(&path, label))
        .collect();
    (!lines.is_empty()).then(|| short(&lines.join(" | ")))
}

fn qpdf_check(tools: &Tools, pdf: &Path) -> (Option<i32>, Option<String>) {
    match run(
        Command::new(&tools.qpdf).arg("--check").arg(pdf),
        TOOL_TIMEOUT,
    ) {
        Ok(ran) if ran.timed_out => (None, Some("qpdf timed out".to_owned())),
        Ok(ran) => (ran.code, qpdf_note(&ran, pdf, "<output>")),
        Err(e) => (None, Some(short(&e.to_string()))),
    }
}

/// qpdf's warning and error lines about `pdf`, each with the file's path replaced and every run of digits
/// replaced by `#` (qpdf renumbers objects and moves offsets when it writes), and how often each occurs.
/// Written for the corpus runs, apart from the engine's own comparison (`only_inherited_warnings`).
fn check_kinds(ran: &Ran, pdf: &Path) -> BTreeMap<String, usize> {
    let path = pdf.display().to_string();
    let mut kinds = BTreeMap::new();
    for line in ran.stderr.lines().chain(ran.stdout.lines()) {
        let line = line.trim();
        if !(line.starts_with("WARNING") || line.starts_with("ERROR")) {
            continue;
        }
        let line = line
            .replace(&path, "<file>")
            .replace(&path.replace('\\', "/"), "<file>");
        let mut kind = String::with_capacity(line.len());
        let mut in_number = false;
        for c in line.chars() {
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
        bump(&mut kinds, kind);
    }
    kinds
}

/// Compares `qpdf --check` on a saved copy that has warnings with `qpdf --check` on its original: every
/// warning of the copy must be reported for the original at least as often.
fn compare_with_original(tools: &Tools, input: &Path, output: &Path, scratch: &Path) -> String {
    let check = |pdf: &Path| {
        run(
            Command::new(&tools.qpdf).arg("--check").arg(pdf),
            TOOL_TIMEOUT,
        )
    };
    let (before, after) = match (check(input), check(output)) {
        (Ok(before), Ok(after)) if !before.timed_out && !after.timed_out => (before, after),
        _ => return "not-compared: qpdf did not finish".to_owned(),
    };
    if !matches!(before.code, Some(0 | 3)) || after.code != Some(3) {
        return format!(
            "not-compared: exits {:?} (original) and {:?} (copy)",
            before.code, after.code
        );
    }
    let original = check_kinds(&before, input);
    let new: Vec<String> = check_kinds(&after, output)
        .into_iter()
        .filter(|(kind, count)| original.get(kind).is_none_or(|seen| count > seen))
        .map(|(kind, count)| format!("{kind} x{count}"))
        .collect();
    if new.is_empty() {
        "inherited".to_owned()
    } else {
        masked(&format!("new: {}", new.join(" | ")), scratch)
    }
}

fn qpdf_pages(tools: &Tools, pdf: &Path) -> Option<u64> {
    let ran = run(
        Command::new(&tools.qpdf).arg("--show-npages").arg(pdf),
        TOOL_TIMEOUT,
    )
    .ok()?;
    // Exit 3 means the count was printed but qpdf also had warnings.
    if !matches!(ran.code, Some(0 | 3)) {
        return None;
    }
    ran.stdout.lines().next()?.trim().parse().ok()
}

#[derive(Serialize, Clone)]
pub struct PageCheck {
    pub page: u64,
    pub status: String,
    pub differing_pixels: Option<u64>,
    pub pixels: Option<u64>,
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

/// What qpdf and pdftoppm, rather than the engine, say about a saved copy.
#[derive(Serialize, Clone, Default)]
pub struct CopyChecks {
    pub qpdf_out: Option<i32>,
    pub qpdf_out_note: Option<String>,
    pub pages_in: Option<u64>,
    pub pages_out: Option<u64>,
    /// For an output whose `qpdf --check` exits 3: `inherited` when the original's check reports each of
    /// its warnings at least as often, `new: ...` with the ones it does not, or why it could not be compared.
    pub check_vs_original: Option<String>,
    pub raster: Vec<PageCheck>,
}

/// `qpdf --check` on the copy (compared with the original's when it reports warnings), both page counts,
/// and pages 1, 2 and last of both files rendered and compared pixel by pixel (every page, up to
/// [`MAX_PAGES_RENDERED`], of a copy with check warnings). `scratch` is masked in what is recorded;
/// `render_dir` holds the rendered pages and is removed afterwards.
pub fn check_copy(
    tools: &Tools,
    input: &Path,
    output: &Path,
    scratch: &Path,
    render_dir: &Path,
) -> CopyChecks {
    let (qpdf_out, qpdf_out_note) = qpdf_check(tools, output);
    let mut checks = CopyChecks {
        qpdf_out,
        qpdf_out_note,
        pages_in: qpdf_pages(tools, input),
        pages_out: qpdf_pages(tools, output),
        ..CopyChecks::default()
    };
    let mut sample = BTreeSet::from([1]);
    if let Some(n) = checks.pages_in.filter(|&n| n > 0) {
        if checks.qpdf_out == Some(3) {
            // A copy saved with check warnings: every page, up to a limit.
            sample.extend(1..=n.min(MAX_PAGES_RENDERED));
        } else {
            sample.insert(n.min(2));
            sample.insert(n);
        }
    }
    if checks.qpdf_out == Some(3) {
        checks.check_vs_original = Some(compare_with_original(tools, input, output, scratch));
    }
    let _ = fs::create_dir_all(render_dir);
    for page in sample {
        checks
            .raster
            .push(compare_page(tools, input, output, page, render_dir));
    }
    let _ = fs::remove_dir_all(render_dir);
    checks
}

/// Every PDF under `dir`, by extension.
pub fn collect_pdfs(dir: &Path, found: &mut Vec<PathBuf>) -> AnyResult<()> {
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

/// Runs `check` on every file, `jobs` at a time, reporting progress every 25 files, and returns the
/// results in the order of `files`. `check` gets each file's index in `files`.
pub fn run_all<R, F>(files: Vec<PathBuf>, jobs: usize, check: F) -> AnyResult<Vec<R>>
where
    R: Send + 'static,
    F: Fn(usize, &Path) -> R + Send + Sync + 'static,
{
    let total = files.len();
    let queue: Arc<Mutex<VecDeque<(usize, PathBuf)>>> =
        Arc::new(Mutex::new(files.into_iter().enumerate().collect()));
    let results: Arc<Mutex<Vec<(usize, R)>>> = Arc::new(Mutex::new(Vec::new()));
    let check = Arc::new(check);
    let mut handles = Vec::new();
    for _ in 0..jobs.max(1) {
        let queue = Arc::clone(&queue);
        let results = Arc::clone(&results);
        let check = Arc::clone(&check);
        handles.push(std::thread::spawn(move || {
            loop {
                let next = match queue.lock() {
                    Ok(mut q) => q.pop_front(),
                    Err(_) => None,
                };
                let Some((index, file)) = next else { break };
                let result = check(index, &file);
                if let Ok(mut all) = results.lock() {
                    all.push((index, result));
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
    let mut results = std::mem::take(&mut *results.lock().map_err(|_| "results lock poisoned")?);
    if results.len() != total {
        return Err(format!("{} of {total} files were checked", results.len()).into());
    }
    results.sort_by_key(|(index, _)| *index);
    Ok(results.into_iter().map(|(_, result)| result).collect())
}

/// `file` → the spike's `save` outcome, from a `pdf_corpus_spike` results file.
pub fn read_baseline(path: &Path) -> AnyResult<BTreeMap<String, String>> {
    let mut saves = BTreeMap::new();
    for line in fs::read_to_string(path)?.lines() {
        let value: serde_json::Value = serde_json::from_str(line)?;
        if let Some(file) = value["file"].as_str() {
            let save = value["worker"]["save"].as_str().unwrap_or("no-report");
            saves.insert(file.to_owned(), save.to_owned());
        }
    }
    Ok(saves)
}

fn tool_version(exe: &Path, flag: &str) -> String {
    run(Command::new(exe).arg(flag), TOOL_TIMEOUT).map_or_else(
        |_| "unknown".to_owned(),
        |ran| {
            format!("{}{}", ran.stdout, ran.stderr)
                .lines()
                .next()
                .unwrap_or("unknown")
                .trim()
                .to_owned()
        },
    )
}

pub fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Adds one to `key`'s count.
pub fn bump(counts: &mut BTreeMap<String, usize>, key: impl Into<String>) {
    *counts.entry(key.into()).or_default() += 1;
}

/// A summary, written line by line.
#[derive(Default)]
pub struct Summary(String);

impl Summary {
    pub fn line(&mut self, text: impl AsRef<str>) {
        self.0.push_str(text.as_ref());
        self.0.push('\n');
    }

    pub fn blank(&mut self) {
        self.0.push('\n');
    }

    /// Counts, each as `  {n:4}  {label}`.
    pub fn counts(&mut self, counts: &BTreeMap<String, usize>) {
        for (label, n) in counts {
            self.line(format!("  {n:4}  {label}"));
        }
    }

    /// Lists under their titles, each item on its own line; empty lists are left out.
    pub fn lists(&mut self, lists: Vec<(&str, Vec<String>)>) {
        for (title, list) in lists {
            if !list.is_empty() {
                self.blank();
                self.line(format!("{title}:"));
                for item in list {
                    self.line(format!("  {item}"));
                }
            }
        }
    }

    pub fn into_text(self) -> String {
        self.0
    }
}

/// One saved copy as the summary lines of [`check_lines`] and [`raster_lines`] see it.
pub struct SavedCopy<'a> {
    pub file: &'a str,
    pub checks: &'a CopyChecks,
    /// The outcome says some content was already damaged in the original.
    pub damage_note: bool,
}

/// The saved copies' `qpdf --check` exits, how their warnings compare with the originals', the damage
/// notes and the page counts. Returns the copies whose warnings the original's check does not account
/// for, and those whose page count differs or could not be read.
pub fn check_lines(summary: &mut Summary, saved: &[SavedCopy]) -> (Vec<String>, Vec<String>) {
    let mut check_codes = BTreeMap::new();
    for copy in saved {
        bump(
            &mut check_codes,
            format!("qpdf --check exit {:?}", copy.checks.qpdf_out),
        );
    }
    summary.counts(&check_codes);
    // Copies with check warnings, compared here with `qpdf --check` on their originals.
    let warned: Vec<&SavedCopy> = saved
        .iter()
        .filter(|c| c.checks.qpdf_out == Some(3))
        .collect();
    let inherited = warned
        .iter()
        .filter(|c| c.checks.check_vs_original.as_deref() == Some("inherited"))
        .count();
    let not_inherited: Vec<String> = warned
        .iter()
        .filter(|c| c.checks.check_vs_original.as_deref() != Some("inherited"))
        .map(|c| format!("{}: {:?}", c.file, c.checks.check_vs_original))
        .collect();
    summary.line(format!(
        "  {inherited:4}  of the copies with check warnings: qpdf --check on the original reports each of them at least as often (compared here, file names and numbers set aside)"
    ));
    summary.line(format!(
        "  {:4}  of the copies with check warnings: a warning the original's check does not report as often, or not compared",
        not_inherited.len()
    ));
    let noted = |note: bool, clean: bool| {
        saved
            .iter()
            .filter(|c| c.damage_note == note && (c.checks.qpdf_out == Some(0)) == clean)
            .count()
    };
    summary.line(format!(
        "  {:4}  outcomes that say content was already damaged ({} of them with a clean check); {} copies with check warnings and no such note",
        noted(true, false) + noted(true, true),
        noted(true, true),
        noted(false, false)
    ));
    let page_mismatch: Vec<String> = saved
        .iter()
        .filter(|c| c.checks.pages_in.is_none() || c.checks.pages_in != c.checks.pages_out)
        .map(|c| c.file.to_owned())
        .collect();
    summary.line(format!(
        "  {:4}  page count differs from the input, or could not be read",
        page_mismatch.len()
    ));
    (not_inherited, page_mismatch)
}

/// How the rendered pages compare. Returns the pages that are not identical.
pub fn raster_lines(summary: &mut Summary, saved: &[SavedCopy]) -> Vec<String> {
    let mut pages = BTreeMap::new();
    let mut differing = Vec::new();
    for copy in saved {
        for check in &copy.checks.raster {
            bump(&mut pages, check.status.clone());
            if check.status != "identical" {
                differing.push(format!(
                    "{} page {}: {} ({:?} of {:?} pixels)",
                    copy.file, check.page, check.status, check.differing_pixels, check.pixels
                ));
            }
        }
    }
    let sampled: usize = pages.values().sum();
    summary.line(format!(
        "  Rendered pages compared: {sampled} (pages 1, 2 and last; every page, up to {MAX_PAGES_RENDERED}, of the copies with check warnings)"
    ));
    summary.counts(&pages);
    differing
}

/// One file's run, as the time and memory lines see it.
pub struct Timing {
    pub bytes: u64,
    /// The engine's peak working set in the worker.
    pub peak: Option<u64>,
    /// The engine's own time for the file.
    pub millis: Option<u64>,
    /// The whole time for the file, checks included.
    pub seconds: f64,
}

/// The engine's peak memory, its slowest file (`what` says what it did, such as "to edit") and the total
/// time.
pub fn time_lines(summary: &mut Summary, runs: &[Timing], what: &str) {
    if let Some((peak, run)) = runs
        .iter()
        .filter_map(|r| Some((r.peak?, r)))
        .max_by_key(|(peak, _)| *peak)
    {
        summary.line(format!(
            "Engine peak working set: {:.1} MB (for a {:.1} MB file)",
            megabytes(peak),
            megabytes(run.bytes)
        ));
    }
    if let Some((ms, run)) = runs
        .iter()
        .filter_map(|r| Some((r.millis?, r)))
        .max_by_key(|(ms, _)| *ms)
    {
        summary.line(format!(
            "Slowest file: {:.1} s {what} (a {:.1} MB file)",
            ms as f64 / 1000.0,
            megabytes(run.bytes)
        ));
    }
    let seconds: f64 = runs.iter().map(|r| r.seconds).sum();
    summary.line(format!(
        "Total time over all files (incl. checks): {seconds:.0} s"
    ));
}

/// One file's outcome, for the comparison with a plain qpdf run.
pub struct Outcome<'a> {
    pub file: &'a str,
    /// `None` when the engine saved a copy, or why it did not.
    pub refused: Option<String>,
}

/// The comparison with a plain qpdf spike run: files both saved, files plain qpdf saved but the engine
/// refused (by reason, with up to 12 names each), and files only the engine saved.
pub fn baseline_lines(
    summary: &mut Summary,
    baseline: &BTreeMap<String, String>,
    outcomes: &[Outcome],
) {
    summary.blank();
    let mut refused = BTreeMap::new();
    let mut examples: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    let mut both = 0;
    let mut only_engine = Vec::new();
    for outcome in outcomes {
        let plain = baseline.get(outcome.file).map(String::as_str);
        match (plain == Some("ok"), &outcome.refused) {
            (true, None) => both += 1,
            (true, Some(reason)) => {
                bump(&mut refused, reason.clone());
                examples
                    .entry(reason.clone())
                    .or_default()
                    .push(outcome.file);
            }
            (false, None) => only_engine.push(outcome.file),
            (false, Some(_)) => {}
        }
    }
    summary.line(format!(
        "Against the plain qpdf run: {both} saved by both; {} saved by plain qpdf but refused by the engine; {} saved only by the engine",
        refused.values().sum::<usize>(),
        only_engine.len()
    ));
    for (reason, n) in &refused {
        summary.line(format!("  {n:4}  {reason}"));
        let files = &examples[reason];
        let listed: Vec<&str> = files.iter().take(12).copied().collect();
        summary.line(format!(
            "        {}{}",
            listed.join(", "),
            if files.len() > listed.len() {
                format!(", and {} more", files.len() - listed.len())
            } else {
                String::new()
            }
        ));
    }
    for file in only_engine {
        summary.line(format!("  saved only by the engine: {file}"));
    }
}
