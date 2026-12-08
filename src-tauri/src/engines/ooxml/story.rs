//! Streaming `quick-xml` `NsReader` scanners and byte-splicing transforms for story and settings
//! parts (ADR-011, T2 #2, O5, O8, O9, O10, O11).
//!
//! Matches elements and attributes strictly by `(namespace URI, local name)` across both
//! Transitional and Strict OOXML namespaces. Transforms never re-serialise the document: they read
//! events only to find byte ranges and then copy the original bytes, replacing or dropping just
//! those ranges ([`Splicer`]). Untouched bytes are therefore identical, a part with nothing to change
//! reports [`TransformOutcome::Unchanged`], and memory stays about one copy of the part however many
//! elements it holds (no per-event buffering).

use std::collections::HashSet;

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{QName, ResolveResult};
use quick_xml::{NsReader, XmlVersion};

use super::xml_guard::validate_and_decode_xml;
use crate::error::AppError;

// ---------- Namespace URIs ----------

pub const NS_W_TRANSITIONAL: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
pub const NS_W_STRICT: &str = "http://purl.oclc.org/ooxml/wordprocessingml/main";
pub const NS_W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
pub const NS_W15: &str = "http://schemas.microsoft.com/office/word/2012/wordml";
pub const NS_W16DU: &str = "http://schemas.microsoft.com/office/word/2023/wordml/word16du";

pub const NS_S_TRANSITIONAL: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
pub const NS_S_STRICT: &str = "http://purl.oclc.org/ooxml/spreadsheetml/main";
pub const NS_X15AC: &str = "http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac";
/// Excel's first revision namespace (`xr`), which holds `xr:revisionPtr` and `xr:uid`.
pub const NS_XR: &str = "http://schemas.microsoft.com/office/spreadsheetml/2014/revision";
/// Excel's revision namespaces are this, a year, `/revision` and a number: `2014/revision` (`xr`),
/// `2015/revision2` (`xr2`), `2016/revision3` (`xr3`) ... `2017/revision16` (`xr16`).
const EXCEL_NS_BASE: &str = "http://schemas.microsoft.com/office/spreadsheetml/";
pub const NS_MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";

pub const NS_A_TRANSITIONAL: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
pub const NS_A_STRICT: &str = "http://purl.oclc.org/ooxml/drawingml/main";

pub const NS_R_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
pub const NS_R_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships";

pub const NS_P_TRANSITIONAL: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
pub const NS_P_STRICT: &str = "http://purl.oclc.org/ooxml/presentationml/main";
/// PowerPoint modern comments (`p188:commentRel` in a slide's extension list).
pub const NS_P188: &str = "http://schemas.microsoft.com/office/powerpoint/2018/8/main";

pub const NS_VML: &str = "urn:schemas-microsoft-com:vml";
pub const NS_VML_EXCEL: &str = "urn:schemas-microsoft-com:office:excel";

/// WordprocessingML revision elements counted as tracked changes (O10). Move ranges
/// (`moveFromRangeStart` / `moveToRangeStart`) are not counted separately so one move is not
/// reported several times, but their `w:author` / `w:date` are detected and anonymised like every
/// other Word element that carries them (see [`WordPartSignals::revision_identity_count`]).
const WORD_REVISION_ELEMENTS: &[&str] = &[
    "ins",
    "del",
    "moveFrom",
    "moveTo",
    "rPrChange",
    "pPrChange",
    "sectPrChange",
    "tblPrChange",
    "trPrChange",
    "tcPrChange",
    "tblGridChange",
    "numberingChange",
    "customXmlInsRangeStart",
    "customXmlDelRangeStart",
    "customXmlMoveFromRangeStart",
    "customXmlMoveToRangeStart",
    "cellIns",
    "cellDel",
    "cellMerge",
];

/// Word elements whose only job is to record editing-session ids (`w:rsid` in style definitions,
/// the `w:rsids` table and its `w:rsidRoot` in settings).
const WORD_RSID_ELEMENTS: &[&str] = &["rsid", "rsids", "rsidRoot"];

/// Comment anchors left in story parts when comments are removed (O8).
const WORD_COMMENT_ANCHORS: &[&str] = &["commentRangeStart", "commentRangeEnd", "commentReference"];

/// Value written in place of every tracked-change author when the owner chooses to anonymise.
pub const ANONYMISED_AUTHOR: &str = "Author";

/// Cached Word field instructions that commonly embed author/path metadata in document body text (O5).
const SENSITIVE_FIELD_KEYWORDS: &[&str] =
    &["AUTHOR", "FILENAME", "USERNAME", "USERINITIALS", "SAVEDBY"];

/// Result of a streaming part pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransformOutcome {
    /// Zero mutations were needed; caller should copy the original ZIP entry raw.
    Unchanged,
    /// Part was rewritten to these UTF-8 XML bytes.
    Modified(Vec<u8>),
}

// =================================================================================================
// Byte splicing
// =================================================================================================

/// Builds a rewritten part from the original bytes plus non-overlapping edits supplied in document
/// order. Bytes between edits are copied lazily, so a [`Checkpoint`] can be rolled back cheaply
/// (used to drop a whole run or wrapper once its end shows it holds nothing worth keeping).
struct Splicer<'a> {
    src: &'a [u8],
    out: Vec<u8>,
    copied: usize,
    edits: usize,
}

#[derive(Clone, Copy, Debug)]
struct Checkpoint {
    out_len: usize,
    copied: usize,
    edits: usize,
}

impl<'a> Splicer<'a> {
    fn new(src: &'a [u8]) -> Self {
        Self {
            src,
            out: Vec::new(),
            copied: 0,
            edits: 0,
        }
    }

    fn replace(&mut self, start: usize, end: usize, with: &[u8]) -> Result<(), AppError> {
        let gap = self.src.get(self.copied..start).ok_or(AppError::Internal)?;
        if end < start || end > self.src.len() {
            return Err(AppError::Internal);
        }
        if self.out.capacity() == 0 {
            self.out.reserve(self.src.len());
        }
        self.out.extend_from_slice(gap);
        self.out.extend_from_slice(with);
        self.copied = end;
        self.edits += 1;
        Ok(())
    }

    fn remove(&mut self, start: usize, end: usize) -> Result<(), AppError> {
        self.replace(start, end, &[])
    }

    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            out_len: self.out.len(),
            copied: self.copied,
            edits: self.edits,
        }
    }

    fn rollback(&mut self, cp: Checkpoint) {
        self.out.truncate(cp.out_len);
        self.copied = cp.copied;
        self.edits = cp.edits;
    }

    fn finish(mut self) -> Result<TransformOutcome, AppError> {
        if self.edits == 0 {
            return Ok(TransformOutcome::Unchanged);
        }
        let tail = self.src.get(self.copied..).ok_or(AppError::Internal)?;
        self.out.extend_from_slice(tail);
        Ok(TransformOutcome::Modified(self.out))
    }
}

fn reader_pos(reader: &NsReader<&[u8]>) -> Result<usize, AppError> {
    usize::try_from(reader.buffer_position()).map_err(|_| AppError::Internal)
}

/// Namespace of a start, empty or end tag, resolved after the read (the same bindings
/// `read_resolved_event_into` would use) so the reader stays free for position queries.
fn resolve_event_ns<'r>(reader: &'r NsReader<&[u8]>, event: &Event<'_>) -> ResolveResult<'r> {
    match event {
        Event::Start(e) | Event::Empty(e) => reader.resolver().resolve_element(e.name()).0,
        Event::End(e) => reader.resolver().resolve_element(e.name()).0,
        _ => ResolveResult::Unbound,
    }
}

/// Tracks an element being dropped together with everything inside it.
#[derive(Default)]
struct SkipState {
    start: usize,
    depth: usize,
}

impl SkipState {
    fn active(&self) -> bool {
        self.depth > 0
    }

    /// Starts dropping an element. Empty elements are removed at once.
    fn begin(
        &mut self,
        sp: &mut Splicer<'_>,
        start: usize,
        end: usize,
        is_empty: bool,
    ) -> Result<(), AppError> {
        if is_empty {
            sp.remove(start, end)
        } else {
            self.start = start;
            self.depth = 1;
            Ok(())
        }
    }

    /// Feeds an event while skipping; removes the whole element once its end tag is reached.
    fn feed(
        &mut self,
        sp: &mut Splicer<'_>,
        event: &Event<'_>,
        end: usize,
    ) -> Result<(), AppError> {
        match event {
            Event::Start(_) => self.depth += 1,
            Event::End(_) => {
                self.depth -= 1;
                if self.depth == 0 {
                    sp.remove(self.start, end)?;
                }
            }
            Event::Eof => return Err(AppError::MalformedPackage),
            _ => {}
        }
        Ok(())
    }
}

/// Serialises a start tag from `e`, dropping or replacing attributes. Values are copied as written
/// (they are already escaped); a literal `"` from a single-quoted value is escaped so the rebuilt
/// double-quoted attribute stays well-formed.
fn rebuild_start_tag<F>(
    e: &BytesStart<'_>,
    is_empty: bool,
    mut decide: F,
) -> Result<Vec<u8>, AppError>
where
    F: FnMut(QName<'_>) -> AttrAction,
{
    let mut tag = String::with_capacity(e.len() + 3);
    tag.push('<');
    tag.push_str(e.name().as_ref());
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        let value: &str = match decide(attr.key) {
            AttrAction::Drop => continue,
            AttrAction::Keep => &attr.value,
            AttrAction::Replace(v) => v,
        };
        tag.push(' ');
        tag.push_str(attr.key.as_ref());
        tag.push_str("=\"");
        tag.push_str(&value.replace('"', "&quot;"));
        tag.push('"');
    }
    tag.push_str(if is_empty { "/>" } else { ">" });
    Ok(tag.into_bytes())
}

enum AttrAction {
    Keep,
    Drop,
    Replace(&'static str),
}

// =================================================================================================
// Word parts (document, headers, footers, notes, comments, styles, settings, glossary, ...)
// =================================================================================================

/// What to remove or anonymise in a WordprocessingML part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WordPartOptions {
    /// Drop `w:commentRangeStart`, `w:commentRangeEnd` and `w:commentReference` anywhere (including
    /// inside text boxes), and drop any run left holding only run properties and the reference.
    pub strip_comment_anchors: bool,
    /// Drop every `w:rsid*` attribute and the `w:rsid` / `w:rsids` / `w:rsidRoot` elements.
    pub strip_rsids: bool,
    /// Drop `w14:docId` / `w15:docId`.
    pub strip_doc_ids: bool,
    /// On every Word element except `w:comment`: set `w:author` to [`ANONYMISED_AUTHOR`] and drop
    /// `w:date` and `w16du:dateUtc` (covers insertions, deletions, moves and their ranges, property
    /// changes and table-cell changes).
    pub anonymise_revisions: bool,
}

impl WordPartOptions {
    /// True when at least one clean-up is requested.
    pub fn any(self) -> bool {
        self.strip_comment_anchors
            || self.strip_rsids
            || self.strip_doc_ids
            || self.anonymise_revisions
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordPartSignals {
    /// `w:rsid*` attributes.
    pub rsid_attr_count: usize,
    /// `w:rsid`, `w:rsids` and `w:rsidRoot` elements.
    pub rsid_element_count: usize,
    pub doc_id_count: usize,
    pub comment_anchor_count: usize,
    /// Revision elements (see [`WORD_REVISION_ELEMENTS`]).
    pub tracked_change_count: usize,
    /// Word elements other than `w:comment` that still carry a real author name (anything but
    /// [`ANONYMISED_AUTHOR`]), a `w:date` or a `w16du:dateUtc`.
    pub revision_identity_count: usize,
    pub deleted_text_count: usize,
    pub sensitive_fields: Vec<String>,
}

impl WordPartSignals {
    pub fn has_rsids(&self) -> bool {
        self.rsid_attr_count > 0 || self.rsid_element_count > 0
    }

    /// Tracked changes as shown to the owner: revision elements, or (when only move ranges or other
    /// author-carrying elements remain) the number of those.
    pub fn tracked_changes(&self) -> usize {
        if self.tracked_change_count > 0 {
            self.tracked_change_count
        } else {
            self.revision_identity_count
        }
    }
}

/// Scans a Word part for rsids, document ids, comment anchors, tracked changes, author identities on
/// revisions, deleted text, and cached fields.
pub fn scan_word_part(raw: &[u8]) -> Result<WordPartSignals, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut sig = WordPartSignals::default();
    let mut in_instr_text = false;
    let mut instr_buf = String::new();
    let mut seen_fields: HashSet<String> = HashSet::new();

    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(event, Event::Empty(_));
                if is_doc_id_elem(&ns, e.local_name().as_ref()) {
                    sig.doc_id_count += 1;
                }
                if is_word_ns(&ns) {
                    let local = e.local_name();
                    let local_str = local.as_ref();
                    if WORD_COMMENT_ANCHORS.contains(&local_str) {
                        sig.comment_anchor_count += 1;
                    }
                    if WORD_REVISION_ELEMENTS.contains(&local_str) {
                        sig.tracked_change_count += 1;
                    }
                    if WORD_RSID_ELEMENTS.contains(&local_str) {
                        sig.rsid_element_count += 1;
                    }
                    if local_str == "delText" {
                        sig.deleted_text_count += 1;
                    }
                    if local_str == "instrText" && !is_empty {
                        in_instr_text = true;
                        instr_buf.clear();
                    }
                    if local_str == "fldSimple" {
                        for attr in e.attributes().flatten() {
                            if attr_is_word_local(&reader, attr.key, "instr")
                                && let Ok(v) = attr.normalized_value(XmlVersion::Explicit1_0)
                            {
                                record_sensitive_field(
                                    &v,
                                    &mut seen_fields,
                                    &mut sig.sensitive_fields,
                                );
                            }
                        }
                    }
                    let mut carries_identity = false;
                    for attr in e.attributes() {
                        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
                        if attr_is_word_rsid(&reader, attr.key) {
                            sig.rsid_attr_count += 1;
                        }
                        if local_str != "comment"
                            && (attr_is_word_local(&reader, attr.key, "date")
                                || attr_is_w16du_date_utc(&reader, attr.key)
                                || (attr_is_word_local(&reader, attr.key, "author")
                                    && attr.value != ANONYMISED_AUTHOR))
                        {
                            carries_identity = true;
                        }
                    }
                    if carries_identity {
                        sig.revision_identity_count += 1;
                    }
                }
            }
            Event::Text(ref t) if in_instr_text => {
                instr_buf.push_str(t.as_ref());
            }
            Event::End(ref e)
                if in_instr_text && is_word_ns(&ns) && e.local_name().as_ref() == "instrText" =>
            {
                record_sensitive_field(&instr_buf, &mut seen_fields, &mut sig.sensitive_fields);
                in_instr_text = false;
                instr_buf.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(sig)
}

fn record_sensitive_field(instr: &str, seen: &mut HashSet<String>, out: &mut Vec<String>) {
    let first_word = instr
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if SENSITIVE_FIELD_KEYWORDS.contains(&first_word.as_str()) && seen.insert(first_word.clone()) {
        out.push(first_word);
    }
}

/// An open `<w:r>` whose fate is decided at its end tag.
struct RunFrame {
    start: usize,
    checkpoint: Checkpoint,
    /// Element depth of the run itself (its direct children are read at this depth).
    level: usize,
    had_comment_ref: bool,
    has_other_content: bool,
}

/// Applies [`WordPartOptions`] to one Word part, touching only the affected byte ranges.
pub fn transform_word_part(
    raw: &[u8],
    opts: WordPartOptions,
) -> Result<TransformOutcome, AppError> {
    if !opts.any() {
        return Ok(TransformOutcome::Unchanged);
    }
    let xml = validate_and_decode_xml(raw)?;
    let src = xml.as_ref();
    let mut reader = NsReader::from_reader(src);
    let mut buf = Vec::new();
    let mut sp = Splicer::new(src);
    let mut skip = SkipState::default();
    let mut depth: usize = 0;
    let mut runs: Vec<RunFrame> = Vec::new();

    loop {
        buf.clear();
        let start = reader_pos(&reader)?;
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        let end = reader_pos(&reader)?;
        let ns = resolve_event_ns(&reader, &event);

        if skip.active() {
            skip.feed(&mut sp, &event, end)?;
            continue;
        }

        match event {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(event, Event::Empty(_));
                let is_w = is_word_ns(&ns);
                let local_name = e.local_name();
                let local = local_name.as_ref();

                // Direct children of the innermost open run decide whether it only held a reference.
                if let Some(run) = runs.last_mut()
                    && depth == run.level
                {
                    if is_w && local == "commentReference" {
                        run.had_comment_ref = true;
                    } else if !(is_w && local == "rPr") {
                        run.has_other_content = true;
                    }
                }

                let drop_element =
                    (opts.strip_comment_anchors && is_w && WORD_COMMENT_ANCHORS.contains(&local))
                        || (opts.strip_rsids && is_w && WORD_RSID_ELEMENTS.contains(&local))
                        || (opts.strip_doc_ids && is_doc_id_elem(&ns, local));
                if drop_element {
                    skip.begin(&mut sp, start, end, is_empty)?;
                    continue;
                }

                if opts.strip_comment_anchors && is_w && local == "r" && !is_empty {
                    runs.push(RunFrame {
                        start,
                        checkpoint: sp.checkpoint(),
                        level: depth + 1,
                        had_comment_ref: false,
                        has_other_content: false,
                    });
                }

                if let Some(tag) = rewrite_word_attributes(&reader, e, is_w, local, is_empty, opts)?
                {
                    sp.replace(start, end, &tag)?;
                }
                if !is_empty {
                    depth += 1;
                }
            }
            Event::End(_) => {
                if runs.last().is_some_and(|run| run.level == depth)
                    && let Some(run) = runs.pop()
                    && run.had_comment_ref
                    && !run.has_other_content
                {
                    // A run that only carried the comment reference: drop it entirely, including
                    // any edits already made inside it.
                    sp.rollback(run.checkpoint);
                    sp.remove(run.start, end)?;
                }
                depth = depth.saturating_sub(1);
            }
            Event::Text(ref t) => {
                if let Some(run) = runs.last_mut()
                    && depth == run.level
                    && !t.as_ref().trim().is_empty()
                {
                    run.has_other_content = true;
                }
            }
            _ => {
                if let Some(run) = runs.last_mut()
                    && depth == run.level
                {
                    run.has_other_content = true;
                }
            }
        }
    }
    sp.finish()
}

/// Returns a rebuilt start tag when rsid attributes must go or revision identities must be
/// anonymised on this element; `None` when the tag is already clean.
fn rewrite_word_attributes(
    reader: &NsReader<&[u8]>,
    e: &BytesStart<'_>,
    is_w: bool,
    local: &str,
    is_empty: bool,
    opts: WordPartOptions,
) -> Result<Option<Vec<u8>>, AppError> {
    let anonymise_here = opts.anonymise_revisions && is_w && local != "comment";
    if !opts.strip_rsids && !anonymise_here {
        return Ok(None);
    }
    let is_date = |key: QName<'_>| {
        attr_is_word_local(reader, key, "date") || attr_is_w16du_date_utc(reader, key)
    };
    let mut needs_rewrite = false;
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        if (opts.strip_rsids && attr_is_word_rsid(reader, attr.key))
            || (anonymise_here
                && (is_date(attr.key)
                    || (attr_is_word_local(reader, attr.key, "author")
                        && attr.value != ANONYMISED_AUTHOR)))
        {
            needs_rewrite = true;
            break;
        }
    }
    if !needs_rewrite {
        return Ok(None);
    }
    let tag = rebuild_start_tag(e, is_empty, |key| {
        if (opts.strip_rsids && attr_is_word_rsid(reader, key)) || (anonymise_here && is_date(key))
        {
            AttrAction::Drop
        } else if anonymise_here && attr_is_word_local(reader, key, "author") {
            AttrAction::Replace(ANONYMISED_AUTHOR)
        } else {
            AttrAction::Keep
        }
    })?;
    Ok(Some(tag))
}

/// Streams a Word XML part through `NsReader -> Writer` with zero edits (kept for byte-identity tests).
#[cfg(test)]
pub fn stream_noop_round_trip(raw: &[u8]) -> Result<Vec<u8>, AppError> {
    let mut reader = NsReader::from_reader(raw);
    let mut writer = quick_xml::Writer::new(std::io::Cursor::new(Vec::with_capacity(raw.len())));
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let (_, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        if matches!(event, Event::Eof) {
            break;
        }
        writer.write_event(event).map_err(|_| AppError::Internal)?;
    }
    Ok(writer.into_inner().into_inner())
}

// =================================================================================================
// Excel workbook.xml (x15ac:absPath & hidden sheets), revision identifiers in every SpreadsheetML
// part (xr:revisionPtr, xr*:uid), sheet*.xml (<legacyDrawing>), vmlDrawing*.vml
// =================================================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExcelWorkbookSignals {
    pub abs_path: Option<String>,
    pub hidden_sheets: Vec<String>,
}

pub fn scan_excel_workbook(raw: &[u8]) -> Result<ExcelWorkbookSignals, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut sig = ExcelWorkbookSignals::default();

    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                if matches_ns(&ns, NS_X15AC) && e.local_name().as_ref() == "absPath" {
                    // Recorded even without a readable url, so verification can still see the element.
                    let mut url = String::new();
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "url"
                            && let Ok(v) = attr.normalized_value(XmlVersion::Explicit1_0)
                        {
                            url = v.into_owned();
                        }
                    }
                    sig.abs_path = Some(url);
                }
                if is_spreadsheet_ns(&ns) && e.local_name().as_ref() == "sheet" {
                    let mut name = None;
                    let mut state = None;
                    for attr in e.attributes().flatten() {
                        match attr.key.as_ref() {
                            "name" => {
                                name = attr
                                    .normalized_value(XmlVersion::Explicit1_0)
                                    .ok()
                                    .map(|v| v.into_owned());
                            }
                            "state" => {
                                state = attr
                                    .normalized_value(XmlVersion::Explicit1_0)
                                    .ok()
                                    .map(|v| v.into_owned());
                            }
                            _ => {}
                        }
                    }
                    if let Some(st) = state
                        && (st.eq_ignore_ascii_case("hidden")
                            || st.eq_ignore_ascii_case("veryHidden"))
                    {
                        sig.hidden_sheets
                            .push(name.unwrap_or_else(|| "(unnamed)".to_owned()));
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(sig)
}

/// What to remove from a SpreadsheetML part (the workbook, a sheet, a table, notes...).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExcelPartOptions {
    /// Drop `x15ac:absPath`, the folder the workbook was last saved in (`xl/workbook.xml`).
    pub strip_abs_path: bool,
    /// Drop Excel's revision identifiers, which a copy keeps from its original: `xr:revisionPtr`
    /// (with its `documentId`) and every `uid` attribute in a revision namespace (`xr:uid` on
    /// sheets, tables and notes, `xr2:uid` on windows, `xr3:uid` on table columns...).
    pub strip_revision_ids: bool,
}

impl ExcelPartOptions {
    /// True when at least one clean-up is requested.
    pub fn any(self) -> bool {
        self.strip_abs_path || self.strip_revision_ids
    }
}

/// An open `<mc:AlternateContent>` whose fate is decided at its end tag.
struct McFrame {
    start: usize,
    checkpoint: Checkpoint,
    level: usize,
    had_removed: bool,
    has_other_elements: bool,
}

/// Applies [`ExcelPartOptions`] to one SpreadsheetML part, touching only the affected byte ranges.
/// A removed element wrapped in an `<mc:AlternateContent>` that holds nothing else (such as
/// `<mc:Choice Requires="x15ac"><x15ac:absPath .../></mc:Choice>`) takes the wrapper with it.
pub fn transform_excel_part(
    raw: &[u8],
    opts: ExcelPartOptions,
) -> Result<TransformOutcome, AppError> {
    if !opts.any() {
        return Ok(TransformOutcome::Unchanged);
    }
    let xml = validate_and_decode_xml(raw)?;
    let src = xml.as_ref();
    let mut reader = NsReader::from_reader(src);
    let mut buf = Vec::new();
    let mut sp = Splicer::new(src);
    let mut skip = SkipState::default();
    let mut depth: usize = 0;
    let mut wrappers: Vec<McFrame> = Vec::new();

    loop {
        buf.clear();
        let start = reader_pos(&reader)?;
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        let end = reader_pos(&reader)?;
        let ns = resolve_event_ns(&reader, &event);
        if skip.active() {
            skip.feed(&mut sp, &event, end)?;
            continue;
        }
        match event {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(event, Event::Empty(_));
                let local_name = e.local_name();
                let local = local_name.as_ref();
                let drop_element =
                    (opts.strip_abs_path && matches_ns(&ns, NS_X15AC) && local == "absPath")
                        || (opts.strip_revision_ids && is_excel_revision_ptr(&ns, local));
                if let Some(frame) = wrappers.last_mut() {
                    if drop_element {
                        frame.had_removed = true;
                    } else if !(matches_ns(&ns, NS_MC) && matches!(local, "Choice" | "Fallback")) {
                        frame.has_other_elements = true;
                    }
                }
                if drop_element {
                    skip.begin(&mut sp, start, end, is_empty)?;
                    continue;
                }
                // The checkpoint comes before any edit of the wrapper's own start tag, so dropping
                // the wrapper later also undoes that edit.
                let wrapper = (!is_empty && matches_ns(&ns, NS_MC) && local == "AlternateContent")
                    .then(|| McFrame {
                        start,
                        checkpoint: sp.checkpoint(),
                        level: depth + 1,
                        had_removed: false,
                        has_other_elements: false,
                    });
                if opts.strip_revision_ids
                    && let Some(tag) = rewrite_excel_revision_ids(&reader, e, is_empty)?
                {
                    sp.replace(start, end, &tag)?;
                }
                if !is_empty {
                    wrappers.extend(wrapper);
                    depth += 1;
                }
            }
            Event::End(_) => {
                if wrappers.last().is_some_and(|f| f.level == depth)
                    && let Some(frame) = wrappers.pop()
                    && frame.had_removed
                    && !frame.has_other_elements
                {
                    sp.rollback(frame.checkpoint);
                    sp.remove(frame.start, end)?;
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    sp.finish()
}

/// Returns the start tag without its Excel revision identifiers, or `None` when it holds none.
fn rewrite_excel_revision_ids(
    reader: &NsReader<&[u8]>,
    e: &BytesStart<'_>,
    is_empty: bool,
) -> Result<Option<Vec<u8>>, AppError> {
    let mut found = false;
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        if attr_is_excel_revision_id(reader, attr.key) {
            found = true;
            break;
        }
    }
    if !found {
        return Ok(None);
    }
    let tag = rebuild_start_tag(e, is_empty, |key| {
        if attr_is_excel_revision_id(reader, key) {
            AttrAction::Drop
        } else {
            AttrAction::Keep
        }
    })?;
    Ok(Some(tag))
}

/// Counts Excel's revision identifiers in a SpreadsheetML part: `xr:revisionPtr` elements and
/// `uid` attributes in Excel's revision namespaces (used by inspection and verification).
pub fn excel_revision_id_count(raw: &[u8]) -> Result<usize, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut count = 0usize;
    loop {
        buf.clear();
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                let ns = resolve_event_ns(&reader, &event);
                if is_excel_revision_ptr(&ns, e.local_name().as_ref()) {
                    count += 1;
                }
                for attr in e.attributes() {
                    let attr = attr.map_err(|_| AppError::MalformedPackage)?;
                    if attr_is_excel_revision_id(&reader, attr.key) {
                        count += 1;
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(count)
}

/// Removes `<legacyDrawing r:id="..."/>` elements whose `r:id` is in `remove_rids` from an Excel worksheet
/// (mandatory 4th piece of Excel note cleanup — Excel fails to open if `<legacyDrawing>` dangles, O8/O9).
pub fn transform_excel_sheet_remove_legacy_drawing(
    raw: &[u8],
    remove_rids: &HashSet<String>,
) -> Result<TransformOutcome, AppError> {
    if remove_rids.is_empty() {
        return Ok(TransformOutcome::Unchanged);
    }
    let xml = validate_and_decode_xml(raw)?;
    let src = xml.as_ref();
    let mut reader = NsReader::from_reader(src);
    let mut buf = Vec::new();
    let mut sp = Splicer::new(src);
    let mut skip = SkipState::default();

    loop {
        buf.clear();
        let start = reader_pos(&reader)?;
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        let end = reader_pos(&reader)?;
        let ns = resolve_event_ns(&reader, &event);
        if skip.active() {
            skip.feed(&mut sp, &event, end)?;
            continue;
        }
        match event {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e)
                if is_spreadsheet_ns(&ns) && e.local_name().as_ref() == "legacyDrawing" =>
            {
                let rid = extract_rel_id(&reader, e)?;
                if rid.is_some_and(|id| remove_rids.contains(&id)) {
                    skip.begin(&mut sp, start, end, matches!(event, Event::Empty(_)))?;
                }
            }
            _ => {}
        }
    }
    sp.finish()
}

/// Lists the `r:id` values of `<legacyDrawing>` elements in a worksheet (used by verification).
pub fn excel_sheet_legacy_drawing_ids(raw: &[u8]) -> Result<Vec<String>, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut ids = Vec::new();
    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e)
                if is_spreadsheet_ns(&ns) && e.local_name().as_ref() == "legacyDrawing" =>
            {
                if let Some(id) = extract_rel_id(&reader, e)? {
                    ids.push(id);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(ids)
}

/// An open `<p:extLst>`, or an element directly inside one, while a slide is being read.
enum ExtFrame {
    List {
        start: usize,
        checkpoint: Checkpoint,
        level: usize,
        kept: usize,
        dropped: usize,
    },
    /// A `<p:ext>`, or anything else in the list such as an `<mc:AlternateContent>` wrapping one.
    Child {
        start: usize,
        checkpoint: Checkpoint,
        level: usize,
        drop: bool,
    },
}

impl ExtFrame {
    fn level(&self) -> usize {
        match self {
            Self::List { level, .. } | Self::Child { level, .. } => *level,
        }
    }
}

/// Removes from a PowerPoint slide every `<p:extLst>` entry that holds a `<p188:commentRel r:id>`
/// whose relationship id is in `remove_rids` (the modern comments part was removed): the `<p:ext>`,
/// or the `<mc:AlternateContent>` wrapping it. The `<p:extLst>` goes too when nothing else is left
/// in it; every other entry (any element) is kept. PowerPoint reports a file as damaged when a
/// `commentRel` points at a relationship that no longer exists, and an empty `<p:ext>` is not allowed.
pub fn transform_ppt_slide_remove_comment_rels(
    raw: &[u8],
    remove_rids: &HashSet<String>,
) -> Result<TransformOutcome, AppError> {
    if remove_rids.is_empty() {
        return Ok(TransformOutcome::Unchanged);
    }
    let xml = validate_and_decode_xml(raw)?;
    let src = xml.as_ref();
    let mut reader = NsReader::from_reader(src);
    let mut buf = Vec::new();
    let mut sp = Splicer::new(src);
    let mut depth: usize = 0;
    let mut frames: Vec<ExtFrame> = Vec::new();

    loop {
        buf.clear();
        let start = reader_pos(&reader)?;
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        let end = reader_pos(&reader)?;
        let ns = resolve_event_ns(&reader, &event);
        match event {
            Event::Eof => break,
            Event::Start(ref e) | Event::Empty(ref e) => {
                let is_empty = matches!(event, Event::Empty(_));
                let local_name = e.local_name();
                let local = local_name.as_ref();
                let parent_is_list = matches!(
                    frames.last(),
                    Some(ExtFrame::List { level, .. }) if *level == depth
                );
                let drops_comment = matches_ns(&ns, NS_P188)
                    && local == "commentRel"
                    && extract_rel_id(&reader, e)?.is_some_and(|id| remove_rids.contains(&id));
                if is_empty {
                    if parent_is_list {
                        // An entry of the list that is a single empty element.
                        if drops_comment {
                            sp.remove(start, end)?;
                        }
                        if let Some(ExtFrame::List { kept, dropped, .. }) = frames.last_mut() {
                            if drops_comment {
                                *dropped += 1;
                            } else {
                                *kept += 1;
                            }
                        }
                    } else if drops_comment {
                        mark_innermost_child(&mut frames);
                    }
                    continue;
                }
                depth += 1;
                if parent_is_list {
                    frames.push(ExtFrame::Child {
                        start,
                        checkpoint: sp.checkpoint(),
                        level: depth,
                        drop: false,
                    });
                } else if is_presentation_ns(&ns) && local == "extLst" {
                    frames.push(ExtFrame::List {
                        start,
                        checkpoint: sp.checkpoint(),
                        level: depth,
                        kept: 0,
                        dropped: 0,
                    });
                }
                // Marked after the element's own frame is open, so an entry that is itself a
                // `commentRel` marks itself, not an enclosing one.
                if drops_comment {
                    mark_innermost_child(&mut frames);
                }
            }
            Event::End(_) => {
                if frames.last().is_some_and(|f| f.level() == depth)
                    && let Some(frame) = frames.pop()
                {
                    match frame {
                        ExtFrame::Child {
                            start: child_start,
                            checkpoint,
                            drop,
                            ..
                        } => {
                            if drop {
                                sp.rollback(checkpoint);
                                sp.remove(child_start, end)?;
                            }
                            if let Some(ExtFrame::List { kept, dropped, .. }) = frames.last_mut() {
                                if drop {
                                    *dropped += 1;
                                } else {
                                    *kept += 1;
                                }
                            }
                        }
                        ExtFrame::List {
                            start: list_start,
                            checkpoint,
                            kept,
                            dropped,
                            ..
                        } => {
                            if dropped > 0 && kept == 0 {
                                sp.rollback(checkpoint);
                                sp.remove(list_start, end)?;
                            }
                        }
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    sp.finish()
}

/// Marks the innermost open list entry as one to remove. A `commentRel` outside any extension
/// list is left alone (verification then refuses the clean).
fn mark_innermost_child(frames: &mut [ExtFrame]) {
    if let Some(ExtFrame::Child { drop, .. }) = frames
        .iter_mut()
        .rev()
        .find(|f| matches!(f, ExtFrame::Child { .. }))
    {
        *drop = true;
    }
}

/// Every value of a relationship-id attribute (`r:id`, `r:embed`, `r:link`, `r:pict`...) in a
/// part, Transitional or Strict. Used by verification to prove that no kept part still points at a
/// relationship the rewrite removed.
pub fn part_relationship_references(raw: &[u8]) -> Result<HashSet<String>, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut ids = HashSet::new();
    loop {
        buf.clear();
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                for attr in e.attributes() {
                    let attr = attr.map_err(|_| AppError::MalformedPackage)?;
                    let (ns, _) = reader.resolver().resolve_attribute(attr.key);
                    if matches_ns(&ns, NS_R_TRANSITIONAL) || matches_ns(&ns, NS_R_STRICT) {
                        ids.insert(
                            attr.normalized_value(XmlVersion::Explicit1_0)
                                .map_err(|_| AppError::MalformedPackage)?
                                .into_owned(),
                        );
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(ids)
}

/// Outcome of inspecting/stripping Note shapes inside an Excel `vmlDrawing*.vml` part (O9).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VmlStripOutcome {
    /// No Note shapes were found; leave VML part and `<legacyDrawing>` untouched.
    NoNotes,
    /// Only Note shapes (and zero form controls / non-Note shapes) existed; delete the entire VML part
    /// and its `<legacyDrawing>` reference.
    RemoveEntirePart,
    /// Mixed VML drawing (contains both Note shapes and form controls): Note shapes were stripped and
    /// the remaining VML drawing must be written back while keeping `<legacyDrawing>`.
    StripNotesKeepPart(Vec<u8>),
}

/// A top-level `<v:shape>` being read; only its start offset and classification are kept, never its
/// events, so a shape with millions of children costs no extra memory.
struct ShapeState {
    start: usize,
    level: usize,
    is_note: bool,
    type_is_202: bool,
    has_non_note_client: bool,
}

/// Inspects an Excel VML drawing (`xl/drawings/vmlDrawing*.vml`) and strips only `<v:shape>` elements
/// representing legacy notes (`<x:ClientData ObjectType="Note">`), preserving form controls (O9).
pub fn strip_excel_vml_notes(raw: &[u8]) -> Result<VmlStripOutcome, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let src = xml.as_ref();
    let mut reader = NsReader::from_reader(src);
    let mut buf = Vec::new();
    let mut sp = Splicer::new(src);
    let mut note_shapes = 0usize;
    let mut other_shapes = 0usize;
    let mut depth: usize = 0;
    let mut shape: Option<ShapeState> = None;

    loop {
        buf.clear();
        let start = reader_pos(&reader)?;
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        let end = reader_pos(&reader)?;
        let ns = resolve_event_ns(&reader, &event);
        match event {
            Event::Eof => break,
            Event::Start(ref e) => {
                let local_name = e.local_name();
                let local = local_name.as_ref();
                if shape.is_none() && is_vml_shape(&ns, local) {
                    shape = Some(ShapeState {
                        start,
                        level: depth + 1,
                        is_note: false,
                        type_is_202: e.attributes().flatten().any(|a| {
                            a.key.as_ref() == "type"
                                && a.normalized_value(XmlVersion::Explicit1_0)
                                    .ok()
                                    .is_some_and(|v| v.contains("_x0000_t202"))
                        }),
                        has_non_note_client: false,
                    });
                } else if let Some(s) = shape.as_mut()
                    && is_excel_client_data(&ns, local)
                {
                    classify_client_data(e, &mut s.is_note, &mut s.has_non_note_client);
                }
                depth += 1;
            }
            Event::Empty(ref e) => {
                let local_name = e.local_name();
                let local = local_name.as_ref();
                if shape.is_none() && is_vml_shape(&ns, local) {
                    other_shapes += 1;
                } else if let Some(s) = shape.as_mut()
                    && is_excel_client_data(&ns, local)
                {
                    classify_client_data(e, &mut s.is_note, &mut s.has_non_note_client);
                }
            }
            Event::End(_) => {
                if shape.as_ref().is_some_and(|s| s.level == depth)
                    && let Some(s) = shape.take()
                {
                    if s.is_note || (s.type_is_202 && !s.has_non_note_client) {
                        note_shapes += 1;
                        sp.remove(s.start, end)?;
                    } else {
                        other_shapes += 1;
                    }
                }
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }

    if note_shapes == 0 {
        Ok(VmlStripOutcome::NoNotes)
    } else if other_shapes == 0 {
        Ok(VmlStripOutcome::RemoveEntirePart)
    } else {
        match sp.finish()? {
            TransformOutcome::Modified(out) => Ok(VmlStripOutcome::StripNotesKeepPart(out)),
            TransformOutcome::Unchanged => Err(AppError::Internal),
        }
    }
}

fn is_vml_shape(ns: &ResolveResult<'_>, local: &str) -> bool {
    local == "shape" && (matches_ns(ns, NS_VML) || matches!(ns, ResolveResult::Unbound))
}

fn is_excel_client_data(ns: &ResolveResult<'_>, local: &str) -> bool {
    local == "ClientData" && (matches_ns(ns, NS_VML_EXCEL) || matches!(ns, ResolveResult::Unbound))
}

fn classify_client_data(e: &BytesStart<'_>, is_note: &mut bool, is_other: &mut bool) {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref().eq_ignore_ascii_case("ObjectType")
            && let Ok(v) = attr.normalized_value(XmlVersion::Explicit1_0)
        {
            if v.eq_ignore_ascii_case("Note") {
                *is_note = true;
            } else {
                *is_other = true;
            }
        }
    }
}

// =================================================================================================
// PowerPoint notesSlide & customXml root-namespace classifier (O5, O11)
// =================================================================================================

/// True if a PowerPoint `notesSlide*.xml` contains non-empty speaker-note text outside slide-number fields.
pub fn ppt_notes_slide_has_text(raw: &[u8]) -> Result<bool, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut in_text = false;
    let mut in_fld = false;

    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) if is_drawing_ns(&ns) => match e.local_name().as_ref() {
                "fld" => in_fld = true,
                "t" if !in_fld => in_text = true,
                _ => {}
            },
            Event::Text(ref t) if in_text => {
                if !t.as_ref().trim().is_empty() {
                    return Ok(true);
                }
            }
            Event::End(ref e) if is_drawing_ns(&ns) => match e.local_name().as_ref() {
                "fld" => in_fld = false,
                "t" => in_text = false,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(false)
}

/// Classification of a `customXml/item*.xml` part by its root XML namespace (O11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CustomXmlClass {
    /// SharePoint / Office document-management metadata properties (safe to remove by default).
    SharePointOrDocManagement(String),
    /// Student citations / bibliography (`.../bibliography`) — must NEVER be auto-deleted (O11).
    Bibliography,
    /// Word cover-page properties — preserve and report detect-only (O11).
    CoverPageProps,
    /// Unknown / data-bound content control XML — preserve and report detect-only (O11).
    Other(Option<String>),
}

pub fn classify_custom_xml(raw: &[u8]) -> Result<CustomXmlClass, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(_) | Event::Empty(_) => {
                let uri = match ns {
                    ResolveResult::Bound(n) => Some(n.as_ref().to_owned()),
                    _ => None,
                };
                return Ok(classify_custom_xml_uri(uri.as_deref()));
            }
            Event::Eof => return Ok(CustomXmlClass::Other(None)),
            _ => {}
        }
    }
}

fn classify_custom_xml_uri(uri: Option<&str>) -> CustomXmlClass {
    let Some(uri) = uri else {
        return CustomXmlClass::Other(None);
    };
    let lower = uri.to_ascii_lowercase();
    if lower.contains("/bibliography") {
        CustomXmlClass::Bibliography
    } else if lower.contains("coverpageprops") {
        CustomXmlClass::CoverPageProps
    } else if lower.starts_with("http://schemas.microsoft.com/office/2006/metadata/")
        || lower.starts_with("http://schemas.microsoft.com/office/2006/documentmanagement/")
        || lower.starts_with("http://schemas.microsoft.com/sharepoint/")
        || lower.contains("contenttypemetadata")
    {
        CustomXmlClass::SharePointOrDocManagement(uri.to_owned())
    } else {
        CustomXmlClass::Other(Some(uri.to_owned()))
    }
}

/// Scans `word/people.xml` for `presenceInfo` provider/user-id attributes (O5).
pub fn scan_word_people_presence(raw: &[u8]) -> Result<(usize, bool), AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut person_count = 0usize;
    let mut has_presence = false;

    loop {
        buf.clear();
        let (_, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => match e.local_name().as_ref() {
                "person" => person_count += 1,
                "presenceInfo" => has_presence = true,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Ok((person_count, has_presence))
}

// =================================================================================================
// Namespace helpers
// =================================================================================================

fn matches_ns(res: &ResolveResult<'_>, expected: &str) -> bool {
    matches!(res, ResolveResult::Bound(ns) if ns.as_ref() == expected)
}

fn is_word_ns(res: &ResolveResult<'_>) -> bool {
    matches_ns(res, NS_W_TRANSITIONAL) || matches_ns(res, NS_W_STRICT)
}

fn is_spreadsheet_ns(res: &ResolveResult<'_>) -> bool {
    matches_ns(res, NS_S_TRANSITIONAL) || matches_ns(res, NS_S_STRICT)
}

fn is_presentation_ns(res: &ResolveResult<'_>) -> bool {
    matches_ns(res, NS_P_TRANSITIONAL) || matches_ns(res, NS_P_STRICT)
}

fn is_drawing_ns(res: &ResolveResult<'_>) -> bool {
    matches_ns(res, NS_A_TRANSITIONAL) || matches_ns(res, NS_A_STRICT)
}

fn is_doc_id_elem(ns: &ResolveResult<'_>, local: &str) -> bool {
    local == "docId" && (matches_ns(ns, NS_W14) || matches_ns(ns, NS_W15))
}

/// True for one of Excel's revision namespaces (see [`EXCEL_NS_BASE`]).
fn is_excel_revision_ns(res: &ResolveResult<'_>) -> bool {
    let ResolveResult::Bound(ns) = res else {
        return false;
    };
    let Some(rest) = ns.as_ref().strip_prefix(EXCEL_NS_BASE) else {
        return false;
    };
    let Some((year, name)) = rest.split_once('/') else {
        return false;
    };
    let Some(number) = name.strip_prefix("revision") else {
        return false;
    };
    year.len() == 4
        && year.bytes().all(|b| b.is_ascii_digit())
        && number.bytes().all(|b| b.is_ascii_digit())
}

/// `xr:revisionPtr`: the workbook's `documentId`, last-save id and co-authoring versions.
fn is_excel_revision_ptr(ns: &ResolveResult<'_>, local: &str) -> bool {
    local == "revisionPtr" && matches_ns(ns, NS_XR)
}

/// `uid` (or `uidLastSave`) in one of Excel's revision namespaces: `xr:uid`, `xr2:uid`, `xr3:uid`,
/// `xr16:uid`...
fn attr_is_excel_revision_id(reader: &NsReader<&[u8]>, key: QName<'_>) -> bool {
    let (ns, local) = reader.resolver().resolve_attribute(key);
    matches!(local.as_ref(), "uid" | "uidLastSave") && is_excel_revision_ns(&ns)
}

fn attr_is_word_rsid(reader: &NsReader<&[u8]>, key: QName<'_>) -> bool {
    let (ns, local) = reader.resolver().resolve_attribute(key);
    is_word_ns(&ns) && local.as_ref().starts_with("rsid")
}

fn attr_is_word_local(reader: &NsReader<&[u8]>, key: QName<'_>, target: &str) -> bool {
    let (ns, local) = reader.resolver().resolve_attribute(key);
    (is_word_ns(&ns) || matches!(ns, ResolveResult::Unbound)) && local.as_ref() == target
}

fn attr_is_w16du_date_utc(reader: &NsReader<&[u8]>, key: QName<'_>) -> bool {
    let (ns, local) = reader.resolver().resolve_attribute(key);
    matches_ns(&ns, NS_W16DU) && local.as_ref() == "dateUtc"
}

fn extract_rel_id(
    reader: &NsReader<&[u8]>,
    e: &BytesStart<'_>,
) -> Result<Option<String>, AppError> {
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        let (ns, local) = reader.resolver().resolve_attribute(attr.key);
        if (matches_ns(&ns, NS_R_TRANSITIONAL) || matches_ns(&ns, NS_R_STRICT))
            && local.as_ref() == "id"
        {
            return Ok(Some(
                attr.normalized_value(XmlVersion::Explicit1_0)
                    .map_err(|_| AppError::MalformedPackage)?
                    .into_owned(),
            ));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_WORD: WordPartOptions = WordPartOptions {
        strip_comment_anchors: true,
        strip_rsids: true,
        strip_doc_ids: true,
        anonymise_revisions: true,
    };

    fn modified(outcome: TransformOutcome) -> String {
        match outcome {
            TransformOutcome::Modified(out) => String::from_utf8(out).unwrap(),
            TransformOutcome::Unchanged => panic!("expected Modified"),
        }
    }

    #[test]
    fn streaming_noop_is_byte_identical() {
        let doc = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p w:rsidR="00AA11BB"><w:r><w:t>Hello &amp; world</w:t></w:r></w:p></w:body></w:document>"#;
        let round = stream_noop_round_trip(doc).unwrap();
        assert_eq!(round, doc);

        let res = transform_word_part(doc, WordPartOptions::default()).unwrap();
        assert_eq!(res, TransformOutcome::Unchanged);

        // Options that find nothing to change also leave the part untouched.
        let clean = br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>x</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(
            transform_word_part(clean, ALL_WORD).unwrap(),
            TransformOutcome::Unchanged
        );
    }

    #[test]
    fn word_story_strips_comments_rsids_and_anonymises_tracked_changes_preserving_text() {
        let doc = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p w:rsidR="00112233" w:rsidP="00445566">
      <w:commentRangeStart w:id="0"/>
      <w:r w:rsidRPr="00778899"><w:t>Visible text</w:t></w:r>
      <w:commentRangeEnd w:id="0"/>
      <w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="0"/></w:r>
      <w:ins w:id="1" w:author="Alex Mercer" w:date="2026-12-01T10:00:00Z"><w:r><w:t> added</w:t></w:r></w:ins>
      <w:del w:id="2" w:author="Alex Mercer" w:date="2026-12-01T10:01:00Z"><w:r><w:delText>secret deleted</w:delText></w:r></w:del>
    </w:p>
  </w:body>
</w:document>"#;

        let sig = scan_word_part(doc).unwrap();
        assert_eq!(sig.rsid_attr_count, 3);
        assert_eq!(sig.comment_anchor_count, 3);
        assert_eq!(sig.tracked_change_count, 2);
        assert_eq!(sig.revision_identity_count, 2);
        assert_eq!(sig.deleted_text_count, 1);

        let text = modified(transform_word_part(doc, ALL_WORD).unwrap());
        assert!(text.contains("Visible text"));
        assert!(text.contains(" added"));
        assert!(!text.contains("commentRangeStart"));
        assert!(!text.contains("commentRangeEnd"));
        assert!(!text.contains("commentReference"));
        assert!(
            !text.contains("CommentReference"),
            "reference-only run must go"
        );
        assert!(!text.contains("rsid"));
        assert!(!text.contains("Alex Mercer"));
        assert!(!text.contains("2026-12-01T10:00:00Z"));
        assert!(text.contains("w:author=\"Author\""));

        let after = scan_word_part(text.as_bytes()).unwrap();
        assert!(!after.has_rsids());
        assert_eq!(after.comment_anchor_count, 0);
        assert_eq!(after.revision_identity_count, 0);
        assert_eq!(
            after.tracked_change_count, 2,
            "changes are anonymised, not accepted"
        );
    }

    #[test]
    fn tracked_moves_lose_author_and_dates_on_their_range_markers() {
        let doc = br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w16du="http://schemas.microsoft.com/office/word/2023/wordml/word16du"><w:body>
<w:p><w:moveFromRangeStart w:id="10" w:author="Jordan Vance" w:date="2026-11-01T10:00:00Z" w16du:dateUtc="2026-11-01T10:00:00Z" w:name="move1"/><w:moveFrom w:id="11" w:author="Jordan Vance" w:date="2026-11-01T10:00:00Z"><w:r><w:t>moved</w:t></w:r></w:moveFrom><w:moveFromRangeEnd w:id="10"/></w:p>
<w:p><w:moveToRangeStart w:id="12" w:author="Jordan Vance" w:date="2026-11-01T10:00:00Z" w:name="move1"/><w:moveTo w:id="13" w:author="Jordan Vance" w:date="2026-11-01T10:00:00Z"><w:r><w:t>moved</w:t></w:r></w:moveTo><w:moveToRangeEnd w:id="12"/></w:p>
</w:body></w:document>"#;
        let before = scan_word_part(doc).unwrap();
        assert_eq!(before.tracked_change_count, 2);
        assert_eq!(before.revision_identity_count, 4);

        let text = modified(
            transform_word_part(
                doc,
                WordPartOptions {
                    anonymise_revisions: true,
                    ..WordPartOptions::default()
                },
            )
            .unwrap(),
        );
        assert!(!text.contains("Jordan Vance"));
        assert!(!text.contains("2026-11-01"));
        assert!(
            text.contains(
                "<w:moveFromRangeStart w:id=\"10\" w:author=\"Author\" w:name=\"move1\"/>"
            )
        );
        assert_eq!(
            scan_word_part(text.as_bytes())
                .unwrap()
                .revision_identity_count,
            0
        );
    }

    #[test]
    fn comment_anchors_inside_text_boxes_and_nested_reference_runs_are_removed() {
        let doc = br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><w:body><w:p><w:r><mc:AlternateContent><mc:Choice Requires="wps"><w:drawing><w:txbxContent><w:p><w:commentRangeStart w:id="5"/><w:r><w:t>boxed</w:t></w:r><w:commentRangeEnd w:id="5"/><w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="5"/></w:r></w:p></w:txbxContent></w:drawing></mc:Choice><mc:Fallback><w:pict><w:txbxContent><w:p><w:commentRangeStart w:id="5"/><w:r><w:t>boxed</w:t></w:r><w:commentRangeEnd w:id="5"/></w:p></w:txbxContent></w:pict></mc:Fallback></mc:AlternateContent></w:r></w:p></w:body></w:document>"#;
        let text = modified(
            transform_word_part(
                doc,
                WordPartOptions {
                    strip_comment_anchors: true,
                    ..WordPartOptions::default()
                },
            )
            .unwrap(),
        );
        assert!(!text.contains("commentRange"));
        assert!(!text.contains("commentReference"));
        assert!(!text.contains("CommentReference"));
        assert_eq!(text.matches("boxed").count(), 2);
        // The outer run holding the drawing is kept.
        assert!(text.contains("<w:p><w:r><mc:AlternateContent>"));
        assert_eq!(
            super::super::xml_guard::validate_xml_namespaces(text.as_bytes()),
            Ok(())
        );
    }

    #[test]
    fn rebuilt_tags_stay_well_formed_with_single_quoted_values() {
        let doc = br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p w:rsidR="00AA0002" w:x='a"b'><w:r><w:t>t</w:t></w:r></w:p></w:body></w:document>"#;
        let text = modified(
            transform_word_part(
                doc,
                WordPartOptions {
                    strip_rsids: true,
                    ..WordPartOptions::default()
                },
            )
            .unwrap(),
        );
        assert!(text.contains("<w:p w:x=\"a&quot;b\">"));
        assert!(validate_and_decode_xml(text.as_bytes()).is_ok());
    }

    #[test]
    fn rsid_elements_in_styles_and_settings_and_doc_ids_are_removed() {
        let styles = br#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/><w:rsid w:val="00724716"/></w:style></w:styles>"#;
        assert!(scan_word_part(styles).unwrap().has_rsids());
        let out = modified(
            transform_word_part(
                styles,
                WordPartOptions {
                    strip_rsids: true,
                    ..WordPartOptions::default()
                },
            )
            .unwrap(),
        );
        assert!(!out.contains("00724716"));
        assert!(out.contains("<w:name w:val=\"Normal\"/>"));

        let settings = br#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml"><w:zoom w:percent="100"/><w:rsids><w:rsidRoot w:val="00724716"/><w:rsid w:val="00724716"/></w:rsids><w14:docId w14:val="1A2B3C4D"/><w15:docId w15:val="{00000000-0000-0000-0000-000000000000}"/></w:settings>"#;
        let sig = scan_word_part(settings).unwrap();
        assert!(sig.has_rsids());
        assert_eq!(sig.doc_id_count, 2);
        let out = modified(
            transform_word_part(
                settings,
                WordPartOptions {
                    strip_rsids: true,
                    strip_doc_ids: true,
                    ..WordPartOptions::default()
                },
            )
            .unwrap(),
        );
        assert!(!out.contains("rsid"));
        assert!(!out.contains("docId"));
        assert!(out.contains("<w:zoom w:percent=\"100\"/>"));
    }

    #[test]
    fn comment_authors_are_left_to_comment_removal() {
        let comments = br#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="0" w:author="Pat Doe" w:date="2026-11-01T10:00:00Z"><w:p><w:ins w:id="1" w:author="Pat Doe" w:date="2026-11-01T10:00:00Z"><w:r><w:t>x</w:t></w:r></w:ins></w:p></w:comment></w:comments>"#;
        let out = modified(
            transform_word_part(
                comments,
                WordPartOptions {
                    anonymise_revisions: true,
                    ..WordPartOptions::default()
                },
            )
            .unwrap(),
        );
        assert!(out.contains("<w:comment w:id=\"0\" w:author=\"Pat Doe\""));
        assert!(out.contains("<w:ins w:id=\"1\" w:author=\"Author\">"));
    }

    #[test]
    fn utf16_parts_are_rewritten_as_utf8_with_a_matching_declaration() {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-16\" standalone=\"yes\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p w:rsidR=\"00112233\"><w:r><w:t>caf\u{e9}</w:t></w:r></w:p></w:body></w:document>";
        let mut utf16 = vec![0xFFu8, 0xFE];
        for u in xml.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        let out = modified(
            transform_word_part(
                &utf16,
                WordPartOptions {
                    strip_rsids: true,
                    ..WordPartOptions::default()
                },
            )
            .unwrap(),
        );
        assert!(out.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>"));
        assert!(out.contains("caf\u{e9}"));
        assert!(!out.contains("rsid"));
    }

    #[test]
    fn excel_vml_removes_entire_part_for_notes_only_and_preserves_form_controls() {
        let notes_only = br##"<xml xmlns:v="urn:schemas-microsoft-com:vml" xmlns:x="urn:schemas-microsoft-com:office:excel">
  <v:shape id="_x0000_s1025" type="#_x0000_t202"><x:ClientData ObjectType="Note"><x:Row>1</x:Row></x:ClientData></v:shape>
</xml>"##;
        assert_eq!(
            strip_excel_vml_notes(notes_only).unwrap(),
            VmlStripOutcome::RemoveEntirePart
        );

        let mixed = br##"<xml xmlns:v="urn:schemas-microsoft-com:vml" xmlns:x="urn:schemas-microsoft-com:office:excel">
  <v:shape id="_x0000_s1025" type="#_x0000_t202"><x:ClientData ObjectType="Note"><x:Row>1</x:Row></x:ClientData></v:shape>
  <v:shape id="_x0000_s1026" type="#_x0000_t201"><x:ClientData ObjectType="Button"><x:Row>3</x:Row></x:ClientData></v:shape>
</xml>"##;
        let VmlStripOutcome::StripNotesKeepPart(out) = strip_excel_vml_notes(mixed).unwrap() else {
            panic!("expected StripNotesKeepPart");
        };
        let s = std::str::from_utf8(&out).unwrap();
        assert!(!s.contains("_x0000_s1025"));
        assert!(s.contains("_x0000_s1026"));
        assert!(s.contains("Button"));
    }

    #[test]
    fn excel_vml_with_a_huge_note_shape_is_handled_without_buffering_events() {
        // 200k tiny children inside one note shape: the splice keeps only offsets, so the outcome is
        // computed from the classification alone.
        let mut vml = String::from(
            "<xml xmlns:v=\"urn:schemas-microsoft-com:vml\" xmlns:x=\"urn:schemas-microsoft-com:office:excel\"><v:shape id=\"n\" type=\"#_x0000_t202\">",
        );
        for _ in 0..200_000 {
            vml.push_str("<x/>");
        }
        vml.push_str("<x:ClientData ObjectType=\"Note\"/></v:shape><v:shape id=\"b\"><x:ClientData ObjectType=\"Button\"/></v:shape></xml>");
        let VmlStripOutcome::StripNotesKeepPart(out) =
            strip_excel_vml_notes(vml.as_bytes()).unwrap()
        else {
            panic!("expected StripNotesKeepPart");
        };
        let s = std::str::from_utf8(&out).unwrap();
        assert!(!s.contains("<x/>"));
        assert!(s.contains("id=\"b\""));
    }

    const ABS_PATH_ONLY: ExcelPartOptions = ExcelPartOptions {
        strip_abs_path: true,
        strip_revision_ids: false,
    };
    const REVISION_IDS_ONLY: ExcelPartOptions = ExcelPartOptions {
        strip_abs_path: false,
        strip_revision_ids: true,
    };

    #[test]
    fn workbook_abs_path_and_its_wrapper_are_removed() {
        let wb = br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac"><fileVersion appName="xl"/><mc:AlternateContent><mc:Choice Requires="x15ac"><x15ac:absPath url="C:\Users\student\Documents\"/></mc:Choice></mc:AlternateContent><sheets><sheet name="A" sheetId="1"/></sheets></workbook>"#;
        let out = modified(transform_excel_part(wb, ABS_PATH_ONLY).unwrap());
        assert!(!out.contains("absPath"));
        assert!(!out.contains("AlternateContent"));
        assert!(out.contains("<fileVersion appName=\"xl\"/><sheets>"));
        assert!(
            scan_excel_workbook(out.as_bytes())
                .unwrap()
                .abs_path
                .is_none()
        );

        // A wrapper that also holds something else is kept, only absPath goes.
        let mixed = br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac"><mc:AlternateContent><mc:Choice Requires="x15ac"><x15ac:absPath url="C:\x\"/><other/></mc:Choice></mc:AlternateContent></workbook>"#;
        let out = modified(transform_excel_part(mixed, ABS_PATH_ONLY).unwrap());
        assert!(out.contains("<mc:AlternateContent><mc:Choice Requires=\"x15ac\"><other/></mc:Choice></mc:AlternateContent>"));
    }

    /// The start of `xl/workbook.xml` as Excel 16 writes it, with made-up identifiers.
    const EXCEL_WORKBOOK: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x15 xr xr6 xr10 xr2" xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr6="http://schemas.microsoft.com/office/spreadsheetml/2016/revision6" xmlns:xr10="http://schemas.microsoft.com/office/spreadsheetml/2016/revision10" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2"><fileVersion appName="xl" lastEdited="7" lowestEdited="7" rupBuild="30625"/><workbookPr defaultThemeVersion="202300"/><mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice Requires="x15"><x15ac:absPath url="C:\Users\student\Documents\" xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac"/></mc:Choice></mc:AlternateContent><xr:revisionPtr revIDLastSave="0" documentId="8_{99999999-9999-9999-9999-999999999999}" xr6:coauthVersionLast="47" xr6:coauthVersionMax="47" xr10:uidLastSave="{00000000-0000-0000-0000-000000000000}"/><bookViews><workbookView xWindow="-120" yWindow="-120" windowWidth="29040" windowHeight="15720" xr2:uid="{BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB}"/></bookViews><sheets><sheet name="Metrics" sheetId="1" r:id="rId1"/></sheets><calcPr calcId="191029"/></workbook>"#;

    #[test]
    fn workbook_revision_pointer_and_window_identifier_are_removed() {
        // The pointer, its `xr10:uidLastSave` and the window's `xr2:uid`.
        assert_eq!(excel_revision_id_count(EXCEL_WORKBOOK).unwrap(), 3);
        let out = modified(transform_excel_part(EXCEL_WORKBOOK, REVISION_IDS_ONLY).unwrap());
        assert!(!out.contains("revisionPtr"));
        assert!(!out.contains("documentId"));
        assert!(!out.contains("uid"));
        assert_eq!(excel_revision_id_count(out.as_bytes()).unwrap(), 0);
        // Everything else stays as written, the namespace declarations that mc:Ignorable names
        // included; the folder path stays when only identifiers are asked for.
        assert!(out.contains(r#"mc:Ignorable="x15 xr xr6 xr10 xr2""#));
        assert!(out.contains(
            r#"xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision""#
        ));
        assert!(out.contains(
            r#"<fileVersion appName="xl" lastEdited="7" lowestEdited="7" rupBuild="30625"/>"#
        ));
        assert!(out.contains("absPath"));
        assert!(out.contains(r#"</mc:AlternateContent><bookViews><workbookView xWindow="-120" yWindow="-120" windowWidth="29040" windowHeight="15720"/></bookViews>"#));
        assert!(out.contains(r#"<calcPr calcId="191029"/></workbook>"#));

        // Both clean-ups in one pass.
        let both = ExcelPartOptions {
            strip_abs_path: true,
            strip_revision_ids: true,
        };
        let out = modified(transform_excel_part(EXCEL_WORKBOOK, both).unwrap());
        assert!(!out.contains("absPath"));
        assert!(!out.contains("AlternateContent"));
        assert_eq!(excel_revision_id_count(out.as_bytes()).unwrap(), 0);
        assert!(out.contains(r#"<workbookPr defaultThemeVersion="202300"/><bookViews>"#));
    }

    #[test]
    fn sheet_table_and_note_identifiers_are_removed_in_any_revision_namespace() {
        let sheet = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac xr xr2 xr3" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2" xmlns:xr3="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3" xr:uid="{55555555-5555-5555-5555-555555555555}"><sheetData><row r="1" x14ac:dyDescent="0.25"><c r="A1"/></row></sheetData></worksheet>"#;
        assert_eq!(excel_revision_id_count(sheet).unwrap(), 1);
        let out = modified(transform_excel_part(sheet, REVISION_IDS_ONLY).unwrap());
        assert_eq!(
            out,
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac xr xr2 xr3" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2" xmlns:xr3="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3"><sheetData><row r="1" x14ac:dyDescent="0.25"><c r="A1"/></row></sheetData></worksheet>"#
        );

        // A table names its revision namespaces with other prefixes; matching is by namespace URI.
        // Later revision namespaces (2017/revision16) count, and a `uid` elsewhere is left alone.
        let table = br#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:a="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:b="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3" xmlns:c="http://schemas.microsoft.com/office/spreadsheetml/2017/revision16" xmlns:o="urn:example:other" id="1" name="T" ref="A1:B2" a:uid="{11111111-1111-1111-1111-111111111111}"><autoFilter ref="A1:B2" a:uid='{22222222-2222-2222-2222-222222222222}'/><tableColumns count="2"><tableColumn id="1" b:uid="{33333333-3333-3333-3333-333333333333}" name="x"/><tableColumn id="2" c:uid="{44444444-4444-4444-4444-444444444444}" o:uid="kept" uid="kept-too" name="y"/></tableColumns></table>"#;
        assert_eq!(excel_revision_id_count(table).unwrap(), 4);
        let out = modified(transform_excel_part(table, REVISION_IDS_ONLY).unwrap());
        assert_eq!(excel_revision_id_count(out.as_bytes()).unwrap(), 0);
        assert!(out.contains(r#"ref="A1:B2"><autoFilter ref="A1:B2"/>"#));
        assert!(out.contains(r#"<tableColumn id="1" name="x"/>"#));
        assert!(out.contains(r#"<tableColumn id="2" o:uid="kept" uid="kept-too" name="y"/>"#));

        // Notes keep their text and authors' ids; only the identifier goes.
        let comments = br#"<comments xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="xr" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision"><authors><author>A</author></authors><commentList><comment ref="A1" authorId="0" shapeId="0" xr:uid="{66666666-6666-6666-6666-666666666666}"><text><t>n</t></text></comment></commentList></comments>"#;
        let out = modified(transform_excel_part(comments, REVISION_IDS_ONLY).unwrap());
        assert!(out.contains(
            r#"<comment ref="A1" authorId="0" shapeId="0"><text><t>n</t></text></comment>"#
        ));
    }

    #[test]
    fn revision_pointer_inside_a_wrapper_takes_the_wrapper_and_non_revision_namespaces_stay() {
        let wrapped = br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision"><workbookPr/><mc:AlternateContent><mc:Choice Requires="xr"><xr:revisionPtr documentId="13_ncr:1_{AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA}"><xr:extra/></xr:revisionPtr></mc:Choice><mc:Fallback/></mc:AlternateContent><sheets/></workbook>"#;
        let out = modified(transform_excel_part(wrapped, REVISION_IDS_ONLY).unwrap());
        assert!(out.ends_with("<workbookPr/><sheets/></workbook>"));

        // Look-alike namespaces are not Excel's revision namespaces.
        for ns in [
            "http://schemas.microsoft.com/office/spreadsheetml/2014/revisions",
            "http://schemas.microsoft.com/office/spreadsheetml/14/revision",
            "http://schemas.microsoft.com/office/spreadsheetml/2014/revision2x",
            "http://schemas.microsoft.com/office/spreadsheetml/2014/11/revision",
            "http://schemas.microsoft.com/office/word/2014/revision",
        ] {
            let part = format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:z="{ns}" z:uid="{{1}}"><z:revisionPtr documentId="x"/></worksheet>"#
            );
            assert_eq!(excel_revision_id_count(part.as_bytes()).unwrap(), 0, "{ns}");
            assert_eq!(
                transform_excel_part(part.as_bytes(), REVISION_IDS_ONLY).unwrap(),
                TransformOutcome::Unchanged,
                "{ns}"
            );
        }

        // Nothing to remove: the part is not rewritten.
        let clean = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#;
        assert_eq!(
            transform_excel_part(clean, REVISION_IDS_ONLY).unwrap(),
            TransformOutcome::Unchanged
        );
        assert_eq!(
            transform_excel_part(EXCEL_WORKBOOK, ExcelPartOptions::default()).unwrap(),
            TransformOutcome::Unchanged
        );
    }

    #[test]
    fn sheet_legacy_drawing_is_removed_by_relationship_id() {
        let sheet = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheetData/><legacyDrawing r:id="rId2"/></worksheet>"#;
        let mut ids = HashSet::new();
        ids.insert("rId2".to_owned());
        let out = modified(transform_excel_sheet_remove_legacy_drawing(sheet, &ids).unwrap());
        assert_eq!(
            out,
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheetData/></worksheet>"#
        );
        assert!(
            excel_sheet_legacy_drawing_ids(out.as_bytes())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn custom_xml_preserves_bibliography_and_flags_sharepoint_removable() {
        let bib = br#"<?xml version="1.0"?><b:Sources xmlns:b="http://schemas.openxmlformats.org/officeDocument/2006/bibliography"/>"#;
        assert_eq!(
            classify_custom_xml(bib).unwrap(),
            CustomXmlClass::Bibliography
        );

        let sp = br#"<?xml version="1.0"?><p:properties xmlns:p="http://schemas.microsoft.com/office/2006/metadata/properties"/>"#;
        assert!(matches!(
            classify_custom_xml(sp).unwrap(),
            CustomXmlClass::SharePointOrDocManagement(_)
        ));
    }

    const PPT_NS: &str = r#"xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
    const COMMENT_EXT: &str = r#"<p:ext uri="{6950BFC3-D8DA-4A85-94F7-54DA5524770B}"><p188:commentRel xmlns:p188="http://schemas.microsoft.com/office/powerpoint/2018/8/main" r:id="rId3"/></p:ext>"#;
    const CREATION_EXT: &str = r#"<p:ext uri="{BB962C8B-B14F-4D97-AF65-F5344CB8AC3E}"><p14:creationId xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" val="1"/></p:ext>"#;

    #[test]
    fn ppt_comment_rel_extension_is_removed_with_its_empty_list() {
        let ids: HashSet<String> = HashSet::from(["rId3".to_owned()]);
        // Sole extension: the whole list goes.
        let slide = format!(
            "<p:sld {PPT_NS}><p:cSld><p:spTree/></p:cSld><p:extLst>{COMMENT_EXT}</p:extLst></p:sld>"
        );
        let out =
            modified(transform_ppt_slide_remove_comment_rels(slide.as_bytes(), &ids).unwrap());
        assert_eq!(
            out,
            format!("<p:sld {PPT_NS}><p:cSld><p:spTree/></p:cSld></p:sld>")
        );
        assert!(
            !part_relationship_references(out.as_bytes())
                .unwrap()
                .contains("rId3")
        );

        // Another extension stays, and so does its list.
        let mixed = format!(
            "<p:sld {PPT_NS}><p:extLst>{CREATION_EXT}{COMMENT_EXT}<p:ext uri=\"{{X}}\"/></p:extLst></p:sld>"
        );
        let out =
            modified(transform_ppt_slide_remove_comment_rels(mixed.as_bytes(), &ids).unwrap());
        assert_eq!(
            out,
            format!(
                "<p:sld {PPT_NS}><p:extLst>{CREATION_EXT}<p:ext uri=\"{{X}}\"/></p:extLst></p:sld>"
            )
        );

        // A comment relationship that was kept is left alone.
        let other: HashSet<String> = HashSet::from(["rId9".to_owned()]);
        assert_eq!(
            transform_ppt_slide_remove_comment_rels(slide.as_bytes(), &other).unwrap(),
            TransformOutcome::Unchanged
        );
    }

    #[test]
    fn ppt_comment_rel_removal_sees_entries_wrapped_in_alternate_content() {
        let ids: HashSet<String> = HashSet::from(["rId3".to_owned()]);
        let mc = r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006""#;
        let wrapped_creation = format!(
            r#"<mc:AlternateContent {mc}><mc:Choice Requires="p14">{CREATION_EXT}</mc:Choice><mc:Fallback/></mc:AlternateContent>"#
        );
        // Another entry wrapped in AlternateContent is kept, with the list.
        let slide =
            format!("<p:sld {PPT_NS}><p:extLst>{wrapped_creation}{COMMENT_EXT}</p:extLst></p:sld>");
        let out =
            modified(transform_ppt_slide_remove_comment_rels(slide.as_bytes(), &ids).unwrap());
        assert_eq!(
            out,
            format!("<p:sld {PPT_NS}><p:extLst>{wrapped_creation}</p:extLst></p:sld>")
        );

        // A commentRel extension wrapped in AlternateContent goes with its wrapper, and the list
        // goes when nothing else is in it.
        let wrapped_comment = format!(
            r#"<mc:AlternateContent {mc}><mc:Choice Requires="p188">{COMMENT_EXT}</mc:Choice><mc:Fallback/></mc:AlternateContent>"#
        );
        let slide =
            format!("<p:sld {PPT_NS}><p:cSld/><p:extLst>{wrapped_comment}</p:extLst></p:sld>");
        let out =
            modified(transform_ppt_slide_remove_comment_rels(slide.as_bytes(), &ids).unwrap());
        assert_eq!(out, format!("<p:sld {PPT_NS}><p:cSld/></p:sld>"));
        assert!(
            !part_relationship_references(out.as_bytes())
                .unwrap()
                .contains("rId3")
        );
    }

    #[test]
    fn relationship_references_cover_every_r_attribute() {
        let part = br#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:s="http://purl.oclc.org/ooxml/officeDocument/relationships"><a:blip xmlns:a="x" r:embed="rId1" r:link="rId2"/><x s:id="rId4" id="rId5"/></p:sld>"#;
        let ids = part_relationship_references(part).unwrap();
        assert_eq!(
            ids,
            HashSet::from(["rId1".to_owned(), "rId2".to_owned(), "rId4".to_owned()])
        );
    }
}
