//! Milestone M4 integration tests: the PDF engine with the real bundled qpdf 12.4.2.
//!
//! Every PDF here is synthetic and built by the test itself; all names and values are fictional. The tests
//! need qpdf installed by `scripts/fetch-qpdf.ps1`: they are skipped without it locally and fail without it
//! in CI.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use metaforge_lib::engines::pdf::{
    InfoValue, PdfReport, PdfStripRequest, Qpdf, inspect_pdf, inspect_pdf_reader, save_pdf_strip,
};
use metaforge_lib::error::AppError;
use metaforge_lib::registry::{FileId, FileRegistry, Registration};
use metaforge_lib::safety::replace::{ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps};
use metaforge_lib::safety::staging::StagingJournal;

const ORIGINAL_ID: &str = "00112233445566778899aabbccddeeff";

fn qpdf_program() -> Option<PathBuf> {
    let program = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("qpdf")
        .join("bin")
        .join("qpdf.exe");
    if program.is_file() {
        return Some(program);
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "qpdf must be installed in CI (scripts/fetch-qpdf.ps1)"
    );
    eprintln!("skipped: run scripts/fetch-qpdf.ps1 to install qpdf");
    None
}

/// A scratch folder per test: `docs/` for the documents, `private/` as qpdf's private folder.
struct Scratch {
    root: PathBuf,
    program: PathBuf,
    qpdf: Qpdf,
    registry: FileRegistry,
    journal: Arc<StagingJournal>,
}

impl Scratch {
    fn new(label: &str) -> Option<Self> {
        let program = qpdf_program()?;
        let root =
            std::env::temp_dir().join(format!("metaforge-m4-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::create_dir_all(root.join("private")).unwrap();
        let qpdf = Qpdf::new(program.clone(), root.join("private"));
        let journal = Arc::new(StagingJournal::open(root.join("journal")));
        Some(Self {
            root,
            program,
            qpdf,
            registry: FileRegistry::default(),
            journal,
        })
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join("docs").join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn add(&self, path: &Path) -> FileId {
        let Registration::Added(summary) = self.registry.register(path).unwrap() else {
            panic!("expected a new registration");
        };
        FileId::parse(&summary.id).unwrap()
    }

    fn inspect(&self, path: &Path) -> Result<PdfReport, AppError> {
        let mut file = fs::File::open(path).unwrap();
        let size = file.metadata().unwrap().len();
        inspect_pdf_reader(&self.qpdf, &mut file, size)
    }

    fn strip(
        &self,
        id: FileId,
        allow_breaking_signature: bool,
    ) -> Result<ReplaceOutcome, SaveError> {
        save_pdf_strip(
            &self.qpdf,
            &self.journal,
            &self.registry,
            id,
            &PdfStripRequest {
                allow_breaking_signature,
            },
            SaveMode::Copy {
                suffix: "_clean".to_owned(),
            },
            TargetOsTimestamps::default(),
            false,
        )
    }

    /// qpdf's own check of a file, run independently of the engine.
    fn qpdf_check_passes(&self, path: &Path) -> bool {
        Command::new(&self.program)
            .arg("--check")
            .arg(path)
            .output()
            .unwrap()
            .status
            .success()
    }

    /// Runs qpdf directly to prepare an input (object streams, encryption).
    fn qpdf(&self, args: &[&str]) {
        let status = Command::new(&self.program)
            .args(args)
            .current_dir(self.root.join("docs"))
            .status()
            .unwrap();
        assert!(status.success(), "qpdf {args:?} failed: {status}");
    }

    fn docs_entries(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.root.join("docs"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn assert_private_folder_empty(&self) {
        let left: Vec<_> = fs::read_dir(self.root.join("private"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(left.is_empty(), "private files left behind: {left:?}");
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// A stream object body with a correct `/Length`.
fn stream(dict: &str, data: &str) -> String {
    format!(
        "<< {dict} /Length {} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// A classic PDF: objects numbered from 1, a cross-reference table with exact offsets, and a trailer.
fn build_pdf(version: &str, objects: &[String], trailer: &str) -> Vec<u8> {
    let mut out = format!("%PDF-{version}\n").into_bytes();
    out.extend_from_slice(b"%\xe2\xe3\xcf\xd3\n");
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
    }
    let xref = out.len();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        table.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.extend_from_slice(table.as_bytes());
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} {trailer} >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// A one-page document that carries every kind of metadata Strip removes, plus content it keeps.
fn rich_objects() -> Vec<String> {
    vec![
        // 1: catalog with an XMP packet, application data, a PDF/A output intent and a form.
        "<< /Type /Catalog /Pages 2 0 R /Metadata 5 0 R \
           /PieceInfo << /FictionalApp << /LastModified (D:20200101120000Z) /Private (catalog data) >> >> \
           /OutputIntents [ << /Type /OutputIntent /S /GTS_PDFA1 /OutputConditionIdentifier (sRGB) >> ] \
           /AcroForm << /Fields [10 0 R] >> >>"
            .to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        // 3: page with a thumbnail, private data, a modification date, an image and two annotations.
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612.50 792] /Contents 4 0 R /Thumb 6 0 R \
           /LastModified (D:20200101120000Z) /PieceInfo << /FictionalApp << /Private (page data) >> >> \
           /Resources << /XObject << /Im1 7 0 R >> >> /Annots [10 0 R 11 0 R] >>"
            .to_owned(),
        stream("", "0.10 0 0 0.25 0 0 cm 1 0 0 RG 0 0 m 100.125 100 l S"),
        stream(
            "/Type /Metadata /Subtype /XML",
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><dc:creator>Jane Example</dc:creator></x:xmpmeta>",
        ),
        stream(
            "/Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8",
            "A",
        ),
        stream(
            "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray \
             /BitsPerComponent 8 /Metadata 8 0 R",
            "B",
        ),
        stream(
            "/Type /Metadata /Subtype /XML",
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><owner>Jane Example</owner></x:xmpmeta>",
        ),
        // 9: document information; the title is Cyrillic and the subject CJK, both as UTF-16BE.
        "<< /Author (Jane Example) /Title <FEFF0422043504410442> /Subject <FEFF6D4B8BD5> \
           /Producer (Fictional Writer 1.0) /CreationDate (D:20200101120000Z) >>"
            .to_owned(),
        "<< /FT /Tx /T (FullName) /V (Filled In Value) /Subtype /Widget /Rect [0 0 10 10] /P 3 0 R >>"
            .to_owned(),
        "<< /Type /Annot /Subtype /Text /Rect [20 20 30 30] /T (Note Author) /Contents (A note) >>"
            .to_owned(),
    ]
}

fn rich_pdf() -> Vec<u8> {
    build_pdf(
        "1.7",
        &rich_objects(),
        &format!("/Root 1 0 R /Info 9 0 R /ID [<{ORIGINAL_ID}><{ORIGINAL_ID}>]"),
    )
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// The two `/ID` strings of a file written by qpdf.
fn ids(bytes: &[u8]) -> (String, String) {
    let text = String::from_utf8_lossy(bytes);
    let start = text.find("/ID [<").expect("an /ID") + "/ID [<".len();
    let rest = &text[start..];
    let (first, rest) = rest.split_once("><").unwrap();
    let (second, _) = rest.split_once('>').unwrap();
    (first.to_owned(), second.to_owned())
}

fn info_text(report: &PdfReport, key: &str) -> Option<String> {
    report
        .info
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| match &entry.value {
            InfoValue::Text { text } => text.clone(),
            other => format!("{other:?}"),
        })
}

#[test]
fn inspect_reports_metadata_and_kept_content() {
    let Some(scratch) = Scratch::new("inspect") else {
        return;
    };
    let path = scratch.write("report.pdf", &rich_pdf());
    let id = scratch.add(&path);
    let report = inspect_pdf(&scratch.qpdf, &scratch.registry, id, false).unwrap();

    assert_eq!(report.pdf_version, "1.7");
    assert_eq!(report.page_count, 1);
    assert!(!report.encrypted && !report.needs_repair);
    assert_eq!(
        info_text(&report, "Author").as_deref(),
        Some("Jane Example")
    );
    assert_eq!(
        info_text(&report, "Title").as_deref(),
        Some("\u{0422}\u{0435}\u{0441}\u{0442}")
    );
    assert_eq!(
        info_text(&report, "Subject").as_deref(),
        Some("\u{6D4B}\u{8BD5}")
    );
    assert!(report.has_document_id);
    assert!(report.has_xmp);
    assert_eq!(report.object_metadata_count, 1);
    assert_eq!(report.piece_info_count, 2);
    assert_eq!(report.thumbnail_count, 1);
    assert_eq!(report.annotation_author_count, 1);
    assert_eq!(report.form_value_count, 1);
    assert!(report.has_pdfa_output_intent);
    assert!(!report.is_signed && !report.has_embedded_files && !report.has_javascript);
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_removes_metadata_and_keeps_content_exactly() {
    let Some(scratch) = Scratch::new("strip") else {
        return;
    };
    let original = rich_pdf();
    let path = scratch.write("report.pdf", &original);
    let id = scratch.add(&path);

    let outcome = scratch.strip(id, false).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        original,
        "the original must not change"
    );
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));

    // Every copy of the author's name in metadata is gone (the output has no compressed objects).
    assert!(!contains(&output, "Jane Example"));
    assert!(!contains(&output, "Fictional Writer"));
    assert!(!contains(&output, "/PieceInfo") && !contains(&output, "/Thumb"));
    // Content is byte for byte the same, numbers keep their text.
    assert!(contains(
        &output,
        "0.10 0 0 0.25 0 0 cm 1 0 0 RG 0 0 m 100.125 100 l S"
    ));
    assert!(contains(&output, "612.50"));
    assert!(contains(&output, "Filled In Value") && contains(&output, "Note Author"));

    // Both /ID strings are new and differ from each other.
    let (first, second) = ids(&output);
    assert_ne!(first, ORIGINAL_ID);
    assert_ne!(second, ORIGINAL_ID);
    assert_ne!(first, second);
    assert_eq!((first.len(), second.len()), (32, 32));

    let after = scratch.inspect(&outcome.output_path).unwrap();
    assert!(after.info.is_empty());
    assert!(!after.has_xmp);
    assert_eq!(
        (
            after.object_metadata_count,
            after.piece_info_count,
            after.thumbnail_count
        ),
        (0, 0, 0)
    );
    assert_eq!(after.page_count, 1);

    // What Strip leaves in place is said.
    let warnings = outcome.warnings.join("\n");
    assert!(warnings.contains("PDF/A"), "{warnings}");
    assert!(warnings.contains("comment(s)"), "{warnings}");
    assert!(warnings.contains("form field(s)"), "{warnings}");

    // A second Strip of the same file gives different identifiers.
    let again = scratch.strip(id, false).unwrap();
    let (first_again, second_again) = ids(&fs::read(&again.output_path).unwrap());
    assert_ne!(first_again, first);
    assert_ne!(second_again, second);
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_in_place_keeps_the_file_usable() {
    let Some(scratch) = Scratch::new("in-place") else {
        return;
    };
    let path = scratch.write("report.pdf", &rich_pdf());
    let id = scratch.add(&path);
    let outcome = save_pdf_strip(
        &scratch.qpdf,
        &scratch.journal,
        &scratch.registry,
        id,
        &PdfStripRequest::default(),
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
        },
        TargetOsTimestamps::default(),
        false,
    )
    .unwrap();
    assert_eq!(
        fs::canonicalize(&outcome.output_path).unwrap(),
        fs::canonicalize(&path).unwrap()
    );
    // The registry was refreshed, so the same id still opens the cleaned file.
    let report = inspect_pdf(&scratch.qpdf, &scratch.registry, id, false).unwrap();
    assert!(report.info.is_empty() && !report.has_xmp);
    assert_eq!(scratch.docs_entries(), ["report.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_merges_incremental_updates_into_one_revision() {
    let Some(scratch) = Scratch::new("incremental") else {
        return;
    };
    let mut objects = rich_objects();
    objects[8] = "<< /Author (Old Author Name) >>".to_owned();
    let mut bytes = build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R");
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let previous_xref: usize = text
        .rsplit_once("startxref\n")
        .and_then(|(_, rest)| rest.lines().next())
        .and_then(|line| line.parse().ok())
        .unwrap();
    // The update replaces /Info with object 12; object 9 stays in the file's older revision.
    let object_offset = bytes.len();
    bytes.extend_from_slice(b"12 0 obj\n<< /Author (New Author Name) >>\nendobj\n");
    let xref = bytes.len();
    bytes.extend_from_slice(
        format!(
            "xref\n12 1\n{object_offset:010} 00000 n \ntrailer\n<< /Size 13 /Root 1 0 R /Info 12 0 R /Prev {previous_xref} >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    let path = scratch.write("updated.pdf", &bytes);
    let report = scratch.inspect(&path).unwrap();
    assert_eq!(
        info_text(&report, "Author").as_deref(),
        Some("New Author Name")
    );

    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&output, "Old Author Name"));
    assert!(!contains(&output, "New Author Name"));
    assert!(!contains(&output, "/Prev"));
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
}

#[test]
fn strip_handles_object_and_cross_reference_streams() {
    let Some(scratch) = Scratch::new("objstm") else {
        return;
    };
    scratch.write("plain.pdf", &rich_pdf());
    scratch.qpdf(&["--object-streams=generate", "plain.pdf", "packed.pdf"]);
    let path = scratch.root.join("docs").join("packed.pdf");
    assert!(contains(&fs::read(&path).unwrap(), "/ObjStm"));

    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(contains(&output, "/XRef"));
    let (first, second) = ids(&output);
    assert!(first != ORIGINAL_ID && second != ORIGINAL_ID && first != second);
    let after = scratch.inspect(&outcome.output_path).unwrap();
    assert!(after.info.is_empty() && !after.has_xmp);
    assert_eq!(
        (
            after.object_metadata_count,
            after.piece_info_count,
            after.thumbnail_count
        ),
        (0, 0, 0)
    );
}

#[test]
fn strip_keeps_a_newer_adobe_extension_level() {
    let Some(scratch) = Scratch::new("adbe") else {
        return;
    };
    let mut objects = rich_objects();
    objects[0] = objects[0].replacen(
        "<< /Type /Catalog",
        "<< /Type /Catalog /Extensions << /ADBE << /BaseVersion /1.7 /ExtensionLevel 3 >> >>",
        1,
    );
    let path = scratch.write(
        "extended.pdf",
        &build_pdf("1.6", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(output.starts_with(b"%PDF-1.7"));
    assert!(contains(&output, "/BaseVersion /1.7"));
    assert!(contains(&output, "/ExtensionLevel 3"));
}

#[test]
fn encrypted_files_are_shown_but_not_changed() {
    let Some(scratch) = Scratch::new("encrypted") else {
        return;
    };
    scratch.write("plain.pdf", &rich_pdf());
    // Fictional test passwords for synthetic files.
    scratch.qpdf(&[
        "--encrypt",
        "--user-password=user-test",
        "--owner-password=owner-test",
        "--bits=256",
        "--",
        "plain.pdf",
        "locked.pdf",
    ]);
    scratch.qpdf(&[
        "--encrypt",
        "--owner-password=owner-test",
        "--bits=256",
        "--",
        "plain.pdf",
        "restricted.pdf",
    ]);
    let locked = scratch.root.join("docs").join("locked.pdf");
    let restricted = scratch.root.join("docs").join("restricted.pdf");

    assert_eq!(scratch.inspect(&locked), Err(AppError::PdfEncrypted));
    let report = scratch.inspect(&restricted).unwrap();
    assert!(report.encrypted);

    for path in [&locked, &restricted] {
        let before = fs::read(path).unwrap();
        let id = scratch.add(path);
        assert_eq!(
            scratch.strip(id, false).unwrap_err().error,
            AppError::PdfEncrypted
        );
        assert_eq!(fs::read(path).unwrap(), before);
    }
    assert_eq!(
        scratch.docs_entries(),
        ["locked.pdf", "plain.pdf", "restricted.pdf"]
    );
    scratch.assert_private_folder_empty();
}

#[test]
fn damaged_files_are_shown_but_not_changed() {
    let Some(scratch) = Scratch::new("damaged") else {
        return;
    };
    // Every cross-reference offset points far past the end, so qpdf rebuilds the table.
    let damaged = String::from_utf8_lossy(&rich_pdf()).replace("\n00000", "\n00009");
    let path = scratch.write("damaged.pdf", damaged.as_bytes());
    let report = scratch.inspect(&path).unwrap();
    assert!(report.needs_repair);

    let id = scratch.add(&path);
    assert_eq!(
        scratch.strip(id, false).unwrap_err().error,
        AppError::PdfDamaged
    );
    assert_eq!(scratch.docs_entries(), ["damaged.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn signed_files_need_confirmation() {
    let Some(scratch) = Scratch::new("signed") else {
        return;
    };
    let mut objects = rich_objects();
    objects[0] = objects[0].replace("/Fields [10 0 R]", "/Fields [10 0 R 12 0 R] /SigFlags 3");
    objects.push(
        "<< /FT /Sig /T (Signature1) /V 13 0 R /Subtype /Widget /Rect [0 0 0 0] /P 3 0 R >>"
            .to_owned(),
    );
    objects.push(format!(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange [0 0 0 0] /Contents <{}> >>",
        "00".repeat(64)
    ));
    let path = scratch.write(
        "signed.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    assert!(scratch.inspect(&path).unwrap().is_signed);

    let id = scratch.add(&path);
    assert_eq!(
        scratch.strip(id, false).unwrap_err().error,
        AppError::PdfSigned
    );
    let outcome = scratch.strip(id, true).unwrap();
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("digital signature"))
    );
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
}

#[test]
fn other_files_are_refused_before_qpdf_runs() {
    let Some(scratch) = Scratch::new("not-pdf") else {
        return;
    };
    let text = scratch.write("notes.pdf", b"just some text, not a PDF");
    assert!(matches!(
        scratch.inspect(&text),
        Err(AppError::UnsupportedFormat(_))
    ));
    let mut polyglot = b"PK\x03\x04".to_vec();
    polyglot.extend_from_slice(&rich_pdf());
    let polyglot = scratch.write("both.pdf", &polyglot);
    assert_eq!(scratch.inspect(&polyglot), Err(AppError::PolyglotFile));
    let id = scratch.add(&polyglot);
    assert_eq!(
        scratch.strip(id, false).unwrap_err().error,
        AppError::PolyglotFile
    );
    scratch.assert_private_folder_empty();
}

#[test]
fn a_missing_qpdf_is_reported_plainly() {
    let Some(scratch) = Scratch::new("missing") else {
        return;
    };
    let missing = Qpdf::new(
        scratch.root.join("no-such-qpdf.exe"),
        scratch.root.join("private"),
    );
    let path = scratch.write("report.pdf", &rich_pdf());
    let mut file = fs::File::open(&path).unwrap();
    let size = file.metadata().unwrap().len();
    assert_eq!(
        inspect_pdf_reader(&missing, &mut file, size),
        Err(AppError::PdfToolUnavailable)
    );
    scratch.assert_private_folder_empty();
}
