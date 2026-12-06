//! Check 5 of the structural verifier (PLAN §5.2): each written copy is searched for the values the save
//! removed, in its decoded strings and its decompressed streams, and every place a value is found is
//! reported as metadata structure or page content.
//!
//! qpdf's JSON of the copy gives every string decoded, those of objects packed in object streams too: `u:`
//! text, or `b:` bytes, read here as UTF-16 or UTF-8 after a byte-order mark and otherwise as
//! PDFDocEncoding. One more qpdf run gives the decoded data of every stream but pictures, fonts, attached
//! files, object streams and cross-reference streams. A stream is searched as text (XML entities decoded,
//! UTF-16 read in an XMP packet), and also for the text its text operators show (`Tj`, `TJ`, `'`, `"`),
//! so a name drawn in pieces, with spacing between them, is found too. Values are compared ignoring case
//! and runs of white space, as whole words in scripts that separate words with spaces. A value shorter
//! than three characters (two in scripts written without spaces, such as Chinese) or without a letter is
//! not searched for: it would match almost anywhere.
//!
//! Where a value is found decides what happens (the project owner's decision):
//!
//! - Metadata structure: the document information, an XMP packet, application data (`/PieceInfo`), or a
//!   comment's author or dates. Strip refuses a copy that still holds a removed value in any of these,
//!   except in the authors and dates of comments it was not asked to anonymise (a note, as before). Edit
//!   refuses only when the previous value of a field the request set or cleared is still in that field;
//!   anywhere else in metadata, which Edit leaves as it was, gets a note.
//! - Content: the text of pages (their content and what it draws, and their comments' appearances),
//!   bookmarks, the text of comments, form fields, and other parts of the document. The copy is saved
//!   with one note per field naming the places; the value itself is never repeated.
//!
//! Not found: text drawn with fonts whose character codes are not the letters themselves (often the case
//! with embedded subset fonts), text drawn one letter at a time at separate positions, text inside
//! pictures, fonts or attached files, and stream data qpdf cannot decode.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::comments::{self, ANONYMISED_AUTHOR};
use super::json::{self, JsonError, Node, PdfJson, PdfObject, is_reference};
use super::qpdf::judge;
use super::xmp::{self, Field, OldPacket};
use super::{MAX_JSON_BYTES, Qpdf, is_xmp_stream, reachable, typed_as_other_part};
use crate::error::AppError;
use crate::safety::staging::PrivateTempFile;

/// Most values searched for. A crafted file with more document information has only the first ones
/// searched for (the standard fields first).
const MAX_NEEDLES: usize = 64;
/// Most characters of a value searched for; a longer value is searched for by its beginning.
const MAX_NEEDLE_CHARS: usize = 1024;
/// Most objects visited, in all, to work out which pages use the streams a value was found in.
const MAX_PAGE_STEPS: usize = 1_000_000;
/// Pages a note lists by number; more are counted.
const MAX_LISTED_PAGES: usize = 5;
/// Encoded stream bytes asked for in one qpdf run (a run whose JSON is over the cap is split).
const BATCH_BYTES: u64 = 16 * 1024 * 1024;
/// Most streams asked for in one qpdf run.
const BATCH_STREAMS: usize = 2_000;
/// A `TJ` adjustment at least this far to the right (in thousandths of the font size) is a word space.
const WORD_SPACE: f64 = -180.0;

/// Why Strip refuses a copy that still holds a removed value in metadata it cannot remove.
pub(super) const LEFTOVER_METADATA: &str = "Some of the metadata Strip removes is also stored elsewhere in this PDF, in a form MetaForge cannot remove, so the file was not changed.";

/// PDFDocEncoding's characters for bytes 0x18 to 0x1F (ISO 32000-2, Annex D).
const PDFDOC_ACCENTS: [u32; 8] = [
    0x02D8, 0x02C7, 0x02C6, 0x02D9, 0x02DD, 0x02DB, 0x02DA, 0x02DC,
];
/// PDFDocEncoding's characters for bytes 0x80 to 0xA0 (0x9F is not defined).
const PDFDOC_HIGH: [u32; 33] = [
    0x2022, 0x2020, 0x2021, 0x2026, 0x2014, 0x2013, 0x0192, 0x2044, 0x2039, 0x203A, 0x2212, 0x2030,
    0x201E, 0x201C, 0x201D, 0x2018, 0x2019, 0x201A, 0x2122, 0xFB01, 0xFB02, 0x0141, 0x0152, 0x0160,
    0x0178, 0x017D, 0x0131, 0x0142, 0x0153, 0x0161, 0x017E, 0xFFFD, 0x20AC,
];

/// What a removed value was, for the notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source {
    Field(Field),
    /// Another document information entry.
    OtherInfo,
    /// The name of a comment's author (Strip anonymising comments).
    CommentAuthor,
}

/// One value searched for.
#[derive(Debug)]
struct Needle {
    source: Source,
    /// In the form the search compares ([`normalize`]).
    text: String,
    /// A match must not have a letter or digit just before it / just after it.
    bound_start: bool,
    bound_end: bool,
}

/// The values a save removed: what the written copy is searched for.
#[derive(Debug, Default)]
pub(super) struct Removed {
    needles: Vec<Needle>,
}

impl Removed {
    /// Adds a value, unless it is too short to search for, already there, or over [`MAX_NEEDLES`].
    fn add(&mut self, source: Source, value: &str) {
        if self.needles.len() >= MAX_NEEDLES {
            return;
        }
        let normal = normalize(value);
        let cut = normal.chars().count() > MAX_NEEDLE_CHARS;
        let text: String = normal.chars().take(MAX_NEEDLE_CHARS).collect();
        if !searchable(&text)
            || self
                .needles
                .iter()
                .any(|needle| needle.source == source && needle.text == text)
        {
            return;
        }
        self.needles.push(Needle {
            source,
            bound_start: text.chars().next().is_some_and(spaced_word_char),
            bound_end: !cut && text.chars().next_back().is_some_and(spaced_word_char),
            text,
        });
    }

    /// Adds a PDF date as stored, and in the form XMP gives it.
    fn add_date(&mut self, source: Source, value: &str) {
        self.add(source, value);
        if let Some(date) = xmp::xmp_date(value.trim()) {
            self.add(source, &date);
        }
    }

    fn add_info(&mut self, key: &str, text: &str) {
        match Field::from_info_key(key) {
            Some(Field::Trapped) => {}
            Some(field) if field.is_date() => self.add_date(Source::Field(field), text),
            Some(field) => self.add(Source::Field(field), text),
            None => self.add(Source::OtherInfo, text),
        }
    }

    fn add_packet(&mut self, packet: &OldPacket) {
        for (field, values) in &packet.fields {
            if *field == Field::Trapped {
                continue;
            }
            for value in values {
                self.add(Source::Field(*field), value);
            }
        }
    }

    #[cfg(test)]
    fn texts(&self) -> Vec<(Source, &str)> {
        self.needles
            .iter()
            .map(|needle| (needle.source, needle.text.as_str()))
            .collect()
    }
}

/// The values Strip removed: the text of the original's document information (the standard fields first),
/// the document fields of its XMP packet (`packet`), and, when comments are anonymised, their authors'
/// names. `/Trapped` is a flag, not something that identifies anyone, and is not searched for.
pub(super) fn strip_removed(
    doc: &PdfJson,
    packet: Option<&OldPacket>,
    anonymise: bool,
) -> Result<Removed, JsonError> {
    let mut removed = Removed::default();
    let info = info_texts(doc)?;
    for standard in [true, false] {
        for (key, text) in &info {
            if Field::from_info_key(key).is_some() == standard {
                removed.add_info(key, text);
            }
        }
        if standard && let Some(packet) = packet {
            removed.add_packet(packet);
        }
    }
    if anonymise {
        for name in comment_authors(doc)? {
            removed.add(Source::CommentAuthor, &name);
        }
    }
    Ok(removed)
}

/// The names of the authors of the comments in the objects of `doc` that the trailer leads to (those an
/// anonymising Strip rewrites), but [`ANONYMISED_AUTHOR`].
fn comment_authors(doc: &PdfJson) -> Result<BTreeSet<String>, JsonError> {
    let mut names = BTreeSet::new();
    for key in reachable(doc) {
        let Some(raw) = doc.objects.get(key) else {
            continue;
        };
        if !raw.get().contains("\"/T\"") {
            continue;
        }
        let object = PdfObject::parse(raw)?;
        let mut authors = Vec::new();
        object.node().for_each_dict(&mut |dict| {
            if comments::is_comment(dict)
                && let Some(author) = dict.get("/T")
            {
                authors.push(author.clone());
            }
        });
        for author in authors {
            if let Some(text) = doc.resolve(&author)?.as_ref().and_then(string_text) {
                let name = text.trim();
                if name != ANONYMISED_AUTHOR {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    Ok(names)
}

/// What Edit did to a field the request names.
#[derive(Clone, Copy, Debug)]
pub(super) enum Edited<'a> {
    /// Replaced, with this text (or PDF date).
    Set(&'a str),
    Cleared,
}

/// The values Edit removed: the previous value, in `/Info` (`old_info`) and in the document's XMP packet
/// (`old_packet`), of each field the request set or cleared (a new value that still holds the old one
/// keeps it, so it is not searched for), and the text of the other entries it removed (`removed_keys`).
pub(super) fn edit_removed(
    old_info: &BTreeMap<String, Node>,
    old_packet: Option<&OldPacket>,
    edited: &BTreeMap<Field, Edited>,
    removed_keys: &BTreeSet<String>,
) -> Removed {
    let mut removed = Removed::default();
    for (field, how) in edited {
        if *field == Field::Trapped {
            continue;
        }
        let mut previous: Vec<String> = old_info
            .get(field.info_key())
            .and_then(string_text)
            .into_iter()
            .collect();
        if let Some(values) = old_packet.and_then(|packet| packet.fields.get(field)) {
            previous.extend(values.iter().cloned());
        }
        for old in previous {
            if let Edited::Set(new) = how
                && normalize(new).contains(&normalize(&old))
            {
                continue;
            }
            if field.is_date() {
                removed.add_date(Source::Field(*field), &old);
            } else {
                removed.add(Source::Field(*field), &old);
            }
        }
    }
    for key in removed_keys {
        if Field::from_info_key(key).is_none()
            && let Some(text) = old_info.get(key).and_then(string_text)
        {
            removed.add(Source::OtherInfo, &text);
        }
    }
    removed
}

/// The text values of the document information (`/Info`) of `doc`, each with its key, references to
/// strings followed. An `/Info` that is some other part of the document ([`typed_as_other_part`]) holds
/// none.
fn info_texts(doc: &PdfJson) -> Result<Vec<(String, String)>, JsonError> {
    let trailer = doc.trailer()?;
    let Some(info) = trailer.dict().and_then(|d| d.get("/Info")) else {
        return Ok(Vec::new());
    };
    let Some(Node::Dict(entries)) = doc.resolve(info)? else {
        return Ok(Vec::new());
    };
    if typed_as_other_part(doc, &entries)? {
        return Ok(Vec::new());
    }
    let mut texts = Vec::new();
    for (key, value) in &entries {
        if let Some(text) = doc.resolve(value)?.as_ref().and_then(string_text) {
            texts.push((key.clone(), text));
        }
    }
    Ok(texts)
}

/// What a hit means for a save, and where Edit wrote the request's own text.
pub(super) enum Policy<'a> {
    Strip {
        anonymise: bool,
    },
    Edit {
        /// The fields the request set: what they hold now is the request's own text.
        set: BTreeSet<Field>,
        cleared: BTreeSet<Field>,
        /// The `/Info` keys the copy no longer has.
        removed_keys: &'a BTreeSet<String>,
        /// The fields of the XMP packet Edit wrote (the copy's document packet), if it wrote one.
        packet: Option<&'a BTreeMap<Field, Vec<String>>>,
    },
}

/// Searches the written copy `output` (whose JSON is `written`) for `removed` and returns the notes for
/// the user, or refuses the copy ([`LEFTOVER_METADATA`] for Strip, [`AppError::VerificationFailed`] for
/// Edit) when a removed value is still in metadata the save claims to have removed.
pub(super) fn search(
    qpdf: &Qpdf,
    output: &PrivateTempFile,
    written: &PdfJson,
    removed: &Removed,
    policy: &Policy,
) -> Result<Vec<String>, AppError> {
    if removed.needles.is_empty() {
        return Ok(Vec::new());
    }
    let mut hits = Hits::default();
    let app_data = app_data_objects(written).map_err(|_| AppError::VerificationFailed)?;
    search_objects(written, removed, policy, &app_data, &mut hits)
        .map_err(|_| AppError::VerificationFailed)?;
    if let Policy::Edit {
        packet: Some(fields),
        ..
    } = policy
    {
        for (field, values) in *fields {
            for value in values {
                let text = normalize(value);
                for needle in matching(&removed.needles, &[text.as_str()]) {
                    hits.record(policy, needle.source, Place::DocumentXmp(*field), false);
                }
            }
        }
    }
    // The document packet Edit wrote was searched above, field by field.
    let document_packet = match policy {
        Policy::Edit {
            packet: Some(_), ..
        } => written
            .catalog()
            .map_err(|_| AppError::VerificationFailed)?
            .and_then(|catalog| catalog.dict()?.get("/Metadata")?.as_text()),
        _ => None,
    };
    let streams = searchable_streams(written, document_packet.as_deref())
        .map_err(|_| AppError::VerificationFailed)?;
    for batch in batches(&streams) {
        fetch_streams(qpdf, output, batch, &mut |reference, data| {
            let Some(stream) = streams.iter().find(|s| s.reference == reference) else {
                return;
            };
            let texts: Vec<String> = if stream.xmp {
                vec![normalize(&entities(&xml_text(data)))]
            } else {
                vec![
                    normalize(&entities(&stream_text(data))),
                    normalize(&shown_text(data)),
                ]
            };
            let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
            for needle in matching(&removed.needles, &texts) {
                let place = if stream.xmp {
                    Place::Xmp(&stream.reference)
                } else if app_data.contains(&stream.reference) {
                    Place::AppData
                } else {
                    Place::Stream(&stream.reference)
                };
                hits.record(policy, needle.source, place, false);
            }
        })?;
    }
    if hits.refuse {
        return Err(match policy {
            Policy::Strip { .. } => AppError::UnsupportedFormat(LEFTOVER_METADATA.to_owned()),
            Policy::Edit { .. } => AppError::VerificationFailed,
        });
    }
    if !hits.streams.is_empty() {
        let targets: BTreeSet<&str> = hits.streams.keys().map(String::as_str).collect();
        let pages = pages_using(written, &targets).map_err(|_| AppError::VerificationFailed)?;
        for (stream, sources) in &hits.streams {
            let used_by = pages.get(stream.as_str()).filter(|pages| !pages.is_empty());
            for source in sources {
                let spots = hits.spots.entry(*source).or_default();
                match used_by {
                    Some(numbers) => spots.pages.extend(numbers),
                    None => spots.other = true,
                }
            }
        }
    }
    Ok(hits
        .spots
        .iter()
        .filter_map(|(source, spots)| note(*source, spots, matches!(policy, Policy::Edit { .. })))
        .collect())
}

/// Where in the copy a value was found.
#[derive(Clone, Copy, Debug)]
enum Place<'a> {
    /// An entry of the copy's document information (its key).
    Info(&'a str),
    /// A field of the XMP packet Edit wrote.
    DocumentXmp(Field),
    /// Another XMP packet (its `"N G R"`).
    Xmp(&'a str),
    /// Application data (`/PieceInfo`, `/LastModified`).
    AppData,
    /// A comment's author or dates (the comment's number in the search).
    CommentDetail(usize),
    /// Other text of a comment.
    CommentText(usize),
    Bookmark(usize),
    FormField(usize),
    /// A stream other than an XMP packet: the pages that use it are worked out at the end.
    Stream(&'a str),
    Other,
}

/// Where each removed value was found.
#[derive(Debug, Default)]
struct Spots {
    pages: BTreeSet<usize>,
    bookmarks: BTreeSet<usize>,
    comment_texts: BTreeSet<usize>,
    comment_details: BTreeSet<usize>,
    form_fields: BTreeSet<usize>,
    /// Document information Edit left as it was.
    document_info: bool,
    /// Fields of the document's XMP packet Edit left as they were.
    document_xmp: bool,
    /// XMP packets attached to parts of the document.
    part_xmp: BTreeSet<String>,
    app_data: bool,
    other: bool,
}

#[derive(Debug, Default)]
struct Hits {
    spots: BTreeMap<Source, Spots>,
    /// Streams values were found in, and which values.
    streams: BTreeMap<String, BTreeSet<Source>>,
    refuse: bool,
}

impl Hits {
    /// Records a value found at `place`. `anonymised_author` says the string found is the author an
    /// anonymising Strip writes.
    fn record(&mut self, policy: &Policy, source: Source, place: Place, anonymised_author: bool) {
        let spots = self.spots.entry(source).or_default();
        match (policy, place) {
            // Strip already says how many comments still give an author's name in their text.
            (_, Place::CommentText(_)) if source == Source::CommentAuthor => {}
            (Policy::Strip { .. }, Place::Info(_) | Place::DocumentXmp(_) | Place::Xmp(_))
            | (Policy::Strip { .. }, Place::AppData) => self.refuse = true,
            (Policy::Strip { anonymise: true }, Place::CommentDetail(_)) => {
                self.refuse |= !anonymised_author;
            }
            (
                Policy::Edit {
                    set, removed_keys, ..
                },
                Place::Info(key),
            ) => {
                if removed_keys.contains(key) {
                    self.refuse = true;
                } else if !Field::from_info_key(key).is_some_and(|field| set.contains(&field)) {
                    spots.document_info = true;
                }
            }
            (Policy::Edit { set, cleared, .. }, Place::DocumentXmp(field)) => {
                if cleared.contains(&field) {
                    self.refuse = true;
                } else if !set.contains(&field) {
                    spots.document_xmp = true;
                }
            }
            (Policy::Edit { .. }, Place::Xmp(reference)) => {
                spots.part_xmp.insert(reference.to_owned());
            }
            (Policy::Edit { .. }, Place::AppData) => spots.app_data = true,
            (_, Place::CommentDetail(id)) => {
                spots.comment_details.insert(id);
            }
            (_, Place::CommentText(id)) => {
                spots.comment_texts.insert(id);
            }
            (_, Place::Bookmark(id)) => {
                spots.bookmarks.insert(id);
            }
            (_, Place::FormField(id)) => {
                spots.form_fields.insert(id);
            }
            (_, Place::Stream(reference)) => {
                self.streams
                    .entry(reference.to_owned())
                    .or_default()
                    .insert(source);
            }
            (_, Place::Other) => spots.other = true,
        }
    }
}

/// The objects (`"N G R"`) that hold application data: those a `/PieceInfo` entry points to, and those
/// they point to in turn, short of the catalog, the pages and the nodes of the page tree.
fn app_data_objects(doc: &PdfJson) -> Result<BTreeSet<String>, JsonError> {
    fn each_reference(node: &Node, visit: &mut impl FnMut(String)) {
        match node {
            Node::Dict(dict) => dict.values().for_each(|value| each_reference(value, visit)),
            Node::Array(items) => items.iter().for_each(|item| each_reference(item, visit)),
            Node::Leaf(_) => {
                if let Some(text) = node.as_text().filter(|text| is_reference(text)) {
                    visit(text);
                }
            }
        }
    }
    let mut pending = Vec::new();
    for raw in doc.objects.values() {
        if !raw.get().contains("\"/PieceInfo\"") {
            continue;
        }
        PdfObject::parse(raw)?.node().for_each_dict(&mut |dict| {
            if let Some(value) = dict.get("/PieceInfo") {
                each_reference(value, &mut |reference| pending.push(reference));
            }
        });
    }
    let catalog = doc
        .trailer()?
        .dict()
        .and_then(|d| d.get("/Root"))
        .and_then(Node::as_text);
    let mut found = BTreeSet::new();
    while let Some(reference) = pending.pop() {
        if found.contains(&reference)
            || catalog.as_deref() == Some(reference.as_str())
            || doc.page_objects.contains(&reference)
        {
            continue;
        }
        let Some(raw) = doc.objects.get(&format!("obj:{reference}")) else {
            continue;
        };
        let object = PdfObject::parse(raw)?;
        if object
            .dict()
            .and_then(|d| d.get("/Type"))
            .is_some_and(|kind| kind.is_name("/Pages") || kind.is_name("/Page"))
        {
            continue;
        }
        pending.extend(json::references(raw.get()).into_iter().map(str::to_owned));
        found.insert(reference);
    }
    Ok(found)
}

/// Searches the strings of every object of the copy; those of the objects in `app_data` are application
/// data.
fn search_objects(
    written: &PdfJson,
    removed: &Removed,
    policy: &Policy,
    app_data: &BTreeSet<String>,
    hits: &mut Hits,
) -> Result<(), JsonError> {
    let trailer = written.trailer()?;
    let info_entry = trailer.dict().and_then(|d| d.get("/Info"));
    let info = info_entry
        .and_then(Node::as_text)
        .filter(|text| is_reference(text))
        .map(|reference| format!("obj:{reference}"));
    let record_info = |entries: &BTreeMap<String, Node>, hits: &mut Hits| {
        for (entry, value) in entries {
            each_string(value, &mut |text| {
                for needle in matching(&removed.needles, &[text]) {
                    hits.record(policy, needle.source, Place::Info(entry), false);
                }
            });
        }
    };
    // The trailer's own strings are its file identifier; an /Info held in it directly is searched.
    if let Some(Node::Dict(entries)) = info_entry {
        record_info(entries, hits);
    }
    let mut serial = 0usize;
    for (key, raw) in &written.objects {
        if key == "trailer" || (!raw.get().contains("\"u:") && !raw.get().contains("\"b:")) {
            continue;
        }
        let object = PdfObject::parse(raw)?;
        if info.as_deref() == Some(key.as_str())
            && let Node::Dict(entries) = object.node()
        {
            record_info(entries, hits);
            continue;
        }
        let held = key
            .strip_prefix("obj:")
            .is_some_and(|reference| app_data.contains(reference));
        walk(
            object.node(),
            &Context {
                app_data: held,
                ..Context::default()
            },
            &mut serial,
            &mut |context, text, raw_text| {
                for needle in matching(&removed.needles, &[text]) {
                    let place = context.place();
                    let anonymised = raw_text.trim() == ANONYMISED_AUTHOR;
                    hits.record(policy, needle.source, place, anonymised);
                }
            },
        );
    }
    Ok(())
}

/// Where a string sits: the dictionary holding it (with its number in the search), the key, and whether
/// it is inside application data.
#[derive(Clone, Copy, Default)]
struct Context<'a> {
    dict: Option<(&'a BTreeMap<String, Node>, usize)>,
    key: Option<&'a str>,
    app_data: bool,
}

impl Context<'_> {
    fn place(&self) -> Place<'static> {
        if self.app_data {
            return Place::AppData;
        }
        let Some((dict, id)) = self.dict else {
            return Place::Other;
        };
        if comments::is_comment(dict) {
            return if matches!(self.key, Some("/T" | "/M" | "/CreationDate")) {
                Place::CommentDetail(id)
            } else {
                Place::CommentText(id)
            };
        }
        if self.key == Some("/Title") && dict.contains_key("/Parent") {
            return Place::Bookmark(id);
        }
        if is_form_field(dict) {
            return Place::FormField(id);
        }
        Place::Other
    }
}

/// A form field, or a widget showing one.
fn is_form_field(dict: &BTreeMap<String, Node>) -> bool {
    dict.contains_key("/FT")
        || dict.get("/Subtype").is_some_and(|s| s.is_name("/Widget"))
        || (dict.contains_key("/V")
            && (dict.contains_key("/Parent")
                || dict.contains_key("/Kids")
                || dict.contains_key("/T")))
}

/// Calls `visit` with each string in `node` (compared form, and as decoded) and where it sits.
fn walk<'a>(
    node: &'a Node,
    context: &Context<'a>,
    serial: &mut usize,
    visit: &mut impl FnMut(&Context<'a>, &str, &str),
) {
    match node {
        Node::Dict(dict) => {
            *serial += 1;
            let id = *serial;
            for (key, value) in dict {
                let inner = Context {
                    dict: Some((dict, id)),
                    key: Some(key),
                    app_data: context.app_data || key == "/PieceInfo" || key == "/LastModified",
                };
                walk(value, &inner, serial, visit);
            }
        }
        Node::Array(items) => {
            for item in items {
                walk(item, context, serial, visit);
            }
        }
        Node::Leaf(_) => {
            if let Some(text) = string_text(node) {
                visit(context, &normalize(&text), &text);
            }
        }
    }
}

/// Calls `visit` with the compared form of each string in `node`.
fn each_string(node: &Node, visit: &mut impl FnMut(&str)) {
    match node {
        Node::Dict(dict) => dict.values().for_each(|value| each_string(value, visit)),
        Node::Array(items) => items.iter().for_each(|item| each_string(item, visit)),
        Node::Leaf(_) => {
            if let Some(text) = string_text(node) {
                visit(&normalize(&text));
            }
        }
    }
}

/// The text of a PDF string as qpdf's JSON gives it: `u:` text as it is, `b:` bytes decoded
/// ([`text_from_bytes`]). `None` for anything else (a name, a reference, a number).
fn string_text(node: &Node) -> Option<String> {
    let text = node.as_text()?;
    if let Some(text) = text.strip_prefix("u:") {
        return Some(text.to_owned());
    }
    let hex = text.strip_prefix("b:")?;
    let bytes: Option<Vec<u8>> = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect();
    bytes.map(|bytes| text_from_bytes(&bytes))
}

/// Text from a PDF string's bytes: UTF-16 (either byte order) or UTF-8 after a byte-order mark, otherwise
/// PDFDocEncoding.
fn text_from_bytes(bytes: &[u8]) -> String {
    match bytes {
        [0xFE, 0xFF, rest @ ..] => utf16(rest, true),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, false),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => pdfdoc(bytes),
    }
}

fn utf16(bytes: &[u8], big_endian: bool) -> String {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(|&pair| {
        if big_endian {
            u16::from_be_bytes(pair)
        } else {
            u16::from_le_bytes(pair)
        }
    });
    char::decode_utf16(units)
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Bytes read as PDFDocEncoding, which shares ASCII and most of Latin-1.
fn pdfdoc(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&byte| {
            let code = match byte {
                0x18..=0x1F => PDFDOC_ACCENTS[usize::from(byte - 0x18)],
                0x80..=0xA0 => PDFDOC_HIGH[usize::from(byte - 0x80)],
                _ => u32::from(byte),
            };
            char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
        })
        .collect()
}

/// Stream data as text: UTF-16 or UTF-8 after a byte-order mark, UTF-8 when it is valid, otherwise
/// PDFDocEncoding.
fn stream_text(data: &[u8]) -> String {
    match data {
        [0xFE, 0xFF, ..] | [0xFF, 0xFE, ..] | [0xEF, 0xBB, 0xBF, ..] => text_from_bytes(data),
        _ => match std::str::from_utf8(data) {
            Ok(text) => text.to_owned(),
            Err(_) => pdfdoc(data),
        },
    }
}

/// An XMP packet as text: like [`stream_text`], and UTF-16 without a byte-order mark is recognised by
/// the zero bytes of its first character.
fn xml_text(data: &[u8]) -> String {
    match data {
        [0, b, ..] if *b != 0 => utf16(data, true),
        [b, 0, ..] if *b != 0 => utf16(data, false),
        _ => stream_text(data),
    }
}

/// `text` with XML's character references and its five named entities replaced by the characters.
fn entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest.get(1..).and_then(|after| {
            let end = after.find(';').filter(|end| *end <= 10)?;
            let name = &after[..end];
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let code = match name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                        None => name.strip_prefix('#')?.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, end + 2))
        });
        match decoded {
            Some((c, length)) => {
                out.push(c);
                rest = &rest[length..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Text in the form the search compares: lower case, each run of white space (and NUL) as one space, none
/// at the ends.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if c.is_whitespace() || c == '\0' {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.extend(c.to_lowercase());
    }
    out
}

/// A letter or digit of a script that separates words with spaces (those before Thai in Unicode).
fn spaced_word_char(c: char) -> bool {
    c.is_alphanumeric() && u32::from(c) < 0x0E00
}

/// Whether a value is worth searching for: it has a letter, and three characters or more, counting a
/// character of a script written without spaces (Thai onwards in Unicode, Chinese among them) as two.
fn searchable(text: &str) -> bool {
    let weight: usize = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if u32::from(c) >= 0x0E00 { 2 } else { 1 })
        .sum();
    weight >= 3 && text.chars().any(char::is_alphabetic)
}

/// The needles found in any of `texts`.
fn matching<'n>(needles: &'n [Needle], texts: &[&str]) -> Vec<&'n Needle> {
    needles
        .iter()
        .filter(|needle| texts.iter().any(|text| contains(text, needle)))
        .collect()
}

/// Whether `text` (compared form) holds `needle` where it stands on its own.
fn contains(text: &str, needle: &Needle) -> bool {
    let mut from = 0;
    while let Some(found) = text.get(from..).and_then(|rest| rest.find(&needle.text)) {
        let start = from + found;
        let end = start + needle.text.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if (!needle.bound_start || !before.is_some_and(char::is_alphanumeric))
            && (!needle.bound_end || !after.is_some_and(char::is_alphanumeric))
        {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// A stream the search reads.
#[derive(Debug)]
struct Searchable {
    /// `"N G R"`.
    reference: String,
    /// Its encoded length, when its dictionary gives it.
    length: u64,
    xmp: bool,
}

/// The streams of the copy worth searching: all but pictures, fonts, attached files, object streams,
/// cross-reference streams and `skip` (the document packet Edit wrote).
fn searchable_streams(doc: &PdfJson, skip: Option<&str>) -> Result<Vec<Searchable>, JsonError> {
    let mut excluded: BTreeSet<String> = skip.map(str::to_owned).into_iter().collect();
    for raw in doc.objects.values() {
        let text = raw.get();
        if !text.contains("\"/FontFile") && !text.contains("\"/EF\"") {
            continue;
        }
        PdfObject::parse(raw)?.node().for_each_dict(&mut |dict| {
            for key in ["/FontFile", "/FontFile2", "/FontFile3"] {
                if let Some(target) = dict.get(key).and_then(Node::as_text) {
                    excluded.insert(target);
                }
            }
            if let Some(Node::Dict(files)) = dict.get("/EF") {
                excluded.extend(files.values().filter_map(Node::as_text));
            }
        });
    }
    let mut found = Vec::new();
    for (key, raw) in &doc.objects {
        let Some(reference) = key.strip_prefix("obj:") else {
            continue;
        };
        if !raw.get().contains("\"stream\"") {
            continue;
        }
        let object = PdfObject::parse(raw)?;
        let PdfObject::Stream { dict } = &object else {
            continue;
        };
        let Some(dict) = dict.as_dict() else {
            continue;
        };
        let named = |key: &str, names: &[&str]| {
            dict.get(key)
                .is_some_and(|value| names.iter().any(|name| value.is_name(name)))
        };
        // A picture (or a thumbnail, which may not say it is one) has a width and a height.
        if excluded.contains(reference)
            || named("/Subtype", &["/Image"])
            || named("/Type", &["/ObjStm", "/XRef", "/EmbeddedFile"])
            || (dict.contains_key("/Width") && dict.contains_key("/Height"))
        {
            continue;
        }
        let length = dict
            .get("/Length")
            .and_then(Node::raw_text)
            .and_then(|text| text.parse().ok())
            .unwrap_or(0);
        found.push(Searchable {
            reference: reference.to_owned(),
            length,
            xmp: is_xmp_stream(&object),
        });
    }
    Ok(found)
}

/// The streams in groups of at most [`BATCH_STREAMS`] streams and about [`BATCH_BYTES`] encoded bytes.
fn batches(streams: &[Searchable]) -> Vec<Vec<&str>> {
    let mut groups: Vec<Vec<&str>> = Vec::new();
    let mut bytes = 0u64;
    for stream in streams {
        let full = groups.last().is_none_or(|group| {
            group.len() >= BATCH_STREAMS || bytes.saturating_add(stream.length) > BATCH_BYTES
        });
        if full {
            groups.push(Vec::new());
            bytes = 0;
        }
        bytes = bytes.saturating_add(stream.length);
        if let Some(group) = groups.last_mut() {
            group.push(&stream.reference);
        }
    }
    groups
}

#[derive(Deserialize)]
struct DataDocument {
    qpdf: (serde::de::IgnoredAny, BTreeMap<String, DataObject>),
}

#[derive(Deserialize)]
struct DataObject {
    stream: Option<DataStream>,
}

#[derive(Deserialize)]
struct DataStream {
    dict: BTreeMap<String, Box<RawValue>>,
    data: Option<String>,
}

/// Asks qpdf for the decoded data of `streams` in `file` and calls `visit` with each stream's reference
/// and data. A run whose JSON is over the cap is split in two; a single stream over it cannot be searched,
/// so the copy is refused ([`AppError::ArchiveLimitExceeded`]). Data qpdf could not decode (its dictionary
/// still names a filter) is skipped.
fn fetch_streams(
    qpdf: &Qpdf,
    file: &PrivateTempFile,
    streams: Vec<&str>,
    visit: &mut impl FnMut(&str, &[u8]),
) -> Result<(), AppError> {
    let (arguments, mut writer) = PrivateTempFile::create(qpdf.private_dir(), "pdf-search")?;
    let mut text = String::from(
        "--json=2\n--json-key=qpdf\n--json-stream-data=inline\n--decode-level=generalized\n",
    );
    for reference in &streams {
        let mut parts = reference.split(' ');
        let (Some(number), Some(generation)) = (parts.next(), parts.next()) else {
            return Err(AppError::VerificationFailed);
        };
        text.push_str(&format!("--json-object={number},{generation}\n"));
    }
    text.push_str(file.name());
    text.push('\n');
    writer.write_all(text.as_bytes()).map_err(AppError::from)?;
    drop(writer);
    let argument_file = format!("@{}", arguments.name());
    let ran = match qpdf.run(&[argument_file.as_str()], MAX_JSON_BYTES) {
        Err(AppError::ArchiveLimitExceeded) if streams.len() > 1 => {
            drop(arguments);
            let mut first = streams;
            let second = first.split_off(first.len() / 2);
            fetch_streams(qpdf, file, first, visit)?;
            return fetch_streams(qpdf, file, second, visit);
        }
        ran => ran?,
    };
    // Warnings are expected: the copy keeps the original's stream data, and a stream qpdf cannot decode
    // (damage the original already had) is given undecoded and skipped below.
    match judge(&ran, &[file.name(), arguments.name()]) {
        Ok(_) => {}
        Err(AppError::PdfDamaged) => return Err(AppError::VerificationFailed),
        Err(error) => return Err(error),
    }
    drop(arguments);
    let document: DataDocument =
        serde_json::from_slice(&ran.stdout).map_err(|_| AppError::PdfToolFailed)?;
    for (key, object) in document.qpdf.1 {
        let Some(reference) = key.strip_prefix("obj:") else {
            continue;
        };
        let Some(stream) = object.stream else {
            continue;
        };
        if stream.dict.contains_key("/Filter") {
            continue;
        }
        let Some(data) = stream.data else {
            continue;
        };
        let data = json::base64_decode(&data).ok_or(AppError::PdfToolFailed)?;
        visit(reference, &data);
    }
    Ok(())
}

/// For each stream in `targets` (`"N G R"`), the pages (numbered from 1) that use it: whose content,
/// resources (their own or inherited) or comments' appearances lead to it. Found by walking back from the
/// stream along the references the copy holds, up to a page or a node of the page tree; at most
/// [`MAX_PAGE_STEPS`] objects are visited in all, and a stream not reached from a page by then is "other".
fn pages_using(
    doc: &PdfJson,
    targets: &BTreeSet<&str>,
) -> Result<BTreeMap<String, BTreeSet<usize>>, JsonError> {
    let numbers: BTreeMap<&str, usize> = doc
        .page_objects
        .iter()
        .enumerate()
        .map(|(index, page)| (page.as_str(), index + 1))
        .collect();
    let mut steps = 0usize;
    // The pages under each node of the page tree, from each page's chain of /Parent entries.
    let mut parents: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut under: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (page, number) in &numbers {
        let mut seen = BTreeSet::new();
        let mut current = parent(doc, page, &mut parents)?;
        while let Some(node) = current {
            steps += 1;
            if steps > MAX_PAGE_STEPS || !seen.insert(node.clone()) {
                break;
            }
            under.entry(node.clone()).or_default().insert(*number);
            current = parent(doc, &node, &mut parents)?;
        }
    }
    let mut pointed_from: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (key, raw) in &doc.objects {
        let Some(from) = key.strip_prefix("obj:") else {
            continue;
        };
        for to in json::references(raw.get()) {
            pointed_from.entry(to).or_default().push(from);
        }
    }
    let catalog = doc
        .trailer()?
        .dict()
        .and_then(|d| d.get("/Root"))
        .and_then(Node::as_text);
    let mut found = BTreeMap::new();
    for target in targets {
        let mut pages = BTreeSet::new();
        let mut seen = BTreeSet::from([*target]);
        let mut pending = vec![*target];
        while let Some(at) = pending.pop() {
            steps += 1;
            if steps > MAX_PAGE_STEPS {
                break;
            }
            if let Some(number) = numbers.get(at) {
                pages.insert(*number);
                continue;
            }
            if let Some(numbers) = under.get(at) {
                pages.extend(numbers);
                continue;
            }
            if catalog.as_deref() == Some(at) {
                continue;
            }
            for from in pointed_from.get(at).into_iter().flatten() {
                if seen.insert(from) {
                    pending.push(from);
                }
            }
        }
        found.insert((*target).to_owned(), pages);
    }
    Ok(found)
}

/// The `/Parent` of the object `reference`, read once.
fn parent(
    doc: &PdfJson,
    reference: &str,
    known: &mut BTreeMap<String, Option<String>>,
) -> Result<Option<String>, JsonError> {
    if let Some(parent) = known.get(reference) {
        return Ok(parent.clone());
    }
    let parent = match doc.object(reference).transpose()? {
        Some(object) => object
            .dict()
            .and_then(|d| d.get("/Parent"))
            .and_then(Node::as_text)
            .filter(|text| is_reference(text)),
        None => None,
    };
    known.insert(reference.to_owned(), parent.clone());
    Ok(parent)
}

/// One piece of a `TJ` array: text, or an adjustment (whether it is wide enough to be a word space).
enum Piece {
    Text(Vec<u8>),
    Space(bool),
}

/// The text a content stream shows: the strings given to `Tj`, `'`, `"` and `TJ`, in order, read as
/// PDFDocEncoding, with a space where the text moves to another place and for a `TJ` adjustment wide
/// enough to be a word space. Inline pictures are skipped. Any other stream gives little or nothing.
fn shown_text(data: &[u8]) -> String {
    let mut shown: Vec<u8> = Vec::new();
    let mut moved = false;
    let mut strings: Vec<Vec<u8>> = Vec::new();
    let mut array: Option<Vec<Piece>> = None;
    let mut arrays: Vec<Vec<Piece>> = Vec::new();
    fn show(shown: &mut Vec<u8>, moved: &mut bool, text: &[u8]) {
        if *moved && !shown.is_empty() {
            shown.push(b' ');
        }
        *moved = false;
        shown.extend_from_slice(text);
    }
    let mut at = 0;
    while at < data.len() {
        match data[at] {
            b'%' => {
                while at < data.len() && !matches!(data[at], b'\r' | b'\n') {
                    at += 1;
                }
            }
            b'(' => {
                let (text, next) = literal_string(data, at + 1);
                match array.as_mut() {
                    Some(pieces) => pieces.push(Piece::Text(text)),
                    None => strings.push(text),
                }
                at = next;
                continue;
            }
            b'<' if data.get(at + 1) == Some(&b'<') => {
                at += 2;
                continue;
            }
            b'<' => {
                let (text, next) = hex_string(data, at + 1);
                match array.as_mut() {
                    Some(pieces) => pieces.push(Piece::Text(text)),
                    None => strings.push(text),
                }
                at = next;
                continue;
            }
            b'[' => array = Some(Vec::new()),
            b']' => {
                if let Some(pieces) = array.take() {
                    arrays.push(pieces);
                }
            }
            b'/' => {
                at += 1;
                while at < data.len() && is_regular(data[at]) {
                    at += 1;
                }
                continue;
            }
            byte if !is_regular(byte) => {}
            _ => {
                let start = at;
                while at < data.len() && is_regular(data[at]) {
                    at += 1;
                }
                let token = &data[start..at];
                if let Some(number) = number(token) {
                    if let Some(pieces) = array.as_mut() {
                        pieces.push(Piece::Space(number <= WORD_SPACE));
                    }
                    continue;
                }
                match token {
                    b"Tj" => {
                        if let Some(text) = strings.last() {
                            show(&mut shown, &mut moved, text);
                        }
                    }
                    b"'" | b"\"" => {
                        moved = true;
                        if let Some(text) = strings.last() {
                            show(&mut shown, &mut moved, text);
                        }
                    }
                    b"TJ" => {
                        if let Some(pieces) = arrays.last() {
                            for piece in pieces {
                                match piece {
                                    Piece::Text(text) => show(&mut shown, &mut moved, text),
                                    Piece::Space(true) => moved = true,
                                    Piece::Space(false) => {}
                                }
                            }
                        }
                    }
                    b"Td" | b"TD" | b"Tm" | b"T*" | b"BT" | b"ET" => moved = true,
                    b"BI" => at = skip_inline_image(data, at),
                    _ => {}
                }
                strings.clear();
                arrays.clear();
                array = None;
                continue;
            }
        }
        at += 1;
    }
    pdfdoc(&shown)
}

fn is_space(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

/// Neither white space nor a delimiter.
fn is_regular(byte: u8) -> bool {
    !is_space(byte) && !b"()<>[]{}/%".contains(&byte)
}

fn number(token: &[u8]) -> Option<f64> {
    if token.is_empty()
        || !token
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.'))
    {
        return None;
    }
    std::str::from_utf8(token).ok()?.parse().ok()
}

/// A literal string's bytes from just after its `(`, and the position after its `)`.
fn literal_string(data: &[u8], start: usize) -> (Vec<u8>, usize) {
    let mut text = Vec::new();
    let mut depth = 1usize;
    let mut at = start;
    while at < data.len() {
        let byte = data[at];
        at += 1;
        match byte {
            b'\\' => {
                let Some(&escaped) = data.get(at) else {
                    break;
                };
                at += 1;
                match escaped {
                    b'n' => text.push(b'\n'),
                    b'r' => text.push(b'\r'),
                    b't' => text.push(b'\t'),
                    b'b' => text.push(0x08),
                    b'f' => text.push(0x0C),
                    b'0'..=b'7' => {
                        let mut value = u32::from(escaped - b'0');
                        for _ in 0..2 {
                            match data.get(at) {
                                Some(&digit @ b'0'..=b'7') => {
                                    value = value * 8 + u32::from(digit - b'0');
                                    at += 1;
                                }
                                _ => break,
                            }
                        }
                        text.push((value & 0xFF) as u8);
                    }
                    b'\r' => {
                        if data.get(at) == Some(&b'\n') {
                            at += 1;
                        }
                    }
                    b'\n' => {}
                    other => text.push(other),
                }
            }
            b'(' => {
                depth += 1;
                text.push(byte);
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return (text, at);
                }
                text.push(byte);
            }
            _ => text.push(byte),
        }
    }
    (text, at)
}

/// A hexadecimal string's bytes from just after its `<`, and the position after its `>`.
fn hex_string(data: &[u8], start: usize) -> (Vec<u8>, usize) {
    let mut digits = Vec::new();
    let mut at = start;
    while at < data.len() && data[at] != b'>' {
        if let Some(digit) = char::from(data[at]).to_digit(16) {
            digits.push(digit as u8);
        }
        at += 1;
    }
    if digits.len() % 2 == 1 {
        digits.push(0);
    }
    let bytes = digits
        .chunks(2)
        .map(|pair| pair[0] * 16 + pair[1])
        .collect();
    (bytes, (at + 1).min(data.len()))
}

/// The position after an inline picture whose `BI` ends just before `at`: past its `ID`, its data and
/// the `EI` that follows white space and is followed by white space, a delimiter or the end.
fn skip_inline_image(data: &[u8], at: usize) -> usize {
    let Some(id) = find_from(data, at, b"ID") else {
        return data.len();
    };
    let mut from = id + 3;
    while let Some(end) = find_from(data, from, b"EI") {
        let before = end.checked_sub(1).map(|i| data[i]);
        let after = data.get(end + 2).copied();
        if before.is_some_and(is_space) && after.is_none_or(|b| !is_regular(b)) {
            return end + 2;
        }
        from = end + 1;
    }
    data.len()
}

fn find_from(data: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    data.get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|found| from + found)
}

/// The note for one removed value's places, or `None` when there is nothing to say.
fn note(source: Source, spots: &Spots, edit: bool) -> Option<String> {
    let mut places: Vec<String> = Vec::new();
    if !spots.pages.is_empty() {
        places.push(pages_text(&spots.pages));
    }
    let count = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    if !spots.bookmarks.is_empty() {
        places.push(count(spots.bookmarks.len(), "bookmark", "bookmarks"));
    }
    if !spots.comment_texts.is_empty() {
        places.push(format!(
            "the text of {}",
            count(spots.comment_texts.len(), "comment", "comments")
        ));
    }
    if !spots.comment_details.is_empty() {
        places.push(format!(
            "the author or dates of {}",
            count(spots.comment_details.len(), "comment", "comments")
        ));
    }
    if !spots.form_fields.is_empty() {
        places.push(count(spots.form_fields.len(), "form field", "form fields"));
    }
    if spots.document_info {
        places.push("other document information, which was not changed".to_owned());
    }
    if spots.document_xmp {
        places.push("other fields of the XMP metadata, which were not changed".to_owned());
    }
    if !spots.part_xmp.is_empty() {
        places.push(format!(
            "the XMP metadata of {} (such as a picture), which was not changed",
            count(
                spots.part_xmp.len(),
                "part of the document",
                "parts of the document"
            )
        ));
    }
    if spots.app_data {
        places.push(
            "the private data of applications that edited the file, which was not changed"
                .to_owned(),
        );
    }
    if spots.other {
        places.push("other parts of the document".to_owned());
    }
    if places.is_empty() {
        return None;
    }
    let (subject, verb) = subject(source, edit);
    let mut sentence = format!("{subject} still {verb} in {}", places[0]);
    for (index, place) in places.iter().enumerate().skip(1) {
        if index + 1 == places.len() {
            sentence.push_str(&format!(", and in {place}"));
        } else {
            sentence.push_str(&format!(", in {place}"));
        }
    }
    sentence.push('.');
    Some(sentence)
}

/// "the text of page 1", "the text of pages 1 and 3", "the text of pages 1, 2 and 5", "the text of 9
/// pages".
fn pages_text(pages: &BTreeSet<usize>) -> String {
    let numbers: Vec<String> = pages.iter().map(usize::to_string).collect();
    match numbers.as_slice() {
        [one] => format!("the text of page {one}"),
        [rest @ .., last] if numbers.len() <= MAX_LISTED_PAGES => {
            format!("the text of pages {} and {last}", rest.join(", "))
        }
        _ => format!("the text of {} pages", numbers.len()),
    }
}

/// The start of a note: what the value was, and the verb that agrees with it.
fn subject(source: Source, edit: bool) -> (String, &'static str) {
    let label = match source {
        Source::Field(field) => match field {
            Field::Title => "title",
            Field::Author => "author",
            Field::Subject => "subject",
            Field::Keywords => "keywords",
            Field::Creator => "creating application",
            Field::Producer => "PDF producer",
            Field::CreationDate => "creation date",
            Field::ModDate => "modification date",
            Field::Trapped => "trapping flag",
        },
        Source::OtherInfo => {
            return if edit {
                (
                    "Document information that was removed".to_owned(),
                    "appears",
                )
            } else {
                (
                    "Other document information removed from the metadata".to_owned(),
                    "appears",
                )
            };
        }
        Source::CommentAuthor => {
            return (
                "The names of the comment authors that were replaced".to_owned(),
                "appear",
            );
        }
    };
    let verb = if source == Source::Field(Field::Keywords) {
        "appear"
    } else {
        "appears"
    };
    if edit {
        (format!("The previous {label}"), verb)
    } else {
        (format!("The {label} removed from the metadata"), verb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(codes: &[u32]) -> String {
        codes.iter().map(|&c| char::from_u32(c).unwrap()).collect()
    }

    fn needle(value: &str) -> Needle {
        let mut removed = Removed::default();
        removed.add(Source::Field(Field::Author), value);
        removed.needles.pop().expect("searchable")
    }

    #[test]
    fn compares_ignoring_case_and_spacing_as_whole_words() {
        let jane = needle("Jane  Example");
        assert_eq!(jane.text, "jane example");
        assert!(contains(&normalize("Prepared by JANE\nexample."), &jane));
        assert!(!contains(&normalize("JaneExample"), &jane));
        assert!(!contains(&normalize("Jane Examples"), &jane));
        assert!(!contains(&normalize("MaryJane Example"), &jane));
        // A later place may stand on its own when an earlier one does not.
        assert!(contains(&normalize("Jane Examples, Jane Example"), &jane));

        // Cyrillic is a spaced script; Chinese needs no word boundary.
        let cyrillic = text(&[0x0422, 0x0435, 0x0441, 0x0442]);
        let found = needle(&cyrillic);
        assert!(contains(
            &normalize(&format!("({}) 1", cyrillic.to_uppercase())),
            &found
        ));
        assert!(!contains(&normalize(&format!("{cyrillic}a")), &found));
        let chinese = text(&[0x6D4B, 0x8BD5]);
        let found = needle(&chinese);
        assert!(contains(
            &normalize(&format!("{}{chinese}{}", text(&[0x8FD9]), text(&[0x6587]))),
            &found
        ));
    }

    #[test]
    fn short_or_letterless_values_are_not_searched() {
        let mut removed = Removed::default();
        for value in ["JD", "12345", "  ", "--", "2020-01", "1.5"] {
            removed.add(Source::OtherInfo, value);
        }
        assert!(removed.needles.is_empty(), "{:?}", removed.texts());
        removed.add(Source::OtherInfo, &text(&[0x738B, 0x4F1F]));
        removed.add(Source::OtherInfo, "Ann");
        removed.add(Source::OtherInfo, "ann");
        assert_eq!(removed.needles.len(), 2);
    }

    #[test]
    fn dates_are_searched_as_stored_and_as_xmp_gives_them() {
        let mut removed = Removed::default();
        removed.add_info("/ModDate", "D:20200102120000+02'00'");
        removed.add_info("/Trapped", "/True");
        removed.add_info("/Company", "Fictional Unit");
        assert_eq!(
            removed.texts(),
            [
                (Source::Field(Field::ModDate), "d:20200102120000+02'00'"),
                (Source::Field(Field::ModDate), "2020-01-02t12:00:00+02:00"),
                (Source::OtherInfo, "fictional unit"),
            ]
        );
    }

    #[test]
    fn decodes_strings_as_pdf_stores_them() {
        let leaf = |raw: &str| Node::Leaf(RawValue::from_string(raw.to_owned()).unwrap());
        assert_eq!(string_text(&leaf(r#""u:Jane""#)).as_deref(), Some("Jane"));
        // UTF-16 with a byte-order mark, either order; UTF-8 with one; PDFDocEncoding otherwise.
        let cyrillic = text(&[0x0422, 0x0435]);
        assert_eq!(
            string_text(&leaf(r#""b:feff04220435""#)),
            Some(cyrillic.clone())
        );
        assert_eq!(
            string_text(&leaf(r#""b:fffe22043504""#)),
            Some(cyrillic.clone())
        );
        assert_eq!(string_text(&leaf(r#""b:efbbbfd0a2d0b5""#)), Some(cyrillic));
        assert_eq!(
            string_text(&leaf(r#""b:4a8a9e""#)),
            Some(text(&[0x4A, 0x2212, 0x017E]))
        );
        assert_eq!(string_text(&leaf(r#""/Name""#)), None);
        assert_eq!(string_text(&leaf(r#""3 0 R""#)), None);
        assert_eq!(string_text(&leaf("12")), None);
    }

    #[test]
    fn reads_the_text_content_streams_show() {
        let content = b"BT /F1 12 Tf 72 700 Td [(Ja)20(ne)-333(Ex\\(a\\)mple)] TJ 0 -14 Td (Prepared by) Tj\n\
            <4a616e65> Tj ET\nBI /W 2 /H 1 /CS /G /BPC 8 ID \x00(\xff EI\nBT (\\101\\102C) Tj ET % (comment) Tj\n";
        assert_eq!(shown_text(content), "Jane Ex(a)mple Prepared byJane ABC");
        // Unterminated strings and arrays end with the data, without a panic.
        assert_eq!(shown_text(b"BT (abc"), "");
        assert_eq!(shown_text(b"[<4a"), "");
        assert_eq!(shown_text(b"BI /W 1 ID xxxx"), "");
    }

    #[test]
    fn decodes_xml_text_and_entities() {
        assert_eq!(
            entities("a &amp; b &lt;x&gt; &#74;&#x61;ne &bogus; &"),
            "a & b <x> Jane &bogus; &"
        );
        let utf16: Vec<u8> = "<x>Jane</x>"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        assert_eq!(xml_text(&utf16), "<x>Jane</x>");
        let little: Vec<u8> = "<x/>".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(xml_text(&little), "<x/>");
        assert_eq!(stream_text(b"caf\xe9"), text(&[0x63, 0x61, 0x66, 0xE9]));
    }

    #[test]
    fn notes_name_the_places_but_never_the_value() {
        let spots = Spots {
            pages: BTreeSet::from([1, 3]),
            bookmarks: BTreeSet::from([7]),
            ..Spots::default()
        };
        assert_eq!(
            note(Source::Field(Field::Author), &spots, false).unwrap(),
            "The author removed from the metadata still appears in the text of pages 1 and 3, and in 1 bookmark."
        );
        let spots = Spots {
            pages: (1..=9).collect(),
            comment_details: BTreeSet::from([1, 2]),
            other: true,
            ..Spots::default()
        };
        assert_eq!(
            note(Source::Field(Field::Keywords), &spots, true).unwrap(),
            "The previous keywords still appear in the text of 9 pages, in the author or dates of 2 comments, and in other parts of the document."
        );
        assert_eq!(
            pages_text(&BTreeSet::from([1, 2, 5])),
            "the text of pages 1, 2 and 5"
        );
        assert!(note(Source::OtherInfo, &Spots::default(), false).is_none());
    }

    #[test]
    fn strip_refuses_metadata_hits_and_notes_content_hits() {
        let strip = Policy::Strip { anonymise: true };
        let mut hits = Hits::default();
        hits.record(&strip, Source::OtherInfo, Place::Bookmark(1), false);
        hits.record(&strip, Source::OtherInfo, Place::CommentDetail(2), true);
        assert!(!hits.refuse);
        hits.record(&strip, Source::OtherInfo, Place::CommentDetail(2), false);
        assert!(hits.refuse);
        for place in [Place::Xmp("5 0 R"), Place::AppData, Place::Info("/Author")] {
            let mut hits = Hits::default();
            hits.record(&strip, Source::OtherInfo, place, false);
            assert!(hits.refuse, "{place:?}");
        }
        // Without anonymising, comment authors and dates are kept, so a hit there is a note.
        let mut hits = Hits::default();
        hits.record(
            &Policy::Strip { anonymise: false },
            Source::Field(Field::Author),
            Place::CommentDetail(4),
            false,
        );
        assert!(!hits.refuse);
        assert_eq!(
            hits.spots[&Source::Field(Field::Author)]
                .comment_details
                .len(),
            1
        );
    }

    #[test]
    fn edit_refuses_only_the_fields_it_set_or_cleared() {
        let removed_keys = BTreeSet::from(["/Custom".to_owned(), "/Subject".to_owned()]);
        let fields = BTreeMap::new();
        let edit = Policy::Edit {
            set: BTreeSet::from([Field::Title]),
            cleared: BTreeSet::from([Field::Subject]),
            removed_keys: &removed_keys,
            packet: Some(&fields),
        };
        let author = Source::Field(Field::Author);
        let mut hits = Hits::default();
        // The request's own text, and fields left alone.
        hits.record(&edit, author, Place::Info("/Title"), false);
        hits.record(&edit, author, Place::DocumentXmp(Field::Title), false);
        hits.record(&edit, author, Place::Info("/Keywords"), false);
        hits.record(&edit, author, Place::DocumentXmp(Field::Producer), false);
        hits.record(&edit, author, Place::Xmp("9 0 R"), false);
        hits.record(&edit, author, Place::AppData, false);
        assert!(!hits.refuse);
        let spots = &hits.spots[&author];
        assert!(spots.document_info && spots.document_xmp && spots.app_data);
        assert_eq!(spots.part_xmp.len(), 1);
        for place in [
            Place::Info("/Subject"),
            Place::Info("/Custom"),
            Place::DocumentXmp(Field::Subject),
        ] {
            let mut hits = Hits::default();
            hits.record(&edit, author, place, false);
            assert!(hits.refuse, "{place:?}");
        }
    }

    #[test]
    fn edit_does_not_search_for_a_previous_value_the_new_one_keeps() {
        let leaf = |raw: &str| Node::Leaf(RawValue::from_string(raw.to_owned()).unwrap());
        let old_info = BTreeMap::from([
            ("/Title".to_owned(), leaf(r#""u:Report""#)),
            ("/Author".to_owned(), leaf(r#""u:Jane Example""#)),
            ("/Company".to_owned(), leaf(r#""u:Fictional Unit""#)),
            ("/Keywords".to_owned(), leaf(r#""u:kept keywords""#)),
        ]);
        let packet = OldPacket {
            fields: BTreeMap::from([(Field::Author, vec!["J. Example".to_owned()])]),
            ..OldPacket::default()
        };
        let edited = BTreeMap::from([
            (Field::Title, Edited::Set("Report 2024")),
            (Field::Author, Edited::Cleared),
        ]);
        let removed = edit_removed(
            &old_info,
            Some(&packet),
            &edited,
            &BTreeSet::from(["/Company".to_owned(), "/Author".to_owned()]),
        );
        assert_eq!(
            removed.texts(),
            [
                (Source::Field(Field::Author), "jane example"),
                (Source::Field(Field::Author), "j. example"),
                (Source::OtherInfo, "fictional unit"),
            ]
        );
    }

    #[test]
    fn splits_streams_into_batches() {
        let streams: Vec<Searchable> = (0..5)
            .map(|n| Searchable {
                reference: format!("{n} 0 R"),
                length: BATCH_BYTES / 2,
                xmp: false,
            })
            .collect();
        let groups = batches(&streams);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0], ["0 0 R", "1 0 R"]);
        assert!(batches(&[]).is_empty());
    }
}
