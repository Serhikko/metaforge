//! Milestone M3 integration tests: Native OOXML Engine (.docx, .xlsx, .pptx), magic-byte + OPC
//! routing, strict ZIP/XML security validation, 4-layer graph cleanup, presets, and M2 save-pipeline
//! integration.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use metaforge_lib::engines::ooxml::container::{
    InflationBudget, read_entry_bounded, validate_zip_container,
};
use metaforge_lib::engines::ooxml::detect::{
    FindingAction, OoxmlFinding, PrivacySeverity, coverage_matrix_for,
};
use metaforge_lib::engines::ooxml::ole2::Ole2Kind;
use metaforge_lib::engines::ooxml::parts::{OoxmlFamily, OoxmlKind, OoxmlSupport};
use metaforge_lib::engines::ooxml::presets::{
    FieldEdit, OfficeEdit, OfficeSaveRequest, OoxmlEditRequest,
};
use metaforge_lib::engines::ooxml::w3cdtf::{OoxmlDate, W3cdtfPrecision};
use metaforge_lib::engines::ooxml::{
    OoxmlInspectReport, inspect_ooxml_path, inspect_ooxml_reader, prepare_ooxml_save,
    rewrite_ooxml_stream, save_ooxml_edit, verify_ooxml_staged,
};
use metaforge_lib::engines::timestamps::precision::TimestampProducer;
use metaforge_lib::engines::timestamps::read_os_timestamps;
use metaforge_lib::engines::timestamps::typed_time::TypedTime;
use metaforge_lib::error::AppError;
use metaforge_lib::prepared::commit_checked;
use metaforge_lib::registry::{FileId, FileRegistry, Registration};
use metaforge_lib::router::{RouteDecision, route_file, route_reader};
use metaforge_lib::safety::replace::{SaveMode, TargetOsTimestamps};
use metaforge_lib::safety::staging::StagingJournal;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("ooxml")
        .join(name)
}

fn read_fixture(name: &str) -> Vec<u8> {
    fs::read(fixture_path(name)).expect("fixture must exist")
}

fn read_all_zip_parts(bytes: &[u8]) -> (Vec<String>, HashMap<String, Vec<u8>>) {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).expect("valid zip");
    let mut order = Vec::new();
    let mut map = HashMap::new();
    for i in 0..archive.len() {
        let mut f = archive.by_index(i).expect("entry");
        let name = f.name().expect("valid entry name").into_owned();
        let mut data = Vec::new();
        f.read_to_end(&mut data).expect("read entry");
        order.push(name.clone());
        map.insert(name, data);
    }
    (order, map)
}

fn build_zip(entries: &[(&str, &[u8])], stamp: DateTime) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut w = ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(stamp);
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }
    buf.into_inner()
}

/// `bytes`, a ZIP archive without an archive comment, with `comment` as its archive comment.
fn with_archive_comment(bytes: &[u8], comment: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let end = out.len();
    assert_eq!(
        &out[end - 22..end - 18],
        b"PK\x05\x06",
        "end record not last"
    );
    out[end - 2..].copy_from_slice(&u16::try_from(comment.len()).unwrap().to_le_bytes());
    out.extend_from_slice(comment);
    out
}

fn build_synthetic_ole2(stream_names: &[&str]) -> Vec<u8> {
    // Minimal valid v3 OLE2 CFBF container (512-byte sectors): header + FAT (sector 0) + Directory (sector 1).
    let mut data = vec![0u8; 512 * 3];
    data[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    data[24..26].copy_from_slice(&0x003Eu16.to_le_bytes());
    data[26..28].copy_from_slice(&0x0003u16.to_le_bytes());
    data[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
    data[30..32].copy_from_slice(&9u16.to_le_bytes());
    data[32..34].copy_from_slice(&6u16.to_le_bytes());
    data[44..48].copy_from_slice(&1u32.to_le_bytes());
    data[48..52].copy_from_slice(&1u32.to_le_bytes());
    data[56..60].copy_from_slice(&4096u32.to_le_bytes());
    data[60..64].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
    data[68..72].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
    data[76..80].copy_from_slice(&0u32.to_le_bytes());
    for i in 1..109 {
        data[76 + i * 4..80 + i * 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    }
    // Sector 0 = FAT
    let fat = &mut data[512..1024];
    fat[0..4].copy_from_slice(&0xFFFF_FFFDu32.to_le_bytes());
    fat[4..8].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
    for i in 2..128 {
        fat[i * 4..i * 4 + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    }
    // Sector 1 = Directory entries
    let dir = &mut data[1024..1536];
    let write_dir_entry = |slot: &mut [u8], name: &str, obj_type: u8| {
        let mut units: Vec<u16> = name.encode_utf16().collect();
        units.push(0);
        for (i, u) in units.iter().enumerate() {
            slot[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        slot[64..66].copy_from_slice(&((units.len() * 2) as u16).to_le_bytes());
        slot[66] = obj_type;
    };
    write_dir_entry(&mut dir[0..128], "Root Entry", 5);
    for (idx, name) in stream_names.iter().enumerate() {
        let start = (idx + 1) * 128;
        write_dir_entry(&mut dir[start..start + 128], name, 2);
    }
    data
}

fn minimal_docx_parts() -> Vec<(&'static str, &'static [u8])> {
    vec![
        (
            "[Content_Types].xml",
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
  <Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>
</Types>"#,
        ),
        (
            "_rels/.rels",
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
</Relationships>"#,
        ),
        (
            "word/document.xml",
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#,
        ),
        (
            "docProps/core.xml",
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dc:title>Minimal</dc:title>
  <dc:creator>Alex Mercer</dc:creator>
  <dcterms:created xsi:type="dcterms:W3CDTF">2025-06-01T10:00:00Z</dcterms:created>
</cp:coreProperties>"#,
        ),
        (
            "docProps/app.xml",
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <Application>Synthetic Producer</Application>
  <Company>Northwind Research Lab</Company>
</Properties>"#,
        ),
    ]
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "metaforge-m3-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

// =================================================================================================
// 1. Magic-byte + OPC routing (not extension-based), InspectOnly, OLE2, Polyglot
// =================================================================================================

#[test]
fn routes_real_office_fixtures_by_magic_and_opc_regardless_of_extension() {
    let dir = temp_dir("route-ext");
    let disguised = dir.join("disguised.bin");
    fs::copy(fixture_path("word_sample.docx"), &disguised).unwrap();

    assert_eq!(
        route_file(&disguised).unwrap(),
        RouteDecision::Ooxml {
            kind: OoxmlKind::Docx,
            support: OoxmlSupport::Supported,
        }
    );
    assert_eq!(
        route_file(&fixture_path("excel_sample.xlsx")).unwrap(),
        RouteDecision::Ooxml {
            kind: OoxmlKind::Xlsx,
            support: OoxmlSupport::Supported,
        }
    );
    assert_eq!(
        route_file(&fixture_path("ppt_sample.pptx")).unwrap(),
        RouteDecision::Ooxml {
            kind: OoxmlKind::Pptx,
            support: OoxmlSupport::Supported,
        }
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn routes_inspect_only_ooxml_variants_and_refuses_writes() {
    let cases: Vec<(&str, &str, bool, OoxmlKind)> = vec![
        (
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument",
            "application/vnd.ms-word.document.macroEnabled.main+xml",
            false,
            OoxmlKind::MacroEnabledDoc,
        ),
        (
            "http://purl.oclc.org/ooxml/officeDocument/relationships/officeDocument",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
            false,
            OoxmlKind::StrictOoxml,
        ),
        (
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml",
            false,
            OoxmlKind::Template,
        ),
        (
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
            true,
            OoxmlKind::Docx,
        ),
    ];

    for (rel_type, ct, signed, expected_kind) in cases {
        let ct_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="{ct}"/>
</Types>"#
        );
        let rels_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="{rel_type}" Target="word/document.xml"/>
</Relationships>"#
        );
        let doc_xml = br#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p w:rsidR="00A1B2C3"/></w:body></w:document>"#;
        let mut entries: Vec<(&str, &[u8])> = vec![
            ("[Content_Types].xml", ct_xml.as_bytes()),
            ("_rels/.rels", rels_xml.as_bytes()),
            ("word/document.xml", doc_xml),
        ];
        if signed {
            entries.push(("_xmlsignatures/origin.sigs", b"<sig/>"));
        }
        let zip_bytes = build_zip(&entries, DateTime::default());

        let routed = route_reader(&mut Cursor::new(&zip_bytes)).unwrap();
        assert!(
            matches!(
                routed,
                RouteDecision::Ooxml {
                    kind,
                    support: OoxmlSupport::InspectOnly { .. }
                } if kind == expected_kind
            ),
            "unexpected route decision: {routed:?}"
        );

        let err = rewrite_ooxml_stream(
            Cursor::new(&zip_bytes),
            Cursor::new(Vec::new()),
            &OoxmlEditRequest::corporate_clean(false),
        )
        .unwrap_err();
        assert!(matches!(err, AppError::UnsupportedFormat(_)));

        // Macro-enabled, Strict, template or signed: it is scanned as a Word document is, and the
        // list says what Word's own list leaves unexamined.
        let report = inspect_bytes(&zip_bytes);
        let ids = find_finding(&report, "ooxml_rsids_and_doc_ids")
            .unwrap_or_else(|| panic!("{expected_kind:?}: session ids not reported"));
        assert_eq!(ids.action, FindingAction::DetectedOnly);
        assert!(
            report
                .coverage
                .not_examined
                .iter()
                .any(|item| item.starts_with("Identifiers of paragraphs")),
            "{expected_kind:?}"
        );
    }
}

#[test]
fn routes_ole2_encrypted_rms_and_legacy_office_and_rejects_zip_pdf_polyglot() {
    let enc = build_synthetic_ole2(&["EncryptionInfo", "EncryptedPackage"]);
    assert_eq!(
        route_reader(&mut Cursor::new(&enc)).unwrap(),
        RouteDecision::UnsupportedOle2 {
            kind: Ole2Kind::EncryptedOoxml,
            reason: Ole2Kind::EncryptedOoxml.explanation().to_owned(),
        }
    );

    let rms = build_synthetic_ole2(&["\u{0006}DataSpaces", "DRMContent"]);
    assert_eq!(
        route_reader(&mut Cursor::new(&rms)).unwrap(),
        RouteDecision::UnsupportedOle2 {
            kind: Ole2Kind::RightsManaged,
            reason: Ole2Kind::RightsManaged.explanation().to_owned(),
        }
    );

    let doc = build_synthetic_ole2(&["WordDocument"]);
    assert_eq!(
        route_reader(&mut Cursor::new(&doc)).unwrap(),
        RouteDecision::UnsupportedOle2 {
            kind: Ole2Kind::LegacyDoc,
            reason: Ole2Kind::LegacyDoc.explanation().to_owned(),
        }
    );

    let xls = build_synthetic_ole2(&["Workbook"]);
    assert_eq!(
        route_reader(&mut Cursor::new(&xls)).unwrap(),
        RouteDecision::UnsupportedOle2 {
            kind: Ole2Kind::LegacyXls,
            reason: Ole2Kind::LegacyXls.explanation().to_owned(),
        }
    );

    let ppt = build_synthetic_ole2(&["PowerPoint Document"]);
    assert_eq!(
        route_reader(&mut Cursor::new(&ppt)).unwrap(),
        RouteDecision::UnsupportedOle2 {
            kind: Ole2Kind::LegacyPpt,
            reason: Ole2Kind::LegacyPpt.explanation().to_owned(),
        }
    );

    let mut poly = b"PK\x03\x04".to_vec();
    poly.extend_from_slice(&[0u8; 24]);
    poly.extend_from_slice(b"%PDF-1.7\n");
    assert_eq!(
        route_reader(&mut Cursor::new(&poly)),
        Err(AppError::PolyglotFile)
    );
    assert_eq!(
        rewrite_ooxml_stream(
            Cursor::new(&poly),
            Cursor::new(Vec::new()),
            &OoxmlEditRequest::default()
        )
        .unwrap_err(),
        AppError::PolyglotFile
    );
}

// =================================================================================================
// 2. Real Microsoft 365 fixture inspection & no-op byte identity
// =================================================================================================

#[test]
fn inspects_real_microsoft_365_fixtures_with_accurate_findings_and_coverage() {
    // Word sample
    let w = inspect_ooxml_path(&fixture_path("word_sample.docx")).unwrap();
    assert_eq!(w.kind, OoxmlKind::Docx);
    assert_eq!(w.support, OoxmlSupport::Supported);
    assert_eq!(
        w.coverage,
        coverage_matrix_for(
            OoxmlKind::Docx,
            Some(OoxmlFamily::Word),
            &OoxmlSupport::Supported
        )
    );
    assert_eq!(
        w.core.as_ref().unwrap().title.as_deref(),
        Some("Quarterly Lab Summary")
    );
    assert_eq!(
        w.core.as_ref().unwrap().creator.as_deref(),
        Some("Alex Mercer")
    );
    assert_eq!(
        w.app.as_ref().unwrap().company.as_deref(),
        Some("Northwind Research Lab")
    );
    assert_eq!(w.custom.as_ref().unwrap().properties.len(), 1);
    assert!(w.timestamps.archive.as_ref().unwrap().all_office_1980);
    let w_ids: Vec<&str> = w.findings.iter().map(|f| f.id).collect();
    assert!(w_ids.contains(&"ooxml_author_identity"));
    assert!(w_ids.contains(&"ooxml_company_or_manager"));
    assert!(w_ids.contains(&"ooxml_custom_properties"));
    assert!(w_ids.contains(&"ooxml_comments_or_authors"));
    assert!(w_ids.contains(&"ooxml_people_presence"));
    assert!(w_ids.contains(&"ooxml_rsids_and_doc_ids"));

    // Word tracked changes
    let wt = inspect_ooxml_path(&fixture_path("word_tracked.docx")).unwrap();
    assert!(wt.tracked_changes.revision_count >= 2);
    assert!(wt.tracked_changes.deleted_text_count >= 1);
    assert!(wt.findings.iter().any(|f| f.id == "ooxml_tracked_changes"));

    // Excel sample
    let x = inspect_ooxml_path(&fixture_path("excel_sample.xlsx")).unwrap();
    assert_eq!(x.kind, OoxmlKind::Xlsx);
    assert_eq!(
        x.coverage,
        coverage_matrix_for(
            OoxmlKind::Xlsx,
            Some(OoxmlFamily::Excel),
            &OoxmlSupport::Supported
        )
    );
    let x_ids: Vec<&str> = x.findings.iter().map(|f| f.id).collect();
    assert!(x_ids.contains(&"ooxml_excel_abs_path"));
    assert!(x_ids.contains(&"ooxml_excel_hidden_sheets"));
    // Excel's revision identifiers: the workbook's pointer and window, each sheet, the notes.
    let x_id_finding = find_finding(&x, "ooxml_excel_revision_ids").expect("Excel identifiers");
    assert_eq!(x_id_finding.action, FindingAction::Removable);
    let mut x_id_parts: Vec<&str> = x_id_finding.location.split(", ").collect();
    x_id_parts.sort_unstable();
    assert_eq!(
        x_id_parts,
        [
            "xl/comments1.xml",
            "xl/workbook.xml",
            "xl/worksheets/sheet1.xml",
            "xl/worksheets/sheet2.xml"
        ]
    );
    assert!(x_ids.contains(&"ooxml_comments_or_authors"));
    assert!(x_ids.contains(&"ooxml_custom_properties"));

    // PowerPoint sample
    let p = inspect_ooxml_path(&fixture_path("ppt_sample.pptx")).unwrap();
    assert_eq!(p.kind, OoxmlKind::Pptx);
    assert_eq!(
        p.coverage,
        coverage_matrix_for(
            OoxmlKind::Pptx,
            Some(OoxmlFamily::PowerPoint),
            &OoxmlSupport::Supported
        )
    );
    let p_ids: Vec<&str> = p.findings.iter().map(|f| f.id).collect();
    assert!(p_ids.contains(&"ooxml_comments_or_authors"));
    assert!(p_ids.contains(&"ooxml_thumbnail"));
    assert!(p_ids.contains(&"ooxml_ppt_speaker_notes"));
    assert!(p_ids.contains(&"ooxml_custom_properties"));

    // Walking every relationship at any depth must not report Office's own parts as unused or
    // their relationships as unknown.
    for rep in [&w, &wt, &x, &p] {
        let unused = rep
            .findings
            .iter()
            .find(|f| f.id == "ooxml_unreferenced_parts");
        assert!(unused.is_none(), "{unused:?}");
        assert!(
            rep.unknown_relationship_types.is_empty(),
            "{:?}",
            rep.unknown_relationship_types
        );
    }
}

#[test]
fn noop_rewrite_is_part_byte_identical_and_order_preserving_on_all_real_fixtures() {
    let dir = temp_dir("noop");
    for name in [
        "word_sample.docx",
        "word_tracked.docx",
        "excel_sample.xlsx",
        "ppt_sample.pptx",
    ] {
        let orig = read_fixture(name);
        let orig_val = validate_zip_container(&mut Cursor::new(&orig)).unwrap();
        let (orig_order, orig_parts) = read_all_zip_parts(&orig);

        let (out_cursor, invariants) = rewrite_ooxml_stream(
            Cursor::new(&orig),
            Cursor::new(Vec::new()),
            &OoxmlEditRequest::default(),
        )
        .unwrap();
        let out_bytes = out_cursor.into_inner();
        let staged = dir.join(name);
        fs::write(&staged, &out_bytes).unwrap();
        verify_ooxml_staged(&staged, &invariants).unwrap();

        let out_val = validate_zip_container(&mut Cursor::new(&out_bytes)).unwrap();
        let (out_order, out_parts) = read_all_zip_parts(&out_bytes);

        assert_eq!(out_order, orig_order, "entry order changed on {name}");
        assert_eq!(
            out_val.crc_map(),
            orig_val.crc_map(),
            "CRCs changed on {name}"
        );
        for part_name in &orig_order {
            assert_eq!(
                out_parts.get(part_name),
                orig_parts.get(part_name),
                "bytes changed on {name}::{part_name}"
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

// =================================================================================================
// 3. Corporate Clean 4-layer removal across real Word, Excel, and PowerPoint fixtures
// =================================================================================================

#[test]
fn corporate_clean_word_fixture_cleans_all_four_layers_and_preserves_document_text() {
    let dir = temp_dir("clean-word");
    let orig = read_fixture("word_sample.docx");
    let (out_cursor, inv) = rewrite_ooxml_stream(
        Cursor::new(&orig),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap();
    let out_bytes = out_cursor.into_inner();
    let out_path = dir.join("cleaned.docx");
    fs::write(&out_path, &out_bytes).unwrap();
    verify_ooxml_staged(&out_path, &inv).unwrap();

    let (names, parts) = read_all_zip_parts(&out_bytes);
    for removed in [
        "word/comments.xml",
        "word/commentsExtended.xml",
        "word/commentsIds.xml",
        "word/commentsExtensible.xml",
        "word/people.xml",
        "docProps/custom.xml",
    ] {
        assert!(
            !names.contains(&removed.to_owned()),
            "{removed} still present"
        );
    }

    let doc_xml = std::str::from_utf8(parts.get("word/document.xml").unwrap()).unwrap();
    assert!(doc_xml.contains("Northwind Research"));
    assert!(doc_xml.contains(" Lab synthetic report body."));
    assert!(doc_xml.contains("Second paragraph for verification."));
    assert!(!doc_xml.contains("commentRangeStart"));
    assert!(!doc_xml.contains("commentRangeEnd"));
    assert!(!doc_xml.contains("commentReference"));
    assert!(!doc_xml.contains("CommentReference"));
    assert!(!doc_xml.contains("w:rsid"));

    let settings_xml = std::str::from_utf8(parts.get("word/settings.xml").unwrap()).unwrap();
    assert!(!settings_xml.contains("rsids"));
    assert!(!settings_xml.contains("docId"));

    let doc_rels = std::str::from_utf8(parts.get("word/_rels/document.xml.rels").unwrap()).unwrap();
    assert!(!doc_rels.contains("comments"));
    assert!(!doc_rels.contains("people.xml"));

    let ct_xml = std::str::from_utf8(parts.get("[Content_Types].xml").unwrap()).unwrap();
    assert!(!ct_xml.contains("comments"));
    assert!(!ct_xml.contains("people.xml"));
    assert!(!ct_xml.contains("custom.xml"));

    let cleaned = inspect_ooxml_path(&out_path).unwrap();
    assert_eq!(cleaned.core.as_ref().unwrap().creator, None);
    assert_eq!(cleaned.core.as_ref().unwrap().last_modified_by, None);
    assert_eq!(cleaned.core.as_ref().unwrap().revision, Some(1));
    assert!(cleaned.core.as_ref().unwrap().created.is_some());
    assert_eq!(cleaned.app.as_ref().unwrap().company, None);
    assert_eq!(cleaned.app.as_ref().unwrap().manager, None);
    assert_eq!(cleaned.app.as_ref().unwrap().total_time, Some(0));
    assert!(cleaned.custom.is_none());
    assert!(
        cleaned
            .findings
            .iter()
            .all(|f| f.action != FindingAction::Removable),
        "unexpected remaining removable findings: {:?}",
        cleaned.findings
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corporate_clean_excel_fixture_cleans_abs_path_vml_legacy_drawing_and_keeps_sheet_data() {
    let dir = temp_dir("clean-excel");
    let orig = read_fixture("excel_sample.xlsx");
    let (out_cursor, inv) = rewrite_ooxml_stream(
        Cursor::new(&orig),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap();
    let out_bytes = out_cursor.into_inner();
    let out_path = dir.join("cleaned.xlsx");
    fs::write(&out_path, &out_bytes).unwrap();
    verify_ooxml_staged(&out_path, &inv).unwrap();

    let (names, parts) = read_all_zip_parts(&out_bytes);
    assert!(!names.contains(&"xl/comments1.xml".to_owned()));
    assert!(!names.contains(&"xl/drawings/vmlDrawing1.vml".to_owned()));
    assert!(!names.contains(&"docProps/custom.xml".to_owned()));

    let wb_xml = std::str::from_utf8(parts.get("xl/workbook.xml").unwrap()).unwrap();
    assert!(!wb_xml.contains("absPath"));
    assert!(wb_xml.contains("HiddenData"));
    // Excel's document and window identifiers go; the program's build stays.
    assert!(!wb_xml.contains("revisionPtr"));
    assert!(!wb_xml.contains("documentId"));
    assert!(!wb_xml.contains("xr2:uid"));
    assert!(wb_xml.contains(
        r#"<fileVersion appName="xl" lastEdited="7" lowestEdited="7" rupBuild="30625"/>"#
    ));

    let sheet1 = std::str::from_utf8(parts.get("xl/worksheets/sheet1.xml").unwrap()).unwrap();
    assert!(!sheet1.contains("legacyDrawing"));
    assert!(sheet1.contains("<v>42</v>"));
    // Both edits of this sheet (the notes' drawing and the sheet's identifier) are in the output.
    assert!(!sheet1.contains("xr:uid"));
    let sheet2 = std::str::from_utf8(parts.get("xl/worksheets/sheet2.xml").unwrap()).unwrap();
    assert!(!sheet2.contains("xr:uid"));
    assert!(sheet2.contains(r#"mc:Ignorable="x14ac xr xr2 xr3""#));

    // The program's name and version stay, as every Office action leaves them.
    let app_xml = std::str::from_utf8(parts.get("docProps/app.xml").unwrap()).unwrap();
    assert!(app_xml.contains("<Application>Microsoft Excel</Application>"));
    assert!(app_xml.contains("<AppVersion>16.0300</AppVersion>"));

    let sheet_rels =
        std::str::from_utf8(parts.get("xl/worksheets/_rels/sheet1.xml.rels").unwrap()).unwrap();
    assert!(!sheet_rels.contains("comments1.xml"));
    assert!(!sheet_rels.contains("vmlDrawing1.vml"));

    let cleaned = inspect_ooxml_path(&out_path).unwrap();
    assert_eq!(cleaned.core.as_ref().unwrap().creator, None);
    assert_eq!(cleaned.app.as_ref().unwrap().company, None);
    assert!(
        cleaned
            .findings
            .iter()
            .all(|f| f.action != FindingAction::Removable)
    );
    // Hidden sheet is detect-only and preserved.
    assert!(
        cleaned
            .findings
            .iter()
            .any(|f| f.id == "ooxml_excel_hidden_sheets")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corporate_clean_powerpoint_fixture_cleans_modern_comments_authors_and_thumbnail() {
    let dir = temp_dir("clean-ppt");
    let orig = read_fixture("ppt_sample.pptx");
    let (out_cursor, inv) = rewrite_ooxml_stream(
        Cursor::new(&orig),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap();
    let out_bytes = out_cursor.into_inner();
    let out_path = dir.join("cleaned.pptx");
    fs::write(&out_path, &out_bytes).unwrap();
    verify_ooxml_staged(&out_path, &inv).unwrap();

    let (names, parts) = read_all_zip_parts(&out_bytes);
    assert!(!names.iter().any(|n| n.contains("modernComment")));
    assert!(!names.contains(&"ppt/authors.xml".to_owned()));
    assert!(!names.contains(&"docProps/thumbnail.jpeg".to_owned()));
    assert!(!names.contains(&"docProps/custom.xml".to_owned()));

    let pres_rels =
        std::str::from_utf8(parts.get("ppt/_rels/presentation.xml.rels").unwrap()).unwrap();
    assert!(!pres_rels.contains("authors.xml"));
    let slide_rels =
        std::str::from_utf8(parts.get("ppt/slides/_rels/slide1.xml.rels").unwrap()).unwrap();
    assert!(!slide_rels.contains("modernComment"));

    let slide_xml = std::str::from_utf8(parts.get("ppt/slides/slide1.xml").unwrap()).unwrap();
    assert!(slide_xml.contains("Northwind Quarterly Overview"));
    // The slide's pointer to its modern comments goes with the comments relationship; the
    // slide's other extension (its creation id) stays.
    assert!(!slide_xml.contains("commentRel"));
    assert!(slide_xml.contains("p14:creationId"));

    let cleaned = inspect_ooxml_path(&out_path).unwrap();
    assert!(
        cleaned
            .findings
            .iter()
            .all(|f| f.action != FindingAction::Removable)
    );
    // Speaker notes are detect-only and preserved.
    assert!(
        cleaned
            .findings
            .iter()
            .any(|f| f.id == "ooxml_ppt_speaker_notes")
    );

    let _ = fs::remove_dir_all(&dir);
}

// =================================================================================================
// 4. Tracked changes block + override (O10) and Fresh Document preset + W3CDTF precision (O14, N2)
// =================================================================================================

#[test]
fn tracked_changes_blocks_corporate_clean_by_default_and_anonymises_with_override() {
    let dir = temp_dir("tracked");
    let orig = read_fixture("word_tracked.docx");

    // Default clean MUST block with TrackedChangesPresent.
    let err = rewrite_ooxml_stream(
        Cursor::new(&orig),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            AppError::TrackedChangesPresent {
                count,
                deleted_text_count
            } if count >= 2 && deleted_text_count >= 1
        ),
        "expected TrackedChangesPresent, got {err:?}"
    );

    // Explicit override succeeds, anonymises author, strips BOTH w:date and w16du:dateUtc, keeps delText.
    let (out_cursor, inv) = rewrite_ooxml_stream(
        Cursor::new(&orig),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(true),
    )
    .unwrap();
    let out_bytes = out_cursor.into_inner();
    let out_path = dir.join("tracked_cleaned.docx");
    fs::write(&out_path, &out_bytes).unwrap();
    verify_ooxml_staged(&out_path, &inv).unwrap();

    let (names, parts) = read_all_zip_parts(&out_bytes);
    assert!(!names.contains(&"word/people.xml".to_owned()));
    let doc_xml = std::str::from_utf8(parts.get("word/document.xml").unwrap()).unwrap();
    assert!(!doc_xml.contains("Alex Mercer"));
    assert!(!doc_xml.contains("w:date="));
    assert!(!doc_xml.contains("dateUtc="));
    assert!(doc_xml.contains("w:author=\"Author\""));
    assert!(doc_xml.contains("w:delText"));
    assert!(doc_xml.contains("Added synthetic revision."));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fresh_document_blocks_on_tracked_changes_only_with_its_rsid_option() {
    // Removing the files a document does not use leaves its tracked changes alone, so Fresh Document
    // keeps them, unless its rsid and document-id option is ticked, which blocks as Corporate Clean does.
    let fixed_now = UNIX_EPOCH + Duration::from_secs(1_764_620_077);
    let orig = read_fixture("word_tracked.docx");
    let keep = OoxmlEditRequest::fresh_document(OoxmlKind::Docx, fixed_now, false, false).unwrap();
    assert!(keep.remove_unreferenced_parts);
    let out = rewrite_and_verify(&orig, &keep);
    let (_, parts) = read_all_zip_parts(&out);
    let doc_xml = std::str::from_utf8(&parts["word/document.xml"]).unwrap();
    assert!(doc_xml.contains("Alex Mercer"));
    assert!(doc_xml.contains("w:delText"));

    let strict = OoxmlEditRequest::fresh_document(OoxmlKind::Docx, fixed_now, false, true).unwrap();
    let err =
        rewrite_ooxml_stream(Cursor::new(&orig), Cursor::new(Vec::new()), &strict).unwrap_err();
    assert!(
        matches!(err, AppError::TrackedChangesPresent { .. }),
        "{err:?}"
    );

    // The answer the refusal offers works for Fresh Document too: the tracked changes are kept with
    // "Author" as their author and without dates.
    let answered = OfficeSaveRequest::FreshDocument {
        clear_authors: false,
        remove_rsids_and_doc_ids: true,
        anonymise_tracked_changes: true,
    }
    .to_edit_request(OoxmlKind::Docx, fixed_now)
    .unwrap();
    let out = rewrite_and_verify(&orig, &answered);
    let (_, parts) = read_all_zip_parts(&out);
    let doc_xml = std::str::from_utf8(&parts["word/document.xml"]).unwrap();
    assert!(doc_xml.contains("w:delText"));
    assert!(!doc_xml.contains("Alex Mercer"));
    assert!(!doc_xml.contains("w:rsidR="));
}

#[test]
fn fresh_document_preset_truncates_word_to_minute_and_preserves_excel_seconds() {
    let fixed_now = UNIX_EPOCH + Duration::from_secs(1_764_620_077); // 2025-12-01T20:14:37Z

    let w_req = OoxmlEditRequest::fresh_document(OoxmlKind::Docx, fixed_now, true, true).unwrap();
    let (w_out, _) = rewrite_ooxml_stream(
        Cursor::new(read_fixture("word_sample.docx")),
        Cursor::new(Vec::new()),
        &w_req,
    )
    .unwrap();
    let w_bytes = w_out.into_inner();
    let os_times = read_os_timestamps(&fixture_path("word_sample.docx")).unwrap();
    let w_rep = inspect_ooxml_reader(&mut Cursor::new(&w_bytes), os_times.clone()).unwrap();
    assert_eq!(w_rep.core.as_ref().unwrap().revision, Some(1));
    assert_eq!(w_rep.app.as_ref().unwrap().total_time, Some(0));
    assert_eq!(w_rep.core.as_ref().unwrap().creator, None);
    assert_eq!(
        w_rep.core.as_ref().unwrap().created.as_ref().unwrap().raw,
        "2025-12-01T20:14:00Z"
    );

    let x_req = OoxmlEditRequest::fresh_document(OoxmlKind::Xlsx, fixed_now, false, false).unwrap();
    let (x_out, _) = rewrite_ooxml_stream(
        Cursor::new(read_fixture("excel_sample.xlsx")),
        Cursor::new(Vec::new()),
        &x_req,
    )
    .unwrap();
    let x_bytes = x_out.into_inner();
    let x_rep = inspect_ooxml_reader(&mut Cursor::new(&x_bytes), os_times).unwrap();
    assert_eq!(
        x_rep.core.as_ref().unwrap().created.as_ref().unwrap().raw,
        "2025-12-01T20:14:37Z"
    );
    assert_eq!(
        x_rep.core.as_ref().unwrap().creator.as_deref(),
        Some("Alex Mercer")
    );
}

#[test]
fn fresh_document_dates_macro_enabled_files_as_their_office_program_does() {
    // Word never writes seconds; a .docm dated to the second would show that a tool processed it.
    let fixed_now = UNIX_EPOCH + Duration::from_secs(1_764_620_077); // 2025-12-01T20:14:37Z
    let created = |kind| match OoxmlEditRequest::fresh_document(kind, fixed_now, false, false)
        .unwrap()
        .created
    {
        FieldEdit::Set { value } => value.raw,
        other => panic!("Fresh Document sets the created date, not {other:?}"),
    };
    assert_eq!(created(OoxmlKind::Docx), "2025-12-01T20:14:00Z");
    assert_eq!(created(OoxmlKind::MacroEnabledDoc), "2025-12-01T20:14:00Z");
    assert_eq!(
        created(OoxmlKind::MacroEnabledSheet),
        "2025-12-01T20:14:37Z"
    );
    assert_eq!(created(OoxmlKind::MacroEnabledDeck), "2025-12-01T20:14:37Z");
}

#[test]
fn date_only_and_minute_w3cdtf_and_non_1980_zip_times_preserve_precision() {
    let non_1980 = DateTime::from_date_and_time(2026, 11, 15, 14, 30, 0).unwrap();
    let mut parts = minimal_docx_parts();
    parts[3].1 = br#"<?xml version="1.0" encoding="UTF-8"?>
<x:coreProperties xmlns:x="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:d="http://purl.org/dc/elements/1.1/"
  xmlns:dt="http://purl.org/dc/terms/"
  xmlns:s="http://www.w3.org/2001/XMLSchema-instance">
  <d:title>Old Title</d:title>
  <dt:created s:type="dt:W3CDTF">2020-01-01</dt:created>
  <dt:modified s:type="dt:W3CDTF">2026-12-01T20:14Z</dt:modified>
</x:coreProperties>"#;
    let raw = build_zip(&parts, non_1980);

    let os_times = read_os_timestamps(&fixture_path("word_sample.docx")).unwrap();
    let before = inspect_ooxml_reader(&mut Cursor::new(&raw), os_times.clone()).unwrap();
    assert!(!before.timestamps.archive.as_ref().unwrap().all_office_1980);
    assert_eq!(
        before
            .core
            .as_ref()
            .unwrap()
            .created
            .as_ref()
            .unwrap()
            .precision,
        W3cdtfPrecision::DateOnly
    );
    assert_eq!(
        before
            .core
            .as_ref()
            .unwrap()
            .modified
            .as_ref()
            .unwrap()
            .precision,
        W3cdtfPrecision::Minute
    );

    // Edit title + normalise ZIP timestamps: untouched dates MUST keep exact raw strings!
    let req = OoxmlEditRequest {
        title: FieldEdit::Set {
            value: "New Title".to_owned(),
        },
        normalise_zip_timestamps_1980: true,
        ..OoxmlEditRequest::default()
    };
    let (out_c, inv) =
        rewrite_ooxml_stream(Cursor::new(&raw), Cursor::new(Vec::new()), &req).unwrap();
    let out_bytes = out_c.into_inner();
    let dir = temp_dir("w3cdtf");
    let p = dir.join("out.docx");
    fs::write(&p, &out_bytes).unwrap();
    verify_ooxml_staged(&p, &inv).unwrap();

    let after = inspect_ooxml_reader(&mut Cursor::new(&out_bytes), os_times).unwrap();
    assert!(after.timestamps.archive.as_ref().unwrap().all_office_1980);
    assert_eq!(
        after.core.as_ref().unwrap().title.as_deref(),
        Some("New Title")
    );
    assert_eq!(
        after.core.as_ref().unwrap().created.as_ref().unwrap().raw,
        "2020-01-01"
    );
    assert_eq!(
        after.core.as_ref().unwrap().modified.as_ref().unwrap().raw,
        "2026-12-01T20:14Z"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn missing_core_xml_inspects_cleanly_and_is_created_when_user_sets_field() {
    let raw = build_zip(
        &[
            (
                "[Content_Types].xml",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
</Types>"#,
            ),
            (
                "_rels/.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#,
            ),
            (
                "word/document.xml",
                br#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>No core yet</w:t></w:r></w:p></w:body></w:document>"#,
            ),
        ],
        DateTime::default(),
    );

    let os_times = read_os_timestamps(&fixture_path("word_sample.docx")).unwrap();
    let rep = inspect_ooxml_reader(&mut Cursor::new(&raw), os_times.clone()).unwrap();
    assert!(rep.core.is_none());

    let req = OoxmlEditRequest {
        title: FieldEdit::Set {
            value: "Created Core".to_owned(),
        },
        created: FieldEdit::Set {
            value: OoxmlDate::from_date_only(2024, 9, 15).unwrap(),
        },
        ..OoxmlEditRequest::default()
    };
    let (out_c, inv) =
        rewrite_ooxml_stream(Cursor::new(&raw), Cursor::new(Vec::new()), &req).unwrap();
    let out_bytes = out_c.into_inner();
    let dir = temp_dir("create-core");
    let p = dir.join("out.docx");
    fs::write(&p, &out_bytes).unwrap();
    verify_ooxml_staged(&p, &inv).unwrap();

    let rep2 = inspect_ooxml_reader(&mut Cursor::new(&out_bytes), os_times).unwrap();
    assert_eq!(
        rep2.core.as_ref().unwrap().title.as_deref(),
        Some("Created Core")
    );
    assert_eq!(
        rep2.core.as_ref().unwrap().created.as_ref().unwrap().raw,
        "2024-09-15"
    );

    let _ = fs::remove_dir_all(&dir);
}

// =================================================================================================
// 5. Safety invariants: bibliography customXml, MSIP sensitivity labels, Excel mixed VML, detectors
// =================================================================================================

#[test]
fn preserves_bibliography_custom_xml_and_msip_sensitivity_labels_while_removing_sharepoint_xml() {
    let raw = build_zip(
        &[
            (
                "[Content_Types].xml",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/docProps/custom.xml" ContentType="application/vnd.openxmlformats-officedocument.custom-properties+xml"/>
  <Override PartName="/customXml/itemProps1.xml" ContentType="application/vnd.openxmlformats-officedocument.customXmlProperties+xml"/>
  <Override PartName="/customXml/itemProps2.xml" ContentType="application/vnd.openxmlformats-officedocument.customXmlProperties+xml"/>
</Types>"#,
            ),
            (
                "_rels/.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/custom-properties" Target="docProps/custom.xml"/>
</Relationships>"#,
            ),
            (
                "word/document.xml",
                br#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Citations</w:t></w:r></w:p></w:body></w:document>"#,
            ),
            (
                "word/_rels/document.xml.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="../customXml/item1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXml" Target="../customXml/item2.xml"/>
</Relationships>"#,
            ),
            (
                "customXml/item1.xml",
                br#"<?xml version="1.0"?><b:Sources xmlns:b="http://schemas.openxmlformats.org/officeDocument/2006/bibliography"><b:Source><b:Tag>Ref1</b:Tag></b:Source></b:Sources>"#,
            ),
            (
                "customXml/_rels/item1.xml.rels",
                br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps" Target="itemProps1.xml"/></Relationships>"#,
            ),
            (
                "customXml/itemProps1.xml",
                br#"<?xml version="1.0"?><ds:datastoreItem xmlns:ds="http://schemas.openxmlformats.org/officeDocument/2006/customXml" ds:itemID="{11111111-1111-1111-1111-111111111111}"/>"#,
            ),
            (
                "customXml/item2.xml",
                br#"<?xml version="1.0"?><p:properties xmlns:p="http://schemas.microsoft.com/office/2006/metadata/properties"><documentManagement/></p:properties>"#,
            ),
            (
                "customXml/_rels/item2.xml.rels",
                br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps" Target="itemProps2.xml"/></Relationships>"#,
            ),
            (
                "customXml/itemProps2.xml",
                br#"<?xml version="1.0"?><ds:datastoreItem xmlns:ds="http://schemas.openxmlformats.org/officeDocument/2006/customXml" ds:itemID="{22222222-2222-2222-2222-222222222222}"/>"#,
            ),
            (
                "docProps/custom.xml",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="MSIP_Label_00000000-0000-0000-0000-000000000001_Enabled"><vt:lpwstr>true</vt:lpwstr></property>
</Properties>"#,
            ),
        ],
        DateTime::default(),
    );

    let (out_c, inv) = rewrite_ooxml_stream(
        Cursor::new(&raw),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap();
    let out_bytes = out_c.into_inner();
    let dir = temp_dir("bib-msip");
    let p = dir.join("out.docx");
    fs::write(&p, &out_bytes).unwrap();
    verify_ooxml_staged(&p, &inv).unwrap();

    let (names, _) = read_all_zip_parts(&out_bytes);
    // Bibliography & MSIP sensitivity labels MUST survive.
    assert!(names.contains(&"customXml/item1.xml".to_owned()));
    assert!(names.contains(&"customXml/itemProps1.xml".to_owned()));
    assert!(names.contains(&"docProps/custom.xml".to_owned()));
    // SharePoint customXml MUST be removed along with its props and rels.
    assert!(!names.contains(&"customXml/item2.xml".to_owned()));
    assert!(!names.contains(&"customXml/itemProps2.xml".to_owned()));
    assert!(!names.contains(&"customXml/_rels/item2.xml.rels".to_owned()));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn excel_mixed_vml_strips_only_notes_and_keeps_form_control_and_legacy_drawing() {
    let raw = build_zip(
        &[
            (
                "[Content_Types].xml",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="vml" ContentType="application/vnd.openxmlformats-officedocument.vmlDrawing"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
  <Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
  <Override PartName="/xl/comments1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.comments+xml"/>
</Types>"#,
            ),
            (
                "_rels/.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                br#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                br#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheetData/><legacyDrawing r:id="rId1"/></worksheet>"#,
            ),
            (
                "xl/worksheets/_rels/sheet1.xml.rels",
                br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/vmlDrawing" Target="../drawings/vmlDrawing1.vml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="../comments1.xml"/></Relationships>"#,
            ),
            (
                "xl/comments1.xml",
                br#"<?xml version="1.0"?><comments xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><authors><author>Alex Mercer</author></authors><commentList/></comments>"#,
            ),
            (
                "xl/drawings/vmlDrawing1.vml",
                br##"<xml xmlns:v="urn:schemas-microsoft-com:vml" xmlns:x="urn:schemas-microsoft-com:office:excel"><v:shape id="_x0000_s1025" type="#_x0000_t202"><x:ClientData ObjectType="Note"><x:Row>1</x:Row></x:ClientData></v:shape><v:shape id="_x0000_s1026" type="#_x0000_t201"><x:ClientData ObjectType="Button"><x:Row>3</x:Row></x:ClientData></v:shape></xml>"##,
            ),
        ],
        DateTime::default(),
    );

    let (out_c, inv) = rewrite_ooxml_stream(
        Cursor::new(&raw),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap();
    let out_bytes = out_c.into_inner();
    let dir = temp_dir("mixed-vml");
    let p = dir.join("out.xlsx");
    fs::write(&p, &out_bytes).unwrap();
    verify_ooxml_staged(&p, &inv).unwrap();

    let (names, parts) = read_all_zip_parts(&out_bytes);
    assert!(!names.contains(&"xl/comments1.xml".to_owned()));
    assert!(names.contains(&"xl/drawings/vmlDrawing1.vml".to_owned()));
    let vml = std::str::from_utf8(parts.get("xl/drawings/vmlDrawing1.vml").unwrap()).unwrap();
    assert!(!vml.contains("ObjectType=\"Note\""));
    assert!(vml.contains("ObjectType=\"Button\""));
    let sheet = std::str::from_utf8(parts.get("xl/worksheets/sheet1.xml").unwrap()).unwrap();
    assert!(sheet.contains("<legacyDrawing r:id=\"rId1\""));

    let _ = fs::remove_dir_all(&dir);
}

// =================================================================================================
// 6. Malformed ZIP, XML security (DOCTYPE, bad encoding, deep nesting), and O7 zip-bomb caps
// =================================================================================================

#[test]
fn rejects_doctype_bad_encoding_and_deep_nesting_inside_ooxml_parts() {
    let os_times = read_os_timestamps(&fixture_path("word_sample.docx")).unwrap();

    // DOCTYPE in core.xml
    let mut parts_dt = minimal_docx_parts();
    parts_dt[3].1 = br#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY e "v">]><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"/>"#;
    let z_dt = build_zip(&parts_dt, DateTime::default());
    assert_eq!(
        inspect_ooxml_reader(&mut Cursor::new(&z_dt), os_times.clone()).unwrap_err(),
        AppError::MalformedPackage
    );

    // Disallowed encoding (ISO-8859-1) in core.xml
    let mut parts_enc = minimal_docx_parts();
    parts_enc[3].1 = br#"<?xml version="1.0" encoding="ISO-8859-1"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"/>"#;
    let z_enc = build_zip(&parts_enc, DateTime::default());
    assert_eq!(
        inspect_ooxml_reader(&mut Cursor::new(&z_enc), os_times.clone()).unwrap_err(),
        AppError::MalformedPackage
    );

    // Deep nesting (> 256) in word/document.xml
    let mut deep = String::from(
        r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
    );
    for _ in 0..270 {
        deep.push_str("<a>");
    }
    for _ in 0..270 {
        deep.push_str("</a>");
    }
    deep.push_str("</w:document>");
    let mut parts_deep = minimal_docx_parts();
    parts_deep[2].1 = deep.as_bytes();
    let z_deep = build_zip(&parts_deep, DateTime::default());
    assert_eq!(
        inspect_ooxml_reader(&mut Cursor::new(&z_deep), os_times).unwrap_err(),
        AppError::MalformedPackage
    );
}

#[test]
fn rejects_local_vs_central_mismatch_and_enforces_o7_counting_budget_without_ratio_false_positive()
{
    // Local vs Central filename mismatch must fail strict pre-validation.
    let mut z = build_zip(&minimal_docx_parts(), DateTime::default());
    // Corrupt 1 byte of the first entry's local filename ("[" -> "X" at offset 30).
    assert_eq!(z[30], b'[');
    z[30] = b'X';
    assert_eq!(
        validate_zip_container(&mut Cursor::new(&z)).unwrap_err(),
        AppError::MalformedPackage
    );

    // O7: High-ratio (~1000:1) 2 MiB zeros succeeds under a 4 MiB cap (no ratio cap!),
    // while exceeding a 512 KiB byte cap fails cleanly with ArchiveLimitExceeded.
    let zeros = vec![0u8; 2 * 1024 * 1024];
    let high_ratio = build_zip(&[("zeros.xml", &zeros)], DateTime::default());
    assert!(high_ratio.len() < 10_000, "zeros should compress >200:1");

    let mut archive = ZipArchive::new(Cursor::new(&high_ratio)).unwrap();
    let mut ok_budget = InflationBudget::new(4 * 1024 * 1024);
    let inflated =
        read_entry_bounded(&mut archive, "zeros.xml", &mut ok_budget, 4 * 1024 * 1024).unwrap();
    assert_eq!(inflated.len(), 2 * 1024 * 1024);

    let mut tight_budget = InflationBudget::new(512 * 1024);
    assert_eq!(
        read_entry_bounded(&mut archive, "zeros.xml", &mut tight_budget, 512 * 1024),
        Err(AppError::ArchiveLimitExceeded)
    );
}

// =================================================================================================
// 7. Full M2 save-pipeline integration (save_ooxml_edit + StagingJournal + FileRegistry)
// =================================================================================================

#[test]
fn detects_cached_word_fields_external_rels_printer_settings_pivot_caches_and_embedded_objects() {
    let os_times = read_os_timestamps(&fixture_path("word_sample.docx")).unwrap();

    // Word document with cached AUTHOR/FILENAME fields, attachedTemplate external rel, printerSettings, embedded object, media
    let word_raw = build_zip(
        &[
            (
                "[Content_Types].xml",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="bin" ContentType="application/octet-stream"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/>
</Types>"#,
            ),
            (
                "_rels/.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#,
            ),
            (
                "word/document.xml",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:instrText> AUTHOR </w:instrText></w:r>
      <w:fldSimple w:instr=" FILENAME \p "/>
    </w:p>
  </w:body>
</w:document>"#,
            ),
            (
                "word/_rels/document.xml.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/printerSettings" Target="printerSettings/printerSettings1.bin"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject" Target="embeddings/oleObject1.bin"/>
</Relationships>"#,
            ),
            (
                "word/settings.xml",
                br#"<?xml version="1.0"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#,
            ),
            (
                "word/_rels/settings.xml.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/attachedTemplate" Target="file:///C:/Synthetic/Templates/Corp.dotx" TargetMode="External"/>
</Relationships>"#,
            ),
            ("word/printerSettings/printerSettings1.bin", b"synthetic-printer"),
            ("word/embeddings/oleObject1.bin", b"synthetic-ole"),
            ("word/media/image1.png", b"\x89PNG\r\n\x1a\n"),
        ],
        DateTime::default(),
    );

    let rep = inspect_ooxml_reader(&mut Cursor::new(&word_raw), os_times.clone()).unwrap();
    let ids: Vec<&str> = rep.findings.iter().map(|f| f.id).collect();
    assert!(ids.contains(&"ooxml_cached_fields"));
    assert!(ids.contains(&"ooxml_external_relationships"));
    assert!(ids.contains(&"ooxml_printer_settings"));
    assert!(ids.contains(&"ooxml_embedded_objects"));
    assert!(ids.contains(&"ooxml_embedded_media"));

    // Excel workbook with pivotCacheDefinition and externalLink
    let xl_raw = build_zip(
        &[
            (
                "[Content_Types].xml",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
</Types>"#,
            ),
            (
                "_rels/.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                br#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets/></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/pivotCacheDefinition" Target="pivotCache/pivotCacheDefinition1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/externalLink" Target="externalLinks/externalLink1.xml"/>
</Relationships>"#,
            ),
            ("xl/pivotCache/pivotCacheDefinition1.xml", b"<pivotCacheDefinition/>"),
            ("xl/externalLinks/externalLink1.xml", b"<externalLink/>"),
        ],
        DateTime::default(),
    );

    let xrep = inspect_ooxml_reader(&mut Cursor::new(&xl_raw), os_times).unwrap();
    let xids: Vec<&str> = xrep.findings.iter().map(|f| f.id).collect();
    assert!(xids.contains(&"ooxml_pivot_caches"));
    assert!(xids.contains(&"ooxml_excel_external_links"));
}

#[test]
fn save_ooxml_edit_works_end_to_end_through_m2_pipeline_for_copy_overwrite_and_conflict_refresh() {
    let dir = temp_dir("m2-save");
    let work_file = dir.join("report.docx");
    let copy_out = dir.join("report_clean.docx");
    let journal_dir = dir.join("journal");

    fs::copy(fixture_path("word_sample.docx"), &work_file).unwrap();
    let journal = Arc::new(StagingJournal::open(&journal_dir));
    let registry = FileRegistry::default();
    let Registration::Added(summary) = registry.register(&work_file).unwrap() else {
        panic!("expected Added");
    };
    let file_id = FileId::parse(&summary.id).unwrap();

    // 1. Save-as-Copy (default suffix)
    let copy_outcome = save_ooxml_edit(
        &journal,
        &registry,
        file_id,
        &OoxmlEditRequest::corporate_clean(false),
        SaveMode::Copy {
            suffix: "_clean".to_owned(),
        },
        TargetOsTimestamps::default(),
        false,
    )
    .unwrap();
    assert_eq!(copy_outcome.output_path, copy_out);
    assert!(copy_out.exists());
    let copy_rep = inspect_ooxml_path(&copy_out).unwrap();
    assert_eq!(copy_rep.core.as_ref().unwrap().creator, None);

    // 2. OverwriteInPlace -> registry refreshes so a 2nd consecutive in-place save works.
    let fixed = TypedTime::parse_iso("2025-08-15T14:30:00Z").unwrap();
    let req1 = OoxmlEditRequest {
        title: FieldEdit::Set {
            value: "First In-Place Edit".to_owned(),
        },
        created: FieldEdit::Set {
            value: OoxmlDate::from_typed_for_producer(fixed, TimestampProducer::Word).unwrap(),
        },
        ..OoxmlEditRequest::default()
    };
    let in_place_1 = save_ooxml_edit(
        &journal,
        &registry,
        file_id,
        &req1,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
            remove_other_streams: false,
        },
        TargetOsTimestamps::default(),
        false,
    )
    .unwrap();
    assert_eq!(in_place_1.output_path, work_file);
    assert!(in_place_1.placed.is_some());

    let req2 = OoxmlEditRequest {
        title: FieldEdit::Set {
            value: "Second In-Place Edit".to_owned(),
        },
        ..OoxmlEditRequest::default()
    };
    save_ooxml_edit(
        &journal,
        &registry,
        file_id,
        &req2,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
            remove_other_streams: false,
        },
        TargetOsTimestamps::default(),
        false,
    )
    .unwrap();

    let final_rep = inspect_ooxml_path(&work_file).unwrap();
    assert_eq!(
        final_rep.core.as_ref().unwrap().title.as_deref(),
        Some("Second In-Place Edit")
    );
    assert_eq!(
        final_rep
            .core
            .as_ref()
            .unwrap()
            .created
            .as_ref()
            .unwrap()
            .raw,
        "2025-08-15T14:30:00Z"
    );

    // 3. Simulate external file change on disk: attempt must fail cleanly with FileChanged.
    let mut f = File::options().write(true).open(&work_file).unwrap();
    f.seek(SeekFrom::Start(0)).unwrap();
    let orig_bytes = fs::read(&copy_out).unwrap();
    f.set_len(0).unwrap();
    f.write_all(&orig_bytes).unwrap();
    f.sync_all().unwrap();
    drop(f);

    let conflict_err = save_ooxml_edit(
        &journal,
        &registry,
        file_id,
        &OoxmlEditRequest {
            title: FieldEdit::Set {
                value: "After Conflict".to_owned(),
            },
            ..OoxmlEditRequest::default()
        },
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
            remove_other_streams: false,
        },
        TargetOsTimestamps::default(),
        false,
    )
    .unwrap_err();
    assert_eq!(conflict_err.error, AppError::FileChanged);

    // Journal folder must contain zero leftover journal entries.
    let leftover = fs::read_dir(&journal_dir).map(|rd| rd.count()).unwrap_or(0);
    assert_eq!(leftover, 0);

    let _ = fs::remove_dir_all(&dir);
}

fn entries_of(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Two-phase saves (PLAN M6): a prepared Office change waits in the private folder with the values it
/// changes, and the commit saves exactly the file that was checked.
#[test]
fn a_prepared_office_change_lists_what_it_changes_and_saves_exactly_that() {
    let dir = temp_dir("prepared");
    let docs = dir.join("docs");
    let private = dir.join("private");
    fs::create_dir_all(&docs).unwrap();
    let original = docs.join("report.docx");
    fs::copy(fixture_path("word_sample.docx"), &original).unwrap();
    let original_bytes = fs::read(&original).unwrap();
    let author = inspect_ooxml_path(&original)
        .unwrap()
        .core
        .unwrap()
        .creator
        .expect("the fixture names an author");
    let registry = FileRegistry::default();
    let Registration::Added(summary) = registry.register(&original).unwrap() else {
        panic!("expected Added");
    };
    let id = FileId::parse(&summary.id).unwrap();
    let clean = OfficeSaveRequest::CorporateClean {
        anonymise_tracked_changes: false,
    };

    let change =
        prepare_ooxml_save(&registry, &private, id, &clean, false, SystemTime::now()).unwrap();
    // Nothing is written beside the original before the commit.
    assert_eq!(entries_of(&docs), ["report.docx"]);
    assert!(change.output.path().starts_with(&private));
    assert_eq!(
        change.output.path().extension().and_then(|e| e.to_str()),
        Some("docx")
    );
    let row = |section: &str, name: &str| {
        change
            .diff
            .rows
            .iter()
            .find(|row| row.section == section && row.name == name)
            .map(|row| (row.before.clone(), row.after.clone()))
    };
    assert_eq!(row("Core properties", "Author"), Some((Some(author), None)));
    assert_eq!(
        row("Files in the package", "word/comments.xml"),
        Some((Some("present".to_owned()), None))
    );
    assert_eq!(
        row("Files in the package", "docProps/custom.xml"),
        Some((Some("present".to_owned()), None))
    );
    // The document's text is kept: not listed.
    assert_eq!(row("Files in the package", "word/document.xml"), None);
    assert!(change.diff.unchanged >= 1);

    let checked = fs::read(change.output.path()).unwrap();
    let journal = Arc::new(StagingJournal::open(dir.join("journal")));
    let outcome = commit_checked(
        &change,
        &journal,
        &registry,
        SaveMode::Copy {
            suffix: "_clean".to_owned(),
        },
        TargetOsTimestamps::default(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(outcome.output_path, docs.join("report_clean.docx"));
    assert_eq!(fs::read(&outcome.output_path).unwrap(), checked);
    assert_eq!(
        inspect_ooxml_path(&outcome.output_path)
            .unwrap()
            .core
            .unwrap()
            .creator,
        None
    );
    assert_eq!(fs::read(&original).unwrap(), original_bytes);
    // The prepared file goes with the change.
    drop(change);
    assert_eq!(entries_of(&private), Vec::<String>::new());

    // A change made from a file that changed since is not saved.
    let change =
        prepare_ooxml_save(&registry, &private, id, &clean, false, SystemTime::now()).unwrap();
    fs::write(&original, b"edited elsewhere").unwrap();
    let refused = commit_checked(
        &change,
        &journal,
        &registry,
        SaveMode::Copy {
            suffix: "_clean".to_owned(),
        },
        TargetOsTimestamps::default(),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert_eq!(refused.error, AppError::FileChanged);
    assert_eq!(entries_of(&docs), ["report.docx", "report_clean.docx"]);
    drop(change);

    let _ = fs::remove_dir_all(&dir);
}

/// What an Office preparation refuses leaves nothing in the private folder.
#[test]
fn office_preparations_refuse_what_they_cannot_do_and_leave_nothing() {
    let dir = temp_dir("prepare-refused");
    let private = dir.join("private");
    let tracked = dir.join("tracked.docx");
    fs::copy(fixture_path("word_tracked.docx"), &tracked).unwrap();
    let registry = FileRegistry::default();
    let Registration::Added(summary) = registry.register(&tracked).unwrap() else {
        panic!("expected Added");
    };
    let id = FileId::parse(&summary.id).unwrap();
    let prepare = |request: &OfficeSaveRequest| {
        prepare_ooxml_save(&registry, &private, id, request, false, SystemTime::now())
    };

    // Nothing chosen.
    let nothing = OfficeSaveRequest::Custom {
        edit: Box::default(),
    };
    assert!(matches!(
        prepare(&nothing),
        Err(AppError::InvalidProperty(message)) if message.contains("Nothing to change")
    ));
    // Tracked changes need the user's answer.
    assert!(matches!(
        prepare(&OfficeSaveRequest::CorporateClean {
            anonymise_tracked_changes: false
        }),
        Err(AppError::TrackedChangesPresent { .. })
    ));
    assert_eq!(entries_of(&private), Vec::<String>::new());
    // A title Office cannot hold.
    let control = OfficeSaveRequest::Custom {
        edit: Box::new(OfficeEdit {
            title: FieldEdit::Set {
                value: "Report\u{7}".to_owned(),
            },
            ..OfficeEdit::default()
        }),
    };
    assert!(matches!(
        prepare(&control),
        Err(AppError::InvalidProperty(message)) if message.contains("control characters")
    ));
    assert_eq!(entries_of(&private), Vec::<String>::new());

    // With the answer, the tracked changes are kept with their authors anonymised.
    let change = prepare(&OfficeSaveRequest::CorporateClean {
        anonymise_tracked_changes: true,
    })
    .unwrap();
    assert_eq!(entries_of(&private).len(), 1);
    drop(change);
    assert_eq!(entries_of(&private), Vec::<String>::new());

    let _ = fs::remove_dir_all(&dir);
}

// =================================================================================================
// 8. Checked-in fixtures PII hygiene verification (O13)
// =================================================================================================

#[test]
fn checked_in_fixtures_contain_no_personal_data_leaks() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("ooxml");
    let mut archive_count = 0usize;

    for entry in fs::read_dir(&dir).expect("fixtures/ooxml must exist") {
        let path = entry.unwrap().path();
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "docx" | "xlsx" | "pptx") {
            continue;
        }
        archive_count += 1;
        let bytes = fs::read(&path).unwrap();
        let (_, parts) = read_all_zip_parts(&bytes);
        for (name, data) in parts {
            let lower_name = name.to_ascii_lowercase();
            assert!(
                !lower_name.contains("printersettings"),
                "printer settings binary found in {:?}::{name}",
                path.file_name()
            );
            if !(lower_name.ends_with(".xml")
                || lower_name.ends_with(".rels")
                || lower_name.ends_with(".vml"))
            {
                continue;
            }
            let text = std::str::from_utf8(&data).expect("XML part must be UTF-8");
            let lower = text.to_ascii_lowercase();
            assert!(
                !lower.contains(":\\users\\")
                    && !lower.contains(":/users/")
                    && !lower.contains("/users/")
                    && !lower.contains("/home/"),
                "local user path leaked in {:?}::{name}",
                path.file_name()
            );
            // Account details: only the synthetic provider (or Office's "None" for local accounts).
            for (i, _) in lower.match_indices("providerid=\"") {
                let value = lower[i + "providerid=\"".len()..]
                    .split('"')
                    .next()
                    .unwrap_or_default();
                assert!(
                    matches!(value, "syntheticprovider" | "none"),
                    "non-synthetic account providerId '{value}' in {:?}::{name}",
                    path.file_name()
                );
            }
            for (i, _) in lower.match_indices("userid=\"") {
                let value = lower[i + "userid=\"".len()..]
                    .split('"')
                    .next()
                    .unwrap_or_default();
                assert!(
                    !(value.len() == 16 && value.bytes().all(|b| b.is_ascii_hexdigit())),
                    "account user ID pattern in {:?}::{name}",
                    path.file_name()
                );
            }
            for leak in [
                "windows live",
                "d.docs.live.net/",
                "-my.sharepoint.com/personal/",
            ] {
                assert!(
                    !lower.contains(leak),
                    "account or personal cloud address '{leak}' in {:?}::{name}",
                    path.file_name()
                );
            }
            for prefix in ["desktop-", "laptop-"] {
                for (i, _) in lower.match_indices(prefix) {
                    let rest = &lower[i + prefix.len()..];
                    let run = rest
                        .bytes()
                        .take_while(|b| b.is_ascii_alphanumeric())
                        .count();
                    let starts_word = i == 0 || !lower.as_bytes()[i - 1].is_ascii_alphanumeric();
                    assert!(
                        !(starts_word && run >= 5),
                        "Windows computer name pattern in {:?}::{name}",
                        path.file_name()
                    );
                }
            }
            for (var, generic) in [
                (
                    "USERNAME",
                    &[
                        "runneradmin",
                        "runner",
                        "administrator",
                        "admin",
                        "user",
                        "containeradministrator",
                    ][..],
                ),
                (
                    "COMPUTERNAME",
                    &["localhost", "runner", "buildkitsandbox"][..],
                ),
            ] {
                if let Ok(value) = std::env::var(var) {
                    let value = value.to_ascii_lowercase();
                    if value.len() >= 4 && !generic.contains(&value.as_str()) {
                        assert!(
                            !lower.contains(&value),
                            "current {var} found in {:?}::{name}",
                            path.file_name()
                        );
                    }
                }
            }
            // Any email-like token inside fixtures must use an RFC 2606 synthetic domain.
            for token in text.split(['"', '\'', '<', '>', ' ', '\t', '\r', '\n']) {
                if let Some((_, domain)) = token.split_once('@')
                    && domain.contains('.')
                    && !domain.contains('{')
                {
                    let d = domain.to_ascii_lowercase();
                    assert!(
                        matches!(
                            d.as_str(),
                            "example.invalid" | "example.com" | "example.org" | "example.net"
                        ),
                        "non-synthetic email domain '{d}' in {:?}::{name}",
                        path.file_name()
                    );
                }
            }
        }
    }
    assert_eq!(archive_count, 4, "expected 4 checked-in OOXML fixtures");
}

// =================================================================================================
// 9. Package graph at any depth, cascade removals, unused parts and the verification gate
// =================================================================================================

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const PKG_RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const REL_TYPE_PREFIX: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/";

fn rel(id: &str, kind: &str, target: &str) -> String {
    format!(r#"<Relationship Id="{id}" Type="{REL_TYPE_PREFIX}{kind}" Target="{target}"/>"#)
}

fn rels_xml(items: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="{PKG_RELS_NS}">{items}</Relationships>"#
    )
}

/// Minimal Word package with `body`, document relationships and content-type overrides; an
/// `extra` part replaces a base part of the same name.
fn synthetic_docx(body: &str, doc_rels: &str, overrides: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Default Extension="dat" ContentType="application/octet-stream"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/><Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>{overrides}</Types>"#
    );
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#
    );
    let document_rels = rels_xml(doc_rels);
    let mut entries: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("word/document.xml", document.as_bytes()),
        ("word/_rels/document.xml.rels", document_rels.as_bytes()),
    ];
    for (name, data) in minimal_docx_parts() {
        if !entries.iter().any(|(n, _)| *n == name) {
            entries.push((name, data));
        }
    }
    entries.retain(|(name, _)| !extra.iter().any(|(n, _)| n == name));
    entries.extend_from_slice(extra);
    build_zip(&entries, DateTime::default())
}

/// Rewrites `bytes`, runs the pre-replace verification gate on the output and returns it.
fn rewrite_and_verify(bytes: &[u8], req: &OoxmlEditRequest) -> Vec<u8> {
    let (out, inv) =
        rewrite_ooxml_stream(Cursor::new(bytes), Cursor::new(Vec::new()), req).unwrap();
    let out = out.into_inner();
    let dir = temp_dir("verify");
    let path = dir.join("out.zip");
    fs::write(&path, &out).unwrap();
    let verdict = verify_ooxml_staged(&path, &inv);
    let _ = fs::remove_dir_all(&dir);
    verdict.unwrap();
    out
}

fn inspect_bytes(bytes: &[u8]) -> OoxmlInspectReport {
    let os_times = read_os_timestamps(&fixture_path("word_sample.docx")).unwrap();
    inspect_ooxml_reader(&mut Cursor::new(bytes), os_times).unwrap()
}

fn find_finding<'a>(rep: &'a OoxmlInspectReport, id: &str) -> Option<&'a OoxmlFinding> {
    rep.findings.iter().find(|f| f.id == id)
}

fn assert_no_removable_findings(rep: &OoxmlInspectReport) {
    assert!(
        rep.findings
            .iter()
            .all(|f| f.action != FindingAction::Removable),
        "removable findings left: {:?}",
        rep.findings
    );
}

#[test]
fn word_cleanup_reaches_comment_pictures_glossary_styles_and_percent_encoded_targets() {
    let body = r#"<w:p w:rsidR="00A1B2C3"><w:commentRangeStart w:id="0"/><w:r><w:t>Body text</w:t></w:r><w:commentRangeEnd w:id="0"/><w:r><w:commentReference w:id="0"/></w:r></w:p>"#;
    let doc_rels = [
        rel("rId1", "comments", "comments%20one.xml"),
        rel("rId2", "glossaryDocument", "glossary/document.xml"),
        rel("rId3", "styles", "styles.xml"),
    ]
    .concat();
    let overrides = r#"<Override PartName="/word/comments%20one.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/><Override PartName="/word/glossary/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.glossary+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>"#;
    let comments = format!(
        r#"<w:comments xmlns:w="{W_NS}"><w:comment w:id="0" w:author="Pat Doe" w:date="2026-11-01T10:00:00Z"><w:p><w:r><w:t>Look</w:t></w:r></w:p></w:comment></w:comments>"#
    );
    let comment_rels = rels_xml(&rel("rId1", "image", "media/comment.png"));
    let glossary = format!(
        r#"<w:glossaryDocument xmlns:w="{W_NS}"><w:docParts><w:docPart><w:docPartBody><w:p><w:ins w:id="1" w:author="Pat Doe" w:date="2026-11-01T10:00:00Z"><w:r><w:t>Saved block</w:t></w:r></w:ins></w:p></w:docPartBody></w:docPart></w:docParts></w:glossaryDocument>"#
    );
    let styles = format!(
        r#"<w:styles xmlns:w="{W_NS}"><w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/><w:rsid w:val="00724716"/></w:style></w:styles>"#
    );
    let raw = synthetic_docx(
        body,
        &doc_rels,
        overrides,
        &[
            ("word/comments one.xml", comments.as_bytes()),
            ("word/_rels/comments one.xml.rels", comment_rels.as_bytes()),
            ("word/media/comment.png", b"synthetic picture"),
            ("word/glossary/document.xml", glossary.as_bytes()),
            ("word/styles.xml", styles.as_bytes()),
        ],
    );

    let before = inspect_bytes(&raw);
    assert!(
        find_finding(&before, "ooxml_comments_or_authors")
            .unwrap()
            .location
            .contains("word/comments one.xml")
    );
    assert_eq!(
        before.tracked_changes.parts,
        vec!["word/glossary/document.xml".to_owned()]
    );
    let id_parts = &find_finding(&before, "ooxml_rsids_and_doc_ids")
        .unwrap()
        .location;
    assert!(id_parts.contains("word/document.xml") && id_parts.contains("word/styles.xml"));
    assert!(find_finding(&before, "ooxml_unreferenced_parts").is_none());

    // A tracked change in the glossary blocks the clean just like one in the body.
    let err = rewrite_ooxml_stream(
        Cursor::new(&raw),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap_err();
    assert!(
        matches!(err, AppError::TrackedChangesPresent { count: 1, .. }),
        "{err:?}"
    );

    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(true));
    let (names, parts) = read_all_zip_parts(&out);
    for gone in [
        "word/comments one.xml",
        "word/_rels/comments one.xml.rels",
        "word/media/comment.png",
    ] {
        assert!(!names.contains(&gone.to_owned()), "{gone} still present");
    }
    let text = |name: &str| String::from_utf8(parts[name].clone()).unwrap();
    let document = text("word/document.xml");
    assert!(document.contains("Body text"));
    assert!(!document.contains("comment"));
    assert!(!document.contains("rsid"));
    assert!(!text("word/styles.xml").contains("rsid"));
    let glossary_out = text("word/glossary/document.xml");
    assert!(glossary_out.contains(r#"<w:ins w:id="1" w:author="Author">"#));
    assert!(!glossary_out.contains("Pat Doe"));
    assert!(!text("[Content_Types].xml").contains("comments"));
    assert!(!text("word/_rels/document.xml.rels").contains("comments"));

    assert_no_removable_findings(&inspect_bytes(&out));
}

#[test]
fn unused_parts_hyperlink_base_and_labelled_custom_properties_are_reported_and_handled() {
    let body = "<w:p><w:r><w:t>Body</w:t></w:r></w:p>";
    let custom_override = r#"<Override PartName="/docProps/custom.xml" ContentType="application/vnd.openxmlformats-officedocument.custom-properties+xml"/>"#;
    let app = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><Application>Synthetic Producer</Application><HyperlinkBase>https://intranet.example.invalid/projects/</HyperlinkBase></Properties>"#;
    let orphan_custom = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="ClientCode"><vt:lpwstr>NW-2026-01</vt:lpwstr></property></Properties>"#;

    // docProps/custom.xml without a package relationship, plus leftover files nothing uses, one of
    // them an old copy of a label part. Office's own label part is not one of them even when
    // nothing refers to it: labels are kept.
    let label = br#"<?xml version="1.0" encoding="utf-8" standalone="yes"?><clbl:labelList xmlns:clbl="http://schemas.microsoft.com/office/2020/mipLabelMetadata"><clbl:label id="{00000000-0000-0000-0000-0000000000b1}" enabled="1" method="Standard" siteId="{00000000-0000-0000-0000-0000000000b2}" removed="0"/></clbl:labelList>"#;
    let raw = synthetic_docx(
        body,
        "",
        custom_override,
        &[
            ("docProps/app.xml", app),
            ("docProps/custom.xml", orphan_custom),
            ("[trash]/0001.dat", b"old content"),
            ("docMetadata/LabelInfo.xml", label),
            ("[trash]/oldLabelInfo.xml", label),
        ],
    );
    let before = inspect_bytes(&raw);
    let unused = find_finding(&before, "ooxml_unreferenced_parts").expect("unused parts reported");
    assert!(unused.location.contains("docProps/custom.xml"));
    assert!(unused.location.contains("[trash]/0001.dat"));
    assert!(unused.location.contains("[trash]/oldLabelInfo.xml"));
    assert!(
        !unused.location.contains("docMetadata/LabelInfo.xml"),
        "{}",
        unused.location
    );
    assert!(unused.explanation.ends_with(
        "Corporate Clean and Fresh Document remove them, and so does Edit properties with \"Files inside the document that nothing in it uses\"."
    ), "{}", unused.explanation);
    assert_eq!(
        find_finding(&before, "ooxml_sensitivity_label_part")
            .expect("label part reported")
            .location,
        "docMetadata/LabelInfo.xml"
    );
    assert!(find_finding(&before, "ooxml_hyperlink_base").is_some());

    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (names, parts) = read_all_zip_parts(&out);
    assert!(!names.contains(&"docProps/custom.xml".to_owned()));
    assert!(!names.contains(&"[trash]/0001.dat".to_owned()));
    assert!(!names.contains(&"[trash]/oldLabelInfo.xml".to_owned()));
    assert_eq!(parts["docMetadata/LabelInfo.xml"], label);
    assert!(!String::from_utf8_lossy(&parts["[Content_Types].xml"]).contains("custom.xml"));
    assert!(!String::from_utf8_lossy(&parts["docProps/app.xml"]).contains("HyperlinkBase"));
    assert_no_removable_findings(&inspect_bytes(&out));

    // Fresh Document removes the files the document does not use too, and leaves the rest of
    // app.xml (here its hyperlink base) as it is.
    let fixed_now = UNIX_EPOCH + Duration::from_secs(1_764_620_077);
    let fresh = OoxmlEditRequest::fresh_document(OoxmlKind::Docx, fixed_now, false, false).unwrap();
    let out = rewrite_and_verify(&raw, &fresh);
    let (names, parts) = read_all_zip_parts(&out);
    assert!(!names.contains(&"docProps/custom.xml".to_owned()));
    assert!(!names.contains(&"[trash]/0001.dat".to_owned()));
    assert!(!names.contains(&"[trash]/oldLabelInfo.xml".to_owned()));
    assert_eq!(parts["docMetadata/LabelInfo.xml"], label);
    assert!(!String::from_utf8_lossy(&parts["[Content_Types].xml"]).contains("custom.xml"));
    assert!(String::from_utf8_lossy(&parts["docProps/app.xml"]).contains("HyperlinkBase"));
    let after = inspect_bytes(&out);
    assert!(find_finding(&after, "ooxml_unreferenced_parts").is_none());
    assert!(find_finding(&after, "ooxml_hyperlink_base").is_some());

    // A custom.xml that also holds a sensitivity label is kept, and its other properties are
    // reported as kept rather than silently hidden behind the label finding.
    let root_rels = rels_xml(&format!(
        r#"{}<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>{}{}"#,
        rel("rId1", "officeDocument", "word/document.xml"),
        rel("rId3", "extended-properties", "docProps/app.xml"),
        rel("rId4", "custom-properties", "docProps/custom.xml"),
    ));
    let labelled = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="MSIP_Label_00000000-0000-0000-0000-000000000000_Enabled"><vt:lpwstr>true</vt:lpwstr></property><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name="ClientCode"><vt:lpwstr>NW-2026-01</vt:lpwstr></property></Properties>"#;
    let raw = synthetic_docx(
        body,
        "",
        custom_override,
        &[
            ("_rels/.rels", root_rels.as_bytes()),
            ("docProps/custom.xml", labelled),
        ],
    );
    let rep = inspect_bytes(&raw);
    assert!(find_finding(&rep, "ooxml_sensitivity_label_custom_props").is_some());
    let others = find_finding(&rep, "ooxml_custom_properties").expect("other properties reported");
    assert_eq!(others.action, FindingAction::DetectedOnly);
    assert!(others.title.starts_with("1 "), "{}", others.title);
    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    assert!(
        read_all_zip_parts(&out)
            .0
            .contains(&"docProps/custom.xml".to_owned())
    );
}

#[test]
fn zip_item_names_stored_percent_encoded_are_found_kept_and_cleaned() {
    // Some packaging libraries store the encoded form of a part name as the ZIP item name.
    let body = r#"<w:p><w:r><w:t>Body</w:t></w:r></w:p>"#;
    let doc_rels = [
        rel("rId1", "image", "media/my%20logo.png"),
        rel("rId2", "comments", "comments%20two.xml"),
    ]
    .concat();
    let overrides = r#"<Override PartName="/word/media/my%20logo.png" ContentType="image/png"/><Override PartName="/word/comments%20two.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/>"#;
    let comments = format!(
        r#"<w:comments xmlns:w="{W_NS}"><w:comment w:id="0" w:author="Pat Doe"><w:p><w:r><w:t>Note</w:t></w:r></w:p></w:comment></w:comments>"#
    );
    let raw = synthetic_docx(
        body,
        &doc_rels,
        overrides,
        &[
            ("word/media/my%20logo.png", b"synthetic picture"),
            ("word/comments%20two.xml", comments.as_bytes()),
        ],
    );

    let before = inspect_bytes(&raw);
    assert!(find_finding(&before, "ooxml_unreferenced_parts").is_none());
    assert!(
        find_finding(&before, "ooxml_comments_or_authors")
            .unwrap()
            .location
            .contains("word/comments%20two.xml")
    );

    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (names, parts) = read_all_zip_parts(&out);
    assert!(names.contains(&"word/media/my%20logo.png".to_owned()));
    assert!(!names.contains(&"word/comments%20two.xml".to_owned()));
    let text = |name: &str| String::from_utf8(parts[name].clone()).unwrap();
    let doc_rels_out = text("word/_rels/document.xml.rels");
    assert!(doc_rels_out.contains("media/my%20logo.png"));
    assert!(!doc_rels_out.contains("comments"));
    let ct_out = text("[Content_Types].xml");
    assert!(ct_out.contains("/word/media/my%20logo.png"));
    assert!(!ct_out.contains("comments"));
    assert_no_removable_findings(&inspect_bytes(&out));
}

#[test]
fn core_and_app_parts_left_without_a_relationship_are_replaced_not_duplicated() {
    let body = "<w:p><w:r><w:t>Body</w:t></w:r></w:p>";
    // The package relationships name only the main document; docProps/core.xml and app.xml are
    // still in the archive (with their content-type overrides) but nothing refers to them.
    let root_rels = rels_xml(&rel("rId1", "officeDocument", "word/document.xml"));
    let stale_core = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:creator>Pat Doe</dc:creator><cp:revision>7</cp:revision></cp:coreProperties>"#;
    let raw = synthetic_docx(
        body,
        "",
        "",
        &[
            ("_rels/.rels", root_rels.as_bytes()),
            ("docProps/core.xml", stale_core),
        ],
    );
    let before = inspect_bytes(&raw);
    let unused = find_finding(&before, "ooxml_unreferenced_parts").expect("unused parts reported");
    assert!(unused.location.contains("docProps/core.xml"));
    assert!(unused.location.contains("docProps/app.xml"));

    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (names, parts) = read_all_zip_parts(&out);
    for part in ["docProps/core.xml", "docProps/app.xml"] {
        assert_eq!(
            names.iter().filter(|n| n.as_str() == part).count(),
            1,
            "{part}"
        );
    }
    let text = |name: &str| String::from_utf8(parts[name].clone()).unwrap();
    let core = text("docProps/core.xml");
    assert!(!core.contains("Pat Doe"));
    assert!(core.contains("<cp:revision>1</cp:revision>"));
    let ct_out = text("[Content_Types].xml");
    assert_eq!(ct_out.matches("/docProps/core.xml").count(), 1);
    assert_eq!(ct_out.matches("/docProps/app.xml").count(), 1);
    let root_out = text("_rels/.rels");
    assert!(root_out.contains("Target=\"docProps/core.xml\""));
    assert!(root_out.contains("Target=\"docProps/app.xml\""));
    let after = inspect_bytes(&out);
    assert!(find_finding(&after, "ooxml_unreferenced_parts").is_none());
    assert_no_removable_findings(&after);

    // Fresh Document removes the unused files too, then writes its new parts the same way.
    let fixed_now = UNIX_EPOCH + Duration::from_secs(1_764_620_077);
    let fresh = OoxmlEditRequest::fresh_document(OoxmlKind::Docx, fixed_now, false, false).unwrap();
    let out = rewrite_and_verify(&raw, &fresh);
    let (names, parts) = read_all_zip_parts(&out);
    for part in ["docProps/core.xml", "docProps/app.xml"] {
        assert_eq!(
            names.iter().filter(|n| n.as_str() == part).count(),
            1,
            "{part}"
        );
    }
    let text = |name: &str| String::from_utf8(parts[name].clone()).unwrap();
    assert!(text("docProps/core.xml").contains("<cp:revision>1</cp:revision>"));
    let ct_out = text("[Content_Types].xml");
    assert_eq!(ct_out.matches("/docProps/core.xml").count(), 1);
    assert_eq!(ct_out.matches("/docProps/app.xml").count(), 1);
    let root_out = text("_rels/.rels");
    assert!(root_out.contains("Target=\"docProps/core.xml\""));
    assert!(root_out.contains("Target=\"docProps/app.xml\""));
    assert!(find_finding(&inspect_bytes(&out), "ooxml_unreferenced_parts").is_none());
}

#[test]
fn core_properties_under_the_ecma_relationship_type_are_found_and_edited_in_place() {
    let body = "<w:p><w:r><w:t>Body</w:t></w:r></w:p>";
    let core = br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:title>Quarterly plan</dc:title><dc:creator>Pat Doe</dc:creator><cp:revision>7</cp:revision><dcterms:created xsi:type="dcterms:W3CDTF">2025-06-01T09:00:00Z</dcterms:created></cp:coreProperties>"#;
    // ECMA-376 1st edition type, spelled with a lower-case "officedocument".
    let root_rels = rels_xml(&format!(
        r#"{}<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officedocument/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>{}"#,
        rel("rId1", "officeDocument", "word/document.xml"),
        rel("rId3", "extended-properties", "docProps/app.xml"),
    ));
    let raw = synthetic_docx(
        body,
        "",
        "",
        &[
            ("_rels/.rels", root_rels.as_bytes()),
            ("docProps/core.xml", core),
        ],
    );
    let before = inspect_bytes(&raw);
    assert_eq!(
        before.core.as_ref().unwrap().creator.as_deref(),
        Some("Pat Doe")
    );
    assert!(find_finding(&before, "ooxml_unreferenced_parts").is_none());

    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (names, parts) = read_all_zip_parts(&out);
    assert_eq!(
        names
            .iter()
            .filter(|n| n.starts_with("docProps/core"))
            .count(),
        1
    );
    let core_out = String::from_utf8(parts["docProps/core.xml"].clone()).unwrap();
    assert!(core_out.contains("Quarterly plan"));
    assert!(core_out.contains("2025-06-01T09:00:00Z"));
    assert!(!core_out.contains("Pat Doe"));
    assert!(core_out.contains("<cp:revision>1</cp:revision>"));
    let root_out = String::from_utf8(parts["_rels/.rels"].clone()).unwrap();
    assert_eq!(root_out.matches("core-properties").count(), 1);

    // A part that is in use under some other relationship and happens to be named
    // docProps/core.xml is never overwritten: the new core part gets a free name.
    let root_rels = rels_xml(&format!(
        r#"{}<Relationship Id="rId2" Type="http://example.invalid/relationships/vendor-data" Target="docProps/core.xml"/>"#,
        rel("rId1", "officeDocument", "word/document.xml"),
    ));
    let vendor = br#"<?xml version="1.0" encoding="UTF-8"?><vendor xmlns="http://example.invalid/vendor">kept as is</vendor>"#;
    let raw = synthetic_docx(
        body,
        "",
        "",
        &[
            ("_rels/.rels", root_rels.as_bytes()),
            ("docProps/core.xml", vendor),
        ],
    );
    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (_, parts) = read_all_zip_parts(&out);
    assert_eq!(parts["docProps/core.xml"], vendor.to_vec());
    assert!(
        String::from_utf8(parts["docProps/core1.xml"].clone())
            .unwrap()
            .contains("<cp:revision>1</cp:revision>")
    );
    let root_out = String::from_utf8(parts["_rels/.rels"].clone()).unwrap();
    assert!(root_out.contains("Target=\"docProps/core1.xml\""));
    assert!(root_out.contains("vendor-data"));
}

#[test]
fn a_dangling_core_properties_relationship_is_replaced_not_duplicated() {
    let body = "<w:p><w:r><w:t>Body</w:t></w:r></w:p>";
    let root_rels = rels_xml(&format!(
        r#"{}<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/missing.xml"/>"#,
        rel("rId1", "officeDocument", "word/document.xml"),
    ));
    let raw = synthetic_docx(body, "", "", &[("_rels/.rels", root_rels.as_bytes())]);
    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (_, parts) = read_all_zip_parts(&out);
    let root_out = String::from_utf8(parts["_rels/.rels"].clone()).unwrap();
    assert_eq!(root_out.matches("core-properties").count(), 1);
    assert!(root_out.contains("Target=\"docProps/core.xml\""));
    assert!(!root_out.contains("missing.xml"));
}

/// `bytes` rebuilt with the entry `from` stored as `to`.
fn with_renamed_entry(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    let (order, parts) = read_all_zip_parts(bytes);
    assert!(order.iter().any(|n| n == from), "{from} not in fixture");
    let entries: Vec<(&str, &[u8])> = order
        .iter()
        .map(|n| (if n == from { to } else { n.as_str() }, parts[n].as_slice()))
        .collect();
    build_zip(&entries, DateTime::default())
}

#[test]
fn relationship_files_named_in_another_case_are_cleaned_and_verified() {
    // OPC part names are case-insensitive; ZIP reads are exact.
    for (fixture, rels, renamed, part, gone) in [
        (
            "word_sample.docx",
            "word/_rels/document.xml.rels",
            "word/_rels/Document.xml.rels",
            "word/document.xml",
            "commentRangeStart",
        ),
        (
            "excel_sample.xlsx",
            "xl/worksheets/_rels/sheet1.xml.rels",
            "xl/worksheets/_rels/Sheet1.xml.rels",
            "xl/worksheets/sheet1.xml",
            "legacyDrawing",
        ),
        (
            "ppt_sample.pptx",
            "ppt/slides/_rels/slide1.xml.rels",
            "ppt/slides/_rels/Slide1.xml.rels",
            "ppt/slides/slide1.xml",
            "commentRel",
        ),
    ] {
        let raw = with_renamed_entry(&read_fixture(fixture), rels, renamed);
        let req = OoxmlEditRequest::corporate_clean(true);
        let out = rewrite_and_verify(&raw, &req);
        let (_, parts) = read_all_zip_parts(&out);
        let text = String::from_utf8(parts[part].clone()).unwrap();
        assert!(!text.contains(gone), "{fixture}: {gone} left in {part}");
        assert!(parts.contains_key(renamed), "{fixture}");
    }
}

#[test]
fn both_spellings_of_a_part_name_resolve_like_discovery() {
    // The relationship names "styles one.xml" (a literal space); a leftover entry spelled
    // "styles%20one.xml" is unused. The override "/word/styles%20one.xml" decodes to the used
    // part, so it stays when the leftover is removed.
    let styles = format!(r#"<w:styles xmlns:w="{W_NS}"/>"#);
    let raw = synthetic_docx(
        "<w:p><w:r><w:t>Body</w:t></w:r></w:p>",
        &[
            rel("rId1", "styles", "styles one.xml"),
            rel("rId2", "image", "media/a%20b.png"),
        ]
        .concat(),
        r#"<Override PartName="/word/styles%20one.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>"#,
        &[
            ("word/styles one.xml", styles.as_bytes()),
            ("word/styles%20one.xml", b"leftover"),
            ("word/media/a b.png", b"used picture"),
            ("word/media/a%20b.png", b"leftover picture"),
        ],
    );
    let before = inspect_bytes(&raw);
    let unused = find_finding(&before, "ooxml_unreferenced_parts").expect("leftovers reported");
    assert!(unused.location.contains("word/styles%20one.xml"));
    assert!(unused.location.contains("word/media/a%20b.png"));

    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (names, parts) = read_all_zip_parts(&out);
    assert!(names.contains(&"word/styles one.xml".to_owned()));
    assert!(names.contains(&"word/media/a b.png".to_owned()));
    assert!(!names.contains(&"word/styles%20one.xml".to_owned()));
    assert!(!names.contains(&"word/media/a%20b.png".to_owned()));
    let ct_out = String::from_utf8(parts["[Content_Types].xml"].clone()).unwrap();
    assert!(ct_out.contains("/word/styles%20one.xml"));
    let rels_out = String::from_utf8(parts["word/_rels/document.xml.rels"].clone()).unwrap();
    assert!(rels_out.contains("media/a%20b.png"));
    assert!(rels_out.contains("styles one.xml"));
}

#[test]
fn excel_note_drawing_pictures_go_with_the_drawing_and_chart_workbooks_are_found_at_depth() {
    let ct = br#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="vml" ContentType="application/vnd.openxmlformats-officedocument.vmlDrawing"/><Default Extension="png" ContentType="image/png"/><Default Extension="xlsx" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/comments1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.comments+xml"/><Override PartName="/xl/drawings/drawing1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawing+xml"/><Override PartName="/xl/charts/chart1.xml" ContentType="application/vnd.openxmlformats-officedocument.drawingml.chart+xml"/></Types>"#;
    let root = rels_xml(&rel("rId1", "officeDocument", "xl/workbook.xml"));
    let workbook_rels = rels_xml(&rel("rId1", "worksheet", "worksheets/sheet1.xml"));
    let sheet_rels = rels_xml(
        &[
            rel("rId1", "vmlDrawing", "../drawings/vmlDrawing1.vml"),
            rel("rId2", "comments", "../comments1.xml"),
            rel("rId3", "drawing", "../drawings/drawing1.xml"),
        ]
        .concat(),
    );
    let vml_rels = rels_xml(&rel("rId1", "image", "../media/image1.png"));
    let drawing_rels = rels_xml(&rel("rId1", "chart", "../charts/chart1.xml"));
    let chart_rels = rels_xml(&format!(
        r#"{}<Relationship Id="rId2" Type="{REL_TYPE_PREFIX}oleObject" Target="file:///C:/Synthetic/Northwind/source.xlsx" TargetMode="External"/>"#,
        rel(
            "rId1",
            "package",
            "../embeddings/Microsoft_Excel_Worksheet.xlsx"
        ),
    ));
    let raw = build_zip(
        &[
            ("[Content_Types].xml", ct),
            ("_rels/.rels", root.as_bytes()),
            (
                "xl/workbook.xml",
                br#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S1" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
            (
                "xl/worksheets/sheet1.xml",
                br#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheetData/><drawing r:id="rId3"/><legacyDrawing r:id="rId1"/></worksheet>"#,
            ),
            ("xl/worksheets/_rels/sheet1.xml.rels", sheet_rels.as_bytes()),
            (
                "xl/comments1.xml",
                br#"<?xml version="1.0"?><comments xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><authors><author>Alex Mercer</author></authors><commentList/></comments>"#,
            ),
            (
                "xl/drawings/vmlDrawing1.vml",
                br##"<xml xmlns:v="urn:schemas-microsoft-com:vml" xmlns:x="urn:schemas-microsoft-com:office:excel"><v:shape id="_x0000_s1025" type="#_x0000_t202"><x:ClientData ObjectType="Note"><x:Row>1</x:Row></x:ClientData></v:shape></xml>"##,
            ),
            ("xl/drawings/_rels/vmlDrawing1.vml.rels", vml_rels.as_bytes()),
            ("xl/media/image1.png", b"synthetic picture"),
            (
                "xl/drawings/drawing1.xml",
                br#"<?xml version="1.0"?><xdr:wsDr xmlns:xdr="http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing"/>"#,
            ),
            ("xl/drawings/_rels/drawing1.xml.rels", drawing_rels.as_bytes()),
            (
                "xl/charts/chart1.xml",
                br#"<?xml version="1.0"?><c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"/>"#,
            ),
            ("xl/charts/_rels/chart1.xml.rels", chart_rels.as_bytes()),
            ("xl/embeddings/Microsoft_Excel_Worksheet.xlsx", b"synthetic workbook"),
        ],
        DateTime::default(),
    );

    let before = inspect_bytes(&raw);
    assert!(
        find_finding(&before, "ooxml_embedded_objects")
            .unwrap()
            .location
            .contains("xl/embeddings/Microsoft_Excel_Worksheet.xlsx")
    );
    assert!(
        find_finding(&before, "ooxml_external_relationships")
            .unwrap()
            .location
            .contains("xl/charts/_rels/chart1.xml.rels")
    );
    assert!(find_finding(&before, "ooxml_unreferenced_parts").is_none());
    assert!(before.unknown_relationship_types.is_empty());

    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (names, parts) = read_all_zip_parts(&out);
    for gone in [
        "xl/comments1.xml",
        "xl/drawings/vmlDrawing1.vml",
        "xl/drawings/_rels/vmlDrawing1.vml.rels",
        "xl/media/image1.png",
    ] {
        assert!(!names.contains(&gone.to_owned()), "{gone} still present");
    }
    for kept in [
        "xl/drawings/drawing1.xml",
        "xl/charts/chart1.xml",
        "xl/embeddings/Microsoft_Excel_Worksheet.xlsx",
    ] {
        assert!(names.contains(&kept.to_owned()), "{kept} was removed");
    }
    let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet1.xml"]).into_owned();
    assert!(!sheet.contains("legacyDrawing"));
    assert!(sheet.contains(r#"<drawing r:id="rId3"/>"#));
}

#[test]
fn verify_gate_rejects_outputs_that_undo_the_requested_cleanup() {
    let orig = read_fixture("word_sample.docx");
    let (out, inv) = rewrite_ooxml_stream(
        Cursor::new(&orig),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap();
    let out = out.into_inner();
    let (order, parts) = read_all_zip_parts(&out);
    let dir = temp_dir("tamper");
    let repack_and_verify = |label: &str, replace: &[(&str, Vec<u8>)]| {
        let entries: Vec<(&str, &[u8])> = order
            .iter()
            .map(|name| {
                let data = replace
                    .iter()
                    .find(|(n, _)| n == name)
                    .map_or(parts[name].as_slice(), |(_, d)| d.as_slice());
                (name.as_str(), data)
            })
            .collect();
        let path = dir.join(format!("{label}.docx"));
        fs::write(&path, build_zip(&entries, DateTime::default())).unwrap();
        verify_ooxml_staged(&path, &inv)
    };

    // Control: the same parts repacked as Office stores them pass.
    repack_and_verify("control", &[]).unwrap();

    let document = String::from_utf8(parts["word/document.xml"].clone()).unwrap();
    let with_rsid = document.replacen("<w:body>", r#"<w:body><w:p w:rsidR="00ABCDEF"/>"#, 1);
    assert_ne!(with_rsid, document);
    assert!(matches!(
        repack_and_verify("rsid", &[("word/document.xml", with_rsid.into_bytes())]),
        Err(AppError::VerificationFailed)
    ));

    let undeclared_prefix = document.replacen("<w:body>", "<w:body><zz:tag/>", 1);
    assert!(matches!(
        repack_and_verify(
            "prefix",
            &[("word/document.xml", undeclared_prefix.into_bytes())]
        ),
        Err(AppError::VerificationFailed)
    ));

    let original_core = read_all_zip_parts(&orig).1["docProps/core.xml"].clone();
    assert!(matches!(
        repack_and_verify("core", &[("docProps/core.xml", original_core)]),
        Err(AppError::VerificationFailed)
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn excel_revision_identifiers_go_only_when_asked_and_the_verify_gate_checks_them() {
    let orig = read_fixture("excel_sample.xlsx");
    let fixed_now = UNIX_EPOCH + Duration::from_secs(1_764_620_077);
    let dir = temp_dir("excel-ids");

    // Fresh Document leaves Excel's identifiers without its identifier option and removes them
    // from every part with it, as it does Word's.
    for remove_ids in [false, true] {
        let label = if remove_ids { "removed" } else { "kept" };
        let request =
            OoxmlEditRequest::fresh_document(OoxmlKind::Xlsx, fixed_now, false, remove_ids)
                .unwrap();
        let (out, inv) =
            rewrite_ooxml_stream(Cursor::new(&orig), Cursor::new(Vec::new()), &request).unwrap();
        let out = out.into_inner();
        let path = dir.join(format!("{label}.xlsx"));
        fs::write(&path, &out).unwrap();
        verify_ooxml_staged(&path, &inv).unwrap();
        let (_, parts) = read_all_zip_parts(&out);
        let workbook = String::from_utf8_lossy(&parts["xl/workbook.xml"]).into_owned();
        let sheet = String::from_utf8_lossy(&parts["xl/worksheets/sheet2.xml"]).into_owned();
        assert_eq!(workbook.contains("documentId="), !remove_ids, "{label}");
        assert_eq!(workbook.contains("xr2:uid="), !remove_ids, "{label}");
        assert_eq!(sheet.contains("xr:uid="), !remove_ids, "{label}");
        // Fresh Document keeps comments, and with them the notes' identifiers unless asked.
        let notes = String::from_utf8_lossy(&parts["xl/comments1.xml"]).into_owned();
        assert_eq!(notes.contains("xr:uid="), !remove_ids, "{label}");
        let report = inspect_ooxml_path(&path).unwrap();
        assert_eq!(
            find_finding(&report, "ooxml_excel_revision_ids").is_some(),
            !remove_ids,
            "{label}"
        );
    }

    // Corporate Clean's output, repacked as it is, passes; with an identifier put back into the
    // workbook or a sheet, the verify gate refuses it.
    let (out, inv) = rewrite_ooxml_stream(
        Cursor::new(&orig),
        Cursor::new(Vec::new()),
        &OoxmlEditRequest::corporate_clean(false),
    )
    .unwrap();
    let out = out.into_inner();
    let (order, parts) = read_all_zip_parts(&out);
    let repack_and_verify = |label: &str, replace: Option<(&str, String)>| {
        let entries: Vec<(&str, &[u8])> = order
            .iter()
            .map(|name| {
                let data = match &replace {
                    Some((n, d)) if n == name => d.as_bytes(),
                    _ => parts[name].as_slice(),
                };
                (name.as_str(), data)
            })
            .collect();
        let path = dir.join(format!("{label}.xlsx"));
        fs::write(&path, build_zip(&entries, DateTime::default())).unwrap();
        verify_ooxml_staged(&path, &inv)
    };
    repack_and_verify("control", None).unwrap();

    let workbook = String::from_utf8(parts["xl/workbook.xml"].clone()).unwrap();
    let with_pointer = workbook.replacen(
        "<bookViews>",
        r#"<xr:revisionPtr documentId="8_{77777777-7777-7777-7777-777777777777}"/><bookViews>"#,
        1,
    );
    assert_ne!(with_pointer, workbook);
    assert!(matches!(
        repack_and_verify("pointer", Some(("xl/workbook.xml", with_pointer))),
        Err(AppError::VerificationFailed)
    ));

    let sheet = String::from_utf8(parts["xl/worksheets/sheet2.xml"].clone()).unwrap();
    let with_uid = sheet.replacen(
        "<worksheet ",
        r#"<worksheet xr:uid="{88888888-8888-8888-8888-888888888888}" "#,
        1,
    );
    assert_ne!(with_uid, sheet);
    assert!(matches!(
        repack_and_verify("sheet", Some(("xl/worksheets/sheet2.xml", with_uid))),
        Err(AppError::VerificationFailed)
    ));

    // Sheet 1's notes went, with relationships of the sheet. A reference left to one of them is
    // refused, and so is a <legacyDrawing> pointing at no relationship the sheet still has.
    let ids_in = |rels: &[u8]| -> Vec<String> {
        String::from_utf8_lossy(rels)
            .split(" Id=\"")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap().to_owned())
            .collect()
    };
    let before_ids = ids_in(&read_all_zip_parts(&orig).1["xl/worksheets/_rels/sheet1.xml.rels"]);
    let after_ids = parts
        .get("xl/worksheets/_rels/sheet1.xml.rels")
        .map(|rels| ids_in(rels))
        .unwrap_or_default();
    let removed = before_ids
        .iter()
        .find(|id| !after_ids.contains(id))
        .expect("a relationship of sheet 1 was removed");
    let sheet1 = String::from_utf8(parts["xl/worksheets/sheet1.xml"].clone()).unwrap();
    assert!(!sheet1.contains("legacyDrawing"));
    let with_ref = sheet1.replacen(
        "</worksheet>",
        &format!(r#"<drawing r:id="{removed}"/></worksheet>"#),
        1,
    );
    assert!(matches!(
        repack_and_verify("removed-ref", Some(("xl/worksheets/sheet1.xml", with_ref))),
        Err(AppError::VerificationFailed)
    ));
    let unknown_id = "rIdNowhere";
    assert!(!before_ids.iter().any(|id| id == unknown_id));
    let with_drawing = sheet1.replacen(
        "</worksheet>",
        &format!(r#"<legacyDrawing r:id="{unknown_id}"/></worksheet>"#),
        1,
    );
    assert!(matches!(
        repack_and_verify("dangling", Some(("xl/worksheets/sheet1.xml", with_drawing))),
        Err(AppError::VerificationFailed)
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_excel_part_that_cannot_be_read_is_reported_and_stops_only_the_identifier_clean_up() {
    // The sample workbook with one sheet declaring an encoding MetaForge does not read.
    let orig = read_fixture("excel_sample.xlsx");
    let (order, parts) = read_all_zip_parts(&orig);
    let sheet_name = "xl/worksheets/sheet2.xml";
    let sheet = String::from_utf8(parts[sheet_name].clone()).unwrap();
    let latin1 = sheet.replacen(r#"encoding="UTF-8""#, r#"encoding="ISO-8859-1""#, 1);
    assert_ne!(latin1, sheet);
    let entries: Vec<(&str, &[u8])> = order
        .iter()
        .map(|name| {
            let data = if name == sheet_name {
                latin1.as_bytes()
            } else {
                parts[name].as_slice()
            };
            (name.as_str(), data)
        })
        .collect();
    let bytes = build_zip(&entries, DateTime::default());

    // Inspection goes on, says which part it could not check, and still checks the others.
    let report = inspect_bytes(&bytes);
    let unread = find_finding(&report, "ooxml_excel_parts_unread").expect("unread part reported");
    assert_eq!(unread.location, sheet_name);
    assert_eq!(unread.action, FindingAction::DetectedOnly);
    let ids = find_finding(&report, "ooxml_excel_revision_ids").expect("identifiers elsewhere");
    assert!(ids.location.contains("xl/workbook.xml"));
    assert!(!ids.location.contains(sheet_name));

    // Removing the identifiers stops rather than leave that part unchecked...
    for request in [
        OoxmlEditRequest::corporate_clean(false),
        OoxmlEditRequest::fresh_document(OoxmlKind::Xlsx, SystemTime::now(), false, true).unwrap(),
    ] {
        assert!(matches!(
            rewrite_ooxml_stream(Cursor::new(&bytes), Cursor::new(Vec::new()), &request),
            Err(AppError::MalformedPackage)
        ));
    }
    // ...while a change that leaves the workbook's own parts alone goes ahead.
    let title_only = OoxmlEditRequest {
        title: FieldEdit::Set {
            value: "Budget".to_owned(),
        },
        ..OoxmlEditRequest::default()
    };
    let out = rewrite_and_verify(&bytes, &title_only);
    let (_, out_parts) = read_all_zip_parts(&out);
    assert_eq!(out_parts[sheet_name], latin1.as_bytes());
}

#[test]
fn streamed_zip_with_data_descriptors_is_inspected_cleaned_and_verified() {
    let orig = read_fixture("word_sample.docx");
    let (order, parts) = read_all_zip_parts(&orig);
    // With 1980 times the untouched entries are copied as they are; with a 2025 time they are
    // copied with a new time (no decompression), data descriptors included.
    for time in [
        DateTime::default(),
        DateTime::from_date_and_time(2025, 3, 14, 15, 9, 26).unwrap(),
    ] {
        let mut writer = ZipWriter::new_stream(Vec::new());
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .last_modified_time(time);
        for name in &order {
            writer.start_file(name.as_str(), opts).unwrap();
            writer.write_all(&parts[name]).unwrap();
        }
        let streamed = writer.finish().unwrap().into_inner();
        assert_ne!(streamed[6] & 0x08, 0, "entries must use data descriptors");

        let rep = inspect_bytes(&streamed);
        assert_eq!(rep.kind, OoxmlKind::Docx);
        assert!(rep.core.as_ref().unwrap().creator.is_some());

        let out = rewrite_and_verify(&streamed, &OoxmlEditRequest::corporate_clean(false));
        let out_valid = validate_zip_container(&mut Cursor::new(&out)).unwrap();
        assert!(out_valid.entries.iter().all(|e| e.is_office_clean()));
        let cleaned = inspect_bytes(&out);
        assert_eq!(cleaned.core.as_ref().unwrap().creator, None);
        assert_no_removable_findings(&cleaned);
    }
}

/// The sample workbook's parts with some replaced or added, rebuilt with entry times `stamp`.
fn rebuilt_sample_workbook(changes: &[(&str, &[u8])], stamp: DateTime) -> Vec<u8> {
    let (mut order, mut parts) = read_all_zip_parts(&read_fixture("excel_sample.xlsx"));
    for (name, data) in changes {
        if parts.insert((*name).to_owned(), data.to_vec()).is_none() {
            order.push((*name).to_owned());
        }
    }
    let entries: Vec<(&str, &[u8])> = order
        .iter()
        .map(|name| (name.as_str(), parts[name].as_slice()))
        .collect();
    build_zip(&entries, stamp)
}

#[test]
fn signed_and_macro_enabled_workbooks_are_reported_without_promising_a_clean_up() {
    // As it is, the sample workbook has findings a clean-up removes.
    let supported = inspect_bytes(&read_fixture("excel_sample.xlsx"));
    assert!(
        supported
            .findings
            .iter()
            .any(|f| f.action == FindingAction::Removable)
    );
    assert!(!supported.coverage.removed.is_empty());

    // Signed, or saved as a macro-enabled workbook, it is only inspected. Entry times other than
    // 1980 add the archive's findings.
    let (_, parts) = read_all_zip_parts(&read_fixture("excel_sample.xlsx"));
    // Both also carry a sensitivity label and SharePoint data, whose findings offer no clean-up
    // either.
    let content_types = String::from_utf8(parts["[Content_Types].xml"].clone())
        .unwrap()
        .replacen(
            "</Types>",
            r#"<Override PartName="/customXml/itemProps1.xml" ContentType="application/vnd.openxmlformats-officedocument.customXmlProperties+xml"/></Types>"#,
            1,
        );
    let macro_enabled_types = content_types.replacen(
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
        "application/vnd.ms-excel.sheet.macroEnabled.main+xml",
        1,
    );
    assert_ne!(macro_enabled_types, content_types);
    let workbook_rels = String::from_utf8(parts["xl/_rels/workbook.xml.rels"].clone())
        .unwrap()
        .replacen(
            "</Relationships>",
            &format!(
                "{}</Relationships>",
                rel("rIdData1", "customXml", "../customXml/item1.xml")
            ),
            1,
        );
    let extra: [(&str, &[u8]); 5] = [
        ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
        (
            "docProps/custom.xml",
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="MSIP_Label_00000000-0000-0000-0000-000000000000_Enabled"><vt:lpwstr>true</vt:lpwstr></property><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name="ClientCode"><vt:lpwstr>NW-2026-01</vt:lpwstr></property></Properties>"#,
        ),
        (
            "customXml/item1.xml",
            br#"<?xml version="1.0"?><p:properties xmlns:p="http://schemas.microsoft.com/office/2006/metadata/properties"><documentManagement/></p:properties>"#,
        ),
        (
            "customXml/_rels/item1.xml.rels",
            br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps" Target="itemProps1.xml"/></Relationships>"#,
        ),
        (
            "customXml/itemProps1.xml",
            br#"<?xml version="1.0"?><ds:datastoreItem xmlns:ds="http://schemas.openxmlformats.org/officeDocument/2006/customXml" ds:itemID="{00000000-0000-0000-0000-0000000000c1}"/>"#,
        ),
    ];
    let stamp = DateTime::from_date_and_time(2025, 3, 14, 15, 9, 26).unwrap();
    let mut signed_changes = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_xmlsignatures/origin.sigs", &b"<sig/>"[..]),
    ];
    signed_changes.extend(extra);
    let signed = rebuilt_sample_workbook(&signed_changes, stamp);
    let mut macro_changes = vec![("[Content_Types].xml", macro_enabled_types.as_bytes())];
    macro_changes.extend(extra);
    let macro_enabled = rebuilt_sample_workbook(&macro_changes, stamp);
    // An add-in (.xlam) is a macro-enabled workbook too, and is inspected as one.
    let add_in_types = content_types.replacen(
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
        "application/vnd.ms-excel.addin.macroEnabled.main+xml",
        1,
    );
    assert_ne!(add_in_types, content_types);
    let mut add_in_changes = vec![("[Content_Types].xml", add_in_types.as_bytes())];
    add_in_changes.extend(extra);
    let add_in = rebuilt_sample_workbook(&add_in_changes, stamp);

    for (bytes, kind) in [
        (signed, OoxmlKind::Xlsx),
        (macro_enabled, OoxmlKind::MacroEnabledSheet),
        (add_in, OoxmlKind::MacroEnabledSheet),
    ] {
        let report = inspect_bytes(&bytes);
        assert_eq!(report.kind, kind);
        assert!(matches!(report.support, OoxmlSupport::InspectOnly { .. }));
        // The inspect-only list, whatever the main part: nothing is removed, and what Excel's
        // own list reports only or leaves unexamined is there too, without a clean-up's terms.
        assert_eq!(
            report.coverage,
            coverage_matrix_for(kind, Some(OoxmlFamily::Excel), &report.support)
        );
        assert!(report.coverage.removed.is_empty());
        let coverage = &report.coverage;
        assert!(
            coverage
                .detected_only
                .iter()
                .any(|item| item.contains("digitally signed"))
        );
        assert!(
            coverage
                .detected_only
                .iter()
                .any(|item| item.starts_with("Hidden and veryHidden worksheets"))
        );
        assert!(
            coverage
                .not_examined
                .iter()
                .any(|item| item.starts_with("Visible cell values"))
        );
        for item in coverage.detected_only.iter().chain(&coverage.not_examined) {
            for promise in [
                "Corporate Clean",
                "clean-up",
                "blocks clean",
                "stay with it",
            ] {
                assert!(!item.contains(promise), "{item}");
            }
        }
        // Everything is still reported...
        for id in [
            "ooxml_excel_abs_path",
            "ooxml_excel_revision_ids",
            "ooxml_non_1980_zip_times",
            "ooxml_sharepoint_custom_xml",
            "ooxml_custom_properties",
        ] {
            assert!(find_finding(&report, id).is_some(), "{id} missing");
        }
        // ...as reported only, and no explanation offers a clean-up.
        assert_no_removable_findings(&report);
        for finding in &report.findings {
            for promise in [
                "Corporate Clean",
                "Normalis",
                "A clean-up",
                "will not clean",
                "kept because",
                "safe to remove",
            ] {
                assert!(
                    !finding.explanation.contains(promise),
                    "{}: {}",
                    finding.id,
                    finding.explanation
                );
            }
        }
    }
}

#[test]
fn a_shared_workbooks_change_history_is_reported_and_stops_a_clean_up() {
    const NS_MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const NS_R: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let (_, parts) = read_all_zip_parts(&read_fixture("excel_sample.xlsx"));
    let content_types = String::from_utf8(parts["[Content_Types].xml"].clone())
        .unwrap()
        .replacen(
            "</Types>",
            "<Override PartName=\"/xl/revisions/revisionHeaders.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.revisionHeaders+xml\"/>\
             <Override PartName=\"/xl/revisions/revisionLog1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.revisionLog+xml\"/>\
             <Override PartName=\"/xl/revisions/userNames.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.userNames+xml\"/></Types>",
            1,
        );
    let workbook_rels = String::from_utf8(parts["xl/_rels/workbook.xml.rels"].clone())
        .unwrap()
        .replacen(
            "</Relationships>",
            &format!(
                "{}{}</Relationships>",
                rel(
                    "rIdHistory1",
                    "revisionHeaders",
                    "revisions/revisionHeaders.xml"
                ),
                rel("rIdHistory2", "usernames", "revisions/userNames.xml")
            ),
            1,
        );
    let headers = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><headers xmlns="{NS_MAIN}" xmlns:r="{NS_R}" guid="{{00000000-0000-0000-0000-0000000000a2}}" lastGuid="{{00000000-0000-0000-0000-0000000000a2}}" shared="1" diskRevisions="1" revisionId="1" version="2"><header guid="{{00000000-0000-0000-0000-0000000000a2}}" dateTime="2026-01-02T03:04:05" maxSheetId="4" userName="Person A" r:id="rId1"><sheetIdMap count="1"><sheetId val="1"/></sheetIdMap></header></headers>"#
    );
    let headers_rels = rels_xml(&rel("rId1", "revisionLog", "revisionLog1.xml"));
    let log = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><revisions xmlns="{NS_MAIN}" xmlns:r="{NS_R}"><rcc rId="1" sId="1"><oc r="A1" t="n"><v>1</v></oc><nc r="A1" t="n"><v>2</v></nc></rcc></revisions>"#
    );
    let users = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><users xmlns="{NS_MAIN}" count="1"><userInfo guid="{{00000000-0000-0000-0000-0000000000a3}}" name="Person A" id="1" dateTime="2026-01-02T03:04:05"/></users>"#
    );
    let history: [(&str, &[u8]); 4] = [
        ("xl/revisions/revisionHeaders.xml", headers.as_bytes()),
        (
            "xl/revisions/_rels/revisionHeaders.xml.rels",
            headers_rels.as_bytes(),
        ),
        ("xl/revisions/revisionLog1.xml", log.as_bytes()),
        ("xl/revisions/userNames.xml", users.as_bytes()),
    ];
    let mut changes = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
    ];
    changes.extend(history);
    let bytes = rebuilt_sample_workbook(&changes, DateTime::default());

    let report = inspect_bytes(&bytes);
    let found =
        find_finding(&report, "ooxml_excel_change_history").expect("change history reported");
    assert_eq!(found.severity, PrivacySeverity::High);
    assert_eq!(found.action, FindingAction::DetectedOnly);
    assert_eq!(
        found.location,
        "xl/revisions/revisionHeaders.xml, xl/revisions/revisionLog1.xml, xl/revisions/userNames.xml"
    );
    // Reported by its own finding, not among the parts MetaForge does not know.
    assert!(
        report
            .unknown_relationship_types
            .iter()
            .all(|t| !t.ends_with("/revisionHeaders") && !t.ends_with("/usernames")),
        "{:?}",
        report.unknown_relationship_types
    );
    assert!(report.coverage.detected_only.iter().any(|item| {
        item.contains("xl/revisions/")
            && item.contains(
                "other than removing unused files and storing archive dates as Office does",
            )
    }));

    assert!(
        found.explanation.contains(
            "until it is gone Corporate Clean and Fresh Document stop, and so do the clean-ups of Edit properties other than removing unused files and storing archive dates as Office does."
        ),
        "{}",
        found.explanation
    );

    // While the history is there, only what the changes it allows remove is labelled as
    // removable: the presets and the other clean-ups would remove the rest.
    let allowed = [
        "ooxml_author_identity",
        "ooxml_company_or_manager",
        "ooxml_unreferenced_parts",
        "ooxml_zip_comments",
        "ooxml_non_1980_zip_times",
    ];
    for finding in &report.findings {
        assert_eq!(
            finding.action == FindingAction::Removable,
            allowed.contains(&finding.id),
            "{}",
            finding.id
        );
    }
    for id in ["ooxml_excel_abs_path", "ooxml_excel_revision_ids"] {
        let blocked = find_finding(&report, id).expect("found in the sample");
        assert_eq!(blocked.action, FindingAction::DetectedOnly, "{id}");
    }

    // Corporate Clean and Fresh Document, whatever their options, and the clean-ups of Edit
    // properties other than removing unused files and storing archive dates as Office does stop
    // before anything is written (decided by the project owner on 2026-12-08).
    let now = SystemTime::now();
    let mut refused = vec![
        OoxmlEditRequest::corporate_clean(false),
        OoxmlEditRequest::corporate_clean(true),
    ];
    for clear_authors in [false, true] {
        for remove_ids in [false, true] {
            refused.push(
                OoxmlEditRequest::fresh_document(OoxmlKind::Xlsx, now, clear_authors, remove_ids)
                    .unwrap(),
            );
        }
    }
    for removal in 0..6 {
        let mut request = OoxmlEditRequest::default();
        match removal {
            0 => request.remove_comments_and_authors = true,
            1 => request.remove_custom_properties = true,
            2 => request.remove_thumbnail = true,
            3 => request.remove_rsids_and_doc_ids = true,
            4 => request.remove_excel_abs_path = true,
            _ => request.remove_sharepoint_custom_xml = true,
        }
        refused.push(request);
    }
    for request in &refused {
        let err = rewrite_ooxml_stream(Cursor::new(&bytes), Cursor::new(Vec::new()), request)
            .unwrap_err();
        assert_eq!(err, AppError::ExcelChangeHistoryPresent, "{request:?}");
    }
    // The refusal says what still works.
    assert!(AppError::ExcelChangeHistoryPresent.to_string().contains(
        "the only clean-ups it does are removing unused files and storing the archive as Office does (changing a property still works)"
    ));

    // Changing a property, storing the archive as Office does or removing files nothing refers
    // to is not a clean-up the history contradicts: it goes ahead and keeps the history as it is.
    let allowed = [
        OoxmlEditRequest {
            title: FieldEdit::Set {
                value: "Q3".to_owned(),
            },
            creator: FieldEdit::Clear,
            ..OoxmlEditRequest::default()
        },
        OoxmlEditRequest {
            normalise_zip_timestamps_1980: true,
            remove_unreferenced_parts: true,
            ..OoxmlEditRequest::default()
        },
    ];
    for request in &allowed {
        let out = rewrite_and_verify(&bytes, request);
        let (_, out_parts) = read_all_zip_parts(&out);
        for (name, data) in history {
            assert_eq!(out_parts[name], data, "{name} changed");
        }
        assert!(find_finding(&inspect_bytes(&out), "ooxml_excel_change_history").is_some());
    }

    // With files nothing uses, SharePoint data, custom properties kept with a label, an archive
    // comment and archive dates other than Office's, the explanations name only what the history
    // does not stop; without the history, they name the presets too.
    let original_types = String::from_utf8(parts["[Content_Types].xml"].clone()).unwrap();
    let original_rels = String::from_utf8(parts["xl/_rels/workbook.xml.rels"].clone()).unwrap();
    let data_rel = rel("rIdData1", "customXml", "../customXml/item1.xml");
    let data_type = r#"<Override PartName="/customXml/itemProps1.xml" ContentType="application/vnd.openxmlformats-officedocument.customXmlProperties+xml"/>"#;
    let data_parts: [(&str, &[u8]); 5] = [
        (
            "docProps/custom.xml",
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="2" name="MSIP_Label_00000000-0000-0000-0000-000000000000_Enabled"><vt:lpwstr>true</vt:lpwstr></property><property fmtid="{D5CDD505-2E9C-101B-9397-08002B2CF9AE}" pid="3" name="ClientCode"><vt:lpwstr>NW-2026-01</vt:lpwstr></property></Properties>"#,
        ),
        (
            "customXml/item1.xml",
            br#"<?xml version="1.0"?><p:properties xmlns:p="http://schemas.microsoft.com/office/2006/metadata/properties"><documentManagement/></p:properties>"#,
        ),
        (
            "customXml/_rels/item1.xml.rels",
            br#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/customXmlProps" Target="itemProps1.xml"/></Relationships>"#,
        ),
        (
            "customXml/itemProps1.xml",
            br#"<?xml version="1.0"?><ds:datastoreItem xmlns:ds="http://schemas.openxmlformats.org/officeDocument/2006/customXml" ds:itemID="{00000000-0000-0000-0000-0000000000c1}"/>"#,
        ),
        ("xl/leftover.xml", b"<old/>"),
    ];
    let stamp = DateTime::from_date_and_time(2025, 3, 14, 15, 9, 26).unwrap();
    let with_data = |types: &str, rels: &str, extra: &[(&str, &[u8])]| {
        let types = types.replacen("</Types>", &format!("{data_type}</Types>"), 1);
        let rels = rels.replacen(
            "</Relationships>",
            &format!("{data_rel}</Relationships>"),
            1,
        );
        let mut all: Vec<(&str, &[u8])> = vec![
            ("[Content_Types].xml", types.as_bytes()),
            ("xl/_rels/workbook.xml.rels", rels.as_bytes()),
        ];
        all.extend_from_slice(&data_parts);
        all.extend_from_slice(extra);
        with_archive_comment(&rebuilt_sample_workbook(&all, stamp), b"packed by a tool")
    };
    let kept = with_data(&content_types, &workbook_rels, &history);
    let with_history = inspect_bytes(&kept);
    let without = inspect_bytes(&with_data(&original_types, &original_rels, &[]));
    for (id, usual, under_history) in [
        (
            "ooxml_unreferenced_parts",
            "Corporate Clean and Fresh Document remove them, and so does Edit properties with \"Files inside the document that nothing in it uses\".",
            "Edit properties removes them with \"Files inside the document that nothing in it uses\"; the workbook's change history stops Corporate Clean and Fresh Document.",
        ),
        (
            "ooxml_non_1980_zip_times",
            "Corporate Clean and Fresh Document date them as Office does, and so does Edit properties with \"Store archive dates as Office does\".",
            "Edit properties dates them as Office does with \"Store archive dates as Office does\"; the workbook's change history stops Corporate Clean and Fresh Document.",
        ),
        (
            "ooxml_zip_comments",
            "Corporate Clean and Fresh Document remove it, and so does Edit properties with \"Store archive dates as Office does\".",
            "Edit properties removes it with \"Store archive dates as Office does\"; the workbook's change history stops Corporate Clean and Fresh Document.",
        ),
    ] {
        let found = find_finding(&with_history, id).expect("reported with the history");
        assert_eq!(found.action, FindingAction::Removable, "{id}");
        assert!(
            found.explanation.ends_with(under_history),
            "{}",
            found.explanation
        );
        let found = find_finding(&without, id).expect("reported without the history");
        assert_eq!(found.action, FindingAction::Removable, "{id}");
        assert!(found.explanation.ends_with(usual), "{}", found.explanation);
    }
    let sharepoint = find_finding(&with_history, "ooxml_sharepoint_custom_xml").unwrap();
    assert_eq!(sharepoint.action, FindingAction::DetectedOnly);
    assert!(
        !sharepoint.explanation.contains("clean-up"),
        "{}",
        sharepoint.explanation
    );
    let sharepoint = find_finding(&without, "ooxml_sharepoint_custom_xml").unwrap();
    assert_eq!(sharepoint.action, FindingAction::Removable);
    assert!(sharepoint.explanation.contains("A clean-up can remove it"));
    let labelled = find_finding(&with_history, "ooxml_custom_properties").unwrap();
    assert!(
        !labelled.explanation.contains("kept because"),
        "{}",
        labelled.explanation
    );
    let labelled = find_finding(&without, "ooxml_custom_properties").unwrap();
    assert!(
        labelled
            .explanation
            .contains("They are kept because the same part holds a sensitivity label")
    );
    // What those explanations name does remove them, and keeps the history.
    let out = rewrite_and_verify(
        &kept,
        &OoxmlEditRequest {
            remove_unreferenced_parts: true,
            normalise_zip_timestamps_1980: true,
            ..OoxmlEditRequest::default()
        },
    );
    let (names, out_parts) = read_all_zip_parts(&out);
    assert!(!names.contains(&"xl/leftover.xml".to_owned()));
    for (name, data) in history {
        assert_eq!(out_parts[name], data, "{name} changed");
    }
    let after = inspect_bytes(&out);
    assert!(find_finding(&after, "ooxml_unreferenced_parts").is_none());
    assert!(find_finding(&after, "ooxml_non_1980_zip_times").is_none());
    assert!(find_finding(&after, "ooxml_zip_comments").is_none());
    assert!(find_finding(&after, "ooxml_excel_change_history").is_some());

    // Signed, the workbook is only inspected: the finding names no action.
    let mut signed_changes = changes.clone();
    signed_changes.push(("_xmlsignatures/origin.sigs", &b"<sig/>"[..]));
    let signed = inspect_bytes(&rebuilt_sample_workbook(
        &signed_changes,
        DateTime::default(),
    ));
    let kept = find_finding(&signed, "ooxml_excel_change_history").unwrap();
    assert!(
        !kept.explanation.contains("Corporate Clean"),
        "{}",
        kept.explanation
    );
    assert!(
        signed
            .coverage
            .detected_only
            .iter()
            .any(|item| item.contains("xl/revisions/") && !item.contains("Corporate Clean"))
    );
}

#[test]
fn a_sheet_is_inspected_cleaned_and_checked_whatever_content_type_it_claims() {
    // Sheet 2 claims a plain XML content type. It is still a sheet of the workbook, so inspection,
    // the clean-up and the check of its result all read it.
    let (_, parts) = read_all_zip_parts(&read_fixture("excel_sample.xlsx"));
    let sheet2 = String::from_utf8(parts["xl/worksheets/sheet2.xml"].clone()).unwrap();
    assert!(
        sheet2.contains("xr:uid"),
        "the fixture's sheet 2 has an identifier"
    );
    let content_types = String::from_utf8(parts["[Content_Types].xml"].clone()).unwrap();
    let plain = content_types.replacen(
        r#"PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml""#,
        r#"PartName="/xl/worksheets/sheet2.xml" ContentType="application/xml""#,
        1,
    );
    assert_ne!(plain, content_types);
    let bytes = rebuilt_sample_workbook(
        &[("[Content_Types].xml", plain.as_bytes())],
        DateTime::default(),
    );

    let report = inspect_bytes(&bytes);
    let ids = find_finding(&report, "ooxml_excel_revision_ids").unwrap();
    assert!(
        ids.location.contains("xl/worksheets/sheet2.xml"),
        "{}",
        ids.location
    );

    let out = rewrite_and_verify(&bytes, &OoxmlEditRequest::corporate_clean(false));
    let (_, out_parts) = read_all_zip_parts(&out);
    let cleaned = String::from_utf8(out_parts["xl/worksheets/sheet2.xml"].clone()).unwrap();
    assert!(!cleaned.contains("xr:uid"));
    assert!(find_finding(&inspect_bytes(&out), "ooxml_excel_revision_ids").is_none());
}

#[test]
fn the_label_part_is_the_one_its_relationship_reaches_or_office_s_own() {
    let label = br#"<?xml version="1.0" encoding="utf-8" standalone="yes"?><clbl:labelList xmlns:clbl="http://schemas.microsoft.com/office/2020/mipLabelMetadata"><clbl:label id="{00000000-0000-0000-0000-0000000000c1}" enabled="1" method="Standard" siteId="{00000000-0000-0000-0000-0000000000c2}" removed="0"/></clbl:labelList>"#;
    let root_rels = |label_target: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/><Relationship Id="rId4" Type="http://schemas.microsoft.com/office/2020/02/relationships/classificationlabels" Target="{label_target}"/></Relationships>"#
        )
    };
    let body = "<w:p><w:r><w:t>Body</w:t></w:r></w:p>";

    // A label part its relationship reaches at another path than Office's: reported where it is,
    // and kept.
    let rels = root_rels("docMetadata/Labels.xml");
    let raw = synthetic_docx(
        body,
        "",
        "",
        &[
            ("_rels/.rels", rels.as_bytes()),
            ("docMetadata/Labels.xml", label),
        ],
    );
    let report = inspect_bytes(&raw);
    assert_eq!(
        find_finding(&report, "ooxml_sensitivity_label_part")
            .expect("label part reported")
            .location,
        "docMetadata/Labels.xml"
    );
    assert!(find_finding(&report, "ooxml_unreferenced_parts").is_none());
    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    assert_eq!(read_all_zip_parts(&out).1["docMetadata/Labels.xml"], label);

    // The same, with a file at Office's label path that nothing refers to: the label part is still
    // the one the relationship reaches, so that file is one nothing uses, and it is removed.
    let raw = synthetic_docx(
        body,
        "",
        "",
        &[
            ("_rels/.rels", rels.as_bytes()),
            ("docMetadata/Labels.xml", label),
            ("docMetadata/LabelInfo.xml", label),
        ],
    );
    let report = inspect_bytes(&raw);
    assert_eq!(
        find_finding(&report, "ooxml_sensitivity_label_part")
            .expect("label part reported")
            .location,
        "docMetadata/Labels.xml"
    );
    let unused = find_finding(&report, "ooxml_unreferenced_parts").expect("unused parts reported");
    assert!(
        unused.location.contains("docMetadata/LabelInfo.xml"),
        "{}",
        unused.location
    );
    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    let (names, out_parts) = read_all_zip_parts(&out);
    assert!(!names.contains(&"docMetadata/LabelInfo.xml".to_owned()));
    assert_eq!(out_parts["docMetadata/Labels.xml"], label);

    // A label relationship whose part is missing, and a file named like a label part that nothing
    // refers to: the package has no label part, and the file is one nothing uses.
    let rels = root_rels("docMetadata/LabelInfo.xml");
    let raw = synthetic_docx(
        body,
        "",
        "",
        &[
            ("_rels/.rels", rels.as_bytes()),
            ("word/oldLabelInfo.xml", label),
        ],
    );
    let report = inspect_bytes(&raw);
    assert!(find_finding(&report, "ooxml_sensitivity_label_part").is_none());
    let unused = find_finding(&report, "ooxml_unreferenced_parts").expect("unused parts reported");
    assert!(
        unused.location.contains("word/oldLabelInfo.xml"),
        "{}",
        unused.location
    );
    let out = rewrite_and_verify(&raw, &OoxmlEditRequest::corporate_clean(false));
    assert!(
        !read_all_zip_parts(&out)
            .0
            .contains(&"word/oldLabelInfo.xml".to_owned())
    );
}
