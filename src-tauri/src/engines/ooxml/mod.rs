//! Native Rust Microsoft Office OOXML engine (`.docx`, `.xlsx`, `.pptx`)
//! (ADR-003, ADR-011, ADR-013, PLAN.md §5.1).

pub mod container;
pub mod detect;
pub mod excel_stream;
pub mod ole2;
pub mod parts;
pub mod presets;
pub mod props;
pub mod story;
pub mod w3cdtf;
pub mod xml_guard;

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;

use serde::Serialize;
use zip::ZipArchive;

use crate::engines::timestamps::precision::TimestampProducer;
use crate::engines::timestamps::rules::{
    InternalTimestampEntry, OsTimestampReport, TimestampKind, TimestampReport,
};
use crate::engines::timestamps::{build_timestamp_report, read_os_timestamps};
use crate::error::AppError;
use crate::platform;
use crate::prepared::{CheckedChange, DiffValue, SaveDiff};
use crate::registry::{FileId, FileRegistry};
use crate::safety::replace::{
    ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps, commit_staged_file,
};
use crate::safety::staging::{PrivateTempFile, StagedFile, StagingJournal, check_free_space};

use container::{
    InflationBudget, MAX_STREAMED_INFLATED_BYTES, MAX_XML_PART_BYTES, StreamedRewrites,
    ValidatedContainer, open_entry_stream, open_validated_archive, read_entry_bounded,
    validate_zip_container, write_rebuilt_container,
};
use detect::{
    FindingAction, OoxmlCoverageMatrix, OoxmlFinding, PrivacySeverity, TrackedChangesSummary,
    coverage_matrix_for,
};
use excel_stream::{
    ExcelPartOptions, ExcelPartPlan, ExcelPartQuery, excel_part_has_removable,
    read_excel_part_facts, rewrite_excel_part,
};
use parts::{
    LABEL_INFO_PART, OoxmlFamily, OoxmlKind, OoxmlSupport, REL_ATTACHED_TEMPLATE_STRICT,
    REL_ATTACHED_TEMPLATE_TRANSITIONAL, REL_CORE_PROPERTIES, REL_CUSTOM_PROPERTIES_STRICT,
    REL_CUSTOM_PROPERTIES_TRANSITIONAL, REL_CUSTOM_XML_PROPS_STRICT,
    REL_CUSTOM_XML_PROPS_TRANSITIONAL, REL_CUSTOM_XML_STRICT, REL_CUSTOM_XML_TRANSITIONAL,
    REL_DIGITAL_SIGNATURE_ORIGIN, REL_EMBEDDED_PACKAGE_STRICT, REL_EMBEDDED_PACKAGE_TRANSITIONAL,
    REL_EXTENDED_PROPERTIES_STRICT, REL_EXTENDED_PROPERTIES_TRANSITIONAL, REL_EXTERNAL_LINK_STRICT,
    REL_EXTERNAL_LINK_TRANSITIONAL, REL_LABEL_INFO, REL_NOTES_SLIDE_STRICT,
    REL_NOTES_SLIDE_TRANSITIONAL, REL_OFFICE_DOCUMENT_STRICT, REL_OFFICE_DOCUMENT_TRANSITIONAL,
    REL_OLE_OBJECT_STRICT, REL_OLE_OBJECT_TRANSITIONAL, REL_PIVOT_CACHE_DEF_STRICT,
    REL_PIVOT_CACHE_DEF_TRANSITIONAL, REL_PRINTER_SETTINGS_STRICT,
    REL_PRINTER_SETTINGS_TRANSITIONAL, REL_THUMBNAIL, REL_VBA_PROJECT, REL_VML_DRAWING_STRICT,
    REL_VML_DRAWING_TRANSITIONAL, REL_WORKSHEET_STRICT, REL_WORKSHEET_TRANSITIONAL,
    classify_main_part, family_of, find_part_entry, find_target_entry, is_comment_or_author_rel,
    is_core_properties_rel, is_excel_change_history_rel, rels_path_for, resolve_target,
    resolve_target_raw,
};
use presets::{FieldEdit, OfficeSaveRequest, OoxmlEditRequest};
use props::{AppProperties, ContentTypes, CoreProperties, CustomProperties, Relationships};
use story::{
    CustomXmlClass, TransformOutcome, VmlStripOutcome, WordPartOptions, classify_custom_xml,
    part_relationship_references, ppt_notes_slide_has_text, scan_excel_workbook, scan_word_part,
    scan_word_people_presence, strip_excel_vml_notes, transform_ppt_slide_remove_comment_rels,
    transform_word_part,
};
use xml_guard::validate_xml_namespaces;

/// Transitional relationship-type prefix; Strict types are compared after mapping their prefix here.
const REL_PREFIX_TRANSITIONAL: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/";
const REL_PREFIX_STRICT: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships/";

/// Known OPC relationship type URIs recognised by the v1 OOXML engine; any other relationship
/// encountered on walked parts is reported in `unknown_relationship_types` (O1).
const KNOWN_PASSIVE_RELS: &[&str] = &[
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/stylesWithEffects",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/webSettings",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/fontTable",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/font",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/themeOverride",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/endnotes",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/table",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartUserShapes",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/diagramData",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/diagramLayout",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/diagramQuickStyle",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/diagramColors",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/handoutMaster",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/presProps",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/viewProps",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/tableStyles",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/tags",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/pivotTable",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/pivotCacheRecords",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/queryTable",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/connections",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/ctrlProp",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/control",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/glossaryDocument",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/video",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/audio",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/metadata/core-properties",
    "http://schemas.microsoft.com/office/2007/relationships/stylesWithEffects",
    "http://schemas.microsoft.com/office/2007/relationships/diagramDrawing",
    "http://schemas.microsoft.com/office/2007/relationships/hdphoto",
    "http://schemas.microsoft.com/office/2007/relationships/media",
    "http://schemas.microsoft.com/office/2011/relationships/chartStyle",
    "http://schemas.microsoft.com/office/2011/relationships/chartColorStyle",
    "http://schemas.microsoft.com/office/2006/relationships/activeXControlBinary",
];

/// Complete OOXML inspection report returned to callers and UI.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OoxmlInspectReport {
    pub kind: OoxmlKind,
    pub support: OoxmlSupport,
    pub main_part: String,
    pub core: Option<CoreProperties>,
    pub app: Option<AppProperties>,
    pub custom: Option<CustomProperties>,
    pub timestamps: TimestampReport,
    pub tracked_changes: TrackedChangesSummary,
    pub findings: Vec<OoxmlFinding>,
    pub unknown_relationship_types: Vec<String>,
    pub coverage: OoxmlCoverageMatrix,
}

/// OOXML package graph discovered by following every internal relationship from `/_rels/.rels`,
/// at any depth (O1).
#[derive(Clone, Debug)]
struct DiscoveredGraph {
    kind: OoxmlKind,
    /// Whose XML the package holds; also known for templates, Strict and signed packages, so that
    /// a file MetaForge only inspects is scanned as its program's documents are.
    family: Option<OoxmlFamily>,
    support: OoxmlSupport,
    main_part: String,
    core_part: Option<String>,
    app_part: Option<String>,
    custom_part: Option<String>,
    thumbnail_parts: Vec<String>,
    /// Every reachable WordprocessingML XML part (body, headers, footers, notes, comments, styles,
    /// settings, numbering, glossary...), main part first.
    word_xml_parts: Vec<String>,
    /// Every reachable SpreadsheetML XML part (workbook, sheets, tables, notes, pivot tables,
    /// connections, slicers...), main part first, and every sheet, whatever content type it claims:
    /// inspection, the clean-up and its check read the same parts.
    excel_xml_parts: Vec<String>,
    excel_sheets: Vec<String>,
    ppt_notes_slides: Vec<String>,
    comment_and_author_parts: Vec<String>,
    people_part: Option<String>,
    custom_xml_items: Vec<CustomXmlPart>,
    /// All parsed `.rels` files keyed by their exact archive entry path.
    rels_files: HashMap<String, Relationships>,
    /// Excel VML drawings per sheet: `(sheet_path, rel_id, vml_part_path)`.
    excel_sheet_vmls: Vec<(String, String, String)>,
    /// External relationships: `(rels_file, rel_type, target)`.
    external_rels: Vec<(String, String, String)>,
    printer_settings_parts: Vec<String>,
    pivot_cache_parts: Vec<String>,
    external_link_parts: Vec<String>,
    /// Revision headers, revision logs and user names of a shared workbook (legacy Track Changes).
    excel_change_history_parts: Vec<String>,
    embedded_parts: Vec<String>,
    media_parts: Vec<String>,
    vba_parts: Vec<String>,
    /// The sensitivity label part: the part a label relationship reaches or, when none reaches
    /// one, Office's `docMetadata/LabelInfo.xml`. It is kept even when nothing refers to it.
    label_info_part: Option<String>,
    unknown_rel_types: Vec<String>,
    content_types: ContentTypes,
    /// Internal relationship edges: source part archive name (`""` for the package) -> target parts.
    edges: HashMap<String, Vec<String>>,
    /// Lowercase archive names of every part reachable from the package relationships.
    reachable_lower: HashSet<String>,
    /// Archive entries that no relationship reaches (other than `[Content_Types].xml` and the
    /// `.rels` files of reachable parts).
    unreferenced_parts: Vec<String>,
}

#[derive(Clone, Debug)]
struct CustomXmlPart {
    item_part: String,
    props_part: Option<String>,
    class: CustomXmlClass,
}

/// Pre-replace invariants checked on the staged OOXML output before committing (F2).
#[derive(Clone, Debug)]
pub struct OoxmlVerifyInvariants {
    /// Original `(crc32, uncompressed_size)` for every entry that must survive unmodified.
    pub unchanged_entries: HashMap<String, (u32, u64)>,
    /// Entries whose timestamps were normalised without altering payload (CRC & size must match).
    pub payload_identical_entries: HashMap<String, (u32, u64)>,
    /// Lowercase archive names that MUST NOT exist in the staged output.
    pub deleted_lower: HashSet<String>,
    /// If true, every entry in the staged output must be stored as Office stores it:
    /// `1980-01-01 00:00:00`, no extra fields other than ZIP64, no entry comment.
    pub expect_all_1980: bool,
    /// Parts written or added by the rewrite; each must be well-formed XML with every namespace
    /// prefix declared.
    pub rewritten_parts: Vec<String>,
    /// Word clean-ups that must hold in every Word XML part of the output.
    pub word_postconditions: WordPartOptions,
    /// When true, the workbook must no longer record `x15ac:absPath`.
    pub expect_no_abs_path: bool,
    /// When true, no SpreadsheetML part may still hold Excel's revision identifiers
    /// (`xr:revisionPtr`, `xr*:uid`).
    pub expect_no_excel_revision_ids: bool,
    /// Core properties the output must carry, when the rewrite wrote `docProps/core.xml`.
    pub expected_core: Option<CoreProperties>,
    /// Extended properties the output must carry, when the rewrite wrote `docProps/app.xml`.
    pub expected_app: Option<AppProperties>,
    /// Relationship ids the rewrite removed, by source part; no kept source part may still refer
    /// to one of them.
    pub removed_rel_ids: HashMap<String, HashSet<String>>,
}

impl OoxmlVerifyInvariants {
    /// Invariants for a rewrite that copies every entry unchanged.
    fn unchanged(unchanged_entries: HashMap<String, (u32, u64)>) -> Self {
        Self {
            unchanged_entries,
            payload_identical_entries: HashMap::new(),
            deleted_lower: HashSet::new(),
            expect_all_1980: false,
            rewritten_parts: Vec::new(),
            word_postconditions: WordPartOptions::default(),
            expect_no_abs_path: false,
            expect_no_excel_revision_ids: false,
            expected_core: None,
            expected_app: None,
            removed_rel_ids: HashMap::new(),
        }
    }
}

/// Rejects files that simultaneously start with a ZIP local header and contain `%PDF-` in the first
/// 1024 bytes (P6).
pub fn reject_zip_pdf_polyglot<R: Read + Seek>(reader: &mut R) -> Result<(), AppError> {
    reader.seek(SeekFrom::Start(0))?;
    let mut head = [0u8; 1024];
    let n = reader.read(&mut head)?;
    let slice = &head[..n];
    let is_zip = slice.starts_with(b"PK\x03\x04");
    let has_pdf = slice.windows(5).any(|w| w == b"%PDF-");
    if is_zip && has_pdf {
        return Err(AppError::PolyglotFile);
    }
    reader.seek(SeekFrom::Start(0))?;
    Ok(())
}

/// Inspects an OOXML file on disk. Captures OS timestamps **before** reading content (N5, HANDOFF).
pub fn inspect_ooxml_path(path: &Path) -> Result<OoxmlInspectReport, AppError> {
    // Mandatory order (HANDOFF Notes for M3): read OS timestamps before any content read.
    let os_times = read_os_timestamps(path)?;
    let (mut file, _) = platform::open_read_no_atime(path)?;
    inspect_ooxml_reader(&mut file, os_times)
}

/// Inspects an OOXML package from any seekable reader with pre-captured OS timestamps.
pub fn inspect_ooxml_reader<R: Read + Seek>(
    reader: &mut R,
    os_times: OsTimestampReport,
) -> Result<OoxmlInspectReport, AppError> {
    let package = read_package(reader)?;
    let internal_times = build_internal_timestamp_entries(package.graph.kind, &package.core);
    let timestamps = build_timestamp_report(
        os_times,
        internal_times,
        Some(package.validated.archive_timestamps.clone()),
    );

    Ok(OoxmlInspectReport {
        kind: package.graph.kind,
        support: package.graph.support.clone(),
        main_part: package.graph.main_part.clone(),
        core: package.core,
        app: package.app,
        custom: package.custom,
        timestamps,
        tracked_changes: package.tracked_changes,
        findings: package.findings,
        unknown_relationship_types: package.graph.unknown_rel_types,
        coverage: coverage_matrix_for(
            package.graph.kind,
            package.graph.family,
            &package.graph.support,
        ),
    })
}

/// What an inspection reads from a package, before the file system's dates are added.
struct Package {
    validated: ValidatedContainer,
    graph: DiscoveredGraph,
    core: Option<CoreProperties>,
    app: Option<AppProperties>,
    custom: Option<CustomProperties>,
    tracked_changes: TrackedChangesSummary,
    findings: Vec<OoxmlFinding>,
}

fn read_package<R: Read + Seek>(reader: &mut R) -> Result<Package, AppError> {
    reject_zip_pdf_polyglot(reader)?;
    let validated = validate_zip_container(reader)?;
    let mut archive = open_validated_archive(reader, &validated)?;
    let mut budget = InflationBudget::default_ooxml();

    let graph = discover_graph(&mut archive, &validated, &mut budget)?;
    let core = match &graph.core_part {
        Some(p) => {
            let bytes = read_entry_bounded(&mut archive, p, &mut budget, MAX_XML_PART_BYTES)?;
            Some(CoreProperties::parse(&bytes)?)
        }
        None => None,
    };
    let app = match &graph.app_part {
        Some(p) => {
            let bytes = read_entry_bounded(&mut archive, p, &mut budget, MAX_XML_PART_BYTES)?;
            Some(AppProperties::parse(&bytes)?)
        }
        None => None,
    };
    let custom = match &graph.custom_part {
        Some(p) => {
            let bytes = read_entry_bounded(&mut archive, p, &mut budget, MAX_XML_PART_BYTES)?;
            Some(CustomProperties::parse(&bytes)?)
        }
        None => None,
    };

    let mut findings = Vec::new();
    let mut tracked_changes = TrackedChangesSummary::default();

    collect_property_findings(
        &core,
        &app,
        &custom,
        matches!(graph.support, OoxmlSupport::Supported)
            && graph.excel_change_history_parts.is_empty(),
        &mut findings,
    );
    collect_graph_and_story_findings(
        &mut archive,
        &validated,
        &graph,
        &mut budget,
        &mut tracked_changes,
        &mut findings,
    )?;
    // Nothing removes a finding from a file MetaForge only inspects (README: "Removed: nothing in this
    // version"), so none is labelled as one a clean-up removes.
    if matches!(graph.support, OoxmlSupport::InspectOnly { .. }) {
        for finding in &mut findings {
            finding.action = FindingAction::DetectedOnly;
        }
    }
    // A shared workbook's change history stops the presets and most clean-ups (ADR-026), so only
    // what the rest of MetaForge's changes remove is labelled as removable while it is there.
    if !graph.excel_change_history_parts.is_empty() {
        for finding in &mut findings {
            if !REMOVABLE_DESPITE_CHANGE_HISTORY.contains(&finding.id) {
                finding.action = FindingAction::DetectedOnly;
            }
        }
    }
    drop(archive);

    Ok(Package {
        validated,
        graph,
        core,
        app,
        custom,
        tracked_changes,
        findings,
    })
}

/// The findings that a shared workbook's change history leaves removable: Edit properties removes
/// the author and company fields, and its options remove unused files and store the archive as
/// Office does, none of which the history stops ([`OoxmlEditRequest::conflicts_with_change_history`]).
const REMOVABLE_DESPITE_CHANGE_HISTORY: [&str; 5] = [
    "ooxml_author_identity",
    "ooxml_company_or_manager",
    "ooxml_unreferenced_parts",
    "ooxml_zip_comments",
    "ooxml_non_1980_zip_times",
];

/// Pure stream-to-stream OOXML rewrite returning the invariants that [`verify_ooxml_staged`] asserts.
pub fn rewrite_ooxml_stream<R: Read + Seek, W: Write + Seek>(
    mut src_reader: R,
    dst_writer: W,
    request: &OoxmlEditRequest,
) -> Result<(W, OoxmlVerifyInvariants), AppError> {
    reject_zip_pdf_polyglot(&mut src_reader)?;
    let validated = validate_zip_container(&mut src_reader)?;
    let mut archive = open_validated_archive(&mut src_reader, &validated)?;
    let mut budget = InflationBudget::default_ooxml();

    let graph = discover_graph(&mut archive, &validated, &mut budget)?;
    if let OoxmlSupport::InspectOnly { reason } = &graph.support {
        return Err(AppError::UnsupportedFormat(reason.clone()));
    }

    // No-op request: copy every entry in original order without touching any XML (T2 #4).
    if request.is_noop() {
        let crc_map = validated.crc_map();
        drop(archive);
        let out_w = write_rebuilt_container(
            src_reader,
            &validated,
            dst_writer,
            &HashSet::new(),
            &HashMap::new(),
            &[],
            None,
            None,
        )?;
        return Ok((out_w, OoxmlVerifyInvariants::unchanged(crc_map)));
    }

    // A shared workbook's change history (Excel's legacy Track Changes) stops a clean-up before a
    // part is read to be changed and before anything is written (by then the archive's directory,
    // [Content_Types].xml, the relationships and the custom XML items have been read): MetaForge
    // does not change it, and Excel deletes it when change tracking is turned off.
    if !graph.excel_change_history_parts.is_empty() && request.conflicts_with_change_history() {
        return Err(AppError::ExcelChangeHistoryPresent);
    }

    let is_docx = graph.kind == OoxmlKind::Docx;
    let mut remove_lower: HashSet<String> = HashSet::new();
    let mut root = RootPartWrites::new(graph.content_types.clone());
    let mut expected_core = None;
    let mut expected_app = None;

    // 1. Core properties edit (docProps/core.xml)
    if let Some(core_part) = &graph.core_part {
        let orig_bytes =
            read_entry_bounded(&mut archive, core_part, &mut budget, MAX_XML_PART_BYTES)?;
        let orig = CoreProperties::parse(&orig_bytes)?;
        let mut updated = orig.clone();
        apply_core_edits(&mut updated, request);
        if updated != orig {
            root.replace_parts
                .insert(core_part.clone(), updated.to_xml_bytes()?);
            expected_core = Some(updated);
        }
    } else if has_any_core_set(request) {
        let mut created_core = CoreProperties::default();
        apply_core_edits(&mut created_core, request);
        root.add_part(
            &validated,
            &graph,
            NewRootPart {
                default_name: "docProps/core.xml",
                rel_type: REL_CORE_PROPERTIES,
                is_same_kind: is_core_properties_rel,
                content_type: "application/vnd.openxmlformats-package.core-properties+xml",
                bytes: created_core.to_xml_bytes()?,
            },
        );
        expected_core = Some(created_core);
    }

    // 2. App properties edit (docProps/app.xml)
    if let Some(app_part) = &graph.app_part {
        let orig_bytes =
            read_entry_bounded(&mut archive, app_part, &mut budget, MAX_XML_PART_BYTES)?;
        let orig = AppProperties::parse(&orig_bytes)?;
        let mut updated = orig.clone();
        apply_app_edits(&mut updated, request);
        if updated != orig {
            root.replace_parts
                .insert(app_part.clone(), updated.to_xml_bytes()?);
            expected_app = Some(updated);
        }
    } else if has_any_app_set(request) {
        let mut created_app = AppProperties::default();
        apply_app_edits(&mut created_app, request);
        root.add_part(
            &validated,
            &graph,
            NewRootPart {
                default_name: "docProps/app.xml",
                rel_type: REL_EXTENDED_PROPERTIES_TRANSITIONAL,
                is_same_kind: is_extended_properties_rel,
                content_type: "application/vnd.openxmlformats-officedocument.extended-properties+xml",
                bytes: created_app.to_xml_bytes()?,
            },
        );
        expected_app = Some(created_app);
    }
    let RootPartWrites {
        mut replace_parts,
        add_parts,
        mut modified_rels,
        mut ct,
        mut ct_modified,
        keep_lower,
    } = root;

    // 3. Custom properties removal (blocked from auto-removal when MSIP_Label_* sensitivity labels exist, O5)
    if request.remove_custom_properties
        && let Some(custom_part) = &graph.custom_part
    {
        let bytes = read_entry_bounded(&mut archive, custom_part, &mut budget, MAX_XML_PART_BYTES)?;
        let parsed = CustomProperties::parse(&bytes)?;
        if !parsed.has_sensitivity_labels() {
            remove_lower.insert(custom_part.to_ascii_lowercase());
        }
    }

    // 4. Thumbnail removal
    if request.remove_thumbnail {
        for thumb in &graph.thumbnail_parts {
            remove_lower.insert(thumb.to_ascii_lowercase());
        }
    }

    // 5. Comments, people & authors removal + Excel 4-piece VML note cleanup (O8, O9)
    let mut sheet_legacy_drawing_rids: HashMap<String, HashSet<String>> = HashMap::new();
    if request.remove_comments_and_authors {
        for part in &graph.comment_and_author_parts {
            remove_lower.insert(part.to_ascii_lowercase());
        }
        // Excel VML drawings: strip Note shapes; remove entire VML part + `<legacyDrawing r:id>` only if no form controls remain (O9).
        for (sheet_path, rel_id, vml_path) in &graph.excel_sheet_vmls {
            let bytes =
                read_entry_bounded(&mut archive, vml_path, &mut budget, MAX_XML_PART_BYTES)?;
            match strip_excel_vml_notes(&bytes)? {
                VmlStripOutcome::NoNotes => {}
                VmlStripOutcome::RemoveEntirePart => {
                    remove_lower.insert(vml_path.to_ascii_lowercase());
                    sheet_legacy_drawing_rids
                        .entry(sheet_path.clone())
                        .or_default()
                        .insert(rel_id.clone());
                }
                VmlStripOutcome::StripNotesKeepPart(filtered) => {
                    replace_parts.insert(vml_path.clone(), filtered);
                }
            }
        }
    }

    // 6. SharePoint / document-management customXml removal (preserves bibliography & cover-page props, O11)
    if request.remove_sharepoint_custom_xml {
        for item in &graph.custom_xml_items {
            if matches!(item.class, CustomXmlClass::SharePointOrDocManagement(_)) {
                remove_lower.insert(item.item_part.to_ascii_lowercase());
                if let Some(p) = &item.props_part {
                    remove_lower.insert(p.to_ascii_lowercase());
                }
            }
        }
    }

    // 7. Anonymising tracked changes also drops `word/people.xml`, which lists every reviewer's
    //    name and account details.
    if is_docx
        && request.anonymise_tracked_changes_override
        && let Some(people) = &graph.people_part
    {
        remove_lower.insert(people.to_ascii_lowercase());
    }

    // 8. Parts that nothing in the document refers to (left behind by other tools or older saves).
    if request.remove_unreferenced_parts {
        for part in &graph.unreferenced_parts {
            let lower = part.to_ascii_lowercase();
            if !keep_lower.contains(&lower) {
                remove_lower.insert(lower);
            }
        }
    }

    // 9. Parts only reachable through removed parts go with them (comment pictures, images of
    //    removed VML drawings, customXml properties...), and so do the `.rels` of removed parts.
    if !remove_lower.is_empty() {
        let still_reachable = reachable_without(&graph, &remove_lower);
        for part in &graph.reachable_lower {
            if !still_reachable.contains(part) {
                remove_lower.insert(part.clone());
            }
        }
        let removed_parts: Vec<String> = remove_lower.iter().cloned().collect();
        for part in removed_parts {
            if let Some(entry) = validated.find_entry(&rels_path_for(&part)) {
                remove_lower.insert(entry.name.to_ascii_lowercase());
            }
        }
    }

    // 10. Word parts: block on tracked changes unless the owner chose to anonymise them (O10), then
    //     strip comment anchors, rsids and document ids and anonymise revisions in every kept part.
    let word_opts = if is_docx {
        WordPartOptions {
            strip_comment_anchors: request.remove_comments_and_authors,
            strip_rsids: request.remove_rsids_and_doc_ids,
            strip_doc_ids: request.remove_rsids_and_doc_ids,
            anonymise_revisions: request.anonymise_tracked_changes_override,
        }
    } else {
        WordPartOptions::default()
    };
    let kept_word_parts: Vec<&String> = graph
        .word_xml_parts
        .iter()
        .filter(|p| !remove_lower.contains(&p.to_ascii_lowercase()))
        .collect();
    // Removing files nothing refers to leaves the kept parts, and so their tracked changes, alone:
    // on its own it does not make the request a clean that tracked changes would contradict, so
    // Fresh Document (which removes them since 2026-12-07) blocks only with its rsid option.
    if is_docx && request.is_privacy_clean() && !request.anonymise_tracked_changes_override {
        let mut tracked_count = 0usize;
        let mut deleted_text_count = 0usize;
        for part in &kept_word_parts {
            let bytes = read_entry_bounded(&mut archive, part, &mut budget, MAX_XML_PART_BYTES)?;
            let sig = scan_word_part(&bytes)?;
            tracked_count += sig.tracked_changes();
            deleted_text_count += sig.deleted_text_count;
        }
        if tracked_count > 0 || deleted_text_count > 0 {
            return Err(AppError::TrackedChangesPresent {
                count: tracked_count,
                deleted_text_count,
            });
        }
    }
    if word_opts.any() {
        for part in &kept_word_parts {
            let bytes = read_entry_bounded(&mut archive, part, &mut budget, MAX_XML_PART_BYTES)?;
            if let TransformOutcome::Modified(out) = transform_word_part(&bytes, word_opts)? {
                replace_parts.insert((*part).clone(), out);
            }
        }
    }

    // 11. Excel: the workbook's `x15ac:absPath`, Excel's revision identifiers (`xr:revisionPtr` with
    //     its `documentId`, and the `xr*:uid` of sheets, windows, tables, notes...) in every kept
    //     SpreadsheetML part, and the `<legacyDrawing>` of sheets whose notes were removed. A sheet
    //     can hold far more XML than the whole-part limits allow, so these parts are streamed: each
    //     is read only until something to remove shows up (for a part Excel wrote, its root tag),
    //     and the parts that change are rewritten one event at a time while the archive is copied.
    let mut excel_plans: HashMap<String, ExcelPartPlan> = HashMap::new();
    let mut stream_budget = InflationBudget::new(MAX_STREAMED_INFLATED_BYTES);
    if graph.kind == OoxmlKind::Xlsx {
        let mut candidates: Vec<&String> = graph.excel_xml_parts.iter().collect();
        for sheet in sheet_legacy_drawing_rids.keys() {
            if !candidates.iter().any(|p| p.eq_ignore_ascii_case(sheet)) {
                candidates.push(sheet);
            }
        }
        for part in candidates {
            let Some(entry) = validated.find_entry(part) else {
                return Err(AppError::MalformedPackage);
            };
            if remove_lower.contains(&entry.name.to_ascii_lowercase()) {
                continue;
            }
            let plan = ExcelPartPlan {
                opts: ExcelPartOptions {
                    strip_abs_path: request.remove_excel_abs_path
                        && part.eq_ignore_ascii_case(&graph.main_part),
                    strip_revision_ids: request.remove_rsids_and_doc_ids,
                },
                legacy_drawing_rids: sheet_legacy_drawing_rids
                    .iter()
                    .filter(|(sheet, _)| sheet.eq_ignore_ascii_case(part))
                    .flat_map(|(_, rids)| rids.iter().cloned())
                    .collect(),
            };
            if plan.is_empty() {
                continue;
            }
            let original = open_entry_stream(&mut archive, &validated, part, &mut stream_budget)?;
            if excel_part_has_removable(original, &plan)? {
                excel_plans.insert(entry.name.clone(), plan);
            }
        }
    }

    // 12. Prune `.rels` entries pointing to any removed part (O8), remembering which ids went
    //     from which source part.
    let mut removed_rel_ids: HashMap<String, HashSet<String>> = HashMap::new();
    if !remove_lower.is_empty() {
        for (rels_path, rels) in &graph.rels_files {
            if remove_lower.contains(&rels_path.to_ascii_lowercase()) {
                continue;
            }
            let source_part = source_part_for_rels(rels_path);
            let mut filtered = modified_rels
                .get(rels_path)
                .cloned()
                .unwrap_or_else(|| rels.clone());
            let mut dropped_ids = HashSet::new();
            filtered.items.retain(|rel| {
                let removed = !rel.is_external()
                    && find_target_entry(&validated, &source_part, &rel.target)
                        .is_some_and(|e| remove_lower.contains(&e.name.to_ascii_lowercase()));
                if removed {
                    dropped_ids.insert(rel.id.clone());
                }
                !removed
            });
            if !dropped_ids.is_empty() {
                modified_rels.insert(rels_path.clone(), filtered);
                // Keyed by the part's own archive name: OPC names are case-insensitive, so it can
                // differ in case from the name derived from its `.rels`, and ZIP reads are exact.
                if let Some(source) = validated.find_entry(&source_part) {
                    removed_rel_ids.insert(source.name.clone(), dropped_ids);
                }
            }
        }
        // 13. Prune `[Content_Types].xml` overrides for removed parts (O8): an override goes when
        //     the entry its part name resolves to (decoded name first) was removed.
        if ct.retain_overrides(|part_name| {
            !find_part_entry(&validated, part_name)
                .is_some_and(|e| remove_lower.contains(&e.name.to_ascii_lowercase()))
        }) {
            ct_modified = true;
        }
    }
    // 14. PowerPoint slides point at their modern comments with `p188:commentRel r:id`; drop
    //     those references together with the comment relationships.
    if graph.kind == OoxmlKind::Pptx {
        for (source, ids) in &removed_rel_ids {
            let is_xml = source.to_ascii_lowercase().ends_with(".xml");
            if !is_xml || remove_lower.contains(&source.to_ascii_lowercase()) {
                continue;
            }
            let bytes = match replace_parts.get(source) {
                Some(already) => already.clone(),
                None => read_entry_bounded(&mut archive, source, &mut budget, MAX_XML_PART_BYTES)?,
            };
            if let TransformOutcome::Modified(out) =
                transform_ppt_slide_remove_comment_rels(&bytes, ids)?
            {
                replace_parts.insert(source.clone(), out);
            }
        }
    }
    for (rels_path, rels) in modified_rels {
        replace_parts.insert(rels_path, rels.to_xml_bytes()?);
    }
    if ct_modified && let Some(ct_entry) = validated.find_entry("[Content_Types].xml") {
        replace_parts.insert(ct_entry.name.clone(), ct.to_xml_bytes()?);
    }

    // Build pre-replace invariants before writing (F2).
    if excel_plans
        .keys()
        .any(|name| replace_parts.contains_key(name))
    {
        // No step rewrites an Excel part in memory as well.
        return Err(AppError::Internal);
    }
    let mut unchanged_entries = HashMap::new();
    let mut payload_identical_entries = HashMap::new();
    for entry in &validated.entries {
        let lower = entry.name.to_ascii_lowercase();
        if remove_lower.contains(&lower)
            || replace_parts.contains_key(&entry.name)
            || excel_plans.contains_key(&entry.name)
        {
            continue;
        }
        if request.normalise_zip_timestamps_1980 && !entry.is_office_clean() {
            payload_identical_entries
                .insert(entry.name.clone(), (entry.crc32, entry.uncompressed_size));
        } else {
            unchanged_entries.insert(entry.name.clone(), (entry.crc32, entry.uncompressed_size));
        }
    }
    let mut rewritten_parts: Vec<String> = replace_parts.keys().cloned().collect();
    rewritten_parts.extend(excel_plans.keys().cloned());
    rewritten_parts.extend(add_parts.iter().map(|(name, _)| name.clone()));
    rewritten_parts.sort();

    drop(archive);
    let streamed_names: HashSet<String> = excel_plans.keys().cloned().collect();
    let mut rewrite_excel = |name: &str, original: &mut dyn Read, out: &mut dyn Write| {
        let plan = excel_plans.get(name).ok_or(AppError::Internal)?;
        rewrite_excel_part(original, out, plan)
    };
    let out_w = write_rebuilt_container(
        src_reader,
        &validated,
        dst_writer,
        &remove_lower,
        &replace_parts,
        &add_parts,
        request.normalise_zip_timestamps_1980.then_some(&mut budget),
        Some(StreamedRewrites {
            names: &streamed_names,
            budget: &mut stream_budget,
            rewrite: &mut rewrite_excel,
        }),
    )?;

    let invariants = OoxmlVerifyInvariants {
        unchanged_entries,
        payload_identical_entries,
        deleted_lower: remove_lower,
        expect_all_1980: request.normalise_zip_timestamps_1980,
        rewritten_parts,
        word_postconditions: word_opts,
        expect_no_abs_path: graph.kind == OoxmlKind::Xlsx && request.remove_excel_abs_path,
        expect_no_excel_revision_ids: graph.kind == OoxmlKind::Xlsx
            && request.remove_rsids_and_doc_ids,
        expected_core,
        expected_app,
        removed_rel_ids,
    };
    Ok((out_w, invariants))
}

/// True for either extended-properties relationship type (Transitional or Strict).
fn is_extended_properties_rel(rel_type: &str) -> bool {
    rel_type == REL_EXTENDED_PROPERTIES_TRANSITIONAL || rel_type == REL_EXTENDED_PROPERTIES_STRICT
}

/// A package-level property part the rewrite creates because no package relationship reaches one.
struct NewRootPart {
    default_name: &'static str,
    rel_type: &'static str,
    /// Relationship types that name this kind of part.
    is_same_kind: fn(&str) -> bool,
    content_type: &'static str,
    bytes: Vec<u8>,
}

/// What steps 1 and 2 write for the package-level property parts; the rest of the rewrite plan is
/// added to the same collections afterwards.
struct RootPartWrites {
    replace_parts: HashMap<String, Vec<u8>>,
    add_parts: Vec<(String, Vec<u8>)>,
    modified_rels: HashMap<String, Relationships>,
    ct: ContentTypes,
    ct_modified: bool,
    /// Entries reused for a new property part; never removed as unused.
    keep_lower: HashSet<String>,
}

impl RootPartWrites {
    fn new(ct: ContentTypes) -> Self {
        Self {
            replace_parts: HashMap::new(),
            add_parts: Vec::new(),
            modified_rels: HashMap::new(),
            ct,
            ct_modified: false,
            keep_lower: HashSet::new(),
        }
    }

    /// Writes `part`:
    /// - under `default_name` when no entry has that name; over an entry of that name that nothing
    ///   refers to (left by another tool), which is then kept from removal as unused; or, when a
    ///   part in use already has that name, under the first free `docProps/core1.xml`-style name,
    ///   so no part in use is overwritten;
    /// - with one package relationship of its kind: relationships of the same kind already in
    ///   `_rels/.rels` point at nothing (a working one would have been found) and are dropped;
    /// - with one `[Content_Types].xml` override: overrides already naming that name are dropped.
    fn add_part(
        &mut self,
        validated: &ValidatedContainer,
        graph: &DiscoveredGraph,
        part: NewRootPart,
    ) {
        let name = free_root_part_name(validated, graph, part.default_name);
        if validated.find_entry(&name).is_some() {
            self.keep_lower.insert(name.to_ascii_lowercase());
            self.replace_parts.insert(name.clone(), part.bytes);
        } else {
            self.add_parts.push((name.clone(), part.bytes));
        }
        if let Some(root_rels_entry) = validated.find_entry("_rels/.rels") {
            let root_key = root_rels_entry.name.clone();
            let rels = self
                .modified_rels
                .entry(root_key.clone())
                .or_insert_with(|| graph.rels_files.get(&root_key).cloned().unwrap_or_default());
            rels.items.retain(|rel| !(part.is_same_kind)(&rel.rel_type));
            let next_id = next_unique_rel_id(rels);
            rels.items.push(props::Relationship {
                id: next_id,
                rel_type: part.rel_type.to_owned(),
                target: name.clone(),
                target_mode: None,
                extra_attrs: Vec::new(),
            });
        }
        self.ct.retain_overrides(|part_name| {
            let written = part_name.trim_start_matches('/');
            !(written.eq_ignore_ascii_case(&name)
                || parts::percent_decode_path(written).eq_ignore_ascii_case(&name))
        });
        self.ct.entries.push(props::ContentTypeEntry::Override {
            part_name: format!("/{name}"),
            content_type: part.content_type.to_owned(),
        });
        self.ct_modified = true;
    }
}

/// `default_name` if no entry has it or the entry with it is not used by the document (its
/// actual spelling is returned then); otherwise the first of `stem1.ext`, `stem2.ext`... that is
/// free or unused.
fn free_root_part_name(
    validated: &ValidatedContainer,
    graph: &DiscoveredGraph,
    default_name: &str,
) -> String {
    let (stem, ext) = default_name
        .rsplit_once('.')
        .unwrap_or((default_name, "xml"));
    let usable = |candidate: String| match validated.find_entry(&candidate) {
        None => Some(candidate),
        Some(entry)
            if !graph
                .reachable_lower
                .contains(&entry.name.to_ascii_lowercase()) =>
        {
            Some(entry.name.clone())
        }
        Some(_) => None,
    };
    // At most one candidate per entry can be taken, so one of these is always usable.
    (0..=validated.entries.len())
        .map(|n| {
            if n == 0 {
                default_name.to_owned()
            } else {
                format!("{stem}{n}.{ext}")
            }
        })
        .find_map(usable)
        .unwrap_or_else(|| format!("{stem}{}.{ext}", validated.entries.len() + 1))
}

/// True when a name a relationship target or override part name resolves to, tried in the order
/// discovery tries them (`candidates`: decoded first, then as written), is a part the rewrite
/// deleted. Checked on the output, where deleted parts no longer exist, so a candidate that still
/// exists means the reference resolves to a kept part.
fn resolves_to_deleted(
    out: &ValidatedContainer,
    deleted_lower: &HashSet<String>,
    candidates: [Option<String>; 2],
) -> bool {
    for name in candidates.into_iter().flatten() {
        if out.find_entry(&name).is_some() {
            return false;
        }
        if deleted_lower.contains(&name.to_ascii_lowercase()) {
            return true;
        }
    }
    false
}

/// Parts still reachable from the package relationships once `removed_lower` parts (and every
/// relationship they hold) are gone.
fn reachable_without(graph: &DiscoveredGraph, removed_lower: &HashSet<String>) -> HashSet<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<&str> = VecDeque::from([""]);
    while let Some(source) = queue.pop_front() {
        let targets = graph
            .edges
            .get(source)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for target in targets {
            let lower = target.to_ascii_lowercase();
            if !removed_lower.contains(&lower) && seen.insert(lower) {
                queue.push_back(target);
            }
        }
    }
    seen
}

/// Pre-replace verification gate for staged OOXML outputs (F2, ADR-011). Re-reads the staged file
/// and fails unless:
/// - the ZIP container passes the same strict validation as an input and the ZIP reader agrees
///   with it entry by entry;
/// - every entry meant to be copied has the same name, CRC-32 and uncompressed size;
/// - every removed part is gone and no relationship or `[Content_Types].xml` override points at one;
/// - every part the rewrite wrote is well-formed XML with every namespace prefix declared;
/// - `core.xml` / `app.xml` parse and carry exactly the values the rewrite meant to write;
/// - the requested Word, Excel and archive clean-ups hold in the output.
pub fn verify_ooxml_staged(
    staged_path: &Path,
    invariants: &OoxmlVerifyInvariants,
) -> Result<(), AppError> {
    let mut file = File::open(staged_path)?;
    verify_staged_reader(&mut file, invariants).map_err(|_| AppError::VerificationFailed)
}

fn verify_staged_reader<R: Read + Seek>(
    reader: &mut R,
    invariants: &OoxmlVerifyInvariants,
) -> Result<(), AppError> {
    let validated = validate_zip_container(reader)?;

    if invariants.expect_all_1980
        && (!validated.entries.iter().all(|e| e.is_office_clean())
            || validated.archive_comment_len > 0)
    {
        return Err(AppError::VerificationFailed);
    }

    let out_map = validated.crc_map();
    for (name, expected) in invariants
        .unchanged_entries
        .iter()
        .chain(invariants.payload_identical_entries.iter())
    {
        if out_map.get(name) != Some(expected) {
            return Err(AppError::VerificationFailed);
        }
    }
    for entry in &validated.entries {
        if invariants
            .deleted_lower
            .contains(&entry.name.to_ascii_lowercase())
        {
            return Err(AppError::VerificationFailed);
        }
    }

    let mut archive = open_validated_archive(&mut *reader, &validated)?;
    let mut budget = InflationBudget::default_ooxml();
    let graph = discover_graph(&mut archive, &validated, &mut budget)?;
    // SpreadsheetML parts can be far larger than the whole-part limits: they are checked below, one
    // streamed read each, and skipped by the whole-part checks.
    let excel_lower: HashSet<String> = graph
        .excel_xml_parts
        .iter()
        .chain(&graph.excel_sheets)
        .map(|p| p.to_ascii_lowercase())
        .collect();

    // Every written part must be namespace-well-formed XML.
    for name in &invariants.rewritten_parts {
        if excel_lower.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        let bytes = read_entry_bounded(&mut archive, name, &mut budget, MAX_XML_PART_BYTES)?;
        validate_xml_namespaces(&bytes)?;
    }

    // core.xml and app.xml must parse and, when written, hold exactly the intended values.
    match (&graph.core_part, &invariants.expected_core) {
        (Some(core_part), expected) => {
            let bytes =
                read_entry_bounded(&mut archive, core_part, &mut budget, MAX_XML_PART_BYTES)?;
            let parsed = CoreProperties::parse(&bytes)?;
            if expected.as_ref().is_some_and(|e| !parsed.same_fields(e)) {
                return Err(AppError::VerificationFailed);
            }
        }
        (None, Some(_)) => return Err(AppError::VerificationFailed),
        (None, None) => {}
    }
    match (&graph.app_part, &invariants.expected_app) {
        (Some(app_part), expected) => {
            let bytes =
                read_entry_bounded(&mut archive, app_part, &mut budget, MAX_XML_PART_BYTES)?;
            let parsed = AppProperties::parse(&bytes)?;
            if expected.as_ref().is_some_and(|e| !parsed.same_fields(e)) {
                return Err(AppError::VerificationFailed);
            }
        }
        (None, Some(_)) => return Err(AppError::VerificationFailed),
        (None, None) => {}
    }

    // No walked internal relationship may point to a deleted part.
    for (rels_path, rels) in &graph.rels_files {
        let source = source_part_for_rels(rels_path);
        for rel in &rels.items {
            if rel.is_external() {
                continue;
            }
            let candidates = [
                resolve_target(&source, &rel.target),
                resolve_target_raw(&source, &rel.target),
            ];
            if resolves_to_deleted(&validated, &invariants.deleted_lower, candidates) {
                return Err(AppError::VerificationFailed);
            }
        }
    }

    // No `[Content_Types].xml` Override may point to a deleted part.
    for entry in &graph.content_types.entries {
        if let props::ContentTypeEntry::Override { part_name, .. } = entry {
            let written = part_name.trim_start_matches('/');
            let candidates = [
                Some(parts::percent_decode_path(written)),
                Some(written.to_owned()),
            ];
            if resolves_to_deleted(&validated, &invariants.deleted_lower, candidates) {
                return Err(AppError::VerificationFailed);
            }
        }
    }

    // No kept part may still refer to a relationship id the rewrite removed from it.
    for (source, ids) in &invariants.removed_rel_ids {
        let Some(entry) = validated.find_entry(source) else {
            continue;
        };
        let lower = entry.name.to_ascii_lowercase();
        if !lower.ends_with(".xml") || excel_lower.contains(&lower) {
            continue;
        }
        let name = entry.name.clone();
        let bytes = read_entry_bounded(&mut archive, &name, &mut budget, MAX_XML_PART_BYTES)?;
        if !part_relationship_references(&bytes)?.is_disjoint(ids) {
            return Err(AppError::VerificationFailed);
        }
    }

    // Requested Word clean-ups hold in every Word XML part of the output.
    let post = invariants.word_postconditions;
    if post.any() {
        for part in &graph.word_xml_parts {
            let bytes = read_entry_bounded(&mut archive, part, &mut budget, MAX_XML_PART_BYTES)?;
            let sig = scan_word_part(&bytes)?;
            if (post.strip_rsids && sig.has_rsids())
                || (post.strip_doc_ids && sig.doc_id_count > 0)
                || (post.strip_comment_anchors && sig.comment_anchor_count > 0)
                || (post.anonymise_revisions && sig.revision_identity_count > 0)
            {
                return Err(AppError::VerificationFailed);
            }
        }
    }

    // SpreadsheetML parts, one streamed read each: a written part is namespace-well-formed XML; the
    // folder path and Excel's revision identifiers are gone when their removal was asked for; every
    // `<legacyDrawing>` left in a sheet whose part or relationships changed still points at a
    // relationship of that sheet; and no part refers to a relationship the rewrite removed from it.
    let rewritten_lower: HashSet<String> = invariants
        .rewritten_parts
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();
    let sheets_lower: HashSet<String> = graph
        .excel_sheets
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut stream_budget = InflationBudget::new(MAX_STREAMED_INFLATED_BYTES);
    let mut checked = HashSet::new();
    for part in graph.excel_xml_parts.iter().chain(&graph.excel_sheets) {
        let lower = part.to_ascii_lowercase();
        if !checked.insert(lower.clone()) {
            continue;
        }
        let rewritten = rewritten_lower.contains(&lower);
        let rels_name = rels_path_for(part);
        let touched_sheet = sheets_lower.contains(&lower)
            && (rewritten || rewritten_lower.contains(&rels_name.to_ascii_lowercase()));
        let removed_ids = invariants
            .removed_rel_ids
            .iter()
            .find(|(source, _)| source.eq_ignore_ascii_case(part))
            .map(|(_, ids)| ids);
        let check_abs_path =
            invariants.expect_no_abs_path && part.eq_ignore_ascii_case(&graph.main_part);
        if !(rewritten
            || touched_sheet
            || removed_ids.is_some()
            || check_abs_path
            || invariants.expect_no_excel_revision_ids)
        {
            continue;
        }
        // The ids of the sheet's relationships as written (none when it has no relationships left).
        let sheet_rel_ids: Option<HashSet<String>> = touched_sheet.then(|| {
            graph
                .rels_files
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&rels_name))
                .map(|(_, rels)| rels.items.iter().map(|rel| rel.id.clone()).collect())
                .unwrap_or_default()
        });
        let part_stream = open_entry_stream(&mut archive, &validated, part, &mut stream_budget)?;
        let facts = read_excel_part_facts(
            part_stream,
            ExcelPartQuery {
                check_namespaces: rewritten,
                refs: removed_ids,
                legacy_drawing_ids: sheet_rel_ids.as_ref(),
            },
        )?;
        if (invariants.expect_no_excel_revision_ids && facts.revision_ids > 0)
            || (check_abs_path && facts.abs_paths > 0)
            || facts.refs_found > 0
            || facts.unknown_legacy_drawings > 0
        {
            return Err(AppError::VerificationFailed);
        }
    }

    Ok(())
}

/// Full M2-pipeline OOXML save for a registered [`FileId`]:
/// `open_verified` -> `StagedFile::create_in` -> `rewrite_ooxml_stream` -> `verify_with` ->
/// `commit_staged_file` -> `registry.refresh_after_save` (on both in-place `Ok` and `Err` with `original_after`).
pub fn save_ooxml_edit(
    journal: &Arc<StagingJournal>,
    registry: &FileRegistry,
    id: FileId,
    request: &OoxmlEditRequest,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
    allow_cloud_recall: bool,
) -> Result<ReplaceOutcome, SaveError> {
    let verified_input = registry.open_verified(id, allow_cloud_recall)?;
    let parent = verified_input
        .path
        .parent()
        .ok_or(AppError::Internal)?
        .to_path_buf();
    let hint = verified_input
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ooxml");
    let estimated_bytes = verified_input.snapshot.size;

    let mut staged = StagedFile::create_in(journal, &parent, hint, estimated_bytes)?;
    let invariants = {
        let writer = staged.writer()?;
        let (_, inv) = rewrite_ooxml_stream(verified_input.file, writer, request)?;
        inv
    };
    let verified_staged =
        staged.verify_with(|staged_path| verify_ooxml_staged(staged_path, &invariants))?;

    let is_in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
    match commit_staged_file(
        verified_staged,
        &verified_input.path,
        verified_input.snapshot,
        mode,
        final_os_times,
    ) {
        Ok(outcome) => {
            if is_in_place && let Some(placed) = outcome.placed {
                let _ = registry.refresh_after_save(id, placed);
            }
            Ok(outcome)
        }
        Err(failure) => {
            if let Some(orig_after) = failure.original_after {
                let _ = registry.refresh_after_save(id, orig_after);
            }
            Err(failure)
        }
    }
}

/// An Office save's work and checks without saving (two-phase saves, PLAN M6): the package is rebuilt into
/// a private file in `private_dir`, never beside the original (where a sync program could upload it while
/// the user looks at the changes), checked as a staged file is ([`verify_ooxml_staged`], F2), and read
/// again for the values it changes. `now` dates a Fresh Document.
pub fn prepare_ooxml_save(
    registry: &FileRegistry,
    private_dir: &Path,
    id: FileId,
    request: &OfficeSaveRequest,
    allow_cloud_recall: bool,
    now: SystemTime,
) -> Result<CheckedChange, AppError> {
    let mut verified = registry.open_verified(id, allow_cloud_recall)?;
    let before = read_package(&mut verified.file)?;
    if let OoxmlSupport::InspectOnly { reason } = &before.graph.support {
        return Err(AppError::UnsupportedFormat(reason.clone()));
    }
    let edit = request.to_edit_request(before.graph.kind, now)?;
    if edit.is_noop() {
        return Err(AppError::InvalidProperty(
            "Nothing to change: choose at least one field or clean-up.".to_owned(),
        ));
    }

    std::fs::create_dir_all(private_dir).map_err(AppError::private)?;
    check_free_space(private_dir, verified.snapshot.size.saturating_mul(2))?;
    let extension = verified
        .path
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            (1..=8).contains(&extension.len())
                && extension.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map(str::to_ascii_lowercase);
    let (output, writer) =
        PrivateTempFile::create_with_extension(private_dir, "office-output", extension.as_deref())?;
    verified.file.seek(SeekFrom::Start(0))?;
    let invariants = {
        let (mut writer, invariants) = rewrite_ooxml_stream(&mut verified.file, writer, &edit)?;
        writer.flush().map_err(AppError::private)?;
        invariants
    };
    verify_ooxml_staged(output.path(), &invariants)?;
    let after = read_package(&mut File::open(output.path()).map_err(AppError::private)?)?;

    let mut notes = Vec::new();
    if edit.remove_custom_properties
        && after
            .custom
            .as_ref()
            .is_some_and(CustomProperties::has_sensitivity_labels)
    {
        notes.push(
            "The custom properties were kept: they hold a sensitivity label, which MetaForge never removes."
                .to_owned(),
        );
    }
    let diff = SaveDiff::compare(&package_values(&before), &package_values(&after));
    Ok(CheckedChange {
        id,
        original: verified.path,
        snapshot: verified.snapshot,
        output,
        notes,
        diff,
    })
}

/// Sections of an Office change's diff.
const DIFF_CORE: &str = "Core properties";
const DIFF_APP: &str = "Extended properties";
const DIFF_CUSTOM: &str = "Custom properties";
const DIFF_FINDINGS: &str = "Privacy findings";
const DIFF_PARTS: &str = "Files in the package";
const DIFF_ARCHIVE: &str = "ZIP archive";

/// The values an Office change can alter, as a diff compares them: the document's properties, what
/// inspection finds, the files in the package and the archive's dates.
fn package_values(package: &Package) -> Vec<DiffValue> {
    let mut values = Vec::new();
    let mut text = |section: &str, name: &str, value: Option<String>| {
        if let Some(value) = value {
            values.push(DiffValue::new(section, name, value));
        }
    };
    if let Some(core) = &package.core {
        let date =
            |date: &Option<w3cdtf::OoxmlDate>| date.as_ref().map(|d| d.raw.trim().to_owned());
        text(DIFF_CORE, "Title", core.title.clone());
        text(DIFF_CORE, "Subject", core.subject.clone());
        text(DIFF_CORE, "Author", core.creator.clone());
        text(DIFF_CORE, "Keywords", core.keywords.clone());
        text(DIFF_CORE, "Comments", core.description.clone());
        text(DIFF_CORE, "Last saved by", core.last_modified_by.clone());
        text(DIFF_CORE, "Revision", core.revision.map(|r| r.to_string()));
        text(DIFF_CORE, "Created", date(&core.created));
        text(DIFF_CORE, "Modified", date(&core.modified));
        text(DIFF_CORE, "Last printed", date(&core.last_printed));
        text(DIFF_CORE, "Category", core.category.clone());
        text(DIFF_CORE, "Status", core.content_status.clone());
        text(DIFF_CORE, "Identifier", core.identifier.clone());
        text(DIFF_CORE, "Language", core.language.clone());
        text(DIFF_CORE, "Version", core.version.clone());
    }
    if let Some(app) = &package.app {
        text(DIFF_APP, "Company", app.company.clone());
        text(DIFF_APP, "Manager", app.manager.clone());
        text(
            DIFF_APP,
            "Editing time (minutes)",
            app.total_time.map(|t| t.to_string()),
        );
        text(DIFF_APP, "Application", app.application.clone());
        text(DIFF_APP, "Application version", app.app_version.clone());
        text(DIFF_APP, "Template", app.template.clone());
        text(DIFF_APP, "Hyperlink base", app.hyperlink_base.clone());
    }
    if let Some(custom) = &package.custom {
        for property in &custom.properties {
            text(DIFF_CUSTOM, &property.name, Some(property.value.clone()));
        }
    }
    for finding in &package.findings {
        text(
            DIFF_FINDINGS,
            &finding.title,
            Some(finding.location.clone()),
        );
    }
    for entry in &package.validated.entries {
        text(DIFF_PARTS, &entry.name, Some("present".to_owned()));
    }
    let archive = &package.validated.archive_timestamps;
    let dates = if archive.all_office_1980 {
        "all 1980-01-01 00:00:00, as Office stores them".to_owned()
    } else {
        match (archive.min, archive.max) {
            (Some(min), Some(max)) if min == max => min.to_iso_string(),
            (Some(min), Some(max)) => {
                format!("from {} to {}", min.to_iso_string(), max.to_iso_string())
            }
            _ => "none".to_owned(),
        }
    };
    text(DIFF_ARCHIVE, "Dates of the files", Some(dates));
    let extras = package
        .validated
        .entries
        .iter()
        .filter(|entry| !entry.extra_field_ids.is_empty() || entry.has_comment)
        .count();
    if extras > 0 {
        text(
            DIFF_ARCHIVE,
            "Files with extra fields or comments",
            Some(extras.to_string()),
        );
    }
    values
}

// =================================================================================================
// Graph discovery & detection helpers
// =================================================================================================

/// Walks the package from `/_rels/.rels` through every internal relationship of every reachable
/// part, breadth first, so relationships nested at any depth (chart -> embedded workbook, comment
/// -> picture, header -> external link...) are seen.
fn discover_graph<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    validated: &ValidatedContainer,
    budget: &mut InflationBudget,
) -> Result<DiscoveredGraph, AppError> {
    let ct_name = validated
        .find_entry("[Content_Types].xml")
        .ok_or(AppError::MalformedPackage)?
        .name
        .clone();
    let ct_bytes = read_entry_bounded(archive, &ct_name, budget, MAX_XML_PART_BYTES)?;
    let content_types = ContentTypes::parse(&ct_bytes)?;

    let root_rels_name = validated
        .find_entry("_rels/.rels")
        .ok_or(AppError::MalformedPackage)?
        .name
        .clone();
    let root_rels_bytes = read_entry_bounded(archive, &root_rels_name, budget, MAX_XML_PART_BYTES)?;
    let root_rels = Relationships::parse(&root_rels_bytes)?;

    let mut rels_files = HashMap::new();
    let mut main_rel: Option<(String, String)> = None;
    let mut core_part = None;
    let mut app_part = None;
    let mut custom_part = None;
    let mut thumbnail_parts = Vec::new();
    let mut is_digitally_signed = false;
    let mut label_info_part: Option<String> = None;
    let mut external_rels = Vec::new();
    let mut unknown_rel_types_set: HashSet<String> = HashSet::new();
    let mut excel_sheets = Vec::new();
    let mut excel_sheets_lower: HashSet<String> = HashSet::new();
    let mut ppt_notes_slides = Vec::new();
    let mut comment_and_author_parts = Vec::new();
    let mut people_part = None;
    let mut custom_xml_items = Vec::new();
    let mut excel_sheet_vmls = Vec::new();
    let mut printer_settings_parts = Vec::new();
    let mut pivot_cache_parts = Vec::new();
    let mut external_link_parts = Vec::new();
    let mut excel_change_history_parts = Vec::new();
    let mut embedded_parts = Vec::new();
    let mut vba_parts = Vec::new();
    let mut edges: HashMap<String, Vec<String>> = HashMap::new();
    let mut reachable_lower: HashSet<String> = HashSet::new();
    let mut reachable_in_order: Vec<String> = Vec::new();

    // (source part, its `.rels` archive name, parsed relationships); `""` is the package itself.
    let mut queue: VecDeque<(String, String, Relationships)> = VecDeque::new();
    queue.push_back((String::new(), root_rels_name, root_rels));

    while let Some((source, rels_path, rels)) = queue.pop_front() {
        let is_root = source.is_empty();
        let source_is_sheet = excel_sheets_lower.contains(&source.to_ascii_lowercase());
        for rel in &rels.items {
            let rt = rel.rel_type.as_str();
            let is_attached_template =
                rt == REL_ATTACHED_TEMPLATE_TRANSITIONAL || rt == REL_ATTACHED_TEMPLATE_STRICT;
            if rel.is_external() || is_attached_template {
                external_rels.push((rels_path.clone(), rel.rel_type.clone(), rel.target.clone()));
                if rel.is_external() {
                    continue;
                }
            }
            if is_root && rt == REL_DIGITAL_SIGNATURE_ORIGIN {
                is_digitally_signed = true;
            }
            let is_main_rel = is_root
                && (rt == REL_OFFICE_DOCUMENT_TRANSITIONAL || rt == REL_OFFICE_DOCUMENT_STRICT);
            if resolve_target(&source, &rel.target).is_none() {
                if is_root {
                    return Err(AppError::MalformedPackage);
                }
                continue;
            }
            let Some(actual) =
                find_target_entry(validated, &source, &rel.target).map(|e| e.name.clone())
            else {
                if is_main_rel {
                    return Err(AppError::MalformedPackage);
                }
                continue;
            };
            edges
                .entry(source.clone())
                .or_default()
                .push(actual.clone());

            // VML drawings are tied to the sheet (and relationship id) that uses them.
            if rt == REL_VML_DRAWING_TRANSITIONAL || rt == REL_VML_DRAWING_STRICT {
                if source_is_sheet {
                    excel_sheet_vmls.push((source.clone(), rel.id.clone(), actual.clone()));
                }
            } else if is_main_rel {
                main_rel = Some((rel.rel_type.clone(), actual.clone()));
            } else if is_root && is_core_properties_rel(rt) {
                core_part = Some(actual.clone());
            } else if is_root
                && (rt == REL_EXTENDED_PROPERTIES_TRANSITIONAL
                    || rt == REL_EXTENDED_PROPERTIES_STRICT)
            {
                app_part = Some(actual.clone());
            } else if is_root
                && (rt == REL_CUSTOM_PROPERTIES_TRANSITIONAL || rt == REL_CUSTOM_PROPERTIES_STRICT)
            {
                custom_part = Some(actual.clone());
            } else if is_root && rt == REL_THUMBNAIL {
                thumbnail_parts.push(actual.clone());
            } else if rt == REL_DIGITAL_SIGNATURE_ORIGIN {
                // Flag recorded above.
            } else if rt == REL_LABEL_INFO {
                label_info_part.get_or_insert_with(|| actual.clone());
            } else if is_comment_or_author_rel(rt) {
                if rt == parts::REL_PEOPLE {
                    people_part = Some(actual.clone());
                }
                comment_and_author_parts.push(actual.clone());
            } else if rt == REL_WORKSHEET_TRANSITIONAL || rt == REL_WORKSHEET_STRICT {
                if excel_sheets_lower.insert(actual.to_ascii_lowercase()) {
                    excel_sheets.push(actual.clone());
                }
            } else if rt == REL_NOTES_SLIDE_TRANSITIONAL || rt == REL_NOTES_SLIDE_STRICT {
                ppt_notes_slides.push(actual.clone());
            } else if rt == REL_CUSTOM_XML_TRANSITIONAL || rt == REL_CUSTOM_XML_STRICT {
                if !reachable_lower.contains(&actual.to_ascii_lowercase()) {
                    custom_xml_items.push(inspect_custom_xml_item(
                        archive, validated, budget, &actual,
                    )?);
                }
            } else if rt == REL_PRINTER_SETTINGS_TRANSITIONAL || rt == REL_PRINTER_SETTINGS_STRICT {
                printer_settings_parts.push(actual.clone());
            } else if rt == REL_PIVOT_CACHE_DEF_TRANSITIONAL || rt == REL_PIVOT_CACHE_DEF_STRICT {
                pivot_cache_parts.push(actual.clone());
            } else if rt == REL_EXTERNAL_LINK_TRANSITIONAL || rt == REL_EXTERNAL_LINK_STRICT {
                external_link_parts.push(actual.clone());
            } else if is_excel_change_history_rel(rt) {
                excel_change_history_parts.push(actual.clone());
            } else if rt == REL_EMBEDDED_PACKAGE_TRANSITIONAL
                || rt == REL_EMBEDDED_PACKAGE_STRICT
                || rt == REL_OLE_OBJECT_TRANSITIONAL
                || rt == REL_OLE_OBJECT_STRICT
            {
                embedded_parts.push(actual.clone());
            } else if rt == REL_VBA_PROJECT {
                vba_parts.push(actual.clone());
            } else if !is_known_rel_type(rt) {
                unknown_rel_types_set.insert(rt.to_owned());
            }

            if reachable_lower.insert(actual.to_ascii_lowercase()) {
                reachable_in_order.push(actual.clone());
                if let Some((child_rels_path, child_rels)) =
                    load_part_rels(archive, validated, budget, &actual)?
                {
                    queue.push_back((actual, child_rels_path, child_rels));
                }
            }
        }
        rels_files.insert(rels_path, rels);
    }

    // Also catch digital signatures, and Office's label part, present in the archive without a
    // relationship.
    for entry in &validated.entries {
        let lower = entry.name.to_ascii_lowercase();
        if lower.starts_with("_xmlsignatures/") {
            is_digitally_signed = true;
        }
        if label_info_part.is_none() && entry.name.eq_ignore_ascii_case(LABEL_INFO_PART) {
            label_info_part = Some(entry.name.clone());
        }
    }

    let (main_rel_type, main_part) = main_rel.ok_or(AppError::MalformedPackage)?;
    let main_ct = content_types.content_type_for(&main_part);
    let (kind, support) = classify_main_part(&main_rel_type, main_ct, is_digitally_signed);
    let family = family_of(main_ct);

    let mut word_xml_parts = Vec::new();
    if family == Some(OoxmlFamily::Word) {
        word_xml_parts.push(main_part.clone());
        for part in &reachable_in_order {
            if !part.eq_ignore_ascii_case(&main_part)
                && is_word_xml_content_type(content_types.content_type_for(part))
            {
                word_xml_parts.push(part.clone());
            }
        }
    }
    let mut excel_xml_parts = Vec::new();
    if family == Some(OoxmlFamily::Excel) {
        excel_xml_parts.push(main_part.clone());
        for part in &reachable_in_order {
            if !part.eq_ignore_ascii_case(&main_part)
                && is_spreadsheet_xml_content_type(content_types.content_type_for(part))
            {
                excel_xml_parts.push(part.clone());
            }
        }
        for sheet in &excel_sheets {
            if !excel_xml_parts
                .iter()
                .any(|p| p.eq_ignore_ascii_case(sheet))
            {
                excel_xml_parts.push(sheet.clone());
            }
        }
    }

    // Embedded files and media found by location as well, even when no relationship reaches them.
    for entry in &validated.entries {
        let lower = entry.name.to_ascii_lowercase();
        if lower.contains("/embeddings/") && !lower.ends_with('/') {
            embedded_parts.push(entry.name.clone());
        }
    }
    let media_parts: Vec<String> = validated
        .entries
        .iter()
        .filter(|e| {
            let l = e.name.to_ascii_lowercase();
            l.starts_with("word/media/")
                || l.starts_with("xl/media/")
                || l.starts_with("ppt/media/")
        })
        .map(|e| e.name.clone())
        .collect();

    let unreferenced_parts: Vec<String> = validated
        .entries
        .iter()
        .filter(|e| {
            let lower = e.name.to_ascii_lowercase();
            // The sensitivity label part inspection reports is kept even when nothing refers to it:
            // MetaForge does not remove labels (O5). Any other file nothing reaches is unused,
            // whatever its name or folder.
            if lower.ends_with('/')
                || lower == "[content_types].xml"
                || lower == "_rels/.rels"
                || reachable_lower.contains(&lower)
                || label_info_part.as_deref() == Some(e.name.as_str())
            {
                return false;
            }
            if lower.ends_with(".rels")
                && (lower.starts_with("_rels/") || lower.contains("/_rels/"))
            {
                return !reachable_lower.contains(&source_part_for_rels(&lower));
            }
            true
        })
        .map(|e| e.name.clone())
        .collect();

    dedup_preserve_order(&mut comment_and_author_parts);
    dedup_preserve_order(&mut printer_settings_parts);
    dedup_preserve_order(&mut pivot_cache_parts);
    dedup_preserve_order(&mut external_link_parts);
    dedup_preserve_order(&mut embedded_parts);
    dedup_preserve_order(&mut ppt_notes_slides);
    dedup_preserve_order(&mut vba_parts);

    let mut unknown_rel_types: Vec<String> = unknown_rel_types_set.into_iter().collect();
    unknown_rel_types.sort();

    Ok(DiscoveredGraph {
        kind,
        family,
        support,
        main_part,
        core_part,
        app_part,
        custom_part,
        thumbnail_parts,
        word_xml_parts,
        excel_xml_parts,
        excel_sheets,
        ppt_notes_slides,
        comment_and_author_parts,
        people_part,
        custom_xml_items,
        rels_files,
        excel_sheet_vmls,
        external_rels,
        printer_settings_parts,
        pivot_cache_parts,
        external_link_parts,
        excel_change_history_parts,
        embedded_parts,
        media_parts,
        vba_parts,
        label_info_part,
        unknown_rel_types,
        content_types,
        edges,
        reachable_lower,
        unreferenced_parts,
    })
}

/// True for relationship types the engine knows and treats as ordinary document structure.
/// Strict OOXML types are compared under their Transitional name.
fn is_known_rel_type(rel_type: &str) -> bool {
    if KNOWN_PASSIVE_RELS.contains(&rel_type) {
        return true;
    }
    rel_type
        .strip_prefix(REL_PREFIX_STRICT)
        .is_some_and(|local| {
            let transitional = format!("{REL_PREFIX_TRANSITIONAL}{local}");
            KNOWN_PASSIVE_RELS.contains(&transitional.as_str())
        })
}

/// True for WordprocessingML XML content types (document, header, footer, notes, comments, styles,
/// settings, numbering, glossary...).
fn is_word_xml_content_type(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|ct| {
        let ct = ct.to_ascii_lowercase();
        ct.ends_with("+xml") && (ct.contains("wordprocessingml") || ct.contains("ms-word"))
    })
}

/// True for SpreadsheetML XML content types (workbook, sheets, tables, notes, pivot tables,
/// connections, and Excel's own parts such as slicers and threaded comments).
fn is_spreadsheet_xml_content_type(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|ct| {
        let ct = ct.to_ascii_lowercase();
        ct.ends_with("+xml") && (ct.contains("spreadsheetml") || ct.contains("ms-excel"))
    })
}

fn load_part_rels<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    validated: &ValidatedContainer,
    budget: &mut InflationBudget,
    part: &str,
) -> Result<Option<(String, Relationships)>, AppError> {
    let rels_path = rels_path_for(part);
    let Some(entry) = validated.find_entry(&rels_path) else {
        return Ok(None);
    };
    let name = entry.name.clone();
    let bytes = read_entry_bounded(archive, &name, budget, MAX_XML_PART_BYTES)?;
    let parsed = Relationships::parse(&bytes)?;
    Ok(Some((name, parsed)))
}

fn inspect_custom_xml_item<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    validated: &ValidatedContainer,
    budget: &mut InflationBudget,
    item_part: &str,
) -> Result<CustomXmlPart, AppError> {
    let bytes = read_entry_bounded(archive, item_part, budget, MAX_XML_PART_BYTES)?;
    let class = classify_custom_xml(&bytes)?;
    let mut props_part = None;
    if let Some((_, rels)) = load_part_rels(archive, validated, budget, item_part)? {
        for rel in &rels.items {
            if !rel.is_external()
                && (rel.rel_type == REL_CUSTOM_XML_PROPS_TRANSITIONAL
                    || rel.rel_type == REL_CUSTOM_XML_PROPS_STRICT)
                && let Some(actual) = find_target_entry(validated, item_part, &rel.target)
            {
                props_part = Some(actual.name.clone());
            }
        }
    }
    Ok(CustomXmlPart {
        item_part: item_part.to_owned(),
        props_part,
        class,
    })
}

/// `cleanable`: MetaForge can change the file and no change history stops its clean-ups (see
/// [`explained`]).
fn collect_property_findings(
    core: &Option<CoreProperties>,
    app: &Option<AppProperties>,
    custom: &Option<CustomProperties>,
    cleanable: bool,
    findings: &mut Vec<OoxmlFinding>,
) {
    if let Some(c) = core {
        if c.creator.is_some() || c.last_modified_by.is_some() {
            findings.push(OoxmlFinding {
                id: "ooxml_author_identity",
                severity: PrivacySeverity::High,
                action: FindingAction::Removable,
                location: "docProps/core.xml".to_owned(),
                title: "Author or last-modified-by name present".to_owned(),
                explanation: "Core properties record who created or last saved this document."
                    .to_owned(),
            });
        }
        if c.last_printed.is_some() {
            findings.push(OoxmlFinding {
                id: "ooxml_last_printed",
                severity: PrivacySeverity::Low,
                action: FindingAction::Removable,
                location: "docProps/core.xml".to_owned(),
                title: "Last-printed date recorded".to_owned(),
                explanation: "Core properties include a cp:lastPrinted timestamp.".to_owned(),
            });
        }
    }
    if let Some(a) = app {
        if a.company.is_some() || a.manager.is_some() {
            findings.push(OoxmlFinding {
                id: "ooxml_company_or_manager",
                severity: PrivacySeverity::Medium,
                action: FindingAction::Removable,
                location: "docProps/app.xml".to_owned(),
                title: "Company or Manager field populated".to_owned(),
                explanation: "Extended properties expose organisation or manager names.".to_owned(),
            });
        }
        if let Some(tpl) = &a.template
            && !tpl.eq_ignore_ascii_case("Normal.dotm")
            && !tpl.eq_ignore_ascii_case("Normal")
        {
            findings.push(OoxmlFinding {
                id: "ooxml_custom_template",
                severity: PrivacySeverity::Low,
                action: FindingAction::Removable,
                location: "docProps/app.xml".to_owned(),
                title: "Non-default template name recorded".to_owned(),
                explanation:
                    "Extended properties record the template used to create this document."
                        .to_owned(),
            });
        }
        if a.hyperlink_base
            .as_deref()
            .is_some_and(|h| !h.trim().is_empty())
        {
            findings.push(OoxmlFinding {
                id: "ooxml_hyperlink_base",
                severity: PrivacySeverity::Medium,
                action: FindingAction::Removable,
                location: "docProps/app.xml".to_owned(),
                title: "Hyperlink base address recorded".to_owned(),
                explanation: "Extended properties store a base address for relative links. It can reveal a server, network share or folder path."
                    .to_owned(),
            });
        }
    }
    if let Some(cu) = custom
        && !cu.properties.is_empty()
    {
        let has_labels = cu.has_sensitivity_labels();
        let other_count = cu
            .properties
            .iter()
            .filter(|p| !p.is_sensitivity_label)
            .count();
        if has_labels {
            findings.push(OoxmlFinding {
                id: "ooxml_sensitivity_label_custom_props",
                severity: PrivacySeverity::Medium,
                action: FindingAction::DetectedOnly,
                location: "docProps/custom.xml".to_owned(),
                title: "Microsoft Purview sensitivity label properties detected".to_owned(),
                explanation: "docProps/custom.xml contains MSIP_Label_* classification metadata. MetaForge does not auto-remove sensitivity labels because doing so can violate organisational policy."
                    .to_owned(),
            });
        }
        if other_count > 0 {
            findings.push(OoxmlFinding {
                id: "ooxml_custom_properties",
                severity: PrivacySeverity::Medium,
                action: if has_labels {
                    FindingAction::DetectedOnly
                } else {
                    FindingAction::Removable
                },
                location: "docProps/custom.xml".to_owned(),
                title: format!("{other_count} custom document property(ies)"),
                explanation: explained(
                    "Custom properties can hold internal workflow IDs, client codes, or reviewer notes.",
                    "They are kept because the same part holds a sensitivity label, which MetaForge does not remove.",
                    cleanable && has_labels,
                ),
            });
        }
    }
}

fn collect_graph_and_story_findings<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    validated: &ValidatedContainer,
    graph: &DiscoveredGraph,
    budget: &mut InflationBudget,
    tracked_changes: &mut TrackedChangesSummary,
    findings: &mut Vec<OoxmlFinding>,
) -> Result<(), AppError> {
    // What a clean-up would do is said only for a file MetaForge can change, and a shared workbook's
    // change history stops the presets and most clean-ups (ADR-026).
    let changeable = matches!(graph.support, OoxmlSupport::Supported);
    let history = !graph.excel_change_history_parts.is_empty();
    let cleanable = changeable && !history;
    if !graph.thumbnail_parts.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_thumbnail",
            severity: PrivacySeverity::Medium,
            action: FindingAction::Removable,
            location: graph.thumbnail_parts.join(", "),
            title: "Embedded preview thumbnail present".to_owned(),
            explanation:
                "A cached image preview of the first page/slide is embedded in the package."
                    .to_owned(),
        });
    }
    if !graph.comment_and_author_parts.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_comments_or_authors",
            severity: PrivacySeverity::High,
            action: FindingAction::Removable,
            location: graph.comment_and_author_parts.join(", "),
            title: "Comments or reviewer identities present".to_owned(),
            explanation:
                "Comment and author XML parts store reviewer names, timestamps, and discussion text."
                    .to_owned(),
        });
    }
    if let Some(ppl) = &graph.people_part {
        let bytes = read_entry_bounded(archive, ppl, budget, MAX_XML_PART_BYTES)?;
        let (count, has_presence) = scan_word_people_presence(&bytes)?;
        if has_presence || count > 0 {
            findings.push(OoxmlFinding {
                id: "ooxml_people_presence",
                severity: PrivacySeverity::High,
                action: FindingAction::Removable,
                location: ppl.clone(),
                title: "Word people.xml records author/account identifiers".to_owned(),
                explanation: if has_presence {
                    format!(
                        "Lists {count} author(s) including Microsoft account presenceInfo (provider and user ID)."
                    )
                } else {
                    format!("Lists {count} document author(s) in word/people.xml.")
                },
            });
        }
    }

    // Word part scans (body, headers, footers, notes, comments, styles, settings, glossary...), for
    // every Word file: templates, Strict and signed ones too.
    if graph.family == Some(OoxmlFamily::Word) {
        let mut id_parts = Vec::new();
        let mut field_parts = Vec::new();
        let mut all_fields: HashSet<String> = HashSet::new();
        for part in &graph.word_xml_parts {
            let bytes = read_entry_bounded(archive, part, budget, MAX_XML_PART_BYTES)?;
            let sig = scan_word_part(&bytes)?;
            if sig.has_rsids() || sig.doc_id_count > 0 {
                id_parts.push(part.clone());
            }
            let changes = sig.tracked_changes();
            if changes > 0 || sig.deleted_text_count > 0 {
                tracked_changes.revision_count += changes;
                tracked_changes.deleted_text_count += sig.deleted_text_count;
                tracked_changes.parts.push(part.clone());
            }
            if !sig.sensitive_fields.is_empty() {
                field_parts.push(part.clone());
            }
            for f in sig.sensitive_fields {
                all_fields.insert(f);
            }
        }
        if !id_parts.is_empty() {
            findings.push(OoxmlFinding {
                id: "ooxml_rsids_and_doc_ids",
                severity: PrivacySeverity::Medium,
                action: FindingAction::Removable,
                location: id_parts.join(", "),
                title: "Revision session IDs (rsid) or document IDs present".to_owned(),
                explanation: "Word embeds random editing-session identifiers (w:rsid* / w14:docId / w15:docId) that can link derived documents together."
                    .to_owned(),
            });
        }
        if tracked_changes.revision_count > 0 || tracked_changes.deleted_text_count > 0 {
            findings.push(OoxmlFinding {
                id: "ooxml_tracked_changes",
                severity: PrivacySeverity::High,
                action: FindingAction::DetectedOnly,
                location: tracked_changes.parts.join(", "),
                title: format!(
                    "{} tracked change(s) ({} deleted text segment(s))",
                    tracked_changes.revision_count, tracked_changes.deleted_text_count
                ),
                explanation: explained(
                    "Tracked changes keep reviewer names, dates and deleted text. Accept or reject them in Word before sharing.",
                    "MetaForge will not clean this document unless you choose to replace reviewer names and dates; the changes themselves stay.",
                    changeable,
                ),
            });
        }
        if !all_fields.is_empty() {
            let mut list: Vec<String> = all_fields.into_iter().collect();
            list.sort();
            findings.push(OoxmlFinding {
                id: "ooxml_cached_fields",
                severity: PrivacySeverity::Medium,
                action: FindingAction::DetectedOnly,
                location: field_parts.join(", "),
                title: format!("Cached metadata fields in body ({})", list.join(", ")),
                explanation: "Document body contains Word fields that may display cached author or file-path text even after properties are cleared."
                    .to_owned(),
            });
        }
    }

    // Excel workbook scan, for every workbook made of XML: templates, Strict and signed ones too.
    if graph.family == Some(OoxmlFamily::Excel) {
        let wb_bytes = read_entry_bounded(archive, &graph.main_part, budget, MAX_XML_PART_BYTES)?;
        let sig = scan_excel_workbook(&wb_bytes)?;
        if sig.abs_path.is_some() {
            findings.push(OoxmlFinding {
                id: "ooxml_excel_abs_path",
                severity: PrivacySeverity::High,
                action: FindingAction::Removable,
                location: graph.main_part.clone(),
                title: "Last-saved absolute folder path recorded (x15ac:absPath)".to_owned(),
                explanation: "Excel writes the full local folder path (often including your Windows username) into xl/workbook.xml."
                    .to_owned(),
            });
        }
        // Each part is streamed and read only until its first identifier (for a part Excel wrote,
        // its root tag), so a large workbook is inspected about as quickly as a small one. A part
        // that cannot be read for this is reported; it does not stop the inspection.
        let mut id_parts = Vec::new();
        let mut unread_parts = Vec::new();
        let mut stream_budget = InflationBudget::new(MAX_STREAMED_INFLATED_BYTES);
        let plan = ExcelPartPlan::revision_ids();
        for part in &graph.excel_xml_parts {
            let found = open_entry_stream(archive, validated, part, &mut stream_budget)
                .and_then(|part_stream| excel_part_has_removable(part_stream, &plan));
            match found {
                Ok(true) => id_parts.push(part.clone()),
                Ok(false) => {}
                Err(_) => unread_parts.push(part.clone()),
            }
        }
        if !unread_parts.is_empty() {
            findings.push(OoxmlFinding {
                id: "ooxml_excel_parts_unread",
                severity: PrivacySeverity::Low,
                action: FindingAction::DetectedOnly,
                location: unread_parts.join(", "),
                title: format!(
                    "{} part(s) of the workbook could not be checked for identifiers",
                    unread_parts.len()
                ),
                explanation: explained(
                    "MetaForge could not read these parts to look for Excel's document, sheet and window identifiers: they use an unusual text encoding, are damaged, or hold more data than MetaForge reads in one go.",
                    "A clean-up that removes the identifiers stops rather than leave these parts unchecked.",
                    cleanable,
                ),
            });
        }
        if !id_parts.is_empty() {
            findings.push(OoxmlFinding {
                id: "ooxml_excel_revision_ids",
                severity: PrivacySeverity::Medium,
                action: FindingAction::Removable,
                location: id_parts.join(", "),
                title: "Document, sheet and window identifiers present (xr:revisionPtr, xr:uid)"
                    .to_owned(),
                explanation: "Excel records an identifier for the workbook (documentId) and for each sheet, window, table and note. A copy keeps them, so they can link it to the workbook it came from."
                    .to_owned(),
            });
        }
        if !sig.hidden_sheets.is_empty() {
            findings.push(OoxmlFinding {
                id: "ooxml_excel_hidden_sheets",
                severity: PrivacySeverity::Medium,
                action: FindingAction::DetectedOnly,
                location: graph.main_part.clone(),
                title: format!("{} hidden worksheet(s)", sig.hidden_sheets.len()),
                explanation: "Hidden or veryHidden worksheets remain inside the workbook and are not removed automatically."
                    .to_owned(),
            });
        }
    }

    // A shared workbook's change history (legacy Track Changes), which stops a clean-up.
    if !graph.excel_change_history_parts.is_empty() {
        let mut parts = graph.excel_change_history_parts.clone();
        parts.sort();
        parts.dedup();
        findings.push(OoxmlFinding {
            id: "ooxml_excel_change_history",
            severity: PrivacySeverity::High,
            action: FindingAction::DetectedOnly,
            location: parts.join(", "),
            title: "Shared-workbook change history present (legacy Track Changes)".to_owned(),
            explanation: explained(
                "Excel's legacy Track Changes keeps a log of the workbook's changes: who made each one, when, and what the cells held before. Excel deletes it when change tracking for the workbook is turned off.",
                "MetaForge does not change this log, so until it is gone Corporate Clean and Fresh Document stop, and so do the clean-ups of Edit properties other than removing unused files and storing archive dates as Office does. The workbook's properties can still be changed.",
                changeable,
            ),
        });
    }

    // PowerPoint speaker notes scan
    if !graph.ppt_notes_slides.is_empty() {
        let mut with_text = Vec::new();
        for note in &graph.ppt_notes_slides {
            let bytes = read_entry_bounded(archive, note, budget, MAX_XML_PART_BYTES)?;
            if ppt_notes_slide_has_text(&bytes)? {
                with_text.push(note.clone());
            }
        }
        if !with_text.is_empty() {
            findings.push(OoxmlFinding {
                id: "ooxml_ppt_speaker_notes",
                severity: PrivacySeverity::Medium,
                action: FindingAction::DetectedOnly,
                location: with_text.join(", "),
                title: format!("Speaker notes on {} slide(s)", with_text.len()),
                explanation: "Presentation contains non-empty speaker notes. MetaForge detects them but does not remove slide notes in v1."
                    .to_owned(),
            });
        }
    }

    // customXml classification findings (O11)
    for item in &graph.custom_xml_items {
        match &item.class {
            CustomXmlClass::SharePointOrDocManagement(_) => {
                findings.push(OoxmlFinding {
                    id: "ooxml_sharepoint_custom_xml",
                    severity: PrivacySeverity::Medium,
                    action: FindingAction::Removable,
                    location: item.item_part.clone(),
                    title: "SharePoint / document-management customXml metadata".to_owned(),
                    explanation: explained(
                        "Stores SharePoint or server content-type metadata.",
                        "A clean-up can remove it without affecting citations.",
                        cleanable,
                    ),
                });
            }
            CustomXmlClass::Bibliography => {
                findings.push(OoxmlFinding {
                    id: "ooxml_bibliography_custom_xml",
                    severity: PrivacySeverity::Low,
                    action: FindingAction::DetectedOnly,
                    location: item.item_part.clone(),
                    title: "Bibliography / citations customXml preserved".to_owned(),
                    explanation: "Contains Word citation sources; MetaForge preserves this part so references do not break."
                        .to_owned(),
                });
            }
            CustomXmlClass::CoverPageProps | CustomXmlClass::Other(_) => {
                findings.push(OoxmlFinding {
                    id: "ooxml_other_custom_xml",
                    severity: PrivacySeverity::Low,
                    action: FindingAction::DetectedOnly,
                    location: item.item_part.clone(),
                    title: "Custom XML data part detected".to_owned(),
                    explanation:
                        "May back cover-page properties or content controls; preserved in v1."
                            .to_owned(),
                });
            }
        }
    }

    // Remaining broad detectors (O5)
    if let Some(label_part) = &graph.label_info_part {
        findings.push(OoxmlFinding {
            id: "ooxml_sensitivity_label_part",
            severity: PrivacySeverity::Medium,
            action: FindingAction::DetectedOnly,
            location: label_part.clone(),
            title: "Sensitivity label part present".to_owned(),
            explanation: "Classification label metadata is preserved to avoid breaching organisational policy."
                .to_owned(),
        });
    }
    if !graph.external_rels.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_external_relationships",
            severity: PrivacySeverity::Medium,
            action: FindingAction::DetectedOnly,
            location: graph
                .external_rels
                .iter()
                .map(|(r, _, _)| r.as_str())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", "),
            title: format!("{} external link or attached template relationship(s)", graph.external_rels.len()),
            explanation: "External relationships (TargetMode=\"External\") can record remote URLs, UNC shares, or local template paths."
                .to_owned(),
        });
    }
    if !graph.printer_settings_parts.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_printer_settings",
            severity: PrivacySeverity::Low,
            action: FindingAction::DetectedOnly,
            location: graph.printer_settings_parts.join(", "),
            title: "Embedded printer settings binary present".to_owned(),
            explanation: "Printer settings blobs can contain local or network printer queue names."
                .to_owned(),
        });
    }
    if !graph.pivot_cache_parts.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_pivot_caches",
            severity: PrivacySeverity::High,
            action: FindingAction::DetectedOnly,
            location: graph.pivot_cache_parts.join(", "),
            title: format!(
                "{} PivotTable cache(s) detected",
                graph.pivot_cache_parts.len()
            ),
            explanation: "Pivot caches can retain a copy of source spreadsheet data.".to_owned(),
        });
    }
    if !graph.external_link_parts.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_excel_external_links",
            severity: PrivacySeverity::Medium,
            action: FindingAction::DetectedOnly,
            location: graph.external_link_parts.join(", "),
            title: format!(
                "{} external workbook link(s)",
                graph.external_link_parts.len()
            ),
            explanation:
                "External workbook links can expose paths and cached values from other files."
                    .to_owned(),
        });
    }
    if !graph.embedded_parts.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_embedded_objects",
            severity: PrivacySeverity::Medium,
            action: FindingAction::DetectedOnly,
            location: graph.embedded_parts.join(", "),
            title: format!(
                "{} embedded file(s) or OLE object(s)",
                graph.embedded_parts.len()
            ),
            explanation:
                "Embedded workbooks behind charts or OLE objects can carry their own metadata."
                    .to_owned(),
        });
    }
    if !graph.media_parts.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_embedded_media",
            severity: PrivacySeverity::Low,
            action: FindingAction::DetectedOnly,
            location: format!("{} media file(s)", graph.media_parts.len()),
            title: format!("{} embedded media file(s)", graph.media_parts.len()),
            explanation: "Embedded images/media inside the archive may carry their own EXIF metadata (not stripped in v1)."
                .to_owned(),
        });
    }
    if !graph.vba_parts.is_empty() {
        findings.push(OoxmlFinding {
            id: "ooxml_vba_macros",
            severity: PrivacySeverity::Medium,
            action: FindingAction::DetectedOnly,
            location: graph.vba_parts.join(", "),
            title: "VBA macro project present".to_owned(),
            explanation: "This file contains macros. MetaForge can show the metadata of files with macros but does not change them."
                .to_owned(),
        });
    }
    if !graph.unreferenced_parts.is_empty() {
        const SHOWN: usize = 10;
        let mut location = graph
            .unreferenced_parts
            .iter()
            .take(SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if graph.unreferenced_parts.len() > SHOWN {
            location.push_str(&format!(
                " and {} more",
                graph.unreferenced_parts.len() - SHOWN
            ));
        }
        findings.push(OoxmlFinding {
            id: "ooxml_unreferenced_parts",
            severity: PrivacySeverity::Medium,
            action: FindingAction::Removable,
            location,
            title: format!(
                "{} file(s) inside the package that the document does not use",
                graph.unreferenced_parts.len()
            ),
            explanation: explained(
                "Nothing in the document refers to these files, so Office never shows them, but they can still hold old content or metadata.",
                if history {
                    "Edit properties removes them with \"Files inside the document that nothing in it uses\"; the workbook's change history stops Corporate Clean and Fresh Document."
                } else {
                    "Corporate Clean and Fresh Document remove them, and so does Edit properties with \"Files inside the document that nothing in it uses\"."
                },
                changeable,
            ),
        });
    }
    if validated.has_zip_comments() {
        findings.push(OoxmlFinding {
            id: "ooxml_zip_comments",
            severity: PrivacySeverity::Low,
            action: FindingAction::Removable,
            location: "ZIP container".to_owned(),
            title: "Comments stored in the ZIP container".to_owned(),
            explanation: explained(
                "The file's ZIP container carries comment text outside the document content.",
                if history {
                    "Edit properties removes it with \"Store archive dates as Office does\"; the workbook's change history stops Corporate Clean and Fresh Document."
                } else {
                    "Corporate Clean and Fresh Document remove it, and so does Edit properties with \"Store archive dates as Office does\"."
                },
                changeable,
            ),
        });
    }
    if !validated.archive_timestamps.all_office_1980 {
        findings.push(OoxmlFinding {
            id: "ooxml_non_1980_zip_times",
            severity: PrivacySeverity::Low,
            action: FindingAction::Removable,
            location: "ZIP central directory".to_owned(),
            title: "Archive entries carry non-1980 timestamps".to_owned(),
            explanation: explained(
                "Office writes 1980-01-01 on every ZIP entry; other dates show when, and on what kind of system, the file was last written.",
                if history {
                    "Edit properties dates them as Office does with \"Store archive dates as Office does\"; the workbook's change history stops Corporate Clean and Fresh Document."
                } else {
                    "Corporate Clean and Fresh Document date them as Office does, and so does Edit properties with \"Store archive dates as Office does\"."
                },
                changeable,
            ),
        });
    }
    Ok(())
}

/// A finding's explanation, with the sentence saying what removes it only when MetaForge can change the
/// file (an inspect-only file is not changed by any action).
fn explained(text: &str, remedy: &str, changeable: bool) -> String {
    if changeable {
        format!("{text} {remedy}")
    } else {
        text.to_owned()
    }
}

fn build_internal_timestamp_entries(
    kind: OoxmlKind,
    core: &Option<CoreProperties>,
) -> Vec<InternalTimestampEntry> {
    let Some(c) = core else {
        return Vec::new();
    };
    let producer = match kind {
        OoxmlKind::Docx | OoxmlKind::MacroEnabledDoc => TimestampProducer::Word,
        OoxmlKind::Xlsx | OoxmlKind::MacroEnabledSheet => TimestampProducer::Excel,
        OoxmlKind::Pptx | OoxmlKind::MacroEnabledDeck => TimestampProducer::PowerPoint,
        _ => TimestampProducer::Unknown,
    };
    let mut entries = Vec::new();
    if let Some(created) = &c.created {
        entries.push(InternalTimestampEntry {
            group: "OOXML".to_owned(),
            tag: "dcterms:created".to_owned(),
            kind: TimestampKind::Created,
            producer,
            value: created.typed,
            writable: true,
        });
    }
    if let Some(modified) = &c.modified {
        entries.push(InternalTimestampEntry {
            group: "OOXML".to_owned(),
            tag: "dcterms:modified".to_owned(),
            kind: TimestampKind::Modified,
            producer,
            value: modified.typed,
            writable: true,
        });
    }
    if let Some(printed) = &c.last_printed {
        entries.push(InternalTimestampEntry {
            group: "OOXML".to_owned(),
            tag: "cp:lastPrinted".to_owned(),
            kind: TimestampKind::LastPrinted,
            producer,
            value: printed.typed,
            writable: true,
        });
    }
    entries
}

fn has_any_core_set(req: &OoxmlEditRequest) -> bool {
    matches!(req.title, FieldEdit::Set { .. })
        || matches!(req.subject, FieldEdit::Set { .. })
        || matches!(req.creator, FieldEdit::Set { .. })
        || matches!(req.keywords, FieldEdit::Set { .. })
        || matches!(req.description, FieldEdit::Set { .. })
        || matches!(req.last_modified_by, FieldEdit::Set { .. })
        || matches!(req.revision, FieldEdit::Set { .. })
        || matches!(req.created, FieldEdit::Set { .. })
        || matches!(req.modified, FieldEdit::Set { .. })
        || matches!(req.last_printed, FieldEdit::Set { .. })
}

fn has_any_app_set(req: &OoxmlEditRequest) -> bool {
    matches!(req.company, FieldEdit::Set { .. })
        || matches!(req.manager, FieldEdit::Set { .. })
        || matches!(req.template, FieldEdit::Set { .. })
        || matches!(req.total_time, FieldEdit::Set { .. })
        || matches!(req.application, FieldEdit::Set { .. })
        || matches!(req.app_version, FieldEdit::Set { .. })
        || matches!(req.hyperlink_base, FieldEdit::Set { .. })
}

fn next_unique_rel_id(rels: &Relationships) -> String {
    let existing: HashSet<&str> = rels.items.iter().map(|r| r.id.as_str()).collect();
    let mut n = 1usize;
    loop {
        let candidate = format!("rId{n}");
        if !existing.contains(candidate.as_str()) {
            return candidate;
        }
        n += 1;
    }
}

fn apply_field<T: Clone>(slot: &mut Option<T>, edit: &FieldEdit<T>) {
    match edit {
        FieldEdit::Leave => {}
        FieldEdit::Clear => *slot = None,
        FieldEdit::Set { value } => *slot = Some(value.clone()),
    }
}

fn apply_core_edits(core: &mut CoreProperties, req: &OoxmlEditRequest) {
    apply_field(&mut core.title, &req.title);
    apply_field(&mut core.subject, &req.subject);
    apply_field(&mut core.creator, &req.creator);
    apply_field(&mut core.keywords, &req.keywords);
    apply_field(&mut core.description, &req.description);
    apply_field(&mut core.last_modified_by, &req.last_modified_by);
    apply_field(&mut core.revision, &req.revision);
    apply_field(&mut core.created, &req.created);
    apply_field(&mut core.modified, &req.modified);
    apply_field(&mut core.last_printed, &req.last_printed);
}

fn apply_app_edits(app: &mut AppProperties, req: &OoxmlEditRequest) {
    apply_field(&mut app.company, &req.company);
    apply_field(&mut app.manager, &req.manager);
    apply_field(&mut app.template, &req.template);
    apply_field(&mut app.total_time, &req.total_time);
    apply_field(&mut app.application, &req.application);
    apply_field(&mut app.app_version, &req.app_version);
    apply_field(&mut app.hyperlink_base, &req.hyperlink_base);
}

/// Inverse of [`parts::rels_path_for`]: `"_rels/.rels"` -> `""`,
/// `"word/_rels/document.xml.rels"` -> `"word/document.xml"`.
fn source_part_for_rels(rels_path: &str) -> String {
    if rels_path.eq_ignore_ascii_case("_rels/.rels") {
        return String::new();
    }
    if let Some((prefix, file_rels)) = rels_path.rsplit_once("/_rels/") {
        let file = file_rels.strip_suffix(".rels").unwrap_or(file_rels);
        format!("{prefix}/{file}")
    } else if let Some(file_rels) = rels_path.strip_prefix("_rels/") {
        file_rels
            .strip_suffix(".rels")
            .unwrap_or(file_rels)
            .to_owned()
    } else {
        String::new()
    }
}

fn dedup_preserve_order(items: &mut Vec<String>) {
    let mut seen = HashSet::new();
    items.retain(|s| seen.insert(s.to_ascii_lowercase()));
}
