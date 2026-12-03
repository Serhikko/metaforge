//! Native Rust Microsoft Office OOXML engine (`.docx`, `.xlsx`, `.pptx`)
//! (ADR-003, ADR-011, ADR-013, PLAN.md §5.1).

pub mod container;
pub mod detect;
pub mod ole2;
pub mod parts;
pub mod presets;
pub mod props;
pub mod story;
pub mod w3cdtf;
pub mod xml_guard;

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use serde::Serialize;
use zip::ZipArchive;

use crate::engines::timestamps::precision::TimestampProducer;
use crate::engines::timestamps::rules::{
    InternalTimestampEntry, OsTimestampReport, TimestampKind, TimestampReport,
};
use crate::engines::timestamps::{build_timestamp_report, read_os_timestamps};
use crate::error::AppError;
use crate::platform;
use crate::registry::{FileId, FileRegistry};
use crate::safety::replace::{
    ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps, commit_staged_file,
};
use crate::safety::staging::{StagedFile, StagingJournal};

use container::{
    InflationBudget, MAX_XML_PART_BYTES, ValidatedContainer, read_entry_bounded,
    validate_zip_container, write_rebuilt_container,
};
use detect::{
    FindingAction, OoxmlCoverageMatrix, OoxmlFinding, PrivacySeverity, TrackedChangesSummary,
    coverage_matrix_for,
};
use parts::{
    OoxmlKind, OoxmlSupport, REL_ATTACHED_TEMPLATE_STRICT, REL_ATTACHED_TEMPLATE_TRANSITIONAL,
    REL_CORE_PROPERTIES, REL_CUSTOM_PROPERTIES_STRICT, REL_CUSTOM_PROPERTIES_TRANSITIONAL,
    REL_CUSTOM_XML_PROPS_STRICT, REL_CUSTOM_XML_PROPS_TRANSITIONAL, REL_CUSTOM_XML_STRICT,
    REL_CUSTOM_XML_TRANSITIONAL, REL_DIGITAL_SIGNATURE_ORIGIN, REL_EMBEDDED_PACKAGE_STRICT,
    REL_EMBEDDED_PACKAGE_TRANSITIONAL, REL_EXTENDED_PROPERTIES_STRICT,
    REL_EXTENDED_PROPERTIES_TRANSITIONAL, REL_EXTERNAL_LINK_STRICT, REL_EXTERNAL_LINK_TRANSITIONAL,
    REL_LABEL_INFO, REL_NOTES_SLIDE_STRICT, REL_NOTES_SLIDE_TRANSITIONAL,
    REL_OFFICE_DOCUMENT_STRICT, REL_OFFICE_DOCUMENT_TRANSITIONAL, REL_OLE_OBJECT_STRICT,
    REL_OLE_OBJECT_TRANSITIONAL, REL_PIVOT_CACHE_DEF_STRICT, REL_PIVOT_CACHE_DEF_TRANSITIONAL,
    REL_PRINTER_SETTINGS_STRICT, REL_PRINTER_SETTINGS_TRANSITIONAL, REL_SETTINGS_STRICT,
    REL_SETTINGS_TRANSITIONAL, REL_SLIDE_STRICT, REL_SLIDE_TRANSITIONAL, REL_THUMBNAIL,
    REL_VBA_PROJECT, REL_VML_DRAWING_STRICT, REL_VML_DRAWING_TRANSITIONAL, REL_WORKSHEET_STRICT,
    REL_WORKSHEET_TRANSITIONAL, classify_main_part, is_comment_or_author_rel, is_word_story_rel,
    rels_path_for, resolve_target,
};
use presets::{FieldEdit, OoxmlEditRequest};
use props::{AppProperties, ContentTypes, CoreProperties, CustomProperties, Relationships};
use story::{
    CustomXmlClass, TransformOutcome, VmlStripOutcome, WordStoryTransformOptions,
    classify_custom_xml, ppt_notes_slide_has_text, scan_excel_workbook, scan_word_people_presence,
    scan_word_settings, scan_word_story, strip_excel_vml_notes,
    transform_excel_sheet_remove_legacy_drawing, transform_excel_workbook, transform_word_settings,
    transform_word_story,
};

/// Known OPC relationship type URIs recognised by the v1 OOXML engine; any other relationship
/// encountered on walked parts is reported in `unknown_relationship_types` (O1).
const KNOWN_PASSIVE_RELS: &[&str] = &[
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/stylesWithEffects",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/webSettings",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/fontTable",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/calcChain",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/drawing",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/table",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/chart",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesMaster",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/handoutMaster",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/presProps",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/viewProps",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/tableStyles",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/glossaryDocument",
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/metadata/core-properties",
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

/// Discovered OOXML package graph walked strictly from `/_rels/.rels` (O1).
#[derive(Clone, Debug)]
struct DiscoveredGraph {
    kind: OoxmlKind,
    support: OoxmlSupport,
    main_part: String,
    core_part: Option<String>,
    app_part: Option<String>,
    custom_part: Option<String>,
    thumbnail_parts: Vec<String>,
    settings_part: Option<String>,
    word_story_parts: Vec<String>,
    ppt_notes_slides: Vec<String>,
    comment_and_author_parts: Vec<String>,
    people_part: Option<String>,
    custom_xml_items: Vec<CustomXmlPart>,
    /// All parsed `.rels` files keyed by their exact archive entry path.
    rels_files: HashMap<String, Relationships>,
    /// Excel VML drawings per sheet: `(sheet_path, rel_id, vml_part_path)`.
    excel_sheet_vmls: Vec<(String, String, String)>,
    /// Broadly detected non-removable / privacy-relevant parts.
    external_rels: Vec<(String, String, String)>, // (rels_file, rel_type, target)
    printer_settings_parts: Vec<String>,
    pivot_cache_parts: Vec<String>,
    external_link_parts: Vec<String>,
    embedded_parts: Vec<String>,
    media_parts: Vec<String>,
    has_vba_macros: bool,
    has_label_info_part: bool,
    unknown_rel_types: Vec<String>,
    content_types: ContentTypes,
}

#[derive(Clone, Debug)]
struct CustomXmlPart {
    item_part: String,
    props_part: Option<String>,
    rels_part: Option<String>,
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
    /// If true, every entry in the staged output must carry `1980-01-01 00:00:00`.
    pub expect_all_1980: bool,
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
    reject_zip_pdf_polyglot(reader)?;
    let validated = validate_zip_container(reader)?;
    reader.seek(SeekFrom::Start(0))?;
    let mut archive = ZipArchive::new(reader).map_err(|_| AppError::MalformedPackage)?;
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

    collect_property_findings(&core, &app, &custom, &mut findings);
    collect_graph_and_story_findings(
        &mut archive,
        &validated,
        &graph,
        &mut budget,
        &mut tracked_changes,
        &mut findings,
    )?;

    let internal_times = build_internal_timestamp_entries(graph.kind, &core);
    let timestamps = build_timestamp_report(
        os_times,
        internal_times,
        Some(validated.archive_timestamps.clone()),
    );

    Ok(OoxmlInspectReport {
        kind: graph.kind,
        support: graph.support.clone(),
        main_part: graph.main_part.clone(),
        core,
        app,
        custom,
        timestamps,
        tracked_changes,
        findings,
        unknown_relationship_types: graph.unknown_rel_types,
        coverage: coverage_matrix_for(graph.kind),
    })
}

/// Pure stream-to-stream OOXML rewrite returning the invariants that [`verify_ooxml_staged`] asserts.
pub fn rewrite_ooxml_stream<R: Read + Seek, W: Write + Seek>(
    mut src_reader: R,
    dst_writer: W,
    request: &OoxmlEditRequest,
) -> Result<(W, OoxmlVerifyInvariants), AppError> {
    reject_zip_pdf_polyglot(&mut src_reader)?;
    let validated = validate_zip_container(&mut src_reader)?;
    src_reader.seek(SeekFrom::Start(0))?;
    let mut archive = ZipArchive::new(&mut src_reader).map_err(|_| AppError::MalformedPackage)?;
    let mut budget = InflationBudget::default_ooxml();

    let graph = discover_graph(&mut archive, &validated, &mut budget)?;
    if let OoxmlSupport::InspectOnly { reason } = &graph.support {
        return Err(AppError::UnsupportedFormat(reason.clone()));
    }

    // No-op request: raw-copy every entry in original order without mutating any XML (T2 #4).
    if request.is_noop() {
        let crc_map = validated.crc_map();
        drop(archive);
        src_reader.seek(SeekFrom::Start(0))?;
        let out_w = write_rebuilt_container(
            src_reader,
            &validated,
            dst_writer,
            &HashSet::new(),
            &HashMap::new(),
            &[],
            false,
        )?;
        let invariants = OoxmlVerifyInvariants {
            unchanged_entries: crc_map,
            payload_identical_entries: HashMap::new(),
            deleted_lower: HashSet::new(),
            expect_all_1980: false,
        };
        return Ok((out_w, invariants));
    }

    // Check tracked changes BEFORE mutating anything when cleaning a Word document (O10).
    let mut tracked_count = 0usize;
    let mut deleted_text_count = 0usize;
    let is_privacy_clean = request.remove_comments_and_authors
        || request.remove_rsids_and_doc_ids
        || request.remove_custom_properties
        || request.remove_thumbnail
        || request.remove_sharepoint_custom_xml;
    if graph.kind == OoxmlKind::Docx && is_privacy_clean {
        for part in &graph.word_story_parts {
            let bytes = read_entry_bounded(&mut archive, part, &mut budget, MAX_XML_PART_BYTES)?;
            let sig = scan_word_story(&bytes)?;
            tracked_count += sig.tracked_change_count;
            deleted_text_count += sig.deleted_text_count;
        }
        if tracked_count > 0 && !request.anonymise_tracked_changes_override {
            return Err(AppError::TrackedChangesPresent {
                count: tracked_count,
                deleted_text_count,
            });
        }
    }

    let mut remove_lower: HashSet<String> = HashSet::new();
    let mut replace_parts: HashMap<String, Vec<u8>> = HashMap::new();
    let mut add_parts: Vec<(String, Vec<u8>)> = Vec::new();
    let mut modified_rels: HashMap<String, Relationships> = HashMap::new();
    let mut ct_modified = false;
    let mut ct = graph.content_types.clone();

    // 1. Core properties edit (docProps/core.xml)
    if let Some(core_part) = &graph.core_part {
        let orig_bytes =
            read_entry_bounded(&mut archive, core_part, &mut budget, MAX_XML_PART_BYTES)?;
        let orig = CoreProperties::parse(&orig_bytes)?;
        let mut updated = orig.clone();
        apply_core_edits(&mut updated, request);
        if updated != orig {
            replace_parts.insert(core_part.clone(), updated.to_xml_bytes()?);
        }
    } else if has_any_core_set(request) {
        let mut created_core = CoreProperties::default();
        apply_core_edits(&mut created_core, request);
        let core_path = "docProps/core.xml".to_owned();
        add_parts.push((core_path.clone(), created_core.to_xml_bytes()?));
        if let Some(root_rels_entry) = validated.find_entry("_rels/.rels") {
            let root_key = root_rels_entry.name.clone();
            let rels = modified_rels
                .entry(root_key.clone())
                .or_insert_with(|| graph.rels_files.get(&root_key).cloned().unwrap_or_default());
            let next_id = next_unique_rel_id(rels);
            rels.items.push(props::Relationship {
                id: next_id,
                rel_type: REL_CORE_PROPERTIES.to_owned(),
                target: core_path,
                target_mode: None,
                extra_attrs: Vec::new(),
            });
        }
        ct.entries.push(props::ContentTypeEntry::Override {
            part_name: "/docProps/core.xml".to_owned(),
            content_type: "application/vnd.openxmlformats-package.core-properties+xml".to_owned(),
        });
        ct_modified = true;
    }

    // 2. App properties edit (docProps/app.xml)
    if let Some(app_part) = &graph.app_part {
        let orig_bytes =
            read_entry_bounded(&mut archive, app_part, &mut budget, MAX_XML_PART_BYTES)?;
        let orig = AppProperties::parse(&orig_bytes)?;
        let mut updated = orig.clone();
        apply_app_edits(&mut updated, request);
        if updated != orig {
            replace_parts.insert(app_part.clone(), updated.to_xml_bytes()?);
        }
    } else if has_any_app_set(request) {
        let mut created_app = AppProperties::default();
        apply_app_edits(&mut created_app, request);
        let app_path = "docProps/app.xml".to_owned();
        add_parts.push((app_path.clone(), created_app.to_xml_bytes()?));
        if let Some(root_rels_entry) = validated.find_entry("_rels/.rels") {
            let root_key = root_rels_entry.name.clone();
            let rels = modified_rels
                .entry(root_key.clone())
                .or_insert_with(|| graph.rels_files.get(&root_key).cloned().unwrap_or_default());
            let next_id = next_unique_rel_id(rels);
            rels.items.push(props::Relationship {
                id: next_id,
                rel_type: REL_EXTENDED_PROPERTIES_TRANSITIONAL.to_owned(),
                target: app_path,
                target_mode: None,
                extra_attrs: Vec::new(),
            });
        }
        ct.entries.push(props::ContentTypeEntry::Override {
            part_name: "/docProps/app.xml".to_owned(),
            content_type: "application/vnd.openxmlformats-officedocument.extended-properties+xml"
                .to_owned(),
        });
        ct_modified = true;
    }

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
            // Also remove a comment part's own `.rels` if present.
            let sub_rels = rels_path_for(part);
            if validated.find_entry(&sub_rels).is_some() {
                remove_lower.insert(sub_rels.to_ascii_lowercase());
            }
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
                if let Some(r) = &item.rels_part {
                    remove_lower.insert(r.to_ascii_lowercase());
                }
            }
        }
    }

    // 7. Word story parts (comment anchors, rsids, tracked-change author/date anonymisation) + settings.xml
    if graph.kind == OoxmlKind::Docx {
        let story_opts = WordStoryTransformOptions {
            strip_comment_anchors: request.remove_comments_and_authors,
            strip_rsids: request.remove_rsids_and_doc_ids,
            anonymise_tracked_changes: request.anonymise_tracked_changes_override,
        };
        if story_opts.strip_comment_anchors
            || story_opts.strip_rsids
            || story_opts.anonymise_tracked_changes
        {
            for part in &graph.word_story_parts {
                let bytes =
                    read_entry_bounded(&mut archive, part, &mut budget, MAX_XML_PART_BYTES)?;
                if let TransformOutcome::Modified(out) = transform_word_story(&bytes, story_opts)? {
                    replace_parts.insert(part.clone(), out);
                }
            }
        }
        if request.remove_rsids_and_doc_ids
            && let Some(settings) = &graph.settings_part
        {
            let bytes =
                read_entry_bounded(&mut archive, settings, &mut budget, MAX_XML_PART_BYTES)?;
            if let TransformOutcome::Modified(out) = transform_word_settings(&bytes, true, true)? {
                replace_parts.insert(settings.clone(), out);
            }
        }
    }

    // 8. Excel workbook.xml (`x15ac:absPath`) + sheet `<legacyDrawing>` cleanup
    if graph.kind == OoxmlKind::Xlsx {
        if request.remove_excel_abs_path {
            let bytes = read_entry_bounded(
                &mut archive,
                &graph.main_part,
                &mut budget,
                MAX_XML_PART_BYTES,
            )?;
            if let TransformOutcome::Modified(out) = transform_excel_workbook(&bytes, true)? {
                replace_parts.insert(graph.main_part.clone(), out);
            }
        }
        for (sheet_path, remove_rids) in &sheet_legacy_drawing_rids {
            let bytes =
                read_entry_bounded(&mut archive, sheet_path, &mut budget, MAX_XML_PART_BYTES)?;
            if let TransformOutcome::Modified(out) =
                transform_excel_sheet_remove_legacy_drawing(&bytes, remove_rids)?
            {
                replace_parts.insert(sheet_path.clone(), out);
            }
        }
    }

    // 9. Prune `.rels` entries pointing to any removed part (4-layer graph cleanup, O8)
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
            let before = filtered.items.len();
            filtered.items.retain(|rel| {
                if rel.is_external() {
                    return true;
                }
                match resolve_target(&source_part, &rel.target) {
                    Some(resolved) => !remove_lower.contains(&resolved.to_ascii_lowercase()),
                    None => true,
                }
            });
            if filtered.items.len() != before {
                modified_rels.insert(rels_path.clone(), filtered);
            }
        }
        // 10. Prune `[Content_Types].xml` overrides for removed parts (O8)
        if ct.remove_overrides_for(&remove_lower) {
            ct_modified = true;
        }
    }
    for (rels_path, rels) in modified_rels {
        replace_parts.insert(rels_path, rels.to_xml_bytes()?);
    }
    if ct_modified && let Some(ct_entry) = validated.find_entry("[Content_Types].xml") {
        replace_parts.insert(ct_entry.name.clone(), ct.to_xml_bytes()?);
    }

    // Build pre-replace invariants before writing (F2).
    let mut unchanged_entries = HashMap::new();
    let mut payload_identical_entries = HashMap::new();
    for entry in &validated.entries {
        let lower = entry.name.to_ascii_lowercase();
        if remove_lower.contains(&lower) || replace_parts.contains_key(&entry.name) {
            continue;
        }
        if request.normalise_zip_timestamps_1980 && !entry.is_office_1980() {
            payload_identical_entries
                .insert(entry.name.clone(), (entry.crc32, entry.uncompressed_size));
        } else {
            unchanged_entries.insert(entry.name.clone(), (entry.crc32, entry.uncompressed_size));
        }
    }

    drop(archive);
    src_reader.seek(SeekFrom::Start(0))?;
    let out_w = write_rebuilt_container(
        src_reader,
        &validated,
        dst_writer,
        &remove_lower,
        &replace_parts,
        &add_parts,
        request.normalise_zip_timestamps_1980,
    )?;

    let invariants = OoxmlVerifyInvariants {
        unchanged_entries,
        payload_identical_entries,
        deleted_lower: remove_lower,
        expect_all_1980: request.normalise_zip_timestamps_1980,
    };
    Ok((out_w, invariants))
}

/// Pre-replace verification gate for staged OOXML outputs (F2, ADR-011):
/// - Re-runs strict ZIP central-directory & local-header validation.
/// - Asserts every untouched entry has identical name, CRC-32 and uncompressed size.
/// - Asserts every deleted part is absent.
/// - Re-parses `[Content_Types].xml`, `core.xml`, `app.xml`, and every walked `.rels` file and verifies
///   no internal relationship points to a removed or missing part.
pub fn verify_ooxml_staged(
    staged_path: &Path,
    invariants: &OoxmlVerifyInvariants,
) -> Result<(), AppError> {
    let mut file = File::open(staged_path)?;
    let validated = validate_zip_container(&mut file)?;

    if invariants.expect_all_1980 && !validated.archive_timestamps.all_office_1980 {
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

    file.seek(SeekFrom::Start(0))?;
    let mut archive = ZipArchive::new(&mut file).map_err(|_| AppError::VerificationFailed)?;
    let mut budget = InflationBudget::default_ooxml();
    let graph = discover_graph(&mut archive, &validated, &mut budget)
        .map_err(|_| AppError::VerificationFailed)?;

    // Re-parse core.xml and app.xml to prove well-formedness & valid W3CDTF/numeric revision.
    if let Some(core_part) = &graph.core_part {
        let bytes = read_entry_bounded(&mut archive, core_part, &mut budget, MAX_XML_PART_BYTES)
            .map_err(|_| AppError::VerificationFailed)?;
        CoreProperties::parse(&bytes).map_err(|_| AppError::VerificationFailed)?;
    }
    if let Some(app_part) = &graph.app_part {
        let bytes = read_entry_bounded(&mut archive, app_part, &mut budget, MAX_XML_PART_BYTES)
            .map_err(|_| AppError::VerificationFailed)?;
        AppProperties::parse(&bytes).map_err(|_| AppError::VerificationFailed)?;
    }

    // Verify no walked internal relationship points to a deleted part.
    for (rels_path, rels) in &graph.rels_files {
        let source = source_part_for_rels(rels_path);
        for rel in &rels.items {
            if rel.is_external() {
                continue;
            }
            if let Some(resolved) = resolve_target(&source, &rel.target)
                && invariants
                    .deleted_lower
                    .contains(&resolved.to_ascii_lowercase())
            {
                return Err(AppError::VerificationFailed);
            }
        }
    }

    // Verify no `[Content_Types].xml` Override points to a deleted part.
    for entry in &graph.content_types.entries {
        if let props::ContentTypeEntry::Override { part_name, .. } = entry {
            let norm = part_name.trim_start_matches('/').to_ascii_lowercase();
            if invariants.deleted_lower.contains(&norm) {
                return Err(AppError::VerificationFailed);
            }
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

// =================================================================================================
// Graph discovery & detection helpers
// =================================================================================================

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
    rels_files.insert(root_rels_name.clone(), root_rels.clone());

    let mut main_rel: Option<(String, String)> = None;
    let mut core_part = None;
    let mut app_part = None;
    let mut custom_part = None;
    let mut thumbnail_parts = Vec::new();
    let mut is_digitally_signed = false;
    let mut has_label_info_part = false;
    let mut external_rels = Vec::new();
    let mut unknown_rel_types_set: HashSet<String> = HashSet::new();

    for rel in &root_rels.items {
        if rel.is_external() {
            external_rels.push((
                root_rels_name.clone(),
                rel.rel_type.clone(),
                rel.target.clone(),
            ));
            continue;
        }
        let Some(resolved) = resolve_target("", &rel.target) else {
            return Err(AppError::MalformedPackage);
        };
        let actual = validated.find_entry(&resolved).map(|e| e.name.clone());
        match rel.rel_type.as_str() {
            REL_OFFICE_DOCUMENT_TRANSITIONAL | REL_OFFICE_DOCUMENT_STRICT => {
                let target_name = actual.ok_or(AppError::MalformedPackage)?;
                main_rel = Some((rel.rel_type.clone(), target_name));
            }
            REL_CORE_PROPERTIES => core_part = actual,
            REL_EXTENDED_PROPERTIES_TRANSITIONAL | REL_EXTENDED_PROPERTIES_STRICT => {
                app_part = actual;
            }
            REL_CUSTOM_PROPERTIES_TRANSITIONAL | REL_CUSTOM_PROPERTIES_STRICT => {
                custom_part = actual;
            }
            REL_THUMBNAIL => {
                if let Some(p) = actual {
                    thumbnail_parts.push(p);
                }
            }
            REL_DIGITAL_SIGNATURE_ORIGIN => is_digitally_signed = true,
            REL_LABEL_INFO => has_label_info_part = true,
            other => {
                if !KNOWN_PASSIVE_RELS.contains(&other) {
                    unknown_rel_types_set.insert(other.to_owned());
                }
            }
        }
    }

    // Also catch digital signatures or label parts present in archive even without root rel.
    for entry in &validated.entries {
        let lower = entry.name.to_ascii_lowercase();
        if lower.starts_with("_xmlsignatures/") {
            is_digitally_signed = true;
        }
        if lower.ends_with("labelinfo.xml") {
            has_label_info_part = true;
        }
    }

    let (main_rel_type, main_part) = main_rel.ok_or(AppError::MalformedPackage)?;
    let main_ct = content_types.content_type_for(&main_part);
    let (kind, support) = classify_main_part(&main_rel_type, main_ct, is_digitally_signed);

    let mut settings_part = None;
    let mut word_story_parts = Vec::new();
    if kind == OoxmlKind::Docx || kind == OoxmlKind::MacroEnabledDoc {
        word_story_parts.push(main_part.clone());
    }
    let mut excel_sheets = Vec::new();
    let mut ppt_slides = Vec::new();
    let mut ppt_notes_slides = Vec::new();
    let mut comment_and_author_parts = Vec::new();
    let mut people_part = None;
    let mut custom_xml_items = Vec::new();
    let mut excel_sheet_vmls = Vec::new();
    let mut printer_settings_parts = Vec::new();
    let mut pivot_cache_parts = Vec::new();
    let mut external_link_parts = Vec::new();
    let mut embedded_parts = Vec::new();
    let mut has_vba_macros = false;

    // Walk main part's `.rels`
    if let Some((main_rels_path, main_rels)) =
        load_part_rels(archive, validated, budget, &main_part)?
    {
        rels_files.insert(main_rels_path.clone(), main_rels.clone());
        for rel in &main_rels.items {
            if rel.is_external() {
                external_rels.push((
                    main_rels_path.clone(),
                    rel.rel_type.clone(),
                    rel.target.clone(),
                ));
                continue;
            }
            let Some(resolved) = resolve_target(&main_part, &rel.target) else {
                continue;
            };
            let Some(actual) = validated.find_entry(&resolved).map(|e| e.name.clone()) else {
                continue;
            };
            let rt = rel.rel_type.as_str();
            if rt == REL_SETTINGS_TRANSITIONAL || rt == REL_SETTINGS_STRICT {
                settings_part = Some(actual.clone());
                // Also inspect settings.xml.rels for attachedTemplate external paths!
                if let Some((sr_path, sr)) = load_part_rels(archive, validated, budget, &actual)? {
                    for srel in &sr.items {
                        if srel.is_external()
                            || srel.rel_type == REL_ATTACHED_TEMPLATE_TRANSITIONAL
                            || srel.rel_type == REL_ATTACHED_TEMPLATE_STRICT
                        {
                            external_rels.push((
                                sr_path.clone(),
                                srel.rel_type.clone(),
                                srel.target.clone(),
                            ));
                        }
                    }
                    rels_files.insert(sr_path, sr);
                }
            } else if is_word_story_rel(rt) {
                word_story_parts.push(actual);
            } else if rt == REL_WORKSHEET_TRANSITIONAL || rt == REL_WORKSHEET_STRICT {
                excel_sheets.push(actual);
            } else if rt == REL_SLIDE_TRANSITIONAL || rt == REL_SLIDE_STRICT {
                ppt_slides.push(actual);
            } else if is_comment_or_author_rel(rt) {
                if rt == parts::REL_PEOPLE {
                    people_part = Some(actual.clone());
                }
                comment_and_author_parts.push(actual);
            } else if rt == REL_CUSTOM_XML_TRANSITIONAL || rt == REL_CUSTOM_XML_STRICT {
                let item = inspect_custom_xml_item(archive, validated, budget, &actual)?;
                custom_xml_items.push(item);
            } else if rt == REL_PRINTER_SETTINGS_TRANSITIONAL || rt == REL_PRINTER_SETTINGS_STRICT {
                printer_settings_parts.push(actual);
            } else if rt == REL_PIVOT_CACHE_DEF_TRANSITIONAL || rt == REL_PIVOT_CACHE_DEF_STRICT {
                pivot_cache_parts.push(actual);
            } else if rt == REL_EXTERNAL_LINK_TRANSITIONAL || rt == REL_EXTERNAL_LINK_STRICT {
                external_link_parts.push(actual);
            } else if rt == REL_EMBEDDED_PACKAGE_TRANSITIONAL
                || rt == REL_EMBEDDED_PACKAGE_STRICT
                || rt == REL_OLE_OBJECT_TRANSITIONAL
                || rt == REL_OLE_OBJECT_STRICT
            {
                embedded_parts.push(actual);
            } else if rt == REL_VBA_PROJECT {
                has_vba_macros = true;
            } else if !KNOWN_PASSIVE_RELS.contains(&rt) {
                unknown_rel_types_set.insert(rt.to_owned());
            }
        }
    }

    // Walk Word secondary story part `.rels` (headers/footers/footnotes/endnotes can carry external links/images)
    for story_part in word_story_parts.iter().skip(1) {
        if let Some((rp, rels)) = load_part_rels(archive, validated, budget, story_part)? {
            for rel in &rels.items {
                if rel.is_external() {
                    external_rels.push((rp.clone(), rel.rel_type.clone(), rel.target.clone()));
                }
            }
            rels_files.insert(rp, rels);
        }
    }

    // Walk Excel worksheet `.rels` for comments, threadedComments, VML drawings, printerSettings, external links
    for sheet in &excel_sheets {
        if let Some((rp, rels)) = load_part_rels(archive, validated, budget, sheet)? {
            for rel in &rels.items {
                if rel.is_external() {
                    external_rels.push((rp.clone(), rel.rel_type.clone(), rel.target.clone()));
                    continue;
                }
                let Some(resolved) = resolve_target(sheet, &rel.target) else {
                    continue;
                };
                let Some(actual) = validated.find_entry(&resolved).map(|e| e.name.clone()) else {
                    continue;
                };
                let rt = rel.rel_type.as_str();
                if is_comment_or_author_rel(rt) {
                    comment_and_author_parts.push(actual);
                } else if rt == REL_VML_DRAWING_TRANSITIONAL || rt == REL_VML_DRAWING_STRICT {
                    excel_sheet_vmls.push((sheet.clone(), rel.id.clone(), actual));
                } else if rt == REL_PRINTER_SETTINGS_TRANSITIONAL
                    || rt == REL_PRINTER_SETTINGS_STRICT
                {
                    printer_settings_parts.push(actual);
                } else if rt == REL_EMBEDDED_PACKAGE_TRANSITIONAL
                    || rt == REL_EMBEDDED_PACKAGE_STRICT
                    || rt == REL_OLE_OBJECT_TRANSITIONAL
                    || rt == REL_OLE_OBJECT_STRICT
                {
                    embedded_parts.push(actual);
                } else if !KNOWN_PASSIVE_RELS.contains(&rt) {
                    unknown_rel_types_set.insert(rt.to_owned());
                }
            }
            rels_files.insert(rp, rels);
        }
    }

    // Walk PowerPoint slide `.rels` for modern & legacy comments, speaker notes, embedded workbooks
    for slide in &ppt_slides {
        if let Some((rp, rels)) = load_part_rels(archive, validated, budget, slide)? {
            for rel in &rels.items {
                if rel.is_external() {
                    external_rels.push((rp.clone(), rel.rel_type.clone(), rel.target.clone()));
                    continue;
                }
                let Some(resolved) = resolve_target(slide, &rel.target) else {
                    continue;
                };
                let Some(actual) = validated.find_entry(&resolved).map(|e| e.name.clone()) else {
                    continue;
                };
                let rt = rel.rel_type.as_str();
                if is_comment_or_author_rel(rt) {
                    comment_and_author_parts.push(actual);
                } else if rt == REL_NOTES_SLIDE_TRANSITIONAL || rt == REL_NOTES_SLIDE_STRICT {
                    ppt_notes_slides.push(actual);
                } else if rt == REL_EMBEDDED_PACKAGE_TRANSITIONAL
                    || rt == REL_EMBEDDED_PACKAGE_STRICT
                    || rt == REL_OLE_OBJECT_TRANSITIONAL
                    || rt == REL_OLE_OBJECT_STRICT
                {
                    embedded_parts.push(actual);
                } else if !KNOWN_PASSIVE_RELS.contains(&rt) {
                    unknown_rel_types_set.insert(rt.to_owned());
                }
            }
            rels_files.insert(rp, rels);
        }
    }

    // Collect embedded media entries (`*/media/*`) without inflating them (O7).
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

    // Deduplicate lists cleanly.
    dedup_preserve_order(&mut comment_and_author_parts);
    dedup_preserve_order(&mut printer_settings_parts);
    dedup_preserve_order(&mut pivot_cache_parts);
    dedup_preserve_order(&mut external_link_parts);
    dedup_preserve_order(&mut embedded_parts);
    dedup_preserve_order(&mut ppt_notes_slides);

    let mut unknown_rel_types: Vec<String> = unknown_rel_types_set.into_iter().collect();
    unknown_rel_types.sort();

    Ok(DiscoveredGraph {
        kind,
        support,
        main_part,
        core_part,
        app_part,
        custom_part,
        thumbnail_parts,
        settings_part,
        word_story_parts,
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
        embedded_parts,
        media_parts,
        has_vba_macros,
        has_label_info_part,
        unknown_rel_types,
        content_types,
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
    let mut rels_part = None;
    if let Some((rp, rels)) = load_part_rels(archive, validated, budget, item_part)? {
        rels_part = Some(rp);
        for rel in &rels.items {
            if !rel.is_external()
                && (rel.rel_type == REL_CUSTOM_XML_PROPS_TRANSITIONAL
                    || rel.rel_type == REL_CUSTOM_XML_PROPS_STRICT)
                && let Some(resolved) = resolve_target(item_part, &rel.target)
                && let Some(actual) = validated.find_entry(&resolved)
            {
                props_part = Some(actual.name.clone());
            }
        }
    }
    Ok(CustomXmlPart {
        item_part: item_part.to_owned(),
        props_part,
        rels_part,
        class,
    })
}

fn collect_property_findings(
    core: &Option<CoreProperties>,
    app: &Option<AppProperties>,
    custom: &Option<CustomProperties>,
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
    }
    if let Some(cu) = custom
        && !cu.properties.is_empty()
    {
        if cu.has_sensitivity_labels() {
            findings.push(OoxmlFinding {
                id: "ooxml_sensitivity_label_custom_props",
                severity: PrivacySeverity::Medium,
                action: FindingAction::DetectedOnly,
                location: "docProps/custom.xml".to_owned(),
                title: "Microsoft Purview sensitivity label properties detected".to_owned(),
                explanation: "docProps/custom.xml contains MSIP_Label_* classification metadata. MetaForge does not auto-remove sensitivity labels because doing so can violate organisational policy."
                    .to_owned(),
            });
        } else {
            findings.push(OoxmlFinding {
                id: "ooxml_custom_properties",
                severity: PrivacySeverity::Medium,
                action: FindingAction::Removable,
                location: "docProps/custom.xml".to_owned(),
                title: format!("{} custom document property(ies)", cu.properties.len()),
                explanation:
                    "Custom properties can hold internal workflow IDs, client codes, or reviewer notes."
                        .to_owned(),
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

    // Word story & settings scans
    if graph.kind == OoxmlKind::Docx || graph.kind == OoxmlKind::MacroEnabledDoc {
        let mut total_rsids = 0usize;
        let mut all_fields: HashSet<String> = HashSet::new();
        for part in &graph.word_story_parts {
            let bytes = read_entry_bounded(archive, part, budget, MAX_XML_PART_BYTES)?;
            let sig = scan_word_story(&bytes)?;
            total_rsids += sig.rsid_attr_count;
            if sig.tracked_change_count > 0 || sig.deleted_text_count > 0 {
                tracked_changes.revision_count += sig.tracked_change_count;
                tracked_changes.deleted_text_count += sig.deleted_text_count;
                tracked_changes.parts.push(part.clone());
            }
            for f in sig.sensitive_fields {
                all_fields.insert(f);
            }
        }
        let settings_sig = match &graph.settings_part {
            Some(s) => {
                let bytes = read_entry_bounded(archive, s, budget, MAX_XML_PART_BYTES)?;
                scan_word_settings(&bytes)?
            }
            None => story::WordSettingsSignals::default(),
        };
        if total_rsids > 0 || settings_sig.has_rsids || settings_sig.has_doc_id {
            findings.push(OoxmlFinding {
                id: "ooxml_rsids_and_doc_ids",
                severity: PrivacySeverity::Medium,
                action: FindingAction::Removable,
                location: "word/document.xml, word/settings.xml".to_owned(),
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
                explanation: "Tracked changes retain author names, dates, and deleted text (w:delText). Accept or reject them in Word before sharing; MetaForge blocks cleaning unless you explicitly override to anonymise authors only."
                    .to_owned(),
            });
        }
        if !all_fields.is_empty() {
            let mut list: Vec<String> = all_fields.into_iter().collect();
            list.sort();
            findings.push(OoxmlFinding {
                id: "ooxml_cached_fields",
                severity: PrivacySeverity::Medium,
                action: FindingAction::DetectedOnly,
                location: "word/document.xml".to_owned(),
                title: format!("Cached metadata fields in body ({})", list.join(", ")),
                explanation: "Document body contains Word fields that may display cached author or file-path text even after properties are cleared."
                    .to_owned(),
            });
        }
    }

    // Excel workbook scan
    if graph.kind == OoxmlKind::Xlsx || graph.kind == OoxmlKind::MacroEnabledSheet {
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
                    explanation: "Stores SharePoint or server content-type metadata; safe to remove without affecting citations."
                        .to_owned(),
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
    if graph.has_label_info_part {
        findings.push(OoxmlFinding {
            id: "ooxml_sensitivity_label_part",
            severity: PrivacySeverity::Medium,
            action: FindingAction::DetectedOnly,
            location: "docMetadata/LabelInfo.xml".to_owned(),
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
    if graph.has_vba_macros {
        findings.push(OoxmlFinding {
            id: "ooxml_vba_macros",
            severity: PrivacySeverity::Medium,
            action: FindingAction::DetectedOnly,
            location: "vbaProject.bin".to_owned(),
            title: "VBA macro project present".to_owned(),
            explanation: "Macro-enabled packages are inspect-only in v1.".to_owned(),
        });
    }
    if !validated.archive_timestamps.all_office_1980 {
        findings.push(OoxmlFinding {
            id: "ooxml_non_1980_zip_times",
            severity: PrivacySeverity::Low,
            action: FindingAction::Removable,
            location: "ZIP central directory".to_owned(),
            title: "Archive entries carry non-1980 timestamps".to_owned(),
            explanation: "Office writes 1980-01-01 on every ZIP entry. Normalise archive timestamps to remove processing dates."
                .to_owned(),
        });
    }
    Ok(())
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
