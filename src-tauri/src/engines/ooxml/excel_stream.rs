//! One-pass streaming reads and rewrites of SpreadsheetML parts: the workbook, sheets, tables,
//! notes, pivot tables... A sheet can hold hundreds of megabytes of XML, far more than any other
//! part of an Office file, so these parts are never read whole. The XML reader takes a part from its
//! ZIP entry as the entry inflates, a rewrite writes each event straight into the output entry, and
//! memory holds one event at a time (plus, for a moment, an `mc:AlternateContent` wrapper that may
//! still have to go). A rewrite copies every byte it does not change exactly as it was read, as the
//! byte-splicing transforms of [`super::story`] do.
//!
//! Every read makes the checks [`validate_and_decode_xml`] makes on a whole part: UTF-8 or UTF-16
//! only (a UTF-16 part, which Excel never writes, is decoded whole, within [`MAX_XML_PART_BYTES`]),
//! no second byte-order mark, no `DOCTYPE`, at most [`MAX_XML_DEPTH`] levels, end tags that match
//! and every element closed.

use std::collections::HashSet;
use std::io::{self, BufRead, BufWriter, Read, Write};

use quick_xml::NsReader;
use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{QName, ResolveResult};

use super::container::{MAX_XML_PART_BYTES, app_error_in, fault};
use super::story::{
    AttrAction, NS_MC, NS_R_STRICT, NS_R_TRANSITIONAL, NS_X15AC, extract_rel_id, is_spreadsheet_ns,
    matches_ns, rebuild_start_tag,
};
use super::xml_guard::{MAX_XML_DEPTH, is_allowed_encoding, validate_and_decode_xml};
use crate::error::AppError;

/// Excel's first revision namespace (`xr`), which holds `xr:revisionPtr` and `xr:uid`.
pub const NS_XR: &str = "http://schemas.microsoft.com/office/spreadsheetml/2014/revision";
/// Excel's revision namespaces are this, a year, `/revision` and a number: `2014/revision` (`xr`),
/// `2015/revision2` (`xr2`), `2016/revision3` (`xr3`) ... `2017/revision16` (`xr16`).
const EXCEL_NS_BASE: &str = "http://schemas.microsoft.com/office/spreadsheetml/";

/// Largest single event held in memory: one tag, or one run of text between two tags.
const MAX_EVENT_BYTES: u64 = MAX_XML_PART_BYTES;
/// Largest `mc:AlternateContent` wrapper held back while it is not yet known whether it stays.
const MAX_HELD_BYTES: u64 = MAX_XML_PART_BYTES;
/// Most bytes of start tags open at once. The XML reader keeps the name and the namespace
/// declarations of every open element until its end tag; a part Excel writes keeps a few kilobytes
/// open, and this keeps a crafted part from making it hold gigabytes.
const MAX_OPEN_TAG_BYTES: usize = 16 * 1024 * 1024;
/// Bytes read from the entry at a time.
const CHUNK: usize = 64 * 1024;
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// What to remove from a SpreadsheetML part (the workbook, a sheet, a table, notes...).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExcelPartOptions {
    /// Drop `x15ac:absPath`, the folder the workbook was last saved in (`xl/workbook.xml`).
    pub strip_abs_path: bool,
    /// Drop Excel's revision identifiers, which a copy keeps from its original: `xr:revisionPtr`
    /// (with its `documentId`) and every `uid` attribute in a revision namespace (`xr:uid` on
    /// sheets, tables, notes, pivot tables, hyperlinks and data validations, `xr2:uid` on windows,
    /// `xr3:uid` on table columns...).
    pub strip_revision_ids: bool,
}

impl ExcelPartOptions {
    /// True when at least one clean-up is requested.
    pub fn any(self) -> bool {
        self.strip_abs_path || self.strip_revision_ids
    }
}

/// Everything a rewrite removes from one SpreadsheetML part.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExcelPartPlan {
    pub opts: ExcelPartOptions,
    /// `r:id` values whose `<legacyDrawing>` goes with them: the sheet's notes were removed, and
    /// Excel refuses a sheet whose `<legacyDrawing>` points at nothing (O8, O9).
    pub legacy_drawing_rids: HashSet<String>,
}

impl ExcelPartPlan {
    /// A plan that removes only Excel's revision identifiers.
    pub fn revision_ids() -> Self {
        Self {
            opts: ExcelPartOptions {
                strip_abs_path: false,
                strip_revision_ids: true,
            },
            legacy_drawing_rids: HashSet::new(),
        }
    }

    /// True when the plan removes nothing.
    pub fn is_empty(&self) -> bool {
        !self.opts.any() && self.legacy_drawing_rids.is_empty()
    }
}

/// What a full read of one SpreadsheetML part found. It holds counts only, so reading a part of any
/// size keeps memory to one event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExcelPartFacts {
    /// `xr:revisionPtr` elements and `uid` attributes in Excel's revision namespaces.
    pub revision_ids: usize,
    /// `x15ac:absPath` elements.
    pub abs_paths: usize,
    /// Relationship-id attributes (`r:id`, `r:embed`, `r:link`...) whose value is one of
    /// [`ExcelPartQuery::refs`].
    pub refs_found: usize,
    /// `<legacyDrawing>` elements whose `r:id` is not one of [`ExcelPartQuery::legacy_drawing_ids`].
    pub unknown_legacy_drawings: usize,
}

/// What a full read looks for besides what [`ExcelPartFacts`] always counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct ExcelPartQuery<'q> {
    /// Every element and attribute prefix must be declared, as for every part a rewrite wrote (an
    /// undeclared prefix makes .NET, and therefore Office tooling, refuse the part).
    pub check_namespaces: bool,
    /// Relationship ids to look for (ones a rewrite removed from the part's relationships).
    pub refs: Option<&'q HashSet<String>>,
    /// The ids a `<legacyDrawing>` may point at (those of the sheet's relationships); `None` skips
    /// the check.
    pub legacy_drawing_ids: Option<&'q HashSet<String>>,
}

/// True as soon as the part holds something `plan` removes. Reading stops there, so for a part
/// Excel wrote, whose root element carries `xr:uid`, only the first tags are read.
pub fn excel_part_has_removable<'a, R: Read + 'a>(
    src: R,
    plan: &ExcelPartPlan,
) -> Result<bool, AppError> {
    let mut found = false;
    scan_part(src, false, |reader, e, ns| {
        found = drops_element(reader, e, ns, plan)?
            || (plan.opts.strip_revision_ids && has_excel_revision_attr(reader, e)?);
        Ok(!found)
    })?;
    Ok(found)
}

/// Reads the whole part and reports what it holds, as `query` asks.
pub fn read_excel_part_facts<'a, R: Read + 'a>(
    src: R,
    query: ExcelPartQuery<'_>,
) -> Result<ExcelPartFacts, AppError> {
    let mut facts = ExcelPartFacts::default();
    scan_part(src, query.check_namespaces, |reader, e, ns| {
        let local_name = e.local_name();
        let local = local_name.as_ref();
        if is_excel_revision_ptr(ns, local) {
            facts.revision_ids += 1;
        }
        if matches_ns(ns, NS_X15AC) && local == "absPath" {
            facts.abs_paths += 1;
        }
        let known_drawing_ids = query
            .legacy_drawing_ids
            .filter(|_| is_spreadsheet_ns(ns) && local == "legacyDrawing");
        for attr in e.attributes() {
            let attr = attr.map_err(|_| AppError::MalformedPackage)?;
            let (attr_ns, attr_local) = reader.resolver().resolve_attribute(attr.key);
            if matches!(attr_local.as_ref(), "uid" | "uidLastSave")
                && is_excel_revision_ns(&attr_ns)
            {
                facts.revision_ids += 1;
            }
            let wanted = query.refs.is_some() || known_drawing_ids.is_some();
            if wanted
                && (matches_ns(&attr_ns, NS_R_TRANSITIONAL) || matches_ns(&attr_ns, NS_R_STRICT))
            {
                let value = attr
                    .normalized_value(XmlVersion::Explicit1_0)
                    .map_err(|_| AppError::MalformedPackage)?;
                if query.refs.is_some_and(|refs| refs.contains(value.as_ref())) {
                    facts.refs_found += 1;
                }
                if attr_local.as_ref() == "id"
                    && known_drawing_ids.is_some_and(|ids| !ids.contains(value.as_ref()))
                {
                    facts.unknown_legacy_drawings += 1;
                }
            }
        }
        Ok(true)
    })?;
    Ok(facts)
}

/// Writes the part to `out` without what `plan` removes, copying every other byte as it was read
/// (a UTF-8 byte-order mark is dropped, and a UTF-16 part is written as UTF-8 with a matching
/// declaration, as [`validate_and_decode_xml`] hands it over). A removed element wrapped in an
/// `<mc:AlternateContent>` that holds nothing else (such as
/// `<mc:Choice Requires="x15ac"><x15ac:absPath .../></mc:Choice>`) takes the wrapper with it.
pub fn rewrite_excel_part<'a, R: Read + 'a>(
    src: R,
    out: &mut dyn Write,
    plan: &ExcelPartPlan,
) -> Result<(), AppError> {
    let mut reader = NsReader::from_reader(open_source(src, true)?);
    reader.config_mut().check_end_names = true;
    let mut sink = Sink {
        out: BufWriter::with_capacity(CHUNK, out),
        held: None,
    };
    let mut buf = Vec::new();
    let mut guard = Guard::default();
    // Open elements outside dropped ones, and open `mc:AlternateContent` wrappers among them.
    let mut depth: usize = 0;
    let mut wrappers: Vec<Wrapper> = Vec::new();
    // Inside a dropped element: how many of its levels are still open.
    let mut skip: usize = 0;

    loop {
        buf.clear();
        let event = reader.read_event_into(&mut buf).map_err(xml_error)?;
        let raw = reader.get_mut().take_event();
        guard.check(&event)?;
        if skip > 0 {
            match event {
                Event::Start(_) => skip += 1,
                Event::End(_) => skip -= 1,
                _ => {}
            }
            reader.get_mut().reuse(raw);
            continue;
        }
        match &event {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => {
                let is_empty = matches!(event, Event::Empty(_));
                let ns = reader.resolver().resolve_element(e.name()).0;
                let local_name = e.local_name();
                let local = local_name.as_ref();
                let drop_element = drops_element(&reader, e, &ns, plan)?;
                if let Some(wrapper) = wrappers.last_mut() {
                    if drop_element {
                        wrapper.had_removed = true;
                    } else if !(matches_ns(&ns, NS_MC) && matches!(local, "Choice" | "Fallback")) {
                        // The innermost wrapper holds something that stays, so it stays too.
                        wrapper.has_other_elements = true;
                        sink.release()?;
                    }
                }
                if drop_element {
                    if !is_empty {
                        skip = 1;
                    }
                } else {
                    let rebuilt = if plan.opts.strip_revision_ids {
                        rewrite_excel_revision_ids(&reader, e, is_empty)?
                    } else {
                        None
                    };
                    let bytes = rebuilt.as_deref().unwrap_or(&raw);
                    if !is_empty && matches_ns(&ns, NS_MC) && local == "AlternateContent" {
                        // Its fate is decided at its end tag: hold it back until then.
                        wrappers.push(Wrapper {
                            level: depth + 1,
                            had_removed: false,
                            has_other_elements: false,
                        });
                        sink.hold(bytes)?;
                    } else {
                        sink.write(bytes)?;
                    }
                    if !is_empty {
                        depth += 1;
                    }
                }
            }
            Event::End(_) => {
                let closes_wrapper = wrappers.last().is_some_and(|w| w.level == depth);
                match wrappers.pop_if(|_| closes_wrapper) {
                    Some(wrapper) if wrapper.had_removed && !wrapper.has_other_elements => {
                        // Only removed elements were in it: the wrapper goes with them.
                        sink.discard();
                    }
                    Some(_) => {
                        // The wrapper stays: its end tag, then everything held back.
                        sink.write(&raw)?;
                        sink.release()?;
                    }
                    None => sink.write(&raw)?,
                }
                depth = depth.saturating_sub(1);
            }
            _ => sink.write(&raw)?,
        }
        reader.get_mut().reuse(raw);
    }
    sink.finish()
}

/// True when `plan` drops this element together with everything inside it.
fn drops_element<R>(
    reader: &NsReader<R>,
    e: &BytesStart<'_>,
    ns: &ResolveResult<'_>,
    plan: &ExcelPartPlan,
) -> Result<bool, AppError> {
    let local_name = e.local_name();
    let local = local_name.as_ref();
    Ok(
        (plan.opts.strip_abs_path && matches_ns(ns, NS_X15AC) && local == "absPath")
            || (plan.opts.strip_revision_ids && is_excel_revision_ptr(ns, local))
            || (!plan.legacy_drawing_rids.is_empty()
                && is_spreadsheet_ns(ns)
                && local == "legacyDrawing"
                && extract_rel_id(reader, e)?
                    .is_some_and(|id| plan.legacy_drawing_rids.contains(&id))),
    )
}

/// An open `<mc:AlternateContent>` whose fate is decided at its end tag.
struct Wrapper {
    /// The element depth of the wrapper itself.
    level: usize,
    had_removed: bool,
    has_other_elements: bool,
}

/// Where a rewrite's bytes go. While the innermost `<mc:AlternateContent>` may still have to go,
/// its bytes are held back; only that wrapper can be undecided, because starting a wrapper inside
/// another one already decides that the outer one stays.
struct Sink<'w> {
    out: BufWriter<&'w mut dyn Write>,
    held: Option<Vec<u8>>,
}

impl Sink<'_> {
    fn write(&mut self, bytes: &[u8]) -> Result<(), AppError> {
        match &mut self.held {
            Some(held) => {
                if (held.len() + bytes.len()) as u64 > MAX_HELD_BYTES {
                    return Err(AppError::ArchiveLimitExceeded);
                }
                held.extend_from_slice(bytes);
                Ok(())
            }
            None => Ok(self.out.write_all(bytes)?),
        }
    }

    /// Starts holding bytes back, beginning with a wrapper's start tag.
    fn hold(&mut self, start_tag: &[u8]) -> Result<(), AppError> {
        self.release()?;
        self.held = Some(Vec::new());
        self.write(start_tag)
    }

    /// Writes out what was held back: the wrapper stays.
    fn release(&mut self) -> Result<(), AppError> {
        if let Some(held) = self.held.take() {
            self.out.write_all(&held)?;
        }
        Ok(())
    }

    /// Forgets what was held back: the wrapper goes.
    fn discard(&mut self) {
        self.held = None;
    }

    fn finish(mut self) -> Result<(), AppError> {
        self.release()?;
        // Hands the buffered bytes to the output without flushing it: the ZIP writer finishes the
        // entry itself.
        self.out
            .into_inner()
            .map_err(|e| AppError::from(e.into_error()))?;
        Ok(())
    }
}

/// Reads a part to its end, or until `visit` returns false, handing `visit` every start tag with
/// its namespace. With `check_namespaces`, every element and attribute prefix must be declared.
fn scan_part<'a, R: Read + 'a>(
    src: R,
    check_namespaces: bool,
    mut visit: impl FnMut(
        &NsReader<Source<'a>>,
        &BytesStart<'_>,
        &ResolveResult<'_>,
    ) -> Result<bool, AppError>,
) -> Result<(), AppError> {
    let mut reader = NsReader::from_reader(open_source(src, false)?);
    reader.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    let mut guard = Guard::default();
    loop {
        buf.clear();
        let event = reader.read_event_into(&mut buf).map_err(xml_error)?;
        reader.get_mut().take_event();
        guard.check(&event)?;
        match &event {
            Event::Eof => return Ok(()),
            Event::Start(e) | Event::Empty(e) => {
                let ns = reader.resolver().resolve_element(e.name()).0;
                if check_namespaces {
                    if matches!(ns, ResolveResult::Unknown(_)) {
                        return Err(AppError::MalformedPackage);
                    }
                    for attr in e.attributes() {
                        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
                        let (attr_ns, _) = reader.resolver().resolve_attribute(attr.key);
                        if matches!(attr_ns, ResolveResult::Unknown(_)) {
                            return Err(AppError::MalformedPackage);
                        }
                    }
                }
                if !visit(&reader, e, &ns)? {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}

/// The checks [`validate_and_decode_xml`] makes on a whole part, made one event at a time, and a
/// cap on what the reader keeps for the elements still open ([`MAX_OPEN_TAG_BYTES`]).
#[derive(Default)]
struct Guard {
    /// The size of each open start tag, innermost last.
    open: Vec<usize>,
    open_bytes: usize,
}

impl Guard {
    fn check(&mut self, event: &Event<'_>) -> Result<(), AppError> {
        match event {
            Event::Decl(decl) => {
                if let Some(encoding) = decl.encoding() {
                    let encoding = encoding.map_err(|_| AppError::MalformedPackage)?;
                    if !is_allowed_encoding(encoding.as_ref()) {
                        return Err(AppError::MalformedPackage);
                    }
                }
            }
            Event::DocType(_) => return Err(AppError::MalformedPackage),
            Event::Start(e) => {
                if self.open.len() >= MAX_XML_DEPTH {
                    return Err(AppError::MalformedPackage);
                }
                self.open_bytes += e.len();
                if self.open_bytes > MAX_OPEN_TAG_BYTES {
                    return Err(AppError::ArchiveLimitExceeded);
                }
                self.open.push(e.len());
            }
            Event::End(_) => {
                if let Some(len) = self.open.pop() {
                    self.open_bytes -= len;
                }
            }
            Event::Eof if !self.open.is_empty() => return Err(AppError::MalformedPackage),
            _ => {}
        }
        Ok(())
    }
}

/// Opens a part for the XML reader: a UTF-8 byte-order mark is skipped (a second one is refused),
/// and a UTF-16 part is decoded whole, so the reader always sees UTF-8.
fn open_source<'a, R: Read + 'a>(src: R, record: bool) -> Result<Source<'a>, AppError> {
    let mut source = Source::new(Box::new(src), MAX_EVENT_BYTES);
    let head = source.peek(4).map_err(|e| read_error(&e))?;
    if head.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) || head.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        return Err(AppError::MalformedPackage);
    }
    let utf16 = head.starts_with(&[0xFF, 0xFE])
        || head.starts_with(&[0xFE, 0xFF])
        || head.starts_with(&[b'<', 0x00, b'?', 0x00])
        || head.starts_with(&[0x00, b'<', 0x00, b'?']);
    if utf16 {
        let mut raw = Vec::new();
        (&mut source)
            .take(MAX_XML_PART_BYTES + 1)
            .read_to_end(&mut raw)
            .map_err(|e| read_error(&e))?;
        if raw.len() as u64 > MAX_XML_PART_BYTES {
            return Err(AppError::ArchiveLimitExceeded);
        }
        let decoded = validate_and_decode_xml(&raw)?.into_owned();
        let mut decoded_source = Source::new(Box::new(io::Cursor::new(decoded)), MAX_EVENT_BYTES);
        decoded_source.record = record;
        return Ok(decoded_source);
    }
    if head.starts_with(&UTF8_BOM) {
        source.consume(UTF8_BOM.len());
        source.take_event();
        // Text before the root element: some parsers skip a second mark and others refuse the
        // part, so it is refused.
        if source
            .peek(UTF8_BOM.len())
            .map_err(|e| read_error(&e))?
            .starts_with(&UTF8_BOM)
        {
            return Err(AppError::MalformedPackage);
        }
    }
    source.record = record;
    Ok(source)
}

/// The bytes of a part as the XML reader takes them. It refuses an event longer than its cap, so
/// one huge run of text cannot fill memory, and for a rewrite it keeps the bytes of the current
/// event, so an unchanged event is copied exactly as it was written.
struct Source<'a> {
    inner: Box<dyn Read + 'a>,
    buf: Vec<u8>,
    pos: usize,
    end: usize,
    record: bool,
    taken: Vec<u8>,
    event_len: u64,
    event_cap: u64,
}

impl<'a> Source<'a> {
    fn new(inner: Box<dyn Read + 'a>, event_cap: u64) -> Self {
        Self {
            inner,
            buf: vec![0; CHUNK],
            pos: 0,
            end: 0,
            record: false,
            taken: Vec::new(),
            event_len: 0,
            event_cap,
        }
    }

    /// Buffers `n` bytes ahead (fewer only at the end of the part) and returns what is buffered.
    fn peek(&mut self, n: usize) -> io::Result<&[u8]> {
        while self.end - self.pos < n {
            if self.pos > 0 {
                self.buf.copy_within(self.pos..self.end, 0);
                self.end -= self.pos;
                self.pos = 0;
            }
            match self.inner.read(&mut self.buf[self.end..]) {
                Ok(0) => break,
                Ok(got) => self.end += got,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(&self.buf[self.pos..self.end])
    }

    /// Ends the current event: returns the bytes it took (when recording) and starts counting
    /// afresh.
    fn take_event(&mut self) -> Vec<u8> {
        self.event_len = 0;
        std::mem::take(&mut self.taken)
    }

    /// Hands back an event's buffer for the next event.
    fn reuse(&mut self, mut bytes: Vec<u8>) {
        bytes.clear();
        self.taken = bytes;
    }
}

impl Read for Source<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(out.len());
        out[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Source<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.event_len > self.event_cap {
            return Err(fault(AppError::ArchiveLimitExceeded));
        }
        while self.pos == self.end {
            self.pos = 0;
            self.end = 0;
            match self.inner.read(&mut self.buf) {
                Ok(got) => {
                    self.end = got;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(&self.buf[self.pos..self.end])
    }

    fn consume(&mut self, amt: usize) {
        let amt = amt.min(self.end - self.pos);
        if self.record {
            self.taken
                .extend_from_slice(&self.buf[self.pos..self.pos + amt]);
        }
        self.pos += amt;
        self.event_len += amt as u64;
    }
}

/// What a failed read stands for: a limit or a malformed entry that a reader reported itself, or
/// damaged data.
fn read_error(error: &io::Error) -> AppError {
    app_error_in(error).unwrap_or(AppError::MalformedPackage)
}

fn xml_error(error: quick_xml::Error) -> AppError {
    match &error {
        quick_xml::Error::Io(io_error) => read_error(io_error),
        _ => AppError::MalformedPackage,
    }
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
fn attr_is_excel_revision_id<R>(reader: &NsReader<R>, key: QName<'_>) -> bool {
    let (ns, local) = reader.resolver().resolve_attribute(key);
    matches!(local.as_ref(), "uid" | "uidLastSave") && is_excel_revision_ns(&ns)
}

fn has_excel_revision_attr<R>(reader: &NsReader<R>, e: &BytesStart<'_>) -> Result<bool, AppError> {
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        if attr_is_excel_revision_id(reader, attr.key) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns the start tag without its Excel revision identifiers, or `None` when it holds none.
fn rewrite_excel_revision_ids<R>(
    reader: &NsReader<R>,
    e: &BytesStart<'_>,
    is_empty: bool,
) -> Result<Option<Vec<u8>>, AppError> {
    if !has_excel_revision_attr(reader, e)? {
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

#[cfg(test)]
mod tests {
    use super::*;

    use crate::engines::ooxml::container::{EntryStream, InflationBudget};
    use crate::engines::ooxml::story::scan_excel_workbook;

    /// Hands out at most `step` bytes per read, so events cross many buffer refills.
    struct Trickle<'a> {
        data: &'a [u8],
        step: usize,
    }

    impl Read for Trickle<'_> {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let n = self.step.min(out.len()).min(self.data.len());
            out[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    /// Rewrites `part` read in large chunks and one byte at a time (the results must agree), and
    /// returns `None` when the plan finds nothing to remove (checked against a full read).
    fn rewrite(part: &[u8], plan: &ExcelPartPlan) -> Option<String> {
        let has = excel_part_has_removable(part, plan).unwrap();
        let mut whole = Vec::new();
        rewrite_excel_part(part, &mut whole, plan).unwrap();
        let mut trickled = Vec::new();
        rewrite_excel_part(
            Trickle {
                data: part,
                step: 1,
            },
            &mut trickled,
            plan,
        )
        .unwrap();
        assert_eq!(
            whole, trickled,
            "the rewrite depends on how the part arrives"
        );
        let text = String::from_utf8(whole).unwrap();
        if has {
            Some(text)
        } else {
            // Nothing to remove: a rewrite would copy the part as it is.
            let unchanged = part.strip_prefix(&UTF8_BOM).unwrap_or(part);
            assert_eq!(text.as_bytes(), unchanged);
            None
        }
    }

    const CHECK_NAMESPACES: ExcelPartQuery<'static> = ExcelPartQuery {
        check_namespaces: true,
        refs: None,
        legacy_drawing_ids: None,
    };

    fn facts(part: &[u8]) -> ExcelPartFacts {
        read_excel_part_facts(part, CHECK_NAMESPACES).unwrap()
    }

    fn plan(opts: ExcelPartOptions) -> ExcelPartPlan {
        ExcelPartPlan {
            opts,
            legacy_drawing_rids: HashSet::new(),
        }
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
        let out = rewrite(wb, &plan(ABS_PATH_ONLY)).unwrap();
        assert!(!out.contains("absPath"));
        assert!(!out.contains("AlternateContent"));
        assert!(out.contains("<fileVersion appName=\"xl\"/><sheets>"));
        assert!(
            scan_excel_workbook(out.as_bytes())
                .unwrap()
                .abs_path
                .is_none()
        );
        assert_eq!(facts(out.as_bytes()).abs_paths, 0);

        // A wrapper that also holds something else is kept, only absPath goes.
        let mixed = br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac"><mc:AlternateContent><mc:Choice Requires="x15ac"><x15ac:absPath url="C:\x\"/><other/></mc:Choice></mc:AlternateContent></workbook>"#;
        let out = rewrite(mixed, &plan(ABS_PATH_ONLY)).unwrap();
        assert!(out.contains("<mc:AlternateContent><mc:Choice Requires=\"x15ac\"><other/></mc:Choice></mc:AlternateContent>"));
    }

    /// The start of `xl/workbook.xml` as Excel 16 writes it, with made-up identifiers.
    const EXCEL_WORKBOOK: &[u8] = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x15 xr xr6 xr10 xr2" xmlns:x15="http://schemas.microsoft.com/office/spreadsheetml/2010/11/main" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr6="http://schemas.microsoft.com/office/spreadsheetml/2016/revision6" xmlns:xr10="http://schemas.microsoft.com/office/spreadsheetml/2016/revision10" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2"><fileVersion appName="xl" lastEdited="7" lowestEdited="7" rupBuild="30625"/><workbookPr defaultThemeVersion="202300"/><mc:AlternateContent xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"><mc:Choice Requires="x15"><x15ac:absPath url="C:\Users\student\Documents\" xmlns:x15ac="http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac"/></mc:Choice></mc:AlternateContent><xr:revisionPtr revIDLastSave="0" documentId="8_{99999999-9999-9999-9999-999999999999}" xr6:coauthVersionLast="47" xr6:coauthVersionMax="47" xr10:uidLastSave="{00000000-0000-0000-0000-000000000000}"/><bookViews><workbookView xWindow="-120" yWindow="-120" windowWidth="29040" windowHeight="15720" xr2:uid="{BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB}"/></bookViews><sheets><sheet name="Metrics" sheetId="1" r:id="rId1"/></sheets><calcPr calcId="191029"/></workbook>"#;

    #[test]
    fn workbook_revision_pointer_and_window_identifier_are_removed() {
        // The pointer, its `xr10:uidLastSave` and the window's `xr2:uid`.
        assert_eq!(facts(EXCEL_WORKBOOK).revision_ids, 3);
        assert_eq!(facts(EXCEL_WORKBOOK).abs_paths, 1);
        let out = rewrite(EXCEL_WORKBOOK, &plan(REVISION_IDS_ONLY)).unwrap();
        assert!(!out.contains("revisionPtr"));
        assert!(!out.contains("documentId"));
        assert!(!out.contains("uid"));
        assert_eq!(facts(out.as_bytes()).revision_ids, 0);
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
        let out = rewrite(EXCEL_WORKBOOK, &plan(both)).unwrap();
        assert!(!out.contains("absPath"));
        assert!(!out.contains("AlternateContent"));
        assert_eq!(facts(out.as_bytes()).revision_ids, 0);
        assert!(out.contains(r#"<workbookPr defaultThemeVersion="202300"/><bookViews>"#));
    }

    #[test]
    fn sheet_table_and_note_identifiers_are_removed_in_any_revision_namespace() {
        let sheet = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac xr xr2 xr3" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2" xmlns:xr3="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3" xr:uid="{55555555-5555-5555-5555-555555555555}"><sheetData><row r="1" x14ac:dyDescent="0.25"><c r="A1"/></row></sheetData></worksheet>"#;
        assert_eq!(facts(sheet).revision_ids, 1);
        let out = rewrite(sheet, &plan(REVISION_IDS_ONLY)).unwrap();
        assert_eq!(
            out,
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="x14ac xr xr2 xr3" xmlns:x14ac="http://schemas.microsoft.com/office/spreadsheetml/2009/9/ac" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:xr2="http://schemas.microsoft.com/office/spreadsheetml/2015/revision2" xmlns:xr3="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3"><sheetData><row r="1" x14ac:dyDescent="0.25"><c r="A1"/></row></sheetData></worksheet>"#
        );

        // A table names its revision namespaces with other prefixes; matching is by namespace URI.
        // Later revision namespaces (2017/revision16) count, and a `uid` elsewhere is left alone.
        let table = br#"<table xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:a="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:b="http://schemas.microsoft.com/office/spreadsheetml/2016/revision3" xmlns:c="http://schemas.microsoft.com/office/spreadsheetml/2017/revision16" xmlns:o="urn:example:other" id="1" name="T" ref="A1:B2" a:uid="{11111111-1111-1111-1111-111111111111}"><autoFilter ref="A1:B2" a:uid='{22222222-2222-2222-2222-222222222222}'/><tableColumns count="2"><tableColumn id="1" b:uid="{33333333-3333-3333-3333-333333333333}" name="x"/><tableColumn id="2" c:uid="{44444444-4444-4444-4444-444444444444}" o:uid="kept" uid="kept-too" name="y"/></tableColumns></table>"#;
        assert_eq!(facts(table).revision_ids, 4);
        let out = rewrite(table, &plan(REVISION_IDS_ONLY)).unwrap();
        assert_eq!(facts(out.as_bytes()).revision_ids, 0);
        assert!(out.contains(r#"ref="A1:B2"><autoFilter ref="A1:B2"/>"#));
        assert!(out.contains(r#"<tableColumn id="1" name="x"/>"#));
        assert!(out.contains(r#"<tableColumn id="2" o:uid="kept" uid="kept-too" name="y"/>"#));

        // Notes keep their text and authors' ids; only the identifier goes.
        let comments = br#"<comments xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="xr" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision"><authors><author>A</author></authors><commentList><comment ref="A1" authorId="0" shapeId="0" xr:uid="{66666666-6666-6666-6666-666666666666}"><text><t>n</t></text></comment></commentList></comments>"#;
        let out = rewrite(comments, &plan(REVISION_IDS_ONLY)).unwrap();
        assert!(out.contains(
            r#"<comment ref="A1" authorId="0" shapeId="0"><text><t>n</t></text></comment>"#
        ));
    }

    #[test]
    fn revision_pointer_inside_a_wrapper_takes_the_wrapper_and_non_revision_namespaces_stay() {
        let wrapped = br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision"><workbookPr/><mc:AlternateContent><mc:Choice Requires="xr"><xr:revisionPtr documentId="13_ncr:1_{AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA}"><xr:extra/></xr:revisionPtr></mc:Choice><mc:Fallback/></mc:AlternateContent><sheets/></workbook>"#;
        let out = rewrite(wrapped, &plan(REVISION_IDS_ONLY)).unwrap();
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
            assert_eq!(facts(part.as_bytes()).revision_ids, 0, "{ns}");
            assert_eq!(
                rewrite(part.as_bytes(), &plan(REVISION_IDS_ONLY)),
                None,
                "{ns}"
            );
        }

        // Nothing to remove: the part is not rewritten.
        let clean = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData/></worksheet>"#;
        assert_eq!(rewrite(clean, &plan(REVISION_IDS_ONLY)), None);
        assert_eq!(rewrite(EXCEL_WORKBOOK, &ExcelPartPlan::default()), None);
    }

    #[test]
    fn wrappers_nested_or_holding_other_content_stay_and_only_the_innermost_is_held_back() {
        let ns = r#"xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xmlns:x14="urn:example:x14""#;
        // An inner wrapper holding only the pointer goes; the outer one holds that inner wrapper,
        // so it stays (as the whole-part transform did), and the tags around it are untouched.
        let nested = format!(
            r#"<workbook {ns}><mc:AlternateContent><mc:Choice Requires="x14"><mc:AlternateContent><mc:Choice Requires="xr"><xr:revisionPtr documentId="d"/></mc:Choice></mc:AlternateContent></mc:Choice><mc:Fallback><x14:kept/></mc:Fallback></mc:AlternateContent><sheets/></workbook>"#
        );
        let out = rewrite(nested.as_bytes(), &plan(REVISION_IDS_ONLY)).unwrap();
        assert_eq!(
            out,
            format!(
                r#"<workbook {ns}><mc:AlternateContent><mc:Choice Requires="x14"></mc:Choice><mc:Fallback><x14:kept/></mc:Fallback></mc:AlternateContent><sheets/></workbook>"#
            )
        );

        // An identifier on a kept element inside a wrapper is removed and the wrapper stays.
        let kept = format!(
            r#"<worksheet {ns}><mc:AlternateContent><mc:Choice Requires="x14"><x14:dataValidation xr:uid="{{1}}" type="list"/></mc:Choice><mc:Fallback/></mc:AlternateContent></worksheet>"#
        );
        let out = rewrite(kept.as_bytes(), &plan(REVISION_IDS_ONLY)).unwrap();
        assert!(out.contains(r#"<mc:Choice Requires="x14"><x14:dataValidation type="list"/></mc:Choice><mc:Fallback/></mc:AlternateContent></worksheet>"#));

        // A wrapper that held nothing removable stays as it was, even when empty.
        let empty = format!(
            r#"<worksheet {ns} xr:uid="{{2}}"><mc:AlternateContent><mc:Choice Requires="x14"/></mc:AlternateContent></worksheet>"#
        );
        let out = rewrite(empty.as_bytes(), &plan(REVISION_IDS_ONLY)).unwrap();
        assert!(out.ends_with(
            r#"><mc:AlternateContent><mc:Choice Requires="x14"/></mc:AlternateContent></worksheet>"#
        ));
    }

    #[test]
    fn sheet_legacy_drawing_is_removed_by_relationship_id_in_the_same_pass() {
        let sheet = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xr:uid="{7}"><sheetData/><hyperlinks><hyperlink ref="A1" r:id="rId1" xr:uid="{8}"/></hyperlinks><legacyDrawing r:id="rId2"/></worksheet>"#;
        // As the check after a clean-up sees the sheet: its relationships now hold only rId3, and
        // rId1 and rId9 were removed from them.
        let kept_ids = HashSet::from(["rId3".to_owned()]);
        let removed_ids = HashSet::from(["rId1".to_owned(), "rId9".to_owned()]);
        let query = ExcelPartQuery {
            check_namespaces: true,
            refs: Some(&removed_ids),
            legacy_drawing_ids: Some(&kept_ids),
        };
        let before = read_excel_part_facts(&sheet[..], query).unwrap();
        assert_eq!(before.refs_found, 1, "the hyperlink's rId1");
        assert_eq!(before.unknown_legacy_drawings, 1, "the notes' rId2");
        assert_eq!(before.revision_ids, 2);
        // Without a query nothing is looked up.
        assert_eq!(facts(sheet).refs_found, 0);
        assert_eq!(facts(sheet).unknown_legacy_drawings, 0);

        let only_drawing = ExcelPartPlan {
            opts: ExcelPartOptions::default(),
            legacy_drawing_rids: HashSet::from(["rId2".to_owned()]),
        };
        let out = rewrite(sheet, &only_drawing).unwrap();
        assert!(!out.contains("legacyDrawing"));
        assert!(out.contains(r#"xr:uid="{8}"/></hyperlinks></worksheet>"#));

        // Another relationship id is not this sheet's notes: nothing to do.
        let other = ExcelPartPlan {
            opts: ExcelPartOptions::default(),
            legacy_drawing_rids: HashSet::from(["rId9".to_owned()]),
        };
        assert_eq!(rewrite(sheet, &other), None);

        let both = ExcelPartPlan {
            opts: REVISION_IDS_ONLY,
            legacy_drawing_rids: HashSet::from(["rId2".to_owned()]),
        };
        let out = rewrite(sheet, &both).unwrap();
        let after = read_excel_part_facts(out.as_bytes(), query).unwrap();
        assert_eq!(after.revision_ids, 0);
        assert_eq!(after.unknown_legacy_drawings, 0);
        assert_eq!(after.refs_found, 1);
        assert!(out.ends_with(r#"<hyperlink ref="A1" r:id="rId1"/></hyperlinks></worksheet>"#));
    }

    #[test]
    fn reads_check_each_part_as_a_whole_part_check_would() {
        let utf8 = br#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xr:uid="{1}"><sheetData/></worksheet>"#;
        let refused: Vec<Vec<u8>> = vec![
            // A DOCTYPE, an encoding other than UTF-8 or UTF-16, UTF-8 that claims to be UTF-16.
            br#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY e "v">]><worksheet/>"#.to_vec(),
            br#"<?xml version="1.0" encoding="ISO-8859-1"?><worksheet/>"#.to_vec(),
            br#"<?xml version="1.0" encoding="UTF-16"?><worksheet/>"#.to_vec(),
            // Two byte-order marks, a UTF-32 mark, a mismatched end tag, an unclosed element.
            [&UTF8_BOM[..], &UTF8_BOM, b"<worksheet/>"].concat(),
            [&[0xFFu8, 0xFE, 0x00, 0x00][..], b"<\0w\0/\0>\0"].concat(),
            b"<worksheet><sheetData></worksheet></sheetData>".to_vec(),
            b"<worksheet><sheetData>".to_vec(),
            // Text that is not UTF-8.
            b"<worksheet>\xFF</worksheet>".to_vec(),
        ];
        for part in &refused {
            let shown = String::from_utf8_lossy(part);
            assert_eq!(
                read_excel_part_facts(part.as_slice(), ExcelPartQuery::default()),
                Err(AppError::MalformedPackage),
                "{shown}"
            );
            let mut out = Vec::new();
            assert_eq!(
                rewrite_excel_part(part.as_slice(), &mut out, &ExcelPartPlan::revision_ids()),
                Err(AppError::MalformedPackage),
                "{shown}"
            );
        }
        // Too deep.
        let mut deep = String::new();
        for _ in 0..=MAX_XML_DEPTH {
            deep.push_str("<a>");
        }
        for _ in 0..=MAX_XML_DEPTH {
            deep.push_str("</a>");
        }
        assert_eq!(
            read_excel_part_facts(deep.as_bytes(), ExcelPartQuery::default()),
            Err(AppError::MalformedPackage)
        );

        // One byte-order mark is skipped (and not written back), and an undeclared prefix is
        // refused only when the namespaces are checked.
        let with_bom = [&UTF8_BOM[..], utf8].concat();
        let out = rewrite(&with_bom, &ExcelPartPlan::revision_ids()).unwrap();
        assert!(out.starts_with("<?xml"));
        assert!(!out.contains("uid"));
        let undeclared = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><x:y/></worksheet>"#;
        assert!(read_excel_part_facts(&undeclared[..], ExcelPartQuery::default()).is_ok());
        assert_eq!(
            read_excel_part_facts(&undeclared[..], CHECK_NAMESPACES),
            Err(AppError::MalformedPackage)
        );
    }

    #[test]
    fn open_start_tags_are_capped_and_closed_ones_are_not_kept() {
        // Seventeen nested elements, each declaring a namespace a mebibyte long: the reader would
        // keep every declaration until the end tags, so reads and rewrites refuse the part.
        let long = "x".repeat(1 << 20);
        let mut nested = String::new();
        for i in 0..17 {
            nested.push_str(&format!(r#"<a xmlns:p{i}="urn:{long}">"#));
        }
        nested.push_str(&"</a>".repeat(17));
        assert_eq!(
            read_excel_part_facts(nested.as_bytes(), ExcelPartQuery::default()),
            Err(AppError::ArchiveLimitExceeded)
        );
        let mut out = Vec::new();
        assert_eq!(
            rewrite_excel_part(nested.as_bytes(), &mut out, &ExcelPartPlan::revision_ids()),
            Err(AppError::ArchiveLimitExceeded)
        );

        // The same tags one after another are open one at a time.
        let mut siblings = String::from("<root>");
        for i in 0..17 {
            siblings.push_str(&format!(r#"<a xmlns:p{i}="urn:{long}"></a>"#));
        }
        siblings.push_str("</root>");
        assert!(read_excel_part_facts(siblings.as_bytes(), ExcelPartQuery::default()).is_ok());
        let mut out = Vec::new();
        assert!(
            rewrite_excel_part(
                siblings.as_bytes(),
                &mut out,
                &ExcelPartPlan::revision_ids()
            )
            .is_ok()
        );
    }

    #[test]
    fn a_utf16_part_is_decoded_and_rewritten_as_utf8() {
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-16\" standalone=\"yes\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:xr=\"http://schemas.microsoft.com/office/spreadsheetml/2014/revision\" xr:uid=\"{1}\"><sheetData><row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>caf\u{e9}</t></is></c></row></sheetData></worksheet>";
        let mut utf16 = vec![0xFFu8, 0xFE];
        for unit in xml.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert!(
            excel_part_has_removable(utf16.as_slice(), &ExcelPartPlan::revision_ids()).unwrap()
        );
        assert_eq!(facts(&utf16).revision_ids, 1);
        let mut out = Vec::new();
        rewrite_excel_part(utf16.as_slice(), &mut out, &ExcelPartPlan::revision_ids()).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>"));
        assert!(out.contains("caf\u{e9}"));
        assert!(!out.contains("uid"));
    }

    #[test]
    fn a_long_event_is_refused_without_reading_the_rest_and_a_scan_stops_at_the_first_find() {
        // One run of text longer than the event cap: refused as too large.
        let mut part = b"<worksheet><sheetData>".to_vec();
        part.extend(std::iter::repeat_n(b'x', 5000));
        part.extend_from_slice(b"</sheetData></worksheet>");
        // Small reads, as from an inflating entry: the text arrives over several refills.
        let trickle = Trickle {
            data: &part,
            step: 256,
        };
        let mut reader = NsReader::from_reader(Source::new(Box::new(trickle), 1024));
        let mut buf = Vec::new();
        let error = loop {
            buf.clear();
            match reader.read_event_into(&mut buf) {
                Ok(Event::Eof) => panic!("the long text was accepted"),
                Ok(_) => {
                    reader.get_mut().take_event();
                }
                Err(e) => break xml_error(e),
            }
        };
        assert_eq!(error, AppError::ArchiveLimitExceeded);

        // Many short events add up to far more than the cap without trouble.
        let mut rows = b"<worksheet><sheetData>".to_vec();
        for i in 0..2000 {
            rows.extend_from_slice(format!(r#"<row r="{i}"><c><v>{i}</v></c></row>"#).as_bytes());
        }
        rows.extend_from_slice(b"</sheetData></worksheet>");
        let mut reader = NsReader::from_reader(Source::new(Box::new(rows.as_slice()), 1024));
        loop {
            buf.clear();
            let event = reader.read_event_into(&mut buf).unwrap();
            reader.get_mut().take_event();
            if matches!(event, Event::Eof) {
                break;
            }
        }

        // The scan for identifiers stops at the root of a sheet Excel wrote: what follows is never
        // read, so a budget far smaller than the part is enough.
        let mut sheet = br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:xr="http://schemas.microsoft.com/office/spreadsheetml/2014/revision" xr:uid="{1}"><sheetData>"#.to_vec();
        sheet.extend(std::iter::repeat_n(b' ', 1 << 20));
        sheet.extend_from_slice(b"</sheetData></worksheet>");
        let mut budget = InflationBudget::new(200 * 1024);
        let declared = sheet.len() as u64;
        let stream = EntryStream::new(
            Trickle {
                data: &sheet,
                step: 4096,
            },
            declared,
            &mut budget,
        );
        assert!(excel_part_has_removable(stream, &ExcelPartPlan::revision_ids()).unwrap());
        // A full read of the same part runs out of that budget and says so.
        let mut budget = InflationBudget::new(200 * 1024);
        let stream = EntryStream::new(
            Trickle {
                data: &sheet,
                step: 4096,
            },
            declared,
            &mut budget,
        );
        assert_eq!(
            read_excel_part_facts(stream, ExcelPartQuery::default()),
            Err(AppError::ArchiveLimitExceeded)
        );
    }
}
