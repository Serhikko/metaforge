//! Broad OOXML privacy & metadata detectors and explicit per-format Coverage Matrix
//! (ADR-013, O4, O5, O10, O11).

use serde::{Deserialize, Serialize};

use super::parts::{OoxmlFamily, OoxmlKind, OoxmlSupport};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrivacySeverity {
    Low,
    Medium,
    High,
}

/// Whether MetaForge can remove this finding in v1 or only detects and reports it (O4, ADR-013).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FindingAction {
    Removable,
    DetectedOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OoxmlFinding {
    pub id: &'static str,
    pub severity: PrivacySeverity,
    pub action: FindingAction,
    pub location: String,
    pub title: String,
    pub explanation: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackedChangesSummary {
    pub revision_count: usize,
    pub deleted_text_count: usize,
    pub parts: Vec<String>,
}

/// Explicit per-format Coverage Matrix shown in UI and README (O4, ADR-013).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OoxmlCoverageMatrix {
    pub format: OoxmlKind,
    pub removed: Vec<&'static str>,
    pub detected_only: Vec<&'static str>,
    pub not_examined: Vec<&'static str>,
}

/// Returns the authoritative v1 Coverage Matrix for a package (O4). A package MetaForge only inspects
/// (macro-enabled, an add-in, a template or slide show, a binary workbook, Strict, or digitally signed,
/// whatever its main part) gets
/// the inspect-only list: nothing is removed from it, what is reported only for its program's documents
/// is reported only for it too, and what they leave unexamined is not examined in it either.
pub fn coverage_matrix_for(
    kind: OoxmlKind,
    family: Option<OoxmlFamily>,
    support: &OoxmlSupport,
) -> OoxmlCoverageMatrix {
    match (support, family) {
        (OoxmlSupport::Supported, Some(family)) => OoxmlCoverageMatrix {
            format: kind,
            removed: removed_from(family),
            detected_only: detected_only_in(family, true),
            not_examined: not_examined_in(family),
        },
        _ => inspect_only_coverage(kind, family),
    }
}

/// The list for a package MetaForge shows but does not change (README: "Removed: nothing in this version").
fn inspect_only_coverage(kind: OoxmlKind, family: Option<OoxmlFamily>) -> OoxmlCoverageMatrix {
    let mut detected_only = vec![
        "Inspect-only in v1 (macro-enabled, add-in, template, slide show, binary .xlsb, Strict OOXML, or digitally signed package): the properties and privacy findings are shown, and nothing is removed",
    ];
    let mut not_examined = Vec::new();
    if let Some(family) = family {
        detected_only.extend(detected_only_in(family, false));
        not_examined.extend(not_examined_in(family));
    }
    not_examined.push("VBA macro streams, binary workbook records, digital signatures");
    OoxmlCoverageMatrix {
        format: kind,
        removed: vec![],
        detected_only,
        not_examined,
    }
}

/// What a clean-up can remove from the documents of `family`.
fn removed_from(family: OoxmlFamily) -> Vec<&'static str> {
    match family {
        OoxmlFamily::Word => vec![
            CORE_PROPERTIES,
            "Extended properties (docProps/app.xml: Company, Manager, Template, HyperlinkBase), and the editing time (TotalTime), which is reset to 0; the program's name and version (Application, AppVersion) stay, as does every other element of app.xml, such as the statistics and TitlesOfParts, which can hold the document's title",
            CUSTOM_PROPERTIES,
            "Embedded thumbnail (docProps/thumbnail.*)",
            "Word comments (comments, commentsExtended, commentsIds, commentsExtensible), people.xml (including presenceInfo), comment anchors anywhere in the document (including text boxes), and pictures used only by comments",
            "Revision session IDs (w:rsid* attributes and w:rsid / w:rsids elements in every Word part the document uses: body, headers, footers, notes, comments, styles, settings, glossary) and document IDs (w14:docId, w15:docId)",
            "SharePoint and document-management customXml parts (preserving bibliography/citations and content controls)",
            "Tracked-change authors and dates in every Word part the document uses, including moves and their range markers, and word/people.xml (only when the owner explicitly chooses to anonymise instead of being blocked)",
            ARCHIVE_AS_OFFICE_STORES_IT,
            UNREFERENCED_FILES,
        ],
        OoxmlFamily::Excel => vec![
            CORE_PROPERTIES,
            "Extended properties (docProps/app.xml: Company, Manager, Template, HyperlinkBase), and the editing time (TotalTime), which is reset to 0; the program's name and version (Application, AppVersion, and fileVersion in xl/workbook.xml) stay, as does every other element of app.xml, such as TitlesOfParts, which lists the sheets (hidden ones too) and named ranges",
            CUSTOM_PROPERTIES,
            "Embedded thumbnail (docProps/thumbnail.*)",
            "Workbook last-saved folder path (x15ac:absPath in xl/workbook.xml)",
            "Document, sheet and window identifiers that a copy keeps from its original (xr:revisionPtr with its documentId in xl/workbook.xml; xr:uid, xr2:uid, xr3:uid and the like on sheets, windows, tables, pivot tables, notes, filters, hyperlinks and data validations, in every SpreadsheetML part the workbook uses)",
            "Legacy notes (comments*.xml, Note shapes in vmlDrawing*.vml keeping form controls, <legacyDrawing>, relationships, overrides, and pictures used only by removed drawings)",
            "Threaded comments (xl/threadedComments/* and xl/persons/*)",
            "SharePoint and document-management customXml parts",
            ARCHIVE_AS_OFFICE_STORES_IT,
            UNREFERENCED_FILES,
        ],
        OoxmlFamily::PowerPoint => vec![
            CORE_PROPERTIES,
            "Extended properties (docProps/app.xml: Company, Manager, Template, HyperlinkBase), and the editing time (TotalTime), which is reset to 0; the program's name and version (Application, AppVersion) stay, as does every other element of app.xml, such as the statistics and TitlesOfParts, which lists the fonts, the theme and the slide titles",
            CUSTOM_PROPERTIES,
            "Embedded slide thumbnail (docProps/thumbnail.*)",
            "Modern and legacy slide comments (ppt/comments/*, ppt/authors.xml, ppt/commentAuthors.xml) with relationships and overrides",
            "SharePoint and document-management customXml parts",
            ARCHIVE_AS_OFFICE_STORES_IT,
            UNREFERENCED_FILES,
        ],
    }
}

/// What MetaForge reports but does not remove in the documents of `family`. `changeable`: the list
/// is for a file MetaForge can change, so it says what stops a clean-up.
fn detected_only_in(family: OoxmlFamily, changeable: bool) -> Vec<&'static str> {
    let labels = if changeable {
        "Sensitivity labels (docMetadata/LabelInfo.xml, MSIP_Label_* custom properties); when a custom property is a label, the other custom properties stay with it"
    } else {
        "Sensitivity labels (docMetadata/LabelInfo.xml, MSIP_Label_* custom properties)"
    };
    match family {
        OoxmlFamily::Word => vec![
            if changeable {
                "Tracked changes and deleted text (w:delText) in any Word part the document uses — blocks clean until accepted/rejected in Word or explicitly overridden"
            } else {
                "Tracked changes and deleted text (w:delText) in any Word part the document uses"
            },
            labels,
            "Bibliography / citation customXml parts and cover-page properties",
            "External relationships (TargetMode=\"External\", including attached templates and UNC/local paths)",
            "Printer settings parts (printerSettings/*.bin)",
            "Cached body fields (AUTHOR, FILENAME, USERNAME, USERINITIALS, SAVEDBY)",
            "Embedded media files (word/media/* — EXIF inside embedded images is not stripped in v1)",
            "Embedded packages / OLE objects (word/embeddings/*, including workbooks behind charts)",
            UNKNOWN_RELATIONSHIPS,
        ],
        OoxmlFamily::Excel => vec![
            "Hidden and veryHidden worksheets",
            "PivotTable caches (xl/pivotCache/*)",
            "External workbook links (xl/externalLinks/*) and TargetMode=\"External\" relationships",
            labels,
            "Printer settings parts, embedded media (xl/media/*), and embedded OLE objects and chart workbooks at any depth",
            if changeable {
                "A shared workbook's change history from legacy Track Changes (xl/revisions/*: who made each change, when, and what the cells held before), which stops Corporate Clean, Fresh Document and the clean-ups of Edit properties other than removing unused files and storing archive dates as Office does, until change tracking is turned off in Excel (which deletes it)"
            } else {
                "A shared workbook's change history from legacy Track Changes (xl/revisions/*: who made each change, when, and what the cells held before)"
            },
            UNKNOWN_RELATIONSHIPS,
        ],
        OoxmlFamily::PowerPoint => vec![
            "Speaker notes (ppt/notesSlides/* containing non-empty text)",
            labels,
            "External relationships (TargetMode=\"External\"), printer settings, embedded media (ppt/media/*), and embedded chart workbooks (ppt/embeddings/*)",
            UNKNOWN_RELATIONSHIPS,
        ],
    }
}

/// What MetaForge does not look at in the documents of `family`.
fn not_examined_in(family: OoxmlFamily) -> Vec<&'static str> {
    match family {
        OoxmlFamily::Word => vec![
            "Visible document body text, headers, footers, watermarks, or hidden-font styling",
            "Cropped regions inside embedded images",
            "Binary internals of embedded OLE objects or printerSettings blobs",
            "Identifiers of paragraphs (w14:paraId, w14:textId) and of drawings (a16:creationId), which a copy shares with its original",
        ],
        OoxmlFamily::Excel => vec![
            "Visible cell values, formulas, defined names, or hidden rows/columns",
            "Data cached inside PivotTables or chart source caches",
            "Identifiers of shapes and charts in drawings (a16:creationId), which a copy shares with its original",
        ],
        OoxmlFamily::PowerPoint => vec![
            "Visible slide text, off-slide objects, or cropped image areas",
            "Revision tracking blobs inside binary extensions",
            "Identifiers of slides, layouts and masters (p14:creationId) and of shapes (a16:creationId), which a copy shares with its original",
        ],
    }
}

const CORE_PROPERTIES: &str = "Core properties (docProps/core.xml: creator, lastModifiedBy, title, subject, keywords, description, dates, lastPrinted), and the revision number, which is reset to 1; category, contentStatus, identifier, language and version stay";
const CUSTOM_PROPERTIES: &str = "Custom properties (docProps/custom.xml), except when one of them is a sensitivity label (MSIP_Label_*): then all of them stay";
const ARCHIVE_AS_OFFICE_STORES_IT: &str = "ZIP entries rewritten as Office stores them: 1980-01-01 00:00:00 timestamps, no extra fields (such as NTFS times) and no ZIP comments";
const UNREFERENCED_FILES: &str = "Files inside the package that nothing in the document refers to";
const UNKNOWN_RELATIONSHIPS: &str = "Unknown OPC relationship types";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_removed_lists_say_what_is_reset_and_what_stays() {
        for family in [
            OoxmlFamily::Word,
            OoxmlFamily::Excel,
            OoxmlFamily::PowerPoint,
        ] {
            let removed = removed_from(family);
            let says = |words: &str| removed.iter().any(|item| item.contains(words));
            // The revision number and the editing time are set again, outside what is removed, and
            // the program's name and version stay.
            assert!(
                says("lastPrinted), and the revision number, which is reset to 1;"),
                "{family:?}"
            );
            assert!(
                says("HyperlinkBase), and the editing time (TotalTime), which is reset to 0;"),
                "{family:?}"
            );
            assert!(says("(Application, AppVersion"), "{family:?}");
            // Custom properties go only without a label, and then all of them stay.
            assert!(says("then all of them stay"), "{family:?}");
        }
    }
}
