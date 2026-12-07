//! PDF Edit (PLAN §5.2): sets the document information fields and keeps the XMP packet in step.
//!
//! - `/Info` is rewritten with the requested values, and Edit writes every value it keeps itself: text as
//!   the text MetaForge reads (qpdf chooses the encoding, so a kept value may be stored differently while
//!   reading the same), anything else as it is. A plain `/Info` dictionary ([`is_info_dict`]) is replaced
//!   where it is; any other is replaced by a new one.
//! - When the catalog has an XMP packet, it is replaced by a short packet ([`xmp::packet`]) holding the
//!   fields of the new `/Info`, the values found only in the old packet for fields the request leaves
//!   alone, and the old packet's PDF/A identification. Nothing else of the old packet is kept. Edit adds
//!   no XMP to a file that has none.
//! - The first `/ID` string (the document's permanent identifier) is kept unless the request asks for a
//!   new one or qpdf's JSON does not give its bytes exactly; the second is always new and random.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::json::{JsonError, Node, PdfJson, PdfObject, is_reference, references, update_document};
use super::residue::{self, Edited, Policy};
use super::xmp::{self, Field, OldPacket};
use super::{
    Checked, INEXACT_TEXT, Qpdf, Verified, crosscheck, holds_text, is_info_dict, is_xmp_stream,
    json_error, judge, min_version_arg, pointer_counts, prepare_checked, random_id, reachable,
    read_changeable, save_checked, typed_as_other_part, unpack, verify_written, write_update,
};
use crate::engines::FieldEdit;
use crate::engines::timestamps::typed_time::TypedTime;
use crate::error::AppError;
use crate::prepared::CheckedChange;
use crate::registry::{FileId, FileRegistry};
use crate::safety::replace::{ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps};
use crate::safety::staging::{PrivateTempFile, StagingJournal};

/// Most characters a value set through Edit may have: what a report shows in full.
const MAX_VALUE_CHARS: usize = 4096;
/// Most bytes read from an XMP packet. Packets with embedded thumbnails reach a few megabytes.
const MAX_XMP_BYTES: usize = 16 * 1024 * 1024;

/// Why Edit refuses a file whose `/Info` dictionary other parts of the file also use.
const SHARED_INFO: &str = "This PDF's document information is stored in a way MetaForge cannot update safely, so it was not changed.";

/// Why Edit refuses a file whose catalog `/Metadata` is a stream other parts of the file also use.
const SHARED_XMP: &str = "This PDF's XMP metadata is stored in a way MetaForge cannot update safely, so it was not changed.";

/// What Edit changes. Every field is left as it is unless the request says otherwise; setting a text field
/// to an empty value clears it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PdfEditRequest {
    pub title: FieldEdit<String>,
    pub author: FieldEdit<String>,
    pub subject: FieldEdit<String>,
    pub keywords: FieldEdit<String>,
    /// The application the document was made in (`/Creator`, XMP `xmp:CreatorTool`).
    pub creator: FieldEdit<String>,
    /// The application that wrote the PDF (`/Producer`).
    pub producer: FieldEdit<String>,
    pub created: FieldEdit<TypedTime>,
    pub modified: FieldEdit<TypedTime>,
    /// Removes every `/Info` entry other than the fields above and `/Trapped`.
    pub remove_other_entries: bool,
    /// Also replaces the first `/ID` string, the document's permanent identifier, which otherwise stays
    /// and can link the copy to the original.
    pub new_document_id: bool,
    /// Must be `true` to edit a digitally signed PDF: the copy's signature will no longer be valid.
    pub allow_breaking_signature: bool,
}

/// What happens to one field.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    Leave,
    Clear,
    /// The new value: text, or a PDF date for the date fields.
    Set(String),
}

/// Edit (PLAN §5.2): sets the document information, replaces the document's XMP packet with one that
/// matches it, gives the copy a new second `/ID` string, and saves it through the safe-replace pipeline.
#[allow(clippy::too_many_arguments)]
pub fn save_pdf_edit(
    qpdf: &Qpdf,
    journal: &Arc<StagingJournal>,
    registry: &FileRegistry,
    id: FileId,
    request: &PdfEditRequest,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
    allow_cloud_recall: bool,
) -> Result<ReplaceOutcome, SaveError> {
    // The request is checked before the file is opened.
    let changes = changes(request)?;
    save_checked(
        qpdf,
        journal,
        registry,
        id,
        mode,
        final_os_times,
        allow_cloud_recall,
        |qpdf, input| edit_private(qpdf, input, request, &changes),
    )
}

/// Edit's work and checks, as [`save_pdf_edit`] does them, without saving: the checked copy stays in the
/// private folder, with the values it changes, until it is committed (two-phase saves, PLAN M6).
pub fn prepare_pdf_edit(
    qpdf: &Qpdf,
    registry: &FileRegistry,
    id: FileId,
    request: &PdfEditRequest,
    allow_cloud_recall: bool,
) -> Result<CheckedChange, AppError> {
    let changes = changes(request)?;
    prepare_checked(
        qpdf,
        registry,
        id,
        allow_cloud_recall,
        true,
        |qpdf, input| edit_private(qpdf, input, request, &changes),
    )
}

fn changes(request: &PdfEditRequest) -> Result<BTreeMap<Field, Change>, AppError> {
    let mut changes = BTreeMap::new();
    for (field, label, edit) in [
        (Field::Title, "title", &request.title),
        (Field::Author, "author", &request.author),
        (Field::Subject, "subject", &request.subject),
        (Field::Keywords, "keywords", &request.keywords),
        (Field::Creator, "creating application", &request.creator),
        (Field::Producer, "PDF producer", &request.producer),
    ] {
        changes.insert(field, text_change(label, edit)?);
    }
    for (field, edit) in [
        (Field::CreationDate, &request.created),
        (Field::ModDate, &request.modified),
    ] {
        let change = match edit {
            FieldEdit::Leave => Change::Leave,
            FieldEdit::Clear => Change::Clear,
            FieldEdit::Set { value } => Change::Set(xmp::pdf_date(*value)?),
        };
        changes.insert(field, change);
    }
    Ok(changes)
}

fn text_change(label: &str, edit: &FieldEdit<String>) -> Result<Change, AppError> {
    Ok(match edit {
        FieldEdit::Leave => Change::Leave,
        FieldEdit::Clear => Change::Clear,
        FieldEdit::Set { value } => {
            // Byte-order marks at the start (text pasted from a file can begin with one) are left out: PDF
            // readers take one there for the mark of the string's encoding and drop it, so they would read
            // the value differently.
            let value = value.trim_start_matches(|c| u32::from(c) == 0xFEFF);
            if value.is_empty() {
                return Ok(Change::Clear);
            }
            if value.chars().count() > MAX_VALUE_CHARS {
                return Err(AppError::InvalidProperty(format!(
                    "The {label} is too long: it may have at most 4,096 characters."
                )));
            }
            if !xmp::xml_safe(value) {
                return Err(AppError::InvalidProperty(format!(
                    "The {label} contains control characters that PDF metadata cannot hold."
                )));
            }
            Change::Set(value.to_owned())
        }
    })
}

fn edit_private(
    qpdf: &Qpdf,
    input: &PrivateTempFile,
    request: &PdfEditRequest,
    changes: &BTreeMap<Field, Change>,
) -> Result<Checked, AppError> {
    let (original, _) = read_changeable(qpdf, input, request.allow_breaking_signature)?;
    let min_version = min_version_arg(&original)?;
    // The original's first /ID string (a copy without object streams may have one qpdf made up).
    let (first_id, kept) = first_id(&original, !request.new_document_id)?;
    let unpacked = unpack(qpdf, input, &original)?;
    let (source, doc) = match &unpacked {
        Some(unpacked) => (&unpacked.file, &unpacked.doc),
        None => (input, &original),
    };

    let reachable = reachable(doc);
    let pointers = pointer_counts(doc, &reachable);
    refuse_shared_info(doc, &pointers)?;
    let old = old_info(doc).map_err(json_error)?;
    let entries = new_entries(&old, changes, request.remove_other_entries).map_err(json_error)?;
    let target = xmp_target(doc, &pointers)?;
    let old_packet = match &target {
        XmpTarget::Replace(reference) => {
            Some(show_stream(qpdf, source, reference)?.and_then(|bytes| xmp::read_packet(&bytes)))
        }
        XmpTarget::Absent => None,
    };
    let readable = old_packet.as_ref().and_then(Option::as_ref);
    let fields = packet_fields(&entries, changes, readable);
    let pdfa = readable.and_then(|p| p.pdfa.as_ref());
    let packet = match &target {
        XmpTarget::Replace(_) => xmp::packet(&fields, pdfa),
        XmpTarget::Absent => None,
    };

    let write = |first: &str| -> Result<(PrivateTempFile, String), AppError> {
        let update = edit_update(
            doc,
            &old,
            &entries,
            &target,
            packet.as_deref(),
            [first, &random_id()?],
        )?;
        write_update(
            qpdf,
            source,
            &update,
            min_version.as_deref(),
            first,
            unpacked.is_some(),
        )
    };
    // The second /ID string is found in the written bytes after the first ([`write_update`]). A kept
    // original may also occur in stream data qpdf copies (an older copy of the same document), and is then
    // replaced by a new one.
    let (output, second_id, first_id, id) = match write(&first_id) {
        Err(AppError::VerificationFailed) if kept => {
            let fresh = random_id()?;
            let (output, second_id) = write(&fresh)?;
            (output, second_id, fresh, FirstId::CouldNotKeep)
        }
        written => {
            let (output, second_id) = written?;
            let id = if kept { FirstId::Kept } else { FirstId::New };
            (output, second_id, first_id, id)
        }
    };

    let (written, verified) =
        verify_written(qpdf, input, &output, &original, [&first_id, &second_id])?;
    verify_edit(
        qpdf,
        &output,
        &written,
        &entries,
        &target,
        packet.as_deref(),
    )?;

    // Check 5: the previous values of the fields set or cleared, and the entries removed, searched for in
    // the copy's decoded strings and streams.
    let edited: BTreeMap<Field, Edited> = changes
        .iter()
        .filter_map(|(field, change)| match change {
            Change::Leave => None,
            Change::Clear => Some((*field, Edited::Cleared)),
            Change::Set(value) => Some((*field, Edited::Set(value))),
        })
        .collect();
    let removed_keys: BTreeSet<String> = old
        .entries
        .keys()
        .filter(|key| !entries.contains_key(*key))
        .cloned()
        .collect();
    let removed_values = residue::edit_removed(&old.entries, readable, &edited, &removed_keys);
    let policy = Policy::Edit {
        set: edited
            .iter()
            .filter(|(_, how)| matches!(how, Edited::Set(_)))
            .map(|(field, _)| *field)
            .collect(),
        cleared: edited
            .iter()
            .filter(|(_, how)| matches!(how, Edited::Cleared))
            .map(|(field, _)| *field)
            .collect(),
        removed_keys: &removed_keys,
        packet: packet.as_ref().map(|_| &fields),
    };
    let found = residue::search(qpdf, &output, &written, &removed_values, &policy)?;
    // Check 6: ExifTool reads the fields set as set and none of the entries removed.
    let check = crosscheck::EditCheck {
        set: changes
            .iter()
            .filter_map(|(field, change)| match change {
                Change::Set(value) => Some((*field, value.as_str())),
                _ => None,
            })
            .collect(),
        removed: &removed_keys,
        packet: packet.as_ref().map(|_| crosscheck::WrittenPacket {
            fields: &fields,
            pdfa,
        }),
        other_xmp: crosscheck::other_xmp(&written).map_err(|_| AppError::VerificationFailed)?,
    };
    crosscheck::confirm_edit(&crosscheck::read(qpdf, &output, input)?, &check)?;

    let removed = packet.is_none();
    let xmp_note = match (&target, &old_packet) {
        (XmpTarget::Absent, _) => XmpNote::None,
        (XmpTarget::Replace(_), Some(None) | None) => XmpNote::Unreadable { removed },
        (XmpTarget::Replace(_), Some(Some(old))) => XmpNote::Replaced {
            removed,
            pdfa_kept: old.pdfa.is_some(),
            pdfua_dropped: old.pdfua,
        },
    };
    // Other `/Metadata` entries that point to the document's packet now hold the new one (when the packet
    // is removed, qpdf leaves them out, so the output does not count them).
    let shared_xmp = match &target {
        XmpTarget::Replace(reference) if !removed => {
            metadata_entries_to(doc, &reachable, reference)?.saturating_sub(1)
        }
        _ => 0,
    };
    let mut notes = edit_notes(&verified, &xmp_note, id, shared_xmp);
    notes.extend(found);
    Ok(Checked { output, notes })
}

/// What happened to the original's first `/ID` string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FirstId {
    Kept,
    /// Asked for, or the original's could not be read exactly.
    New,
    /// The original's was to be kept but also occurs in copied stream data.
    CouldNotKeep,
}

/// Refuses a file whose document information dictionary, or an object one of its values points to, is
/// also pointed to by something else the file uses (another entry, or the dictionary itself through its
/// values). Changing it where it is would change that other part too, and a new dictionary would leave the
/// old one, with every value Edit clears or replaces, in the copy. Values of the dictionary may share an
/// object among themselves (Apple's writer gives both dates one). An `/Info` that is not a dictionary of
/// information (such as one pointing to the page tree) is not looked at: Edit keeps nothing of it.
fn refuse_shared_info(doc: &PdfJson, pointers: &BTreeMap<&str, usize>) -> Result<(), AppError> {
    let trailer = doc.trailer().map_err(json_error)?;
    let Some(info) = trailer.dict().and_then(|d| d.get("/Info")).cloned() else {
        return Ok(());
    };
    let reference = info.as_text().filter(|text| is_reference(text));
    let object = match &reference {
        Some(reference) => match doc.object(reference).transpose().map_err(json_error)? {
            Some(object) => object,
            None => return Ok(()),
        },
        None => PdfObject::Value(info),
    };
    let PdfObject::Value(Node::Dict(dict)) = &object else {
        return Ok(());
    };
    if typed_as_other_part(doc, dict).map_err(json_error)? {
        return Ok(());
    }
    let pointed = |target: &str| pointers.get(target).copied().unwrap_or(0);
    if reference.as_deref().is_some_and(|r| pointed(r) > 1) {
        return Err(AppError::UnsupportedFormat(SHARED_INFO.to_owned()));
    }
    // How often the dictionary's own values (at any depth) point to each object.
    let text = serde_json::to_string(&object).map_err(|_| AppError::PdfToolFailed)?;
    let mut own: BTreeMap<&str, usize> = BTreeMap::new();
    for target in references(&text) {
        *own.entry(target).or_default() += 1;
    }
    if own.iter().any(|(target, &count)| pointed(target) > count) {
        return Err(AppError::UnsupportedFormat(SHARED_INFO.to_owned()));
    }
    Ok(())
}

/// `node` with its `u:` text written so that qpdf stores exactly that text and its JSON reads it back the
/// same: printable ASCII stays `u:` text, anything else becomes UTF-16BE with a byte-order mark
/// (`b:feff...`). Left to qpdf, text that PDFDocEncoding can hold is stored in it, and qpdf's JSON shows
/// such a string as `b:` hex once more than a fifth of its bytes are not ASCII (a short name with an
/// accented letter).
fn exact_text(node: &Node) -> Result<Node, JsonError> {
    Ok(match node {
        Node::Dict(dict) => Node::Dict(
            dict.iter()
                .map(|(key, value)| Ok((key.clone(), exact_text(value)?)))
                .collect::<Result<_, JsonError>>()?,
        ),
        Node::Array(items) => Node::Array(items.iter().map(exact_text).collect::<Result<_, _>>()?),
        Node::Leaf(_) => {
            let text = node.as_text();
            match text.as_deref().and_then(|t| t.strip_prefix("u:")) {
                Some(text) if !text.bytes().all(|b| (0x20..=0x7E).contains(&b)) => {
                    let mut hex = String::from("b:feff");
                    for unit in text.encode_utf16() {
                        hex.push_str(&format!("{unit:04x}"));
                    }
                    Node::string(&hex)?
                }
                _ => node.clone(),
            }
        }
    })
}

/// How many `/Metadata` entries in the objects qpdf writes (`reachable`) point to `reference`.
fn metadata_entries_to(
    doc: &PdfJson,
    reachable: &BTreeSet<&str>,
    reference: &str,
) -> Result<usize, AppError> {
    let mut count = 0;
    for key in reachable {
        let Some(raw) = doc.objects.get(*key) else {
            continue;
        };
        if !raw.get().contains("/Metadata") {
            continue;
        }
        let object = PdfObject::parse(raw).map_err(json_error)?;
        object.node().for_each_dict(&mut |dict| {
            if dict
                .get("/Metadata")
                .and_then(Node::as_text)
                .is_some_and(|text| text == reference)
            {
                count += 1;
            }
        });
    }
    Ok(count)
}

/// Where the document information is and what it holds.
struct OldInfo {
    /// The `/Info` dictionary's `"N G R"` when it may be replaced where it is ([`is_info_dict`]).
    in_place: Option<String>,
    /// Its entries, references to plain values resolved: Edit writes every value it keeps itself.
    entries: BTreeMap<String, Node>,
}

fn old_info(doc: &PdfJson) -> Result<OldInfo, JsonError> {
    let mut old = OldInfo {
        in_place: None,
        entries: BTreeMap::new(),
    };
    let trailer = doc.trailer()?;
    let Some(info) = trailer.dict().and_then(|d| d.get("/Info")).cloned() else {
        return Ok(old);
    };
    let reference = info.as_text().filter(|text| is_reference(text));
    let object = match &reference {
        Some(reference) => match doc.object(reference).transpose()? {
            Some(object) => object,
            None => return Ok(old),
        },
        None => PdfObject::Value(info),
    };
    if reference.is_some() && is_info_dict(&object) {
        old.in_place = reference;
    }
    let PdfObject::Value(Node::Dict(dict)) = object else {
        return Ok(old);
    };
    // A dictionary typed as something else is some other part of the document, not information.
    if typed_as_other_part(doc, &dict)? {
        return Ok(old);
    }
    for (key, value) in dict {
        let value = match value.as_text().filter(|text| is_reference(text)) {
            Some(target) => match doc.object(&target).transpose()? {
                // A reference to an object the file does not have reads as null: qpdf writes no entry.
                None => continue,
                Some(PdfObject::Value(leaf @ Node::Leaf(_))) => leaf,
                Some(_) => value,
            },
            None => value,
        };
        // qpdf leaves out an entry whose value is null.
        if value.raw_text() == Some("null") {
            continue;
        }
        old.entries.insert(key, value);
    }
    Ok(old)
}

fn new_entries(
    old: &OldInfo,
    changes: &BTreeMap<Field, Change>,
    remove_other_entries: bool,
) -> Result<BTreeMap<String, Node>, JsonError> {
    let mut entries = old.entries.clone();
    if remove_other_entries {
        entries.retain(|key, _| Field::from_info_key(key).is_some());
    }
    for (field, change) in changes {
        match change {
            Change::Leave => {}
            Change::Clear => {
                entries.remove(field.info_key());
            }
            Change::Set(text) => {
                entries.insert(
                    field.info_key().to_owned(),
                    Node::string(&format!("u:{text}"))?,
                );
            }
        }
    }
    Ok(entries)
}

/// The fields of the packet Edit writes: each field's value in the new `/Info` when XMP can hold it; for a
/// field the request leaves alone and `/Info` cannot give, its value in the old packet.
fn packet_fields(
    entries: &BTreeMap<String, Node>,
    changes: &BTreeMap<Field, Change>,
    old: Option<&OldPacket>,
) -> BTreeMap<Field, Vec<String>> {
    let mut fields = BTreeMap::new();
    for field in Field::ALL {
        let change = changes.get(&field).unwrap_or(&Change::Leave);
        let from_info = entries
            .get(field.info_key())
            .and_then(|value| xmp_value(field, value));
        let value = match change {
            Change::Clear => None,
            Change::Set(_) => from_info,
            Change::Leave => from_info.or_else(|| old.and_then(|p| p.fields.get(&field).cloned())),
        };
        if let Some(value) = value {
            fields.insert(field, value);
        }
    }
    fields
}

/// An `/Info` value as the XMP value of `field`: text for text fields, an XMP date for the dates, `True`,
/// `False` or `Unknown` for `/Trapped`. `None` when it has no such form.
fn xmp_value(field: Field, value: &Node) -> Option<Vec<String>> {
    let text = value.as_text()?;
    if field == Field::Trapped {
        return matches!(text.as_str(), "/True" | "/False" | "/Unknown")
            .then(|| vec![text[1..].to_owned()]);
    }
    let text = text.strip_prefix("u:")?;
    if field.is_date() {
        return xmp::xmp_date(text).map(|date| vec![date]);
    }
    xmp::xml_safe(text).then(|| vec![text.to_owned()])
}

/// What happens to the document's XMP packet.
#[derive(Clone, Debug, PartialEq, Eq)]
enum XmpTarget {
    /// The catalog has no `/Metadata` stream (none, or one that is not a stream): nothing is written.
    Absent,
    /// The catalog's `/Metadata` stream (`"N G R"`), replaced by the new packet or emptied.
    Replace(String),
}

fn xmp_target(doc: &PdfJson, pointers: &BTreeMap<&str, usize>) -> Result<XmpTarget, AppError> {
    let Some(catalog) = doc.catalog().map_err(json_error)? else {
        return Ok(XmpTarget::Absent);
    };
    let Some(reference) = catalog
        .dict()
        .and_then(|d| d.get("/Metadata"))
        .and_then(Node::as_text)
        .filter(|text| is_reference(text))
    else {
        return Ok(XmpTarget::Absent);
    };
    let Some(target) = doc.object(&reference).transpose().map_err(json_error)? else {
        return Ok(XmpTarget::Absent);
    };
    if !target.is_stream() {
        return Ok(XmpTarget::Absent);
    }
    // An XMP stream is metadata wherever else it is used (as Strip treats it). An untyped stream is
    // replaced only when nothing but the catalog's entry points to it.
    if is_xmp_stream(&target) || pointers.get(reference.as_str()) == Some(&1) {
        Ok(XmpTarget::Replace(reference))
    } else {
        Err(AppError::UnsupportedFormat(SHARED_XMP.to_owned()))
    }
}

/// The decoded data of the stream `reference` in a private file, or `None` when qpdf cannot decode it
/// without repairing anything, or it is larger than [`MAX_XMP_BYTES`].
pub(super) fn show_stream(
    qpdf: &Qpdf,
    file: &PrivateTempFile,
    reference: &str,
) -> Result<Option<Vec<u8>>, AppError> {
    let mut parts = reference.split(' ');
    let (Some(number), Some(generation)) = (parts.next(), parts.next()) else {
        return Err(AppError::PdfToolFailed);
    };
    let object = format!("--show-object={number},{generation}");
    let ran = match qpdf.run(
        &[&object, "--filtered-stream-data", file.name()],
        MAX_XMP_BYTES,
    ) {
        Ok(ran) => ran,
        Err(AppError::ArchiveLimitExceeded) => return Ok(None),
        Err(error) => return Err(error),
    };
    match judge(&ran, &[file.name()]) {
        Ok(judgement) if !judgement.needs_repair() => Ok(Some(ran.stdout)),
        Ok(_) | Err(AppError::PdfDamaged) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The first `/ID` string for the copy, as lowercase hex, and whether it is the original's. The original's
/// is kept when `keep` is set and qpdf's JSON gives its bytes exactly (`b:`); otherwise it is new.
fn first_id(doc: &PdfJson, keep: bool) -> Result<(String, bool), AppError> {
    if keep {
        let trailer = doc.trailer().map_err(json_error)?;
        let first = trailer
            .dict()
            .and_then(|d| d.get("/ID"))
            .and_then(Node::as_array)
            .and_then(<[Node]>::first)
            .and_then(Node::as_text);
        if let Some(hex) = first
            .as_deref()
            .and_then(|text| text.strip_prefix("b:"))
            .map(str::to_ascii_lowercase)
            && (2..=128).contains(&hex.len())
            && hex.len().is_multiple_of(2)
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Ok((hex, true));
        }
    }
    Ok((random_id()?, false))
}

/// The update for Edit: the new `/Info` (where the old one was, or as a new object), the new XMP packet in
/// place of the old one (or the old one emptied), and a trailer pointing to them with `ids` as its `/ID`.
fn edit_update(
    doc: &PdfJson,
    old: &OldInfo,
    entries: &BTreeMap<String, Node>,
    xmp: &XmpTarget,
    packet: Option<&[u8]>,
    ids: [&str; 2],
) -> Result<Vec<u8>, AppError> {
    let mut replacements = BTreeMap::new();
    let new_object = format!("{} 0 R", doc.max_object_id.saturating_add(1));
    let info = if entries.is_empty() {
        // Other parts pointing to a plain old /Info read null rather than its old values.
        if let Some(target) = &old.in_place {
            replacements.insert(
                format!("obj:{target}"),
                PdfObject::Value(Node::null().map_err(json_error)?),
            );
        }
        None
    } else {
        let target = old.in_place.clone().unwrap_or_else(|| new_object.clone());
        replacements.insert(
            format!("obj:{target}"),
            PdfObject::Value(exact_text(&Node::Dict(entries.clone())).map_err(json_error)?),
        );
        Some(target)
    };
    if let XmpTarget::Replace(target) = xmp {
        let object = match packet {
            Some(data) => PdfObject::StreamData {
                dict: Node::Dict(BTreeMap::from([
                    (
                        "/Subtype".to_owned(),
                        Node::string("/XML").map_err(json_error)?,
                    ),
                    (
                        "/Type".to_owned(),
                        Node::string("/Metadata").map_err(json_error)?,
                    ),
                ])),
                data: data.to_vec(),
            },
            None => PdfObject::Value(Node::null().map_err(json_error)?),
        };
        replacements.insert(format!("obj:{target}"), object);
    }

    let mut trailer = doc.trailer().map_err(json_error)?;
    let dict = trailer
        .node_mut()
        .as_dict_mut()
        .ok_or(AppError::PdfToolFailed)?;
    match &info {
        Some(target) => {
            dict.insert(
                "/Info".to_owned(),
                Node::string(target).map_err(json_error)?,
            );
        }
        None => {
            dict.remove("/Info");
        }
    }
    dict.insert(
        "/ID".to_owned(),
        Node::Array(vec![
            Node::string(&format!("b:{}", ids[0])).map_err(json_error)?,
            Node::string(&format!("b:{}", ids[1])).map_err(json_error)?,
        ]),
    );
    // Without /Size the output would have none; qpdf writes the right value when the key is there.
    if !dict.contains_key("/Size") {
        dict.insert(
            "/Size".to_owned(),
            Node::number(&doc.max_object_id.saturating_add(2).to_string()).map_err(json_error)?,
        );
    }
    replacements.insert("trailer".to_owned(), trailer);

    // Text in a rewritten object would come back in qpdf's encoding; only the new /Info may hold it.
    let info_key = info.map(|target| format!("obj:{target}"));
    if replacements
        .iter()
        .any(|(key, object)| Some(key) != info_key.as_ref() && holds_text(object.node()))
    {
        return Err(AppError::UnsupportedFormat(INEXACT_TEXT.to_owned()));
    }
    update_document(&doc.header, &replacements).map_err(json_error)
}

/// Edit's own checks of an output that passed [`verify_written`]: `/Info` holds exactly the entries Edit
/// wrote, and the document's XMP packet is byte for byte the one Edit wrote (or gone, when it was emptied).
fn verify_edit(
    qpdf: &Qpdf,
    output: &PrivateTempFile,
    written: &PdfJson,
    entries: &BTreeMap<String, Node>,
    xmp: &XmpTarget,
    packet: Option<&[u8]>,
) -> Result<(), AppError> {
    let failed = |_| AppError::VerificationFailed;
    let trailer = written.trailer().map_err(failed)?;
    match trailer.dict().and_then(|d| d.get("/Info")) {
        None if entries.is_empty() => {}
        None => return Err(AppError::VerificationFailed),
        Some(info) => {
            let Some(Node::Dict(found)) = written.resolve(info).map_err(failed)? else {
                return Err(AppError::VerificationFailed);
            };
            if found.keys().ne(entries.keys())
                || entries
                    .iter()
                    .any(|(key, value)| !same_value(value, &found[key]))
            {
                return Err(AppError::VerificationFailed);
            }
        }
    }
    if let XmpTarget::Replace(_) = xmp {
        let catalog = written
            .catalog()
            .map_err(failed)?
            .ok_or(AppError::VerificationFailed)?;
        let entry = catalog
            .dict()
            .and_then(|d| d.get("/Metadata"))
            .and_then(Node::as_text);
        match (packet, entry) {
            (None, None) => {}
            (Some(bytes), Some(reference)) if is_reference(&reference) => {
                if show_stream(qpdf, output, &reference)?.as_deref() != Some(bytes) {
                    return Err(AppError::VerificationFailed);
                }
            }
            _ => return Err(AppError::VerificationFailed),
        }
    }
    Ok(())
}

/// Whether a value read back from the output is the value Edit wrote: text compares as text (qpdf chooses
/// its encoding), a reference only as a reference (qpdf renumbers objects), any other leaf exactly, and a
/// dictionary or array item by item.
fn same_value(expected: &Node, found: &Node) -> bool {
    match (expected, found) {
        (Node::Leaf(expected), Node::Leaf(found)) => {
            let text = |raw: &str| serde_json::from_str::<String>(raw).ok();
            match (text(expected.get()), text(found.get())) {
                (Some(e), Some(f)) if is_reference(&e) => is_reference(&f),
                (Some(e), Some(f)) => e == f,
                _ => expected.get() == found.get(),
            }
        }
        (Node::Dict(expected), Node::Dict(found)) => {
            expected.len() == found.len()
                && expected
                    .iter()
                    .all(|(key, value)| found.get(key).is_some_and(|f| same_value(value, f)))
        }
        (Node::Array(expected), Node::Array(found)) => {
            expected.len() == found.len()
                && expected.iter().zip(found).all(|(e, f)| same_value(e, f))
        }
        _ => false,
    }
}

/// What to say about the XMP packet.
enum XmpNote {
    None,
    /// The old packet could not be read, so nothing of it was kept.
    Unreadable {
        /// Nothing was left to write, so the packet was removed.
        removed: bool,
    },
    Replaced {
        /// Nothing was left to write, so the packet was removed.
        removed: bool,
        pdfa_kept: bool,
        pdfua_dropped: bool,
    },
}

/// Sentences for the user about what Edit changed beyond the fields asked for, and what it left in place;
/// `verified` is what the check of the copy found.
/// `shared_xmp` counts the other `/Metadata` entries that hold the new packet.
fn edit_notes(verified: &Verified, xmp: &XmpNote, id: FirstId, shared_xmp: usize) -> Vec<String> {
    let kept = &verified.kept;
    let mut notes = Vec::new();
    if verified.inherited_damage {
        notes.push(
            "Some content in this PDF (such as a picture or a page's drawing) was already damaged in the original; it was copied unchanged."
                .to_owned(),
        );
    }
    if kept.signed {
        notes.push("The digital signature in this PDF is not valid in the edited copy.".to_owned());
    }
    match xmp {
        XmpNote::None => {}
        XmpNote::Unreadable { removed } => notes.push(
            if *removed {
                "MetaForge could not read this PDF's XMP metadata, so it was removed (with anything stored only there, such as a PDF/A claim)."
            } else {
                "MetaForge could not read this PDF's XMP metadata, so it was replaced without keeping anything from it (such as values stored only there, or a PDF/A claim)."
            }
            .to_owned(),
        ),
        XmpNote::Replaced {
            removed,
            pdfa_kept,
            pdfua_dropped,
        } => {
            if *removed {
                notes.push(
                    "This PDF's XMP metadata was removed, as none of the document information it would hold is left."
                        .to_owned(),
                );
            } else {
                notes.push(
                    "This PDF's XMP metadata was replaced with a short version that holds only the document information; anything else it held, such as editing history and document IDs, was removed."
                        .to_owned(),
                );
            }
            if *pdfa_kept {
                notes.push(
                    "This PDF claims to be an archival PDF (PDF/A). The edited copy keeps the claim, but MetaForge does not check the PDF/A rules, so a PDF/A checker may no longer accept it."
                        .to_owned(),
                );
            }
            if *pdfua_dropped {
                notes.push(
                    "This PDF was marked as accessible (PDF/UA) in its XMP metadata; the edited copy no longer carries that mark."
                        .to_owned(),
                );
            }
        }
    }
    match id {
        FirstId::Kept => notes.push(
            "The copy keeps the original's permanent file identifier, which can link the two files."
                .to_owned(),
        ),
        FirstId::CouldNotKeep => notes.push(
            "MetaForge could not keep this PDF's permanent file identifier (the file also holds it elsewhere), so the copy has a new one."
                .to_owned(),
        ),
        FirstId::New => {}
    }
    let other_metadata = kept
        .metadata_keys
        .saturating_sub(usize::from(kept.catalog_xmp) + shared_xmp)
        + kept.piece_info
        + kept.last_modified
        + kept.thumbnails
        + kept.producer_info;
    if other_metadata > 0 {
        notes.push(
            "This PDF also has metadata that Edit does not change (XMP attached to pages or pictures, application data, thumbnails, or details of included files, merged documents or layers); Strip removes it."
                .to_owned(),
        );
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::value::RawValue;

    fn doc(objects: &str) -> PdfJson {
        let text = format!(
            r#"{{"version":2,"pages":[{{}}],"encrypt":{{"encrypted":false}},
               "qpdf":[{{"jsonversion":2,"pdfversion":"1.7","maxobjectid":9}},{{{objects}}}]}}"#
        );
        PdfJson::parse(text.as_bytes()).unwrap()
    }

    fn leaf(text: &str) -> Node {
        Node::Leaf(RawValue::from_string(text.to_owned()).unwrap())
    }

    fn set(value: &str) -> FieldEdit<String> {
        FieldEdit::Set {
            value: value.to_owned(),
        }
    }

    #[test]
    fn checks_values_before_anything_is_read() {
        let mut request = PdfEditRequest {
            title: set(""),
            author: FieldEdit::Clear,
            subject: set("Subject"),
            ..PdfEditRequest::default()
        };
        let found = changes(&request).unwrap();
        assert_eq!(found[&Field::Title], Change::Clear);
        assert_eq!(found[&Field::Author], Change::Clear);
        assert_eq!(found[&Field::Subject], Change::Set("Subject".to_owned()));
        assert_eq!(found[&Field::Keywords], Change::Leave);

        request.title = set(&"x".repeat(MAX_VALUE_CHARS + 1));
        assert!(
            matches!(changes_err(&request), AppError::InvalidProperty(m) if m.contains("title"))
        );
        request.title = set("bell\u{7}");
        assert!(
            matches!(changes_err(&request), AppError::InvalidProperty(m) if m.contains("control"))
        );
        // Byte-order marks at the start are left out, and a value of nothing else clears the field.
        request.title = set("\u{FEFF}\u{FEFF}Report\u{FEFF}");
        request.author = set("\u{FEFF}");
        let found = changes(&request).unwrap();
        assert_eq!(
            found[&Field::Title],
            Change::Set("Report\u{FEFF}".to_owned())
        );
        assert_eq!(found[&Field::Author], Change::Clear);
        request.title = FieldEdit::Leave;
        request.created = FieldEdit::Set {
            value: TypedTime::parse_iso("2020-06-30T08:15:30+02:00").unwrap(),
        };
        assert_eq!(
            changes(&request).unwrap()[&Field::CreationDate],
            Change::Set("D:20200630081530+02'00'".to_owned())
        );
    }

    fn changes_err(request: &PdfEditRequest) -> AppError {
        changes(request).unwrap_err()
    }

    #[test]
    fn reads_the_old_information_and_resolves_plain_references() {
        let plain = doc(r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
                "obj:2 0 R":{"value":{"/Title":"u:Old","/Author":"u:Jane Example","/Custom":"u:Kept"}},
                "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":3}}"#);
        let old = old_info(&plain).unwrap();
        assert_eq!(old.in_place.as_deref(), Some("2 0 R"));
        assert_eq!(old.entries.len(), 3);

        let pointing = doc(r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
                "obj:2 0 R":{"value":{"/Title":"3 0 R","/Gone":"8 0 R","/Empty":null,"/List":"4 0 R"}},
                "obj:3 0 R":{"value":"u:Resolved"},
                "obj:4 0 R":{"value":["u:a"]},
                "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":5}}"#);
        let old = old_info(&pointing).unwrap();
        // Not plain (it holds references), so a new /Info replaces it.
        assert_eq!(old.in_place, None);
        assert_eq!(
            old.entries["/Title"].as_text().as_deref(),
            Some("u:Resolved")
        );
        assert_eq!(old.entries["/List"].as_text().as_deref(), Some("4 0 R"));
        assert!(!old.entries.contains_key("/Gone") && !old.entries.contains_key("/Empty"));

        let hostile = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"1 0 R"}},
                "trailer":{"value":{"/Root":"1 0 R","/Info":"1 0 R","/Size":2}}"#,
        );
        let old = old_info(&hostile).unwrap();
        assert!(old.in_place.is_none() && old.entries.is_empty());
    }

    #[test]
    fn builds_the_packet_fields_from_info_then_the_old_packet() {
        let entries = BTreeMap::from([
            ("/Title".to_owned(), leaf(r#""u:New Title""#)),
            ("/ModDate".to_owned(), leaf(r#""u:D:20200630081530Z""#)),
            ("/Producer".to_owned(), leaf(r#""b:00ff""#)),
            ("/Trapped".to_owned(), leaf(r#""/False""#)),
        ]);
        let mut changes: BTreeMap<Field, Change> =
            Field::ALL.into_iter().map(|f| (f, Change::Leave)).collect();
        changes.insert(Field::Title, Change::Set("New Title".to_owned()));
        changes.insert(Field::Author, Change::Clear);
        let old = OldPacket {
            fields: BTreeMap::from([
                (Field::Title, vec!["Old Title".to_owned()]),
                (Field::Author, vec!["Jane Example".to_owned()]),
                (Field::Subject, vec!["Only in XMP".to_owned()]),
                (Field::Producer, vec!["Old Producer".to_owned()]),
            ]),
            ..OldPacket::default()
        };
        let fields = packet_fields(&entries, &changes, Some(&old));
        assert_eq!(
            fields,
            BTreeMap::from([
                (Field::Title, vec!["New Title".to_owned()]),
                // Kept from the old packet: /Info has none, or none XMP can hold.
                (Field::Subject, vec!["Only in XMP".to_owned()]),
                (Field::Producer, vec!["Old Producer".to_owned()]),
                (Field::ModDate, vec!["2020-06-30T08:15:30Z".to_owned()]),
                (Field::Trapped, vec!["False".to_owned()]),
            ])
        );
    }

    #[test]
    fn keeps_the_first_id_only_when_its_bytes_are_known() {
        let with = |id: &str| {
            doc(&format!(
                r#""obj:1 0 R":{{"value":{{"/Type":"/Catalog"}}}},
                   "trailer":{{"value":{{"/Root":"1 0 R","/Size":2,"/ID":[{id},"b:00"]}}}}"#
            ))
        };
        let original = "00AB".repeat(8);
        assert_eq!(
            first_id(&with(&format!(r#""b:{original}""#)), true).unwrap(),
            (original.to_ascii_lowercase(), true)
        );
        let (fresh, kept) = first_id(&with(&format!(r#""b:{original}""#)), false).unwrap();
        assert!(!kept && fresh.len() == 32);
        assert!(!first_id(&with(r#""u:text""#), true).unwrap().1);
        assert!(!first_id(&with(r#""b:""#), true).unwrap().1);
        assert_eq!(
            first_id(&with(r#""b:00AB""#), true).unwrap(),
            ("00ab".to_owned(), true)
        );
        assert!(
            first_id(&with(&format!(r#""b:{}""#, "ab".repeat(64))), true)
                .unwrap()
                .1
        );
        assert!(
            !first_id(&with(&format!(r#""b:{}""#, "ab".repeat(65))), true)
                .unwrap()
                .1
        );
    }

    #[test]
    fn edit_update_rewrites_only_info_xmp_and_trailer() {
        let source = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Metadata":"3 0 R","/Lang":"u:en"}},
                "obj:2 0 R":{"value":{"/Author":"u:Jane Example"}},
                "obj:3 0 R":{"stream":{"dict":{"/Type":"/Metadata","/Subtype":"/XML","/Filter":"/FlateDecode","/Length":9}}},
                "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":4}}"#,
        );
        let old = old_info(&source).unwrap();
        let entries = BTreeMap::from([("/Title".to_owned(), leaf(r#""u:\u0422""#))]);
        let target = target_of(&source).unwrap();
        assert_eq!(target, XmpTarget::Replace("3 0 R".to_owned()));
        let update = edit_update(
            &source,
            &old,
            &entries,
            &target,
            Some(b"<x/>"),
            ["ab".repeat(16).as_str(), "cd".repeat(16).as_str()],
        )
        .unwrap();
        let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
        let objects = update["qpdf"][1].as_object().unwrap();
        let mut keys: Vec<&str> = objects.keys().map(String::as_str).collect();
        keys.sort_unstable();
        // The catalog, which holds text, is not rewritten.
        assert_eq!(keys, ["obj:2 0 R", "obj:3 0 R", "trailer"]);
        // Text other than printable ASCII is written as UTF-16BE, so qpdf stores exactly that.
        assert_eq!(objects["obj:2 0 R"]["value"]["/Title"], "b:feff0422");
        assert_eq!(
            objects["obj:3 0 R"]["stream"],
            serde_json::json!({"dict":{"/Subtype":"/XML","/Type":"/Metadata"},"data":"PHgvPg=="})
        );
        assert_eq!(objects["trailer"]["value"]["/Info"], "2 0 R");

        // Nothing left: the old /Info and the XMP stream are emptied, and the trailer loses /Info.
        let update =
            edit_update(&source, &old, &BTreeMap::new(), &target, None, ["ab", "cd"]).unwrap();
        let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
        let objects = update["qpdf"][1].as_object().unwrap();
        assert_eq!(objects["obj:2 0 R"], serde_json::json!({"value": null}));
        assert_eq!(objects["obj:3 0 R"], serde_json::json!({"value": null}));
        assert!(objects["trailer"]["value"].get("/Info").is_none());
    }

    #[test]
    fn a_new_info_object_is_made_when_the_old_one_is_not_plain() {
        let source = doc(r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
                "obj:2 0 R":{"value":{"/Author":"3 0 R"}},
                "obj:3 0 R":{"value":"u:Jane Example"},
                "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R"}}"#);
        let old = old_info(&source).unwrap();
        let entries = new_entries(&old, &BTreeMap::new(), false).unwrap();
        let update = edit_update(
            &source,
            &old,
            &entries,
            &XmpTarget::Absent,
            None,
            ["ab", "cd"],
        )
        .unwrap();
        let update: serde_json::Value = serde_json::from_slice(&update).unwrap();
        let objects = update["qpdf"][1].as_object().unwrap();
        assert_eq!(objects["obj:10 0 R"]["value"]["/Author"], "u:Jane Example");
        assert_eq!(objects["trailer"]["value"]["/Info"], "10 0 R");
        assert_eq!(objects["trailer"]["value"]["/Size"], 11);
        assert!(!objects.contains_key("obj:2 0 R"));
    }

    #[test]
    fn refuses_shared_untyped_xmp_streams_and_ignores_values() {
        let shared = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Metadata":"2 0 R","/Pages":"3 0 R"}},
                "obj:2 0 R":{"stream":{"dict":{"/Length":4}}},
                "obj:3 0 R":{"value":{"/Type":"/Pages","/Kids":[],"/Count":0,"/Content":"2 0 R"}},
                "trailer":{"value":{"/Root":"1 0 R","/Size":4}}"#,
        );
        assert_eq!(
            target_of(&shared),
            Err(AppError::UnsupportedFormat(SHARED_XMP.to_owned()))
        );
        let alone = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Metadata":"2 0 R"}},
                "obj:2 0 R":{"stream":{"dict":{"/Length":4}}},
                "trailer":{"value":{"/Root":"1 0 R","/Size":3}}"#,
        );
        assert_eq!(
            target_of(&alone).unwrap(),
            XmpTarget::Replace("2 0 R".to_owned())
        );
        let value = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Metadata":"2 0 R"}},
                "obj:2 0 R":{"value":{"/A":1}},
                "trailer":{"value":{"/Root":"1 0 R","/Size":3}}"#,
        );
        assert_eq!(target_of(&value).unwrap(), XmpTarget::Absent);
    }

    #[test]
    fn compares_values_as_qpdf_writes_them_back() {
        assert!(same_value(&leaf(r#""u:A""#), &leaf(r#""u:A""#)));
        assert!(!same_value(&leaf(r#""u:A""#), &leaf(r#""u:B""#)));
        assert!(same_value(&leaf(r#""4 0 R""#), &leaf(r#""9 0 R""#)));
        assert!(!same_value(&leaf(r#""4 0 R""#), &leaf(r#""u:4""#)));
        assert!(same_value(&leaf("612.50"), &leaf("612.50")));
        assert!(!same_value(&leaf("612.50"), &leaf("612.5")));
        let list =
            |text: &str| Node::parse(&RawValue::from_string(text.to_owned()).unwrap()).unwrap();
        assert!(same_value(&list(r#"["u:a",1]"#), &list(r#"["u:a",1]"#)));
        assert!(!same_value(&list(r#"["u:a",1]"#), &list(r#"["u:b",1]"#)));
        assert!(same_value(&list(r#"["4 0 R"]"#), &list(r#"["7 0 R"]"#)));
        // A list or dictionary that holds a reference is still compared item by item.
        assert!(!same_value(
            &list(r#"["4 0 R","u:a"]"#),
            &list(r#"["7 0 R","u:b"]"#)
        ));
        assert!(!same_value(&list(r#"["4 0 R"]"#), &list(r#"["7 0 R",1]"#)));
        assert!(same_value(
            &list(r#"{"/A":"4 0 R","/B":[1,"u:x"]}"#),
            &list(r#"{"/A":"8 0 R","/B":[1,"u:x"]}"#)
        ));
        assert!(!same_value(
            &list(r#"{"/A":"4 0 R","/B":[1,"u:x"]}"#),
            &list(r#"{"/A":"8 0 R","/C":[1,"u:x"]}"#)
        ));
    }

    #[test]
    fn refuses_document_information_other_parts_also_use() {
        let check = |objects: &str| {
            let doc = doc(objects);
            let reachable = reachable(&doc);
            refuse_shared_info(&doc, &pointer_counts(&doc, &reachable))
        };
        let refused = Err(AppError::UnsupportedFormat(SHARED_INFO.to_owned()));
        // Only the trailer points to it.
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
                   "obj:2 0 R":{"value":{"/Author":"u:Jane Example","/Title":"3 0 R"}},
                   "obj:3 0 R":{"value":"u:Title"},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":4}}"#
            ),
            Ok(())
        );
        // Another part of the document uses it (here as a graphics state).
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Extra":{"/GS1":"2 0 R"}}},
                   "obj:2 0 R":{"value":{"/CA":0.5,"/Author":"u:Jane Example"}},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":3}}"#
            ),
            refused
        );
        // It points to itself, directly or through one of its values.
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
                   "obj:2 0 R":{"value":{"/Author":"u:Jane Example","/Self":"2 0 R"}},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":3}}"#
            ),
            refused
        );
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
                   "obj:2 0 R":{"value":{"/Author":"u:Jane Example","/List":"3 0 R"}},
                   "obj:3 0 R":{"value":["2 0 R"]},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":4}}"#
            ),
            refused
        );
        // An object nothing the file uses points to it does not count.
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
                   "obj:2 0 R":{"value":{"/Author":"u:Jane Example"}},
                   "obj:3 0 R":{"value":{"/Old":"2 0 R"}},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":4}}"#
            ),
            Ok(())
        );
        // A value object that another part also uses would keep its text in the copy.
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Bar":{"/T":"3 0 R"}}},
                   "obj:2 0 R":{"value":{"/Title":"3 0 R","/Author":"u:A"}},
                   "obj:3 0 R":{"value":"u:Secret Title"},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":4}}"#
            ),
            refused
        );
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Bar":"3 0 R"}},
                   "obj:3 0 R":{"value":"u:Secret Title"},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":{"/Title":"3 0 R"},"/Size":4}}"#
            ),
            refused
        );
        // Its own values may share an object (Apple's writer gives both dates one), also inside a list.
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog"}},
                   "obj:2 0 R":{"value":{"/CreationDate":"3 0 R","/ModDate":"3 0 R","/List":["3 0 R"]}},
                   "obj:3 0 R":{"value":"u:D:20200101120000Z"},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":4}}"#
            ),
            Ok(())
        );
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Other":"3 0 R"}},
                   "obj:2 0 R":{"value":{"/CreationDate":"3 0 R","/ModDate":"3 0 R"}},
                   "obj:3 0 R":{"value":"u:D:20200101120000Z"},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":4}}"#
            ),
            refused
        );
        // An /Info that points to something other than document information keeps nothing of it.
        assert_eq!(
            check(
                r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"2 0 R"}},
                   "obj:2 0 R":{"value":{"/Type":"/Pages","/Kids":[],"/Count":0}},
                   "trailer":{"value":{"/Root":"1 0 R","/Info":"2 0 R","/Size":3}}"#
            ),
            Ok(())
        );
    }

    #[test]
    fn writes_text_so_that_qpdf_stores_it_exactly() {
        let parse =
            |text: &str| Node::parse(&RawValue::from_string(text.to_owned()).unwrap()).unwrap();
        let written =
            |text: &str| serde_json::to_string(&exact_text(&parse(text)).unwrap()).unwrap();
        // Printable ASCII, names, numbers, references and bytes stay as they are.
        assert_eq!(
            written(r#""u:Plain (text) \\ 1""#),
            r#""u:Plain (text) \\ 1""#
        );
        assert_eq!(written(r#""/Name""#), r#""/Name""#);
        assert_eq!(written("612.50"), "612.50");
        assert_eq!(written(r#""4 0 R""#), r#""4 0 R""#);
        assert_eq!(written(r#""b:4a6f73e9""#), r#""b:4a6f73e9""#);
        // Anything else becomes UTF-16BE: an accented letter, a tab, a character outside the BMP.
        assert_eq!(written(r#""u:Jos\u00e9""#), r#""b:feff004a006f007300e9""#);
        assert_eq!(written(r#""u:a\tb""#), r#""b:feff006100090062""#);
        assert_eq!(written(r#""u:\ud83d\ude00""#), r#""b:feffd83dde00""#);
        // Inside dictionaries and arrays too.
        assert_eq!(
            written(r#"{"/A":["u:\u00e9",1],"/B":"u:x"}"#),
            r#"{"/A":["b:feff00e9",1],"/B":"u:x"}"#
        );
    }

    #[test]
    fn counts_metadata_entries_that_share_the_document_packet() {
        let shared = doc(
            r#""obj:1 0 R":{"value":{"/Type":"/Catalog","/Metadata":"2 0 R","/Pages":"3 0 R"}},
                "obj:2 0 R":{"stream":{"dict":{"/Type":"/Metadata","/Subtype":"/XML","/Length":4}}},
                "obj:3 0 R":{"value":{"/Type":"/Pages","/Kids":[],"/Count":0,"/Resources":{"/XObject":{"/Im1":"4 0 R"}}}},
                "obj:4 0 R":{"stream":{"dict":{"/Subtype":"/Image","/Metadata":"2 0 R","/Length":1}}},
                "obj:5 0 R":{"value":{"/Metadata":"2 0 R"}},
                "trailer":{"value":{"/Root":"1 0 R","/Size":6}}"#,
        );
        let reachable = reachable(&shared);
        // The catalog's entry and the picture's; object 5 is not used.
        assert_eq!(
            metadata_entries_to(&shared, &reachable, "2 0 R").unwrap(),
            2
        );
        assert_eq!(
            metadata_entries_to(&shared, &reachable, "4 0 R").unwrap(),
            0
        );
    }

    fn target_of(doc: &PdfJson) -> Result<XmpTarget, AppError> {
        let reachable = reachable(doc);
        xmp_target(doc, &pointer_counts(doc, &reachable))
    }
}
