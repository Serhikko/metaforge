//! OPC relationship-type discovery & URI/part-path resolution (ADR-011, O1, O12).
//!
//! Parts are discovered by walking `/_rels/.rels` and part `.rels` by relationship type URI
//! (supporting both Transitional `http://schemas.openxmlformats.org/...` and Strict
//! `http://purl.oclc.org/ooxml/...` families, plus Microsoft extension URIs such as modern PowerPoint
//! `2018/10/relationships/comments` and `authors`).

use serde::Serialize;

use crate::engines::ooxml::container::{ValidatedContainer, ValidatedEntry};

// ---------- Standard & Microsoft Extension Relationship Type URIs ----------

pub const REL_OFFICE_DOCUMENT_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";
pub const REL_OFFICE_DOCUMENT_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/officeDocument";

pub const REL_CORE_PROPERTIES: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties";
/// Core-properties relationship type of ECMA-376 1st edition (ISO/IEC 29500-1 15.2.12.1), still
/// written by some tools; compared case-insensitively because it appears as both
/// `officeDocument` and `officedocument`.
pub const REL_CORE_PROPERTIES_OFFICE_DOCUMENT: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/metadata/core-properties";

/// True for either core-properties relationship type.
pub fn is_core_properties_rel(rel_type: &str) -> bool {
    rel_type == REL_CORE_PROPERTIES
        || rel_type.eq_ignore_ascii_case(REL_CORE_PROPERTIES_OFFICE_DOCUMENT)
}
pub const REL_EXTENDED_PROPERTIES_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties";
pub const REL_EXTENDED_PROPERTIES_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/extended-properties";
pub const REL_CUSTOM_PROPERTIES_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/custom-properties";
pub const REL_CUSTOM_PROPERTIES_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/custom-properties";
pub const REL_THUMBNAIL: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail";
pub const REL_DIGITAL_SIGNATURE_ORIGIN: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships/digital-signature/origin";

// Word / Excel / PowerPoint comments & authors (legacy + modern Microsoft 365)
pub const REL_COMMENTS_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments";
pub const REL_COMMENTS_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/comments";
pub const REL_COMMENTS_EXTENDED: &str =
    "http://schemas.microsoft.com/office/2011/relationships/commentsExtended";
pub const REL_COMMENTS_IDS: &str =
    "http://schemas.microsoft.com/office/2016/09/relationships/commentsIds";
pub const REL_COMMENTS_EXTENSIBLE: &str =
    "http://schemas.microsoft.com/office/2018/08/relationships/commentsExtensible";
pub const REL_PEOPLE: &str = "http://schemas.microsoft.com/office/2011/relationships/people";
pub const REL_THREADED_COMMENTS: &str =
    "http://schemas.microsoft.com/office/2017/10/relationships/threadedComment";
pub const REL_PERSONS: &str = "http://schemas.microsoft.com/office/2017/10/relationships/person";
pub const REL_PPT_COMMENT_AUTHORS_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/commentAuthors";
pub const REL_PPT_COMMENT_AUTHORS_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/commentAuthors";
pub const REL_PPT_MODERN_COMMENTS: &str =
    "http://schemas.microsoft.com/office/2018/10/relationships/comments";
pub const REL_PPT_MODERN_AUTHORS: &str =
    "http://schemas.microsoft.com/office/2018/10/relationships/authors";

// Word / Excel / PowerPoint structural & detection parts
pub const REL_SETTINGS_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings";
pub const REL_SETTINGS_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/settings";
pub const REL_HEADER_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header";
pub const REL_HEADER_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/header";
pub const REL_FOOTER_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer";
pub const REL_FOOTER_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/footer";
pub const REL_FOOTNOTES_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes";
pub const REL_FOOTNOTES_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/footnotes";
pub const REL_ENDNOTES_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/endnotes";
pub const REL_ENDNOTES_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/endnotes";
pub const REL_WORKSHEET_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet";
pub const REL_WORKSHEET_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/worksheet";
pub const REL_VML_DRAWING_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/vmlDrawing";
pub const REL_VML_DRAWING_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/vmlDrawing";
pub const REL_SLIDE_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide";
pub const REL_SLIDE_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships/slide";
pub const REL_NOTES_SLIDE_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide";
pub const REL_NOTES_SLIDE_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/notesSlide";
pub const REL_CUSTOM_XML_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml";
pub const REL_CUSTOM_XML_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/customXml";
pub const REL_CUSTOM_XML_PROPS_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps";
pub const REL_CUSTOM_XML_PROPS_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/customXmlProps";
pub const REL_PRINTER_SETTINGS_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/printerSettings";
pub const REL_PRINTER_SETTINGS_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/printerSettings";
pub const REL_PIVOT_CACHE_DEF_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/pivotCacheDefinition";
pub const REL_PIVOT_CACHE_DEF_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/pivotCacheDefinition";
pub const REL_EXTERNAL_LINK_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/externalLink";
pub const REL_EXTERNAL_LINK_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/externalLink";
pub const REL_EMBEDDED_PACKAGE_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/package";
pub const REL_EMBEDDED_PACKAGE_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/package";
pub const REL_OLE_OBJECT_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject";
pub const REL_OLE_OBJECT_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/oleObject";
pub const REL_VBA_PROJECT: &str =
    "http://schemas.microsoft.com/office/2006/relationships/vbaProject";
pub const REL_LABEL_INFO: &str =
    "http://schemas.microsoft.com/office/2020/02/relationships/classificationlabels";
/// Where Office writes a document's sensitivity label part (matched without regard to case).
pub const LABEL_INFO_PART: &str = "docMetadata/LabelInfo.xml";
pub const REL_ATTACHED_TEMPLATE_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/attachedTemplate";
pub const REL_ATTACHED_TEMPLATE_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/attachedTemplate";

// ---------- Main-Part Content Types (O12) ----------

pub const CT_DOCX: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
pub const CT_DOCM: &str = "application/vnd.ms-word.document.macroEnabled.main+xml";
pub const CT_DOTX: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml";
pub const CT_DOTM: &str = "application/vnd.ms-word.template.macroEnabledTemplate.main+xml";

pub const CT_XLSX: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml";
pub const CT_XLSM: &str = "application/vnd.ms-excel.sheet.macroEnabled.main+xml";
pub const CT_XLTX: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.template.main+xml";
pub const CT_XLTM: &str = "application/vnd.ms-excel.template.macroEnabledTemplate.main+xml";
pub const CT_XLSB: &str = "application/vnd.ms-excel.sheet.binary.macroEnabled.main";
/// An Excel add-in (.xlam): a macro-enabled workbook saved to extend Excel.
pub const CT_XLAM: &str = "application/vnd.ms-excel.addin.macroEnabled.main+xml";

pub const CT_PPTX: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml";
pub const CT_PPTM: &str = "application/vnd.ms-powerpoint.presentation.macroEnabled.main+xml";
pub const CT_POTX: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.template.main+xml";
pub const CT_POTM: &str = "application/vnd.ms-powerpoint.template.macroEnabled.main+xml";
pub const CT_PPSX: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.slideshow.main+xml";
pub const CT_PPSM: &str = "application/vnd.ms-powerpoint.slideshow.macroEnabled.main+xml";
/// A PowerPoint add-in (.ppam): a macro-enabled presentation saved to extend PowerPoint.
pub const CT_PPAM: &str = "application/vnd.ms-powerpoint.addin.macroEnabled.main+xml";

/// Classified Office document kind derived from `/_rels/.rels` + `[Content_Types].xml` (O12).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OoxmlKind {
    Docx,
    Xlsx,
    Pptx,
    MacroEnabledDoc,
    MacroEnabledSheet,
    MacroEnabledDeck,
    Template,
    BinaryWorkbook,
    StrictOoxml,
    UnknownOoxml,
}

/// Whether v1 permits editing/cleaning this OOXML package or only inspecting it (O12).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum OoxmlSupport {
    Supported,
    InspectOnly { reason: String },
}

/// The program whose XML a package's main part holds, known by the part's content type: the
/// documents, templates and macro-enabled files of one program share their XML, signed or not, and
/// Strict Open XML keeps Transitional's content types. A binary workbook (.xlsb) holds records, not
/// XML, so it has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OoxmlFamily {
    Word,
    Excel,
    PowerPoint,
}

/// The family of a package whose main part has this content type.
pub fn family_of(main_content_type: Option<&str>) -> Option<OoxmlFamily> {
    let ct = main_content_type?;
    let is_one_of = |types: &[&str]| types.iter().any(|t| ct.eq_ignore_ascii_case(t));
    if is_one_of(&[CT_DOCX, CT_DOCM, CT_DOTX, CT_DOTM]) {
        Some(OoxmlFamily::Word)
    } else if is_one_of(&[CT_XLSX, CT_XLSM, CT_XLTX, CT_XLTM, CT_XLAM]) {
        Some(OoxmlFamily::Excel)
    } else if is_one_of(&[
        CT_PPTX, CT_PPTM, CT_POTX, CT_POTM, CT_PPSX, CT_PPSM, CT_PPAM,
    ]) {
        Some(OoxmlFamily::PowerPoint)
    } else {
        None
    }
}

pub fn classify_main_part(
    rel_type: &str,
    content_type: Option<&str>,
    is_digitally_signed: bool,
) -> (OoxmlKind, OoxmlSupport) {
    if is_digitally_signed {
        let kind = match content_type {
            Some(ct) if ct.eq_ignore_ascii_case(CT_DOCX) => OoxmlKind::Docx,
            Some(ct) if ct.eq_ignore_ascii_case(CT_XLSX) => OoxmlKind::Xlsx,
            Some(ct) if ct.eq_ignore_ascii_case(CT_PPTX) => OoxmlKind::Pptx,
            _ => OoxmlKind::UnknownOoxml,
        };
        return (
            kind,
            OoxmlSupport::InspectOnly {
                reason: "This Office file is digitally signed; editing metadata would invalidate its digital signature."
                    .to_owned(),
            },
        );
    }

    if rel_type == REL_OFFICE_DOCUMENT_STRICT {
        return (
            OoxmlKind::StrictOoxml,
            OoxmlSupport::InspectOnly {
                reason: "This document is saved in the Strict Open XML format. MetaForge can show its metadata but cannot change it yet.".to_owned(),
            },
        );
    }

    let Some(ct) = content_type else {
        return (
            OoxmlKind::UnknownOoxml,
            OoxmlSupport::InspectOnly {
                reason: "MetaForge does not recognise this kind of Office file. It can show its metadata but cannot change it.".to_owned(),
            },
        );
    };

    if ct.eq_ignore_ascii_case(CT_DOCX) {
        (OoxmlKind::Docx, OoxmlSupport::Supported)
    } else if ct.eq_ignore_ascii_case(CT_XLSX) {
        (OoxmlKind::Xlsx, OoxmlSupport::Supported)
    } else if ct.eq_ignore_ascii_case(CT_PPTX) {
        (OoxmlKind::Pptx, OoxmlSupport::Supported)
    } else if ct.eq_ignore_ascii_case(CT_DOCM) {
        (
            OoxmlKind::MacroEnabledDoc,
            OoxmlSupport::InspectOnly {
                reason: "Macro-enabled Word documents (.docm) can be inspected but not changed in this version.".to_owned(),
            },
        )
    } else if ct.eq_ignore_ascii_case(CT_XLSM) || ct.eq_ignore_ascii_case(CT_XLAM) {
        (
            OoxmlKind::MacroEnabledSheet,
            OoxmlSupport::InspectOnly {
                reason: "Macro-enabled Excel workbooks and add-ins (.xlsm, .xlam) can be inspected but not changed in this version.".to_owned(),
            },
        )
    } else if ct.eq_ignore_ascii_case(CT_PPTM)
        || ct.eq_ignore_ascii_case(CT_PPSM)
        || ct.eq_ignore_ascii_case(CT_PPAM)
    {
        (
            OoxmlKind::MacroEnabledDeck,
            OoxmlSupport::InspectOnly {
                reason:
                    "Macro-enabled PowerPoint presentations and add-ins (.pptm, .ppsm, .ppam) can be inspected but not changed in this version."
                        .to_owned(),
            },
        )
    } else if ct.eq_ignore_ascii_case(CT_DOTX)
        || ct.eq_ignore_ascii_case(CT_DOTM)
        || ct.eq_ignore_ascii_case(CT_XLTX)
        || ct.eq_ignore_ascii_case(CT_XLTM)
        || ct.eq_ignore_ascii_case(CT_POTX)
        || ct.eq_ignore_ascii_case(CT_POTM)
        || ct.eq_ignore_ascii_case(CT_PPSX)
    {
        (
            OoxmlKind::Template,
            OoxmlSupport::InspectOnly {
                reason: "Office templates and slide shows (.dotx, .dotm, .xltx, .xltm, .potx, .potm, .ppsx) can be inspected but not changed in this version."
                    .to_owned(),
            },
        )
    } else if ct.eq_ignore_ascii_case(CT_XLSB) {
        (
            OoxmlKind::BinaryWorkbook,
            OoxmlSupport::InspectOnly {
                reason: "Binary Excel workbooks (.xlsb) can be inspected but not changed in this version.".to_owned(),
            },
        )
    } else {
        (
            OoxmlKind::UnknownOoxml,
            OoxmlSupport::InspectOnly {
                reason:
                    "This kind of Office file can be inspected but not changed in this version."
                        .to_owned(),
            },
        )
    }
}

pub fn is_comment_or_author_rel(rel_type: &str) -> bool {
    matches!(
        rel_type,
        REL_COMMENTS_TRANSITIONAL
            | REL_COMMENTS_STRICT
            | REL_COMMENTS_EXTENDED
            | REL_COMMENTS_IDS
            | REL_COMMENTS_EXTENSIBLE
            | REL_PEOPLE
            | REL_THREADED_COMMENTS
            | REL_PERSONS
            | REL_PPT_COMMENT_AUTHORS_TRANSITIONAL
            | REL_PPT_COMMENT_AUTHORS_STRICT
            | REL_PPT_MODERN_COMMENTS
            | REL_PPT_MODERN_AUTHORS
    )
}

/// The parts of a shared workbook's change history (Excel's legacy Track Changes): the revision headers,
/// each revision log, and the list of the people sharing the workbook.
pub fn is_excel_change_history_rel(rel_type: &str) -> bool {
    matches!(
        rel_type,
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/revisionHeaders"
            | "http://schemas.openxmlformats.org/officeDocument/2006/relationships/revisionLog"
            | "http://schemas.openxmlformats.org/officeDocument/2006/relationships/usernames"
            | "http://purl.oclc.org/ooxml/officeDocument/relationships/revisionHeaders"
            | "http://purl.oclc.org/ooxml/officeDocument/relationships/revisionLog"
            | "http://purl.oclc.org/ooxml/officeDocument/relationships/usernames"
    )
}

pub fn is_word_story_rel(rel_type: &str) -> bool {
    matches!(
        rel_type,
        REL_HEADER_TRANSITIONAL
            | REL_HEADER_STRICT
            | REL_FOOTER_TRANSITIONAL
            | REL_FOOTER_STRICT
            | REL_FOOTNOTES_TRANSITIONAL
            | REL_FOOTNOTES_STRICT
            | REL_ENDNOTES_TRANSITIONAL
            | REL_ENDNOTES_STRICT
    )
}

/// Computes the OPC `.rels` path for a given source part (`""` -> `"_rels/.rels"`,
/// `"word/document.xml"` -> `"word/_rels/document.xml.rels"`).
pub fn rels_path_for(part: &str) -> String {
    if part.is_empty() {
        return "_rels/.rels".to_owned();
    }
    match part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part}.rels"),
    }
}

/// Resolves a relative or root-relative OPC relationship `Target` against `source_part`
/// (e.g. `source = "xl/worksheets/sheet1.xml"`, `target = "../comments1.xml"` -> `"xl/comments1.xml"`).
/// Returns `None` if resolution escapes above package root (`..` past root).
///
/// Targets are URIs, so after `.`/`..` resolution each target segment is percent-decoded into the
/// UTF-8 text a ZIP item name stores (`../comments/%D0%BA.xml` resolves to `ppt/comments/к.xml`).
pub fn resolve_target(source_part: &str, target: &str) -> Option<String> {
    resolve_target_with(source_part, target, true)
}

/// Like [`resolve_target`], but keeps every target segment exactly as written (no
/// percent-decoding). Some packaging libraries store the encoded form (`my%20logo.png`) as the ZIP
/// item name.
pub fn resolve_target_raw(source_part: &str, target: &str) -> Option<String> {
    resolve_target_with(source_part, target, false)
}

/// The archive entry a relationship `target` of `source_part` points at: the percent-decoded name
/// first, then the name exactly as written. `None` when neither exists (or the target escapes the
/// package root).
pub fn find_target_entry<'v>(
    validated: &'v ValidatedContainer,
    source_part: &str,
    target: &str,
) -> Option<&'v ValidatedEntry> {
    let decoded = resolve_target(source_part, target)?;
    if let Some(entry) = validated.find_entry(&decoded) {
        return Some(entry);
    }
    let raw = resolve_target_raw(source_part, target)?;
    if raw == decoded {
        None
    } else {
        validated.find_entry(&raw)
    }
}

/// The archive entry an OPC part name (a `[Content_Types].xml` `PartName`, with or without the
/// leading `/`) names, resolved like relationship targets: the percent-decoded name first, then
/// the name exactly as written.
pub fn find_part_entry<'v>(
    validated: &'v ValidatedContainer,
    part_name: &str,
) -> Option<&'v ValidatedEntry> {
    let written = part_name.trim_start_matches('/');
    let decoded = percent_decode_path(written);
    if let Some(entry) = validated.find_entry(&decoded) {
        return Some(entry);
    }
    if decoded == written {
        None
    } else {
        validated.find_entry(written)
    }
}

fn resolve_target_with(source_part: &str, target: &str, decode: bool) -> Option<String> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    // Strip fragment if any (`#...`).
    let target = target.split('#').next().unwrap_or(target);
    let mut stack: Vec<String> = Vec::new();
    if let Some(abs) = target.strip_prefix('/') {
        for seg in abs.split('/') {
            apply_segment(&mut stack, seg, decode)?;
        }
    } else {
        if let Some((dir, _)) = source_part.rsplit_once('/') {
            for seg in dir.split('/') {
                if !seg.is_empty() {
                    stack.push(seg.to_owned());
                }
            }
        }
        for seg in target.split('/') {
            apply_segment(&mut stack, seg, decode)?;
        }
    }
    if stack.is_empty() {
        None
    } else {
        Some(stack.join("/"))
    }
}

fn apply_segment(stack: &mut Vec<String>, seg: &str, decode: bool) -> Option<()> {
    match seg {
        "" | "." => Some(()),
        ".." => {
            stack.pop()?;
            Some(())
        }
        other if decode => {
            stack.push(percent_decode_segment(other));
            Some(())
        }
        other => {
            stack.push(other.to_owned());
            Some(())
        }
    }
}

/// Percent-decodes an OPC part name such as a `[Content_Types].xml` `PartName`
/// (`/ppt/comments/%D0%BA.xml` -> `/ppt/comments/к.xml`), one segment at a time.
pub fn percent_decode_path(path: &str) -> String {
    if !path.contains('%') {
        return path.to_owned();
    }
    path.split('/')
        .map(percent_decode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// Decodes `%XX` escapes in one path segment. A malformed escape, an escaped `/` or `\`, or bytes
/// that do not form UTF-8 leave the segment exactly as written (it then simply matches no entry).
fn percent_decode_segment(seg: &str) -> String {
    if !seg.contains('%') {
        return seg.to_owned();
    }
    let bytes = seg.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let decoded = match (bytes.get(i + 1), bytes.get(i + 2)) {
                (Some(h), Some(l)) if h.is_ascii_hexdigit() && l.is_ascii_hexdigit() => {
                    let hex = [*h, *l];
                    std::str::from_utf8(&hex)
                        .ok()
                        .and_then(|s| u8::from_str_radix(s, 16).ok())
                }
                _ => None,
            };
            match decoded {
                Some(b) if b != b'/' && b != b'\\' => {
                    out.push(b);
                    i += 3;
                    continue;
                }
                _ => return seg.to_owned(),
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| seg.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_opc_targets_and_rejects_root_escape() {
        assert_eq!(rels_path_for(""), "_rels/.rels");
        assert_eq!(
            rels_path_for("word/document.xml"),
            "word/_rels/document.xml.rels"
        );
        assert_eq!(
            resolve_target("xl/worksheets/sheet1.xml", "../comments1.xml").as_deref(),
            Some("xl/comments1.xml")
        );
        assert_eq!(
            resolve_target("word/document.xml", "/docProps/core.xml").as_deref(),
            Some("docProps/core.xml")
        );
        assert_eq!(
            resolve_target("word/document.xml", "../../escape.xml"),
            None
        );
    }

    #[test]
    fn percent_decodes_targets_and_part_names() {
        assert_eq!(
            resolve_target("ppt/slides/slide1.xml", "../comments/%D0%BA.xml").as_deref(),
            Some("ppt/comments/\u{43a}.xml")
        );
        assert_eq!(
            resolve_target("word/document.xml", "media/a%20b.png").as_deref(),
            Some("word/media/a b.png")
        );
        // Escaped separators and malformed escapes are left alone.
        assert_eq!(
            resolve_target("word/document.xml", "a%2Fb.xml").as_deref(),
            Some("word/a%2Fb.xml")
        );
        assert_eq!(
            resolve_target("word/document.xml", "a%zz.xml").as_deref(),
            Some("word/a%zz.xml")
        );
        assert_eq!(
            percent_decode_path("/ppt/comments/%D0%BA.xml"),
            "/ppt/comments/\u{43a}.xml"
        );
    }

    #[test]
    fn raw_target_forms_keep_the_name_as_written() {
        assert_eq!(
            resolve_target_raw("word/document.xml", "media/a%20b.png").as_deref(),
            Some("word/media/a%20b.png")
        );
        assert_eq!(
            resolve_target_raw("word/document.xml", "../../escape.xml"),
            None
        );
        assert!(is_core_properties_rel(REL_CORE_PROPERTIES));
        assert!(is_core_properties_rel(
            "http://schemas.openxmlformats.org/officedocument/2006/relationships/metadata/core-properties"
        ));
        assert!(!is_core_properties_rel(
            REL_EXTENDED_PROPERTIES_TRANSITIONAL
        ));
    }

    #[test]
    fn classifies_supported_vs_inspect_only_packages() {
        assert_eq!(
            classify_main_part(REL_OFFICE_DOCUMENT_TRANSITIONAL, Some(CT_DOCX), false),
            (OoxmlKind::Docx, OoxmlSupport::Supported)
        );
        assert_eq!(
            classify_main_part(REL_OFFICE_DOCUMENT_TRANSITIONAL, Some(CT_XLSX), false),
            (OoxmlKind::Xlsx, OoxmlSupport::Supported)
        );
        assert_eq!(
            classify_main_part(REL_OFFICE_DOCUMENT_TRANSITIONAL, Some(CT_PPTX), false),
            (OoxmlKind::Pptx, OoxmlSupport::Supported)
        );
        assert!(matches!(
            classify_main_part(REL_OFFICE_DOCUMENT_STRICT, Some(CT_DOCX), false).1,
            OoxmlSupport::InspectOnly { .. }
        ));
        assert!(matches!(
            classify_main_part(REL_OFFICE_DOCUMENT_TRANSITIONAL, Some(CT_DOCM), false).1,
            OoxmlSupport::InspectOnly { .. }
        ));
        assert!(matches!(
            classify_main_part(REL_OFFICE_DOCUMENT_TRANSITIONAL, Some(CT_DOCX), true).1,
            OoxmlSupport::InspectOnly { .. }
        ));
    }

    #[test]
    fn add_ins_are_macro_enabled_files_of_their_program() {
        // An add-in is a macro-enabled workbook or presentation, so it gets its program's scans and
        // Coverage list, and is only inspected.
        assert_eq!(family_of(Some(CT_XLAM)), Some(OoxmlFamily::Excel));
        assert_eq!(family_of(Some(CT_PPAM)), Some(OoxmlFamily::PowerPoint));
        for (ct, kind) in [
            (CT_XLAM, OoxmlKind::MacroEnabledSheet),
            (CT_PPAM, OoxmlKind::MacroEnabledDeck),
        ] {
            let (found, support) =
                classify_main_part(REL_OFFICE_DOCUMENT_TRANSITIONAL, Some(ct), false);
            assert_eq!(found, kind);
            let OoxmlSupport::InspectOnly { reason } = support else {
                panic!("{ct} is changed");
            };
            assert!(reason.contains("add-ins"), "{reason}");
        }
        // Every template's reason names its extension.
        for ct in [
            CT_DOTX, CT_DOTM, CT_XLTX, CT_XLTM, CT_POTX, CT_POTM, CT_PPSX,
        ] {
            let (kind, support) =
                classify_main_part(REL_OFFICE_DOCUMENT_TRANSITIONAL, Some(ct), false);
            assert_eq!(kind, OoxmlKind::Template);
            let OoxmlSupport::InspectOnly { reason } = support else {
                panic!("{ct} is changed");
            };
            for extension in [
                ".dotx", ".dotm", ".xltx", ".xltm", ".potx", ".potm", ".ppsx",
            ] {
                assert!(reason.contains(extension), "{extension}: {reason}");
            }
        }
    }
}
