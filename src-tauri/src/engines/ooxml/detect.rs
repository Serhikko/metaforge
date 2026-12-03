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
                "Extended properties (docProps/app.xml: Company, Manager, Template, TotalTime, Application, AppVersion, HyperlinkBase)",
                "Custom properties (docProps/custom.xml — blocked from auto-removal when MSIP_Label_* sensitivity labels are present)",
                "Embedded thumbnail (docProps/thumbnail.*)",
                "Word comments (comments, commentsExtended, commentsIds, commentsExtensible), people.xml (including presenceInfo), and document comment anchors",
                "Revision session IDs (w:rsid* attributes and w:rsids) and document IDs (w14:docId, w15:docId)",
                "SharePoint and document-management customXml parts (preserving bibliography/citations and content controls)",
                "Tracked-change author and date attributes across story parts (only when user explicitly overrides the tracked-changes block)",
                "Non-1980 ZIP archive entry timestamps (normalised to 1980-01-01 00:00:00)",
            ],
            detected_only: vec![
                "Tracked changes and deleted text (w:delText) — blocks clean until accepted/rejected in Word or explicitly overridden",
                "Sensitivity labels (docMetadata/LabelInfo.xml, MSIP_Label_* custom properties)",
                "Bibliography / citation customXml parts and cover-page properties",
                "External relationships (TargetMode=\"External\", including attached templates and UNC/local paths)",
                "Printer settings parts (printerSettings/*.bin)",
                "Cached body fields (AUTHOR, FILENAME, USERNAME, USERINITIALS, SAVEDBY)",
                "Embedded media files (word/media/* — EXIF inside embedded images is not stripped in v1)",
                "Embedded packages / OLE objects (word/embeddings/*)",
                "Unknown OPC relationship types",
            ],
            not_examined: vec![
                "Visible document body text, headers, footers, watermarks, or hidden-font styling",
                "Cropped regions inside embedded images",
                "Binary internals of embedded OLE objects or printerSettings blobs",
            ],
        },
        OoxmlKind::Xlsx => OoxmlCoverageMatrix {
            format: kind,
            removed: vec![
                "Core properties (docProps/core.xml) and Extended properties (docProps/app.xml)",
                "Custom properties (docProps/custom.xml — preserved when MSIP_Label_* sensitivity labels are present)",
                "Embedded thumbnail (docProps/thumbnail.*)",
                "Workbook last-saved folder path (x15ac:absPath in xl/workbook.xml)",
                "Legacy notes (4-piece cleanup: comments*.xml, Note shapes in vmlDrawing*.vml keeping form controls, <legacyDrawing>, relationships, overrides)",
                "Threaded comments (xl/threadedComments/* and xl/persons/*)",
                "SharePoint and document-management customXml parts",
                "Non-1980 ZIP archive entry timestamps (normalised to 1980-01-01 00:00:00)",
            ],
            detected_only: vec![
                "Hidden and veryHidden worksheets",
                "PivotTable caches (xl/pivotCache/*)",
                "External workbook links (xl/externalLinks/*) and TargetMode=\"External\" relationships",
                "Sensitivity labels (docMetadata/LabelInfo.xml, MSIP_Label_*)",
                "Printer settings parts, embedded media (xl/media/*), and embedded OLE/chart packages",
                "Unknown OPC relationship types",
            ],
            not_examined: vec![
                "Visible cell values, formulas, defined names, or hidden rows/columns",
                "Data cached inside PivotTables or chart source caches",
            ],
        },
        OoxmlKind::Pptx => OoxmlCoverageMatrix {
            format: kind,
            removed: vec![
                "Core properties (docProps/core.xml) and Extended properties (docProps/app.xml)",
                "Custom properties (docProps/custom.xml — preserved when MSIP_Label_* sensitivity labels are present)",
                "Embedded slide thumbnail (docProps/thumbnail.*)",
                "Modern and legacy slide comments (ppt/comments/*, ppt/authors.xml, ppt/commentAuthors.xml) with relationships and overrides",
                "SharePoint and document-management customXml parts",
                "Non-1980 ZIP archive entry timestamps (normalised to 1980-01-01 00:00:00)",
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
