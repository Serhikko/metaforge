//! M4 regression run: the PDF engine's Strip (`engines::pdf`) over a folder of PDFs, normally the spike
//! corpus (`scripts/labs/pdf-corpus-manifest.tsv`).
//!
//! For each PDF a worker process (this program with `--worker`) copies the file into its own scratch
//! folder under a fixed name, inspects it with `inspect_pdf` and strips it with `save_pdf_strip` as the app
//! does (copy mode; a signed file is confirmed, so signed files are exercised too; the engine reads every
//! copy with the ExifTool given by `--exiftool` before it saves it), and reports what happened: the
//! inspection's counts, and the saved output with the notes that say where a removed value is still found,
//! or the error code and message. The worker's peak memory is the engine's own (qpdf's JSON is parsed in
//! MetaForge's process; qpdf and ExifTool run separately).
//!
//! The driver then checks each output without the engine's help: `qpdf --check` (when it reports
//! warnings, also on the original, and every warning of the copy must be reported for the original at
//! least as often), the page count, the output's qpdf JSON searched for any `/Metadata`, `/PieceInfo`,
//! `/LastModified` or `/Thumb` key, any entry of pdfTeX's (`/PTEX.…`), any `/CreatorInfo`, a structure
//! element's `/Info` and a trailer `/Info`, and pages 1, 2 and last of input and output
//! (every page of a copy with check warnings) rendered with `pdftoppm` and compared pixel by pixel.
//! With `--baseline <results.jsonl>` (from a `pdf_corpus_spike` run with qpdf as the writer), the
//! summary also lists the files plain qpdf saved but the engine refused, by reason.
//!
//! Results go to `<work-dir>/results.jsonl` and `<work-dir>/summary.txt`. Neither holds document text:
//! only counts, error codes, MetaForge's own messages, qpdf's own messages about a file (its path
//! replaced by a label), where in the source a crashed worker panicked, if it did (never its panic
//! message), and each file's name relative to the corpus folder, with local paths masked. The corpus holds
//! third-party documents: keep it and the work folder outside the repository.
//!
//! ```text
//! cargo run --release --locked --example pdf_strip_corpus -- <corpus-dir> <work-dir> --qpdf <qpdf.exe> --pdftoppm <pdftoppm.exe> --exiftool <exiftool.exe> [--jobs N] [--baseline <results.jsonl>] [--anonymise-comments]
//! ```
//!
//! With `--anonymise-comments`, Strip is asked to anonymise comment authors, and the leftover check also
//! counts comments that still name an author other than "Author" or still carry a date.

mod corpus;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use corpus::{
    AnyResult, CopyChecks, Outcome, RENDER_DPI, SavedCopy, Summary, TOOL_TIMEOUT, Timing, bump,
    masked, millis, run,
};
use metaforge_lib::engines::pdf::{PdfReport, PdfStripRequest, inspect_pdf, save_pdf_strip};
use metaforge_lib::registry::{FileId, FileRegistry, Registration};
use metaforge_lib::safety::replace::{SaveMode, TargetOsTimestamps};
use metaforge_lib::safety::staging::StagingJournal;
use serde::{Deserialize, Serialize};

const REPORT_PREFIX: &str = "STRIP_WORKER_REPORT ";
/// Asks Strip to anonymise comment authors; passed on to each worker.
const ANONYMISE_FLAG: &str = "--anonymise-comments";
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
    /// The notes that say where a value Strip removed is still found in the copy ([`corpus::is_found_note`]).
    found: Vec<String>,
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
    producer_info: usize,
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
            producer_info: report.producer_info_count,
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

fn run_worker(
    input: &Path,
    output: &Path,
    qpdf: &Path,
    exiftool: &Path,
    scratch: &Path,
    anonymise: bool,
) -> WorkerReport {
    let mut report = WorkerReport {
        inspect: "not-run".to_owned(),
        strip: "not-run".to_owned(),
        ..WorkerReport::default()
    };
    if let Err(e) = strip_one(
        input,
        output,
        qpdf,
        exiftool,
        scratch,
        anonymise,
        &mut report,
    ) {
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
    exiftool: &Path,
    scratch: &Path,
    anonymise: bool,
    report: &mut WorkerReport,
) -> AnyResult<()> {
    let _ = fs::remove_dir_all(scratch);
    let docs = scratch.join("docs");
    fs::create_dir_all(&docs)?;
    fs::create_dir_all(scratch.join("private"))?;
    let document = docs.join("document.pdf");
    fs::copy(input, &document)?;

    let qpdf = corpus::engine(qpdf, exiftool, scratch)?;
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
            ..PdfStripRequest::default()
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
            report.found = outcome
                .warnings
                .iter()
                .filter(|note| corpus::is_found_note(note))
                .cloned()
                .collect();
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

// ------------------------------------------------------------------------------------------------
// Driver
// ------------------------------------------------------------------------------------------------

struct Tools {
    checkers: corpus::Tools,
    /// Strip is asked to anonymise comment authors (`--anonymise-comments`).
    anonymise: bool,
}

#[derive(Serialize, Clone)]
struct FileResult {
    file: String,
    bytes: u64,
    worker_status: String,
    worker: Option<WorkerReport>,
    #[serde(flatten)]
    checks: CopyChecks,
    /// Stripped keys and producers' entries (with counts), a trailer `/Info` or, with
    /// `--anonymise-comments`, comment authors and dates still found in the output's qpdf JSON.
    leftover_keys: Option<Vec<String>>,
    seconds: f64,
}

impl FileResult {
    fn saved(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.strip == "ok")
    }
}

/// The stripped keys and producers' entries ([`producer_leftovers`]) (with how often each appears), a
/// trailer `/Info` and, with `--anonymise-comments`, comment authors and dates ([`comment_leftovers`])
/// found in the output's qpdf JSON, read by qpdf rather than by the engine. `None` when qpdf could not
/// read the output.
fn leftover_keys(tools: &Tools, pdf: &Path) -> Option<Vec<String>> {
    let ran = run(
        Command::new(&tools.checkers.qpdf)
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
    for (entry, count) in producer_leftovers(&json) {
        found.push(format!("{entry} x{count}"));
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

/// The producers' entries Strip removes besides the stripped keys, in qpdf's JSON of an output, each with
/// how often it appears: pdfTeX's (`/PTEX.…`), `/CreatorInfo` and a structure element's `/Info`. Written
/// here again rather than taken from the engine: a structure element is typed `/StructElem`, or has a
/// name as `/S` and a reference as `/P`.
fn producer_leftovers(json: &serde_json::Value) -> BTreeMap<&'static str, usize> {
    fn walk(value: &serde_json::Value, found: &mut BTreeMap<&'static str, usize>) {
        match value {
            serde_json::Value::Object(dict) => {
                let text = |key: &str| dict.get(key).and_then(serde_json::Value::as_str);
                let structure = text("/Type") == Some("/StructElem")
                    || (text("/S").is_some_and(|kind| kind.starts_with('/'))
                        && text("/P").is_some_and(|parent| parent.ends_with(" R")));
                for (key, item) in dict {
                    if key.starts_with("/PTEX.") {
                        *found.entry("/PTEX.").or_default() += 1;
                    } else if key == "/CreatorInfo" {
                        *found.entry("/CreatorInfo").or_default() += 1;
                    } else if key == "/Info" && structure {
                        *found.entry("structure element /Info").or_default() += 1;
                    }
                    walk(item, found);
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|item| walk(item, found)),
            _ => {}
        }
    }
    let mut found = BTreeMap::new();
    for object in json["qpdf"][1]
        .as_object()
        .into_iter()
        .flat_map(|o| o.values())
    {
        walk(&object["value"], &mut found);
        walk(&object["stream"]["dict"], &mut found);
    }
    found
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

fn check_file(
    index: usize,
    file: &Path,
    corpus_dir: &Path,
    work: &Path,
    tools: &Tools,
) -> FileResult {
    let started = Instant::now();
    let relative = file
        .strip_prefix(corpus_dir)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/");
    let output = work.join("out").join(format!("{index:05}.pdf"));
    let scratch = work.join("scratch").join(format!("{index:05}"));
    let render_dir = work.join("render").join(format!("{index:05}"));
    let _ = fs::remove_file(&output);

    let mut args = vec![
        OsStr::new("--worker"),
        file.as_os_str(),
        output.as_os_str(),
        tools.checkers.qpdf.as_os_str(),
        tools.checkers.exiftool.as_os_str(),
        scratch.as_os_str(),
    ];
    if tools.anonymise {
        args.push(OsStr::new(ANONYMISE_FLAG));
    }
    let (worker_status, worker) =
        corpus::run_worker_process::<WorkerReport>(&args, REPORT_PREFIX, &scratch);
    let mut result = FileResult {
        file: relative,
        bytes: fs::metadata(file).map(|m| m.len()).unwrap_or(0),
        worker_status,
        worker,
        checks: CopyChecks::default(),
        leftover_keys: None,
        seconds: 0.0,
    };
    if result.saved() && output.is_file() {
        result.checks = corpus::check_copy(&tools.checkers, file, &output, &scratch, &render_dir);
        result.leftover_keys = leftover_keys(tools, &output);
    }
    result.seconds = started.elapsed().as_secs_f64();
    result
}

fn summarise(
    results: &[FileResult],
    tools: &Tools,
    baseline: Option<&BTreeMap<String, String>>,
) -> String {
    let mut s = Summary::default();
    let total = results.len();
    s.line(format!(
        "PDF engine Strip over {total} files ({}; pages rendered at {RENDER_DPI} dpi)",
        tools.checkers.versions()
    ));
    if tools.anonymise {
        s.line("Comment authors anonymised (--anonymise-comments)");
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
    s.blank();
    s.line("Worker processes:");
    s.counts(&workers);
    s.line("Inspection:");
    s.counts(&inspected);
    s.line("Strip:");
    s.counts(&stripped);

    // What the inspection found, over the files it read.
    let counts: Vec<&InspectCounts> = results
        .iter()
        .filter_map(|r| r.worker.as_ref()?.counts.as_ref())
        .collect();
    let files_with =
        |test: &dyn Fn(&InspectCounts) -> bool| counts.iter().filter(|c| test(c)).count();
    s.blank();
    s.line(format!(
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
        (
            "producer details (pdfTeX, structure /Info, layer creators)",
            files_with(&|c| c.producer_info > 0),
        ),
        ("comment authors", files_with(&|c| c.annotation_authors > 0)),
        ("form values", files_with(&|c| c.form_values > 0)),
        ("a signature", files_with(&|c| c.signed)),
        ("attachments", files_with(&|c| c.embedded_files)),
        ("scripts", files_with(&|c| c.javascript)),
        ("hidden layers", files_with(&|c| c.hidden_layers)),
        ("a PDF/A output intent", files_with(&|c| c.pdfa)),
        ("unused objects", files_with(&|c| c.unused_objects > 0)),
    ] {
        s.line(format!("  {n:4}  {label}"));
    }
    let unused: usize = counts.iter().map(|c| c.unused_objects).sum();
    s.line(format!("        ({unused} unused objects in all)"));

    // Independent checks of every saved output.
    let saved: Vec<&FileResult> = results.iter().filter(|r| r.saved()).collect();
    let copies: Vec<SavedCopy> = saved
        .iter()
        .map(|r| SavedCopy {
            file: &r.file,
            checks: &r.checks,
            damage_note: r.worker.as_ref().is_some_and(|w| w.damage_note),
        })
        .collect();
    s.blank();
    s.line(format!("Saved outputs ({}):", saved.len()));
    let (not_inherited, page_mismatch) = corpus::check_lines(&mut s, &copies);
    let leftovers: Vec<String> = saved
        .iter()
        .filter(|r| r.leftover_keys.as_ref().is_none_or(|keys| !keys.is_empty()))
        .map(|r| format!("{} ({:?})", r.file, r.leftover_keys))
        .collect();
    s.line(format!(
        "  {:4}  output still has a stripped key, a trailer /Info or (with --anonymise-comments) a comment author or date, or qpdf could not read it",
        leftovers.len()
    ));
    let differing = corpus::raster_lines(&mut s, &copies);
    let found: Vec<&[String]> = saved
        .iter()
        .filter_map(|r| Some(r.worker.as_ref()?.found.as_slice()))
        .filter(|found| !found.is_empty())
        .collect();
    s.line(format!(
        "  {:4}  copies saved with a note that a value Strip removed is still found elsewhere in them",
        found.len()
    ));
    let private_left = results
        .iter()
        .filter(|r| r.worker.as_ref().is_some_and(|w| w.private_left > 0))
        .count();
    s.line(format!(
        "  {private_left:4}  files left something in the engine's private folder"
    ));

    // Where removed values are still found: MetaForge's notes, by kind.
    let mut kinds = BTreeMap::new();
    for note in found.iter().copied().flatten() {
        bump(&mut kinds, corpus::note_kind(note));
    }
    if !kinds.is_empty() {
        s.blank();
        s.line("Notes that a removed value is still found elsewhere (numbers as N):");
        s.counts(&kinds);
    }

    // Time and memory of the engine itself.
    s.blank();
    let timings: Vec<Timing> = results
        .iter()
        .map(|r| Timing {
            bytes: r.bytes,
            peak: r.worker.as_ref().and_then(|w| w.peak_working_set),
            millis: r.worker.as_ref().map(|w| w.inspect_ms + w.strip_ms),
            seconds: r.seconds,
        })
        .collect();
    corpus::time_lines(&mut s, &timings, "to inspect and strip");

    if let Some(baseline) = baseline {
        let outcomes: Vec<Outcome> = results
            .iter()
            .map(|r| Outcome {
                file: &r.file,
                refused: (!r.saved()).then(|| {
                    r.worker.as_ref().map_or_else(
                        || r.worker_status.clone(),
                        |w| match &w.strip_message {
                            Some(message) => format!("{}: {message}", w.strip),
                            None => w.strip.clone(),
                        },
                    )
                }),
            })
            .collect();
        corpus::baseline_lines(&mut s, baseline, &outcomes);
    }

    s.lists(vec![
        ("Page count differs", page_mismatch),
        (
            "Leftovers (stripped keys, producer entries, trailer /Info, comment authors or dates)",
            leftovers,
        ),
        (
            "Copies whose check warnings the original's check does not account for",
            not_inherited,
        ),
        ("Pages that are not identical", differing),
    ]);
    s.into_text()
}

fn main() -> AnyResult<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--worker") {
        let input = PathBuf::from(args.get(2).ok_or("missing input")?);
        let output = PathBuf::from(args.get(3).ok_or("missing output")?);
        let qpdf = PathBuf::from(args.get(4).ok_or("missing qpdf")?);
        let exiftool = PathBuf::from(args.get(5).ok_or("missing ExifTool")?);
        let scratch = PathBuf::from(args.get(6).ok_or("missing scratch folder")?);
        let anonymise = args.get(7).map(String::as_str) == Some(ANONYMISE_FLAG);
        let mut report = run_worker(&input, &output, &qpdf, &exiftool, &scratch, anonymise);
        (report.peak_working_set, report.peak_private) = corpus::peak_memory();
        println!("{REPORT_PREFIX}{}", serde_json::to_string(&report)?);
        return Ok(());
    }

    let usage = "usage: pdf_strip_corpus <corpus-dir> <work-dir> --qpdf <exe> --pdftoppm <exe> --exiftool <exe> [--jobs N] [--baseline <results.jsonl>] [--anonymise-comments]";
    let corpus_dir = PathBuf::from(args.get(1).ok_or(usage)?);
    let work = PathBuf::from(args.get(2).ok_or(usage)?);
    let tools = Arc::new(Tools {
        checkers: corpus::Tools::from_args(&args, usage)?,
        anonymise: args.iter().any(|a| a == ANONYMISE_FLAG),
    });
    let jobs: usize = corpus::arg_value(&args, "--jobs")
        .and_then(|j| j.parse().ok())
        .unwrap_or(6)
        .max(1);
    let baseline = match corpus::arg_value(&args, "--baseline") {
        Some(path) => Some(corpus::read_baseline(Path::new(&path))?),
        None => None,
    };

    let mut files = Vec::new();
    corpus::collect_pdfs(&corpus_dir, &mut files)?;
    files.sort();
    for dir in ["out", "scratch", "render"] {
        fs::create_dir_all(work.join(dir))?;
    }
    let work = std::path::absolute(&work)?;
    eprintln!("{} PDF files, {jobs} at a time", files.len());

    let mut results = {
        let tools = Arc::clone(&tools);
        let work = work.clone();
        corpus::run_all(files, jobs, move |index, file| {
            check_file(index, file, &corpus_dir, &work, &tools)
        })?
    };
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
