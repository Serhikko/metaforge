//! PDF engine (M4): inspection and Strip through the bundled qpdf (ADR-008 outcome, PLAN §5.2).
//!
//! qpdf is both reader and writer. Its JSON is the engine's view of a file (lopdf is not used by the app:
//! the spike found it rounds real numbers, and qpdf keeps the parsing of untrusted files out of MetaForge's
//! own process). The flow for a save:
//!
//! 1. The original is read through the verified handle into a private copy (never by path), after the
//!    size cap and the magic-byte router (which also refuses ZIP+PDF polyglots).
//! 2. qpdf's JSON of the copy is read. Encrypted files, and files qpdf had to repair or guess at
//!    (see [`qpdf::judge`]), are refused.
//! 3. The edit is an `--update-from-json` document built from that JSON: every changed object is replaced
//!    whole, with all other values' text kept exactly.
//! 4. qpdf rewrites the file with `--stream-data=preserve` (stream bytes copied unchanged, only objects
//!    reachable from the trailer, one revision) into a private output, and both `/ID` strings are made
//!    random.
//! 5. The output must pass `qpdf --check` and a structural re-read; only then is it copied into a staged
//!    file beside the original, compared byte for byte, and committed by the safe-replace pipeline.

pub mod json;
pub mod qpdf;

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use serde::Serialize;

use crate::error::AppError;
use crate::registry::{FileId, FileRegistry};
use crate::router::{RouteDecision, route_reader};
use crate::safety::replace::{
    ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps, commit_staged_file,
};
use crate::safety::staging::{PrivateTempFile, StagedFile, StagingJournal, check_free_space};
use json::{JsonError, Node, PdfJson, PdfObject, update_document};
pub use qpdf::Qpdf;
use qpdf::{Judgement, judge};

/// Largest PDF the engine opens: the v1 cap proposed after the M4 spike (largest file tested 124.6 MB,
/// qpdf peak memory 25.7 MB on it). Pending the project owner's confirmation (PLAN M4 checklist).
pub const MAX_PDF_BYTES: u64 = 128 * 1024 * 1024;
/// Most JSON the engine reads from qpdf (about 200 bytes per object, so roughly 300,000 objects).
const MAX_JSON_BYTES: usize = 64 * 1024 * 1024;
/// Most standard output read from a qpdf run that is not a JSON read.
const SMALL_OUTPUT_BYTES: usize = 1024 * 1024;
/// Length in bytes of each `/ID` string MetaForge writes (the length PDF writers commonly use).
const ID_BYTES: usize = 16;

/// Dictionary entries Strip removes wherever they appear: XMP packets, application private data with
/// its modification date, and page thumbnails.
pub const STRIPPED_KEYS: [&str; 4] = ["/Metadata", "/PieceInfo", "/LastModified", "/Thumb"];

/// Text that marks an object as worth opening up during a scan (quoted, as qpdf's JSON writes names).
const SCANNED_TOKENS: [&str; 14] = [
    "\"/Metadata\"",
    "\"/PieceInfo\"",
    "\"/LastModified\"",
    "\"/Thumb\"",
    "\"/Sig\"",
    "\"/DocTimeStamp\"",
    "\"/JavaScript\"",
    "\"/JS\"",
    "\"/EmbeddedFile\"",
    "\"/EmbeddedFiles\"",
    "\"/EF\"",
    "\"/GTS_PDFA1\"",
    "\"/T\"",
    "\"/FT\"",
];

/// What a PDF carries, for display and for deciding how Strip may proceed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfReport {
    pub pdf_version: String,
    pub page_count: usize,
    pub encrypted: bool,
    /// qpdf had to repair or guess at part of the file while reading it. Such files are shown but not
    /// saved: the copy would hold qpdf's reading of the damage, not what the file says.
    pub needs_repair: bool,
    /// The document information dictionary (`/Info`): author, title, producer, dates...
    pub info: Vec<InfoEntry>,
    /// The file carries a file identifier (`/ID`), which can link copies of a document.
    pub has_document_id: bool,
    /// The document-level XMP metadata packet.
    pub has_xmp: bool,
    /// XMP packets attached to other parts (pages, images, fonts...).
    pub object_metadata_count: usize,
    /// Private data left by the applications that edited the file (`/PieceInfo`).
    pub piece_info_count: usize,
    pub thumbnail_count: usize,
    /// Comments and other annotations that carry an author name.
    pub annotation_author_count: usize,
    /// Form fields that hold a filled-in value.
    pub form_value_count: usize,
    pub is_signed: bool,
    pub has_embedded_files: bool,
    pub has_javascript: bool,
    pub has_hidden_layers: bool,
    /// The file declares a PDF/A (archival) output intent.
    pub has_pdfa_output_intent: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoEntry {
    /// The entry's name without the leading slash, e.g. `Author`.
    pub key: String,
    pub value: InfoValue,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InfoValue {
    Text {
        text: String,
    },
    /// A string qpdf could not decode as text.
    Binary {
        bytes: usize,
    },
    /// Anything else (a name, number or date in an unusual form), as qpdf wrote it.
    Other {
        raw: String,
    },
}

/// Options for [`save_pdf_strip`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PdfStripRequest {
    /// Must be `true` to strip a digitally signed PDF: the copy's signature will no longer be valid.
    pub allow_breaking_signature: bool,
}

/// Inspects a file the registry holds.
pub fn inspect_pdf(
    qpdf: &Qpdf,
    registry: &FileRegistry,
    id: FileId,
    allow_cloud_recall: bool,
) -> Result<PdfReport, AppError> {
    let mut verified = registry.open_verified(id, allow_cloud_recall)?;
    inspect_pdf_reader(qpdf, &mut verified.file, verified.snapshot.size)
}

/// Inspects `size` bytes of PDF read from `reader`.
pub fn inspect_pdf_reader<R: Read + Seek>(
    qpdf: &Qpdf,
    reader: &mut R,
    size: u64,
) -> Result<PdfReport, AppError> {
    let input = copy_to_private(qpdf, reader, size)?;
    let (doc, judgement) = read_json(qpdf, &input)?;
    let findings = scan(&doc).map_err(json_error)?;
    report(&doc, &findings, judgement).map_err(json_error)
}

/// Strip (PLAN §5.2): removes `/Info`, every XMP packet, application private data and page thumbnails,
/// gives the copy two new random `/ID` strings, and saves it through the safe-replace pipeline.
#[allow(clippy::too_many_arguments)]
pub fn save_pdf_strip(
    qpdf: &Qpdf,
    journal: &Arc<StagingJournal>,
    registry: &FileRegistry,
    id: FileId,
    request: &PdfStripRequest,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
    allow_cloud_recall: bool,
) -> Result<ReplaceOutcome, SaveError> {
    let mut verified_input = registry.open_verified(id, allow_cloud_recall)?;
    let parent = verified_input
        .path
        .parent()
        .ok_or(AppError::Internal)?
        .to_path_buf();
    let hint = verified_input
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("pdf")
        .to_owned();

    let input = copy_to_private(qpdf, &mut verified_input.file, verified_input.snapshot.size)?;
    let stripped = strip_private(qpdf, &input, request)?;
    drop(input);

    let output_len = std::fs::metadata(stripped.output.path())
        .map_err(AppError::from)?
        .len();
    let mut staged = StagedFile::create_in(journal, &parent, &hint, output_len)?;
    {
        let writer = staged.writer()?;
        let mut source = File::open(stripped.output.path()).map_err(AppError::from)?;
        io::copy(&mut source, writer).map_err(AppError::from)?;
    }
    let reference = stripped.output.path().to_path_buf();
    let verified_staged =
        staged.verify_with(|staged_path| match same_contents(staged_path, &reference) {
            Ok(true) => Ok(()),
            _ => Err(()),
        })?;
    drop(stripped.output);

    let is_in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
    match commit_staged_file(
        verified_staged,
        &verified_input.path,
        verified_input.snapshot,
        mode,
        final_os_times,
    ) {
        Ok(mut outcome) => {
            if is_in_place && let Some(placed) = outcome.placed {
                let _ = registry.refresh_after_save(id, placed);
            }
            outcome.warnings.extend(stripped.notes);
            Ok(outcome)
        }
        Err(failure) => {
            if let Some(original_after) = failure.original_after {
                let _ = registry.refresh_after_save(id, original_after);
            }
            Err(failure)
        }
    }
}

/// A checked Strip output in the private folder, and what to tell the user about it.
struct Stripped {
    output: PrivateTempFile,
    notes: Vec<String>,
}

fn strip_private(
    qpdf: &Qpdf,
    input: &PrivateTempFile,
    request: &PdfStripRequest,
) -> Result<Stripped, AppError> {
    let (doc, judgement) = read_json(qpdf, input)?;
    // A plain write keeps encryption; MetaForge does not change encrypted files at all.
    if doc.encrypted {
        return Err(AppError::PdfEncrypted);
    }
    if judgement.needs_repair() {
        return Err(AppError::PdfDamaged);
    }
    let findings = scan(&doc).map_err(json_error)?;
    if findings.signed && !request.allow_breaking_signature {
        return Err(AppError::PdfSigned);
    }

    let first_id = random_hex(ID_BYTES)?;
    let placeholder_id = random_hex(ID_BYTES)?;
    let update = strip_update(&doc, [&first_id, &placeholder_id]).map_err(json_error)?;
    let (update_file, mut writer) = PrivateTempFile::create(qpdf.private_dir(), "pdf-update")?;
    writer.write_all(&update).map_err(AppError::from)?;
    drop(writer);
    let (output, writer) = PrivateTempFile::create(qpdf.private_dir(), "pdf-output")?;
    drop(writer);

    let update_arg = format!("--update-from-json={}", update_file.name());
    let mut args = vec![
        update_arg.as_str(),
        "--stream-data=preserve",
        "--deterministic-id",
    ];
    let min_version = min_version_arg(&doc).map_err(json_error)?;
    if let Some(arg) = &min_version {
        args.push(arg);
    }
    args.extend([input.name(), output.name()]);
    let ran = qpdf.run(&args, SMALL_OUTPUT_BYTES)?;
    if judge(&ran, &[input.name(), output.name(), update_file.name()])?.needs_repair() {
        return Err(AppError::PdfDamaged);
    }
    drop(update_file);

    // qpdf keeps the first /ID string it is given and, with --deterministic-id, derives the second from
    // the written bytes; it is replaced with random bytes of the same length, which moves no offset.
    let second_id = random_hex(ID_BYTES)?;
    replace_second_id(output.path(), &first_id, &second_id)?;

    verify_output(qpdf, &output, &doc, &findings, [&first_id, &second_id])?;
    Ok(Stripped {
        output,
        notes: strip_notes(&findings),
    })
}

/// Checks a Strip output before anything is written beside the original: qpdf finds no problem in it, it
/// has the same number of pages, no `/Info`, the new `/ID`, none of [`STRIPPED_KEYS`], and an Adobe
/// extension level as it was.
fn verify_output(
    qpdf: &Qpdf,
    output: &PrivateTempFile,
    input_doc: &PdfJson,
    input_findings: &Findings,
    ids: [&str; 2],
) -> Result<(), AppError> {
    let failed = |_| AppError::VerificationFailed;
    let checked = qpdf.run(&["--check", output.name()], SMALL_OUTPUT_BYTES)?;
    if judge(&checked, &[output.name()])
        .map_err(failed)?
        .needs_repair()
    {
        return Err(AppError::VerificationFailed);
    }
    let (doc, judgement) = read_json(qpdf, output).map_err(failed)?;
    if judgement.needs_repair() || doc.encrypted || doc.page_count != input_doc.page_count {
        return Err(AppError::VerificationFailed);
    }
    let findings = scan(&doc).map_err(|_| AppError::VerificationFailed)?;
    if findings.metadata_keys + findings.piece_info + findings.last_modified + findings.thumbnails
        != 0
        || findings.signed != input_findings.signed
    {
        return Err(AppError::VerificationFailed);
    }
    let trailer = doc.trailer().map_err(|_| AppError::VerificationFailed)?;
    let trailer = trailer.dict().ok_or(AppError::VerificationFailed)?;
    let expected_id: Vec<String> = ids.iter().map(|id| format!("b:{id}")).collect();
    let written_id: Option<Vec<String>> = trailer
        .get("/ID")
        .and_then(Node::as_array)
        .map(|items| items.iter().filter_map(Node::as_text).collect());
    if trailer.contains_key("/Info") || written_id != Some(expected_id) {
        return Err(AppError::VerificationFailed);
    }
    let adbe_before = adbe_extension(input_doc).map_err(|_| AppError::VerificationFailed)?;
    let adbe_after = adbe_extension(&doc).map_err(|_| AppError::VerificationFailed)?;
    if adbe_before.map(|(version, _)| version) != adbe_after.map(|(version, _)| version) {
        return Err(AppError::VerificationFailed);
    }
    Ok(())
}

/// Sentences for the user about what Strip left in place or changed beyond metadata.
fn strip_notes(findings: &Findings) -> Vec<String> {
    let mut notes = Vec::new();
    if findings.signed {
        notes
            .push("The digital signature in this PDF is not valid in the cleaned copy.".to_owned());
    }
    if findings.pdfa_intent && findings.catalog_xmp {
        notes.push(
            "This PDF was marked as an archival PDF (PDF/A) in the metadata that was removed, so the cleaned copy no longer claims to be one."
                .to_owned(),
        );
    }
    if findings.annotation_authors > 0 {
        notes.push(format!(
            "{} comment(s) in this PDF still carry their author's name. Strip does not change comments.",
            findings.annotation_authors
        ));
    }
    if findings.form_values > 0 {
        notes.push(format!(
            "{} form field(s) in this PDF still hold the values filled in.",
            findings.form_values
        ));
    }
    if findings.embedded_files {
        notes.push(
            "Files attached to this PDF were kept unchanged, including any metadata inside them."
                .to_owned(),
        );
    }
    if findings.javascript {
        notes.push("Scripts in this PDF were kept unchanged.".to_owned());
    }
    if findings.hidden_layers {
        notes.push(
            "This PDF has hidden layers, which were kept unchanged and may hold content that is not shown."
                .to_owned(),
        );
    }
    notes.push(
        "Pictures inside the PDF may still carry their own metadata (such as camera details); Strip does not change pictures."
            .to_owned(),
    );
    notes
}

/// Copies `size` bytes from `reader` (positioned anywhere) into a new private file for qpdf, after the size
/// cap, a free-space check and the magic-byte router.
fn copy_to_private<R: Read + Seek>(
    qpdf: &Qpdf,
    reader: &mut R,
    size: u64,
) -> Result<PrivateTempFile, AppError> {
    if size > MAX_PDF_BYTES {
        return Err(AppError::ArchiveLimitExceeded);
    }
    match route_reader(reader)? {
        RouteDecision::Pdf => {}
        _ => {
            return Err(AppError::UnsupportedFormat(
                "This file is not a PDF.".to_owned(),
            ));
        }
    }
    // The copy, qpdf's output and its JSON all live in the private folder at once.
    check_free_space(qpdf.private_dir(), size.saturating_mul(3))?;
    let (private, mut writer) = PrivateTempFile::create(qpdf.private_dir(), "pdf-input")?;
    reader.seek(SeekFrom::Start(0))?;
    let copied = io::copy(
        &mut reader.by_ref().take(size.saturating_add(1)),
        &mut writer,
    )?;
    if copied != size {
        return Err(AppError::FileChanged);
    }
    Ok(private)
}

/// Runs qpdf's JSON read of a private file and judges the run.
fn read_json(qpdf: &Qpdf, file: &PrivateTempFile) -> Result<(PdfJson, Judgement), AppError> {
    let ran = qpdf.run(
        &[
            "--json=2",
            "--json-key=encrypt",
            "--json-key=pages",
            "--json-key=qpdf",
            "--json-stream-data=none",
            file.name(),
        ],
        MAX_JSON_BYTES,
    )?;
    let judgement = judge(&ran, &[file.name()])?;
    let doc = PdfJson::parse(&ran.stdout).map_err(json_error)?;
    Ok((doc, judgement))
}

fn json_error(error: JsonError) -> AppError {
    match error {
        JsonError::TooDeep => AppError::ArchiveLimitExceeded,
        JsonError::Malformed(_) | JsonError::Unexpected => AppError::PdfToolFailed,
    }
}

/// What a scan of every object found.
#[derive(Clone, Debug, Default)]
struct Findings {
    catalog_xmp: bool,
    metadata_keys: usize,
    piece_info: usize,
    last_modified: usize,
    thumbnails: usize,
    signed: bool,
    javascript: bool,
    embedded_files: bool,
    pdfa_intent: bool,
    annotation_authors: usize,
    form_values: usize,
    hidden_layers: bool,
}

fn scan(doc: &PdfJson) -> Result<Findings, JsonError> {
    let mut findings = Findings::default();
    for (key, raw) in &doc.objects {
        if key == "trailer" || !SCANNED_TOKENS.iter().any(|token| raw.get().contains(token)) {
            continue;
        }
        let object = PdfObject::parse(raw)?;
        object
            .node()
            .for_each_dict(&mut |dict| visit(dict, &mut findings));
    }
    if let Some(catalog) = doc.catalog()? {
        let Some(catalog) = catalog.dict() else {
            return Ok(findings);
        };
        findings.catalog_xmp = catalog.contains_key("/Metadata");
        if let Some(properties) = catalog.get("/OCProperties") {
            let config = doc
                .resolve(properties)?
                .and_then(|p| p.as_dict().and_then(|d| d.get("/D")).cloned());
            if let Some(config) = config {
                let off = doc
                    .resolve(&config)?
                    .and_then(|c| c.as_dict().and_then(|d| d.get("/OFF")).cloned());
                if let Some(off) = off {
                    findings.hidden_layers = doc
                        .resolve(&off)?
                        .and_then(|o| o.as_array().map(|a| !a.is_empty()))
                        == Some(true);
                }
            }
        }
    }
    Ok(findings)
}

fn visit(dict: &BTreeMap<String, Node>, findings: &mut Findings) {
    let name_is = |key: &str, name: &str| dict.get(key).is_some_and(|v| v.is_name(name));
    findings.metadata_keys += usize::from(dict.contains_key("/Metadata"));
    findings.piece_info += usize::from(dict.contains_key("/PieceInfo"));
    findings.last_modified += usize::from(dict.contains_key("/LastModified"));
    findings.thumbnails += usize::from(dict.contains_key("/Thumb"));
    let signature_dict = (name_is("/Type", "/Sig") || name_is("/Type", "/DocTimeStamp"))
        && dict.contains_key("/Contents");
    let signed_field = name_is("/FT", "/Sig") && dict.contains_key("/V");
    findings.signed |= signature_dict || signed_field;
    findings.javascript |= name_is("/S", "/JavaScript")
        || dict.contains_key("/JS")
        || dict.contains_key("/JavaScript");
    findings.embedded_files |= name_is("/Type", "/EmbeddedFile")
        || dict.contains_key("/EmbeddedFiles")
        || dict.contains_key("/EF");
    findings.pdfa_intent |= name_is("/S", "/GTS_PDFA1");
    // Annotations have a /Subtype; on a markup annotation /T is the author. A widget's /T is a field name.
    let annotation = dict.get("/Subtype").and_then(Node::as_text);
    if dict.contains_key("/T") && annotation.is_some_and(|s| s.starts_with('/') && s != "/Widget") {
        findings.annotation_authors += 1;
    }
    if dict.contains_key("/FT") && !name_is("/FT", "/Sig") && dict.contains_key("/V") {
        findings.form_values += 1;
    }
}

fn report(
    doc: &PdfJson,
    findings: &Findings,
    judgement: Judgement,
) -> Result<PdfReport, JsonError> {
    let trailer = doc.trailer()?;
    let trailer = trailer.dict();
    let mut info = Vec::new();
    if let Some(value) = trailer.and_then(|t| t.get("/Info"))
        && let Some(Node::Dict(entries)) = doc.resolve(value)?
    {
        for (key, value) in &entries {
            let value = doc.resolve(value)?.unwrap_or_else(|| value.clone());
            info.push(InfoEntry {
                key: key.strip_prefix('/').unwrap_or(key).to_owned(),
                value: info_value(&value),
            });
        }
    }
    Ok(PdfReport {
        pdf_version: doc.pdf_version.clone(),
        page_count: doc.page_count,
        encrypted: doc.encrypted,
        needs_repair: judgement.needs_repair(),
        info,
        has_document_id: trailer.is_some_and(|t| t.contains_key("/ID")),
        has_xmp: findings.catalog_xmp,
        object_metadata_count: findings.metadata_keys - usize::from(findings.catalog_xmp),
        piece_info_count: findings.piece_info,
        thumbnail_count: findings.thumbnails,
        annotation_author_count: findings.annotation_authors,
        form_value_count: findings.form_values,
        is_signed: findings.signed,
        has_embedded_files: findings.embedded_files,
        has_javascript: findings.javascript,
        has_hidden_layers: findings.hidden_layers,
        has_pdfa_output_intent: findings.pdfa_intent,
    })
}

fn info_value(value: &Node) -> InfoValue {
    match value.as_text() {
        Some(text) if text.starts_with("u:") => InfoValue::Text {
            text: text[2..].to_owned(),
        },
        Some(text) if text.starts_with("b:") => InfoValue::Binary {
            bytes: (text.len() - 2) / 2,
        },
        _ => InfoValue::Other {
            raw: serde_json::to_string(value)
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect(),
        },
    }
}

/// The update for Strip: the trailer without `/Info` and with `ids` as its `/ID` (as `b:` hex), and every
/// object that holds one of [`STRIPPED_KEYS`] without them. Objects only those entries pointed to (the
/// XMP streams, the `/Info` dictionary, thumbnails) are then unreachable, so qpdf does not write them.
fn strip_update(doc: &PdfJson, ids: [&str; 2]) -> Result<Vec<u8>, JsonError> {
    let mut replacements = BTreeMap::new();
    for (key, raw) in &doc.objects {
        if key == "trailer" {
            continue;
        }
        if !STRIPPED_KEYS
            .iter()
            .any(|name| raw.get().contains(&format!("\"{name}\"")))
        {
            continue;
        }
        let mut object = PdfObject::parse(raw)?;
        if object.node_mut().remove_keys(&STRIPPED_KEYS) > 0 {
            replacements.insert(key.clone(), object);
        }
    }

    let mut trailer = doc.trailer()?;
    trailer.node_mut().remove_keys(&STRIPPED_KEYS);
    let dict = trailer
        .node_mut()
        .as_dict_mut()
        .ok_or(JsonError::Unexpected)?;
    dict.remove("/Info");
    dict.insert(
        "/ID".to_owned(),
        Node::Array(vec![
            Node::string(&format!("b:{}", ids[0]))?,
            Node::string(&format!("b:{}", ids[1]))?,
        ]),
    );
    // Without /Size the output would have none, and readers would have to rebuild its table.
    if !dict.contains_key("/Size") {
        dict.insert(
            "/Size".to_owned(),
            Node::number(&doc.max_object_id.saturating_add(1).to_string())?,
        );
    }
    replacements.insert("trailer".to_owned(), trailer);
    update_document(&doc.header, &replacements)
}

/// The catalog's Adobe extension (`/Extensions/ADBE`): its `/BaseVersion` (e.g. `1.7`) and
/// `/ExtensionLevel` text, when both are present and well formed.
fn adbe_extension(doc: &PdfJson) -> Result<Option<(String, String)>, JsonError> {
    let Some(catalog) = doc.catalog()? else {
        return Ok(None);
    };
    let Some(extensions) = catalog.dict().and_then(|d| d.get("/Extensions")) else {
        return Ok(None);
    };
    let Some(extensions) = doc.resolve(extensions)? else {
        return Ok(None);
    };
    let Some(adbe) = extensions.as_dict().and_then(|d| d.get("/ADBE")) else {
        return Ok(None);
    };
    let Some(Node::Dict(adbe)) = doc.resolve(adbe)? else {
        return Ok(None);
    };
    let version = adbe
        .get("/BaseVersion")
        .and_then(Node::as_text)
        .and_then(|name| name.strip_prefix('/').map(str::to_owned));
    let level = adbe
        .get("/ExtensionLevel")
        .and_then(Node::raw_text)
        .map(str::to_owned);
    Ok(match (version, level) {
        (Some(version), Some(level)) if parse_version(&version).is_some() && is_digits(&level) => {
            Some((version, level))
        }
        _ => None,
    })
}

/// qpdf rewrites `/Extensions/ADBE/BaseVersion` to the version it writes in the header, so when the base
/// version is newer than the header, the output must be raised to it (`docs/M4_PDF_SPIKE.md`).
fn min_version_arg(doc: &PdfJson) -> Result<Option<String>, JsonError> {
    let Some((version, level)) = adbe_extension(doc)? else {
        return Ok(None);
    };
    let newer = match (parse_version(&version), parse_version(&doc.pdf_version)) {
        (Some(base), Some(header)) => base > header,
        _ => false,
    };
    Ok(newer.then(|| format!("--min-version={version}.{level}")))
}

fn parse_version(text: &str) -> Option<(u32, u32)> {
    let (major, minor) = text.split_once('.')?;
    if !is_digits(major) || !is_digits(minor) || major.len() > 2 || minor.len() > 2 {
        return None;
    }
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.len() <= 9 && text.bytes().all(|b| b.is_ascii_digit())
}

fn random_hex(bytes: usize) -> Result<String, AppError> {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).map_err(|_| AppError::Internal)?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Overwrites the second `/ID` string qpdf wrote with `second_hex`, in place.
///
/// qpdf writes the ID as `/ID [<first><second>]` in lowercase hex. `first_hex` is a random value
/// MetaForge chose, so `<first_hex><` occurs exactly once in a correct output; anything else is refused.
fn replace_second_id(path: &Path, first_hex: &str, second_hex: &str) -> Result<(), AppError> {
    let needle = format!("<{first_hex}><");
    let failed = |_| AppError::VerificationFailed;
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(AppError::from)?;
    let found = find_all(&mut file, needle.as_bytes()).map_err(failed)?;
    let [position] = found.as_slice() else {
        return Err(AppError::VerificationFailed);
    };
    let start = position + needle.len() as u64;
    let mut old = vec![0u8; second_hex.len() + 1];
    file.seek(SeekFrom::Start(start)).map_err(failed)?;
    file.read_exact(&mut old).map_err(failed)?;
    let (hex, close) = old.split_at(second_hex.len());
    if close != b">"
        || !hex
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        return Err(AppError::VerificationFailed);
    }
    file.seek(SeekFrom::Start(start)).map_err(failed)?;
    file.write_all(second_hex.as_bytes()).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    Ok(())
}

/// Offsets of every occurrence of `needle` in `file` (stops after the second).
fn find_all(file: &mut File, needle: &[u8]) -> io::Result<Vec<u64>> {
    const CHUNK: usize = 1024 * 1024;
    let mut found = Vec::new();
    let mut window: Vec<u8> = Vec::with_capacity(CHUNK + needle.len());
    let mut window_start = 0u64;
    let mut chunk = vec![0u8; CHUNK];
    file.seek(SeekFrom::Start(0))?;
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        window.extend_from_slice(&chunk[..read]);
        let mut from = 0;
        while let Some(at) = window[from..]
            .windows(needle.len())
            .position(|candidate| candidate == needle)
        {
            found.push(window_start + (from + at) as u64);
            if found.len() > 1 {
                return Ok(found);
            }
            from += at + 1;
        }
        // Keep the tail, which may hold the start of a match that the next chunk completes.
        let keep = window.len().min(needle.len().saturating_sub(1));
        let drop_len = window.len() - keep;
        window.drain(..drop_len);
        window_start += drop_len as u64;
    }
    Ok(found)
}

/// Whether two files hold the same bytes.
fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0u8; 1024 * 1024], vec![0u8; 1024 * 1024]);
    loop {
        let read = a.read(&mut left)?;
        if read == 0 {
            return Ok(b.read(&mut right[..1])? == 0);
        }
        b.read_exact(&mut right[..read])?;
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::value::RawValue;

    fn temp_file(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("metaforge-pdf-unit-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn replaces_only_a_unique_second_id() {
        let first = "a1".repeat(16);
        let second = "c3".repeat(16);
        let body = format!(
            "%PDF-1.7\ntrailer << /Size 3 /ID [<{first}><{}>] >>\n",
            "0f".repeat(16)
        );
        let path = temp_file("id", body.as_bytes());
        replace_second_id(&path, &first, &second).unwrap();
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, body.replace(&"0f".repeat(16), &second));

        // Twice, or not at all: refused, file untouched.
        let twice = format!("{body}{body}");
        std::fs::write(&path, &twice).unwrap();
        assert_eq!(
            replace_second_id(&path, &first, &second),
            Err(AppError::VerificationFailed)
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), twice);
        assert_eq!(
            replace_second_id(&path, &"bb".repeat(16), &second),
            Err(AppError::VerificationFailed)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn finds_matches_across_chunk_boundaries() {
        let mut bytes = vec![b'x'; 1024 * 1024 - 3];
        bytes.extend_from_slice(b"<needle>");
        bytes.extend_from_slice(&[b'y'; 100]);
        let path = temp_file("chunks", &bytes);
        let mut file = File::open(&path).unwrap();
        assert_eq!(
            find_all(&mut file, b"<needle>").unwrap(),
            vec![(1024 * 1024 - 3) as u64]
        );
        let _ = std::fs::remove_file(&path);
    }

    fn doc(objects: &str, pdf_version: &str) -> PdfJson {
        let text = format!(
            r#"{{"version":2,"pages":[{{}}],"encrypt":{{"encrypted":false}},
               "qpdf":[{{"jsonversion":2,"pdfversion":"{pdf_version}","maxobjectid":9}},{{{objects}}}]}}"#
        );
        PdfJson::parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn strip_update_replaces_only_objects_with_stripped_keys() {
        let doc = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"2 0 R","/Metadata":"5 0 R"}},
               "obj:2 0 R":{"value":{"/Type":"/Pages","/Kids":["3 0 R"],"/Count":1}},
               "obj:3 0 R":{"value":{"/Type":"/Page","/MediaBox":[0,0,612.50,792],"/Thumb":"6 0 R","/PieceInfo":{"/A":{"/LastModified":"u:D:2020"}}}},
               "obj:7 0 R":{"stream":{"dict":{"/Subtype":"/Image","/Metadata":"8 0 R","/Length":1}}},
               "trailer":{"value":{"/Root":"1 0 R","/Info":"9 0 R","/ID":["b:00","b:11"]}}"#,
            "1.7",
        );
        let ids = ["a".repeat(32), "b".repeat(32)];
        let update = strip_update(&doc, [&ids[0], &ids[1]]).unwrap();
        let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
        let objects = update["qpdf"][1].as_object().unwrap();
        let mut keys: Vec<&str> = objects.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["obj:1 0 R", "obj:3 0 R", "obj:7 0 R", "trailer"]);
        assert!(objects["obj:1 0 R"]["value"].get("/Metadata").is_none());
        assert!(objects["obj:3 0 R"]["value"].get("/Thumb").is_none());
        assert!(objects["obj:3 0 R"]["value"].get("/PieceInfo").is_none());
        assert!(
            objects["obj:7 0 R"]["stream"]["dict"]
                .get("/Metadata")
                .is_none()
        );
        let trailer = &objects["trailer"]["value"];
        assert!(trailer.get("/Info").is_none());
        assert_eq!(trailer["/Size"], 10);
        assert_eq!(trailer["/ID"][0], format!("b:{}", ids[0]));
        // Number text survives exactly (checked on the bytes: serde_json::Value would round it).
        let exact = strip_update(&doc, [&ids[0], &ids[1]]).unwrap();
        assert!(String::from_utf8(exact).unwrap().contains("612.50"));
    }

    #[test]
    fn raises_the_minimum_version_only_for_a_newer_adobe_base_version() {
        let with_adbe = |header: &str, base: &str| {
            doc(
                &format!(
                    r#""obj:1 0 R":{{"value":{{"/Type":"/Catalog","/Extensions":{{"/ADBE":{{"/BaseVersion":"/{base}","/ExtensionLevel":3}}}}}}}},
                       "trailer":{{"value":{{"/Root":"1 0 R","/Size":2}}}}"#
                ),
                header,
            )
        };
        assert_eq!(
            min_version_arg(&with_adbe("1.6", "1.7")).unwrap(),
            Some("--min-version=1.7.3".to_owned())
        );
        assert_eq!(min_version_arg(&with_adbe("1.7", "1.7")).unwrap(), None);
        assert_eq!(min_version_arg(&with_adbe("2.0", "1.7")).unwrap(), None);
        assert_eq!(min_version_arg(&with_adbe("1.6", "x.7")).unwrap(), None);
    }

    #[test]
    fn decodes_info_values() {
        let leaf = |text: &str| Node::Leaf(RawValue::from_string(text.to_owned()).unwrap());
        assert_eq!(
            info_value(&leaf(r#""u:Jane Example""#)),
            InfoValue::Text {
                text: "Jane Example".to_owned()
            }
        );
        assert_eq!(
            info_value(&leaf(r#""b:00ff10""#)),
            InfoValue::Binary { bytes: 3 }
        );
        assert_eq!(
            info_value(&leaf(r#""/True""#)),
            InfoValue::Other {
                raw: r#""/True""#.to_owned()
            }
        );
    }
}
