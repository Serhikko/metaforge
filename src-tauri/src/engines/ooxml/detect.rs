//! Broad OOXML privacy & metadata detectors and explicit per-format Coverage Matrix
//! (ADR-013, O4, O5, O10, O11).

use serde::{Deserialize, Serialize};

use super::parts::OoxmlKind;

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

/// Returns the authoritative v1 Coverage Matrix for a given OOXML format (O4).
pub fn coverage_matrix_for(kind: OoxmlKind) -> OoxmlCoverageMatrix {
    match kind {
        OoxmlKind::Docx => OoxmlCoverageMatrix {
            format: kind,
            removed: vec![
                "Core properties (docProps/core.xml: creator, lastModifiedBy, title, subject, keywords, description, revision, dates, lastPrinted)",
                "Extended properties (docProps/app.xml: Company, Manager, Template, TotalTime, HyperlinkBase); the program's name and version (Application, AppVersion) stay",
                "Custom properties (docProps/custom.xml — blocked from auto-removal when MSIP_Label_* sensitivity labels are present)",
                "Embedded thumbnail (docProps/thumbnail.*)",
                "Word comments (comments, commentsExtended, commentsIds, commentsExtensible), people.xml (including presenceInfo), comment anchors anywhere in the document (including text boxes), and pictures used only by comments",
                "Revision session IDs (w:rsid* attributes and w:rsid / w:rsids elements in every Word part: body, headers, footers, notes, comments, styles, settings, glossary) and document IDs (w14:docId, w15:docId)",
                "SharePoint and document-management customXml parts (preserving bibliography/citations and content controls)",
                "Tracked-change authors and dates in every Word part, including moves and their range markers, and word/people.xml (only when the owner explicitly chooses to anonymise instead of being blocked)",
                "ZIP entries rewritten as Office stores them: 1980-01-01 00:00:00 timestamps, no extra fields (such as NTFS times) and no ZIP comments",
                "Files inside the package that nothing in the document refers to",
            ],
            detected_only: vec![
                "Tracked changes and deleted text (w:delText) in any Word part — blocks clean until accepted/rejected in Word or explicitly overridden",
                "Sensitivity labels (docMetadata/LabelInfo.xml, MSIP_Label_* custom properties), and other custom properties kept in the same part",
                "Bibliography / citation customXml parts and cover-page properties",
                "External relationships (TargetMode=\"External\", including attached templates and UNC/local paths)",
                "Printer settings parts (printerSettings/*.bin)",
                "Cached body fields (AUTHOR, FILENAME, USERNAME, USERINITIALS, SAVEDBY)",
                "Embedded media files (word/media/* — EXIF inside embedded images is not stripped in v1)",
                "Embedded packages / OLE objects (word/embeddings/*, including workbooks behind charts)",
                "Unknown OPC relationship types",
            ],
            not_examined: vec![
                "Visible document body text, headers, footers, watermarks, or hidden-font styling",
                "Cropped regions inside embedded images",
                "Binary internals of embedded OLE objects or printerSettings blobs",
                "Identifiers of paragraphs (w14:paraId, w14:textId) and of drawings (a16:creationId), which a copy shares with its original",
            ],
        },
        OoxmlKind::Xlsx => OoxmlCoverageMatrix {
            format: kind,
            removed: vec![
                "Core properties (docProps/core.xml) and Extended properties (docProps/app.xml); the program's name and version (Application, AppVersion, and fileVersion in xl/workbook.xml) stay",
                "Custom properties (docProps/custom.xml — preserved when MSIP_Label_* sensitivity labels are present)",
                "Embedded thumbnail (docProps/thumbnail.*)",
                "Workbook last-saved folder path (x15ac:absPath in xl/workbook.xml)",
                "Document, sheet and window identifiers that a copy keeps from its original (xr:revisionPtr with its documentId in xl/workbook.xml; xr:uid, xr2:uid, xr3:uid and the like in every SpreadsheetML part)",
                "Legacy notes (comments*.xml, Note shapes in vmlDrawing*.vml keeping form controls, <legacyDrawing>, relationships, overrides, and pictures used only by removed drawings)",
                "Threaded comments (xl/threadedComments/* and xl/persons/*)",
                "SharePoint and document-management customXml parts",
                "ZIP entries rewritten as Office stores them: 1980-01-01 00:00:00 timestamps, no extra fields (such as NTFS times) and no ZIP comments",
                "Files inside the package that nothing in the document refers to",
            ],
            detected_only: vec![
                "Hidden and veryHidden worksheets",
                "PivotTable caches (xl/pivotCache/*)",
                "External workbook links (xl/externalLinks/*) and TargetMode=\"External\" relationships",
                "Sensitivity labels (docMetadata/LabelInfo.xml, MSIP_Label_*), and other custom properties kept in the same part",
                "Printer settings parts, embedded media (xl/media/*), and embedded OLE objects and chart workbooks at any depth",
                "Unknown OPC relationship types",
            ],
            not_examined: vec![
                "Visible cell values, formulas, defined names, or hidden rows/columns",
                "Data cached inside PivotTables or chart source caches",
                "Identifiers of shapes and charts in drawings (a16:creationId), which a copy shares with its original",
            ],
        },
        OoxmlKind::Pptx => OoxmlCoverageMatrix {
            format: kind,
            removed: vec![
                "Core properties (docProps/core.xml) and Extended properties (docProps/app.xml); the program's name and version (Application, AppVersion) stay",
                "Custom properties (docProps/custom.xml — preserved when MSIP_Label_* sensitivity labels are present)",
                "Embedded slide thumbnail (docProps/thumbnail.*)",
                "Modern and legacy slide comments (ppt/comments/*, ppt/authors.xml, ppt/commentAuthors.xml) with relationships and overrides",
                "SharePoint and document-management customXml parts",
                "ZIP entries rewritten as Office stores them: 1980-01-01 00:00:00 timestamps, no extra fields (such as NTFS times) and no ZIP comments",
                "Files inside the package that nothing in the document refers to",
            ],
            detected_only: vec![
                "Speaker notes (ppt/notesSlides/* containing non-empty text)",
                "Sensitivity labels (docMetadata/LabelInfo.xml, MSIP_Label_*)",
                "External relationships (TargetMode=\"External\"), printer settings, embedded media (ppt/media/*), and embedded chart workbooks (ppt/embeddings/*)",
                "Unknown OPC relationship types",
            ],
            not_examined: vec![
                "Visible slide text, off-slide objects, or cropped image areas",
                "Revision tracking blobs inside binary extensions",
                "Identifiers of slides, layouts and masters (p14:creationId) and of shapes (a16:creationId), which a copy shares with its original",
            ],
        },
        other => OoxmlCoverageMatrix {
            format: other,
            removed: vec![],
            detected_only: vec![
                "Inspect-only in v1 (macro-enabled, template, binary .xlsb, Strict OOXML, or digitally signed package)",
            ],
            not_examined: vec!["VBA macro streams, binary workbook records, digital signatures"],
        },
    }
}
