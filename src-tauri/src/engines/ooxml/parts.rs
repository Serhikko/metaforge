//! OPC relationship-type discovery & URI/part-path resolution (ADR-011, O1, O12).
//!
//! Parts are discovered by walking `/_rels/.rels` and part `.rels` by relationship type URI
//! (supporting both Transitional `http://schemas.openxmlformats.org/...` and Strict
//! `http://purl.oclc.org/ooxml/...` families, plus Microsoft extension URIs such as modern PowerPoint
//! `2018/10/relationships/comments` and `authors`).

use serde::Serialize;

// ---------- Standard & Microsoft Extension Relationship Type URIs ----------

pub const REL_OFFICE_DOCUMENT_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument";
pub const REL_OFFICE_DOCUMENT_STRICT: &str =
    "http://purl.oclc.org/ooxml/officeDocument/relationships/officeDocument";

pub const REL_CORE_PROPERTIES: &str =
    "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties";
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

pub const CT_PPTX: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml";
pub const CT_PPTM: &str = "application/vnd.ms-powerpoint.presentation.macroEnabled.main+xml";
pub const CT_POTX: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.template.main+xml";
pub const CT_POTM: &str = "application/vnd.ms-powerpoint.template.macroEnabled.main+xml";
pub const CT_PPSX: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.slideshow.main+xml";
pub const CT_PPSM: &str = "application/vnd.ms-powerpoint.slideshow.macroEnabled.main+xml";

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
                reason: "Strict OOXML packages are inspect-only in v1.".to_owned(),
            },
        );
    }

    let Some(ct) = content_type else {
        return (
            OoxmlKind::UnknownOoxml,
            OoxmlSupport::InspectOnly {
                reason: "Unrecognised Office package content type; inspect-only in v1.".to_owned(),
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
                reason: "Macro-enabled Word documents (.docm) are inspect-only in v1.".to_owned(),
            },
        )
    } else if ct.eq_ignore_ascii_case(CT_XLSM) {
        (
            OoxmlKind::MacroEnabledSheet,
            OoxmlSupport::InspectOnly {
                reason: "Macro-enabled Excel workbooks (.xlsm) are inspect-only in v1.".to_owned(),
            },
        )
    } else if ct.eq_ignore_ascii_case(CT_PPTM) || ct.eq_ignore_ascii_case(CT_PPSM) {
        (
            OoxmlKind::MacroEnabledDeck,
            OoxmlSupport::InspectOnly {
                reason:
                    "Macro-enabled PowerPoint presentations (.pptm/.ppsm) are inspect-only in v1."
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
                reason: "Office template and slideshow packages (.dotx/.xltx/.potx/.ppsx) are inspect-only in v1."
                    .to_owned(),
            },
        )
    } else if ct.eq_ignore_ascii_case(CT_XLSB) {
        (
            OoxmlKind::BinaryWorkbook,
            OoxmlSupport::InspectOnly {
                reason: "Binary Excel workbooks (.xlsb) are inspect-only in v1.".to_owned(),
            },
        )
    } else {
        (
            OoxmlKind::UnknownOoxml,
            OoxmlSupport::InspectOnly {
                reason: "Unsupported Office package type; inspect-only in v1.".to_owned(),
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
pub fn resolve_target(source_part: &str, target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    // Strip fragment if any (`#...`).
    let target = target.split('#').next().unwrap_or(target);
    let mut stack: Vec<&str> = Vec::new();
    if let Some(abs) = target.strip_prefix('/') {
        for seg in abs.split('/') {
            apply_segment(&mut stack, seg)?;
        }
    } else {
        if let Some((dir, _)) = source_part.rsplit_once('/') {
            for seg in dir.split('/') {
                if !seg.is_empty() {
                    stack.push(seg);
                }
            }
        }
        for seg in target.split('/') {
            apply_segment(&mut stack, seg)?;
        }
    }
    if stack.is_empty() {
        None
    } else {
        Some(stack.join("/"))
    }
}

fn apply_segment<'a>(stack: &mut Vec<&'a str>, seg: &'a str) -> Option<()> {
    match seg {
        "" | "." => Some(()),
        ".." => {
            stack.pop()?;
            Some(())
        }
        other => {
            stack.push(other);
            Some(())
        }
    }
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
}
