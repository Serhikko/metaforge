//! Explicit OOXML edit requests and named presets matching PLAN.md §5.1 (`O14`).

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::parts::OoxmlKind;
use super::w3cdtf::OoxmlDate;
use crate::engines::timestamps::precision::TimestampProducer;
use crate::engines::timestamps::typed_time::TypedTime;
use crate::error::AppError;

/// Tri-state field edit: leave untouched, clear/remove, or set to a new value.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum FieldEdit<T> {
    #[default]
    Leave,
    Clear,
    Set {
        value: T,
    },
}

/// Complete, explicit OOXML edit & clean specification.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OoxmlEditRequest {
    // Core properties (docProps/core.xml)
    pub title: FieldEdit<String>,
    pub subject: FieldEdit<String>,
    pub creator: FieldEdit<String>,
    pub keywords: FieldEdit<String>,
    pub description: FieldEdit<String>,
    pub last_modified_by: FieldEdit<String>,
    pub revision: FieldEdit<u32>,
    pub created: FieldEdit<OoxmlDate>,
    pub modified: FieldEdit<OoxmlDate>,
    pub last_printed: FieldEdit<OoxmlDate>,

    // Extended properties (docProps/app.xml)
    pub company: FieldEdit<String>,
    pub manager: FieldEdit<String>,
    pub template: FieldEdit<String>,
    pub total_time: FieldEdit<u32>,
    pub application: FieldEdit<String>,
    pub app_version: FieldEdit<String>,
    pub hyperlink_base: FieldEdit<String>,

    // Narrow, graph-safe structural removals (O4, O5, O8–O11)
    pub remove_comments_and_authors: bool,
    pub remove_custom_properties: bool,
    pub remove_thumbnail: bool,
    pub remove_rsids_and_doc_ids: bool,
    pub remove_excel_abs_path: bool,
    pub remove_sharepoint_custom_xml: bool,
    /// Removes files inside the package that no relationship reaches (Office never shows them).
    pub remove_unreferenced_parts: bool,

    /// Explicit override for O10: when true, replaces every Word revision author with `Author` and
    /// drops revision dates (in every Word part, including move ranges), and removes
    /// `word/people.xml`, instead of blocking on tracked changes. Never accepts, rejects or
    /// deletes changes.
    pub anonymise_tracked_changes_override: bool,

    /// Layer 2 archive action (ADR-002, N1): rewrites every ZIP entry the way Office stores it:
    /// `1980-01-01 00:00:00`, no extra fields (such as NTFS times) and no entry comment.
    pub normalise_zip_timestamps_1980: bool,
}

impl OoxmlEditRequest {
    /// True when no field, structural removal, or timestamp normalisation was requested (no-op).
    pub fn is_noop(&self) -> bool {
        *self == Self::default()
    }

    /// **Corporate Clean** preset (PLAN.md §5.1 `O14`):
    /// - Clears `dc:creator`, `cp:lastModifiedBy`, `Company`, `Manager`, `Template`,
    ///   `HyperlinkBase`, `cp:lastPrinted`.
    /// - Resets `cp:revision` to `1` and `TotalTime` to `0`.
    /// - Leaves `dcterms:created` / `modified` unchanged.
    /// - Normalises ZIP entries as Office stores them (1980-01-01, no extra fields, no comments).
    /// - Removes comments (with their anchors and any pictures only they use),
    ///   `people.xml`/`authors.xml`, `custom.xml` (unless sensitivity labels are present),
    ///   thumbnails, `rsids`, `docIds`, `absPath`, SharePoint `customXml`, and files the
    ///   document does not use.
    /// - Blocks if Word tracked changes exist unless `allow_tracked_changes_override` is explicitly true.
    pub fn corporate_clean(allow_tracked_changes_override: bool) -> Self {
        Self {
            creator: FieldEdit::Clear,
            last_modified_by: FieldEdit::Clear,
            company: FieldEdit::Clear,
            manager: FieldEdit::Clear,
            template: FieldEdit::Clear,
            hyperlink_base: FieldEdit::Clear,
            revision: FieldEdit::Set { value: 1 },
            total_time: FieldEdit::Set { value: 0 },
            last_printed: FieldEdit::Clear,
            remove_comments_and_authors: true,
            remove_custom_properties: true,
            remove_thumbnail: true,
            remove_rsids_and_doc_ids: true,
            remove_excel_abs_path: true,
            remove_sharepoint_custom_xml: true,
            remove_unreferenced_parts: true,
            anonymise_tracked_changes_override: allow_tracked_changes_override,
            normalise_zip_timestamps_1980: true,
            ..Self::default()
        }
    }

    /// **Fresh Document** preset (PLAN.md §5.1 `O14`):
    /// - Resets `cp:revision` to `1`, `TotalTime` to `0`, clears `cp:lastPrinted`.
    /// - Sets `dcterms:created` and `dcterms:modified` to `now` (minute-truncated for Word, second-precision
    ///   for Excel/PowerPoint).
    /// - Optionally clears `dc:creator` / `cp:lastModifiedBy` if `clear_authors` is true.
    /// - Normalises ZIP entries as Office stores them; leaves comments/content untouched;
    ///   optionally removes `rsids`/`docIds` if `remove_rsids_and_doc_ids` is true.
    pub fn fresh_document(
        kind: OoxmlKind,
        now: SystemTime,
        clear_authors: bool,
        remove_rsids_and_doc_ids: bool,
    ) -> Result<Self, AppError> {
        let producer = match kind {
            OoxmlKind::Docx => TimestampProducer::Word,
            OoxmlKind::Xlsx => TimestampProducer::Excel,
            OoxmlKind::Pptx => TimestampProducer::PowerPoint,
            _ => TimestampProducer::Unknown,
        };
        let now_typed = TypedTime::from_system_time(now);
        let formatted = OoxmlDate::from_typed_for_producer(now_typed, producer)?;
        Ok(Self {
            creator: if clear_authors {
                FieldEdit::Clear
            } else {
                FieldEdit::Leave
            },
            last_modified_by: if clear_authors {
                FieldEdit::Clear
            } else {
                FieldEdit::Leave
            },
            revision: FieldEdit::Set { value: 1 },
            total_time: FieldEdit::Set { value: 0 },
            created: FieldEdit::Set {
                value: formatted.clone(),
            },
            modified: FieldEdit::Set { value: formatted },
            last_printed: FieldEdit::Clear,
            remove_rsids_and_doc_ids,
            normalise_zip_timestamps_1980: true,
            ..Self::default()
        })
    }
}
