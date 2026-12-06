//! Check 6 of the structural verifier (PLAN §5.2): an independent, read-only reading of each written copy
//! with ExifTool's PDF reader, which shares no code with qpdf. It confirms that the fields a save removed are
//! gone and that the fields Edit set read back as set. A copy is refused when ExifTool reads it otherwise,
//! when it reports an error or a warning ExifTool does not itself call minor
//! ([`AppError::VerificationFailed`]), when its output is over [`OUTPUT_CAP`]
//! ([`AppError::ArchiveLimitExceeded`]), and when it cannot run at all: missing
//! ([`AppError::PdfToolUnavailable`]), stopped at the deadline or by its memory limit, or giving no answer
//! ([`AppError::PdfToolFailed`]).
//!
//! One kind of warning is accepted: ExifTool also decodes the colour profiles (ICC) of the colour spaces
//! of the pages it reads, and warns when it cannot decode a stream or read a profile. Those streams are
//! not metadata, and the save copies them unchanged, so such a warning about the copy is accepted when
//! ExifTool gives it about the original just as often ([`read`]), as qpdf's warnings about damage the
//! original already had are. ExifTool then reads the original too, in a second run with the same deadline
//! and limits; when that run fails, whatever the reason, the copy's warnings cannot be shown to be the
//! original's, and the copy is refused ([`AppError::VerificationFailed`]).
//!
//! ExifTool reads the document information (`/Info`), the catalog's XMP packet, and the XMP packets and
//! application data of the pages and page-tree nodes directly under the root of the page tree. It names each
//! `/Info` entry by its key as the file writes it ([`info_tag`]), so the tag of an entry is known from the key
//! qpdf gives. A few keys that the catalog or the page tree may also hold give the same tag there
//! ([`STRUCTURAL`]); such a tag in a copy is not taken for document information.
//!
//! The XMP packets ExifTool reads are not told apart, so when one of those pages or nodes has XMP or
//! application data of its own, or the catalog has associated files, the reading of XMP only confirms that
//! each field Edit set is among the values read. Otherwise it must be exactly the packet Edit wrote (or none).

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::time::Duration;

use serde_json::value::RawValue;

use super::Qpdf;
use super::json::{JsonError, Node, PdfJson};
use super::xmp::{self, Field, PdfaId};
use crate::engines::exiftool::sidecar::run_once;
use crate::error::AppError;
use crate::platform;
use crate::safety::staging::PrivateTempFile;

/// Longest a reading may take, as for a qpdf run.
const RUN_TIMEOUT: Duration = Duration::from_secs(120);
/// Most JSON read from ExifTool: as much as the engine reads from qpdf.
const OUTPUT_CAP: usize = 64 * 1024 * 1024;

/// ExifTool's arguments before the file name: JSON with each tag's specific group (`-G1`), copy number
/// (`-G4`) and ID (`-G7`), duplicates kept (`-a`), `/Keywords` read as one value (`NoPDFList`), and only the
/// file type, ExifTool's own messages, PDF tags and XMP tags.
const ARGS: [&str; 10] = [
    "-j",
    "-G1:4:7",
    "-a",
    "-api",
    "NoPDFList=1",
    "-File:FileType",
    "-ExifTool:Warning",
    "-ExifTool:Error",
    "-PDF:all",
    "-XMP:all",
];

/// The `/Info` tags ExifTool names itself (`%Image::ExifTool::PDF::Info`): the key as the file writes it,
/// and the tag name.
const KNOWN_INFO: [(&str, &str); 11] = [
    ("Title", "Title"),
    ("Author", "Author"),
    ("Subject", "Subject"),
    ("Keywords", "Keywords"),
    ("Creator", "Creator"),
    ("Producer", "Producer"),
    ("CreationDate", "CreateDate"),
    ("ModDate", "ModifyDate"),
    ("SourceModified", "SourceModified"),
    ("Trapped", "Trapped"),
    ("AAPL:Keywords", "AppleKeywords"),
];

/// Tags (ID as the family 7 group gives it, and name) that ExifTool also gives from the catalog, the page
/// tree, application data or the file's own structure (`Linearized`, which it gives for every PDF): an
/// `/Info` entry with one of these keys reads as the same tag.
const STRUCTURAL: [(&str, &str); 7] = [
    ("PageLayout", "PageLayout"),
    ("PageMode", "PageMode"),
    ("MediaBox", "MediaBox"),
    ("_linearized", "Linearized"),
    ("ContainerVersion", "ContainerVersion"),
    ("CreatorVersion", "CreatorVersion"),
    ("RoundTripVersion", "RoundTripVersion"),
];

/// One value of a tag, as ExifTool's JSON gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Text(String),
    /// ExifTool writes the words `true` and `false`, in any case, as JSON booleans.
    Bool(bool),
    /// ExifTool writes text that has the form of a JSON number as that number, unchanged: kept as written.
    Number(String),
}

impl Value {
    /// Whether this is how ExifTool's JSON gives the text `expected`.
    fn reads_as(&self, expected: &str) -> bool {
        match self {
            Value::Text(text) => text == expected,
            Value::Bool(value) => {
                expected.eq_ignore_ascii_case(if *value { "true" } else { "false" })
            }
            Value::Number(raw) => raw == expected,
        }
    }
}

/// One tag ExifTool read.
#[derive(Clone, Debug)]
struct Tag {
    /// The specific group (family 1): `PDF`, `XMP-dc`, `File`, `ExifTool`...
    group: String,
    /// The tag's ID as its family 7 group gives it (without `ID-`).
    id: String,
    name: String,
    /// One value, or each item of a list.
    values: Vec<Value>,
}

impl Tag {
    /// Whether the tag holds exactly the text `expected`.
    fn reads_as(&self, expected: &str) -> bool {
        matches!(self.values.as_slice(), [value] if value.reads_as(expected))
    }

    fn is_xmp(&self) -> bool {
        self.group.starts_with("XMP")
    }
}

/// What ExifTool read from a copy.
#[derive(Debug)]
pub(super) struct Reading {
    tags: Vec<Tag>,
}

impl Reading {
    /// The tags of `group` with this ID and name (every copy of them).
    fn find<'a>(
        &'a self,
        group: &'a str,
        id: &'a str,
        name: &'a str,
    ) -> impl Iterator<Item = &'a Tag> {
        self.tags
            .iter()
            .filter(move |tag| tag.group == group && tag.id == id && tag.name == name)
    }

    fn xmp(&self) -> impl Iterator<Item = &Tag> {
        self.tags.iter().filter(|tag| tag.is_xmp())
    }
}

/// The start of each warning ExifTool gives about stream data the save copies unchanged and that check 6
/// does not rely on: a stream it cannot decode (`Image::ExifTool::PDF::DecodeStream`), and a colour
/// profile it cannot read (`Image::ExifTool::ICC_Profile`, and the PDF reader's message when that fails).
/// One more such warning names a tag of the profile ([`about_profile_text`]).
const COPIED_DATA_WARNINGS: [&str; 15] = [
    "Unsupported Filter ",
    "FlateDecode Predictor ",
    "Error inflating stream",
    "No Columns for decoding stream",
    "Unsupported PNG filter ",
    "LZWDecode Predictor ",
    "LZWDecode EarlyChange ",
    "LZW decompress error",
    "ASCII85Decode error",
    "Error processing ICC_Profile information",
    "Bad length ICC_Profile ",
    "Bad ICC_Profile table ",
    "Invalid ICC ",
    "Truncated ICC meta dictionary",
    "Corrupted ICC meta dictionary",
];

/// Reads the written copy `copy` with ExifTool and judges the reading ([`judge`]). A warning that is not
/// minor refuses the copy, unless it is about stream data the save copies unchanged
/// ([`COPIED_DATA_WARNINGS`]) and ExifTool gives it about the original (`original`, the private copy the
/// save started from) at least as often. A failure of that second run, whatever its reason, refuses the
/// copy as [`AppError::VerificationFailed`]: its warnings cannot be shown to be the original's.
pub(super) fn read(
    qpdf: &Qpdf,
    copy: &PrivateTempFile,
    original: &PrivateTempFile,
) -> Result<Reading, AppError> {
    let (reading, succeeded) = run(qpdf, copy)?;
    judge(&reading, succeeded)?;
    let warnings = warnings(&reading);
    if warnings.is_empty() {
        return Ok(reading);
    }
    if !about_copied_data(&warnings) {
        return Err(AppError::VerificationFailed);
    }
    let before = run(qpdf, original)
        .map(|(reading, _)| self::warnings(&reading))
        .map_err(|_| AppError::VerificationFailed)?;
    if !inherited(&warnings, &before) {
        return Err(AppError::VerificationFailed);
    }
    Ok(reading)
}

/// Whether every warning is about stream data the save copies unchanged ([`COPIED_DATA_WARNINGS`],
/// [`about_profile_text`]).
fn about_copied_data(warnings: &BTreeMap<String, usize>) -> bool {
    warnings.keys().all(|text| {
        COPIED_DATA_WARNINGS
            .iter()
            .any(|start| text.starts_with(start))
            || about_profile_text(text)
    })
}

/// Whether `text` is the warning ExifTool gives about a text tag of a colour profile that holds fewer
/// translations than it says it has: `Corrupted <tag> data`, with the tag named as in ExifTool's table of
/// profile tags, whose names are letters and digits only. No other warning of the readers a PDF goes
/// through has that form; the one about Brotli-compressed data in content credentials
/// (`Corrupted Brotli '<type>' data`) does not.
fn about_profile_text(text: &str) -> bool {
    text.strip_prefix("Corrupted ")
        .and_then(|rest| rest.strip_suffix(" data"))
        .is_some_and(|tag| !tag.is_empty() && tag.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Whether the original gives every warning about the copy at least as often.
fn inherited(warnings: &BTreeMap<String, usize>, original: &BTreeMap<String, usize>) -> bool {
    warnings
        .iter()
        .all(|(text, count)| original.get(text).is_some_and(|known| known >= count))
}

/// Runs ExifTool on the private file `file` and returns its reading and whether it exited cleanly.
/// ExifTool works in the private folder (as an ASCII path: its Windows launcher uses ANSI file calls) and is
/// given the file's bare name.
fn run(qpdf: &Qpdf, file: &PrivateTempFile) -> Result<(Reading, bool), AppError> {
    let mut spec = qpdf.exiftool().ok_or(AppError::PdfToolUnavailable)?.clone();
    spec.work_dir = platform::ascii_path(qpdf.private_dir()).ok_or(AppError::PdfToolUnavailable)?;
    let mut args: Vec<&OsStr> = ARGS.iter().map(OsStr::new).collect();
    args.push(OsStr::new(file.name()));
    let ran = run_once(&spec, &args, RUN_TIMEOUT, OUTPUT_CAP)
        .map_err(|_| AppError::PdfToolUnavailable)?;
    if ran.stdout_over_cap {
        return Err(AppError::ArchiveLimitExceeded);
    }
    let Some(status) = ran.status else {
        return Err(AppError::PdfToolFailed);
    };
    let Some(reading) = parse(&ran.stdout) else {
        return Err(AppError::PdfToolFailed);
    };
    Ok((reading, status.success()))
}

/// The warnings of a reading that ExifTool does not call minor, each with how often it was given (ExifTool
/// gives a repeated warning once, ending in ` [xN]`).
fn warnings(reading: &Reading) -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    for tag in reading.find("ExifTool", "Warning", "Warning") {
        for value in &tag.values {
            let text = match value {
                Value::Text(text) => text.as_str(),
                Value::Number(raw) => raw.as_str(),
                Value::Bool(true) => "true",
                Value::Bool(false) => "false",
            };
            let start: String = text.chars().take(7).collect();
            if start.eq_ignore_ascii_case("[minor]") {
                continue;
            }
            let (text, count) = text
                .strip_suffix(']')
                .and_then(|rest| rest.rsplit_once(" [x"))
                .and_then(|(text, count)| Some((text, count.parse::<usize>().ok()?)))
                .unwrap_or((text, 1));
            *found.entry(text.to_owned()).or_insert(0) += count;
        }
    }
    found
}

/// Whether ExifTool read the copy as a PDF without trouble: no error, the file type it gives a PDF (`AI` when
/// application data names Adobe Illustrator and the file name does not end in `.pdf`, as a private copy's
/// does not), and a clean exit. Its warnings are judged by [`read`].
fn judge(reading: &Reading, succeeded: bool) -> Result<(), AppError> {
    if reading.find("ExifTool", "Error", "Error").next().is_some() {
        return Err(AppError::VerificationFailed);
    }
    let file_type: Vec<&Tag> = reading.find("File", "FileType", "FileType").collect();
    if !matches!(file_type.as_slice(), [tag] if tag.reads_as("PDF") || tag.reads_as("AI")) {
        return Err(AppError::VerificationFailed);
    }
    if !succeeded {
        return Err(AppError::PdfToolFailed);
    }
    Ok(())
}

/// ExifTool's JSON for one file: an array holding one object of `"group1[:CopyN]:ID-id:Name": value`.
fn parse(stdout: &[u8]) -> Option<Reading> {
    let text = String::from_utf8_lossy(stdout);
    let mut files: Vec<BTreeMap<String, Box<RawValue>>> = serde_json::from_str(&text).ok()?;
    if files.len() != 1 {
        return None;
    }
    let tags = files
        .pop()?
        .iter()
        .filter_map(|(key, value)| {
            let mut parts = key.split(':');
            let group = parts.next()?;
            let rest: Vec<&str> = parts.collect();
            let (name, middle) = rest.split_last()?;
            let id = middle.iter().find_map(|part| part.strip_prefix("ID-"))?;
            Some(Tag {
                group: group.to_owned(),
                id: id.to_owned(),
                name: (*name).to_owned(),
                values: values(value),
            })
        })
        .collect();
    Some(Reading { tags })
}

/// The values of one JSON value: a list gives each item.
fn values(raw: &RawValue) -> Vec<Value> {
    let text = raw.get().trim();
    match text.as_bytes().first() {
        Some(b'"') => serde_json::from_str(text)
            .map(Value::Text)
            .into_iter()
            .collect(),
        Some(b'[') => serde_json::from_str::<Vec<Box<RawValue>>>(text)
            .map(|items| items.iter().flat_map(|item| values(item)).collect())
            .unwrap_or_default(),
        _ if text == "true" => vec![Value::Bool(true)],
        _ if text == "false" => vec![Value::Bool(false)],
        _ => vec![Value::Number(text.to_owned())],
    }
}

/// The tag ExifTool reads an `/Info` entry as: its ID (as the family 7 group gives it) and its name. `key` is
/// the entry's key as qpdf's JSON gives it (`/Name` decoded, or `n:/Name` as written).
///
/// ExifTool's tag ID is the key as the file writes it, which for a file qpdf wrote is qpdf's form: every byte
/// outside `!`..`~`, and `#()<>[]{}/%`, written `#xx`. The family 7 group writes each character of the ID
/// other than letters, digits, `-` and `_` as two hex digits. A key ExifTool does not know is named by
/// `NewPDFTag` and `AddTagToTable` (ExifTool's `PDF.pm` and `ExifTool.pm`): `#xx` decoded, each run of
/// characters other than ASCII letters, digits, `-` and `_` made `_`, a lowercase letter at the start or
/// after `_` made uppercase (that `_` dropped), the first letter made uppercase, and `Tag` put before a
/// name shorter than two characters or not starting with a letter.
pub(super) fn info_tag(key: &str) -> (String, String) {
    let written = written_name(key);
    let name = KNOWN_INFO
        .iter()
        .find(|(id, _)| *id == written)
        .map(|(_, name)| (*name).to_owned())
        .unwrap_or_else(|| new_tag_name(&written));
    (family_7_id(&written), name)
}

/// A name (without its slash) as qpdf writes it. `key` is qpdf's JSON key.
fn written_name(key: &str) -> String {
    if let Some(written) = key.strip_prefix("n:/") {
        return written.to_owned();
    }
    let name = key.strip_prefix('/').unwrap_or(key);
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if !(33..=126).contains(&byte) || b"#()<>[]{}/%".contains(&byte) {
            out.push_str(&format!("#{byte:02x}"));
        } else {
            out.push(char::from(byte));
        }
    }
    out
}

fn family_7_id(id: &str) -> String {
    id.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
                char::from(byte).to_string()
            } else {
                format!("{byte:02x}")
            }
        })
        .collect()
}

fn new_tag_name(id: &str) -> String {
    let bytes = id.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'#'
            && let Some(pair) = bytes.get(at + 1..at + 3)
            && pair.iter().all(u8::is_ascii_hexdigit)
            && let Ok(value) = u8::from_str_radix(&String::from_utf8_lossy(pair), 16)
        {
            decoded.push(value);
            at += 3;
            continue;
        }
        decoded.push(bytes[at]);
        at += 1;
    }
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
    let mut joined: Vec<u8> = Vec::with_capacity(decoded.len());
    let mut in_run = false;
    for byte in decoded {
        if word(byte) {
            joined.push(byte);
            in_run = false;
        } else if !in_run {
            joined.push(b'_');
            in_run = true;
        }
    }
    let mut name = Vec::with_capacity(joined.len());
    let mut at = 0;
    while at < joined.len() {
        if at == 0 && joined[0].is_ascii_lowercase() {
            name.push(joined[0].to_ascii_uppercase());
            at += 1;
        } else if joined[at] == b'_' && joined.get(at + 1).is_some_and(u8::is_ascii_lowercase) {
            name.push(joined[at + 1].to_ascii_uppercase());
            at += 2;
        } else {
            name.push(joined[at]);
            at += 1;
        }
    }
    if let Some(first) = name.first_mut() {
        first.make_ascii_uppercase();
    }
    let name = String::from_utf8_lossy(&name).into_owned();
    if name.len() < 2 || !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        format!("Tag{name}")
    } else {
        name
    }
}

fn structural(id: &str, name: &str) -> bool {
    STRUCTURAL.contains(&(id, name))
}

/// The XMP group and tag name ExifTool gives the property Edit writes for `field`.
fn xmp_tag(field: Field) -> (&'static str, &'static str) {
    match field {
        Field::Title => ("XMP-dc", "Title"),
        Field::Author => ("XMP-dc", "Creator"),
        Field::Subject => ("XMP-dc", "Description"),
        Field::Keywords => ("XMP-pdf", "Keywords"),
        Field::Creator => ("XMP-xmp", "CreatorTool"),
        Field::Producer => ("XMP-pdf", "Producer"),
        Field::CreationDate => ("XMP-xmp", "CreateDate"),
        Field::ModDate => ("XMP-xmp", "ModifyDate"),
        Field::Trapped => ("XMP-pdf", "Trapped"),
    }
}

/// A PDF date as ExifTool gives it (`ConvertPDFDate`): `D:` dropped, missing parts filled from
/// `00000101000000`, then `YYYY:MM:DD HH:MM:SS` and the zone, `Z` or `+HH:MM`. Text without the digits is
/// given back filled but otherwise as it is (without `D:`).
fn exif_pdf_date(pdf: &str) -> String {
    let mut date = pdf.strip_prefix("D:").unwrap_or(pdf).to_owned();
    const DEFAULT: &str = "00000101000000";
    if date.len() < DEFAULT.len() {
        date.push_str(&DEFAULT[date.len()..]);
    }
    let bytes = date.as_bytes();
    if bytes.len() < 14 || !bytes[..14].iter().all(u8::is_ascii_digit) {
        return date;
    }
    let digits = |from: usize, to: usize| &date[from..to];
    let mut out = format!(
        "{}:{}:{} {}:{}:{}",
        digits(0, 4),
        digits(4, 6),
        digits(6, 8),
        digits(8, 10),
        digits(10, 12),
        digits(12, 14)
    );
    let zone = &date[14..];
    // Perl's truth: an empty rest or "0" adds no zone.
    if zone.is_empty() || zone == "0" {
        return out;
    }
    let trimmed = zone.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if trimmed.starts_with(['Z', 'z']) {
        out.push('Z');
        return out;
    }
    // ([-+])\s*(\d+)[': ]+(\d*)
    let Some(sign) = trimmed.chars().next().filter(|c| matches!(c, '+' | '-')) else {
        return out;
    };
    let rest = trimmed[1..].trim_start_matches(|c: char| c.is_ascii_whitespace());
    let hours_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    let after_hours = &rest[hours_len..];
    let separators = after_hours
        .bytes()
        .take_while(|b| matches!(b, b'\'' | b':' | b' '))
        .count();
    if hours_len == 0 || separators == 0 {
        return out;
    }
    let minutes: String = after_hours[separators..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    let minutes = if minutes.is_empty() || minutes == "0" {
        "00".to_owned()
    } else {
        minutes
    };
    out.push_str(&format!("{sign}{}:{minutes}", &rest[..hours_len]));
    out
}

/// An XMP date as ExifTool gives it (`ConvertXMPDate`): `YYYY-MM-DDTHH:MM[:SS]` and a zone become
/// `YYYY:MM:DD HH:MM[:SS]` and the zone; a date alone has its `-` made `:`.
fn exif_xmp_date(value: &str) -> String {
    let bytes = value.as_bytes();
    let digits = |from: usize, to: usize| {
        bytes
            .get(from..to)
            .is_some_and(|d| d.iter().all(u8::is_ascii_digit))
    };
    let full = bytes.len() >= 16
        && digits(0, 4)
        && bytes[4] == b'-'
        && digits(5, 7)
        && bytes[7] == b'-'
        && digits(8, 10)
        && bytes[10] != b'\n'
        && digits(11, 13)
        && bytes[13] == b':'
        && digits(14, 16);
    if full {
        let mut at = 16;
        let seconds = if bytes.get(at) == Some(&b':') && digits(at + 1, at + 3) {
            at += 3;
            &value[16..19]
        } else {
            ""
        };
        // Perl's `\s`: space, tab, line feed, vertical tab, form feed, carriage return.
        let space = |c: char| matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r');
        let rest = value[at..].trim_start_matches(space);
        if !rest.contains(space) {
            return format!(
                "{}:{}:{} {}{seconds}{rest}",
                &value[0..4],
                &value[5..7],
                &value[8..10],
                &value[11..16]
            );
        }
    }
    if digits(0, 4) {
        return value.replace('-', ":");
    }
    value.to_owned()
}

/// The keys of the `/Info` dictionary of `doc`, as qpdf's JSON gives them.
pub(super) fn info_keys(doc: &PdfJson) -> Result<BTreeSet<String>, JsonError> {
    let trailer = doc.trailer()?;
    let Some(info) = trailer.dict().and_then(|d| d.get("/Info")) else {
        return Ok(BTreeSet::new());
    };
    Ok(match doc.resolve(info)? {
        Some(Node::Dict(entries)) => entries.into_keys().collect(),
        _ => BTreeSet::new(),
    })
}

/// Whether ExifTool also reads XMP from somewhere other than the catalog's packet in `doc`: a page or page-tree
/// node directly under the root of the page tree with XMP or application data, or associated files of the
/// catalog.
pub(super) fn other_xmp(doc: &PdfJson) -> Result<bool, JsonError> {
    let Some(catalog) = doc.catalog()? else {
        return Ok(false);
    };
    let Some(catalog) = catalog.dict() else {
        return Ok(false);
    };
    if catalog.contains_key("/AF") {
        return Ok(true);
    }
    let Some(pages) = catalog.get("/Pages") else {
        return Ok(false);
    };
    let Some(Node::Dict(pages)) = doc.resolve(pages)? else {
        return Ok(false);
    };
    let Some(kids) = pages.get("/Kids") else {
        return Ok(false);
    };
    let Some(Node::Array(kids)) = doc.resolve(kids)? else {
        return Ok(false);
    };
    for kid in &kids {
        if let Some(Node::Dict(kid)) = doc.resolve(kid)?
            && (kid.contains_key("/Metadata") || kid.contains_key("/PieceInfo"))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Strip's confirmation: ExifTool reads none of the original's `/Info` entries (`info_keys`) and no XMP.
pub(super) fn confirm_strip(
    reading: &Reading,
    info_keys: &BTreeSet<String>,
) -> Result<(), AppError> {
    if info_still_read(reading, info_keys) || reading.xmp().next().is_some() {
        return Err(AppError::VerificationFailed);
    }
    Ok(())
}

fn info_still_read(reading: &Reading, keys: &BTreeSet<String>) -> bool {
    keys.iter().any(|key| {
        let (id, name) = info_tag(key);
        !structural(&id, &name) && reading.find("PDF", &id, &name).next().is_some()
    })
}

/// What Edit wrote, for [`confirm_edit`].
pub(super) struct EditCheck<'a> {
    /// Each field the request set, with its value as `/Info` holds it (text, or a PDF date).
    pub set: BTreeMap<Field, &'a str>,
    /// The `/Info` keys the copy no longer has: fields cleared and entries removed.
    pub removed: &'a BTreeSet<String>,
    /// The XMP packet Edit wrote, or `None` when the copy has no document packet.
    pub packet: Option<WrittenPacket<'a>>,
    /// ExifTool also reads XMP from other parts of the copy ([`other_xmp`]).
    pub other_xmp: bool,
}

/// What the XMP packet Edit wrote holds.
#[derive(Clone, Copy)]
pub(super) struct WrittenPacket<'a> {
    pub fields: &'a BTreeMap<Field, Vec<String>>,
    /// Its PDF/A identification.
    pub pdfa: Option<&'a PdfaId>,
}

/// Edit's confirmation: each field set reads back as set, in `/Info` and in the XMP Edit wrote; each `/Info`
/// entry removed is gone; and, when ExifTool reads XMP only from the document's packet, that XMP is exactly
/// what Edit wrote (every other property of the old packet gone), or nothing when the copy has no packet.
pub(super) fn confirm_edit(reading: &Reading, check: &EditCheck) -> Result<(), AppError> {
    let disagrees = Err(AppError::VerificationFailed);
    for (field, value) in &check.set {
        let (id, name) = info_tag(field.info_key());
        let expected = if field.is_date() {
            exif_pdf_date(value)
        } else {
            (*value).to_owned()
        };
        let found: Vec<&Tag> = reading.find("PDF", &id, &name).collect();
        if !matches!(found.as_slice(), [tag] if tag.reads_as(&expected)) {
            return disagrees;
        }
    }
    if info_still_read(reading, check.removed) {
        return disagrees;
    }
    let xmp: Vec<&Tag> = reading.xmp().collect();
    let Some(WrittenPacket { fields, pdfa }) = check.packet else {
        return if check.other_xmp || xmp.is_empty() {
            Ok(())
        } else {
            disagrees
        };
    };
    for (field, value) in &check.set {
        let (group, name) = xmp_tag(*field);
        let expected = if field.is_date() {
            match xmp::xmp_date(value) {
                Some(date) => exif_xmp_date(&date),
                None => return disagrees,
            }
        } else {
            (*value).to_owned()
        };
        let found: Vec<&&Tag> = xmp
            .iter()
            .filter(|tag| tag.group == group && tag.name == name)
            .collect();
        let read_back = found.iter().any(|tag| tag.reads_as(&expected));
        if !read_back || (!check.other_xmp && found.len() != 1) {
            return disagrees;
        }
    }
    if check.other_xmp {
        return Ok(());
    }
    let mut written: BTreeSet<(&str, &str)> = fields
        .iter()
        .filter(|(_, values)| values.iter().any(|value| xmp::xml_safe(value)))
        .map(|(field, _)| xmp_tag(*field))
        .collect();
    if let Some(id) = pdfa {
        written.insert(("XMP-pdfaid", "Part"));
        for (present, name) in [
            (id.conformance.is_some(), "Conformance"),
            (id.amendment.is_some(), "Amd"),
            (id.revision.is_some(), "Rev"),
        ] {
            if present {
                written.insert(("XMP-pdfaid", name));
            }
        }
    }
    let read: Vec<(&str, &str)> = xmp
        .iter()
        .map(|tag| (tag.group.as_str(), tag.name.as_str()))
        .collect();
    let distinct: BTreeSet<(&str, &str)> = read.iter().copied().collect();
    if distinct.len() != read.len() || distinct != written {
        return disagrees;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_info_entries_as_exiftool_does() {
        // Checked against ExifTool 13.64 reading a file qpdf 12.4.2 wrote.
        for (key, id, name) in [
            ("/Title", "Title", "Title"),
            ("/CreationDate", "CreationDate", "CreateDate"),
            ("/ModDate", "ModDate", "ModifyDate"),
            ("/AAPL:Keywords", "AAPL3aKeywords", "AppleKeywords"),
            ("/9lives", "9lives", "Tag9lives"),
            ("/A-B_c.d", "A-B_c2ed", "A-BCD"),
            ("/Source File", "Source2320File", "Source_File"),
            ("/my key", "my2320key", "MyKey"),
            ("/x/y", "x232fy", "XY"),
            ("/hash#sign", "hash2323sign", "HashSign"),
            ("/Tab\tKey", "Tab2309Key", "Tab_Key"),
            ("/a", "a", "TagA"),
            ("/under_score", "under_score", "UnderScore"),
            ("/Lang", "Lang", "Lang"),
            ("n:/Latin#e9", "Latin23e9", "Latin_"),
            ("/_linearized", "_linearized", "Linearized"),
        ] {
            assert_eq!(info_tag(key), (id.to_owned(), name.to_owned()), "{key}");
        }
        let cafe: String = ['/', 'C', 'a', 'f']
            .into_iter()
            .chain(char::from_u32(0xE9))
            .collect();
        assert_eq!(
            info_tag(&cafe),
            ("Caf23c323a9".to_owned(), "Caf_".to_owned())
        );
        assert!(structural("PageMode", &info_tag("/PageMode").1));
    }

    #[test]
    fn converts_dates_as_exiftool_does() {
        for (pdf, exif) in [
            ("D:20200630081530+02'00'", "2020:06:30 08:15:30+02:00"),
            ("D:20200630081530-05'30", "2020:06:30 08:15:30-05:30"),
            ("D:20200630081530Z", "2020:06:30 08:15:30Z"),
            ("D:20200630081530Z00'00'", "2020:06:30 08:15:30Z"),
            ("D:20200630081530", "2020:06:30 08:15:30"),
            ("D:2020", "2020:01:01 00:00:00"),
            ("20200630", "2020:06:30 00:00:00"),
            ("D:20200630081530+02", "2020:06:30 08:15:30"),
            ("D:20200630081530+02'", "2020:06:30 08:15:30+02:00"),
            ("not a date", "not a date0000"),
            ("20200630081530 garbage", "2020:06:30 08:15:30"),
        ] {
            assert_eq!(exif_pdf_date(pdf), exif, "{pdf}");
        }
        for (xmp, exif) in [
            ("2020-06-30T08:15:30+02:00", "2020:06:30 08:15:30+02:00"),
            ("2020-06-30T08:15:30Z", "2020:06:30 08:15:30Z"),
            ("2020-06-30T08:15:30", "2020:06:30 08:15:30"),
            ("2020-06-30T08:15+01:00", "2020:06:30 08:15+01:00"),
            ("2020-06-30", "2020:06:30"),
            ("2020", "2020"),
            ("text", "text"),
        ] {
            assert_eq!(exif_xmp_date(xmp), exif, "{xmp}");
        }
    }

    fn reading(json: &str) -> Reading {
        parse(json.as_bytes()).expect("ExifTool JSON")
    }

    #[test]
    fn reads_exiftool_json() {
        let read = reading(
            r#"[{"SourceFile":"x","File:ID-FileType:FileType":"PDF","PDF:Copy1:ID-Title:Title":true,
            "PDF:ID-Keywords:Keywords":1.50,"XMP-dc:ID-creator:Creator":["Ann","007"],"Odd":1}]"#,
        );
        assert_eq!(read.tags.len(), 4);
        let title: Vec<&Tag> = read.find("PDF", "Title", "Title").collect();
        assert!(title[0].reads_as("TRUE") && !title[0].reads_as("yes"));
        let keywords: Vec<&Tag> = read.find("PDF", "Keywords", "Keywords").collect();
        assert!(keywords[0].reads_as("1.50") && !keywords[0].reads_as("1.5"));
        let creator: Vec<&Tag> = read.find("XMP-dc", "creator", "Creator").collect();
        assert_eq!(
            creator[0].values,
            [Value::Text("Ann".to_owned()), Value::Text("007".to_owned())]
        );
        assert!(parse(b"[]").is_none());
        assert!(parse(b"not json").is_none());
    }

    #[test]
    fn refuses_errors_warnings_and_other_file_types() {
        let fine = reading(
            r#"[{"File:ID-FileType:FileType":"PDF","ExifTool:ID-Warning:Warning":"[minor] Something"}]"#,
        );
        assert!(judge(&fine, true).is_ok());
        assert!(warnings(&fine).is_empty());
        assert!(matches!(judge(&fine, false), Err(AppError::PdfToolFailed)));
        let illustrator = reading(r#"[{"File:ID-FileType:FileType":"AI"}]"#);
        assert!(judge(&illustrator, true).is_ok());
        for json in [
            r#"[{"File:ID-FileType:FileType":"PDF","ExifTool:ID-Error:Error":"File format error"}]"#,
            r#"[{"File:ID-FileType:FileType":"JPEG"}]"#,
            r#"[{"SourceFile":"x"}]"#,
        ] {
            assert!(
                matches!(
                    judge(&reading(json), true),
                    Err(AppError::VerificationFailed)
                ),
                "{json}"
            );
        }
        // A warning about anything but copied stream data refuses the copy whatever the original gives.
        let warned = reading(
            r#"[{"File:ID-FileType:FileType":"PDF","ExifTool:ID-Warning:Warning":"Error reading Info object"}]"#,
        );
        assert!(!about_copied_data(&warnings(&warned)));
    }

    #[test]
    fn knows_the_warnings_about_colour_profiles_by_their_wording() {
        let only = |text: &str| BTreeMap::from([(text.to_owned(), 1)]);
        for text in [
            "Corrupted ProfileDescription data",
            "Corrupted DeviceModelDesc data",
            "Corrupted ICC meta dictionary",
            "Truncated ICC meta dictionary",
            "Invalid ICC meta record size",
        ] {
            assert!(about_copied_data(&only(text)), "{text}");
        }
        // Content credentials are metadata, and their warning names no profile tag.
        for text in [
            "Corrupted Brotli 'jumd' data",
            "Corrupted Ricoh RMETA data",
            "Corrupted  data",
            "Corrupted data",
            "Corrupted ProfileDescription data in XMP",
        ] {
            assert!(!about_copied_data(&only(text)), "{text}");
        }
    }

    #[test]
    fn accepts_warnings_about_copied_data_the_original_gives_as_often() {
        let copy = reading(
            r#"[{"File:ID-FileType:FileType":"PDF",
            "ExifTool:ID-Warning:Warning":"Error inflating stream [x2]",
            "ExifTool:Copy1:ID-Warning:Warning":"Bad length ICC_Profile (length 2021161080)",
            "ExifTool:Copy2:ID-Warning:Warning":"[Minor] Ignored duplicate Info dictionary",
            "ExifTool:Copy3:ID-Warning:Warning":"Unsupported Filter /RunLengthDecode"}]"#,
        );
        let found = warnings(&copy);
        let counted = |entries: &[(&str, usize)]| -> BTreeMap<String, usize> {
            entries
                .iter()
                .map(|(text, count)| ((*text).to_owned(), *count))
                .collect()
        };
        assert_eq!(
            found,
            counted(&[
                ("Bad length ICC_Profile (length 2021161080)", 1),
                ("Error inflating stream", 2),
                ("Unsupported Filter /RunLengthDecode", 1),
            ])
        );
        assert!(about_copied_data(&found));
        let original = counted(&[
            ("Bad length ICC_Profile (length 2021161080)", 1),
            ("Error inflating stream", 3),
            ("Error reading Info object", 1),
            ("Unsupported Filter /RunLengthDecode", 1),
        ]);
        assert!(inherited(&found, &original));
        let fewer = counted(&[
            ("Bad length ICC_Profile (length 2021161080)", 1),
            ("Error inflating stream", 1),
            ("Unsupported Filter /RunLengthDecode", 1),
        ]);
        assert!(!inherited(&found, &fewer));
        assert!(!inherited(&found, &BTreeMap::new()));
    }

    #[test]
    fn strip_confirms_no_info_and_no_xmp() {
        let keys = BTreeSet::from([
            "/Author".to_owned(),
            "/PageMode".to_owned(),
            "/Company".to_owned(),
        ]);
        // The catalog's /PageMode reads as the same tag as an /Info /PageMode.
        let clean = reading(
            r#"[{"File:ID-FileType:FileType":"PDF","PDF:ID-PageMode:PageMode":"UseNone","PDF:ID-Count:PageCount":1}]"#,
        );
        assert!(confirm_strip(&clean, &keys).is_ok());
        for json in [
            r#"[{"PDF:Copy1:ID-Company:Company":"x"}]"#,
            r#"[{"PDF:ID-Author:Author":"x"}]"#,
            r#"[{"XMP-x:ID-xmptk:XMPToolkit":"x"}]"#,
        ] {
            assert!(confirm_strip(&reading(json), &keys).is_err(), "{json}");
        }
    }

    #[test]
    fn edit_confirms_fields_set_and_removed() {
        let removed = BTreeSet::from(["/Company".to_owned(), "/Subject".to_owned()]);
        let fields = BTreeMap::from([
            (Field::Title, vec!["New".to_owned()]),
            (Field::ModDate, vec!["2021-02-03T04:05:06Z".to_owned()]),
            (Field::Producer, vec!["Kept".to_owned()]),
        ]);
        let pdfa = PdfaId {
            part: "2".to_owned(),
            conformance: Some("B".to_owned()),
            amendment: None,
            revision: None,
        };
        let check = EditCheck {
            set: BTreeMap::from([(Field::Title, "New"), (Field::ModDate, "D:20210203040506Z")]),
            removed: &removed,
            packet: Some(WrittenPacket {
                fields: &fields,
                pdfa: Some(&pdfa),
            }),
            other_xmp: false,
        };
        let good = r#""PDF:Copy1:ID-Title:Title":"New","PDF:Copy1:ID-ModDate:ModifyDate":"2021:02:03 04:05:06Z",
            "XMP-dc:ID-title:Title":"New","XMP-xmp:ID-ModifyDate:ModifyDate":"2021:02:03 04:05:06Z",
            "XMP-pdf:ID-Producer:Producer":"Kept","XMP-pdfaid:ID-pdfaid3apart:Part":2,
            "XMP-pdfaid:ID-pdfaid3aconformance:Conformance":"B""#;
        assert!(confirm_edit(&reading(&format!("[{{{good}}}]")), &check).is_ok());
        for extra in [
            r#","PDF:ID-Company:Company":"x""#,
            r#","PDF:Copy2:ID-Title:Title":"New""#,
            r#","XMP-xmpMM:ID-DocumentID:DocumentID":"uuid:x""#,
            r#","XMP-dc:Copy1:ID-title:Title":"Old""#,
        ] {
            let json = format!("[{{{good}{extra}}}]");
            assert!(confirm_edit(&reading(&json), &check).is_err(), "{extra}");
        }
        let wrong = good.replace(
            r#""PDF:Copy1:ID-Title:Title":"New""#,
            r#""PDF:Copy1:ID-Title:Title":"Old""#,
        );
        assert!(confirm_edit(&reading(&format!("[{{{wrong}}}]")), &check).is_err());
        // XMP read from a page as well: the set fields must be among the values read, nothing more.
        let relaxed = EditCheck {
            other_xmp: true,
            ..check
        };
        let json = format!(
            r#"[{{{good},"XMP-dc:Copy1:ID-title:Title":"Page","XMP-dc:ID-subject:Subject":"x"}}]"#
        );
        assert!(confirm_edit(&reading(&json), &relaxed).is_ok());
        // No packet: no XMP at all.
        let none = EditCheck {
            set: BTreeMap::new(),
            removed: &removed,
            packet: None,
            other_xmp: false,
        };
        assert!(confirm_edit(&reading(r#"[{"PDF:ID-Title:Title":"x"}]"#), &none).is_ok());
        assert!(confirm_edit(&reading(r#"[{"XMP-dc:ID-title:Title":"x"}]"#), &none).is_err());
    }
}
