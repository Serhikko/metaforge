//! M4 regression run for PDF Edit: the engine's Edit (`engines::pdf::save_pdf_edit`) over a folder of
//! PDFs, normally the spike corpus (`scripts/labs/pdf-corpus-manifest.tsv`).
//!
//! For each PDF a worker process (this program with `--worker`) copies the file into its own scratch
//! folder under a fixed name and edits it as the app does (copy mode; a signed file is confirmed, so
//! signed files are exercised too), always with the same request ([`request`]): a title in accented Latin
//! letters ([`NEW_TITLE`]) and a subject of two Chinese characters ([`NEW_SUBJECT`]), text that needs
//! more than ASCII, the author cleared, every other field kept. The worker reports the outcome's error code and message, or the saved copy with the notes
//! MetaForge gave (its own sentences), and whether the copy of the original it edited is unchanged.
//!
//! The driver then checks each saved copy without the engine's help, through qpdf and pdftoppm:
//! - as the Strip run does: `qpdf --check` (compared with the original's check when it reports
//!   warnings), the page count, and pages 1, 2 and last rendered identical to the original's (every page
//!   of a copy with check warnings);
//! - `/Info`: the new title and subject, no author, and every other entry of the original's `/Info`
//!   unchanged (values compared with references followed, as qpdf renumbers objects), none added;
//! - the catalog's XMP packet: there exactly when the original has one, with the new title and subject,
//!   no author, the original's PDF/A identification (unless the outcome says the old packet could not be
//!   read) and no PDF/UA identification, with the notes that say so;
//! - `/ID`: two strings, the first the original's exactly when the outcome says it was kept, the second
//!   new;
//! - the original's author, searched for in the copy: in other kept `/Info` entries, in the new packet,
//!   in XMP streams Edit does not change and in uncompressed XMP packets anywhere in the copy's bytes
//!   (counted, never written).
//!
//! With `--baseline <results.jsonl>` (from a `pdf_corpus_spike` run with qpdf as the writer), the summary
//! also lists the files plain qpdf saved but Edit refused, by reason.
//!
//! Results go to `<work-dir>/results.jsonl` and `<work-dir>/summary.txt`. Neither holds document text:
//! only counts, error codes, the names of the standard `/Info` entries, PDF/A part and conformance, and
//! MetaForge's own messages, with local paths masked. The corpus holds third-party documents: keep it and
//! the work folder outside the repository.
//!
//! ```text
//! cargo run --release --locked --example pdf_edit_corpus -- <corpus-dir> <work-dir> --qpdf <qpdf.exe> --pdftoppm <pdftoppm.exe> [--jobs N] [--baseline <results.jsonl>]
//! ```

mod corpus;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use corpus::{
    AnyResult, CopyChecks, Outcome, RENDER_DPI, SavedCopy, Summary, TOOL_TIMEOUT, Timing, bump,
    mask_paths, masked, millis, run,
};
use metaforge_lib::engines::FieldEdit;
use metaforge_lib::engines::pdf::{PdfEditRequest, Qpdf, save_pdf_edit};
use metaforge_lib::registry::{FileId, FileRegistry, Registration};
use metaforge_lib::safety::replace::{SaveMode, TargetOsTimestamps};
use metaforge_lib::safety::staging::StagingJournal;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const REPORT_PREFIX: &str = "EDIT_WORKER_REPORT ";
/// The new title: accented Latin, which Edit writes as UTF-16.
const NEW_TITLE: &str = "Caf\u{e9} Zo\u{eb}";
/// The new subject: two Chinese characters ("report").
const NEW_SUBJECT: &str = "\u{62a5}\u{544a}";
/// XMP streams other than the catalog's that are read per copy, at most.
const MAX_XMP_STREAMS: usize = 150;
/// How deep references in `/Info` values are followed when values are compared.
const RESOLVE_DEPTH: usize = 8;
/// How many JSON values one comparison follows at most.
const RESOLVE_BUDGET: usize = 10_000;
/// The `/Info` entries PDF defines. Any other key is recorded as "another entry", since a key can be
/// document text too.
const STANDARD_KEYS: [&str; 9] = [
    "/Title",
    "/Author",
    "/Subject",
    "/Keywords",
    "/Creator",
    "/Producer",
    "/CreationDate",
    "/ModDate",
    "/Trapped",
];
/// Names of the original's author shorter than this are not searched for (they match too much).
const MIN_AUTHOR_CHARS: usize = 3;

// Parts of the outcome's notes, matched to know what the copy should hold.
const NOTE_DAMAGE: &str = "already damaged in the original";
const NOTE_ID_KEPT: &str = "keeps the original's permanent file identifier";
const NOTE_ID_NEW: &str = "could not keep this PDF's permanent file identifier";
const NOTE_XMP_UNREADABLE: &str = "could not read this PDF's XMP metadata";
const NOTE_PDFA: &str = "claims to be an archival PDF (PDF/A)";
const NOTE_PDFUA: &str = "marked as accessible (PDF/UA)";
const NOTE_OTHER_METADATA: &str = "also has metadata that Edit does not change";

// ------------------------------------------------------------------------------------------------
// Worker: one PDF per process
// ------------------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Default, Debug, Clone)]
struct WorkerReport {
    /// `ok`, or the error code of the Edit (`harness-error` when this program failed, not the engine).
    edit: String,
    edit_message: Option<String>,
    /// The notes MetaForge gave with the saved copy: its own sentences, with local paths masked.
    notes: Vec<String>,
    /// The copy of the original that was edited is byte for byte as it was (copy mode must not change it).
    source_unchanged: Option<bool>,
    out_bytes: Option<u64>,
    /// Files the engine left in its private folder (should always be 0).
    private_left: usize,
    edit_ms: u64,
    peak_working_set: Option<u64>,
    peak_private: Option<u64>,
}

/// The request every file is edited with.
fn request() -> PdfEditRequest {
    PdfEditRequest {
        title: FieldEdit::Set {
            value: NEW_TITLE.to_owned(),
        },
        author: FieldEdit::Clear,
        subject: FieldEdit::Set {
            value: NEW_SUBJECT.to_owned(),
        },
        allow_breaking_signature: true,
        ..PdfEditRequest::default()
    }
}

fn run_worker(input: &Path, output: &Path, qpdf: &Path, scratch: &Path) -> WorkerReport {
    let mut report = WorkerReport {
        edit: "not-run".to_owned(),
        ..WorkerReport::default()
    };
    if let Err(e) = edit_one(input, output, qpdf, scratch, &mut report) {
        report.edit = "harness-error".to_owned();
        report.edit_message = Some(masked(&e.to_string(), scratch));
    }
    report.private_left = fs::read_dir(scratch.join("private")).map_or(0, Iterator::count);
    let _ = fs::remove_dir_all(scratch);
    report
}

fn edit_one(
    input: &Path,
    output: &Path,
    qpdf: &Path,
    scratch: &Path,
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
    let saved = save_pdf_edit(
        &qpdf,
        &journal,
        &registry,
        id,
        &request(),
        SaveMode::Copy {
            suffix: "_edited".to_owned(),
        },
        TargetOsTimestamps::default(),
        false,
    );
    report.edit_ms = millis(started);
    report.source_unchanged = Some(same_bytes(&document, input)?);
    match saved {
        Ok(outcome) => {
            report.edit = "ok".to_owned();
            report.notes = outcome
                .warnings
                .iter()
                .map(|note| mask_paths(note, scratch))
                .collect();
            fs::rename(&outcome.output_path, output)?;
            report.out_bytes = fs::metadata(output).ok().map(|m| m.len());
        }
        Err(failure) => {
            report.edit = failure.error.code().to_owned();
            report.edit_message = Some(masked(&failure.error.to_string(), scratch));
        }
    }
    Ok(())
}

/// Whether two files hold the same bytes, read a piece at a time: two whole files in memory would count
/// towards the peak memory the worker reports for the engine.
fn same_bytes(a: &Path, b: &Path) -> std::io::Result<bool> {
    fn fill(file: &mut fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
        let mut filled = 0;
        while filled < buffer.len() {
            match file.read(&mut buffer[filled..])? {
                0 => break,
                n => filled += n,
            }
        }
        Ok(filled)
    }
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut x, mut y) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    loop {
        let (n, m) = (fill(&mut a, &mut x)?, fill(&mut b, &mut y)?);
        if x[..n] != y[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Reading the original and the copy through qpdf's JSON
// ------------------------------------------------------------------------------------------------

/// qpdf's JSON of `pdf` (`--json=2 --json-key=qpdf`, then `extra`): its objects (`qpdf[1]`), read by qpdf
/// rather than by the engine.
fn objects(
    tools: &corpus::Tools,
    pdf: &Path,
    extra: &[String],
) -> Result<Map<String, Value>, String> {
    let ran = run(
        Command::new(&tools.qpdf)
            .args(["--json=2", "--json-key=qpdf"])
            .args(extra)
            .arg(pdf),
        TOOL_TIMEOUT,
    )
    .map_err(|e| e.to_string())?;
    if ran.timed_out {
        return Err("qpdf --json timed out".to_owned());
    }
    if !matches!(ran.code, Some(0 | 3)) {
        return Err(format!(
            "qpdf --json exit {:?}: {}",
            ran.code,
            corpus::qpdf_note(&ran, pdf, "<file>").unwrap_or_default()
        ));
    }
    let mut json: Value =
        serde_json::from_str(&ran.stdout).map_err(|e| format!("qpdf's JSON: {e}"))?;
    match json
        .get_mut("qpdf")
        .and_then(|q| q.get_mut(1))
        .map(Value::take)
    {
        Some(Value::Object(objects)) => Ok(objects),
        _ => Err("qpdf's JSON has no objects".to_owned()),
    }
}

fn is_reference(text: &str) -> bool {
    let mut parts = text.split(' ');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(number), Some(generation), Some("R"), None)
            if number.parse::<u64>().is_ok() && generation.parse::<u64>().is_ok()
    )
}

/// What `reference` points to: the object's value, `"stream"` for a stream, null when the file has no
/// such object.
fn target(objects: &Map<String, Value>, reference: &str) -> Value {
    match objects.get(&format!("obj:{reference}")) {
        Some(object) => match object.get("value") {
            Some(value) => value.clone(),
            None if object.get("stream").is_some() => Value::String("stream".to_owned()),
            None => Value::Null,
        },
        None => Value::Null,
    }
}

/// `value` with every reference replaced by what it points to, down to `depth` levels and over at most
/// `budget` values, so that values compare equal however qpdf numbered their objects.
fn resolved(
    objects: &Map<String, Value>,
    value: &Value,
    depth: usize,
    budget: &mut usize,
) -> Value {
    if *budget == 0 {
        return Value::String("too large to compare".to_owned());
    }
    *budget -= 1;
    match value {
        Value::String(text) if is_reference(text) => {
            if depth == 0 {
                Value::String("too deep to compare".to_owned())
            } else {
                resolved(objects, &target(objects, text), depth - 1, budget)
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| resolved(objects, item, depth, budget))
                .collect(),
        ),
        // An entry whose value is null is the same as no entry (qpdf writes none).
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), resolved(objects, item, depth, budget)))
                .filter(|(_, item)| !item.is_null())
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `value` resolved for a comparison, with a fresh budget.
fn comparable(objects: &Map<String, Value>, value: &Value) -> Value {
    resolved(objects, value, RESOLVE_DEPTH, &mut RESOLVE_BUDGET.clone())
}

fn trailer(objects: &Map<String, Value>) -> Option<&Map<String, Value>> {
    objects.get("trailer")?.get("value")?.as_object()
}

/// The trailer's `/Info`, a reference followed; `None` when there is none, or it points to nothing.
fn info(objects: &Map<String, Value>) -> Option<Value> {
    let value = trailer(objects)?.get("/Info")?;
    let value = match value.as_str() {
        Some(text) if is_reference(text) => target(objects, text),
        _ => value.clone(),
    };
    (!value.is_null()).then_some(value)
}

/// The catalog's `/Metadata`, when it points to a stream.
fn catalog_xmp(objects: &Map<String, Value>) -> Option<String> {
    let root = trailer(objects)?.get("/Root")?.as_str()?;
    let catalog = objects.get(&format!("obj:{root}"))?.get("value")?;
    let reference = catalog
        .get("/Metadata")?
        .as_str()
        .filter(|text| is_reference(text))?;
    objects
        .get(&format!("obj:{reference}"))?
        .get("stream")
        .is_some()
        .then(|| reference.to_owned())
}

/// The XMP streams other than the catalog's (dictionary `/Type /Metadata` or `/Subtype /XML`).
fn other_xmp(objects: &Map<String, Value>, catalog: Option<&str>) -> Vec<String> {
    objects
        .iter()
        .filter_map(|(key, object)| {
            let reference = key.strip_prefix("obj:")?;
            let dict = object.get("stream")?.get("dict")?;
            let xmp = dict.get("/Type").and_then(Value::as_str) == Some("/Metadata")
                || dict.get("/Subtype").and_then(Value::as_str) == Some("/XML");
            (xmp && Some(reference) != catalog).then(|| reference.to_owned())
        })
        .collect()
}

/// The data of the streams `references` point to, decoded by qpdf (`--json-stream-data=inline`); `None`
/// for a stream qpdf could not decode (its dictionary in qpdf's JSON then still names a filter).
fn stream_data(
    tools: &corpus::Tools,
    pdf: &Path,
    references: &[String],
) -> Result<BTreeMap<String, Option<Vec<u8>>>, String> {
    if references.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut extra = vec![
        "--json-stream-data=inline".to_owned(),
        "--decode-level=specialized".to_owned(),
    ];
    for reference in references {
        let mut parts = reference.split(' ');
        if let (Some(number), Some(generation)) = (parts.next(), parts.next()) {
            extra.push(format!("--json-object={number},{generation}"));
        }
    }
    let objects = objects(tools, pdf, &extra)?;
    Ok(references
        .iter()
        .map(|reference| {
            let stream = objects
                .get(&format!("obj:{reference}"))
                .and_then(|o| o.get("stream"));
            let decoded = stream
                .and_then(|s| s.get("dict"))
                .is_some_and(|d| d.get("/Filter").is_none());
            let data = stream
                .and_then(|s| s.get("data"))
                .and_then(Value::as_str)
                .filter(|_| decoded)
                .and_then(base64_decode);
            (reference.clone(), data)
        })
        .collect())
}

/// Standard base64 (RFC 4648), as qpdf's JSON gives stream data; `None` when `text` is not base64.
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => u32::from(c - b'A'),
            b'a'..=b'z' => u32::from(c - b'a') + 26,
            b'0'..=b'9' => u32::from(c - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        })
    }
    let clean: Vec<u8> = text
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut bits = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            bits |= value(c)? << (18 - 6 * i);
        }
        let bytes = bits.to_be_bytes();
        match chunk.len() {
            4 => out.extend_from_slice(&bytes[1..4]),
            3 => out.extend_from_slice(&bytes[1..3]),
            2 => out.push(bytes[1]),
            _ => return None,
        }
    }
    Some(out)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn xml_escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Every place `needle` starts in `haystack`.
fn find_all(haystack: &[u8], needle: &[u8]) -> Vec<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return Vec::new();
    }
    haystack
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(at, _)| at)
        .collect()
}

/// Uncompressed XMP packets in a file's bytes, as byte ranges (overlapping ones merged).
fn raw_packets(bytes: &[u8]) -> Vec<(usize, usize)> {
    const MAX_PACKET: usize = 32 * 1024 * 1024;
    let pairs: [(&[u8], &[u8]); 3] = [
        (b"<?xpacket begin", b"<?xpacket end"),
        (b"<x:xmpmeta", b"</x:xmpmeta>"),
        (b"<x:xapmeta", b"</x:xapmeta>"),
    ];
    let mut ranges = Vec::new();
    for (start, end) in pairs {
        let ends = find_all(bytes, end);
        for from in find_all(bytes, start) {
            if let Some(&to) = ends.iter().find(|&&to| to > from && to - from < MAX_PACKET) {
                ranges.push((from, to + end.len()));
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (from, to) in ranges {
        match merged.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => merged.push((from, to)),
        }
    }
    merged
}

/// The value of the XMP property `name` (such as `pdfaid:part`), written as an attribute
/// (`pdfaid:part="1"`) or as an element (`<pdfaid:part>1</pdfaid:part>`).
fn xmp_property(packet: &str, name: &str) -> Option<String> {
    let mut rest = packet;
    while let Some(at) = rest.find(name) {
        let before = &rest[..at];
        let after = &rest[at + name.len()..];
        rest = after;
        let part_of_longer_name = before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, ':' | '_' | '-' | '.'))
            || after
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || matches!(c, ':' | '_' | '-' | '.'));
        if part_of_longer_name || before.ends_with("</") {
            continue;
        }
        if let Some(value) = after.trim_start().strip_prefix('=') {
            let value = value.trim_start();
            let quote = value.chars().next()?;
            if quote == '"' || quote == '\'' {
                let inner = &value[1..];
                return Some(inner[..inner.find(quote)?].trim().to_owned());
            }
        } else if let Some(value) = after.strip_prefix('>') {
            return Some(value[..value.find('<')?].trim().to_owned());
        }
    }
    None
}

/// A packet's PDF/A identification: part and conformance, such as `1B`.
fn pdfa_id(packet: &str) -> Option<String> {
    let part = xmp_property(packet, "pdfaid:part")?;
    let conformance = xmp_property(packet, "pdfaid:conformance").unwrap_or_default();
    Some(format!("{part}{conformance}"))
}

/// `id` as the summary may show it: a PDF/A identification is a number and a letter or two; anything
/// else read from the packet could be document text.
fn shown_pdfa(id: &str) -> String {
    let digits = id.chars().take_while(char::is_ascii_digit).count();
    let letters = &id[digits..];
    if (1..=2).contains(&digits)
        && letters.len() <= 2
        && letters.chars().all(|c| c.is_ascii_alphabetic())
    {
        id.to_owned()
    } else {
        "unusual".to_owned()
    }
}

// ------------------------------------------------------------------------------------------------
// Checks of one saved copy
// ------------------------------------------------------------------------------------------------

/// What the copy's `/Info`, catalog XMP and `/ID` hold, compared with the original's.
#[derive(Serialize, Default, Clone)]
struct EditChecks {
    /// Every way the copy differs from what the request and the original lead to expect, without
    /// document text; empty when it is as expected.
    problems: Vec<String>,
    /// Entries of the original's `/Info`, other than the request's three fields, expected unchanged.
    kept_entries: usize,
    /// The original's `/Info` is not a dictionary of document information, so nothing of it is kept.
    info_replaced: bool,
    /// The original's `/Info` author: `ASCII text`, `other text` or `not text`.
    old_author: Option<String>,
    /// The original has a catalog XMP stream, and whether its data could be read here.
    xmp_in: bool,
    xmp_in_readable: bool,
    /// The original packet's PDF/A identification (part and conformance, such as `1B`; `unusual` when
    /// it is not a number and a letter or two).
    pdfa: Option<String>,
    /// The original packet has PDF/UA identification.
    pdfua: bool,
    /// The copy's XMP streams other than the catalog's, and how many of them were read.
    other_xmp: usize,
    other_xmp_read: usize,
    /// The outcome has the note that Edit leaves other metadata (XMP of pages or pictures, application
    /// data, thumbnails).
    other_metadata_note: bool,
    /// `kept`, `new, as the note says`, `new without a note` or `added` (the original has none).
    first_id: Option<String>,
    /// Where the original's author still occurs in the copy, when it is text of at least
    /// [`MIN_AUTHOR_CHARS`] characters.
    author: Option<AuthorTrace>,
}

/// Where the original's author occurs (counts only; the name is never recorded).
#[derive(Serialize, Default, Clone)]
struct AuthorTrace {
    /// In an `/Info` entry of the copy the request kept (such as a creating application or a custom entry).
    in_kept_info: bool,
    /// In the original's catalog packet, and in the copy's (which keeps the values of fields the request
    /// leaves alone, also those only the old packet had, so this is not a failure by itself).
    in_old_packet: bool,
    in_new_packet: bool,
    /// The copy's other XMP streams (read ones) that hold it.
    in_other_xmp: usize,
    /// Uncompressed XMP packets anywhere in the copy's bytes that hold it, and in the original's.
    in_raw_packets: usize,
    in_raw_packets_before: usize,
}

fn key_label(key: &str) -> &str {
    if STANDARD_KEYS.contains(&key) {
        key
    } else {
        "another entry"
    }
}

fn check_edit(
    tools: &corpus::Tools,
    input: &Path,
    output: &Path,
    notes: &[String],
    scratch: &Path,
) -> EditChecks {
    let mut checks = EditChecks::default();
    let plain = ["--json-stream-data=none".to_owned()];
    let (before, after) = match (
        objects(tools, input, &plain),
        objects(tools, output, &plain),
    ) {
        (Ok(before), Ok(after)) => (before, after),
        (Err(e), _) => {
            checks
                .problems
                .push(masked(&format!("original not read: {e}"), scratch));
            return checks;
        }
        (_, Err(e)) => {
            checks
                .problems
                .push(masked(&format!("copy not read: {e}"), scratch));
            return checks;
        }
    };
    let has_note = |part: &str| notes.iter().any(|note| note.contains(part));

    let old_author = check_info(&before, &after, &mut checks);
    check_id(&before, &after, &has_note, &mut checks);

    // The catalog packets, and the copy's other XMP streams.
    let old_ref = catalog_xmp(&before);
    let new_ref = catalog_xmp(&after);
    let old_packet = old_ref.as_ref().and_then(|reference| {
        stream_data(tools, input, std::slice::from_ref(reference))
            .ok()?
            .remove(reference)?
    });
    let others = other_xmp(&after, new_ref.as_deref());
    checks.other_xmp = others.len();
    checks.other_metadata_note = has_note(NOTE_OTHER_METADATA);
    if checks.other_xmp > 0 && !checks.other_metadata_note {
        checks.problems.push(
            "XMP streams other than the catalog's, but no note that Edit leaves such metadata"
                .to_owned(),
        );
    }
    let mut wanted: Vec<String> = new_ref.iter().cloned().collect();
    wanted.extend(others.into_iter().take(MAX_XMP_STREAMS));
    let mut packets = match stream_data(tools, output, &wanted) {
        Ok(packets) => packets,
        Err(e) => {
            checks
                .problems
                .push(masked(&format!("copy's XMP not read: {e}"), scratch));
            BTreeMap::new()
        }
    };
    let new_packet = new_ref
        .as_ref()
        .and_then(|reference| packets.remove(reference))
        .flatten();
    checks.other_xmp_read = packets.values().filter(|data| data.is_some()).count();
    check_xmp(
        old_ref.is_some(),
        new_ref.is_some(),
        old_packet.as_deref(),
        new_packet.as_deref(),
        &has_note,
        &mut checks,
    );

    // Where the original's author still occurs.
    let name = old_author
        .map(|author| author.trim().to_owned())
        .filter(|author| author.chars().count() >= MIN_AUTHOR_CHARS);
    if let Some(name) = name {
        let needles = [name.clone().into_bytes(), xml_escaped(&name).into_bytes()];
        let holds = |bytes: &[u8]| needles.iter().any(|needle| contains(bytes, needle));
        let in_raw = |pdf: &Path| {
            fs::read(pdf).map_or(0, |bytes| {
                raw_packets(&bytes)
                    .iter()
                    .filter(|(from, to)| holds(&bytes[*from..*to]))
                    .count()
            })
        };
        let in_kept_info = match info(&after) {
            Some(Value::Object(new)) => new
                .iter()
                .filter(|(key, _)| !matches!(key.as_str(), "/Title" | "/Subject"))
                .filter_map(|(_, value)| comparable(&after, value).as_str().map(str::to_owned))
                .any(|text| text.strip_prefix("u:").is_some_and(|t| t.contains(&name))),
            _ => false,
        };
        checks.author = Some(AuthorTrace {
            in_kept_info,
            in_old_packet: old_packet.as_deref().is_some_and(holds),
            in_new_packet: new_packet.as_deref().is_some_and(holds),
            in_other_xmp: packets
                .values()
                .filter(|data| data.as_deref().is_some_and(holds))
                .count(),
            in_raw_packets: in_raw(output),
            in_raw_packets_before: in_raw(input),
        });
    }
    checks
}

/// Checks the copy's `/Info` against the request and the original's; returns the original's author when
/// it is text.
fn check_info(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    checks: &mut EditChecks,
) -> Option<String> {
    let mut expected = BTreeMap::new();
    let mut old_author = None;
    match info(before) {
        // Document information: a dictionary not typed as another part of the document by a name (a
        // `/Type` held as text, such as `(Article)`, is one of its entries).
        Some(Value::Object(old))
            if !old
                .get("/Type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.starts_with('/') && t != "/Info") =>
        {
            for (key, value) in &old {
                let value = comparable(before, value);
                // qpdf writes no entry for a null value.
                if value.is_null() {
                    continue;
                }
                match key.as_str() {
                    "/Author" => {
                        let text = value.as_str().and_then(|t| t.strip_prefix("u:"));
                        checks.old_author = Some(
                            match text {
                                Some(text) if text.is_ascii() => "ASCII text",
                                Some(_) => "other text",
                                None => "not text",
                            }
                            .to_owned(),
                        );
                        old_author = text.map(str::to_owned);
                    }
                    "/Title" | "/Subject" => {}
                    _ => {
                        expected.insert(key.clone(), value);
                    }
                }
            }
        }
        Some(_) => checks.info_replaced = true,
        None => {}
    }
    checks.kept_entries = expected.len();

    let Some(Value::Object(new)) = info(after) else {
        checks
            .problems
            .push("the copy has no /Info dictionary".to_owned());
        return old_author;
    };
    let text = |key: &str| new.get(key).map(|value| comparable(after, value));
    if text("/Title") != Some(Value::String(format!("u:{NEW_TITLE}"))) {
        checks
            .problems
            .push("/Title is not the new title".to_owned());
    }
    if text("/Subject") != Some(Value::String(format!("u:{NEW_SUBJECT}"))) {
        checks
            .problems
            .push("/Subject is not the new subject".to_owned());
    }
    if new.contains_key("/Author") {
        checks.problems.push("/Author is still there".to_owned());
    }
    for (key, value) in &expected {
        match new.get(key) {
            None => checks.problems.push(format!(
                "{} of the original's /Info is missing",
                key_label(key)
            )),
            Some(found) if comparable(after, found) != *value => checks
                .problems
                .push(format!("{} differs from the original's", key_label(key))),
            Some(_) => {}
        }
    }
    for key in new.keys() {
        if !expected.contains_key(key) && !matches!(key.as_str(), "/Title" | "/Subject") {
            checks
                .problems
                .push(format!("{} was added to /Info", key_label(key)));
        }
    }
    old_author
}

/// The elements of the trailer's `/ID` as qpdf's JSON gives them (references followed), `None` for an
/// element that is not a string.
fn ids(objects: &Map<String, Value>) -> Vec<Option<String>> {
    trailer(objects)
        .and_then(|trailer| trailer.get("/ID"))
        .map(|id| comparable(objects, id))
        .and_then(|id| {
            Some(
                id.as_array()?
                    .iter()
                    .map(|item| item.as_str().map(str::to_owned))
                    .collect(),
            )
        })
        .unwrap_or_default()
}

fn check_id(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
    has_note: &dyn Fn(&str) -> bool,
    checks: &mut EditChecks,
) {
    let (kept_note, new_note) = (has_note(NOTE_ID_KEPT), has_note(NOTE_ID_NEW));
    let new = ids(after);
    let [Some(first), Some(second)] = new.as_slice() else {
        checks
            .problems
            .push("the copy's /ID is not two strings".to_owned());
        return;
    };
    let old = ids(before);
    let (Some(Some(old_first)), old_second) = (old.first(), old.get(1).cloned().flatten()) else {
        checks.first_id = Some("added".to_owned());
        if kept_note || new_note {
            checks
                .problems
                .push("a note about the first /ID, but the original has none".to_owned());
        }
        return;
    };
    let kept = old_first == first;
    checks.first_id = Some(
        match (kept, new_note) {
            (true, _) => "kept",
            (false, true) => "new, as the note says",
            (false, false) => "new without a note",
        }
        .to_owned(),
    );
    if kept && !kept_note {
        checks
            .problems
            .push("the first /ID is the original's, but no note says so".to_owned());
    }
    if !kept && kept_note {
        checks
            .problems
            .push("a note says the first /ID was kept, but it differs".to_owned());
    }
    if kept && new_note {
        checks
            .problems
            .push("a note says the first /ID could not be kept, but it was".to_owned());
    }
    if old_second.as_ref() == Some(second) {
        checks
            .problems
            .push("the second /ID string is the original's".to_owned());
    }
}

fn check_xmp(
    xmp_in: bool,
    xmp_out: bool,
    old_packet: Option<&[u8]>,
    new_packet: Option<&[u8]>,
    has_note: &dyn Fn(&str) -> bool,
    checks: &mut EditChecks,
) {
    checks.xmp_in = xmp_in;
    checks.xmp_in_readable = old_packet.is_some();
    let old_pdfa = old_packet.and_then(|old| pdfa_id(&String::from_utf8_lossy(old)));
    checks.pdfa = old_pdfa.as_deref().map(shown_pdfa);
    checks.pdfua = old_packet
        .is_some_and(|old| xmp_property(&String::from_utf8_lossy(old), "pdfuaid:part").is_some());
    let problems = &mut checks.problems;
    match (xmp_in, xmp_out) {
        (false, false) => {}
        (false, true) => {
            problems.push("the copy has a catalog XMP packet, but the original has none".to_owned())
        }
        (true, false) => {
            problems.push("the copy has no catalog XMP packet, but the original has one".to_owned())
        }
        (true, true) => {
            let Some(new) = new_packet else {
                problems.push("the copy's catalog XMP packet could not be read".to_owned());
                return;
            };
            if !contains(new, NEW_TITLE.as_bytes()) {
                problems.push("the packet does not hold the new title".to_owned());
            }
            if !contains(new, NEW_SUBJECT.as_bytes()) {
                problems.push("the packet does not hold the new subject".to_owned());
            }
            if contains(new, b"dc:creator") {
                problems.push("the packet still names an author (dc:creator)".to_owned());
            }
            let text = String::from_utf8_lossy(new);
            if xmp_property(&text, "pdfuaid:part").is_some() {
                problems.push("the packet still has PDF/UA identification".to_owned());
            }
            if has_note(NOTE_XMP_UNREADABLE) {
                return;
            }
            if let Some(pdfa) = &old_pdfa {
                if pdfa_id(&text).as_ref() != Some(pdfa) {
                    problems.push(
                        "the packet does not keep the original's PDF/A identification".to_owned(),
                    );
                }
                if !has_note(NOTE_PDFA) {
                    problems.push("no note that the PDF/A claim was kept".to_owned());
                }
            }
            if checks.pdfua && !has_note(NOTE_PDFUA) {
                problems.push("no note that the PDF/UA mark was removed".to_owned());
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Driver
// ------------------------------------------------------------------------------------------------

#[derive(Serialize, Clone)]
struct FileResult {
    file: String,
    bytes: u64,
    worker_status: String,
    worker: Option<WorkerReport>,
    #[serde(flatten)]
    checks: CopyChecks,
    /// What the copy's `/Info`, catalog XMP and `/ID` hold, compared with the original's.
    edit_checks: Option<EditChecks>,
    seconds: f64,
}

impl FileResult {
    fn saved(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.edit == "ok")
    }

    fn notes(&self) -> &[String] {
        self.worker.as_ref().map_or(&[], |w| &w.notes)
    }
}

fn check_file(
    index: usize,
    file: &Path,
    corpus_dir: &Path,
    work: &Path,
    tools: &corpus::Tools,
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

    let args = [
        OsStr::new("--worker"),
        file.as_os_str(),
        output.as_os_str(),
        tools.qpdf.as_os_str(),
        scratch.as_os_str(),
    ];
    let (worker_status, worker) =
        corpus::run_worker_process::<WorkerReport>(&args, REPORT_PREFIX, &scratch);
    let mut result = FileResult {
        file: relative,
        bytes: fs::metadata(file).map(|m| m.len()).unwrap_or(0),
        worker_status,
        worker,
        checks: CopyChecks::default(),
        edit_checks: None,
        seconds: 0.0,
    };
    if result.saved() && output.is_file() {
        result.checks = corpus::check_copy(tools, file, &output, &scratch, &render_dir);
        result.edit_checks = Some(check_edit(tools, file, &output, result.notes(), &scratch));
    }
    result.seconds = started.elapsed().as_secs_f64();
    result
}

fn summarise(
    results: &[FileResult],
    tools: &corpus::Tools,
    baseline: Option<&BTreeMap<String, String>>,
) -> String {
    let mut s = Summary::default();
    s.line(format!(
        "PDF engine Edit over {} files ({}; pages rendered at {RENDER_DPI} dpi)",
        results.len(),
        tools.versions()
    ));
    s.line(
        "Request: a title in accented Latin letters, a subject of two Chinese characters, the author cleared, other fields kept, signed files confirmed",
    );

    let mut workers = BTreeMap::new();
    let mut edited = BTreeMap::new();
    for r in results {
        bump(&mut workers, r.worker_status.clone());
        if let Some(w) = &r.worker {
            bump(
                &mut edited,
                match &w.edit_message {
                    Some(message) if w.edit != "ok" => format!("{}: {message}", w.edit),
                    _ => w.edit.clone(),
                },
            );
        }
    }
    s.blank();
    s.line("Worker processes:");
    s.counts(&workers);
    s.line("Edit:");
    s.counts(&edited);

    // Independent checks of every saved copy.
    let saved: Vec<&FileResult> = results.iter().filter(|r| r.saved()).collect();
    let copies: Vec<SavedCopy> = saved
        .iter()
        .map(|r| SavedCopy {
            file: &r.file,
            checks: &r.checks,
            damage_note: r.notes().iter().any(|note| note.contains(NOTE_DAMAGE)),
        })
        .collect();
    s.blank();
    s.line(format!("Saved copies ({}):", saved.len()));
    let (not_inherited, page_mismatch) = corpus::check_lines(&mut s, &copies);
    let not_as_expected: Vec<String> = saved
        .iter()
        .filter_map(|r| match &r.edit_checks {
            Some(checks) if checks.problems.is_empty() => None,
            Some(checks) => Some(format!("{}: {}", r.file, checks.problems.join("; "))),
            None => Some(format!("{}: not checked", r.file)),
        })
        .collect();
    s.line(format!(
        "  {:4}  copies whose /Info, catalog XMP or /ID is not as expected, or that qpdf could not read",
        not_as_expected.len()
    ));
    let differing = corpus::raster_lines(&mut s, &copies);
    let source_changed: Vec<String> = results
        .iter()
        .filter(|r| {
            r.worker
                .as_ref()
                .is_some_and(|w| w.source_unchanged == Some(false))
        })
        .map(|r| r.file.clone())
        .collect();
    s.line(format!(
        "  {:4}  originals changed by the save (copy mode must leave them as they were)",
        source_changed.len()
    ));
    let private_left = results
        .iter()
        .filter(|r| r.worker.as_ref().is_some_and(|w| w.private_left > 0))
        .count();
    s.line(format!(
        "  {private_left:4}  files left something in the engine's private folder"
    ));

    // What the copies hold, read through qpdf.
    let checked: Vec<&EditChecks> = saved
        .iter()
        .filter_map(|r| r.edit_checks.as_ref())
        .collect();
    let count = |test: &dyn Fn(&EditChecks) -> bool| checked.iter().filter(|c| test(c)).count();
    s.blank();
    s.line(format!(
        "What the copies hold ({} read through qpdf):",
        checked.len()
    ));
    s.line(format!(
        "  {:4}  /Info entries of the originals other than title, author and subject, each found unchanged unless listed below (in {} copies)",
        checked.iter().map(|c| c.kept_entries).sum::<usize>(),
        count(&|c| c.kept_entries > 0)
    ));
    s.line(format!(
        "  {:4}  originals whose /Info is not document information (nothing of it kept)",
        count(&|c| c.info_replaced)
    ));
    let mut authors = BTreeMap::new();
    for c in &checked {
        if let Some(kind) = &c.old_author {
            bump(
                &mut authors,
                format!("originals with an /Info author ({kind})"),
            );
        }
    }
    s.counts(&authors);
    s.line(format!(
        "  {:4}  catalog XMP packets replaced (the original had one); {} copies without one, as their originals",
        count(&|c| c.xmp_in),
        count(&|c| !c.xmp_in)
    ));
    s.line(format!(
        "  {:4}  of the originals' packets could not be read here (no PDF/A or PDF/UA check)",
        count(&|c| c.xmp_in && !c.xmp_in_readable)
    ));
    let mut pdfa = BTreeMap::new();
    for c in &checked {
        if let Some(id) = &c.pdfa {
            bump(
                &mut pdfa,
                format!("with PDF/A identification {id} in the original's packet"),
            );
        }
    }
    s.counts(&pdfa);
    s.line(format!(
        "  {:4}  with PDF/UA identification in the original's packet",
        count(&|c| c.pdfua)
    ));
    let mut first_ids = BTreeMap::new();
    for c in &checked {
        bump(
            &mut first_ids,
            format!(
                "first /ID {}",
                c.first_id.as_deref().unwrap_or("not checked")
            ),
        );
    }
    s.counts(&first_ids);
    s.line(format!(
        "  {:4}  copies with XMP streams other than the catalog's ({} streams, {} of them read here)",
        count(&|c| c.other_xmp > 0),
        checked.iter().map(|c| c.other_xmp).sum::<usize>(),
        checked.iter().map(|c| c.other_xmp_read).sum::<usize>()
    ));
    let capped = count(&|c| c.other_xmp > MAX_XMP_STREAMS);
    if capped > 0 {
        s.line(format!(
            "  {capped:4}  copies with more than {MAX_XMP_STREAMS} other XMP streams (only {MAX_XMP_STREAMS} read)"
        ));
    }

    // The notes given with the saved copies.
    let mut notes = BTreeMap::new();
    for r in &saved {
        for note in r.notes() {
            bump(&mut notes, note.clone());
        }
    }
    s.blank();
    s.line("Notes given with the saved copies:");
    s.counts(&notes);

    // Where the original's author still occurs.
    let traces: Vec<(&EditChecks, &AuthorTrace)> = checked
        .iter()
        .filter_map(|c| Some((*c, c.author.as_ref()?)))
        .collect();
    let traced =
        |test: &dyn Fn(&AuthorTrace) -> bool| traces.iter().filter(|(_, t)| test(t)).count();
    s.blank();
    s.line(format!(
        "The original's author (text of {MIN_AUTHOR_CHARS} or more characters, {} copies), where it still occurs:",
        traces.len()
    ));
    for (label, n) in [
        (
            "in an /Info entry the request kept (a creating application, for example)".to_owned(),
            traced(&|t| t.in_kept_info),
        ),
        (
            format!(
                "in the original's catalog packet; {} in the copy's (in values of fields the request left alone)",
                traced(&|t| t.in_new_packet)
            ),
            traced(&|t| t.in_old_packet),
        ),
        (
            format!(
                "in XMP streams Edit does not change; {} of these copies have the note that Edit leaves such metadata",
                traces
                    .iter()
                    .filter(|(c, t)| t.in_other_xmp > 0 && c.other_metadata_note)
                    .count()
            ),
            traced(&|t| t.in_other_xmp > 0),
        ),
        (
            format!(
                "in uncompressed XMP packets in the copy's bytes; {} in the original's",
                traced(&|t| t.in_raw_packets_before > 0)
            ),
            traced(&|t| t.in_raw_packets > 0),
        ),
    ] {
        s.line(format!("  {n:4}  {label}"));
    }

    // Time and memory of the engine itself.
    s.blank();
    let timings: Vec<Timing> = results
        .iter()
        .map(|r| Timing {
            bytes: r.bytes,
            peak: r.worker.as_ref().and_then(|w| w.peak_working_set),
            millis: r.worker.as_ref().map(|w| w.edit_ms),
            seconds: r.seconds,
        })
        .collect();
    corpus::time_lines(&mut s, &timings, "to edit");

    if let Some(baseline) = baseline {
        let outcomes: Vec<Outcome> = results
            .iter()
            .map(|r| Outcome {
                file: &r.file,
                refused: (!r.saved()).then(|| {
                    r.worker.as_ref().map_or_else(
                        || r.worker_status.clone(),
                        |w| match &w.edit_message {
                            Some(message) => format!("{}: {message}", w.edit),
                            None => w.edit.clone(),
                        },
                    )
                }),
            })
            .collect();
        corpus::baseline_lines(&mut s, baseline, &outcomes);
    }

    s.lists(vec![
        ("Copies not as expected", not_as_expected),
        ("Page count differs", page_mismatch),
        (
            "Copies whose check warnings the original's check does not account for",
            not_inherited,
        ),
        ("Pages that are not identical", differing),
        ("Originals changed by the save", source_changed),
    ]);
    s.into_text()
}

fn main() -> AnyResult<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--worker") {
        let input = PathBuf::from(args.get(2).ok_or("missing input")?);
        let output = PathBuf::from(args.get(3).ok_or("missing output")?);
        let qpdf = PathBuf::from(args.get(4).ok_or("missing qpdf")?);
        let scratch = PathBuf::from(args.get(5).ok_or("missing scratch folder")?);
        let mut report = run_worker(&input, &output, &qpdf, &scratch);
        (report.peak_working_set, report.peak_private) = corpus::peak_memory();
        println!("{REPORT_PREFIX}{}", serde_json::to_string(&report)?);
        return Ok(());
    }

    let usage = "usage: pdf_edit_corpus <corpus-dir> <work-dir> --qpdf <exe> --pdftoppm <exe> [--jobs N] [--baseline <results.jsonl>]";
    let corpus_dir = PathBuf::from(args.get(1).ok_or(usage)?);
    let work = PathBuf::from(args.get(2).ok_or(usage)?);
    let tools = Arc::new(corpus::Tools::from_args(&args, usage)?);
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
