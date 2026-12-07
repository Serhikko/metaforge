//! PDF engine (M4): inspection, Strip and Edit through the bundled qpdf (ADR-008 outcome, PLAN §5.2).
//!
//! qpdf is both reader and writer. Its JSON is the engine's view of a file (lopdf is not used by the app:
//! the spike found it rounds real numbers, and qpdf keeps the parsing of untrusted files out of MetaForge's
//! own process). The flow for a save:
//!
//! 1. The original is read through the verified handle into a private copy (never by path), after the
//!    size cap and the magic-byte router (which also refuses ZIP+PDF polyglots).
//! 2. qpdf's JSON of the copy is read. Encrypted files, and files qpdf had to repair or guess at
//!    (see [`qpdf::judge`]), are refused. Only the objects the file uses (those the trailer leads to)
//!    are scanned; qpdf does not write the others.
//! 3. The change is an `--update-from-json` document built from that JSON. Strip empties, where it can,
//!    the object a metadata entry points to (qpdf then leaves the entry out); otherwise it replaces the
//!    object holding the entry whole, with all other values' text kept exactly. Edit ([`edit`]) replaces
//!    the `/Info` dictionary and the document's XMP packet. qpdf's JSON shows text strings decoded (`u:`)
//!    and would write them back in its own encoding, so a file whose rewritten objects (other than the
//!    `/Info` Edit writes, and the comments Strip anonymises, see [`comments`]) still hold such text is
//!    refused rather than changed. A file that packs objects into object streams is changed through a
//!    copy qpdf writes without them ([`unpack`]).
//! 4. qpdf rewrites the file with `--stream-data=preserve` (stream bytes copied unchanged, only objects
//!    reachable from the trailer, one revision; objects packed again into object streams when the
//!    original packed them) into a private output, and the `/ID` strings are made random (Edit may keep
//!    the first).
//! 5. The output must pass `qpdf --check` and a structural re-read, the change's own checks, a search of its
//!    decoded strings and streams for the values the change removed ([`residue`]) and a reading by
//!    ExifTool's PDF reader ([`crosscheck`]); only then is it copied into a staged file beside the
//!    original, compared byte for byte, and committed by the safe-replace pipeline.

mod comments;
mod crosscheck;
pub mod edit;
pub mod json;
pub mod qpdf;
mod residue;
pub mod service;
pub mod xmp;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use crate::engines::timestamps::precision::TimestampProducer;
use crate::engines::timestamps::rules::{InternalTimestampEntry, TimestampKind};
use crate::engines::timestamps::typed_time::TypedTime;
use crate::error::AppError;
use crate::prepared::{CheckedChange, DiffValue, SaveDiff, commit_checked};
use crate::registry::{FileId, FileRegistry};
use crate::router::{RouteDecision, route_reader};
use crate::safety::replace::{ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps};
use crate::safety::staging::{PrivateTempFile, StagingJournal, check_free_space};
pub use edit::{PdfEditRequest, prepare_pdf_edit, save_pdf_edit};
use json::{JsonError, Node, PdfJson, PdfObject, is_reference, update_document};
pub use qpdf::Qpdf;
use qpdf::{Judgement, judge, only_inherited_warnings};

/// Largest PDF the engine opens (ADR-016), refused as [`AppError::PdfTooLarge`], whose message names it.
/// The size alone costs little memory: qpdf streams the data it copies. A save needs free space of four
/// times the file's size, and takes longer the more its pictures and text decode to: `qpdf --check`
/// decodes every picture, JPEG ones too (a 1 GiB file of JPEG pictures took 93 s to check, so a save's
/// qpdf runs get more time on larger files, [`Qpdf::for_file_of`]); the checks of the changed copy have
/// limits of their own ([`AppError::CheckLimitReached`]).
pub const MAX_PDF_BYTES: u64 = 512 * 1024 * 1024;
/// Most JSON the engine reads from qpdf (about 200 bytes per object, so roughly 300,000 objects).
const MAX_JSON_BYTES: usize = 64 * 1024 * 1024;
/// Most standard output read from a qpdf run that is not a JSON read.
const SMALL_OUTPUT_BYTES: usize = 1024 * 1024;
/// Length in bytes of each `/ID` string MetaForge writes (the length PDF writers commonly use).
const ID_BYTES: usize = 16;

/// Most `/Info` entries a report lists, and most characters shown of each entry's name and text. Real
/// files stay far below these; a crafted file cannot make a report huge.
const MAX_INFO_ENTRIES: usize = 64;
const MAX_INFO_KEY_CHARS: usize = 128;
const MAX_INFO_TEXT_CHARS: usize = 4096;
/// Most form fields a scan reads, and how deeply they may nest. Real forms stay far below both; a file
/// beyond them is refused rather than read for a long time.
const MAX_FORM_FIELDS: usize = 100_000;
const MAX_FIELD_DEPTH: usize = 32;

/// Dictionary entries Strip removes wherever they appear: XMP packets, application private data with
/// its modification date, and page thumbnails. Strip also removes the entries of [`is_producer_entry`].
pub const STRIPPED_KEYS: [&str; 4] = ["/Metadata", "/PieceInfo", "/LastModified", "/Thumb"];
/// What an entry pdfTeX writes starts with (`/PTEX.FileName`, `/PTEX.InfoDict`...).
const PTEX_PREFIX: &str = "/PTEX.";
/// The entries Strip removes ([`STRIPPED_KEYS`] and those of [`is_producer_entry`]) as qpdf's JSON writes
/// them (quoted; for pdfTeX's, the start of the name).
const STRIPPED_TOKENS: [&str; 7] = [
    "\"/Metadata\"",
    "\"/PieceInfo\"",
    "\"/LastModified\"",
    "\"/Thumb\"",
    "\"/PTEX.",
    "\"/CreatorInfo\"",
    "\"/Info\"",
];

/// Text that marks an object as worth opening up during a scan (quoted, as qpdf's JSON writes names).
const SCANNED_TOKENS: [&str; 20] = [
    "\"/Metadata\"",
    "\"/PieceInfo\"",
    "\"/LastModified\"",
    "\"/Thumb\"",
    "\"/PTEX.",
    "\"/CreatorInfo\"",
    "\"/Info\"",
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
    "\"/Popup\"",
    "\"/M\"",
    "\"/CreationDate\"",
];
/// Text that marks an object as possibly holding a comment with an author or a date
/// ([`comments::needs_anonymising`]).
const COMMENT_TOKENS: [&str; 4] = ["\"/T\"", "\"/Popup\"", "\"/M\"", "\"/CreationDate\""];

/// Why Strip refuses a file whose rewritten objects hold text qpdf would not write back byte for byte.
const INEXACT_TEXT: &str =
    "This PDF stores some text in a way MetaForge cannot rewrite exactly, so it was not changed.";
/// Why Strip refuses a file whose Adobe extension names an older PDF version than the file's own:
/// qpdf would rewrite the extension to the newer version.
const INCONSISTENT_VERSION: &str = "This PDF's version details contradict each other in a way MetaForge cannot keep exactly, so it was not changed.";

/// What a PDF carries, for display and for deciding how Strip may proceed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfReport {
    pub pdf_version: String,
    pub page_count: usize,
    pub encrypted: bool,
    /// qpdf had to repair or guess at part of the file while reading it. Such files are shown but not
    /// saved: the copy would hold qpdf's reading of the damage, not what the file says.
    pub needs_repair: bool,
    /// The document information dictionary (`/Info`): author, title, producer, dates... At most
    /// 64 entries are listed.
    pub info: Vec<InfoEntry>,
    /// How many `/Info` entries were not listed.
    pub info_omitted: usize,
    /// The file carries a file identifier (`/ID`), which can link copies of a document.
    pub has_document_id: bool,
    /// The document-level XMP metadata packet.
    pub has_xmp: bool,
    /// XMP packets attached to other parts (pages, images, fonts...).
    pub object_metadata_count: usize,
    /// Private data left by the applications that edited the file (`/PieceInfo`).
    pub piece_info_count: usize,
    pub thumbnail_count: usize,
    /// Dictionaries in which the programs that made the file keep details outside `/Info`: about the PDFs
    /// pdfTeX included, the documents Acrobat merged, and the program that made each layer
    /// ([`is_producer_entry`]).
    pub producer_info_count: usize,
    /// Comments that carry an author name (other than the "Author" an anonymising Strip writes).
    pub annotation_author_count: usize,
    /// Form fields that hold a filled-in value.
    pub form_value_count: usize,
    pub is_signed: bool,
    pub has_embedded_files: bool,
    pub has_javascript: bool,
    pub has_hidden_layers: bool,
    /// The file declares a PDF/A (archival) output intent.
    pub has_pdfa_output_intent: bool,
    /// Objects the file holds but nothing in it uses (often left over from earlier edits). They are not
    /// scanned above, and a saved copy does not keep them.
    pub unused_object_count: usize,
    /// The document information is stored in a dictionary that another part of the file also uses (such as
    /// a form's settings or a page's drawing settings) and that holds nothing but values, so Strip can
    /// either remove only the information from it or empty it ([`SharedInfo`]).
    pub info_shared: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoEntry {
    /// The entry's name without the leading slash, e.g. `Author` (at most 128 characters).
    pub key: String,
    pub value: InfoValue,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InfoValue {
    /// Text, at most 4,096 characters of it; `truncated` says whether there was more.
    Text { text: String, truncated: bool },
    /// A string qpdf could not decode as text.
    Binary { bytes: usize },
    /// Anything else (a name, number or date in an unusual form), as qpdf wrote it.
    Other { raw: String },
}

/// The PDF's own dates, for the timestamp report (layer 1): the document information's creation and
/// modification dates, when they are dates.
pub fn internal_timestamps(report: &PdfReport) -> Vec<InternalTimestampEntry> {
    report
        .info
        .iter()
        .filter_map(|entry| {
            let kind = match entry.key.as_str() {
                "CreationDate" => TimestampKind::Created,
                "ModDate" => TimestampKind::Modified,
                _ => return None,
            };
            let InfoValue::Text { text, .. } = &entry.value else {
                return None;
            };
            Some(InternalTimestampEntry {
                group: "Document information".to_owned(),
                tag: entry.key.clone(),
                kind,
                producer: TimestampProducer::Pdf,
                value: parse_pdf_date(text)?,
                writable: true,
            })
        })
        .collect()
}

/// A PDF date (ISO 32000-1, 7.9.4): `D:YYYYMMDDHHmmSSOHH'mm'`, where the time and the zone may be left
/// out. A date without its day, or that is not a date at all, is `None`. Without a zone it is a time of
/// no zone; `Z` (whatever follows it) is UTC.
pub fn parse_pdf_date(text: &str) -> Option<TypedTime> {
    let text = text.trim();
    let body = text.strip_prefix("D:").unwrap_or(text);
    let digits_end = body
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(body.len());
    let digits = &body[..digits_end];
    if !(8..=14).contains(&digits.len()) || !digits.len().is_multiple_of(2) {
        return None;
    }
    let part = |start: usize| digits.get(start..start + 2).unwrap_or("00");
    let mut iso = format!(
        "{}-{}-{}T{}:{}:{}",
        &digits[0..4],
        part(4),
        part(6),
        part(8),
        part(10),
        part(12)
    );
    let zone = &body[digits_end..];
    if zone.starts_with('Z') {
        iso.push('Z');
    } else if let Some(sign) = zone.chars().next().filter(|c| matches!(c, '+' | '-')) {
        let rest = zone[1..].trim_end_matches('\'');
        let (hours, minutes) = rest.split_once('\'').unwrap_or((rest, "00"));
        let two_digits = |s: &str| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit());
        if !two_digits(hours) || !two_digits(minutes) {
            return None;
        }
        iso.push_str(&format!("{sign}{hours}:{minutes}"));
    } else if !zone.is_empty() {
        return None;
    }
    TypedTime::parse_iso(&iso).ok()
}

/// Options for [`save_pdf_strip`]. The first two are off, and document information that another part of
/// the file also uses is removed from it without emptying it, unless the request says otherwise.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PdfStripRequest {
    /// Must be `true` to strip a digitally signed PDF: the copy's signature will no longer be valid.
    pub allow_breaking_signature: bool,
    /// Keep comments but replace each one's author with "Author" and remove its dates (PLAN §5.2).
    pub anonymise_comment_authors: bool,
    /// What to do with document information that another part of the file also uses
    /// ([`PdfReport::info_shared`]).
    pub shared_info: SharedInfo,
}

/// What Strip does with a document information dictionary that another part of the file also uses, such
/// as a form's settings or a page's drawing settings (decided by the project owner on 2026-12-07,
/// ADR-018). Edit refuses such a file whatever this says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SharedInfo {
    /// Remove the document information from the dictionary ([`is_info_entry`]) and keep the rest, so the
    /// other part keeps working.
    #[default]
    KeepOtherUse,
    /// Empty the dictionary, as Strip does when nothing else uses it: every entry pointing to it goes too,
    /// so the other part may stop working or look different. Only a dictionary that holds nothing but
    /// values ([`is_info_dict`]) is emptied; another loses only its information, as with
    /// [`SharedInfo::KeepOtherUse`].
    EmptyAll,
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
    save_checked(
        qpdf,
        journal,
        registry,
        id,
        mode,
        final_os_times,
        allow_cloud_recall,
        |qpdf, input| strip_private(qpdf, input, request),
    )
}

/// Strip's work and checks, as [`save_pdf_strip`] does them, without saving: the checked copy stays in
/// the private folder, with the values it changes, until it is committed (two-phase saves, PLAN M6).
pub fn prepare_pdf_strip(
    qpdf: &Qpdf,
    registry: &FileRegistry,
    id: FileId,
    request: &PdfStripRequest,
    allow_cloud_recall: bool,
) -> Result<CheckedChange, AppError> {
    prepare_checked(
        qpdf,
        registry,
        id,
        allow_cloud_recall,
        true,
        |qpdf, input| strip_private(qpdf, input, request),
    )
}

/// The work every PDF change shares before it is saved: the verified original is copied into a private
/// file and `work` turns that copy into a checked output (with a qpdf runner whose deadlines fit the
/// file's size, [`Qpdf::for_file_of`]). With `diff`, the values the change alters are read from both
/// files ([`pdf_diff`]).
fn prepare_checked(
    qpdf: &Qpdf,
    registry: &FileRegistry,
    id: FileId,
    allow_cloud_recall: bool,
    diff: bool,
    work: impl FnOnce(&Qpdf, &PrivateTempFile) -> Result<Checked, AppError>,
) -> Result<CheckedChange, AppError> {
    // Every copy is read back by ExifTool before it is saved ([`crosscheck`]): without it, nothing is done.
    qpdf.exiftool().ok_or(AppError::PdfToolUnavailable)?;
    let mut verified_input = registry.open_verified(id, allow_cloud_recall)?;
    let size = verified_input.snapshot.size;
    let input = copy_to_private(qpdf, &mut verified_input.file, size)?;
    let runner = qpdf.for_file_of(size);
    let checked = work(&runner, &input)?;
    let diff = if diff {
        pdf_diff(&runner, &input, &checked.output)?
    } else {
        SaveDiff::default()
    };
    Ok(CheckedChange {
        id,
        original: verified_input.path,
        snapshot: verified_input.snapshot,
        output: checked.output,
        notes: checked.notes,
        diff,
    })
}

/// The save every PDF change shares: [`prepare_checked`], then [`commit_checked`], which copies the
/// output into a staged file beside the original, compares it byte for byte and commits it. The outcome's
/// warnings end with the notes `work` returned.
#[allow(clippy::too_many_arguments)]
fn save_checked(
    qpdf: &Qpdf,
    journal: &Arc<StagingJournal>,
    registry: &FileRegistry,
    id: FileId,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
    allow_cloud_recall: bool,
    work: impl FnOnce(&Qpdf, &PrivateTempFile) -> Result<Checked, AppError>,
) -> Result<ReplaceOutcome, SaveError> {
    let change = prepare_checked(qpdf, registry, id, allow_cloud_recall, false, work)?;
    commit_checked(
        &change,
        journal,
        registry,
        mode,
        final_os_times,
        &AtomicBool::new(false),
    )
}

/// Sections of a PDF change's diff.
const DIFF_INFO: &str = "Document information";
const DIFF_XMP: &str = "XMP (document)";
const DIFF_FILE: &str = "File";
const DIFF_OTHER: &str = "Other metadata";

/// The values a PDF change alters, read from the private copy of the original and from the checked
/// output as inspection reads them: the document information, the fields of the document's XMP packet, the
/// file identifier, and how many of each other kind of metadata the file holds.
fn pdf_diff(
    qpdf: &Qpdf,
    input: &PrivateTempFile,
    output: &PrivateTempFile,
) -> Result<SaveDiff, AppError> {
    Ok(SaveDiff::compare(
        &pdf_values(qpdf, input)?,
        &pdf_values(qpdf, output)?,
    ))
}

fn pdf_values(qpdf: &Qpdf, file: &PrivateTempFile) -> Result<Vec<DiffValue>, AppError> {
    let (doc, judgement) = read_json(qpdf, file)?;
    let findings = scan(&doc).map_err(json_error)?;
    let report = report(&doc, &findings, judgement).map_err(json_error)?;
    let mut values: Vec<DiffValue> = report
        .info
        .iter()
        .map(|entry| {
            let text = match &entry.value {
                InfoValue::Text {
                    text,
                    truncated: false,
                } => text.clone(),
                InfoValue::Text {
                    text,
                    truncated: true,
                } => format!("{text}..."),
                InfoValue::Binary { bytes } => format!("({bytes} bytes that are not text)"),
                InfoValue::Other { raw } => raw.clone(),
            };
            DiffValue::new(DIFF_INFO, entry.key.as_str(), text)
        })
        .collect();
    if report.info_omitted > 0 {
        values.push(DiffValue::new(
            DIFF_INFO,
            "Entries not listed",
            report.info_omitted.to_string(),
        ));
    }
    if let Some(reference) = document_packet_reference(&doc).map_err(json_error)? {
        match edit::show_stream(qpdf, file, &reference)?.and_then(|bytes| xmp::read_packet(&bytes))
        {
            Some(packet) => {
                for (field, texts) in &packet.fields {
                    for text in texts {
                        values.push(DiffValue::new(DIFF_XMP, field.info_key(), text.as_str()));
                    }
                }
                if let Some(pdfa) = &packet.pdfa {
                    let mut text = format!("part {}", pdfa.part);
                    if let Some(conformance) = &pdfa.conformance {
                        text.push_str(&format!(", conformance {conformance}"));
                    }
                    values.push(DiffValue::new(DIFF_XMP, "PDF/A identification", text));
                }
                if packet.pdfua {
                    values.push(DiffValue::new(DIFF_XMP, "PDF/UA identification", "present"));
                }
            }
            None => values.push(DiffValue::new(
                DIFF_XMP,
                "Packet",
                "present, but MetaForge cannot read it",
            )),
        }
    }
    let trailer = doc.trailer().map_err(json_error)?;
    if let Some(ids) = trailer
        .dict()
        .and_then(|t| t.get("/ID"))
        .and_then(Node::as_array)
    {
        for (index, id) in ids.iter().enumerate() {
            let name = match index {
                0 => "Identifier, first string",
                _ => "Identifier, second string",
            };
            // qpdf gives bytes as `b:` and hex digits, text as `u:` and the text.
            let text = id.as_text().map(|text| match text.strip_prefix("b:") {
                Some(hex) => hex.to_owned(),
                None => text.strip_prefix("u:").unwrap_or(&text).to_owned(),
            });
            values.push(DiffValue::new(DIFF_FILE, name, text.unwrap_or_default()));
        }
    }
    for (name, count) in [
        ("XMP packets of other parts", report.object_metadata_count),
        ("Application data (PieceInfo)", report.piece_info_count),
        ("Page thumbnails", report.thumbnail_count),
        (
            "Producers' details outside the document information",
            report.producer_info_count,
        ),
        (
            "Comments that carry an author's name",
            report.annotation_author_count,
        ),
        ("Objects nothing uses", report.unused_object_count),
    ] {
        if count > 0 {
            values.push(DiffValue::new(DIFF_OTHER, name, count.to_string()));
        }
    }
    Ok(values)
}

/// A checked output in the private folder, and what to tell the user about it.
struct Checked {
    output: PrivateTempFile,
    notes: Vec<String>,
}

/// qpdf's JSON of a private copy that may be changed: not encrypted (a plain write keeps encryption, and
/// MetaForge does not change encrypted files at all), nothing qpdf had to repair or guess at, and not
/// signed unless the caller accepts that the signature breaks. Returns the JSON and a scan of it.
fn read_changeable(
    qpdf: &Qpdf,
    input: &PrivateTempFile,
    allow_breaking_signature: bool,
) -> Result<(PdfJson, Findings), AppError> {
    let (doc, judgement) = read_json(qpdf, input)?;
    if doc.encrypted {
        return Err(AppError::PdfEncrypted);
    }
    if judgement.needs_repair() {
        return Err(AppError::PdfDamaged);
    }
    let findings = scan(&doc).map_err(json_error)?;
    if findings.signed && !allow_breaking_signature {
        return Err(AppError::PdfSigned);
    }
    Ok((doc, findings))
}

fn strip_private(
    qpdf: &Qpdf,
    input: &PrivateTempFile,
    request: &PdfStripRequest,
) -> Result<Checked, AppError> {
    let (doc, findings) = read_changeable(qpdf, input, request.allow_breaking_signature)?;
    let min_version = min_version_arg(&doc)?;

    let first_id = random_id()?;
    let placeholder_id = random_id()?;
    let anonymise = request.anonymise_comment_authors;
    let unpacked = unpack(qpdf, input, &doc)?;
    let (source, source_doc) = match &unpacked {
        Some(unpacked) => (&unpacked.file, &unpacked.doc),
        None => (input, &doc),
    };
    let update = strip_update(
        source_doc,
        [&first_id, &placeholder_id],
        anonymise,
        request.shared_info,
    )?;
    let (output, second_id) = write_update(
        qpdf,
        source,
        &update,
        min_version.as_deref(),
        &first_id,
        unpacked.is_some(),
    )?;
    drop(unpacked);

    let (written, verified) = verify_written(qpdf, input, &output, &doc, [&first_id, &second_id])?;
    let kept = &verified.kept;
    let has_info = written
        .trailer()
        .ok()
        .and_then(|trailer| trailer.dict().map(|d| d.contains_key("/Info")));
    if kept.metadata_keys
        + kept.piece_info
        + kept.last_modified
        + kept.thumbnails
        + kept.producer_info
        != 0
        || has_info != Some(false)
    {
        return Err(AppError::VerificationFailed);
    }
    let mentions = if anonymise {
        if kept.annotation_authors + kept.annotation_dates != 0
            || !comments::same_comment_texts(&doc, &written)
                .map_err(|_| AppError::VerificationFailed)?
        {
            return Err(AppError::VerificationFailed);
        }
        Some(comments::author_mentions(&doc, &written).map_err(|_| AppError::VerificationFailed)?)
    } else {
        None
    };

    // Check 5: the values Strip removed, searched for in the copy's decoded strings and streams. Entries
    // kept in a document information dictionary another part of the file also uses were not removed.
    let packet = match document_packet_reference(&doc).map_err(json_error)? {
        Some(reference) => {
            edit::show_stream(qpdf, input, &reference)?.and_then(|bytes| xmp::read_packet(&bytes))
        }
        None => None,
    };
    let shared = shared_info_of(&doc).map_err(json_error)?;
    let shared_kept = shared
        .as_ref()
        .filter(|shared| !shared.emptied_by(request.shared_info));
    let kept_info_keys = match shared_kept {
        Some(shared) => crosscheck::info_keys(&doc)
            .map_err(json_error)?
            .difference(&shared.info_keys)
            .cloned()
            .collect(),
        None => BTreeSet::new(),
    };
    let removed = residue::strip_removed(&doc, packet.as_ref(), anonymise, &kept_info_keys)
        .map_err(json_error)?;
    let found = residue::search(
        qpdf,
        &output,
        &written,
        &removed,
        &residue::Policy::Strip { anonymise },
    )?;
    // Check 6: ExifTool reads none of the document information and no XMP.
    let info_keys = crosscheck::info_keys(&doc).map_err(json_error)?;
    crosscheck::confirm_strip(&crosscheck::read(qpdf, &output, input)?, &info_keys)?;

    let shared = shared.map(|shared| {
        if shared.emptied_by(request.shared_info) {
            SharedOutcome::Emptied
        } else {
            SharedOutcome::Kept {
                removed_any: !shared.info_keys.is_empty(),
            }
        }
    });
    Ok(Checked {
        output,
        notes: strip_notes(&findings, &verified, shared, mentions, found),
    })
}

/// What Strip did with a document information dictionary that another part of the file also uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SharedOutcome {
    /// It was kept, with its information removed when it had any.
    Kept { removed_any: bool },
    /// It was emptied, with everything stored in it ([`SharedInfo::EmptyAll`]).
    Emptied,
}

/// The `"N G R"` of the catalog's XMP stream in `doc`, when it has one.
fn document_packet_reference(doc: &PdfJson) -> Result<Option<String>, JsonError> {
    let Some(catalog) = doc.catalog()? else {
        return Ok(None);
    };
    let Some(reference) = catalog
        .dict()
        .and_then(|d| d.get("/Metadata"))
        .and_then(Node::as_text)
        .filter(|text| is_reference(text))
    else {
        return Ok(None);
    };
    Ok(match doc.object(&reference).transpose()? {
        Some(object) if object.is_stream() => Some(reference),
        _ => None,
    })
}

/// A copy of a private input that qpdf wrote without object streams, and qpdf's JSON of it.
struct Unpacked {
    file: PrivateTempFile,
    doc: PdfJson,
}

/// When `input` (whose JSON is `doc`) packs objects into object streams, a copy of it without them
/// ([`Unpacked`]); otherwise `None`.
///
/// qpdf 12.4.2 can lose an object an `--update-from-json` replaces when the object sits in an object
/// stream it has not read yet: reading that stream later (to write the file, or for another of its
/// objects) puts back every object of the stream as the file has it. A change to such a file is
/// therefore made to this copy, whose objects all stand on their own, and the output packs its objects
/// again ([`write_update`]). The copy is checked like the original: read cleanly, unencrypted, with the
/// same pages, and without object streams.
fn unpack(
    qpdf: &Qpdf,
    input: &PrivateTempFile,
    doc: &PdfJson,
) -> Result<Option<Unpacked>, AppError> {
    if !has_object_streams(doc).map_err(json_error)? {
        return Ok(None);
    }
    let (file, writer) = PrivateTempFile::create(qpdf.private_dir(), "pdf-unpacked")?;
    drop(writer);
    let ran = qpdf.run(
        &[
            "--object-streams=disable",
            "--stream-data=preserve",
            input.name(),
            file.name(),
        ],
        SMALL_OUTPUT_BYTES,
    )?;
    if judge(&ran, &[input.name(), file.name()])?.needs_repair() {
        return Err(AppError::PdfDamaged);
    }
    let (unpacked, judgement) = read_json(qpdf, &file)?;
    if judgement.needs_repair()
        || unpacked.encrypted
        || unpacked.page_count != doc.page_count
        || has_object_streams(&unpacked).map_err(json_error)?
    {
        return Err(AppError::VerificationFailed);
    }
    Ok(Some(Unpacked {
        file,
        doc: unpacked,
    }))
}

/// Whether the file packs objects into object streams: qpdf's JSON lists each such stream
/// (`/Type /ObjStm`) among the objects.
fn has_object_streams(doc: &PdfJson) -> Result<bool, JsonError> {
    for raw in doc.objects.values() {
        if !raw.get().contains("\"/ObjStm\"") {
            continue;
        }
        if let PdfObject::Stream { dict } = PdfObject::parse(raw)?
            && dict
                .as_dict()
                .and_then(|d| d.get("/Type"))
                .is_some_and(|t| t.is_name("/ObjStm"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Writes `update` over the private copy `input` with qpdf (stream bytes copied unchanged, only the
/// objects the trailer leads to, one revision) into a new private output, and gives the output a random
/// second `/ID` string. `first_id` is the first `/ID` string the update's trailer gives, as lowercase hex.
/// With `pack`, the output packs its objects into object streams (the original did, see [`unpack`]).
/// Returns the output and its second `/ID` string.
fn write_update(
    qpdf: &Qpdf,
    input: &PrivateTempFile,
    update: &[u8],
    min_version: Option<&str>,
    first_id: &str,
    pack: bool,
) -> Result<(PrivateTempFile, String), AppError> {
    let (update_file, mut writer) = PrivateTempFile::create(qpdf.private_dir(), "pdf-update")?;
    writer.write_all(update).map_err(AppError::from)?;
    drop(writer);
    let (output, writer) = PrivateTempFile::create(qpdf.private_dir(), "pdf-output")?;
    drop(writer);

    let update_arg = format!("--update-from-json={}", update_file.name());
    // PDF/A requires an end of line before `endstream`; qpdf adds one outside each stream's `/Length`, so
    // stream data is unchanged.
    let mut args = vec![
        update_arg.as_str(),
        "--stream-data=preserve",
        "--newline-before-endstream",
        "--deterministic-id",
    ];
    if let Some(arg) = min_version {
        args.push(arg);
    }
    if pack {
        args.push("--object-streams=generate");
    }
    args.extend([input.name(), output.name()]);
    let ran = qpdf.run(&args, SMALL_OUTPUT_BYTES)?;
    if judge(&ran, &[input.name(), output.name(), update_file.name()])?.needs_repair() {
        return Err(AppError::PdfDamaged);
    }
    drop(update_file);

    // qpdf keeps the first /ID string it is given and, with --deterministic-id, derives the second from
    // the written bytes; it is replaced with random bytes of the same length, which moves no offset.
    let second_id = random_id()?;
    replace_second_id(output.path(), first_id, &second_id)?;
    Ok((output, second_id))
}

/// What [`verify_written`] found in a checked output.
struct Verified {
    /// What the output still carries.
    kept: Findings,
    /// `qpdf --check` reported problems in content the save copied unchanged, which it reports for the
    /// original too ([`only_inherited_warnings`]).
    inherited_damage: bool,
}

/// The checks every output passes before anything is written beside the original: qpdf finds no problem
/// in it that it does not also find in the original, it reads cleanly, unencrypted, with the same number
/// of pages, its `/ID` is exactly `ids`, and its Adobe extension level is as it was. Returns the output's
/// JSON for the change's own checks.
fn verify_written(
    qpdf: &Qpdf,
    input: &PrivateTempFile,
    output: &PrivateTempFile,
    input_doc: &PdfJson,
    ids: [&str; 2],
) -> Result<(PdfJson, Verified), AppError> {
    let failed = |_| AppError::VerificationFailed;
    let checked = qpdf.run(&["--check", output.name()], SMALL_OUTPUT_BYTES)?;
    let mut inherited_damage = false;
    // `judge` refuses first: errors (exit 2), a failed allocation or another exit code never reach the
    // comparison with the original.
    if judge(&checked, &[output.name()])
        .map_err(failed)?
        .needs_repair()
    {
        // The original is checked only now, so a clean output costs no second check.
        let original = qpdf.run(&["--check", input.name()], SMALL_OUTPUT_BYTES)?;
        if !only_inherited_warnings(&checked, output.name(), &original, input.name()) {
            return Err(AppError::VerificationFailed);
        }
        inherited_damage = true;
    }
    let (doc, judgement) = read_json(qpdf, output).map_err(failed)?;
    if judgement.needs_repair() || doc.encrypted || doc.page_count != input_doc.page_count {
        return Err(AppError::VerificationFailed);
    }
    let findings = scan(&doc).map_err(|_| AppError::VerificationFailed)?;
    let trailer = doc.trailer().map_err(|_| AppError::VerificationFailed)?;
    let id_strings = trailer
        .dict()
        .and_then(|d| d.get("/ID"))
        .and_then(Node::as_array)
        .map(<[Node]>::len);
    if id_strings != Some(2) {
        return Err(AppError::VerificationFailed);
    }
    // The /ID is checked on the bytes, as qpdf writes it: its JSON may show random bytes as text.
    let written_id = format!("<{}><{}>", ids[0], ids[1]);
    let mut written = File::open(output.path()).map_err(AppError::from)?;
    let found =
        find_all(&mut written, written_id.as_bytes()).map_err(|_| AppError::VerificationFailed)?;
    if found.len() != 1 {
        return Err(AppError::VerificationFailed);
    }
    let adbe_before = adbe_extension(input_doc).map_err(|_| AppError::VerificationFailed)?;
    let adbe_after = adbe_extension(&doc).map_err(|_| AppError::VerificationFailed)?;
    if adbe_before.map(|(version, _)| version) != adbe_after.map(|(version, _)| version) {
        return Err(AppError::VerificationFailed);
    }
    Ok((
        doc,
        Verified {
            kept: findings,
            inherited_damage,
        },
    ))
}

/// Sentences for the user about what Strip left in place or changed beyond metadata: `input` is what the
/// original carried, `verified` what the check of the cleaned copy found. `shared` is what Strip did with
/// a document information dictionary another part of the file also uses, if there was one. `mentions` is
/// `None` unless comments were anonymised, then how many comments still give an author's name in their
/// text ([`comments::author_mentions`]). `found` are the places the search of the copy found removed
/// values in ([`residue::search`]).
fn strip_notes(
    input: &Findings,
    verified: &Verified,
    shared: Option<SharedOutcome>,
    mentions: Option<usize>,
    found: Vec<String>,
) -> Vec<String> {
    let kept = &verified.kept;
    let mut notes = Vec::new();
    if verified.inherited_damage {
        notes.push(
            "Some content in this PDF (such as a picture or a page's drawing) was already damaged in the original; it was copied unchanged."
                .to_owned(),
        );
    }
    match shared {
        Some(SharedOutcome::Kept { removed_any: true }) => notes.push(
            "This PDF stored its document information in a place another part of the file also uses (such as a form's settings). The information was removed from it and the rest kept, so that part still works."
                .to_owned(),
        ),
        Some(SharedOutcome::Emptied) => notes.push(
            "This PDF stored its document information in a place another part of the file also uses (such as a form's settings). As chosen, everything stored there was removed, so that part may no longer work or may look different."
                .to_owned(),
        ),
        Some(SharedOutcome::Kept { removed_any: false }) | None => {}
    }
    if kept.signed {
        notes
            .push("The digital signature in this PDF is not valid in the cleaned copy.".to_owned());
    }
    if input.pdfa_intent && input.catalog_xmp {
        notes.push(
            "This PDF was marked as an archival PDF (PDF/A) in the metadata that was removed, so the cleaned copy no longer claims to be one."
                .to_owned(),
        );
    }
    if mentions.is_some() && input.annotation_authors + input.annotation_dates > 0 {
        notes.push(format!(
            "The comments in this PDF were kept, with \"{}\" as their author and without dates. How comments are drawn was not changed, so a stamp that shows a name or a date still shows it.",
            comments::ANONYMISED_AUTHOR
        ));
    }
    if let Some(mentions) = mentions.filter(|mentions| *mentions > 0) {
        notes.push(format!(
            "{mentions} comment(s) in this PDF still give a comment author's name in their text, which was kept as written."
        ));
    }
    if kept.annotation_authors > 0 {
        notes.push(format!(
            "{} comment(s) in this PDF still carry their author's name; anonymising comment authors replaces it with \"{}\".",
            kept.annotation_authors,
            comments::ANONYMISED_AUTHOR
        ));
    }
    if kept.form_values > 0 {
        notes.push(format!(
            "{} form field(s) in this PDF still hold the values filled in.",
            kept.form_values
        ));
    }
    if kept.embedded_files {
        notes.push(
            "Files attached to this PDF were kept unchanged, including any metadata inside them."
                .to_owned(),
        );
    }
    if kept.javascript {
        notes.push("Scripts in this PDF were kept unchanged.".to_owned());
    }
    if kept.hidden_layers {
        notes.push(
            "This PDF has hidden layers, which were kept unchanged and may hold content that is not shown."
                .to_owned(),
        );
    }
    notes.extend(found);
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
    check_size(size)?;
    match route_reader(reader)? {
        RouteDecision::Pdf => {}
        _ => {
            return Err(AppError::UnsupportedFormat(
                "This file is not a PDF.".to_owned(),
            ));
        }
    }
    // The copy, a copy of it without object streams ([`unpack`]), qpdf's output and its JSON may all live
    // in the private folder at once.
    check_free_space(qpdf.private_dir(), size.saturating_mul(4))?;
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

/// Refuses a PDF larger than [`MAX_PDF_BYTES`].
fn check_size(size: u64) -> Result<(), AppError> {
    if size > MAX_PDF_BYTES {
        return Err(AppError::PdfTooLarge);
    }
    Ok(())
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
        // qpdf finished and its run was accepted (a stopped run, a run out of memory or an output over the
        // cap fails earlier), so JSON that cannot be parsed comes from the file: qpdf copies some valid PDF numbers, such as
        // `+.5`, into its JSON as they are, which is not valid JSON.
        JsonError::Malformed(_) => AppError::PdfDamaged,
        JsonError::Unexpected => AppError::PdfToolFailed,
    }
}

/// The `"N G R"` the trailer's `/Info` points to, when it points to an object.
fn info_target(doc: &PdfJson) -> Result<Option<String>, JsonError> {
    Ok(doc
        .trailer()?
        .dict()
        .and_then(|d| d.get("/Info"))
        .and_then(Node::as_text)
        .filter(|text| is_reference(text)))
}

/// The keys (`"obj:N G R"`) of every object the trailer leads to: the objects qpdf writes. The others are
/// left over from earlier edits or never used; a scan ignores them and a save drops them.
fn reachable(doc: &PdfJson) -> BTreeSet<&str> {
    let mut queued = BTreeSet::new();
    let mut pending = Vec::new();
    if let Some(trailer) = doc.objects.get("trailer") {
        for reference in json::references(trailer.get()) {
            if queued.insert(reference) {
                pending.push(reference);
            }
        }
    }
    let mut found = BTreeSet::new();
    while let Some(reference) = pending.pop() {
        let Some((key, raw)) = doc.objects.get_key_value(&format!("obj:{reference}")) else {
            continue;
        };
        found.insert(key.as_str());
        for next in json::references(raw.get()) {
            if queued.insert(next) {
                pending.push(next);
            }
        }
    }
    found
}

/// How often each object (`"N G R"`) is pointed to from the objects qpdf writes: those in `reachable`, and
/// the trailer.
fn pointer_counts<'a>(doc: &'a PdfJson, reachable: &BTreeSet<&'a str>) -> BTreeMap<&'a str, usize> {
    let mut pointers: BTreeMap<&str, usize> = BTreeMap::new();
    for key in reachable.iter().copied().chain(["trailer"]) {
        if let Some(raw) = doc.objects.get(key) {
            for reference in json::references(raw.get()) {
                *pointers.entry(reference).or_default() += 1;
            }
        }
    }
    pointers
}

/// What a scan of every used object found.
#[derive(Clone, Debug, Default)]
struct Findings {
    catalog_xmp: bool,
    metadata_keys: usize,
    piece_info: usize,
    last_modified: usize,
    thumbnails: usize,
    /// Dictionaries holding an entry of [`is_producer_entry`].
    producer_info: usize,
    signed: bool,
    javascript: bool,
    embedded_files: bool,
    pdfa_intent: bool,
    /// Comments that name an author ([`comments::names_author`]).
    annotation_authors: usize,
    /// Comments that carry a date ([`comments::is_dated_comment`]).
    annotation_dates: usize,
    form_values: usize,
    hidden_layers: bool,
    unused_objects: usize,
}

fn scan(doc: &PdfJson) -> Result<Findings, JsonError> {
    let reachable = reachable(doc);
    // The document information is reported on its own, and pdfTeX's version in it goes with it.
    let info_object = info_target(doc)?.map(|target| format!("obj:{target}"));
    let mut findings = Findings {
        // Every object but the trailer that the trailer does not lead to.
        unused_objects: doc.objects.len().saturating_sub(reachable.len() + 1),
        ..Findings::default()
    };
    for key in &reachable {
        let Some(raw) = doc.objects.get(*key) else {
            continue;
        };
        if !SCANNED_TOKENS.iter().any(|token| raw.get().contains(token)) {
            continue;
        }
        let object = PdfObject::parse(raw)?;
        let in_info = info_object.as_deref() == Some(*key);
        object
            .node()
            .for_each_dict(&mut |dict| visit(dict, in_info, &mut findings));
    }
    let Some(catalog) = doc.catalog()? else {
        return Ok(findings);
    };
    let Some(catalog) = catalog.dict() else {
        return Ok(findings);
    };
    findings.catalog_xmp = catalog.contains_key("/Metadata");
    // Signatures that certify the document or enable features in Adobe Reader (/DocMDP, /UR3).
    if let Some(permissions) = catalog.get("/Perms")
        && let Some(Node::Dict(permissions)) = doc.resolve(permissions)?
    {
        findings.signed |= !permissions.is_empty();
    }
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
    walk_fields(doc, catalog, &mut findings)?;
    Ok(findings)
}

/// Counts what `dict` holds into `findings`; `in_info` says it is (in) the document information.
fn visit(dict: &BTreeMap<String, Node>, in_info: bool, findings: &mut Findings) {
    let name_is = |key: &str, name: &str| dict.get(key).is_some_and(|v| v.is_name(name));
    findings.metadata_keys += usize::from(dict.contains_key("/Metadata"));
    findings.piece_info += usize::from(dict.contains_key("/PieceInfo"));
    findings.last_modified += usize::from(dict.contains_key("/LastModified"));
    findings.thumbnails += usize::from(dict.contains_key("/Thumb"));
    findings.producer_info +=
        usize::from(!in_info && dict.keys().any(|key| is_producer_entry(dict, key)));
    let signature_dict = (name_is("/Type", "/Sig") || name_is("/Type", "/DocTimeStamp"))
        && dict.contains_key("/Contents");
    // A signature field with a value. Fields that inherit their type are found by `walk_fields`.
    let signed_field = name_is("/FT", "/Sig")
        && dict
            .get("/V")
            .is_some_and(|value| value.raw_text() != Some("null"));
    findings.signed |= signature_dict || signed_field;
    findings.javascript |= name_is("/S", "/JavaScript")
        || dict.contains_key("/JS")
        || dict.contains_key("/JavaScript");
    findings.embedded_files |= name_is("/Type", "/EmbeddedFile")
        || dict.contains_key("/EmbeddedFiles")
        || dict.contains_key("/EF");
    findings.pdfa_intent |= name_is("/S", "/GTS_PDFA1");
    findings.annotation_authors += usize::from(comments::names_author(dict));
    findings.annotation_dates += usize::from(comments::is_dated_comment(dict));
}

/// Walks the form's field tree (`/AcroForm /Fields`, then each field's `/Kids`). A field's type (`/FT`)
/// may be set on a parent field and inherited, so it is carried down. Counts fields that hold a value;
/// a signature field that holds one means the document is signed.
fn walk_fields(
    doc: &PdfJson,
    catalog: &BTreeMap<String, Node>,
    findings: &mut Findings,
) -> Result<(), JsonError> {
    let Some(form) = catalog.get("/AcroForm") else {
        return Ok(());
    };
    let Some(Node::Dict(form)) = doc.resolve(form)? else {
        return Ok(());
    };
    let Some(fields) = form.get("/Fields") else {
        return Ok(());
    };
    let Some(Node::Array(fields)) = doc.resolve(fields)? else {
        return Ok(());
    };
    let mut pending: Vec<(Node, Option<String>, usize)> = fields
        .into_iter()
        .rev()
        .map(|field| (field, None, 0))
        .collect();
    let mut seen = BTreeSet::new();
    let mut read = 0usize;
    while let Some((field, inherited_type, depth)) = pending.pop() {
        read += 1;
        if read > MAX_FORM_FIELDS || depth > MAX_FIELD_DEPTH {
            return Err(JsonError::TooDeep);
        }
        // A field reached twice (a loop in a crafted file) is read once.
        if let Some(reference) = field.as_text().filter(|text| is_reference(text))
            && !seen.insert(reference)
        {
            continue;
        }
        let Some(Node::Dict(dict)) = doc.resolve(&field)? else {
            continue;
        };
        let field_type = dict.get("/FT").and_then(Node::as_text).or(inherited_type);
        if let Some(value) = dict.get("/V")
            && has_value(doc, value)?
        {
            match field_type.as_deref() {
                Some("/Sig") => findings.signed = true,
                Some(_) => findings.form_values += 1,
                None => {}
            }
        }
        if let Some(kids) = dict.get("/Kids")
            && let Some(Node::Array(kids)) = doc.resolve(kids)?
        {
            for kid in kids.into_iter().rev() {
                pending.push((kid, field_type.clone(), depth + 1));
            }
        }
    }
    Ok(())
}

/// Whether a field value holds something: not null, not an empty string or list, and not a reference to
/// an object the file does not have.
fn has_value(doc: &PdfJson, value: &Node) -> Result<bool, JsonError> {
    Ok(match doc.resolve(value)? {
        None => false,
        Some(Node::Leaf(raw)) => !matches!(raw.get(), "null" | "\"u:\"" | "\"b:\""),
        Some(Node::Array(items)) => !items.is_empty(),
        Some(Node::Dict(_)) => true,
    })
}

fn report(
    doc: &PdfJson,
    findings: &Findings,
    judgement: Judgement,
) -> Result<PdfReport, JsonError> {
    let trailer = doc.trailer()?;
    let trailer = trailer.dict();
    let (info, info_omitted) = match trailer.and_then(|t| t.get("/Info")) {
        Some(info) => info_entries(doc, info)?,
        None => (Vec::new(), 0),
    };
    Ok(PdfReport {
        pdf_version: doc.pdf_version.clone(),
        page_count: doc.page_count,
        encrypted: doc.encrypted,
        needs_repair: judgement.needs_repair(),
        info,
        info_omitted,
        has_document_id: trailer.is_some_and(|t| t.contains_key("/ID")),
        has_xmp: findings.catalog_xmp,
        object_metadata_count: findings
            .metadata_keys
            .saturating_sub(usize::from(findings.catalog_xmp)),
        piece_info_count: findings.piece_info,
        thumbnail_count: findings.thumbnails,
        producer_info_count: findings.producer_info,
        annotation_author_count: findings.annotation_authors,
        form_value_count: findings.form_values,
        is_signed: findings.signed,
        has_embedded_files: findings.embedded_files,
        has_javascript: findings.javascript,
        has_hidden_layers: findings.hidden_layers,
        has_pdfa_output_intent: findings.pdfa_intent,
        unused_object_count: findings.unused_objects,
        info_shared: shared_info_of(doc)?.is_some_and(|shared| shared.may_empty),
    })
}

/// The first [`MAX_INFO_ENTRIES`] entries of the `/Info` dictionary, and how many more it has. An `/Info`
/// pointing to some other part of the document ([`typed_as_other_part`]) holds no document information,
/// as Strip and Edit treat it too.
fn info_entries(doc: &PdfJson, info: &Node) -> Result<(Vec<InfoEntry>, usize), JsonError> {
    let Some(Node::Dict(entries)) = doc.resolve(info)? else {
        return Ok((Vec::new(), 0));
    };
    if typed_as_other_part(doc, &entries)? {
        return Ok((Vec::new(), 0));
    }
    // Several entries may point to one (possibly large) object; it is read once.
    let mut decoded: BTreeMap<String, InfoValue> = BTreeMap::new();
    let mut listed = Vec::new();
    for (key, value) in entries.iter().take(MAX_INFO_ENTRIES) {
        let value = match value.as_text().filter(|text| is_reference(text)) {
            Some(reference) => {
                if let Some(known) = decoded.get(&reference) {
                    known.clone()
                } else {
                    let resolved = doc.resolve(value)?.unwrap_or_else(|| value.clone());
                    let fresh = info_value(&resolved);
                    decoded.insert(reference, fresh.clone());
                    fresh
                }
            }
            None => info_value(value),
        };
        listed.push(InfoEntry {
            key: key
                .strip_prefix('/')
                .unwrap_or(key)
                .chars()
                .take(MAX_INFO_KEY_CHARS)
                .collect(),
            value,
        });
    }
    Ok((listed, entries.len().saturating_sub(MAX_INFO_ENTRIES)))
}

fn info_value(value: &Node) -> InfoValue {
    match value.as_text() {
        Some(text) if text.starts_with("u:") => {
            let mut chars = text[2..].chars();
            let shown: String = chars.by_ref().take(MAX_INFO_TEXT_CHARS).collect();
            InfoValue::Text {
                text: shown,
                truncated: chars.next().is_some(),
            }
        }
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

/// The update for Strip.
///
/// For each entry Strip removes ([`STRIPPED_KEYS`] and those of [`is_producer_entry`]) in an object the
/// file uses, the object the entry points to is emptied (replaced with null; qpdf then leaves out every
/// entry that points to it) when it is what the entry says ([`may_empty`]). Otherwise, or when the entry
/// holds its value directly, the object holding the entry is replaced whole without the entries. The
/// trailer loses `/Info` and gets `ids` as its `/ID` (as `b:` hex). The dictionary `/Info` pointed to is
/// also emptied when it is plainly one ([`is_info_dict`]), unless another part of the file also uses it
/// ([`shared_info_in`]): then it loses only its information ([`is_info_entry`]), unless `shared_info`
/// says to empty it and it may be.
///
/// Emptying rather than rewriting keeps most objects out of the update: qpdf's JSON shows text strings
/// decoded (`u:`), and an object sent back with such text would be written in qpdf's encoding of it, not
/// with the file's bytes. If a rewritten object still holds text, the file is refused ([`INEXACT_TEXT`]).
///
/// With `anonymise`, every object holding a comment that names its author or carries a date is rewritten
/// too, with its comments anonymised and the text of its annotations written as bytes
/// ([`comments::anonymise`]); one that still holds other text is refused
/// ([`comments::INEXACT_COMMENT_TEXT`]).
fn strip_update(
    doc: &PdfJson,
    ids: [&str; 2],
    anonymise: bool,
    shared_info: SharedInfo,
) -> Result<Vec<u8>, AppError> {
    let reachable = reachable(doc);
    // How often each object is pointed to from the objects qpdf will write...
    let pointers = pointer_counts(doc, &reachable);
    // A document information dictionary another part of the file also uses, unless it is to be emptied.
    let kept_info = shared_info_in(doc, &reachable, &pointers)
        .map_err(json_error)?
        .filter(|shared| !shared.emptied_by(shared_info));
    // ...and how often by each stripped entry; with the entries each object holds.
    let mut keyed: BTreeMap<(&str, String), usize> = BTreeMap::new();
    // The trailer's /Info goes too, so a structure element's /Info pointing to the same dictionary is
    // still the only other entry that does.
    let info_target = info_target(doc).map_err(json_error)?;
    if let Some(target) = &info_target {
        *keyed.entry(("/Info", target.clone())).or_default() += 1;
    }
    let info_object = info_target.as_ref().map(|target| format!("obj:{target}"));
    let mut holders = Vec::new();
    for key in &reachable {
        let Some(raw) = doc.objects.get(*key) else {
            continue;
        };
        if !STRIPPED_TOKENS
            .iter()
            .any(|token| raw.get().contains(token))
        {
            continue;
        }
        let object = PdfObject::parse(raw).map_err(json_error)?;
        // The document information goes with the trailer's /Info (emptied below, or no longer used), so
        // pdfTeX's version in it is no reason to rewrite it; one another part also uses is kept, and loses
        // such entries as any other object does.
        let in_info = info_object.as_deref() == Some(*key) && kept_info.is_none();
        let mut entries: Vec<(&str, Option<String>)> = Vec::new();
        object.node().for_each_dict(&mut |dict| {
            for (entry, value) in dict {
                if let Some(name) = stripped_as(dict, entry)
                    && !(in_info && is_producer_entry(dict, entry))
                {
                    entries.push((name, value.as_text().filter(|text| is_reference(text))));
                }
            }
        });
        for (name, target) in &entries {
            if let Some(target) = target {
                *keyed.entry((*name, target.clone())).or_default() += 1;
            }
        }
        if !entries.is_empty() {
            holders.push((*key, object, entries));
        }
    }

    let mut emptied = BTreeSet::new();
    let mut replacements = BTreeMap::new();
    for (key, mut object, entries) in holders {
        let mut rewrite = false;
        for (name, target) in entries {
            let Some(target) = target else {
                rewrite = true;
                continue;
            };
            // A reference to an object the file does not have reads as null: qpdf writes no entry for it.
            let Some(found) = doc.object(&target).transpose().map_err(json_error)? else {
                continue;
            };
            let only_this_entry =
                keyed.get(&(name, target.clone())) == pointers.get(target.as_str());
            if may_empty(name, &found, only_this_entry) {
                emptied.insert(target);
            } else {
                rewrite = true;
            }
        }
        if rewrite {
            object.node_mut().remove_entries(&strips);
            replacements.insert(key.to_owned(), object);
        }
    }

    if anonymise {
        for key in &reachable {
            let Some(raw) = doc.objects.get(*key) else {
                continue;
            };
            if !COMMENT_TOKENS.iter().any(|token| raw.get().contains(token)) {
                continue;
            }
            // An object rewritten above is anonymised too, so the text of comments it holds is written
            // as bytes even when they need no other change.
            let (mut object, rewritten) = match replacements.remove(*key) {
                Some(object) => (object, true),
                None => (PdfObject::parse(raw).map_err(json_error)?, false),
            };
            if rewritten || comments::needs_anonymising(object.node()) {
                // An object Strip rewrites anyway is refused as Strip refuses it; one rewritten only to
                // anonymise its comments, with a sentence saying Strip may work without that.
                comments::anonymise(object.node_mut()).map_err(|error| match error {
                    AppError::UnsupportedFormat(_) if rewritten => {
                        AppError::UnsupportedFormat(INEXACT_TEXT.to_owned())
                    }
                    other => other,
                })?;
                if !rewritten && holds_text(object.node()) {
                    return Err(AppError::UnsupportedFormat(
                        comments::INEXACT_COMMENT_TEXT.to_owned(),
                    ));
                }
                replacements.insert((*key).to_owned(), object);
            }
        }
    }

    match &kept_info {
        // Kept: it loses its information, after any change made above.
        Some(shared) if !shared.info_keys.is_empty() => {
            let key = format!("obj:{}", shared.target);
            let mut object = match replacements.remove(&key) {
                Some(object) => object,
                None => doc
                    .object(&shared.target)
                    .transpose()
                    .map_err(json_error)?
                    .ok_or(AppError::PdfToolFailed)?,
            };
            object
                .node_mut()
                .as_dict_mut()
                .ok_or(AppError::PdfToolFailed)?
                .retain(|entry, _| !shared.info_keys.contains(entry));
            replacements.insert(key, object);
        }
        Some(_) => {}
        None => {
            if let Some(target) = info_target
                && let Some(info) = doc.object(&target).transpose().map_err(json_error)?
                && is_info_dict(&info)
            {
                emptied.insert(target);
            }
        }
    }
    let mut trailer = doc.trailer().map_err(json_error)?;
    // An emptied object replaces any rewrite of it.
    for target in emptied {
        replacements.insert(
            format!("obj:{target}"),
            PdfObject::Value(Node::null().map_err(json_error)?),
        );
    }

    trailer.node_mut().remove_entries(&strips);
    let dict = trailer
        .node_mut()
        .as_dict_mut()
        .ok_or(AppError::PdfToolFailed)?;
    dict.remove("/Info");
    dict.insert(
        "/ID".to_owned(),
        Node::Array(vec![
            Node::string(&format!("b:{}", ids[0])).map_err(json_error)?,
            Node::string(&format!("b:{}", ids[1])).map_err(json_error)?,
        ]),
    );
    // Without /Size the output would have none, and readers would have to rebuild its table.
    if !dict.contains_key("/Size") {
        dict.insert(
            "/Size".to_owned(),
            Node::number(&doc.max_object_id.saturating_add(1).to_string()).map_err(json_error)?,
        );
    }
    replacements.insert("trailer".to_owned(), trailer);

    if replacements
        .values()
        .any(|object| holds_text(object.node()))
    {
        return Err(AppError::UnsupportedFormat(INEXACT_TEXT.to_owned()));
    }
    update_document(&doc.header, &replacements).map_err(json_error)
}

/// Whether the object a stripped entry points to may be emptied instead of rewriting the object holding
/// the entry. An XMP stream always may (it is metadata wherever else it is used). Thumbnails, private
/// application data, modification dates and the dictionaries [`is_producer_entry`] entries point to may
/// only when nothing but such entries points to them (`only_this_entry`) and they have the expected form,
/// so a crafted entry cannot empty, say, a page; those dictionaries must hold only values
/// ([`is_info_dict`]). `name` is as [`stripped_as`] gives it: pdfTeX's entries other than
/// `/PTEX.InfoDict` hold their values directly, so their holder is always rewritten.
fn may_empty(name: &str, target: &PdfObject, only_this_entry: bool) -> bool {
    match name {
        "/Metadata" => is_xmp_stream(target),
        "/Thumb" => only_this_entry && matches!(target, PdfObject::Stream { .. }),
        "/PieceInfo" => only_this_entry && matches!(target, PdfObject::Value(Node::Dict(_))),
        "/LastModified" => {
            only_this_entry
                && matches!(target, PdfObject::Value(leaf @ Node::Leaf(_))
                    if leaf.as_text().is_some_and(|text| text.starts_with("u:") || text.starts_with("b:")))
        }
        "/PTEX.InfoDict" | "/Info" | "/CreatorInfo" => only_this_entry && is_info_dict(target),
        _ => false,
    }
}

/// Whether Strip removes the entry `key` of `dict`: one of [`STRIPPED_KEYS`] or of [`is_producer_entry`].
pub(super) fn strips(dict: &BTreeMap<String, Node>, key: &str) -> bool {
    stripped_as(dict, key).is_some()
}

/// For an entry Strip removes, the name [`may_empty`] goes by: the entry's own, or [`PTEX_PREFIX`] for
/// pdfTeX's entries other than `/PTEX.InfoDict`. `None` for an entry Strip keeps.
fn stripped_as(dict: &BTreeMap<String, Node>, key: &str) -> Option<&'static str> {
    if let Some(name) = STRIPPED_KEYS.into_iter().find(|name| *name == key) {
        return Some(name);
    }
    if !is_producer_entry(dict, key) {
        return None;
    }
    Some(match key {
        "/PTEX.InfoDict" => "/PTEX.InfoDict",
        "/CreatorInfo" => "/CreatorInfo",
        "/Info" => "/Info",
        _ => PTEX_PREFIX,
    })
}

/// Whether `key` of `dict` is an entry in which a program that made the file keeps details of its own
/// outside `/Info` (ADR-017), which Strip removes along with [`STRIPPED_KEYS`]:
/// - every entry pdfTeX writes (`/PTEX.…`): on each PDF it includes, the file's name (which can hold a
///   folder path), the page and a copy of the file's document information (`/PTEX.InfoDict`); and in the
///   document information, its own and such copies, pdfTeX's version;
/// - the document information Acrobat keeps on the structure elements of the documents it merges (`/Info`
///   on a `/Part` or `/Document` element, [`is_structure_element`]);
/// - the program that made a layer (`/CreatorInfo`, in the layer's `/Usage`).
fn is_producer_entry(dict: &BTreeMap<String, Node>, key: &str) -> bool {
    key.starts_with(PTEX_PREFIX)
        || key == "/CreatorInfo"
        || (key == "/Info" && is_structure_element(dict))
}

/// A structure element of a tagged PDF: typed `/StructElem`, or with what the specification requires of
/// one, a structure type (`/S`, a name) and a parent (`/P`, a reference).
fn is_structure_element(dict: &BTreeMap<String, Node>) -> bool {
    dict.get("/Type")
        .is_some_and(|kind| kind.is_name("/StructElem"))
        || (dict
            .get("/S")
            .and_then(Node::as_text)
            .is_some_and(|kind| kind.starts_with('/'))
            && dict
                .get("/P")
                .and_then(Node::as_text)
                .is_some_and(|parent| is_reference(&parent)))
}

/// Whether a value holds a decoded text string (`u:`) anywhere inside it.
fn holds_text(node: &Node) -> bool {
    match node {
        Node::Dict(dict) => dict.values().any(holds_text),
        Node::Array(items) => items.iter().any(holds_text),
        Node::Leaf(raw) => raw.get().starts_with("\"u:"),
    }
}

/// Whether a dictionary the trailer's `/Info` points to is some other part of the document (the page
/// tree, for example): its `/Type`, followed when it is held in another object, names another part
/// ([`names_other_part`]). A `/Type` held as text, such as `(Article)`, or pointing to an object the file
/// does not have (which reads as no entry), is an entry of the document information like any other.
fn typed_as_other_part(doc: &PdfJson, dict: &BTreeMap<String, Node>) -> Result<bool, JsonError> {
    let Some(kind) = dict.get("/Type") else {
        return Ok(false);
    };
    Ok(doc.resolve(kind)?.as_ref().is_some_and(names_other_part))
}

/// A `/Type` value that makes a dictionary some other part of the document than its information: a name
/// other than `/Info`.
fn names_other_part(kind: &Node) -> bool {
    kind.as_text()
        .is_some_and(|text| text.starts_with('/') && text != "/Info")
}

/// A document information dictionary: a plain dictionary (not a stream), not typed as some other part of
/// the document ([`names_other_part`]), whose values are all held directly (strings, names, numbers), as
/// `/Info` values usually are.
fn is_info_dict(object: &PdfObject) -> bool {
    match object {
        PdfObject::Value(Node::Dict(dict)) => {
            !dict.get("/Type").is_some_and(names_other_part)
                && dict.values().all(|value| {
                    matches!(value, Node::Leaf(_))
                        && !value.as_text().is_some_and(|text| is_reference(&text))
                })
        }
        _ => false,
    }
}

/// A document information dictionary that another part of the file also uses (ADR-018).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SharedDict {
    /// The `"N G R"` the trailer's `/Info` points to.
    target: String,
    /// It holds nothing but values ([`is_info_dict`]), so it may be emptied ([`SharedInfo::EmptyAll`]).
    may_empty: bool,
    /// Its entries that are document information ([`is_info_entry`]): what Strip removes when it keeps
    /// the dictionary.
    info_keys: BTreeSet<String>,
}

impl SharedDict {
    /// Whether Strip empties the dictionary when the request says `choice`.
    fn emptied_by(&self, choice: SharedInfo) -> bool {
        self.may_empty && choice == SharedInfo::EmptyAll
    }
}

/// [`shared_info_in`] for a whole document.
fn shared_info_of(doc: &PdfJson) -> Result<Option<SharedDict>, JsonError> {
    let reachable = reachable(doc);
    let pointers = pointer_counts(doc, &reachable);
    shared_info_in(doc, &reachable, &pointers)
}

/// The document information dictionary of `doc` when another part of the file also uses it: a dictionary
/// the trailer's `/Info` points to, not typed as some other part of the document ([`typed_as_other_part`]),
/// that more entries point to than the trailer's `/Info` and the `/Info` of structure elements (which
/// Strip removes too, [`is_producer_entry`]). `reachable` and `pointers` are as [`reachable`] and
/// [`pointer_counts`] give them.
fn shared_info_in(
    doc: &PdfJson,
    reachable: &BTreeSet<&str>,
    pointers: &BTreeMap<&str, usize>,
) -> Result<Option<SharedDict>, JsonError> {
    let Some(target) = info_target(doc)? else {
        return Ok(None);
    };
    let Some(object) = doc.object(&target).transpose()? else {
        return Ok(None);
    };
    let PdfObject::Value(Node::Dict(dict)) = &object else {
        return Ok(None);
    };
    if typed_as_other_part(doc, dict)? {
        return Ok(None);
    }
    // The trailer's /Info, and the /Info of each structure element pointing to the same dictionary.
    let mut info_uses = 1;
    for key in reachable {
        let Some(raw) = doc.objects.get(*key) else {
            continue;
        };
        if !raw.get().contains("\"/Info\"") {
            continue;
        }
        PdfObject::parse(raw)?.node().for_each_dict(&mut |entries| {
            if is_producer_entry(entries, "/Info")
                && entries.get("/Info").and_then(Node::as_text).as_deref() == Some(target.as_str())
            {
                info_uses += 1;
            }
        });
    }
    if pointers.get(target.as_str()).copied().unwrap_or(0) <= info_uses {
        return Ok(None);
    }
    let mut info_keys = BTreeSet::new();
    for (key, value) in dict {
        if is_info_entry(doc, dict, key, value)? {
            info_keys.insert(key.clone());
        }
    }
    Ok(Some(SharedDict {
        may_empty: is_info_dict(&object),
        target,
        info_keys,
    }))
}

/// Whether the entry `key` (holding `value`) of a document information dictionary `dict` that another part
/// of the file also uses is document information, which Strip removes from it: a standard entry
/// ([`xmp::Field`]), one of [`is_producer_entry`], or any other that holds a string, as the PDF
/// specification has document information hold. A form's default appearance (`/DA`) is a string the form
/// uses, and is kept.
fn is_info_entry(
    doc: &PdfJson,
    dict: &BTreeMap<String, Node>,
    key: &str,
    value: &Node,
) -> Result<bool, JsonError> {
    if xmp::Field::from_info_key(key).is_some() || is_producer_entry(dict, key) {
        return Ok(true);
    }
    if key == "/DA" {
        return Ok(false);
    }
    Ok(doc
        .resolve(value)?
        .as_ref()
        .and_then(Node::as_text)
        .is_some_and(|text| text.starts_with("u:") || text.starts_with("b:")))
}

/// An XMP metadata stream: `/Type /Metadata` or `/Subtype /XML`.
fn is_xmp_stream(object: &PdfObject) -> bool {
    match object {
        PdfObject::Stream { dict } | PdfObject::StreamData { dict, .. } => {
            dict.as_dict().is_some_and(|d| {
                d.get("/Type").is_some_and(|t| t.is_name("/Metadata"))
                    || d.get("/Subtype").is_some_and(|t| t.is_name("/XML"))
            })
        }
        PdfObject::Value(_) => false,
    }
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

/// qpdf rewrites `/Extensions/ADBE/BaseVersion` to the version it writes in the header. When the base
/// version is newer than the header, the output is raised to it (`docs/M4_PDF_SPIKE.md`); when it is
/// older, qpdf would change it, so the file is refused.
fn min_version_arg(doc: &PdfJson) -> Result<Option<String>, AppError> {
    let Some((version, level)) = adbe_extension(doc).map_err(json_error)? else {
        return Ok(None);
    };
    match (parse_version(&version), parse_version(&doc.pdf_version)) {
        (Some(base), Some(header)) if base > header => {
            Ok(Some(format!("--min-version={version}.{level}")))
        }
        (Some(base), Some(header)) if base < header => {
            Err(AppError::UnsupportedFormat(INCONSISTENT_VERSION.to_owned()))
        }
        _ => Ok(None),
    }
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

/// A random `/ID` string as lowercase hex. Its first byte is below `0xEF`, so it never begins like a text
/// string's byte-order mark (`FE FF`, `FF FE`, `EF BB BF`) and no reader takes it for text.
fn random_id() -> Result<String, AppError> {
    let mut bytes = [0u8; ID_BYTES];
    // Each draw passes with probability 239/256, so 64 draws all failing means the source is broken.
    for _ in 0..64 {
        getrandom::fill(&mut bytes).map_err(|_| AppError::Internal)?;
        if bytes[0] < 0xEF {
            return Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect());
        }
    }
    Err(AppError::Internal)
}

/// Overwrites the second `/ID` string qpdf wrote with `second_hex`, in place.
///
/// qpdf writes the ID as `/ID [<first><second>]` in lowercase hex, and writes no other `><` between two
/// strings outside stream data, which it copies unchanged. When `first_hex` is a random value MetaForge
/// chose, `<first_hex><` occurs exactly once in a correct output; anything else is refused
/// ([`AppError::VerificationFailed`]). An original first string that Edit keeps may also occur in copied
/// stream data (an older copy of the same document); Edit then writes the copy again with a new one.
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::value::RawValue;

    #[test]
    fn pdf_dates_are_read_with_their_zone_or_without_one() {
        let iso = |text: &str| parse_pdf_date(text).map(TypedTime::to_iso_string);
        assert_eq!(
            iso("D:20200630081530Z"),
            Some("2020-06-30T08:15:30Z".to_owned())
        );
        assert_eq!(
            iso("D:20200630081530Z00'00'"),
            Some("2020-06-30T08:15:30Z".to_owned())
        );
        assert_eq!(
            iso("D:20200630081530-05'30'"),
            Some("2020-06-30T08:15:30-05:30".to_owned())
        );
        assert_eq!(
            iso("D:20200630081530+02'00"),
            Some("2020-06-30T08:15:30+02:00".to_owned())
        );
        assert_eq!(
            iso("D:20200630081530+02"),
            Some("2020-06-30T08:15:30+02:00".to_owned())
        );
        assert_eq!(
            iso("D:20200630081530"),
            Some("2020-06-30T08:15:30".to_owned())
        );
        assert_eq!(iso("20200630"), Some("2020-06-30T00:00:00".to_owned()));
        assert_eq!(iso("D:2020063008"), Some("2020-06-30T08:00:00".to_owned()));
        // Without a day, with an odd number of digits, impossible or not a date at all.
        for text in [
            "D:202006",
            "D:2020063",
            "D:20201332",
            "D:20200630081530X",
            "D:20200630081530+5'00'",
            "yesterday",
            "",
        ] {
            assert_eq!(parse_pdf_date(text), None, "{text}");
        }

        let entry = |key: &str, text: &str| InfoEntry {
            key: key.to_owned(),
            value: InfoValue::Text {
                text: text.to_owned(),
                truncated: false,
            },
        };
        let mut report = PdfReport {
            info: vec![
                entry("Title", "D:20200630081530Z"),
                entry("CreationDate", "D:20200630081530Z"),
                entry("ModDate", "not a date"),
            ],
            ..PdfReport::default()
        };
        let times = internal_timestamps(&report);
        assert_eq!(times.len(), 1);
        assert_eq!(times[0].tag, "CreationDate");
        assert_eq!(times[0].kind, TimestampKind::Created);
        report
            .info
            .push(entry("ModDate", "D:20210101000000+01'00'"));
        assert_eq!(internal_timestamps(&report).len(), 2);
    }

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
    fn refuses_files_over_the_size_cap_and_names_it() {
        assert_eq!(check_size(MAX_PDF_BYTES), Ok(()));
        assert_eq!(check_size(MAX_PDF_BYTES + 1), Err(AppError::PdfTooLarge));
        // The refusal names the cap as File Explorer shows sizes (1 MB is 1,048,576 bytes, 1 GB 1,024 MB).
        let mib = MAX_PDF_BYTES / (1024 * 1024);
        let named = if mib.is_multiple_of(1024) {
            format!("{} GB", mib / 1024)
        } else {
            format!("{mib} MB")
        };
        let message = AppError::PdfTooLarge.to_string();
        assert!(
            message.contains(&format!("larger than {named},")),
            "{message}"
        );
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

    #[test]
    fn random_ids_never_look_like_text() {
        for _ in 0..2000 {
            let id = random_id().unwrap();
            assert_eq!(id.len(), ID_BYTES * 2);
            assert!(u8::from_str_radix(&id[..2], 16).unwrap() < 0xEF, "{id}");
            assert!(
                id.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
        }
    }

    fn doc(objects: &str, pdf_version: &str) -> PdfJson {
        let text = format!(
            r#"{{"version":2,"pages":[{{}}],"encrypt":{{"encrypted":false}},
               "qpdf":[{{"jsonversion":2,"pdfversion":"{pdf_version}","maxobjectid":10}},{{{objects}}}]}}"#
        );
        PdfJson::parse(text.as_bytes()).unwrap()
    }

    /// A page with direct private data, a thumbnail only it uses, a picture whose /Thumb points to the
    /// page's content, XMP packets, /Info, and an object nothing uses.
    const STRIP_OBJECTS: &str = r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"2 0 R","/Metadata":"5 0 R","/Lang":"u:en"}},
        "obj:2 0 R":{"value":{"/Type":"/Pages","/Kids":["3 0 R"],"/Count":1}},
        "obj:3 0 R":{"value":{"/Type":"/Page","/Parent":"2 0 R","/MediaBox":[0,0,612.50,792],"/Contents":"4 0 R","/Thumb":"6 0 R","/PieceInfo":{"/A":{"/LastModified":"b:443a"}},"/Resources":{"/XObject":{"/Im1":"7 0 R"}}}},
        "obj:4 0 R":{"stream":{"dict":{"/Length":1}}},
        "obj:5 0 R":{"stream":{"dict":{"/Type":"/Metadata","/Subtype":"/XML","/Length":1}}},
        "obj:6 0 R":{"stream":{"dict":{"/Length":1}}},
        "obj:7 0 R":{"stream":{"dict":{"/Subtype":"/Image","/Metadata":"8 0 R","/Thumb":"4 0 R","/Length":1}}},
        "obj:8 0 R":{"stream":{"dict":{"/Type":"/Metadata","/Length":1}}},
        "obj:9 0 R":{"value":{"/Author":"u:Jane Example","/Pages":3}},
        "obj:10 0 R":{"value":{"/Metadata":"5 0 R","/Note":"u:unused"}},
        "trailer":{"value":{"/Root":"1 0 R","/Info":"9 0 R","/ID":["b:00","b:11"]}}"#;

    #[test]
    fn strip_update_empties_what_it_can_and_rewrites_the_rest() {
        let doc = doc(STRIP_OBJECTS, "1.7");
        let ids = ["a".repeat(32), "b".repeat(32)];
        let update =
            strip_update(&doc, [&ids[0], &ids[1]], false, SharedInfo::KeepOtherUse).unwrap();
        // Number text survives exactly (checked on the bytes: serde_json::Value would round it).
        assert!(
            String::from_utf8(update.clone())
                .unwrap()
                .contains("612.50")
        );
        let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
        let objects = update["qpdf"][1].as_object().unwrap();
        let mut keys: Vec<&str> = objects.keys().map(String::as_str).collect();
        keys.sort_unstable();
        // Not the catalog (its XMP is emptied instead), the content stream, or the unused object 10.
        assert_eq!(
            keys,
            [
                "obj:3 0 R",
                "obj:5 0 R",
                "obj:6 0 R",
                "obj:7 0 R",
                "obj:8 0 R",
                "obj:9 0 R",
                "trailer"
            ]
        );
        for emptied in ["obj:5 0 R", "obj:6 0 R", "obj:8 0 R", "obj:9 0 R"] {
            assert_eq!(
                objects[emptied],
                serde_json::json!({"value": null}),
                "{emptied}"
            );
        }
        // The page held its private data directly; the picture's /Thumb points to content other parts use.
        let page = &objects["obj:3 0 R"]["value"];
        assert!(page.get("/Thumb").is_none() && page.get("/PieceInfo").is_none());
        assert_eq!(page["/Contents"], "4 0 R");
        let picture = &objects["obj:7 0 R"]["stream"]["dict"];
        assert!(picture.get("/Metadata").is_none() && picture.get("/Thumb").is_none());
        let trailer = &objects["trailer"]["value"];
        assert!(trailer.get("/Info").is_none());
        assert_eq!(trailer["/Size"], 11);
        assert_eq!(trailer["/ID"][0], format!("b:{}", ids[0]));
        assert_eq!(trailer["/ID"][1], format!("b:{}", ids[1]));
    }

    /// A form whose settings are also the document information (as in a file some overlay tools make), and
    /// a structure element that shares it too.
    const SHARED_INFO_OBJECTS: &str = r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"2 0 R","/AcroForm":"4 0 R","/StructTreeRoot":"5 0 R"}},
        "obj:2 0 R":{"value":{"/Type":"/Pages","/Kids":["3 0 R"],"/Count":1}},
        "obj:3 0 R":{"value":{"/Type":"/Page","/Parent":"2 0 R"}},
        "obj:4 0 R":{"value":{"/NeedAppearances":true,"/Producer":"u:Fictional Writer","/Company":"b:41","/Trapped":"/False","/PTEX.Fullbanner":"u:pdfTeX","/SigFlags":0}},
        "obj:5 0 R":{"value":{"/Type":"/StructTreeRoot","/K":"6 0 R"}},
        "obj:6 0 R":{"value":{"/Type":"/StructElem","/S":"/Document","/P":"5 0 R","/Info":"4 0 R"}},
        "trailer":{"value":{"/Root":"1 0 R","/Info":"4 0 R","/Size":7}}"#;

    #[test]
    fn shared_information_loses_only_the_information_unless_emptying_is_chosen() {
        let doc = doc(SHARED_INFO_OBJECTS, "1.7");
        let shared = shared_info_of(&doc).unwrap().unwrap();
        assert_eq!(shared.target, "4 0 R");
        assert!(shared.may_empty);
        assert_eq!(
            shared
                .info_keys
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["/Company", "/PTEX.Fullbanner", "/Producer", "/Trapped"]
        );
        let ids = ["a".repeat(32), "b".repeat(32)];
        let objects = |choice| {
            let update = strip_update(&doc, [&ids[0], &ids[1]], false, choice).unwrap();
            let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
            update["qpdf"][1].as_object().unwrap().clone()
        };

        // Kept: the form's settings stay; the element loses its /Info entry.
        let kept = objects(SharedInfo::KeepOtherUse);
        assert_eq!(
            kept["obj:4 0 R"]["value"],
            serde_json::json!({"/NeedAppearances": true, "/SigFlags": 0})
        );
        assert!(kept["obj:6 0 R"]["value"].get("/Info").is_none());
        assert!(kept["trailer"]["value"].get("/Info").is_none());

        // Emptied: qpdf leaves out every entry pointing to it.
        let emptied = objects(SharedInfo::EmptyAll);
        assert_eq!(emptied["obj:4 0 R"], serde_json::json!({"value": null}));
        assert!(emptied["trailer"]["value"].get("/Info").is_none());
    }

    #[test]
    fn information_shared_only_with_structure_elements_is_not_shared() {
        // Without the catalog's /AcroForm, only the trailer and the element point to it: both entries go,
        // so it is emptied whatever the request says.
        let objects = SHARED_INFO_OBJECTS.replace(r#","/AcroForm":"4 0 R""#, "");
        let doc = doc(&objects, "1.7");
        assert_eq!(shared_info_of(&doc).unwrap(), None);
        let ids = ["a".repeat(32), "b".repeat(32)];
        let update =
            strip_update(&doc, [&ids[0], &ids[1]], false, SharedInfo::KeepOtherUse).unwrap();
        let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
        assert_eq!(
            update["qpdf"][1]["obj:4 0 R"],
            serde_json::json!({"value": null})
        );
    }

    #[test]
    fn shared_information_holding_more_than_values_is_never_emptied() {
        // The form has fields, and keeps its default appearance, which is text: kept, it would have to
        // be rewritten with that text, so Strip refuses rather than write it inexactly.
        let objects = SHARED_INFO_OBJECTS.replace(
            r#""/NeedAppearances":true,"#,
            r#""/NeedAppearances":true,"/Fields":[],"/DA":"u:/Helv 0 Tf 0 g","#,
        );
        let with_text = doc(&objects, "1.7");
        let shared = shared_info_of(&with_text).unwrap().unwrap();
        assert!(!shared.may_empty && !shared.emptied_by(SharedInfo::EmptyAll));
        assert!(!shared.info_keys.contains("/DA") && !shared.info_keys.contains("/Fields"));
        let ids = ["a".repeat(32), "b".repeat(32)];
        for choice in [SharedInfo::KeepOtherUse, SharedInfo::EmptyAll] {
            assert_eq!(
                strip_update(&with_text, [&ids[0], &ids[1]], false, choice),
                Err(AppError::UnsupportedFormat(INEXACT_TEXT.to_owned()))
            );
        }
        // Without the text, it is kept with its fields, whatever the request says, and loses pdfTeX's
        // entries wherever they are in it, as any other object does.
        let objects = objects.replace(
            r#","/DA":"u:/Helv 0 Tf 0 g""#,
            r#","/DR":{"/PTEX.FileName":"b:41"}"#,
        );
        let doc = doc(&objects, "1.7");
        let update = strip_update(&doc, [&ids[0], &ids[1]], false, SharedInfo::EmptyAll).unwrap();
        let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
        assert_eq!(
            update["qpdf"][1]["obj:4 0 R"]["value"],
            serde_json::json!({"/DR": {}, "/Fields": [], "/NeedAppearances": true, "/SigFlags": 0})
        );
    }

    #[test]
    fn requests_keep_shared_information_working_unless_they_say_otherwise() {
        let request: PdfStripRequest = serde_json::from_str("{}").unwrap();
        assert_eq!(request.shared_info, SharedInfo::KeepOtherUse);
        let request: PdfStripRequest =
            serde_json::from_str(r#"{"sharedInfo":"emptyAll"}"#).unwrap();
        assert_eq!(request.shared_info, SharedInfo::EmptyAll);
        assert!(serde_json::from_str::<PdfStripRequest>(r#"{"sharedInfo":"other"}"#).is_err());
    }

    #[test]
    fn strip_update_refuses_to_rewrite_text() {
        // The page must be rewritten (its private data is held directly), and it also holds a comment
        // whose text qpdf shows decoded.
        let doc = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"2 0 R"}},
               "obj:2 0 R":{"value":{"/Type":"/Pages","/Kids":["3 0 R"],"/Count":1}},
               "obj:3 0 R":{"value":{"/Type":"/Page","/PieceInfo":{"/A":{}},"/Annots":[{"/Subtype":"/Square","/Contents":"u:A"}]}},
               "trailer":{"value":{"/Root":"1 0 R","/Size":4}}"#,
            "1.7",
        );
        let ids = ["a".repeat(32), "b".repeat(32)];
        assert_eq!(
            strip_update(&doc, [&ids[0], &ids[1]], false, SharedInfo::KeepOtherUse),
            Err(AppError::UnsupportedFormat(INEXACT_TEXT.to_owned()))
        );
    }

    #[test]
    fn strip_update_anonymises_comments_when_asked() {
        // The page is rewritten for its private data and holds a comment directly; object 4 is a comment
        // with a date, object 5 a form field, object 6 a comment already anonymised, without a date.
        let objects = r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"2 0 R"}},
               "obj:2 0 R":{"value":{"/Type":"/Pages","/Kids":["3 0 R"],"/Count":1}},
               "obj:3 0 R":{"value":{"/Type":"/Page","/PieceInfo":{"/A":{}},"/Annots":["4 0 R","5 0 R","6 0 R",
                   {"/Subtype":"/Square","/T":"u:Jane","/Contents":"u:A"}]}},
               "obj:4 0 R":{"value":{"/Subtype":"/Text","/T":"u:Jane","/M":"u:D:2020","/Contents":"u:Note"}},
               "obj:5 0 R":{"value":{"/Subtype":"/Widget","/T":"u:Name","/V":"u:Value"}},
               "obj:6 0 R":{"value":{"/Subtype":"/Text","/T":"u:Author","/Contents":"u:Kept"}},
               "trailer":{"value":{"/Root":"1 0 R","/Size":7}}"#;
        let doc = doc(objects, "1.7");
        let ids = ["a".repeat(32), "b".repeat(32)];
        let update =
            strip_update(&doc, [&ids[0], &ids[1]], true, SharedInfo::KeepOtherUse).unwrap();
        let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
        let objects = update["qpdf"][1].as_object().unwrap();
        let mut keys: Vec<&str> = objects.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["obj:3 0 R", "obj:4 0 R", "trailer"]);
        let inline = &objects["obj:3 0 R"]["value"]["/Annots"][3];
        assert_eq!(inline["/T"], "b:417574686f72");
        assert_eq!(inline["/Contents"], "b:41");
        assert_eq!(objects["obj:3 0 R"]["value"]["/Annots"][0], "4 0 R");
        let comment = &objects["obj:4 0 R"]["value"];
        assert_eq!(comment["/T"], "b:417574686f72");
        assert_eq!(comment["/Contents"], "b:4e6f7465");
        assert!(comment.get("/M").is_none());
    }

    #[test]
    fn may_empty_only_what_the_entry_says() {
        let parse = |text: &str| PdfObject::parse(&RawValue::from_string(text.to_owned()).unwrap());
        let xmp = parse(r#"{"stream":{"dict":{"/Subtype":"/XML"}}}"#).unwrap();
        let content = parse(r#"{"stream":{"dict":{"/Length":4}}}"#).unwrap();
        let dict = parse(r#"{"value":{"/A":1}}"#).unwrap();
        let date = parse(r#"{"value":"u:D:2020"}"#).unwrap();
        let number = parse(r#"{"value":3}"#).unwrap();
        assert!(may_empty("/Metadata", &xmp, false));
        assert!(!may_empty("/Metadata", &content, true));
        assert!(may_empty("/Thumb", &content, true));
        assert!(!may_empty("/Thumb", &content, false));
        assert!(!may_empty("/Thumb", &dict, true));
        assert!(may_empty("/PieceInfo", &dict, true));
        assert!(!may_empty("/PieceInfo", &dict, false));
        assert!(may_empty("/LastModified", &date, true));
        assert!(!may_empty("/LastModified", &number, true));
        assert!(!may_empty("/Other", &dict, true));

        let info = parse(r#"{"value":{"/Author":"u:A","/Count":2}}"#).unwrap();
        let pointing = parse(r#"{"value":{"/Author":"5 0 R"}}"#).unwrap();
        let typed = parse(r#"{"value":{"/Type":"/Font","/Name":"/F1"}}"#).unwrap();
        let nested = parse(r#"{"value":{"/A":{"/B":1}}}"#).unwrap();
        // A text `/Type` is an entry of the information, not a kind of object.
        let text_type = parse(r#"{"value":{"/Type":"u:Article","/Author":"u:A"}}"#).unwrap();
        let info_type = parse(r#"{"value":{"/Type":"/Info","/Author":"u:A"}}"#).unwrap();
        assert!(is_info_dict(&info) && is_info_dict(&text_type) && is_info_dict(&info_type));
        assert!(!is_info_dict(&pointing) && !is_info_dict(&typed) && !is_info_dict(&nested));

        // Only a name other than `/Info` makes a dictionary some other part of the document, also when
        // the dictionary holds it in another object; text, `/Info`, a number or an object the file does
        // not have do not.
        let file = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
               "obj:2 0 R":{"value":"/Pages"},
               "obj:3 0 R":{"value":"/Info"},
               "obj:4 0 R":{"value":"u:Article"},
               "trailer":{"value":{"/Root":"1 0 R","/Size":5}}"#,
            "1.7",
        );
        let typed_by = |value: &str| {
            let dict = if value.is_empty() {
                r#"{"value":{"/Author":"u:A"}}"#.to_owned()
            } else {
                format!(r#"{{"value":{{"/Type":{value}}}}}"#)
            };
            match parse(&dict).unwrap() {
                PdfObject::Value(Node::Dict(dict)) => typed_as_other_part(&file, &dict).unwrap(),
                _ => panic!("not a dictionary"),
            }
        };
        assert!(typed_by(r#""/Pages""#) && typed_by(r#""2 0 R""#));
        for value in [
            r#""/Info""#,
            r#""3 0 R""#,
            r#""u:Article""#,
            r#""4 0 R""#,
            r#""9 0 R""#,
            r#""b:ff""#,
            "3",
            "null",
            "",
        ] {
            assert!(!typed_by(value), "{value}");
        }
        // A dictionary holding its `/Type` in another object is not one whose values are all direct.
        let indirect_type = parse(r#"{"value":{"/Type":"3 0 R","/Author":"u:A"}}"#).unwrap();
        assert!(!is_info_dict(&indirect_type));
    }

    #[test]
    fn scans_only_used_objects_and_inherited_field_types() {
        let form = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"2 0 R","/AcroForm":{"/Fields":["4 0 R","6 0 R"]}}},
               "obj:2 0 R":{"value":{"/Type":"/Pages","/Kids":[],"/Count":0}},
               "obj:3 0 R":{"value":{"/Type":"/Sig","/Contents":"b:00","/Author":"u:Unused"}},
               "obj:4 0 R":{"value":{"/FT":"/Tx","/T":"u:Parent","/Kids":["5 0 R","4 0 R"]}},
               "obj:5 0 R":{"value":{"/Parent":"4 0 R","/T":"u:Child","/V":"u:Filled"}},
               "obj:6 0 R":{"value":{"/FT":"/Tx","/T":"u:Empty","/V":"u:"}},
               "trailer":{"value":{"/Root":"1 0 R","/Size":7}}"#,
            "1.7",
        );
        let findings = scan(&form).unwrap();
        // Object 3 is a signature, but nothing uses it.
        assert!(!findings.signed);
        assert_eq!(findings.unused_objects, 1);
        // The child inherits /FT /Tx; the loop back to the parent is read once; an empty value is none.
        assert_eq!(findings.form_values, 1);

        // A signature field whose type is set on its parent, with a signature value lacking /Type.
        let signed = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/AcroForm":{"/Fields":["2 0 R"]}}},
               "obj:2 0 R":{"value":{"/FT":"/Sig","/Kids":["3 0 R"]}},
               "obj:3 0 R":{"value":{"/Parent":"2 0 R","/V":"4 0 R"}},
               "obj:4 0 R":{"value":{"/Filter":"/Adobe.PPKLite","/Contents":"b:00"}},
               "trailer":{"value":{"/Root":"1 0 R","/Size":5}}"#,
            "1.7",
        );
        assert!(scan(&signed).unwrap().signed);
        let certified = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Perms":{"/DocMDP":"2 0 R"}}},
               "obj:2 0 R":{"value":{"/Filter":"/Adobe.PPKLite"}},
               "trailer":{"value":{"/Root":"1 0 R","/Size":3}}"#,
            "1.7",
        );
        assert!(scan(&certified).unwrap().signed);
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
        assert_eq!(min_version_arg(&with_adbe("1.6", "x.7")).unwrap(), None);
        // qpdf would rewrite an older base version, so such a file is refused.
        assert_eq!(
            min_version_arg(&with_adbe("2.0", "1.7")),
            Err(AppError::UnsupportedFormat(INCONSISTENT_VERSION.to_owned()))
        );
    }

    #[test]
    fn decodes_info_values() {
        let leaf = |text: &str| Node::Leaf(RawValue::from_string(text.to_owned()).unwrap());
        assert_eq!(
            info_value(&leaf(r#""u:Jane Example""#)),
            InfoValue::Text {
                text: "Jane Example".to_owned(),
                truncated: false
            }
        );
        let long = format!(r#""u:{}""#, "\u{0416}".repeat(MAX_INFO_TEXT_CHARS + 1));
        let InfoValue::Text { text, truncated } = info_value(&leaf(&long)) else {
            panic!("expected text");
        };
        assert!(truncated);
        assert_eq!(text.chars().count(), MAX_INFO_TEXT_CHARS);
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

    #[test]
    fn lists_at_most_the_first_info_entries() {
        let entries: Vec<String> = (0..100).map(|n| format!(r#""/K{n:03}":"7 0 R""#)).collect();
        let doc = doc(
            &format!(
                r#""obj:1 0 R":{{"value":{{"/Type":"/Catalog"}}}},
                   "obj:6 0 R":{{"value":{{{}}}}},
                   "obj:7 0 R":{{"value":"u:Shared"}},
                   "trailer":{{"value":{{"/Root":"1 0 R","/Info":"6 0 R","/Size":8}}}}"#,
                entries.join(",")
            ),
            "1.7",
        );
        let report = report(&doc, &Findings::default(), Judgement::default()).unwrap();
        assert_eq!(report.info.len(), MAX_INFO_ENTRIES);
        assert_eq!(report.info_omitted, 100 - MAX_INFO_ENTRIES);
        assert_eq!(report.info[0].key, "K000");
        assert!(report.info.iter().all(|entry| entry.value
            == InfoValue::Text {
                text: "Shared".to_owned(),
                truncated: false
            }));
    }
}
