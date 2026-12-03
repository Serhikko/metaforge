//! Streaming `quick-xml` `NsReader` -> `Writer` story-part transforms and scanners
//! (ADR-011, T2 #2, O5, O8, O9, O10, O11).
//!
//! Matches elements and attributes strictly by `(namespace URI, local name)` across both
//! Transitional and Strict OOXML namespaces. Untouched events pass through verbatim so a no-op
//! streaming pass produces byte-identical output.

use std::collections::HashSet;
use std::io::Cursor;

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{QName, ResolveResult};
use quick_xml::{NsReader, Writer, XmlVersion};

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
pub const NS_MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";

pub const NS_A_TRANSITIONAL: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
pub const NS_A_STRICT: &str = "http://purl.oclc.org/ooxml/drawingml/main";

pub const NS_R_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
pub const NS_R_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships";

pub const NS_VML: &str = "urn:schemas-microsoft-com:vml";
pub const NS_VML_EXCEL: &str = "urn:schemas-microsoft-com:office:excel";

/// WordprocessingML revision elements that carry `w:author` / `w:date` (O10).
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

/// Cached Word field instructions that commonly embed author/path metadata in document body text (O5).
const SENSITIVE_FIELD_KEYWORDS: &[&str] =
    &["AUTHOR", "FILENAME", "USERNAME", "USERINITIALS", "SAVEDBY"];

/// Result of a streaming story-part pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransformOutcome {
    /// Zero mutations were needed; caller should copy the original ZIP entry raw.
    Unchanged,
    /// Part was rewritten to these UTF-8 XML bytes.
    Modified(Vec<u8>),
}

// =================================================================================================
// Word story parts (document.xml, header*.xml, footer*.xml, footnotes.xml, endnotes.xml)
// =================================================================================================

#[derive(Clone, Copy, Debug, Default)]
pub struct WordStoryTransformOptions {
    pub strip_comment_anchors: bool,
    pub strip_rsids: bool,
    pub anonymise_tracked_changes: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordStorySignals {
    pub rsid_attr_count: usize,
    pub comment_anchor_count: usize,
    pub tracked_change_count: usize,
    pub deleted_text_count: usize,
    pub sensitive_fields: Vec<String>,
}

/// Scans a Word story part for rsids, comment anchors, tracked changes, deleted text, and cached fields.
pub fn scan_word_story(raw: &[u8]) -> Result<WordStorySignals, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut sig = WordStorySignals::default();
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
                if is_word_ns(&ns) {
                    let local = e.local_name();
                    let local_str = local.as_ref();
                    if matches!(
                        local_str,
                        "commentRangeStart" | "commentRangeEnd" | "commentReference"
                    ) {
                        sig.comment_anchor_count += 1;
                    }
                    if WORD_REVISION_ELEMENTS.contains(&local_str) {
                        sig.tracked_change_count += 1;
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
                    for attr in e.attributes().flatten() {
                        if attr_is_word_rsid(&reader, attr.key) {
                            sig.rsid_attr_count += 1;
                        }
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

/// Streams a Word story part applying requested removals/anonymisations while keeping untouched XML intact.
pub fn transform_word_story(
    raw: &[u8],
    opts: WordStoryTransformOptions,
) -> Result<TransformOutcome, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(xml.len())));
    let mut buf = Vec::new();
    let mut modified = false;
    let mut skip_depth: usize = 0;

    // Buffer a single `<w:r>...</w:r>` run when stripping comment anchors so we can drop a run that
    // contains ONLY `<w:rPr>` + `<w:commentReference/>`, without ever dropping real text runs.
    let mut in_run = false;
    let mut run_depth: usize = 0;
    let mut run_events: Vec<Event<'static>> = Vec::new();
    let mut run_had_comment_ref = false;
    let mut run_has_non_comment_content = false;

    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;

        if matches!(event, Event::Eof) {
            break;
        }

        if skip_depth > 0 {
            match event {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                _ => {}
            }
            continue;
        }

        let is_w = is_word_ns(&ns);

        // Handle `<w:r>` run buffering when stripping comment anchors.
        if opts.strip_comment_anchors && !in_run {
            if let Event::Start(ref e) = event
                && is_w
                && e.local_name().as_ref() == "r"
            {
                in_run = true;
                run_depth = 1;
                run_events.clear();
                run_had_comment_ref = false;
                run_has_non_comment_content = false;
                let (ev, changed) = rewrite_word_element(&reader, e, is_w, false, opts)?;
                if changed {
                    modified = true;
                }
                run_events.push(ev);
                continue;
            }
        } else if in_run {
            match event {
                Event::Start(ref e) => {
                    let local = e.local_name();
                    if is_w && local.as_ref() == "commentReference" {
                        run_had_comment_ref = true;
                        modified = true;
                        skip_depth = 1;
                        continue;
                    }
                    if run_depth == 1 && !(is_w && local.as_ref() == "rPr") {
                        run_has_non_comment_content = true;
                    }
                    run_depth += 1;
                    let (ev, changed) = rewrite_word_element(&reader, e, is_w, false, opts)?;
                    if changed {
                        modified = true;
                    }
                    run_events.push(ev);
                    continue;
                }
                Event::Empty(ref e) => {
                    let local = e.local_name();
                    if is_w && local.as_ref() == "commentReference" {
                        run_had_comment_ref = true;
                        modified = true;
                        continue;
                    }
                    if run_depth == 1 && !(is_w && local.as_ref() == "rPr") {
                        run_has_non_comment_content = true;
                    }
                    let (ev, changed) = rewrite_word_element(&reader, e, is_w, true, opts)?;
                    if changed {
                        modified = true;
                    }
                    run_events.push(ev);
                    continue;
                }
                Event::End(e) => {
                    run_depth -= 1;
                    run_events.push(Event::End(e.into_owned()));
                    if run_depth == 0 {
                        in_run = false;
                        // Drop the whole `<w:r>` only when it held a commentReference and no real content.
                        if !(run_had_comment_ref && !run_has_non_comment_content) {
                            for ev in run_events.drain(..) {
                                writer.write_event(ev).map_err(|_| AppError::Internal)?;
                            }
                        } else {
                            run_events.clear();
                        }
                    }
                    continue;
                }
                other => {
                    run_events.push(other.into_owned());
                    continue;
                }
            }
        }

        match event {
            Event::Start(ref e) => {
                if opts.strip_comment_anchors
                    && is_w
                    && matches!(
                        e.local_name().as_ref(),
                        "commentRangeStart" | "commentRangeEnd" | "commentReference"
                    )
                {
                    modified = true;
                    skip_depth = 1;
                    continue;
                }
                let (ev, changed) = rewrite_word_element(&reader, e, is_w, false, opts)?;
                if changed {
                    modified = true;
                }
                writer.write_event(ev).map_err(|_| AppError::Internal)?;
            }
            Event::Empty(ref e) => {
                if opts.strip_comment_anchors
                    && is_w
                    && matches!(
                        e.local_name().as_ref(),
                        "commentRangeStart" | "commentRangeEnd" | "commentReference"
                    )
                {
                    modified = true;
                    continue;
                }
                let (ev, changed) = rewrite_word_element(&reader, e, is_w, true, opts)?;
                if changed {
                    modified = true;
                }
                writer.write_event(ev).map_err(|_| AppError::Internal)?;
            }
            other => {
                writer.write_event(other).map_err(|_| AppError::Internal)?;
            }
        }
    }

    if !modified {
        Ok(TransformOutcome::Unchanged)
    } else {
        Ok(TransformOutcome::Modified(writer.into_inner().into_inner()))
    }
}

/// Streams a Word XML part through `NsReader -> Writer` with zero edits (exposed for byte-identity property tests).
#[cfg(test)]
pub fn stream_noop_round_trip(raw: &[u8]) -> Result<Vec<u8>, AppError> {
    let mut reader = NsReader::from_reader(raw);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(raw.len())));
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

fn rewrite_word_element(
    reader: &NsReader<&[u8]>,
    e: &BytesStart<'_>,
    is_w: bool,
    is_empty: bool,
    opts: WordStoryTransformOptions,
) -> Result<(Event<'static>, bool), AppError> {
    let is_rev = is_w
        && opts.anonymise_tracked_changes
        && WORD_REVISION_ELEMENTS.contains(&e.local_name().as_ref());

    if !opts.strip_rsids && !is_rev {
        let ev = if is_empty {
            Event::Empty(e.to_owned())
        } else {
            Event::Start(e.to_owned())
        };
        return Ok((ev, false));
    }

    let mut needs_rewrite = false;
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        if (opts.strip_rsids && attr_is_word_rsid(reader, attr.key))
            || (is_rev
                && (attr_is_word_local(reader, attr.key, "author")
                    || attr_is_word_local(reader, attr.key, "date")
                    || attr_is_w16du_date_utc(reader, attr.key)))
        {
            needs_rewrite = true;
            break;
        }
    }
    if !needs_rewrite {
        let ev = if is_empty {
            Event::Empty(e.to_owned())
        } else {
            Event::Start(e.to_owned())
        };
        return Ok((ev, false));
    }

    let mut rebuilt = BytesStart::new(e.name().as_ref().to_owned());
    for attr in e.attributes() {
        let attr = attr.map_err(|_| AppError::MalformedPackage)?;
        if opts.strip_rsids && attr_is_word_rsid(reader, attr.key) {
            continue;
        }
        if is_rev
            && (attr_is_word_local(reader, attr.key, "date")
                || attr_is_w16du_date_utc(reader, attr.key))
        {
            continue;
        }
        if is_rev && attr_is_word_local(reader, attr.key, "author") {
            rebuilt.push_attribute((attr.key.as_ref(), "Author"));
            continue;
        }
        rebuilt.push_attribute(attr);
    }
    let ev = if is_empty {
        Event::Empty(rebuilt)
    } else {
        Event::Start(rebuilt)
    };
    Ok((ev, true))
}

// =================================================================================================
// Word settings.xml (w:rsids, w14:docId, w15:docId)
// =================================================================================================

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WordSettingsSignals {
    pub has_rsids: bool,
    pub has_doc_id: bool,
}

pub fn scan_word_settings(raw: &[u8]) -> Result<WordSettingsSignals, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut buf = Vec::new();
    let mut sig = WordSettingsSignals::default();
    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                if is_word_ns(&ns) && e.local_name().as_ref() == "rsids" {
                    sig.has_rsids = true;
                }
                if is_doc_id_elem(&ns, e.local_name().as_ref()) {
                    sig.has_doc_id = true;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(sig)
}

pub fn transform_word_settings(
    raw: &[u8],
    strip_rsids: bool,
    strip_doc_ids: bool,
) -> Result<TransformOutcome, AppError> {
    if !strip_rsids && !strip_doc_ids {
        return Ok(TransformOutcome::Unchanged);
    }
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(xml.len())));
    let mut buf = Vec::new();
    let mut modified = false;
    let mut skip_depth: usize = 0;

    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        if matches!(event, Event::Eof) {
            break;
        }
        if skip_depth > 0 {
            match event {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(ref e) => {
                let drop_this =
                    (strip_rsids && is_word_ns(&ns) && e.local_name().as_ref() == "rsids")
                        || (strip_doc_ids && is_doc_id_elem(&ns, e.local_name().as_ref()));
                if drop_this {
                    modified = true;
                    skip_depth = 1;
                    continue;
                }
                writer.write_event(event).map_err(|_| AppError::Internal)?;
            }
            Event::Empty(ref e) => {
                let drop_this =
                    (strip_rsids && is_word_ns(&ns) && e.local_name().as_ref() == "rsids")
                        || (strip_doc_ids && is_doc_id_elem(&ns, e.local_name().as_ref()));
                if drop_this {
                    modified = true;
                    continue;
                }
                writer.write_event(event).map_err(|_| AppError::Internal)?;
            }
            other => {
                writer.write_event(other).map_err(|_| AppError::Internal)?;
            }
        }
    }
    if !modified {
        Ok(TransformOutcome::Unchanged)
    } else {
        Ok(TransformOutcome::Modified(writer.into_inner().into_inner()))
    }
}

// =================================================================================================
// Excel workbook.xml (x15ac:absPath & hidden sheets), sheet*.xml (<legacyDrawing>), vmlDrawing*.vml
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
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == "url"
                            && let Ok(v) = attr.normalized_value(XmlVersion::Explicit1_0)
                        {
                            sig.abs_path = Some(v.into_owned());
                        }
                    }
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

/// Removes `<x15ac:absPath .../>` from `xl/workbook.xml`. If wrapped in an `<mc:AlternateContent>`
/// whose sole content is `<mc:Choice Requires="x15ac"><x15ac:absPath .../></mc:Choice>`, drops the
/// empty `<mc:AlternateContent>` wrapper cleanly as well.
pub fn transform_excel_workbook(
    raw: &[u8],
    strip_abs_path: bool,
) -> Result<TransformOutcome, AppError> {
    if !strip_abs_path {
        return Ok(TransformOutcome::Unchanged);
    }
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(xml.len())));
    let mut buf = Vec::new();
    let mut modified = false;
    let mut skip_depth: usize = 0;

    let mut in_mc = false;
    let mut mc_depth: usize = 0;
    let mut mc_events: Vec<Event<'static>> = Vec::new();
    let mut mc_had_abs_path = false;
    let mut mc_has_other_elements = false;

    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        if matches!(event, Event::Eof) {
            break;
        }
        if skip_depth > 0 {
            match event {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                _ => {}
            }
            continue;
        }

        if !in_mc {
            if let Event::Start(ref e) = event
                && matches_ns(&ns, NS_MC)
                && e.local_name().as_ref() == "AlternateContent"
            {
                in_mc = true;
                mc_depth = 1;
                mc_events.clear();
                mc_had_abs_path = false;
                mc_has_other_elements = false;
                mc_events.push(Event::Start(e.to_owned()));
                continue;
            }
        } else {
            match event {
                Event::Start(ref e) => {
                    if matches_ns(&ns, NS_X15AC) && e.local_name().as_ref() == "absPath" {
                        mc_had_abs_path = true;
                        modified = true;
                        skip_depth = 1;
                        continue;
                    }
                    if !(matches_ns(&ns, NS_MC)
                        && matches!(e.local_name().as_ref(), "Choice" | "Fallback"))
                    {
                        mc_has_other_elements = true;
                    }
                    mc_depth += 1;
                    mc_events.push(Event::Start(e.to_owned()));
                    continue;
                }
                Event::Empty(ref e) => {
                    if matches_ns(&ns, NS_X15AC) && e.local_name().as_ref() == "absPath" {
                        mc_had_abs_path = true;
                        modified = true;
                        continue;
                    }
                    if !(matches_ns(&ns, NS_MC)
                        && matches!(e.local_name().as_ref(), "Choice" | "Fallback"))
                    {
                        mc_has_other_elements = true;
                    }
                    mc_events.push(Event::Empty(e.to_owned()));
                    continue;
                }
                Event::End(e) => {
                    mc_depth -= 1;
                    mc_events.push(Event::End(e.into_owned()));
                    if mc_depth == 0 {
                        in_mc = false;
                        if !(mc_had_abs_path && !mc_has_other_elements) {
                            for ev in mc_events.drain(..) {
                                writer.write_event(ev).map_err(|_| AppError::Internal)?;
                            }
                        } else {
                            mc_events.clear();
                        }
                    }
                    continue;
                }
                other => {
                    mc_events.push(other.into_owned());
                    continue;
                }
            }
        }

        match event {
            Event::Start(ref e)
                if matches_ns(&ns, NS_X15AC) && e.local_name().as_ref() == "absPath" =>
            {
                modified = true;
                skip_depth = 1;
            }
            Event::Empty(ref e)
                if matches_ns(&ns, NS_X15AC) && e.local_name().as_ref() == "absPath" =>
            {
                modified = true;
            }
            other => {
                writer.write_event(other).map_err(|_| AppError::Internal)?;
            }
        }
    }

    if !modified {
        Ok(TransformOutcome::Unchanged)
    } else {
        Ok(TransformOutcome::Modified(writer.into_inner().into_inner()))
    }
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
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(xml.len())));
    let mut buf = Vec::new();
    let mut modified = false;
    let mut skip_depth: usize = 0;

    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        if matches!(event, Event::Eof) {
            break;
        }
        if skip_depth > 0 {
            match event {
                Event::Start(_) => skip_depth += 1,
                Event::End(_) => skip_depth -= 1,
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(ref e) | Event::Empty(ref e)
                if is_spreadsheet_ns(&ns) && e.local_name().as_ref() == "legacyDrawing" =>
            {
                let rid = extract_rel_id(&reader, e)?;
                if rid.is_some_and(|id| remove_rids.contains(&id)) {
                    modified = true;
                    if matches!(event, Event::Start(_)) {
                        skip_depth = 1;
                    }
                    continue;
                }
                writer.write_event(event).map_err(|_| AppError::Internal)?;
            }
            other => {
                writer.write_event(other).map_err(|_| AppError::Internal)?;
            }
        }
    }

    if !modified {
        Ok(TransformOutcome::Unchanged)
    } else {
        Ok(TransformOutcome::Modified(writer.into_inner().into_inner()))
    }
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

/// Inspects an Excel VML drawing (`xl/drawings/vmlDrawing*.vml`) and strips only `<v:shape>` elements
/// representing legacy notes (`<x:ClientData ObjectType="Note">`), preserving form controls (O9).
pub fn strip_excel_vml_notes(raw: &[u8]) -> Result<VmlStripOutcome, AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(xml.len())));
    let mut buf = Vec::new();

    let mut note_shapes = 0usize;
    let mut other_shapes = 0usize;

    let mut in_shape = false;
    let mut shape_depth: usize = 0;
    let mut shape_events: Vec<Event<'static>> = Vec::new();
    let mut shape_is_note = false;
    let mut shape_type_is_202 = false;
    let mut shape_has_non_note_client = false;

    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        if matches!(event, Event::Eof) {
            break;
        }

        if !in_shape {
            match event {
                Event::Start(ref e) if is_vml_shape(&ns, e.local_name().as_ref()) => {
                    in_shape = true;
                    shape_depth = 1;
                    shape_events.clear();
                    shape_is_note = false;
                    shape_has_non_note_client = false;
                    shape_type_is_202 = e.attributes().flatten().any(|a| {
                        a.key.as_ref() == "type"
                            && a.normalized_value(XmlVersion::Explicit1_0)
                                .ok()
                                .is_some_and(|v| v.contains("_x0000_t202"))
                    });
                    shape_events.push(Event::Start(e.to_owned()));
                }
                Event::Empty(ref e) if is_vml_shape(&ns, e.local_name().as_ref()) => {
                    other_shapes += 1;
                    writer.write_event(event).map_err(|_| AppError::Internal)?;
                }
                other => {
                    writer.write_event(other).map_err(|_| AppError::Internal)?;
                }
            }
        } else {
            match event {
                Event::Start(ref e) => {
                    if is_excel_client_data(&ns, e.local_name().as_ref()) {
                        classify_client_data(e, &mut shape_is_note, &mut shape_has_non_note_client);
                    }
                    shape_depth += 1;
                    shape_events.push(Event::Start(e.to_owned()));
                }
                Event::Empty(ref e) => {
                    if is_excel_client_data(&ns, e.local_name().as_ref()) {
                        classify_client_data(e, &mut shape_is_note, &mut shape_has_non_note_client);
                    }
                    shape_events.push(Event::Empty(e.to_owned()));
                }
                Event::End(e) => {
                    shape_depth -= 1;
                    shape_events.push(Event::End(e.into_owned()));
                    if shape_depth == 0 {
                        in_shape = false;
                        let is_note =
                            shape_is_note || (shape_type_is_202 && !shape_has_non_note_client);
                        if is_note {
                            note_shapes += 1;
                            shape_events.clear();
                        } else {
                            other_shapes += 1;
                            for ev in shape_events.drain(..) {
                                writer.write_event(ev).map_err(|_| AppError::Internal)?;
                            }
                        }
                    }
                }
                other => {
                    shape_events.push(other.into_owned());
                }
            }
        }
    }

    if note_shapes == 0 {
        Ok(VmlStripOutcome::NoNotes)
    } else if other_shapes == 0 {
        Ok(VmlStripOutcome::RemoveEntirePart)
    } else {
        Ok(VmlStripOutcome::StripNotesKeepPart(
            writer.into_inner().into_inner(),
        ))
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

fn is_drawing_ns(res: &ResolveResult<'_>) -> bool {
    matches_ns(res, NS_A_TRANSITIONAL) || matches_ns(res, NS_A_STRICT)
}

fn is_doc_id_elem(ns: &ResolveResult<'_>, local: &str) -> bool {
    local == "docId" && (matches_ns(ns, NS_W14) || matches_ns(ns, NS_W15))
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

    #[test]
    fn streaming_noop_is_byte_identical() {
        let doc = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p w:rsidR="00AA11BB"><w:r><w:t>Hello &amp; world</w:t></w:r></w:p></w:body></w:document>"#;
        let round = stream_noop_round_trip(doc).unwrap();
        assert_eq!(round, doc);

        let res = transform_word_story(doc, WordStoryTransformOptions::default()).unwrap();
        assert_eq!(res, TransformOutcome::Unchanged);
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

        let sig = scan_word_story(doc).unwrap();
        assert_eq!(sig.rsid_attr_count, 3);
        assert_eq!(sig.comment_anchor_count, 3);
        assert_eq!(sig.tracked_change_count, 2);
        assert_eq!(sig.deleted_text_count, 1);

        let TransformOutcome::Modified(out) = transform_word_story(
            doc,
            WordStoryTransformOptions {
                strip_comment_anchors: true,
                strip_rsids: true,
                anonymise_tracked_changes: true,
            },
        )
        .unwrap() else {
            panic!("expected Modified");
        };
        let text = std::str::from_utf8(&out).unwrap();
        assert!(text.contains("Visible text"));
        assert!(text.contains(" added"));
        assert!(!text.contains("commentRangeStart"));
        assert!(!text.contains("commentRangeEnd"));
        assert!(!text.contains("commentReference"));
        assert!(!text.contains("rsid"));
        assert!(!text.contains("Alex Mercer"));
        assert!(!text.contains("2026-12-01T10:00:00Z"));
        assert!(text.contains("w:author=\"Author\""));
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
}
