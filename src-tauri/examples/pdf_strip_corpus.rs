//! M4 regression run: the PDF engine's Strip (`engines::pdf`) over a folder of PDFs, normally the spike
//! corpus (`scripts/labs/pdf-corpus-manifest.tsv`).
//!
//! For each PDF a worker process (this program with `--worker`) copies the file into its own scratch
//! folder under a fixed name, inspects it with `inspect_pdf` and strips it with `save_pdf_strip` as the app
//! does (copy mode; a signed file is confirmed, so signed files are exercised too), and reports what
//! happened: the inspection's counts, and the saved output or the error code and message. The worker's
//! peak memory is the engine's own (qpdf's JSON is parsed in MetaForge's process; qpdf runs separately).
//!
//! The driver then checks each output without the engine's help: `qpdf --check` (when it reports
//! warnings, also on the original, and every warning of the copy must be reported for the original at
//! least as often), the page count, the output's qpdf JSON searched for any `/Metadata`, `/PieceInfo`,
//! `/LastModified` or `/Thumb` key and a trailer `/Info`, and pages 1, 2 and last of input and output
//! (every page of a copy with check warnings) rendered with `pdftoppm` and compared pixel by pixel. With `--baseline <results.jsonl>` (from a `pdf_corpus_spike` run with qpdf as the
//! writer), the summary also lists the files plain qpdf saved but the engine refused, by reason.
//!
//! Results go to `<work-dir>/results.jsonl` and `<work-dir>/summary.txt`. Neither holds document text:
//! only counts, error codes and MetaForge's own messages, with local paths masked. The corpus holds
//! third-party documents: keep it and the work folder outside the repository.
//!
//! ```text
//! cargo run --release --locked --example pdf_strip_corpus -- <corpus-dir> <work-dir> --qpdf <qpdf.exe> --pdftoppm <pdftoppm.exe> [--jobs N] [--baseline <results.jsonl>] [--anonymise-comments]
//! ```
//!
//! With `--anonymise-comments`, Strip is asked to anonymise comment authors, and the leftover check also
//! counts comments that still name an author other than "Author" or still carry a date.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use metaforge_lib::engines::pdf::{PdfReport, PdfStripRequest, Qpdf, inspect_pdf, save_pdf_strip};
use metaforge_lib::registry::{FileId, FileRegistry, Registration};
use metaforge_lib::safety::replace::{SaveMode, TargetOsTimestamps};
use metaforge_lib::safety::staging::StagingJournal;
use serde::{Deserialize, Serialize};

type AnyResult<T> = Result<T, Box<dyn Error>>;

const REPORT_PREFIX: &str = "STRIP_WORKER_REPORT ";
/// Asks Strip to anonymise comment authors; passed on to each worker.
const ANONYMISE_FLAG: &str = "--anonymise-comments";
/// The engine runs qpdf up to four times per file, each with its own 120 s deadline.
const WORKER_TIMEOUT: Duration = Duration::from_secs(600);
const TOOL_TIMEOUT: Duration = Duration::from_secs(120);
const RENDER_DPI: &str = "50";
/// Pages rendered for a copy saved with `qpdf --check` warnings (all of them, up to this many).
const MAX_PAGES_RENDERED: u64 = 300;
const STRIPPED_KEYS: [&str; 4] = ["/Metadata", "/PieceInfo", "/LastModified", "/Thumb"];

// ------------------------------------------------------------------------------------------------
// Worker: one PDF per process
// ------------------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Default, Debug, Clone)]
struct WorkerReport {
    /// `ok`, or the error code of the inspection.
    inspect: String,
    inspect_message: Option<String>,
    counts: Option<InspectCounts>,
    /// `ok`, or the error code of the Strip (`harness-error` when this program failed, not the engine).
    strip: String,
    strip_message: Option<String>,
    warnings: usize,
    /// Whether the outcome says some content was already damaged in the original (the engine accepted
    /// `qpdf --check` warnings on the copy because the original's check reports them too).
    damage_note: bool,
    out_bytes: Option<u64>,
    /// Files the engine left in its private folder (should always be 0).
    private_left: usize,
    inspect_ms: u64,
    strip_ms: u64,
    peak_working_set: Option<u64>,
    peak_private: Option<u64>,
}

/// What `inspect_pdf` found, without any of the document's own text.
#[derive(Serialize, Deserialize, Default, Debug, Clone)]
struct InspectCounts {
    version: String,
    pages: usize,
    encrypted: bool,
    needs_repair: bool,
    info_entries: usize,
    info_omitted: usize,
    has_document_id: bool,
    has_xmp: bool,
    object_metadata: usize,
    piece_info: usize,
    thumbnails: usize,
    annotation_authors: usize,
    form_values: usize,
    signed: bool,
    embedded_files: bool,
    javascript: bool,
    hidden_layers: bool,
    pdfa: bool,
    unused_objects: usize,
}

impl From<&PdfReport> for InspectCounts {
    fn from(report: &PdfReport) -> Self {
        Self {
            version: report.pdf_version.chars().take(8).collect(),
            pages: report.page_count,
            encrypted: report.encrypted,
            needs_repair: report.needs_repair,
            info_entries: report.info.len(),
            info_omitted: report.info_omitted,
            has_document_id: report.has_document_id,
            has_xmp: report.has_xmp,
            object_metadata: report.object_metadata_count,
            piece_info: report.piece_info_count,
            thumbnails: report.thumbnail_count,
            annotation_authors: report.annotation_author_count,
            form_values: report.form_value_count,
            signed: report.is_signed,
            embedded_files: report.has_embedded_files,
            javascript: report.has_javascript,
            hidden_layers: report.has_hidden_layers,
            pdfa: report.has_pdfa_output_intent,
            unused_objects: report.unused_object_count,
        }
    }
}

fn short(text: &str) -> String {
    text.replace(['\r', '\n'], " ").chars().take(240).collect()
}

/// `text` with the scratch folder and the user profile replaced by labels, shortened.
fn masked(text: &str, scratch: &Path) -> String {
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
    short(&text)
}

fn millis(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn run_worker(
    input: &Path,
    output: &Path,
    qpdf: &Path,
    scratch: &Path,
    anonymise: bool,
) -> WorkerReport {
    let mut report = WorkerReport {
        inspect: "not-run".to_owned(),
        strip: "not-run".to_owned(),
        ..WorkerReport::default()
    };
    if let Err(e) = strip_one(input, output, qpdf, scratch, anonymise, &mut report) {
        report.strip = "harness-error".to_owned();
        report.strip_message = Some(masked(&e.to_string(), scratch));
    }
    report.private_left = fs::read_dir(scratch.join("private")).map_or(0, Iterator::count);
    let _ = fs::remove_dir_all(scratch);
    report
}

fn strip_one(
    input: &Path,
    output: &Path,
    qpdf: &Path,
    scratch: &Path,
    anonymise: bool,
    report: &mut WorkerReport,
) -> AnyResult<()> {
    let _ = fs::remove_dir_all(scratch);
    let docs = scratch.join("docs");
    let private = scratch.join("private");
    fs::create_dir_all(&docs)?;
    fs::create_dir_all(&private)?;
    let document = docs.join("document.pdf");
    fs::copy(input, &document)?;

    let qpdf = Qpdf::new(qpdf.to_path_buf(), private);
    let journal = Arc::new(StagingJournal::open(scratch.join("journal")));
    let registry = FileRegistry::default();
    let summary = match registry.register(&document)? {
        Registration::Added(summary)
        | Registration::AlreadyPresent(summary)
        | Registration::Refreshed(summary) => summary,
    };
    let id = FileId::parse(&summary.id)?;

    let started = Instant::now();
    match inspect_pdf(&qpdf, &registry, id, false) {
        Ok(found) => {
            report.inspect = "ok".to_owned();
            report.counts = Some(InspectCounts::from(&found));
        }
        Err(error) => {
            report.inspect = error.code().to_owned();
            report.inspect_message = Some(masked(&error.to_string(), scratch));
        }
    }
    report.inspect_ms = millis(started);

    let started = Instant::now();
    let saved = save_pdf_strip(
        &qpdf,
        &journal,
        &registry,
        id,
        &PdfStripRequest {
            allow_breaking_signature: true,
            anonymise_comment_authors: anonymise,
        },
        SaveMode::Copy {
            suffix: "_clean".to_owned(),
        },
        TargetOsTimestamps::default(),
        false,
    );
    report.strip_ms = millis(started);
    match saved {
        Ok(outcome) => {
            report.strip = "ok".to_owned();
            report.warnings = outcome.warnings.len();
            report.damage_note = outcome
                .warnings
                .iter()
                .any(|w| w.contains("already damaged in the original"));
            fs::rename(&outcome.output_path, output)?;
            report.out_bytes = fs::metadata(output).ok().map(|m| m.len());
        }
        Err(failure) => {
            report.strip = failure.error.code().to_owned();
            report.strip_message = Some(masked(&failure.error.to_string(), scratch));
        }
    }
    Ok(())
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

// ------------------------------------------------------------------------------------------------
// Driver
// ------------------------------------------------------------------------------------------------

struct Tools {
    qpdf: PathBuf,
    pdftoppm: PathBuf,
    /// Strip is asked to anonymise comment authors (`--anonymise-comments`).
    anonymise: bool,
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    timed_out: bool,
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
    bytes: u64,
    worker_status: String,
    worker: Option<WorkerReport>,
    qpdf_out: Option<i32>,
    qpdf_out_note: Option<String>,
    pages_in: Option<u64>,
    pages_out: Option<u64>,
    /// Stripped keys (with counts), a trailer `/Info` or, with `--anonymise-comments`, comment authors
    /// and dates still found in the output's qpdf JSON.
    leftover_keys: Option<Vec<String>>,
    /// For an output whose `qpdf --check` exits 3: `inherited` when the original's check reports each of
    /// its warnings at least as often, `new: ...` with the ones it does not, or why it could not be compared.
    check_vs_original: Option<String>,
    raster: Vec<PageCheck>,
    seconds: f64,
}

impl FileResult {
    fn saved(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.strip == "ok")
    }
}

/// qpdf's first three message lines about `pdf`, with its path replaced by `label`.
fn qpdf_note(ran: &Ran, pdf: &Path, label: &str) -> Option<String> {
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
/// Written for this driver, apart from the engine's own comparison (`only_inherited_warnings`).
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

/// The stripped keys (with how often each appears), a trailer `/Info` and, with `--anonymise-comments`,
/// comment authors and dates ([`comment_leftovers`]) found in the output's qpdf JSON, read by qpdf rather
/// than by the engine. `None` when qpdf could not read the output.
fn leftover_keys(tools: &Tools, pdf: &Path) -> Option<Vec<String>> {
    let ran = run(
        Command::new(&tools.qpdf)
            .args([
                "--json=2",
                "--json-key=pages",
                "--json-key=qpdf",
                "--json-stream-data=none",
            ])
            .arg(pdf),
        TOOL_TIMEOUT,
    )
    .ok()?;
    if !matches!(ran.code, Some(0 | 3)) {
        return None;
    }
    let mut found = Vec::new();
    for key in STRIPPED_KEYS {
        // As a dictionary key, a name is followed by a colon; as a value it is not.
        let count = ran.stdout.matches(&format!("\"{key}\":")).count();
        if count > 0 {
            found.push(format!("{key} x{count}"));
        }
    }
    let json: serde_json::Value = serde_json::from_str(&ran.stdout).ok()?;
    if json["qpdf"][1]["trailer"]["value"].get("/Info").is_some() {
        found.push("trailer /Info".to_owned());
    }
    if tools.anonymise {
        let (authors, dates) = comment_leftovers(&json);
        if authors > 0 {
            found.push(format!("comment author x{authors}"));
        }
        if dates > 0 {
            found.push(format!("comment date x{dates}"));
        }
    }
    Some(found)
}

/// Comments in qpdf's JSON of an output (`--json-key=pages --json-key=qpdf`) that still name an author
/// other than "Author", and that still carry a date: the annotations every page lists (`/Annots`) and the
/// pop-ups they hold directly. Written here again rather than taken from the engine, so the check is
/// independent: an annotation other than a widget, screen or movie whose `/T` is a string or a reference
/// names an author; a markup annotation, a pop-up or an annotation that names an author carries a date
/// when it has `/M` or `/CreationDate`.
fn comment_leftovers(json: &serde_json::Value) -> (usize, usize) {
    const MARKUP: [&str; 18] = [
        "/Text",
        "/FreeText",
        "/Line",
        "/Square",
        "/Circle",
        "/Polygon",
        "/PolyLine",
        "/Highlight",
        "/Underline",
        "/Squiggly",
        "/StrikeOut",
        "/Caret",
        "/Stamp",
        "/Ink",
        "/FileAttachment",
        "/Sound",
        "/Redact",
        "/Projection",
    ];
    let objects = &json["qpdf"][1];
    // A value, or the object it points to.
    let resolve = |value: &serde_json::Value| -> serde_json::Value {
        match value.as_str() {
            Some(text) if text.ends_with(" R") => objects[format!("obj:{text}")]["value"].clone(),
            _ => value.clone(),
        }
    };
    let mut annotations = Vec::new();
    for page in json["pages"].as_array().into_iter().flatten() {
        let Some(page) = page["object"].as_str() else {
            continue;
        };
        let list = resolve(&objects[format!("obj:{page}")]["value"]["/Annots"]);
        for item in list.as_array().into_iter().flatten() {
            let annotation = resolve(item);
            if let Some(popup) = annotation.get("/Popup").filter(|popup| popup.is_object()) {
                annotations.push(popup.clone());
            }
            annotations.push(annotation);
        }
    }
    let mut found = (0, 0);
    for annotation in &annotations {
        let Some(subtype) = annotation["/Subtype"].as_str() else {
            continue;
        };
        let author = annotation
            .get("/T")
            .and_then(serde_json::Value::as_str)
            .filter(|text| {
                text.starts_with("u:") || text.starts_with("b:") || text.ends_with(" R")
            });
        let authored = author.is_some() && !["/Widget", "/Screen", "/Movie"].contains(&subtype);
        if authored && author != Some("u:Author") {
            found.0 += 1;
        }
        if (authored || subtype == "/Popup" || MARKUP.contains(&subtype))
            && (annotation.get("/M").is_some() || annotation.get("/CreationDate").is_some())
        {
            found.1 += 1;
        }
    }
    found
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
    let output = work.join("out").join(format!("{index:05}.pdf"));
    let scratch = work.join("scratch").join(format!("{index:05}"));
    let render_dir = work.join("render").join(format!("{index:05}"));
    let _ = fs::remove_file(&output);

    let mut result = FileResult {
        file: relative,
        bytes: fs::metadata(file).map(|m| m.len()).unwrap_or(0),
        worker_status: String::new(),
        worker: None,
        qpdf_out: None,
        qpdf_out_note: None,
        pages_in: None,
        pages_out: None,
        leftover_keys: None,
        check_vs_original: None,
        raster: Vec::new(),
        seconds: 0.0,
    };

    let worker = match std::env::current_exe() {
        Ok(exe) => run(
            Command::new(exe)
                .arg("--worker")
                .arg(file)
                .arg(&output)
                .arg(&tools.qpdf)
                .arg(&scratch)
                .args(tools.anonymise.then_some(ANONYMISE_FLAG)),
            WORKER_TIMEOUT,
        )
        .map_err(|e| e.to_string()),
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
                // A panic message names its source file, which for a dependency is under the user
                // profile (Cargo's registry).
                (None, code) => format!(
                    "crash-exit-{code:?}: {}",
                    masked(ran.stderr.trim(), &scratch)
                ),
            };
            result.worker = report;
        }
    }

    if result.saved() && output.is_file() {
        let (code, note) = qpdf_check(tools, &output);
        result.qpdf_out = code;
        result.qpdf_out_note = note;
        result.pages_in = qpdf_pages(tools, file);
        result.pages_out = qpdf_pages(tools, &output);
        result.leftover_keys = leftover_keys(tools, &output);
        let _ = fs::create_dir_all(&render_dir);
        let mut sample = BTreeSet::from([1]);
        if let Some(n) = result.pages_in.filter(|&n| n > 0) {
            if result.qpdf_out == Some(3) {
                // A copy saved with check warnings: every page, up to a limit.
                sample.extend(1..=n.min(MAX_PAGES_RENDERED));
            } else {
                sample.insert(n.min(2));
                sample.insert(n);
            }
        }
        if result.qpdf_out == Some(3) {
            result.check_vs_original = Some(compare_with_original(tools, file, &output, &scratch));
        }
        for page in sample {
            result
                .raster
                .push(compare_page(tools, file, &output, page, &render_dir));
        }
        let _ = fs::remove_dir_all(&render_dir);
    }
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

/// `file` → the spike's `save` outcome, from a `pdf_corpus_spike` results file.
fn read_baseline(path: &Path) -> AnyResult<BTreeMap<String, String>> {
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

fn megabytes(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// Adds one to `key`'s count.
fn bump(counts: &mut BTreeMap<String, usize>, key: impl Into<String>) {
    *counts.entry(key.into()).or_default() += 1;
}

fn summarise(
    results: &[FileResult],
    tools: &Tools,
    baseline: Option<&BTreeMap<String, String>>,
) -> String {
    let mut out = String::new();
    let mut line = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };
    let total = results.len();
    line(format!(
        "PDF engine Strip over {total} files (qpdf: {}; pdftoppm: {}; pages rendered at {RENDER_DPI} dpi)",
        tool_version(&tools.qpdf, "--version"),
        tool_version(&tools.pdftoppm, "-v"),
    ));
    if tools.anonymise {
        line("Comment authors anonymised (--anonymise-comments)".to_owned());
    }

    let mut workers = BTreeMap::new();
    let mut inspected = BTreeMap::new();
    let mut stripped = BTreeMap::new();
    for r in results {
        bump(&mut workers, r.worker_status.clone());
        if let Some(w) = &r.worker {
            bump(
                &mut inspected,
                match &w.inspect_message {
                    Some(message) if w.inspect != "ok" => format!("{}: {message}", w.inspect),
                    _ => w.inspect.clone(),
                },
            );
            bump(
                &mut stripped,
                match &w.strip_message {
                    Some(message) if w.strip != "ok" => format!("{}: {message}", w.strip),
                    _ => w.strip.clone(),
                },
            );
        }
    }
    line(String::new());
    line("Worker processes:".to_owned());
    for (status, n) in &workers {
        line(format!("  {n:4}  {status}"));
    }
    line("Inspection:".to_owned());
    for (outcome, n) in &inspected {
        line(format!("  {n:4}  {outcome}"));
    }
    line("Strip:".to_owned());
    for (outcome, n) in &stripped {
        line(format!("  {n:4}  {outcome}"));
    }

    // What the inspection found, over the files it read.
    let counts: Vec<&InspectCounts> = results
        .iter()
        .filter_map(|r| r.worker.as_ref()?.counts.as_ref())
        .collect();
    let files_with =
        |test: &dyn Fn(&InspectCounts) -> bool| counts.iter().filter(|c| test(c)).count();
    line(String::new());
    line(format!(
        "Inspected files ({}), how many carry:",
        counts.len()
    ));
    for (label, n) in [
        ("needs repair", files_with(&|c| c.needs_repair)),
        (
            "encrypted (owner password only)",
            files_with(&|c| c.encrypted),
        ),
        ("/Info entries", files_with(&|c| c.info_entries > 0)),
        (
            "more than 64 /Info entries",
            files_with(&|c| c.info_omitted > 0),
        ),
        ("a document /ID", files_with(&|c| c.has_document_id)),
        ("document XMP", files_with(&|c| c.has_xmp)),
        ("XMP on other parts", files_with(&|c| c.object_metadata > 0)),
        ("/PieceInfo", files_with(&|c| c.piece_info > 0)),
        ("thumbnails", files_with(&|c| c.thumbnails > 0)),
        ("comment authors", files_with(&|c| c.annotation_authors > 0)),
        ("form values", files_with(&|c| c.form_values > 0)),
        ("a signature", files_with(&|c| c.signed)),
        ("attachments", files_with(&|c| c.embedded_files)),
        ("scripts", files_with(&|c| c.javascript)),
        ("hidden layers", files_with(&|c| c.hidden_layers)),
        ("a PDF/A output intent", files_with(&|c| c.pdfa)),
        ("unused objects", files_with(&|c| c.unused_objects > 0)),
    ] {
        line(format!("  {n:4}  {label}"));
    }
    let unused: usize = counts.iter().map(|c| c.unused_objects).sum();
    line(format!("        ({unused} unused objects in all)"));

    // Independent checks of every saved output.
    let saved: Vec<&FileResult> = results.iter().filter(|r| r.saved()).collect();
    line(String::new());
    line(format!("Saved outputs ({}):", saved.len()));
    let mut check_codes = BTreeMap::new();
    for r in &saved {
        bump(
            &mut check_codes,
            format!("qpdf --check exit {:?}", r.qpdf_out),
        );
    }
    for (code, n) in &check_codes {
        line(format!("  {n:4}  {code}"));
    }
    // Copies with check warnings, compared here with `qpdf --check` on their originals.
    let warned: Vec<&&FileResult> = saved.iter().filter(|r| r.qpdf_out == Some(3)).collect();
    let inherited = warned
        .iter()
        .filter(|r| r.check_vs_original.as_deref() == Some("inherited"))
        .count();
    let not_inherited: Vec<String> = warned
        .iter()
        .filter(|r| r.check_vs_original.as_deref() != Some("inherited"))
        .map(|r| format!("{}: {:?}", r.file, r.check_vs_original))
        .collect();
    line(format!(
        "  {inherited:4}  of the copies with check warnings: qpdf --check on the original reports each of them at least as often (compared here, file names and numbers set aside)"
    ));
    line(format!(
        "  {:4}  of the copies with check warnings: a warning the original's check does not report as often, or not compared",
        not_inherited.len()
    ));
    let noted = |note: bool, clean: bool| {
        saved
            .iter()
            .filter(|r| {
                r.worker.as_ref().is_some_and(|w| w.damage_note == note)
                    && (r.qpdf_out == Some(0)) == clean
            })
            .count()
    };
    line(format!(
        "  {:4}  outcomes that say content was already damaged ({} of them with a clean check); {} copies with check warnings and no such note",
        noted(true, false) + noted(true, true),
        noted(true, true),
        noted(false, false)
    ));
    let page_mismatch: Vec<&str> = saved
        .iter()
        .filter(|r| r.pages_in.is_none() || r.pages_in != r.pages_out)
        .map(|r| r.file.as_str())
        .collect();
    line(format!(
        "  {:4}  page count differs from the input, or could not be read",
        page_mismatch.len()
    ));
    let leftovers: Vec<String> = saved
        .iter()
        .filter(|r| r.leftover_keys.as_ref().is_none_or(|keys| !keys.is_empty()))
        .map(|r| format!("{} ({:?})", r.file, r.leftover_keys))
        .collect();
    line(format!(
        "  {:4}  output still has a stripped key, a trailer /Info or (with --anonymise-comments) a comment author or date, or qpdf could not read it",
        leftovers.len()
    ));
    let mut pages = BTreeMap::new();
    let mut differing = Vec::new();
    for r in &saved {
        for check in &r.raster {
            bump(&mut pages, check.status.clone());
            if check.status != "identical" {
                differing.push(format!(
                    "{} page {}: {} ({:?} of {:?} pixels)",
                    r.file, check.page, check.status, check.differing_pixels, check.pixels
                ));
            }
        }
    }
    let sampled: usize = pages.values().sum();
    line(format!(
        "  Rendered pages compared: {sampled} (pages 1, 2 and last; every page, up to {MAX_PAGES_RENDERED}, of the copies with check warnings)"
    ));
    for (status, n) in &pages {
        line(format!("  {n:4}  {status}"));
    }
    let private_left = results
        .iter()
        .filter(|r| r.worker.as_ref().is_some_and(|w| w.private_left > 0))
        .count();
    line(format!(
        "  {private_left:4}  files left something in the engine's private folder"
    ));

    // Time and memory of the engine itself.
    line(String::new());
    let peak = results
        .iter()
        .filter_map(|r| Some((r.worker.as_ref()?.peak_working_set?, r)))
        .max_by_key(|(peak, _)| *peak);
    if let Some((peak, r)) = peak {
        line(format!(
            "Engine peak working set: {:.1} MB (for a {:.1} MB file)",
            megabytes(peak),
            megabytes(r.bytes)
        ));
    }
    let slowest = results
        .iter()
        .filter_map(|r| {
            let w = r.worker.as_ref()?;
            Some((w.inspect_ms + w.strip_ms, r))
        })
        .max_by_key(|(ms, _)| *ms);
    if let Some((ms, r)) = slowest {
        line(format!(
            "Slowest file: {:.1} s to inspect and strip (a {:.1} MB file)",
            ms as f64 / 1000.0,
            megabytes(r.bytes)
        ));
    }
    let seconds: f64 = results.iter().map(|r| r.seconds).sum();
    line(format!(
        "Total time over all files (incl. checks): {seconds:.0} s"
    ));

    if let Some(baseline) = baseline {
        line(String::new());
        let mut refused = BTreeMap::new();
        let mut examples: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        let mut both = 0;
        let mut only_engine = Vec::new();
        for r in results {
            let plain = baseline.get(&r.file).map(String::as_str);
            match (plain == Some("ok"), r.saved()) {
                (true, true) => both += 1,
                (true, false) => {
                    let reason = r.worker.as_ref().map_or_else(
                        || r.worker_status.clone(),
                        |w| match &w.strip_message {
                            Some(message) => format!("{}: {message}", w.strip),
                            None => w.strip.clone(),
                        },
                    );
                    bump(&mut refused, reason.clone());
                    examples.entry(reason).or_default().push(&r.file);
                }
                (false, true) => only_engine.push(r.file.as_str()),
                (false, false) => {}
            }
        }
        line(format!(
            "Against the plain qpdf run: {both} saved by both; {} saved by plain qpdf but refused by the engine; {} saved only by the engine",
            refused.values().sum::<usize>(),
            only_engine.len()
        ));
        for (reason, n) in &refused {
            line(format!("  {n:4}  {reason}"));
            let files = &examples[reason];
            let listed: Vec<&str> = files.iter().take(12).copied().collect();
            line(format!(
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
            line(format!("  saved only by the engine: {file}"));
        }
    }

    for (title, list) in [
        (
            "Page count differs",
            page_mismatch.iter().map(|f| (*f).to_owned()).collect(),
        ),
        (
            "Leftovers (stripped keys, trailer /Info, comment authors or dates)",
            leftovers,
        ),
        (
            "Copies whose check warnings the original's check does not account for",
            not_inherited,
        ),
        ("Pages that are not identical", differing),
    ] {
        let list: Vec<String> = list;
        if !list.is_empty() {
            line(String::new());
            line(format!("{title}:"));
            for item in list {
                line(format!("  {item}"));
            }
        }
    }
    out
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn main() -> AnyResult<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--worker") {
        let input = PathBuf::from(args.get(2).ok_or("missing input")?);
        let output = PathBuf::from(args.get(3).ok_or("missing output")?);
        let qpdf = PathBuf::from(args.get(4).ok_or("missing qpdf")?);
        let scratch = PathBuf::from(args.get(5).ok_or("missing scratch folder")?);
        let anonymise = args.get(6).map(String::as_str) == Some(ANONYMISE_FLAG);
        let mut report = run_worker(&input, &output, &qpdf, &scratch, anonymise);
        (report.peak_working_set, report.peak_private) = peak_memory();
        println!("{REPORT_PREFIX}{}", serde_json::to_string(&report)?);
        return Ok(());
    }

    let usage = "usage: pdf_strip_corpus <corpus-dir> <work-dir> --qpdf <exe> --pdftoppm <exe> [--jobs N] [--baseline <results.jsonl>] [--anonymise-comments]";
    let corpus = PathBuf::from(args.get(1).ok_or(usage)?);
    let work = PathBuf::from(args.get(2).ok_or(usage)?);
    // The worker processes run in other folders, so tool paths are made absolute here.
    let tools = Arc::new(Tools {
        qpdf: std::path::absolute(arg_value(&args, "--qpdf").ok_or(usage)?)?,
        pdftoppm: std::path::absolute(arg_value(&args, "--pdftoppm").ok_or(usage)?)?,
        anonymise: args.iter().any(|a| a == ANONYMISE_FLAG),
    });
    let jobs: usize = arg_value(&args, "--jobs")
        .and_then(|j| j.parse().ok())
        .unwrap_or(6)
        .max(1);
    let baseline = match arg_value(&args, "--baseline") {
        Some(path) => Some(read_baseline(Path::new(&path))?),
        None => None,
    };

    let mut files = Vec::new();
    collect_pdfs(&corpus, &mut files)?;
    files.sort();
    for dir in ["out", "scratch", "render"] {
        fs::create_dir_all(work.join(dir))?;
    }
    let work = std::path::absolute(&work)?;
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
    let summary = summarise(&results, &tools, baseline.as_ref());
    fs::write(work.join("summary.txt"), &summary)?;
    print!("{summary}");
    Ok(())
}
