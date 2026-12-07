//! Check 5 of the structural verifier (PLAN §5.2): each written copy is searched for the values the save
//! removed, in its decoded strings and its decompressed streams, and every place a value is found is
//! reported as metadata structure or page content.
//!
//! qpdf's JSON of the copy gives every string decoded, those of objects packed in object streams too: `u:`
//! text, or `b:` bytes, read here as UTF-16 or UTF-8 after a byte-order mark, as UTF-16 without one when
//! every other byte is zero, and otherwise as PDFDocEncoding. More qpdf runs give the decoded data of every
//! stream but pictures, fonts, attached files, object streams and cross-reference streams. A stream is
//! searched as text, with XML's character references decoded; an XMP packet (known by its dictionary, by
//! a `/Metadata` entry that points to it, or by how its data starts) is read as UTF-8 or UTF-16. Any other
//! stream is also searched for the text its text operators show (`Tj`, `TJ`, `'`, `"`), so a name drawn
//! in pieces, with spacing between them, is found too, and for the strings of its marked-content
//! properties (`/ActualText`, `/Alt`). Bytes that stand for one character each (what simple fonts draw,
//! and stream data that is neither UTF-8 nor UTF-16) are read as PDFDocEncoding and, when a removed value
//! could be drawn differently, also as WinAnsiEncoding and MacRomanEncoding.
//!
//! Values are compared ignoring case, runs of white space, invisible characters (soft hyphens,
//! zero-width spaces, byte-order marks) and the form of apostrophes, as whole words. Scripts written
//! without spaces between words are compared without word boundaries: Thai, Lao, Tibetan, Myanmar, Khmer
//! and the Tai scripts, Javanese, Balinese and Buginese, Chinese, Japanese, Yi, Tangut, Khitan and
//! Nushu, and Korean, whose particles are written joined to the word before them. Fullwidth Latin
//! letters and digits, though written among them, separate words as Latin does. A value shorter than
//! three characters (two in those scripts) or without a letter is not searched for: it would match
//! almost anywhere.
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
//!   with one note per field naming the places (the other document information entries share one, and
//!   so do comment authors); the value itself is never repeated.
//!
//! All the values are looked for in one pass over each text ([`Finder`]), so the work grows with the
//! text, not with the number of values, and each place a value occurs is then tested for the word
//! boundaries it needs. The search has limits, so that a crafted file cannot keep a save busy for long. A
//! copy is refused ([`AppError::CheckLimitReached`]) when its streams need more than
//! [`MAX_FETCH_RUNS`] qpdf runs, give more than [`MAX_SEARCH_OUTPUT`] bytes of qpdf output or
//! [`MAX_SEARCH_TEXT`] bytes of text to compare, when its text holds more than [`MAX_SEARCH_PLACES`]
//! places where a value occurs, or when it holds a single stream whose data is too large for one run.
//!
//! Not found: text drawn with fonts whose character codes are not the letters themselves (often the case
//! with embedded subset fonts) or that use encodings of their own, text drawn one letter at a time at
//! separate positions, text inside pictures, fonts or attached files, and stream data qpdf cannot decode.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::path::Path;

use aho_corasick::{AhoCorasick, AhoCorasickKind, MatchKind};
use serde::Deserialize;
use serde::de::IgnoredAny;

use super::comments::{self, ANONYMISED_AUTHOR};
use super::json::{self, JsonError, Node, PdfJson, PdfObject, is_reference};
use super::qpdf::{Ran, judge};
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
/// Most qpdf runs to fetch one copy's streams (a run whose JSON is over the cap and is split counts too).
const MAX_FETCH_RUNS: usize = 256;
/// Most bytes of qpdf output read to search one copy's streams; a run cut off at the cap counts in full.
const MAX_SEARCH_OUTPUT: u64 = 4 * 1024 * 1024 * 1024;
/// Most bytes of text compared for one copy, all readings of all its streams together.
const MAX_SEARCH_TEXT: u64 = 2 * 1024 * 1024 * 1024;
/// Most places where a value searched for occurs, in all the text compared for one copy (its strings
/// too). The values are looked for in one pass over each text, whatever their number, but each place one
/// occurs is then tested on its own ([`stands_alone`]), so a text holding a value at nearly every byte
/// would otherwise keep the search busy.
const MAX_SEARCH_PLACES: u64 = 1 << 26;
// Each value has one bit of a `u64` in [`Finder::find`].
const _: () = assert!(MAX_NEEDLES <= 64);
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
/// WinAnsiEncoding's characters for bytes 0x80 to 0x9F (ISO 32000-2, Annex D; the codes it does not
/// define read as U+FFFD). From 0xA0 up it is Latin-1.
const WINANSI_HIGH: [u32; 32] = [
    0x20AC, 0xFFFD, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0xFFFD, 0x017D, 0xFFFD, 0xFFFD, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0xFFFD, 0x017E, 0x0178,
];
/// MacRomanEncoding's characters for bytes 0x80 to 0xFF (ISO 32000-2, Annex D, with the Mac OS Roman
/// characters for the symbols it leaves out; 0xF0 reads as U+FFFD).
const MAC_ROMAN_HIGH: [u32; 128] = [
    0x00C4, 0x00C5, 0x00C7, 0x00C9, 0x00D1, 0x00D6, 0x00DC, 0x00E1, 0x00E0, 0x00E2, 0x00E4, 0x00E3,
    0x00E5, 0x00E7, 0x00E9, 0x00E8, 0x00EA, 0x00EB, 0x00ED, 0x00EC, 0x00EE, 0x00EF, 0x00F1, 0x00F3,
    0x00F2, 0x00F4, 0x00F6, 0x00F5, 0x00FA, 0x00F9, 0x00FB, 0x00FC, 0x2020, 0x00B0, 0x00A2, 0x00A3,
    0x00A7, 0x2022, 0x00B6, 0x00DF, 0x00AE, 0x00A9, 0x2122, 0x00B4, 0x00A8, 0x2260, 0x00C6, 0x00D8,
    0x221E, 0x00B1, 0x2264, 0x2265, 0x00A5, 0x00B5, 0x2202, 0x2211, 0x220F, 0x03C0, 0x222B, 0x00AA,
    0x00BA, 0x03A9, 0x00E6, 0x00F8, 0x00BF, 0x00A1, 0x00AC, 0x221A, 0x0192, 0x2248, 0x2206, 0x00AB,
    0x00BB, 0x2026, 0x00A0, 0x00C0, 0x00C3, 0x00D5, 0x0152, 0x0153, 0x2013, 0x2014, 0x201C, 0x201D,
    0x2018, 0x2019, 0x00F7, 0x25CA, 0x00FF, 0x0178, 0x2044, 0x00A4, 0x2039, 0x203A, 0xFB01, 0xFB02,
    0x2021, 0x00B7, 0x201A, 0x201E, 0x2030, 0x00C2, 0x00CA, 0x00C1, 0x00CB, 0x00C8, 0x00CD, 0x00CE,
    0x00CF, 0x00CC, 0x00D3, 0x00D4, 0xFFFD, 0x00D2, 0x00DA, 0x00DB, 0x00D9, 0x0131, 0x02C6, 0x02DC,
    0x00AF, 0x02D8, 0x02D9, 0x02DA, 0x00B8, 0x02DD, 0x02DB, 0x02C7,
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
    /// A match must not have a letter or digit of a spaced script ([`spaced_word_char`]) just before it /
    /// just after it.
    bound_start: bool,
    bound_end: bool,
}

impl Needle {
    /// The needle for `value`, unless it is too short to search for ([`searchable`]). A value longer
    /// than [`MAX_NEEDLE_CHARS`] is searched for by its beginning.
    fn new(source: Source, value: &str) -> Option<Self> {
        let normal = normalize(value);
        let cut = normal.chars().count() > MAX_NEEDLE_CHARS;
        let mut text: String = normal.chars().take(MAX_NEEDLE_CHARS).collect();
        if cut {
            text.truncate(text.trim_end().len());
        }
        if !searchable(&text) {
            return None;
        }
        Some(Self {
            source,
            bound_start: text.chars().next().is_some_and(spaced_word_char),
            bound_end: !cut && text.chars().next_back().is_some_and(spaced_word_char),
            text,
        })
    }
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
        let Some(needle) = Needle::new(source, value) else {
            return;
        };
        if !self
            .needles
            .iter()
            .any(|known| known.source == source && known.text == needle.text)
        {
            self.needles.push(needle);
        }
    }

    /// Whether a value could be drawn with bytes that PDFDocEncoding reads as other characters than
    /// WinAnsiEncoding or MacRomanEncoding: it has a character outside ASCII, an apostrophe (which
    /// typography draws as a quotation mark), or a space between words (both have a non-breaking space,
    /// at 0xA0 and 0xCA, where PDFDocEncoding has other characters).
    fn needs_other_encodings(&self) -> bool {
        self.needles.iter().any(|needle| {
            needle
                .text
                .chars()
                .any(|c| !c.is_ascii() || c == '\'' || c == ' ')
        })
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

/// The values Strip removed: the text of the original's document information (the standard fields first)
/// but the entries in `kept` (those Strip keeps in a dictionary another part of the file also uses), the
/// document fields of its XMP packet (`packet`), and, when comments are anonymised, their authors' names.
/// `/Trapped` is a flag, not something that identifies anyone, and is not searched for.
pub(super) fn strip_removed(
    doc: &PdfJson,
    packet: Option<&OldPacket>,
    anonymise: bool,
    kept: &BTreeSet<String>,
) -> Result<Removed, JsonError> {
    let mut removed = Removed::default();
    let info = info_texts(doc)?;
    for standard in [true, false] {
        for (key, text) in &info {
            if Field::from_info_key(key).is_some() == standard && !kept.contains(key) {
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
/// (`old_packet`), of each field the request set or cleared (a new value that still holds the old one as
/// a whole word keeps it, so it is not searched for), and the text of the other entries it removed
/// (`removed_keys`).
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
                && Needle::new(Source::Field(*field), &old)
                    .is_some_and(|needle| contains(&normalize(new), &needle))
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
    let finder = Finder::new(&removed.needles)?;
    let mut budget = Budget::default();
    let mut hits = Hits::default();
    let app_data = app_data_objects(written).map_err(|_| AppError::VerificationFailed)?;
    search_objects(written, &finder, policy, &app_data, &mut budget, &mut hits)?;
    if let Policy::Edit {
        packet: Some(fields),
        ..
    } = policy
    {
        for (field, values) in *fields {
            for value in values {
                let text = normalize(value);
                for needle in finder.find(&text, &mut budget, |_| true)? {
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
    let by_reference: BTreeMap<&str, &Searchable> = streams
        .iter()
        .map(|stream| (stream.reference.as_str(), stream))
        .collect();
    let other_encodings = removed.needs_other_encodings();
    let mut run = |args: &[&str]| qpdf.run(args, MAX_JSON_BYTES);
    for batch in batches(&streams) {
        fetch_streams(
            &mut run,
            qpdf.private_dir(),
            output,
            batch,
            &mut budget,
            &mut |reference, data, budget| {
                let Some(stream) = by_reference.get(reference) else {
                    return Ok(());
                };
                let xmp = stream.xmp || looks_like_xmp(data);
                let found = stream_sources(data, xmp, other_encodings, &finder, budget)?;
                let place = if xmp {
                    Place::Xmp(&stream.reference)
                } else if app_data.contains(&stream.reference) {
                    Place::AppData
                } else {
                    Place::Stream(&stream.reference)
                };
                for source in found {
                    hits.record(policy, source, place, false);
                }
                Ok(())
            },
        )?;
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
/// data. The strings' places count against `budget` as the streams' do.
fn search_objects(
    written: &PdfJson,
    finder: &Finder,
    policy: &Policy,
    app_data: &BTreeSet<String>,
    budget: &mut Budget,
    hits: &mut Hits,
) -> Result<(), AppError> {
    let json = |_: JsonError| AppError::VerificationFailed;
    let trailer = written.trailer().map_err(json)?;
    let info_entry = trailer.dict().and_then(|d| d.get("/Info"));
    let info = info_entry
        .and_then(Node::as_text)
        .filter(|text| is_reference(text))
        .map(|reference| format!("obj:{reference}"));
    // The visitors below cannot return an error, so the first one (a budget used up) is kept here, and
    // no string is searched after it.
    let mut failure = None;
    let record_info = |entries: &BTreeMap<String, Node>,
                       budget: &mut Budget,
                       failure: &mut Option<AppError>,
                       hits: &mut Hits| {
        for (entry, value) in entries {
            each_string(value, &mut |text| {
                find_in_string(finder, text, budget, failure, |needle| {
                    hits.record(policy, needle.source, Place::Info(entry), false);
                });
            });
        }
    };
    // The trailer's own strings are its file identifier; an /Info held in it directly is searched.
    if let Some(Node::Dict(entries)) = info_entry {
        record_info(entries, budget, &mut failure, hits);
    }
    let mut serial = 0usize;
    for (key, raw) in &written.objects {
        if failure.is_some() {
            break;
        }
        if key == "trailer" || (!raw.get().contains("\"u:") && !raw.get().contains("\"b:")) {
            continue;
        }
        let object = PdfObject::parse(raw).map_err(json)?;
        if info.as_deref() == Some(key.as_str())
            && let Node::Dict(entries) = object.node()
        {
            record_info(entries, budget, &mut failure, hits);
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
                let place = context.place();
                let anonymised = raw_text.trim() == ANONYMISED_AUTHOR;
                find_in_string(finder, text, budget, &mut failure, |needle| {
                    hits.record(policy, needle.source, place, anonymised);
                });
            },
        );
    }
    failure.map_or(Ok(()), Err)
}

/// Calls `record` with each needle `finder` finds in the string `text`, unless the search of an earlier
/// string went over `budget` (kept in `failure`, as is this one's going over it).
fn find_in_string(
    finder: &Finder,
    text: &str,
    budget: &mut Budget,
    failure: &mut Option<AppError>,
    mut record: impl FnMut(&Needle),
) {
    if failure.is_some() {
        return;
    }
    match finder.find(text, budget, |_| true) {
        Ok(found) => found.into_iter().for_each(&mut record),
        Err(error) => *failure = Some(error),
    }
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

/// Text from a PDF string's bytes: UTF-16 (either byte order) or UTF-8 after a byte-order mark, UTF-16
/// without one when every other byte is zero ([`unmarked_utf16`]), otherwise PDFDocEncoding.
fn text_from_bytes(bytes: &[u8]) -> String {
    match bytes {
        [0xFE, 0xFF, rest @ ..] => utf16(rest, true).collect(),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, false).collect(),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => match unmarked_utf16(bytes) {
            Some(big_endian) => utf16(bytes, big_endian).collect(),
            None => pdfdoc(bytes),
        },
    }
}

/// The byte order of a string stored as UTF-16 without a byte-order mark, as some writers store Latin-1
/// text: at least two characters, every other byte zero and none of the others (so every character is
/// below U+0100; a name with other letters stored so is read as PDFDocEncoding, and not found).
fn unmarked_utf16(bytes: &[u8]) -> Option<bool> {
    if bytes.len() < 4 || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let (pairs, _) = bytes.as_chunks::<2>();
    if pairs.iter().all(|&[high, low]| high == 0 && low != 0) {
        Some(true)
    } else if pairs.iter().all(|&[low, high]| high == 0 && low != 0) {
        Some(false)
    } else {
        None
    }
}

/// The characters of UTF-16 data (an odd last byte is left out, a lone surrogate reads as U+FFFD).
fn utf16(bytes: &[u8], big_endian: bool) -> impl Iterator<Item = char> + '_ {
    let (pairs, _) = bytes.as_chunks::<2>();
    let units = pairs.iter().map(move |&pair| {
        if big_endian {
            u16::from_be_bytes(pair)
        } else {
            u16::from_le_bytes(pair)
        }
    });
    char::decode_utf16(units).map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
}

/// How a byte that stands for one character is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    /// PDFDocEncoding, the encoding of PDF text strings, which shares ASCII and most of Latin-1.
    PdfDoc,
    /// WinAnsiEncoding, the usual encoding of simple fonts (Windows code page 1252).
    WinAnsi,
    /// MacRomanEncoding, the encoding of simple fonts from older Mac applications.
    MacRoman,
}

impl Encoding {
    fn char(self, byte: u8) -> char {
        let code = match (self, byte) {
            (Self::PdfDoc, 0x18..=0x1F) => PDFDOC_ACCENTS[usize::from(byte - 0x18)],
            (Self::PdfDoc, 0x80..=0xA0) => PDFDOC_HIGH[usize::from(byte - 0x80)],
            (Self::WinAnsi, 0x80..=0x9F) => WINANSI_HIGH[usize::from(byte - 0x80)],
            (Self::MacRoman, 0x80..=0xFF) => MAC_ROMAN_HIGH[usize::from(byte - 0x80)],
            _ => u32::from(byte),
        };
        char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER)
    }

    /// Whether `bytes` read in this encoding give letters PDFDocEncoding reads differently.
    fn differs_from_pdfdoc(self, bytes: &[u8]) -> bool {
        match self {
            Self::PdfDoc => false,
            Self::WinAnsi => bytes.iter().any(|byte| (0x80..=0xA0).contains(byte)),
            Self::MacRoman => bytes.iter().any(|&byte| byte >= 0x80),
        }
    }
}

/// Bytes read as PDFDocEncoding.
fn pdfdoc(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|&byte| Encoding::PdfDoc.char(byte))
        .collect()
}

/// Stream data in the compared form ([`Compared`]), with XML's references decoded ([`Entities`]): read as
/// UTF-16 (either byte order) or UTF-8 after a byte-order mark, as UTF-16 without one when `xml` and the
/// zero byte of the first character shows it, as UTF-8 when it is valid, and otherwise one byte per
/// character in `encoding`. The flag says the data was read one byte per character.
fn read_as_text(data: &[u8], xml: bool, encoding: Encoding) -> (String, bool) {
    let capacity = data.len();
    let text = match data {
        [0xFE, 0xFF, rest @ ..] => compare(Entities::new(utf16(rest, true)), capacity),
        [0xFF, 0xFE, rest @ ..] => compare(Entities::new(utf16(rest, false)), capacity),
        [0, second, ..] if xml && *second != 0 => {
            compare(Entities::new(utf16(data, true)), capacity)
        }
        [first, 0, ..] if xml && *first != 0 => {
            compare(Entities::new(utf16(data, false)), capacity)
        }
        [0xEF, 0xBB, 0xBF, rest @ ..] => compare(
            Entities::new(String::from_utf8_lossy(rest).chars()),
            capacity,
        ),
        _ => match std::str::from_utf8(data) {
            Ok(text) => compare(Entities::new(text.chars()), capacity),
            Err(_) => {
                let chars = data.iter().map(|&byte| encoding.char(byte));
                return (compare(Entities::new(chars), capacity), true);
            }
        },
    };
    (text, false)
}

/// Whether data read one byte per character looks like text rather than binary data: at most one byte
/// in a hundred is a control character other than white space.
fn looks_like_text(data: &[u8]) -> bool {
    let controls = data
        .iter()
        .filter(|&&byte| matches!(byte, 0..=8 | 0x0B | 0x0E..=0x1F | 0x7F))
        .count();
    controls <= data.len() / 100
}

/// RDF's namespace. XMP allows a packet whose top element is this namespace's `RDF`.
const RDF_NAMESPACE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";

/// Whether stream data is an XMP packet by how it starts (after a byte-order mark and white space): with
/// a packet header, an `x:xmpmeta` element (`x:xapmeta` in older packets), an `RDF` element in RDF's
/// namespace (`rdf:RDF`, under any prefix), or an XML declaration that such an element follows closely.
/// The names are compared in lower case, as the start is read in the compared form.
fn looks_like_xmp(data: &[u8]) -> bool {
    let (head, _) = read_as_text(&data[..data.len().min(1024)], true, Encoding::PdfDoc);
    let rdf = head.contains(RDF_NAMESPACE);
    // `tag`: what follows a `<`.
    let top = |tag: &str| {
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .next()
            .unwrap_or_default();
        name == "x:xmpmeta"
            || name == "x:xapmeta"
            || (rdf && (name == "rdf" || name.ends_with(":rdf")))
    };
    head.starts_with("<?xpacket")
        || head.strip_prefix('<').is_some_and(top)
        || (head.starts_with("<?xml") && head.split('<').skip(1).any(top))
}

/// Calls `visit` with each reading of a stream's data in the compared form, one at a time so that only
/// one is held: the data as text ([`read_as_text`]) and, for a stream other than an XMP packet, the text
/// its operators show and the strings of its marked-content properties ([`shown_text`]). Bytes that stand
/// for one character each are read as PDFDocEncoding and, when `other_encodings` is set and the bytes give
/// other letters in them, as WinAnsiEncoding and MacRomanEncoding too; for the data as text, only when it
/// looks like text ([`looks_like_text`]).
fn each_reading(
    data: &[u8],
    xmp: bool,
    other_encodings: bool,
    visit: &mut impl FnMut(&str) -> Result<(), AppError>,
) -> Result<(), AppError> {
    const OTHERS: [Encoding; 2] = [Encoding::WinAnsi, Encoding::MacRoman];
    let (text, bytewise) = read_as_text(data, xmp, Encoding::PdfDoc);
    visit(&text)?;
    drop(text);
    if bytewise && other_encodings && looks_like_text(data) {
        for encoding in OTHERS {
            if encoding.differs_from_pdfdoc(data) {
                visit(&read_as_text(data, xmp, encoding).0)?;
            }
        }
    }
    if xmp {
        return Ok(());
    }
    let shown = shown_text(data);
    let read = |encoding: Encoding| {
        let chars = shown.text.iter().map(move |&byte| encoding.char(byte));
        compare(chars, shown.text.len())
    };
    visit(&read(Encoding::PdfDoc))?;
    if other_encodings {
        for encoding in OTHERS {
            if encoding.differs_from_pdfdoc(&shown.text) {
                visit(&read(encoding))?;
            }
        }
    }
    if !shown.properties.is_empty() {
        visit(&normalize(&shown.properties))?;
    }
    Ok(())
}

/// The sources of the needles that stand on their own in some reading of a stream's data
/// ([`each_reading`]); each reading is charged to `budget`'s text.
fn stream_sources(
    data: &[u8],
    xmp: bool,
    other_encodings: bool,
    finder: &Finder,
    budget: &mut Budget,
) -> Result<BTreeSet<Source>, AppError> {
    let mut found = BTreeSet::new();
    each_reading(data, xmp, other_encodings, &mut |text| {
        budget.text(text.len())?;
        for needle in finder.find(text, budget, |needle| !found.contains(&needle.source))? {
            found.insert(needle.source);
        }
        Ok(())
    })?;
    Ok(found)
}

/// Characters with XML's character references and its five named entities replaced by the characters
/// they stand for. A reference has at most 10 characters between its `&` and its `;`, so the reader never
/// looks further ahead than that: each character is looked at a bounded number of times.
struct Entities<I> {
    chars: I,
    /// Characters read ahead and not given yet.
    ahead: VecDeque<char>,
    /// The characters looked at after an `&`, which the tests bound.
    #[cfg(test)]
    looked: usize,
}

impl<I: Iterator<Item = char>> Entities<I> {
    fn new(chars: I) -> Self {
        Self {
            chars,
            ahead: VecDeque::new(),
            #[cfg(test)]
            looked: 0,
        }
    }
}

impl<I: Iterator<Item = char>> Iterator for Entities<I> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        let c = match self.ahead.pop_front() {
            Some(c) => c,
            None => self.chars.next()?,
        };
        if c != '&' {
            return Some(c);
        }
        // The name read so far is the first `index` characters after the `&`.
        let mut name = [0u8; 10];
        for index in 0..=name.len() {
            #[cfg(test)]
            {
                self.looked += 1;
            }
            let next = match self.ahead.get(index) {
                Some(&next) => next,
                None => match self.chars.next() {
                    Some(next) => {
                        self.ahead.push_back(next);
                        next
                    }
                    None => break,
                },
            };
            if next == ';' {
                let decoded = std::str::from_utf8(&name[..index]).ok().and_then(reference);
                if let Some(decoded) = decoded {
                    self.ahead.drain(..=index);
                    return Some(decoded);
                }
                break;
            }
            // A name is ASCII and at most 10 characters long.
            if !next.is_ascii() || index == name.len() {
                break;
            }
            name[index] = next as u8;
        }
        Some('&')
    }
}

/// The character an XML reference stands for (`amp`, `#74`, `#x4A`, without the `&` and `;`).
fn reference(name: &str) -> Option<char> {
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
    Some(c)
}

/// Text in the form the search compares, built one character at a time: lower case; each run of white
/// space (and NUL) as one space, none at the ends; soft hyphens, zero-width spaces, word joiners and
/// byte-order marks left out; and the single quotation marks and apostrophes typography uses as `'`.
struct Compared {
    text: String,
    space: bool,
}

impl Compared {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            text: String::with_capacity(capacity),
            space: false,
        }
    }

    fn push(&mut self, c: char) {
        if c.is_whitespace() || c == '\0' {
            self.space = true;
            return;
        }
        let code = u32::from(c);
        if matches!(code, 0x00AD | 0x200B | 0x2060 | 0xFEFF) {
            return;
        }
        if self.space && !self.text.is_empty() {
            self.text.push(' ');
        }
        self.space = false;
        if matches!(code, 0x2018 | 0x2019 | 0x201B | 0x02BC | 0xFF07) {
            self.text.push('\'');
        } else if c.is_ascii() {
            self.text.push(c.to_ascii_lowercase());
        } else {
            self.text.extend(c.to_lowercase());
        }
    }
}

/// `chars` in the compared form ([`Compared`]); `capacity` is a guess at its length in bytes.
fn compare(chars: impl Iterator<Item = char>, capacity: usize) -> String {
    let mut compared = Compared::with_capacity(capacity);
    chars.for_each(|c| compared.push(c));
    compared.text
}

/// Text in the compared form ([`Compared`]).
fn normalize(text: &str) -> String {
    compare(text.chars(), text.len())
}

/// A character of a script written without spaces between words: Thai, Lao, Tibetan, Myanmar, Khmer and
/// the Tai scripts, Javanese, Balinese and Buginese, Chinese (with its radicals, strokes and
/// compatibility forms), Japanese kana, Korean
/// (whose particles are written joined to the word before them), Yi, Tangut, Khitan and Nushu, and the
/// fullwidth and halfwidth forms used with them, except fullwidth Latin letters and digits, which
/// separate words as Latin does.
fn unspaced(c: char) -> bool {
    matches!(
        u32::from(c),
        0x0E00..=0x0FFF // Thai, Lao, Tibetan
            | 0x1000..=0x109F // Myanmar
            | 0x1100..=0x11FF // Hangul Jamo
            | 0x1780..=0x17FF // Khmer
            | 0x1950..=0x19FF // Tai Le, New Tai Lue, Khmer symbols
            | 0x1A00..=0x1A1F // Buginese
            | 0x1A20..=0x1AAF // Tai Tham
            | 0x1B00..=0x1B7F // Balinese
            | 0x2E80..=0x2FDF // CJK and Kangxi radicals
            | 0x2FF0..=0x31FF // CJK symbols and punctuation, kana, Bopomofo, Hangul compatibility jamo
            | 0x3200..=0x9FFF // enclosed CJK, CJK compatibility, CJK ideographs
            | 0xA000..=0xA4CF // Yi
            | 0xA960..=0xA97F // Hangul Jamo Extended-A
            | 0xA980..=0xA9DF // Javanese
            | 0xA9E0..=0xA9FF // Myanmar Extended-B
            | 0xAA60..=0xAADF // Myanmar Extended-A, Tai Viet
            | 0xAC00..=0xD7FF // Hangul syllables, Hangul Jamo Extended-B
            | 0xF900..=0xFAFF // CJK compatibility ideographs
            | 0xFE30..=0xFE4F // CJK compatibility forms
            | 0xFF00..=0xFF0F // fullwidth punctuation (then fullwidth digits, left out)
            | 0xFF1A..=0xFF20 // fullwidth punctuation (then fullwidth capital letters, left out)
            | 0xFF3B..=0xFF40 // fullwidth punctuation (then fullwidth small letters, left out)
            | 0xFF5B..=0xFFEF // fullwidth punctuation, halfwidth kana and Hangul, fullwidth symbols
            | 0x16FE0..=0x18D8F // ideographic symbols, Tangut, Khitan
            | 0x1AFF0..=0x1B2FF // kana supplements and extensions, Nushu
            | 0x20000..=0x323AF // CJK ideographs, extensions B onwards
    )
}

/// A letter or digit of a script that separates words with spaces: one that a whole word cannot have next
/// to it.
fn spaced_word_char(c: char) -> bool {
    c.is_alphanumeric() && !unspaced(c)
}

/// Whether a value is worth searching for: it has a letter, and three characters or more, counting a
/// character of a script written without spaces ([`unspaced`]) as two.
fn searchable(text: &str) -> bool {
    let weight: usize = text
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if unspaced(c) { 2 } else { 1 })
        .sum();
    weight >= 3 && text.chars().any(char::is_alphabetic)
}

/// The values searched for, found in one pass over a text whatever their number: an Aho-Corasick
/// automaton gives every place where each value occurs, overlapping places too, in time linear in the
/// text and the places, and each place is then tested for the word boundaries its value needs
/// ([`stands_alone`]).
struct Finder<'n> {
    needles: &'n [Needle],
    automaton: AhoCorasick,
}

impl<'n> Finder<'n> {
    /// The automaton is a contiguous NFA, whose memory grows with the values' total length: the DFA the
    /// library would pick for so few values has a row of transitions for each state, up to hundreds of
    /// megabytes for 64 values of [`MAX_NEEDLE_CHARS`] characters.
    fn new(needles: &'n [Needle]) -> Result<Self, AppError> {
        let automaton = AhoCorasick::builder()
            .match_kind(MatchKind::Standard)
            .kind(Some(AhoCorasickKind::ContiguousNFA))
            .build(needles.iter().map(|needle| needle.text.as_bytes()))
            .map_err(|_| AppError::VerificationFailed)?;
        Ok(Self { needles, automaton })
    }

    /// The needles that `wanted` keeps and that stand on their own somewhere in `text` (compared form),
    /// each once. Every place where a needle occurs counts against `budget` ([`MAX_SEARCH_PLACES`]),
    /// wanted or not, until each wanted needle is found.
    fn find(
        &self,
        text: &str,
        budget: &mut Budget,
        wanted: impl Fn(&Needle) -> bool,
    ) -> Result<Vec<&'n Needle>, AppError> {
        // The needles still looked for, one bit each.
        let mut open = 0u64;
        for (index, needle) in self.needles.iter().enumerate() {
            if wanted(needle) {
                open |= 1 << index;
            }
        }
        let mut found = Vec::new();
        if open == 0 {
            return Ok(found);
        }
        for place in self.automaton.find_overlapping_iter(text) {
            budget.place()?;
            let index = place.pattern().as_usize();
            let needle = &self.needles[index];
            if open & (1 << index) != 0 && stands_alone(text, place.start(), needle) {
                open &= !(1 << index);
                found.push(needle);
                if open == 0 {
                    break;
                }
            }
        }
        Ok(found)
    }
}

/// Whether `text` (compared form) holds `needle` where it stands on its own ([`Finder`]).
fn contains(text: &str, needle: &Needle) -> bool {
    Finder::new(std::slice::from_ref(needle))
        .and_then(|finder| finder.find(text, &mut Budget::default(), |_| true))
        .is_ok_and(|found| !found.is_empty())
}

/// Whether the place `start` where `needle` occurs in `text` has no letter or digit of a spaced script
/// just before or just after it, where the needle asks for that.
fn stands_alone(text: &str, start: usize, needle: &Needle) -> bool {
    let end = start + needle.text.len();
    (!needle.bound_start
        || !text[..start]
            .chars()
            .next_back()
            .is_some_and(spaced_word_char))
        && (!needle.bound_end || !text[end..].chars().next().is_some_and(spaced_word_char))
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
/// cross-reference streams and `skip` (the document packet Edit wrote). A stream is an XMP packet when its
/// dictionary says so or a `/Metadata` entry points to it.
fn searchable_streams(doc: &PdfJson, skip: Option<&str>) -> Result<Vec<Searchable>, JsonError> {
    let mut excluded: BTreeSet<String> = skip.map(str::to_owned).into_iter().collect();
    let mut packets: BTreeSet<String> = BTreeSet::new();
    for raw in doc.objects.values() {
        let text = raw.get();
        if !text.contains("\"/FontFile")
            && !text.contains("\"/EF\"")
            && !text.contains("\"/Metadata\"")
        {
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
            if let Some(target) = dict
                .get("/Metadata")
                .and_then(Node::as_text)
                .filter(|text| is_reference(text))
            {
                packets.insert(target);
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
            xmp: is_xmp_stream(&object) || packets.contains(reference),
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

/// qpdf's JSON of the streams asked for. Their data (base64, which JSON never escapes) is borrowed from
/// qpdf's output rather than copied.
#[derive(Deserialize)]
struct DataDocument<'a> {
    #[serde(borrow)]
    qpdf: (IgnoredAny, BTreeMap<String, DataObject<'a>>),
}

#[derive(Deserialize)]
struct DataObject<'a> {
    #[serde(borrow)]
    stream: Option<DataStream<'a>>,
}

#[derive(Deserialize)]
struct DataStream<'a> {
    dict: BTreeMap<String, IgnoredAny>,
    #[serde(borrow)]
    data: Option<&'a str>,
}

/// The limits of one copy's search; tests set lower ones.
#[derive(Clone, Copy, Debug)]
struct Limits {
    runs: usize,
    output: u64,
    text: u64,
    places: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            runs: MAX_FETCH_RUNS,
            output: MAX_SEARCH_OUTPUT,
            text: MAX_SEARCH_TEXT,
            places: MAX_SEARCH_PLACES,
        }
    }
}

/// What the search of one copy has used of its limits ([`MAX_FETCH_RUNS`], [`MAX_SEARCH_OUTPUT`],
/// [`MAX_SEARCH_TEXT`], [`MAX_SEARCH_PLACES`]). Going over one refuses the copy
/// ([`AppError::CheckLimitReached`]).
#[derive(Debug, Default)]
struct Budget {
    limits: Limits,
    runs: usize,
    output: u64,
    text: u64,
    places: u64,
}

impl Budget {
    fn run(&mut self) -> Result<(), AppError> {
        self.runs += 1;
        if self.runs > self.limits.runs {
            return Err(AppError::CheckLimitReached);
        }
        Ok(())
    }

    fn output(&mut self, bytes: usize) -> Result<(), AppError> {
        Self::spend(&mut self.output, bytes, self.limits.output)
    }

    fn text(&mut self, bytes: usize) -> Result<(), AppError> {
        Self::spend(&mut self.text, bytes, self.limits.text)
    }

    fn place(&mut self) -> Result<(), AppError> {
        Self::spend(&mut self.places, 1, self.limits.places)
    }

    fn spend(used: &mut u64, bytes: usize, limit: u64) -> Result<(), AppError> {
        *used = used.saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
        if *used > limit {
            return Err(AppError::CheckLimitReached);
        }
        Ok(())
    }
}

/// Runs qpdf with the given arguments, as [`Qpdf::run`] does with [`MAX_JSON_BYTES`] as its cap; tests
/// give a stand-in.
type Runner<'r> = dyn FnMut(&[&str]) -> Result<Ran, AppError> + 'r;

/// Asks qpdf (through `run`, working in `dir`, the private folder that holds `file`) for the decoded data
/// of `streams` in `file` and calls `visit` with each stream's reference and data, one stream at a time.
/// A run whose JSON is over the cap (qpdf's [`AppError::ArchiveLimitExceeded`]) is split in two; a single
/// stream over it cannot be searched, so the copy is refused ([`AppError::CheckLimitReached`]), as it is
/// when the runs go over `budget`. Data qpdf could not decode (its dictionary still names a filter) is
/// skipped.
fn fetch_streams(
    run: &mut Runner<'_>,
    dir: &Path,
    file: &PrivateTempFile,
    streams: Vec<&str>,
    budget: &mut Budget,
    visit: &mut impl FnMut(&str, &[u8], &mut Budget) -> Result<(), AppError>,
) -> Result<(), AppError> {
    budget.run()?;
    let (arguments, mut writer) = PrivateTempFile::create(dir, "pdf-search")?;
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
    let ran = match run(&[argument_file.as_str()]) {
        Err(AppError::ArchiveLimitExceeded) if streams.len() > 1 => {
            drop(arguments);
            budget.output(MAX_JSON_BYTES)?;
            let mut first = streams;
            let second = first.split_off(first.len() / 2);
            fetch_streams(run, dir, file, first, budget, visit)?;
            return fetch_streams(run, dir, file, second, budget, visit);
        }
        Err(AppError::ArchiveLimitExceeded) => return Err(AppError::CheckLimitReached),
        ran => ran?,
    };
    budget.output(ran.stdout.len())?;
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
        let data = json::base64_decode(data).ok_or(AppError::PdfToolFailed)?;
        visit(reference, &data, budget)?;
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

/// The text of a `TJ` array, built as the array is read: its strings joined, with a space between two of
/// them where an adjustment between them is wide enough to be a word space. It holds no more than the
/// array's strings, however many pieces the array has.
#[derive(Debug, Default)]
struct ArrayText {
    text: Vec<u8>,
    /// A word space came before the first string.
    space_before: bool,
    /// A word space came after the last string so far.
    space_after: bool,
}

impl ArrayText {
    fn push_text(&mut self, text: &[u8]) {
        // An empty string shows nothing; leaving it out changes only runs of spaces, which the search
        // compares as one.
        if text.is_empty() {
            return;
        }
        if self.space_after {
            self.text.push(b' ');
            self.space_after = false;
        }
        self.text.extend_from_slice(text);
    }

    fn push_space(&mut self) {
        if self.text.is_empty() {
            self.space_before = true;
        } else {
            self.space_after = true;
        }
    }
}

/// What a content stream shows ([`shown_text`]).
#[derive(Debug, Default, PartialEq)]
struct Shown {
    /// The bytes of the strings text operators show, with a space where the text moves.
    text: Vec<u8>,
    /// The strings in its marked-content properties (`/ActualText`, `/Alt`, `/E`), read as PDF text
    /// strings ([`text_from_bytes`]) and separated by spaces.
    properties: String,
}

/// The text a content stream shows: the strings given to `Tj`, `'`, `"` and `TJ`, in order, with a space
/// where the text moves to another place and for a `TJ` adjustment wide enough to be a word space; and
/// the strings of the property lists (`<< >>`) of its marked content. Inline pictures are skipped. Any
/// other stream gives little or nothing.
fn shown_text(data: &[u8]) -> Shown {
    let mut shown = Shown::default();
    let mut moved = false;
    // An operator uses only the last string or array before it, so each replaces the one before: the
    // reader holds no more than the stream's own size, whatever it is made of.
    let mut string: Option<Vec<u8>> = None;
    let mut array: Option<ArrayText> = None;
    let mut last_array: Option<ArrayText> = None;
    // How many dictionaries deep the reader is: their strings are properties, not text shown. An operator
    // ends them all (there is none inside a dictionary), so an unclosed one does not hide the rest.
    let mut depth = 0usize;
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
            b'<' if data.get(at + 1) == Some(&b'<') => {
                depth += 1;
                at += 2;
                continue;
            }
            b'>' if depth > 0 && data.get(at + 1) == Some(&b'>') => {
                depth -= 1;
                at += 2;
                continue;
            }
            b'(' | b'<' => {
                let (text, next) = if data[at] == b'(' {
                    literal_string(data, at + 1)
                } else {
                    hex_string(data, at + 1)
                };
                if depth > 0 {
                    if !shown.properties.is_empty() {
                        shown.properties.push(' ');
                    }
                    shown.properties.push_str(&text_from_bytes(&text));
                } else {
                    match array.as_mut() {
                        Some(open) => open.push_text(&text),
                        None => string = Some(text),
                    }
                }
                at = next;
                continue;
            }
            b'[' if depth == 0 => array = Some(ArrayText::default()),
            b']' if depth == 0 => {
                if let Some(closed) = array.take() {
                    last_array = Some(closed);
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
                    if depth == 0
                        && number <= WORD_SPACE
                        && let Some(open) = array.as_mut()
                    {
                        open.push_space();
                    }
                    continue;
                }
                if matches!(token, b"true" | b"false" | b"null") {
                    continue;
                }
                depth = 0;
                match token {
                    b"Tj" => {
                        if let Some(text) = &string {
                            show(&mut shown.text, &mut moved, text);
                        }
                    }
                    b"'" | b"\"" => {
                        moved = true;
                        if let Some(text) = &string {
                            show(&mut shown.text, &mut moved, text);
                        }
                    }
                    b"TJ" => {
                        if let Some(closed) = &last_array {
                            moved |= closed.space_before;
                            if !closed.text.is_empty() {
                                show(&mut shown.text, &mut moved, &closed.text);
                            }
                            moved |= closed.space_after;
                        }
                    }
                    b"Td" | b"TD" | b"Tm" | b"T*" | b"BT" | b"ET" => moved = true,
                    b"BI" => at = skip_inline_image(data, at),
                    _ => {}
                }
                string = None;
                last_array = None;
                array = None;
                continue;
            }
        }
        at += 1;
    }
    shown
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
    use serde_json::value::RawValue;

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
        // A Latin name written into Chinese text stands on its own.
        let jane = needle("Jane");
        assert!(contains(
            &normalize(&format!("{}Jane{}", text(&[0x8FD9]), text(&[0x7684]))),
            &jane
        ));
        // Korean particles are written joined to the name.
        let korean = text(&[0xAE40, 0xBBFC, 0xC218]);
        let found = needle(&korean);
        assert!(contains(&format!("{korean}{}", text(&[0xC758])), &found));
        // Vietnamese and Georgian separate words with spaces, whatever their letters' code points.
        let vietnamese = text(&[0x48, 0x75, 0x1EC7]);
        let found = needle(&vietnamese);
        assert!(contains(&normalize(&format!("{vietnamese}, 1")), &found));
        assert!(!contains(&normalize(&format!("{vietnamese}s")), &found));
        let georgian = text(&[0x10DC, 0x10D8, 0x10DC, 0x10DD]);
        let found = needle(&georgian);
        assert!(!contains(&format!("{georgian}{}", text(&[0x10E1])), &found));
        assert!(contains(&format!("({georgian})"), &found));
        // Fullwidth Latin separates words as Latin does, also when written among Japanese.
        let wide = text(&[0xFF2A, 0xFF2F, 0xFF25]);
        let found = needle(&wide);
        assert!(!contains(
            &normalize(&format!("{wide}{} Example", text(&[0xFF2C]))),
            &found
        ));
        assert!(contains(
            &normalize(&format!("{} Example", text(&[0xFF4A, 0xFF4F, 0xFF45]))),
            &found
        ));
        let company = text(&[0x682A, 0x5F0F, 0x4F1A, 0x793E]);
        assert!(contains(
            &normalize(&format!("{company}{wide}{}", text(&[0x3055, 0x3093]))),
            &found
        ));
        // Halfwidth kana are still written without spaces.
        let kana = text(&[0xFF76, 0xFF85]);
        let found = needle(&kana);
        assert!(contains(
            &normalize(&format!("{kana}{}", text(&[0xFF80]))),
            &found
        ));
        // So are Javanese, Balinese and Buginese: a name is found after a letter of its own script.
        for letters in [
            [0xA98F, 0xA9A0, 0xA9A4, 0xA9AB],
            [0x1B13, 0x1B26, 0x1B2B, 0x1B13],
            [0x1A00, 0x1A09, 0x1A0A, 0x1A06],
        ] {
            let found = needle(&text(&letters[1..]));
            assert!(contains(&text(&letters), &found), "{letters:x?}");
        }
    }

    #[test]
    fn compares_apostrophes_and_invisible_characters_alike() {
        let name = needle(&format!("Se{}n O'Brien", text(&[0xE1])));
        let drawn = format!("SE{}N O{}BRIEN", text(&[0xC1]), text(&[0x2019]));
        assert!(contains(&normalize(&drawn), &name));
        let hidden = format!(
            "{}Se{}n O{}Bri{}en",
            text(&[0xFEFF]),
            text(&[0xE1]),
            text(&[0x02BC]),
            text(&[0x00AD])
        );
        assert!(contains(&normalize(&hidden), &name));
    }

    #[test]
    fn tries_every_place_in_linear_time() {
        // A later place, overlapping an earlier one, may be the one that stands on its own.
        let found = needle("ab ab");
        assert!(contains("xab ab ab", &found));
        assert!(!contains("xab abx", &found));
        // A value of 1,000 letters against a long run of the same letter: every place fails the word
        // test, which a new search from each place would take about a thousand million steps to show.
        let long = needle(&"a".repeat(1000));
        let run = "a".repeat(1 << 20);
        assert!(!contains(&run, &long));
        assert!(contains(&format!("{run} {}", "a".repeat(1000)), &long));
        assert!(!contains(&format!("{run} {}b", "a".repeat(1000)), &long));
    }

    #[test]
    fn short_or_letterless_values_are_not_searched() {
        let mut removed = Removed::default();
        for value in ["JD", "12345", "  ", "--", "2020-01", "1.5"] {
            removed.add(Source::OtherInfo, value);
        }
        assert!(removed.needles.is_empty(), "{:?}", removed.texts());
        // Two letters of a script that separates words with spaces are too few, whatever its code points.
        removed.add(Source::OtherInfo, &text(&[0x10DC, 0x10D8]));
        assert!(removed.needles.is_empty(), "{:?}", removed.texts());
        // So are two fullwidth Latin letters, though written among scripts where two would do.
        removed.add(Source::OtherInfo, &text(&[0xFF2A, 0xFF24]));
        assert!(removed.needles.is_empty(), "{:?}", removed.texts());
        removed.add(Source::OtherInfo, &text(&[0x738B, 0x4F1F]));
        removed.add(Source::OtherInfo, "Ann");
        removed.add(Source::OtherInfo, "ann");
        assert_eq!(removed.needles.len(), 2);
        assert!(removed.needs_other_encodings());
        let mut ascii = Removed::default();
        ascii.add(Source::OtherInfo, "Example");
        assert!(!ascii.needs_other_encodings());
        ascii.add(Source::OtherInfo, "O'Brien");
        assert!(ascii.needs_other_encodings());
        // Words may be drawn with a non-breaking space between them.
        let mut words = Removed::default();
        words.add(Source::OtherInfo, "Jane Example");
        assert!(words.needs_other_encodings());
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
        // UTF-16 without a byte-order mark, as some writers store Latin text.
        assert_eq!(
            string_text(&leaf(r#""b:004a0061006e0065""#)).as_deref(),
            Some("Jane")
        );
        assert_eq!(
            string_text(&leaf(r#""b:4a0061006e006500""#)).as_deref(),
            Some("Jane")
        );
        assert_eq!(text_from_bytes(&[0, 0x4A]), text(&[0, 0x4A]));
        assert_eq!(text_from_bytes(&[0, 0, 0, 0x4A]), text(&[0, 0, 0, 0x4A]));
    }

    #[test]
    fn reads_bytes_in_the_encodings_simple_fonts_use() {
        let read = |bytes: &[u8], encoding: Encoding| -> String {
            bytes.iter().map(|&byte| encoding.char(byte)).collect()
        };
        // An s with a caron, an apostrophe and an e with an acute, in each encoding.
        assert_eq!(
            read(b"\x9a\x92", Encoding::WinAnsi),
            text(&[0x0161, 0x2019])
        );
        assert_eq!(read(b"\x9a\x92", Encoding::PdfDoc), text(&[0x0131, 0x2122]));
        assert_eq!(
            read(b"\x8e\xd5\x9f", Encoding::MacRoman),
            text(&[0xE9, 0x2019, 0xFC])
        );
        assert_eq!(
            read(b"caf\xe9", Encoding::WinAnsi),
            text(&[0x63, 0x61, 0x66, 0xE9])
        );
        assert!(Encoding::WinAnsi.differs_from_pdfdoc(b"Nov\xe1\x9a"));
        assert!(!Encoding::WinAnsi.differs_from_pdfdoc(b"Nov\xe1k"));
        assert!(Encoding::MacRoman.differs_from_pdfdoc(b"Nov\xe1k"));
        assert!(!Encoding::MacRoman.differs_from_pdfdoc(b"Novak"));
    }

    /// Every reading [`each_reading`] gives of `data`.
    fn readings(data: &[u8], xmp: bool, other_encodings: bool) -> Vec<String> {
        let mut texts = Vec::new();
        each_reading(data, xmp, other_encodings, &mut |text| {
            texts.push(text.to_owned());
            Ok(())
        })
        .unwrap();
        texts
    }

    #[test]
    fn reads_page_text_in_each_encoding_a_value_needs() {
        // "Prepared by Tomas Novak" with an s caron (WinAnsi 0x9A) and two a acutes.
        let content = b"BT /F1 12 Tf 72 700 Td (Prepared by Tom\\341\\232 Nov\\341k) Tj ET";
        let name = needle(&format!(
            "Tom{}{} Nov{}k",
            text(&[0xE1]),
            text(&[0x0161]),
            text(&[0xE1])
        ));
        let found = |texts: &[String]| texts.iter().any(|text| contains(text, &name));
        assert!(found(&readings(content, false, true)));
        assert!(!found(&readings(content, false, false)));
        // An e acute drawn with MacRomanEncoding (0x8E).
        let mac = needle(&format!("Ren{}", text(&[0xE9])));
        let texts = readings(b"BT (By Ren\\216) Tj ET", false, true);
        assert!(texts.iter().any(|text| contains(text, &mac)));
        // Words with a non-breaking space between them (0xA0 in WinAnsiEncoding, 0xCA in
        // MacRomanEncoding), which PDFDocEncoding reads as other characters.
        let words = needle("Jane Example");
        for content in [
            b"BT (By Jane\\240Example) Tj ET".as_slice(),
            b"BT (By Jane\\312Example) Tj ET",
        ] {
            let found = |texts: &[String]| texts.iter().any(|text| contains(text, &words));
            assert!(found(&readings(content, false, true)));
            assert!(!found(&readings(content, false, false)));
        }
        // A stream that is text in a single-byte encoding is read in each one too; binary data is not.
        let latin = b"author: Tom\xe1\x9a Nov\xe1k\n";
        assert!(found(&readings(latin, false, true)));
        let mut binary = latin.to_vec();
        binary.extend([1u8, 2, 3, 4, 5].iter().cycle().take(100));
        assert_eq!(
            readings(&binary, false, true).len(),
            readings(&binary, false, false).len()
        );
    }

    #[test]
    fn reads_the_text_content_streams_show() {
        let content = b"BT /F1 12 Tf 72 700 Td [(Ja)20(ne)-333(Ex\\(a\\)mple)] TJ 0 -14 Td (Prepared by) Tj\n\
            <4a616e65> Tj ET\nBI /W 2 /H 1 /CS /G /BPC 8 ID \x00(\xff EI\nBT (\\101\\102C) Tj ET % (comment) Tj\n";
        let shown = shown_text(content);
        assert_eq!(pdfdoc(&shown.text), "Jane Ex(a)mple Prepared byJane ABC");
        assert!(shown.properties.is_empty());
        // A word space before an array's first string or after its last one moves the text as well; an
        // empty string shows nothing.
        let shown =
            shown_text(b"BT (x) Tj [-300 (a) () -10 (b) -300] TJ (c) Tj [() -300 ()] TJ (d) Tj ET");
        assert_eq!(pdfdoc(&shown.text), "x ab c d");
        // An operator uses only the last string or array before it, however many come before it.
        let mut many = b"BT ".to_vec();
        many.extend(b"(ab) ".repeat(1000));
        many.push(b'[');
        many.extend(b"(cd) -10 ".repeat(1000));
        many.extend(b"] (ef) TJ ET");
        assert_eq!(pdfdoc(&shown_text(&many).text), "cd".repeat(1000));
        // Unterminated strings, arrays and dictionaries end with the data, without a panic.
        assert_eq!(shown_text(b"BT (abc"), Shown::default());
        assert_eq!(shown_text(b"[<4a"), Shown::default());
        assert_eq!(shown_text(b"BI /W 1 ID xxxx"), Shown::default());
        assert_eq!(
            shown_text(b"<< /A (x"),
            Shown {
                properties: "x".to_owned(),
                ..Shown::default()
            }
        );
    }

    #[test]
    fn reads_the_strings_of_marked_content_properties() {
        // The second dictionary is not closed: the operator after it ends it.
        let content = b"/Span << /ActualText <FEFF004A0061006E0065> /Alt (Jane \\(J\\)) /MCID 0 \
            /K [(in an array)] >> BDC BT (x) Tj ET EMC\n\
            /P << /E (Example) BDC (shown) Tj";
        let shown = shown_text(content);
        assert_eq!(pdfdoc(&shown.text), "x shown");
        assert_eq!(shown.properties, "Jane Jane (J) in an array Example");
    }

    #[test]
    fn decodes_xml_text_and_entities() {
        let decode = |text: &str| Entities::new(text.chars()).collect::<String>();
        assert_eq!(
            decode("a &amp; b &lt;x&gt; &#74;&#x61;ne &bogus; &"),
            "a & b <x> Jane &bogus; &"
        );
        assert_eq!(decode("&&amp;&#x4A&#74;"), "&&&#x4AJ");
        assert_eq!(decode("&#x0000004A;&#x00000004A;"), "J&#x00000004A;");
        // Each `&` looks 11 characters ahead at most.
        let ampersands = "&".repeat(1 << 14);
        let mut entities = Entities::new(ampersands.chars());
        assert_eq!(entities.by_ref().collect::<String>(), ampersands);
        assert!(
            entities.looked <= 11 * ampersands.len(),
            "{}",
            entities.looked
        );
        let utf16: Vec<u8> = "<x>Jane</x>"
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect();
        assert_eq!(
            read_as_text(&utf16, true, Encoding::PdfDoc),
            ("<x>jane</x>".to_owned(), false)
        );
        let little: Vec<u8> = "<x/>".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(read_as_text(&little, true, Encoding::PdfDoc).0, "<x/>");
        assert_eq!(
            read_as_text(b"caf\xe9 &amp;", false, Encoding::PdfDoc),
            (text(&[0x63, 0x61, 0x66, 0xE9, 0x20, 0x26]), true)
        );
        assert_eq!(
            read_as_text(b"\xef\xbb\xbfJane", false, Encoding::PdfDoc).0,
            "jane"
        );
    }

    #[test]
    fn knows_an_xmp_packet_by_how_it_starts() {
        assert!(looks_like_xmp(
            b"<?xpacket begin=\"\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>"
        ));
        assert!(looks_like_xmp(
            b"\xef\xbb\xbf\n  <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">"
        ));
        assert!(looks_like_xmp(
            b"<?xml version=\"1.0\"?>\n<!-- a note -->\n<x:xapmeta xmlns:x=\"adobe:ns:meta/\">"
        ));
        let utf16: Vec<u8> = "<x:xmpmeta/>"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(looks_like_xmp(&utf16));
        assert!(!looks_like_xmp(b"<?xml version=\"1.0\"?><form/>"));
        assert!(!looks_like_xmp(b"BT (<x:xmpmeta>) Tj ET"));
        assert!(!looks_like_xmp(b""));
        // A packet whose top element is RDF's own, under any prefix, after a declaration or not.
        let namespace = "\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"";
        for start in [
            format!("<rdf:RDF xmlns:rdf={namespace}>"),
            format!("\n<r:RDF xmlns:r={namespace}/>"),
            format!("<?xml version=\"1.0\"?>\n<RDF xmlns={namespace}>"),
        ] {
            assert!(looks_like_xmp(start.as_bytes()), "{start}");
        }
        // Not an element of that name outside RDF's namespace, nor another element in it.
        for start in [
            "<rdf:RDF xmlns:rdf=\"urn:example\">".to_owned(),
            format!("<rdf:RDFa xmlns:rdf={namespace}>"),
            format!("<rdf:Description xmlns:rdf={namespace}>"),
            format!("BT (<rdf:RDF xmlns:rdf={namespace}>) Tj ET"),
        ] {
            assert!(!looks_like_xmp(start.as_bytes()), "{start}");
        }
    }

    #[test]
    fn counts_what_the_search_spends() {
        let mut budget = Budget::default();
        for _ in 0..MAX_FETCH_RUNS {
            budget.run().unwrap();
        }
        assert_eq!(budget.run(), Err(AppError::CheckLimitReached));
        let mut budget = Budget::default();
        budget.output(MAX_JSON_BYTES).unwrap();
        assert_eq!(budget.output(usize::MAX), Err(AppError::CheckLimitReached));
        let mut budget = Budget::default();
        budget.text(1).unwrap();
        assert_eq!(
            budget.text(usize::try_from(MAX_SEARCH_TEXT).unwrap()),
            Err(AppError::CheckLimitReached)
        );
        let mut budget = Budget {
            limits: Limits {
                places: 2,
                ..Limits::default()
            },
            ..Budget::default()
        };
        budget.place().unwrap();
        budget.place().unwrap();
        assert_eq!(budget.place(), Err(AppError::CheckLimitReached));
    }

    /// A budget with the default limits except those `change` sets.
    fn budget(change: impl FnOnce(&mut Limits)) -> Budget {
        let mut limits = Limits::default();
        change(&mut limits);
        Budget {
            limits,
            ..Budget::default()
        }
    }

    #[test]
    fn finds_every_value_in_one_pass_counting_each_place() {
        // 64 values of 937 to 1,000 letters against a run of the same letter: each value occurs at nearly
        // every place in the run, and stands on its own at none.
        let mut removed = Removed::default();
        for length in 937..=1000 {
            removed.add(Source::OtherInfo, &"a".repeat(length));
        }
        assert_eq!(removed.needles.len(), MAX_NEEDLES);
        let finder = Finder::new(&removed.needles).unwrap();
        let run = "a".repeat(1 << 14);
        let places: u64 = (937..=1000u64).map(|length| (1 << 14) - length + 1).sum();
        let mut spent = budget(|_| {});
        assert!(finder.find(&run, &mut spent, |_| true).unwrap().is_empty());
        assert_eq!(spent.places, places);
        // Each place counts, so a long enough run goes over the limit that bounds a search's time.
        let mut spent = budget(|limits| limits.places = places - 1);
        assert_eq!(
            finder.find(&run, &mut spent, |_| true).unwrap_err(),
            AppError::CheckLimitReached
        );
        // The value that stands on its own is found, if it is asked for.
        let text = format!("{run} {}", "a".repeat(1000));
        let found = finder.find(&text, &mut budget(|_| {}), |_| true).unwrap();
        let lengths: Vec<usize> = found.iter().map(|needle| needle.text.len()).collect();
        assert_eq!(lengths, [1000]);
        let shorter = |needle: &Needle| needle.text.len() < 1000;
        assert!(
            finder
                .find(&text, &mut budget(|_| {}), shorter)
                .unwrap()
                .is_empty()
        );
        // Nothing asked for, nothing read.
        let mut spent = budget(|_| {});
        assert!(
            finder
                .find(&text, &mut spent, |_| false)
                .unwrap()
                .is_empty()
        );
        assert_eq!(spent.places, 0);
    }

    #[test]
    fn the_automaton_grows_with_the_values_length() {
        // The most the search takes: 64 values of 1,024 Chinese characters, which a DFA would hold in about
        // a hundred megabytes.
        let mut removed = Removed::default();
        for value in 0..64 {
            let codes: Vec<u32> = std::iter::once(0x4E00 + value)
                .chain((0..1023).map(|index| 0x5000 + index))
                .collect();
            removed.add(Source::OtherInfo, &text(&codes));
        }
        assert_eq!(removed.needles.len(), MAX_NEEDLES);
        let finder = Finder::new(&removed.needles).unwrap();
        assert_eq!(finder.automaton.kind(), AhoCorasickKind::ContiguousNFA);
        let memory = finder.automaton.memory_usage();
        assert!(memory < 16 << 20, "{memory}");
    }

    #[test]
    fn each_reading_of_a_stream_counts_against_the_text_limit() {
        let mut removed = Removed::default();
        removed.add(Source::Field(Field::Author), "Jane Example");
        let finder = Finder::new(&removed.needles).unwrap();
        let content = b"BT (Prepared by Jane Example) Tj ET";
        let mut spent = budget(|_| {});
        let found = stream_sources(content, false, true, &finder, &mut spent).unwrap();
        assert_eq!(found, BTreeSet::from([Source::Field(Field::Author)]));
        // The data as text and the text shown; once found, the value is not searched for again.
        assert!(spent.text > 50, "{}", spent.text);
        assert_eq!(spent.places, 1);
        let used = spent.text;
        let mut spent = budget(|limits| limits.text = used - 1);
        assert_eq!(
            stream_sources(content, false, true, &finder, &mut spent),
            Err(AppError::CheckLimitReached)
        );
    }

    #[test]
    fn the_search_of_strings_stops_at_the_limit() {
        let doc = PdfJson::parse(
            br#"{"version": 2, "encrypt": {"encrypted": false}, "pages": [],
            "qpdf": [{"jsonversion": 2, "pdfversion": "1.7", "maxobjectid": 4}, {
            "obj:1 0 R": {"value": {"/Type": "/Catalog", "/Pages": "2 0 R"}},
            "obj:2 0 R": {"value": {"/Type": "/Pages", "/Kids": [], "/Count": 0}},
            "obj:3 0 R": {"value": {"/Author": "u:Jane Example", "/Producer": "u:Jane Example"}},
            "obj:4 0 R": {"value": {"/Title": "u:Jane Example"}},
            "trailer": {"value": {"/Root": "1 0 R", "/Info": "3 0 R", "/Size": 5}}}]}"#,
        )
        .unwrap();
        let mut removed = Removed::default();
        removed.add(Source::Field(Field::Author), "Jane Example");
        let finder = Finder::new(&removed.needles).unwrap();
        let strip = Policy::Strip { anonymise: false };
        let search = |spent: &mut Budget| {
            let mut hits = Hits::default();
            search_objects(&doc, &finder, &strip, &BTreeSet::new(), spent, &mut hits)
                .map(|()| hits.refuse)
        };
        let mut spent = budget(|_| {});
        assert_eq!(search(&mut spent), Ok(true));
        assert_eq!(spent.places, 3);
        assert_eq!(
            search(&mut budget(|limits| limits.places = 2)),
            Err(AppError::CheckLimitReached)
        );
    }

    /// A stand-in for qpdf in the search's runs: it answers a run asked for at most `most` streams, giving
    /// each the data `Jane` (object 3 with a filter, as qpdf gives data it could not decode), and fails as a
    /// run whose output is over the cap does when asked for more. `asked` gets the number of each run.
    fn stand_in(
        most: usize,
        asked: &mut Vec<usize>,
    ) -> impl FnMut(&[&str]) -> Result<Ran, AppError> + '_ {
        move |args: &[&str]| {
            let name = args[0].strip_prefix('@').unwrap();
            let listed = std::fs::read_to_string(std::env::temp_dir().join(name)).unwrap();
            let objects: Vec<&str> = listed
                .lines()
                .filter_map(|line| line.strip_prefix("--json-object="))
                .collect();
            asked.push(objects.len());
            if objects.len() > most {
                return Err(AppError::ArchiveLimitExceeded);
            }
            let entries: Vec<String> = objects
                .iter()
                .map(|object| {
                    let (number, generation) = object.split_once(',').unwrap();
                    let dict = if number == "3" {
                        r#"{"/Filter": "/LZWDecode"}"#
                    } else {
                        "{}"
                    };
                    format!(
                        r#""obj:{number} {generation} R": {{"stream": {{"dict": {dict}, "data": "SmFuZQ=="}}}}"#
                    )
                })
                .collect();
            Ok(Ran {
                code: 0,
                stdout: format!(r#"{{"qpdf": [{{}}, {{{}}}]}}"#, entries.join(", ")).into_bytes(),
                stderr: String::new(),
                stderr_truncated: false,
            })
        }
    }

    #[test]
    fn fetching_streams_counts_its_runs_and_their_output() {
        let dir = std::env::temp_dir();
        let (copy, _) = PrivateTempFile::create(&dir, "pdf-test").unwrap();
        let references: Vec<String> = (1..=8).map(|number| format!("{number} 0 R")).collect();
        let fetch = |most: usize, mut spent: Budget| {
            let mut asked = Vec::new();
            let mut seen = Vec::new();
            let result = fetch_streams(
                &mut stand_in(most, &mut asked),
                &dir,
                &copy,
                references.iter().map(String::as_str).collect(),
                &mut spent,
                &mut |reference: &str, data: &[u8], _: &mut Budget| {
                    seen.push(format!("{reference} {}", String::from_utf8_lossy(data)));
                    Ok(())
                },
            );
            (result, asked, spent, seen)
        };
        let (result, asked, spent, seen) = fetch(8, budget(|_| {}));
        result.unwrap();
        assert_eq!(asked, [8]);
        assert_eq!(spent.runs, 1);
        assert_eq!(seen.len(), 7);
        assert_eq!(seen[0], "1 0 R Jane");
        let one_run = spent.output;
        assert!(one_run > 0);
        // A run over the cap is split in two, down to single streams, and counts as a run's whole output.
        let cap = u64::try_from(MAX_JSON_BYTES).unwrap();
        let (result, asked, spent, seen) = fetch(1, budget(|_| {}));
        result.unwrap();
        assert_eq!(asked, [8, 4, 2, 1, 1, 2, 1, 1, 4, 2, 1, 1, 2, 1, 1]);
        assert_eq!(spent.runs, 15);
        assert_eq!(seen.len(), 7);
        assert!(spent.output > 7 * cap, "{}", spent.output);
        // Each limit refuses the copy.
        let refused = Err(AppError::CheckLimitReached);
        assert_eq!(fetch(1, budget(|limits| limits.runs = 14)).0, refused);
        assert_eq!(
            fetch(1, budget(|limits| limits.output = 3 * cap - 1)).0,
            refused
        );
        assert_eq!(
            fetch(8, budget(|limits| limits.output = one_run - 1)).0,
            refused
        );
        // A single stream over the cap cannot be searched.
        let (result, asked, _, seen) = fetch(0, budget(|_| {}));
        assert_eq!(result, refused);
        assert_eq!(asked, [8, 4, 2, 1]);
        assert!(seen.is_empty());
    }

    #[test]
    fn finds_xmp_packets_by_the_entries_that_point_to_them() {
        let doc = PdfJson::parse(
            br#"{"version": 2, "encrypt": {"encrypted": false}, "pages": [{"object": "3 0 R"}],
            "qpdf": [{"jsonversion": 2, "pdfversion": "1.7", "maxobjectid": 6}, {
            "obj:1 0 R": {"value": {"/Type": "/Catalog", "/Pages": "2 0 R", "/Metadata": "4 0 R"}},
            "obj:2 0 R": {"value": {"/Type": "/Pages", "/Kids": ["3 0 R"], "/Count": 1}},
            "obj:3 0 R": {"value": {"/Type": "/Page", "/Parent": "2 0 R", "/Contents": "5 0 R",
                "/Metadata": "6 0 R"}},
            "obj:4 0 R": {"stream": {"dict": {"/Length": 10}}},
            "obj:5 0 R": {"stream": {"dict": {"/Length": 20}}},
            "obj:6 0 R": {"stream": {"dict": {"/Type": "/Metadata", "/Subtype": "/XML", "/Length": 30}}},
            "trailer": {"value": {"/Root": "1 0 R", "/Size": 7}}}]}"#,
        )
        .unwrap();
        let streams = searchable_streams(&doc, None).unwrap();
        let xmp: Vec<(&str, bool)> = streams
            .iter()
            .map(|stream| (stream.reference.as_str(), stream.xmp))
            .collect();
        assert_eq!(xmp, [("4 0 R", true), ("5 0 R", false), ("6 0 R", true)]);
        let streams = searchable_streams(&doc, Some("4 0 R")).unwrap();
        assert_eq!(streams.len(), 2);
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
            ("/Subject".to_owned(), leaf(r#""u:Ann Lee""#)),
            ("/Company".to_owned(), leaf(r#""u:Fictional Unit""#)),
            ("/Keywords".to_owned(), leaf(r#""u:kept keywords""#)),
        ]);
        let packet = OldPacket {
            fields: BTreeMap::from([(Field::Author, vec!["J. Example".to_owned()])]),
            ..OldPacket::default()
        };
        // The new title holds the old one as a word; the new subject holds the old one only inside
        // longer words, so the old subject is gone and is searched for.
        let edited = BTreeMap::from([
            (Field::Title, Edited::Set("Report 2024")),
            (Field::Author, Edited::Cleared),
            (Field::Subject, Edited::Set("Joann Leeds")),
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
                (Source::Field(Field::Subject), "ann lee"),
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
