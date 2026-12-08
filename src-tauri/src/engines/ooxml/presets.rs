//! Explicit OOXML edit requests and named presets matching PLAN.md §5.1 (`O14`).

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::parts::OoxmlKind;
use super::w3cdtf::OoxmlDate;
pub use crate::engines::FieldEdit;
use crate::engines::timestamps::precision::TimestampProducer;
use crate::engines::timestamps::typed_time::TypedTime;
use crate::error::AppError;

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

    /// True for a privacy clean-up of the parts the file keeps: removing comments and authors,
    /// identifiers, custom properties, the thumbnail or SharePoint data. Word's tracked changes
    /// contradict such a request, so they stop it unless their authors are anonymised (O10).
    /// Removing files nothing refers to is not one: it leaves the kept parts alone.
    pub fn is_privacy_clean(&self) -> bool {
        self.remove_comments_and_authors
            || self.remove_rsids_and_doc_ids
            || self.remove_custom_properties
            || self.remove_thumbnail
            || self.remove_sharepoint_custom_xml
    }

    /// True when a shared workbook's change history (Excel's legacy Track Changes) stops the
    /// request. The history records who changed each cell, when, and what it held before, and
    /// MetaForge does not change it, so it contradicts a privacy clean-up (removing the folder path
    /// included) and a request that starts the revision number and editing time again, as Corporate
    /// Clean and Fresh Document do (decided by the project owner on 2026-12-08). Changing a property
    /// is not stopped, as tracked changes do not stop it in Word.
    pub fn conflicts_with_change_history(&self) -> bool {
        self.is_privacy_clean()
            || self.remove_excel_abs_path
            || !matches!(self.revision, FieldEdit::Leave)
            || !matches!(self.total_time, FieldEdit::Leave)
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
    /// - Blocks if Word tracked changes exist unless `allow_tracked_changes_override` is explicitly true,
    ///   and always on a shared workbook's change history ([`Self::conflicts_with_change_history`]).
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
    /// - Removes files the document does not use, as Corporate Clean does (decided by the project
    ///   owner on 2026-12-07: Office never shows them, but they can hold old pictures or data).
    /// - Blocks on a shared workbook's change history ([`Self::conflicts_with_change_history`]).
    pub fn fresh_document(
        kind: OoxmlKind,
        now: SystemTime,
        clear_authors: bool,
        remove_rsids_and_doc_ids: bool,
    ) -> Result<Self, AppError> {
        let now_typed = TypedTime::from_system_time(now);
        let formatted = OoxmlDate::from_typed_for_producer(now_typed, producer_of(kind))?;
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
            remove_unreferenced_parts: true,
            normalise_zip_timestamps_1980: true,
            ..Self::default()
        })
    }
}

/// Most characters an Office text property MetaForge writes may have.
pub const MAX_OFFICE_TEXT_CHARS: usize = 4096;

/// What the user asked to do to an Office file, as the frontend sends it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(
    tag = "preset",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum OfficeSaveRequest {
    /// [`OoxmlEditRequest::corporate_clean`].
    CorporateClean { anonymise_tracked_changes: bool },
    /// [`OoxmlEditRequest::fresh_document`], dated when the change is prepared. Its rsid option is a
    /// clean that tracked changes would contradict, so it takes the same answer as Corporate Clean.
    FreshDocument {
        clear_authors: bool,
        remove_rsids_and_doc_ids: bool,
        anonymise_tracked_changes: bool,
    },
    /// The fields and clean-ups the user chose one by one.
    Custom { edit: Box<OfficeEdit> },
}

/// A custom Office edit. Dates come as the user gave them and are written as the file's own program
/// writes them ([`OoxmlDate::from_typed_for_producer`]: Word to the minute, in UTC).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OfficeEdit {
    pub title: FieldEdit<String>,
    pub subject: FieldEdit<String>,
    pub creator: FieldEdit<String>,
    pub keywords: FieldEdit<String>,
    pub description: FieldEdit<String>,
    pub last_modified_by: FieldEdit<String>,
    pub company: FieldEdit<String>,
    pub manager: FieldEdit<String>,
    pub created: FieldEdit<TypedTime>,
    pub modified: FieldEdit<TypedTime>,
    pub remove_comments_and_authors: bool,
    pub remove_custom_properties: bool,
    pub remove_thumbnail: bool,
    pub remove_rsids_and_doc_ids: bool,
    pub remove_excel_abs_path: bool,
    pub remove_sharepoint_custom_xml: bool,
    pub remove_unreferenced_parts: bool,
    pub anonymise_tracked_changes: bool,
    pub normalise_zip_timestamps_1980: bool,
}

impl OfficeSaveRequest {
    /// The engine's request for a file of `kind`; `now` dates a Fresh Document.
    pub fn to_edit_request(
        &self,
        kind: OoxmlKind,
        now: SystemTime,
    ) -> Result<OoxmlEditRequest, AppError> {
        match self {
            Self::CorporateClean {
                anonymise_tracked_changes,
            } => Ok(OoxmlEditRequest::corporate_clean(
                *anonymise_tracked_changes,
            )),
            Self::FreshDocument {
                clear_authors,
                remove_rsids_and_doc_ids,
                anonymise_tracked_changes,
            } => {
                let mut request = OoxmlEditRequest::fresh_document(
                    kind,
                    now,
                    *clear_authors,
                    *remove_rsids_and_doc_ids,
                )?;
                request.anonymise_tracked_changes_override = *anonymise_tracked_changes;
                Ok(request)
            }
            Self::Custom { edit } => edit.to_edit_request(kind),
        }
    }
}

impl OfficeEdit {
    fn to_edit_request(&self, kind: OoxmlKind) -> Result<OoxmlEditRequest, AppError> {
        let producer = producer_of(kind);
        let date = |edit: &FieldEdit<TypedTime>| -> Result<FieldEdit<OoxmlDate>, AppError> {
            Ok(match edit {
                FieldEdit::Leave => FieldEdit::Leave,
                FieldEdit::Clear => FieldEdit::Clear,
                FieldEdit::Set { value } => FieldEdit::Set {
                    value: OoxmlDate::from_typed_for_producer(*value, producer)?,
                },
            })
        };
        Ok(OoxmlEditRequest {
            title: office_text("title", &self.title)?,
            subject: office_text("subject", &self.subject)?,
            creator: office_text("author", &self.creator)?,
            keywords: office_text("keywords", &self.keywords)?,
            description: office_text("comments", &self.description)?,
            last_modified_by: office_text("\"last saved by\" name", &self.last_modified_by)?,
            company: office_text("company", &self.company)?,
            manager: office_text("manager", &self.manager)?,
            created: date(&self.created)?,
            modified: date(&self.modified)?,
            remove_comments_and_authors: self.remove_comments_and_authors,
            remove_custom_properties: self.remove_custom_properties,
            remove_thumbnail: self.remove_thumbnail,
            remove_rsids_and_doc_ids: self.remove_rsids_and_doc_ids,
            remove_excel_abs_path: self.remove_excel_abs_path,
            remove_sharepoint_custom_xml: self.remove_sharepoint_custom_xml,
            remove_unreferenced_parts: self.remove_unreferenced_parts,
            anonymise_tracked_changes_override: self.anonymise_tracked_changes,
            normalise_zip_timestamps_1980: self.normalise_zip_timestamps_1980,
            ..OoxmlEditRequest::default()
        })
    }
}

/// The program whose way of writing dates an Office file of `kind` follows.
pub fn producer_of(kind: OoxmlKind) -> TimestampProducer {
    match kind {
        OoxmlKind::Docx | OoxmlKind::MacroEnabledDoc => TimestampProducer::Word,
        OoxmlKind::Xlsx | OoxmlKind::MacroEnabledSheet => TimestampProducer::Excel,
        OoxmlKind::Pptx | OoxmlKind::MacroEnabledDeck => TimestampProducer::PowerPoint,
        _ => TimestampProducer::Unknown,
    }
}

/// A text value to write: an empty one clears the field; one too long, or holding characters XML cannot
/// hold, is refused before anything is written.
fn office_text(label: &str, edit: &FieldEdit<String>) -> Result<FieldEdit<String>, AppError> {
    let FieldEdit::Set { value } = edit else {
        return Ok(edit.clone());
    };
    if value.is_empty() {
        return Ok(FieldEdit::Clear);
    }
    if value.chars().count() > MAX_OFFICE_TEXT_CHARS {
        return Err(AppError::InvalidProperty(format!(
            "The {label} is too long: it may have at most 4,096 characters."
        )));
    }
    let xml_char = |c: char| {
        matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && c != '\u{FFFE}' && c != '\u{FFFF}')
    };
    if !value.chars().all(xml_char) {
        return Err(AppError::InvalidProperty(format!(
            "The {label} contains control characters that Office documents cannot hold."
        )));
    }
    Ok(edit.clone())
}
