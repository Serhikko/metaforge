//! Milestone M4 integration tests: the PDF engine with the real bundled qpdf 12.4.2 and ExifTool 13.64.
//!
//! Every PDF here is synthetic and built by the test itself; all names and values are fictional. The tests
//! need qpdf and ExifTool installed by `scripts/fetch-qpdf.ps1` and `scripts/fetch-exiftool.ps1`: they are
//! skipped without them locally and fail without them in CI.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use metaforge_lib::engines::FieldEdit;
use metaforge_lib::engines::exiftool::launch_spec;
use metaforge_lib::engines::pdf::xmp::{self, Field, PdfaId};
use metaforge_lib::engines::pdf::{
    InfoValue, MAX_PDF_BYTES, PdfEditRequest, PdfReport, PdfStripRequest, Qpdf, SharedInfo,
    inspect_pdf, inspect_pdf_reader, prepare_pdf_strip, save_pdf_edit, save_pdf_strip,
};
use metaforge_lib::engines::timestamps::typed_time::TypedTime;
use metaforge_lib::error::AppError;
use metaforge_lib::prepared::commit_checked;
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

fn exiftool_program() -> Option<PathBuf> {
    let program = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("exiftool")
        .join("exiftool.exe");
    if program.is_file() {
        return Some(program);
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "ExifTool must be installed in CI (scripts/fetch-exiftool.ps1)"
    );
    eprintln!("skipped: run scripts/fetch-exiftool.ps1 to install ExifTool");
    None
}

/// A scratch folder per test: `docs/` for the documents, `private/` as qpdf's private folder, `sidecar/`
/// for ExifTool's own folders.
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
        let exiftool = exiftool_program()?;
        let root =
            std::env::temp_dir().join(format!("metaforge-m4-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::create_dir_all(root.join("private")).unwrap();
        let qpdf = Qpdf::new(program.clone(), root.join("private"))
            .with_exiftool(launch_spec(&exiftool, &root.join("sidecar")).unwrap());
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
        self.strip_with(
            id,
            &PdfStripRequest {
                allow_breaking_signature,
                ..PdfStripRequest::default()
            },
        )
    }

    fn strip_with(
        &self,
        id: FileId,
        request: &PdfStripRequest,
    ) -> Result<ReplaceOutcome, SaveError> {
        save_pdf_strip(
            &self.qpdf,
            &self.journal,
            &self.registry,
            id,
            request,
            SaveMode::Copy {
                suffix: "_clean".to_owned(),
            },
            TargetOsTimestamps::default(),
            false,
        )
    }

    fn edit(&self, id: FileId, request: &PdfEditRequest) -> Result<ReplaceOutcome, SaveError> {
        save_pdf_edit(
            &self.qpdf,
            &self.journal,
            &self.registry,
            id,
            request,
            SaveMode::Copy {
                suffix: "_edited".to_owned(),
            },
            TargetOsTimestamps::default(),
            false,
        )
    }

    /// qpdf's JSON of a file's objects (`"obj:N G R"` to the object), read independently of the engine.
    fn qpdf_objects(&self, path: &Path) -> serde_json::Map<String, serde_json::Value> {
        let output = Command::new(&self.program)
            .args(["--json=2", "--json-key=qpdf"])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        json["qpdf"][1].as_object().unwrap().clone()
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
        // 1: catalog with an XMP packet, application data (object 12), a PDF/A output intent and a form.
        "<< /Type /Catalog /Pages 2 0 R /Metadata 5 0 R /PieceInfo 12 0 R \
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
        // 12: the catalog's application data, with its own modification date.
        "<< /FictionalApp << /LastModified (D:20200101120000Z) /Private (catalog data) >> >>"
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

/// An XMP packet as PDF programs write it: document information, a PDF/A claim when `pdfa` is true, and
/// editing history that Edit does not keep. The keywords and the creating application are only here.
fn xmp_text(pdfa: bool) -> String {
    let claim = if pdfa {
        " xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\" pdfaid:part=\"1\" pdfaid:conformance=\"B\""
    } else {
        ""
    };
    let bom = char::from_u32(0xFEFF).unwrap();
    format!(
        "<?xpacket begin=\"{bom}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
         <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\" \
         xmlns:xmpMM=\"http://ns.adobe.com/xap/1.0/mm/\"{claim} \
         pdf:Keywords=\"alpha, beta\" xmp:CreatorTool=\"Fictional Editor 2.0\">\n\
         <dc:creator><rdf:Seq><rdf:li>Jane Example</rdf:li></rdf:Seq></dc:creator>\n\
         <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">Old title</rdf:li></rdf:Alt></dc:title>\n\
         <xmpMM:DocumentID>uuid:fictional-0001</xmpMM:DocumentID>\n\
         </rdf:Description></rdf:RDF></x:xmpmeta>\n\
         <?xpacket end=\"w\"?>"
    )
}

/// The rich document with a full XMP packet, an extra `/Info` entry, and no name in the picture's XMP.
fn edit_objects(pdfa: bool) -> Vec<String> {
    let mut objects = rich_objects();
    objects[4] = stream("/Type /Metadata /Subtype /XML", &xmp_text(pdfa));
    objects[7] = stream(
        "/Type /Metadata /Subtype /XML",
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><owner>Picture Owner</owner></x:xmpmeta>",
    );
    objects[8] = objects[8].replace("<< /Author", "<< /Department (Fictional Unit) /Author");
    objects
}

/// The document Edit gets, whose document information (object 9) is also the page's graphics state, as
/// in files some tools make: the page draws with its opacity.
fn shared_info_objects() -> Vec<String> {
    let mut objects = edit_objects(false);
    objects[2] = objects[2].replace(
        "/Resources << /XObject << /Im1 7 0 R >> >>",
        "/Resources << /XObject << /Im1 7 0 R >> /ExtGState << /GS1 9 0 R >> >>",
    );
    objects[8] = objects[8].replace("<< /Department", "<< /CA 0.5 /Department");
    assert!(objects[2].contains("/GS1 9 0 R") && objects[8].contains("/CA 0.5"));
    objects
}

fn edit_pdf(pdfa: bool) -> Vec<u8> {
    build_pdf(
        "1.7",
        &edit_objects(pdfa),
        &format!("/Root 1 0 R /Info 9 0 R /ID [<{ORIGINAL_ID}><{ORIGINAL_ID}>]"),
    )
}

fn set(value: &str) -> FieldEdit<String> {
    FieldEdit::Set {
        value: value.to_owned(),
    }
}

/// The XMP packets in a file written by qpdf (it stores the packet Edit gives it as it is).
fn packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    let begin = b"<?xpacket begin=".as_slice();
    let end = b"<?xpacket end=\"w\"?>".as_slice();
    let mut found = Vec::new();
    let mut rest = bytes;
    while let Some(start) = rest.windows(begin.len()).position(|w| w == begin) {
        let tail = &rest[start..];
        let stop = tail.windows(end.len()).position(|w| w == end).unwrap() + end.len();
        found.push(tail[..stop].to_vec());
        rest = &tail[stop..];
    }
    found
}

fn has_warning(outcome: &ReplaceOutcome, text: &str) -> bool {
    outcome
        .warnings
        .iter()
        .any(|warning| warning.contains(text))
}

fn info_text(report: &PdfReport, key: &str) -> Option<String> {
    report
        .info
        .iter()
        .find(|entry| entry.key == key)
        .map(|entry| match &entry.value {
            InfoValue::Text { text, .. } => text.clone(),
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
    assert_eq!((report.info_omitted, report.unused_object_count), (0, 0));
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
    assert!(!contains(&output, "catalog data") && !contains(&output, "page data"));
    assert!(!contains(&output, "/LastModified"));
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

/// Two-phase saves (PLAN M6): a prepared Strip waits in the private folder with the values it changes, and
/// the commit saves exactly the file that was checked.
#[test]
fn a_prepared_strip_lists_what_it_changes_and_saves_exactly_that() {
    let Some(scratch) = Scratch::new("prepared") else {
        return;
    };
    let original = rich_pdf();
    let path = scratch.write("report.pdf", &original);
    let id = scratch.add(&path);

    let change = prepare_pdf_strip(
        &scratch.qpdf,
        &scratch.registry,
        id,
        &PdfStripRequest::default(),
        false,
    )
    .unwrap();
    // Nothing is written beside the original before the commit.
    assert_eq!(scratch.docs_entries(), ["report.pdf"]);
    assert!(
        change
            .output
            .path()
            .starts_with(scratch.root.join("private"))
    );
    assert_eq!(fs::read(&path).unwrap(), original);

    let row = |section: &str, name: &str| {
        change
            .diff
            .rows
            .iter()
            .find(|row| row.section == section && row.name == name)
            .map(|row| (row.before.clone(), row.after.clone()))
    };
    let removed = |text: &str| Some((Some(text.to_owned()), None));
    assert_eq!(
        row("Document information", "Author"),
        removed("Jane Example")
    );
    assert_eq!(
        row("Document information", "Title"),
        removed("\u{0422}\u{0435}\u{0441}\u{0442}")
    );
    assert_eq!(
        row("Document information", "Producer"),
        removed("Fictional Writer 1.0")
    );
    assert_eq!(
        row("Other metadata", "Application data (PieceInfo)"),
        removed("2")
    );
    assert_eq!(row("Other metadata", "Page thumbnails"), removed("1"));
    // Both identifiers are new.
    for name in ["Identifier, first string", "Identifier, second string"] {
        let (before, after) = row("File", name).unwrap();
        assert_eq!(before.as_deref(), Some(ORIGINAL_ID), "{name}");
        let after = after.unwrap();
        assert_ne!(after, ORIGINAL_ID, "{name}");
        assert_eq!(after.len(), 32, "{name}");
    }
    // Strip keeps the comments' authors: not listed.
    assert_eq!(
        row("Other metadata", "Comments that carry an author's name"),
        None
    );
    assert!(change.diff.unchanged >= 1);

    let checked = fs::read(change.output.path()).unwrap();
    let outcome = commit_checked(
        &change,
        &scratch.journal,
        &scratch.registry,
        SaveMode::Copy {
            suffix: "_clean".to_owned(),
        },
        TargetOsTimestamps::default(),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(fs::read(&outcome.output_path).unwrap(), checked);
    assert!(has_warning(&outcome, "PDF/A"));
    assert_eq!(fs::read(&path).unwrap(), original);
    // The prepared file goes with the change.
    drop(change);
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
            remove_other_streams: false,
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
    // The update replaces /Info with object 13; object 9 stays in the file, unused.
    let object_offset = bytes.len();
    bytes.extend_from_slice(b"13 0 obj\n<< /Author (New Author Name) >>\nendobj\n");
    let xref = bytes.len();
    bytes.extend_from_slice(
        format!(
            "xref\n13 1\n{object_offset:010} 00000 n \ntrailer\n<< /Size 14 /Root 1 0 R /Info 13 0 R /Prev {previous_xref} >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    let path = scratch.write("updated.pdf", &bytes);
    let report = scratch.inspect(&path).unwrap();
    assert_eq!(
        info_text(&report, "Author").as_deref(),
        Some("New Author Name")
    );
    assert_eq!(report.unused_object_count, 1);

    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&output, "Old Author Name"));
    assert!(!contains(&output, "New Author Name"));
    assert!(!contains(&output, "/Prev"));
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
}

#[test]
fn edit_reads_the_latest_revision_and_merges_the_updates() {
    let Some(scratch) = Scratch::new("edit-incremental") else {
        return;
    };
    let mut bytes = edit_pdf(false);
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let previous_xref: usize = text
        .rsplit_once("startxref\n")
        .and_then(|(_, rest)| rest.lines().next())
        .and_then(|line| line.parse().ok())
        .unwrap();
    // The update gives the catalog a new XMP packet (object 5 again) and the trailer a new /Info (object
    // 13). The first revision's values stay in the file, unused: its /Info (object 9), with the author,
    // the Cyrillic title, the CJK subject and an extra entry, and its packet, with the creating tool.
    let bom = char::from_u32(0xFEFF).unwrap();
    let packet = format!(
        "<?xpacket begin=\"{bom}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
         <x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
         <rdf:Description rdf:about=\"\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\" xmp:CreatorTool=\"Revised Editor 3.0\">\n\
         <dc:creator><rdf:Seq><rdf:li>Revised Author</rdf:li></rdf:Seq></dc:creator>\n\
         </rdf:Description></rdf:RDF></x:xmpmeta>\n\
         <?xpacket end=\"w\"?>"
    );
    let packet_offset = bytes.len();
    bytes.extend_from_slice(
        format!(
            "5 0 obj\n{}\nendobj\n",
            stream("/Type /Metadata /Subtype /XML", &packet)
        )
        .as_bytes(),
    );
    let info_offset = bytes.len();
    bytes.extend_from_slice(
        b"13 0 obj\n<< /Author (Revised Author) /Title (Revised title) /Subject (Revised subject) >>\nendobj\n",
    );
    let xref = bytes.len();
    bytes.extend_from_slice(
        format!(
            "xref\n5 1\n{packet_offset:010} 00000 n \n13 1\n{info_offset:010} 00000 n \n\
             trailer\n<< /Size 14 /Root 1 0 R /Info 13 0 R /Prev {previous_xref} \
             /ID [<{ORIGINAL_ID}><{ORIGINAL_ID}>] >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    let path = scratch.write("updated.pdf", &bytes);
    // What the copy must not hold: the first revision's values, and the update's values of the fields
    // the request sets.
    let replaced = [
        "Jane Example",
        "Fictional Unit",
        "Fictional Writer",
        "Fictional Editor",
        "Old title",
        "Revised Author",
        "Revised title",
    ];
    for value in replaced {
        assert!(contains(&bytes, value), "{value} is not in the original");
    }
    let report = scratch.inspect(&path).unwrap();
    assert!(!report.needs_repair && report.has_xmp);
    assert_eq!(
        info_text(&report, "Author").as_deref(),
        Some("Revised Author")
    );
    assert_eq!(info_text(&report, "Department"), None);
    assert_eq!(report.unused_object_count, 1);

    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("New title"),
        author: set("New Author"),
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&output, "/Prev"));

    // The copy holds the latest revision as edited, and nothing of the first one.
    let after = scratch.inspect(&outcome.output_path).unwrap();
    let mut info: Vec<(String, Option<String>)> = after
        .info
        .iter()
        .map(|entry| (entry.key.clone(), info_text(&after, &entry.key)))
        .collect();
    info.sort();
    assert_eq!(
        info,
        [
            ("Author".to_owned(), Some("New Author".to_owned())),
            ("Subject".to_owned(), Some("Revised subject".to_owned())),
            ("Title".to_owned(), Some("New title".to_owned())),
        ]
    );
    for value in replaced {
        assert!(!contains(&output, value), "{value} is still in the copy");
    }
    // Edit's packet keeps what only the latest packet had for a field the request leaves alone.
    let written = packets(&output);
    assert_eq!(written.len(), 1);
    let written = String::from_utf8(written[0].clone()).unwrap();
    assert!(written.contains("New Author") && written.contains("New title"));
    assert!(written.contains("Revised subject") && written.contains("Revised Editor 3.0"));

    let (first, second) = ids(&output);
    assert_eq!(first, ORIGINAL_ID);
    assert_ne!(second, ORIGINAL_ID);
    assert!(has_warning(&outcome, "permanent file identifier"));
    scratch.assert_private_folder_empty();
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
        let request = PdfEditRequest {
            title: set("New title"),
            ..PdfEditRequest::default()
        };
        assert_eq!(
            scratch.edit(id, &request).unwrap_err().error,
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
    let request = PdfEditRequest {
        title: set("New title"),
        ..PdfEditRequest::default()
    };
    assert_eq!(
        scratch.edit(id, &request).unwrap_err().error,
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
    objects[0] = objects[0].replace("/Fields [10 0 R]", "/Fields [10 0 R 13 0 R] /SigFlags 3");
    objects.push(
        "<< /FT /Sig /T (Signature1) /V 14 0 R /Subtype /Widget /Rect [0 0 0 0] /P 3 0 R >>"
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

    let mut request = PdfEditRequest {
        title: set("New title"),
        ..PdfEditRequest::default()
    };
    assert_eq!(
        scratch.edit(id, &request).unwrap_err().error,
        AppError::PdfSigned
    );
    request.allow_breaking_signature = true;
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(has_warning(&outcome, "not valid in the edited copy"));
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let report = scratch.inspect(&outcome.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some("New title"));
    assert!(report.is_signed);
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
fn files_over_the_size_cap_are_refused_before_anything_is_copied() {
    let Some(scratch) = Scratch::new("too-large") else {
        return;
    };
    let path = scratch.write("report.pdf", &rich_pdf());
    let mut file = fs::File::open(&path).unwrap();
    // The size given (the one the registry recorded) is checked before anything is read.
    assert_eq!(
        inspect_pdf_reader(&scratch.qpdf, &mut file, MAX_PDF_BYTES + 1),
        Err(AppError::PdfTooLarge)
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

#[test]
fn strip_empties_metadata_objects_that_other_parts_still_point_to() {
    let Some(scratch) = Scratch::new("shared") else {
        return;
    };
    let mut objects = rich_objects();
    // The catalog also points to the /Info dictionary and to the XMP stream under other names.
    objects[0] = objects[0].replacen(
        "<< /Type /Catalog",
        "<< /Type /Catalog /CopyOfInfo 9 0 R /Packets [5 0 R]",
        1,
    );
    // A hostile entry: the picture's /Metadata points to the page's content stream instead of XMP.
    objects[6] = objects[6].replace("/Metadata 8 0 R", "/Metadata 4 0 R");
    let path = scratch.write(
        "shared.pdf",
        &build_pdf(
            "1.7",
            &objects,
            &format!("/Root 1 0 R /Info 9 0 R /ID [<{ORIGINAL_ID}><{ORIGINAL_ID}>]"),
        ),
    );
    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&output, "Jane Example"));
    assert!(!contains(&output, "Fictional Writer"));
    // The page content the hostile entry pointed to is still there, byte for byte.
    assert!(contains(
        &output,
        "0.10 0 0 0.25 0 0 cm 1 0 0 RG 0 0 m 100.125 100 l S"
    ));
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
}

/// A tagged one-page document with what the programs that made it keep outside `/Info`: a figure pdfTeX
/// included (object 5, with its file name and page and a copy of its document information, object 6,
/// which holds pdfTeX's version too), the document information Acrobat keeps on the structure elements of
/// merged documents (objects 12 and 13; element 9 has no `/Type`), and the program that made a layer
/// (object 11, the layer's `/Usage`). The document information (object 14) holds pdfTeX's version.
fn producer_objects() -> Vec<String> {
    vec![
        "<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 7 0 R /OCProperties << /OCGs [10 0 R] /D << /Order [10 0 R] >> >> >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /XObject << /Fm1 5 0 R >> /Properties << /L1 10 0 R >> >> >>".to_owned(),
        stream("", "/OC /L1 BDC q 1 0 0 1 10 10 cm /Fm1 Do Q EMC"),
        stream(
            "/Type /XObject /Subtype /Form /BBox [0 0 50 50] /PTEX.FileName (D:/projects/harbour/figures/lamps.pdf) /PTEX.PageNumber 1 /PTEX.InfoDict 6 0 R",
            "0 0 m 50 50 l S",
        ),
        "<< /Producer (Fabricated Plotter 2.1) /Author (Jane Example) /CreationDate (D:20240301120000Z) /PTEX.Fullbanner (This is pdfTeX, Version 3.141592653-2.6-1.40.24) >>".to_owned(),
        "<< /Type /StructTreeRoot /K 8 0 R >>".to_owned(),
        "<< /Type /StructElem /S /Document /P 7 0 R /K 9 0 R /Info 12 0 R >>".to_owned(),
        "<< /S /Part /P 8 0 R /K [] /Info 13 0 R >>".to_owned(),
        "<< /Type /OCG /Name (Harbour lamps) /Usage 11 0 R >>".to_owned(),
        "<< /CreatorInfo << /Creator (Inkwell Illustrator 9) /Subtype /Artwork >> >>".to_owned(),
        "<< /Title (Merged harbour survey) /Author (Jane Example) /ModDate (D:20240302090000Z) >>".to_owned(),
        "<< /Title (Lamp counts) /Producer (Fabricated Writer 5) /CreationDate (D:20231101080000Z) >>".to_owned(),
        "<< /Title (Harbour survey) /Producer (pdfTeX-1.40.25) /PTEX.Fullbanner (This is pdfTeX, Version 3.141592653-2.6-1.40.25) >>".to_owned(),
    ]
}

/// The trailer of [`producer_objects`], holding one of pdfTeX's entries too, which Strip removes there
/// as well.
const PRODUCER_TRAILER: &str =
    "/Root 1 0 R /Info 14 0 R /PTEX.Fullbanner (This is pdfTeX, Version 3.141592653-2.6-1.40.25)";

/// The entries of the producers' own that a copy still holds, read from qpdf's JSON of it: pdfTeX's
/// (`/PTEX.…`), `/CreatorInfo`, and `/Info` on a structure element (`/S` beside it).
fn producer_entries(objects: &serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    fn walk(value: &serde_json::Value, found: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(dict) => {
                for (key, item) in dict {
                    if key.starts_with("/PTEX.")
                        || key == "/CreatorInfo"
                        || (key == "/Info" && dict.contains_key("/S"))
                    {
                        found.push(key.clone());
                    }
                    walk(item, found);
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|item| walk(item, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for object in objects.values() {
        walk(&object["value"], &mut found);
        walk(&object["stream"]["dict"], &mut found);
    }
    found
}

#[test]
fn strip_removes_what_producers_keep_outside_info() {
    let Some(scratch) = Scratch::new("producers") else {
        return;
    };
    let objects = producer_objects();
    // As written, and with every object that may be packed in an object stream.
    let files = [
        ("plain.pdf", build_pdf("1.7", &objects, PRODUCER_TRAILER)),
        (
            "packed.pdf",
            build_packed_pdf(
                "1.7",
                &objects,
                &[&[1, 2, 3], &[6, 7, 8, 9, 10, 11, 12, 13, 14]],
                PRODUCER_TRAILER,
            ),
        ),
    ];
    for (name, original) in files {
        let path = scratch.write(name, &original);
        assert!(scratch.qpdf_check_passes(&path), "{name}");
        // The figure, its copied information, the two structure elements and the layer's usage; pdfTeX's
        // version in the document information is counted with it.
        assert_eq!(
            scratch.inspect(&path).unwrap().producer_info_count,
            5,
            "{name}"
        );
        let id = scratch.add(&path);
        let outcome = scratch.strip(id, false).unwrap();
        assert!(scratch.qpdf_check_passes(&outcome.output_path), "{name}");
        let output = fs::read(&outcome.output_path).unwrap();
        for removed in [
            "lamps.pdf",
            "Fabricated Plotter",
            "Jane Example",
            "pdfTeX",
            "Merged harbour survey",
            "Lamp counts",
            "Fabricated Writer",
            "Inkwell Illustrator",
        ] {
            assert!(!contains(&output, removed), "{name}: {removed}");
        }
        // The figure's drawing and the layer are kept.
        assert!(contains(&output, "0 0 m 50 50 l S"), "{name}");
        let written = scratch.qpdf_objects(&outcome.output_path);
        assert_eq!(producer_entries(&written), Vec::<String>::new(), "{name}");
        assert!(
            written
                .values()
                .any(|object| object["value"]["/Name"] == "u:Harbour lamps"),
            "{name}"
        );
        assert!(
            written
                .values()
                .filter(|object| object["value"].get("/S").is_some())
                .count()
                >= 2,
            "{name}"
        );
        assert_eq!(
            scratch
                .inspect(&outcome.output_path)
                .unwrap()
                .producer_info_count,
            0
        );
        assert!(
            !has_warning(&outcome, "other parts of the document"),
            "{name}: {:?}",
            outcome.warnings
        );
    }
    // Edit leaves these details as they are, and says that Strip removes them. (Edit rewrites the
    // trailer, so one holding text, as `PRODUCER_TRAILER` does, would refuse the file.)
    let path = scratch.write(
        "edit.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 14 0 R"),
    );
    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("Harbour survey, revised"),
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(
        has_warning(
            &outcome,
            "details of included files, merged documents or layers"
        ),
        "{:?}",
        outcome.warnings
    );
    assert!(contains(
        &fs::read(&outcome.output_path).unwrap(),
        "lamps.pdf"
    ));
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_refuses_producer_details_it_cannot_remove_exactly() {
    let Some(scratch) = Scratch::new("producers-inexact") else {
        return;
    };
    // A layer holding its usage directly, beside its name; a structure element holding its information
    // directly, beside its alternative text. Either must be rewritten, and both hold text.
    let mut layer = producer_objects();
    layer[9] = "<< /Type /OCG /Name (Harbour lamps) /Usage << /CreatorInfo << /Creator (Inkwell Illustrator 9) /Subtype /Artwork >> >> >>".to_owned();
    let mut element = producer_objects();
    element[8] =
        "<< /S /Part /P 8 0 R /K [] /Alt (Lamp diagram) /Info << /Title (Lamp counts) >> >>"
            .to_owned();
    for (name, objects) in [("layer.pdf", layer), ("element.pdf", element)] {
        let original = build_pdf("1.7", &objects, PRODUCER_TRAILER);
        let path = scratch.write(name, &original);
        let id = scratch.add(&path);
        let error = scratch.strip(id, false).unwrap_err().error;
        assert!(
            matches!(&error, AppError::UnsupportedFormat(message) if message.contains("stores some text")),
            "{name}: {error:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), original, "{name}");
    }
    assert_eq!(scratch.docs_entries(), ["element.pdf", "layer.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_lets_the_document_information_go_with_what_it_holds() {
    let Some(scratch) = Scratch::new("producers-info") else {
        return;
    };
    // The Document element shares the document information, beside its own title: the information is
    // emptied, and the element keeps its title.
    let mut shared = producer_objects();
    shared[7] = "<< /Type /StructElem /S /Document /P 7 0 R /K 9 0 R /T (Survey) /Info 14 0 R >>"
        .to_owned();
    // The document information holds pdfTeX's version beside a date held in another object (as some
    // editors save it), so it is not emptied; nothing uses it once the trailer no longer points to it.
    let mut indirect = producer_objects();
    indirect[13] = "<< /Title (Harbour survey) /CreationDate 15 0 R /PTEX.Fullbanner (This is pdfTeX, Version 3.141592653-2.6-1.40.25) >>".to_owned();
    indirect.push("(D:20240301120000Z)".to_owned());
    for (name, objects) in [("shared.pdf", shared), ("indirect.pdf", indirect)] {
        let path = scratch.write(name, &build_pdf("1.7", &objects, PRODUCER_TRAILER));
        let id = scratch.add(&path);
        let outcome = scratch.strip(id, false).unwrap();
        let output = fs::read(&outcome.output_path).unwrap();
        assert!(!contains(&output, "pdfTeX"), "{name}");
        assert!(!contains(&output, "Harbour survey"), "{name}");
        let written = scratch.qpdf_objects(&outcome.output_path);
        assert_eq!(producer_entries(&written), Vec::<String>::new(), "{name}");
        assert!(scratch.qpdf_check_passes(&outcome.output_path), "{name}");
    }
    let written = scratch.qpdf_objects(&scratch.root.join("docs").join("shared_clean.pdf"));
    assert!(
        written
            .values()
            .any(|object| object["value"]["/T"] == "u:Survey"),
        "the element's title is kept"
    );
    scratch.assert_private_folder_empty();
}

/// The object of `written` (qpdf's JSON of a file) the entry `value` points to.
fn pointed<'a>(
    written: &'a serde_json::Map<String, serde_json::Value>,
    value: &serde_json::Value,
) -> &'a serde_json::Value {
    &written[&format!("obj:{}", value.as_str().expect("a reference"))]["value"]
}

fn find_typed<'a>(
    written: &'a serde_json::Map<String, serde_json::Value>,
    kind: &str,
) -> &'a serde_json::Value {
    written
        .values()
        .map(|object| &object["value"])
        .find(|value| value["/Type"] == kind)
        .expect("an object of that type")
}

#[test]
fn strip_asks_what_to_do_with_information_other_parts_also_use() {
    let Some(scratch) = Scratch::new("strip-shared-info") else {
        return;
    };
    let original = build_pdf("1.7", &shared_info_objects(), "/Root 1 0 R /Info 9 0 R");
    let keep = scratch.write("keep.pdf", &original);
    let empty = scratch.write("empty.pdf", &original);
    assert!(scratch.inspect(&keep).unwrap().info_shared);
    let plain = scratch.write("plain.pdf", &rich_pdf());
    assert!(!scratch.inspect(&plain).unwrap().info_shared);

    // By default the page keeps its graphics state, without the information.
    let outcome = scratch.strip(scratch.add(&keep), false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    for removed in ["Fictional Unit", "Fictional Writer", "Jane Example"] {
        assert!(!contains(&output, removed), "{removed}");
    }
    let written = scratch.qpdf_objects(&outcome.output_path);
    let page = find_typed(&written, "/Page");
    assert_eq!(
        pointed(&written, &page["/Resources"]["/ExtGState"]["/GS1"]),
        &serde_json::json!({"/CA": 0.5})
    );
    assert!(has_warning(
        &outcome,
        "the rest kept, so that part still works"
    ));
    assert!(
        !has_warning(&outcome, "still appear"),
        "{:?}",
        outcome.warnings
    );
    assert!(scratch.qpdf_check_passes(&outcome.output_path));

    // Emptied, as asked: the page's graphics state goes with it.
    let request = PdfStripRequest {
        shared_info: SharedInfo::EmptyAll,
        ..PdfStripRequest::default()
    };
    let outcome = scratch.strip_with(scratch.add(&empty), &request).unwrap();
    let written = scratch.qpdf_objects(&outcome.output_path);
    let page = find_typed(&written, "/Page");
    assert_eq!(page["/Resources"]["/ExtGState"], serde_json::json!({}));
    assert!(
        !written
            .values()
            .any(|object| object["value"].get("/CA").is_some())
    );
    assert!(has_warning(&outcome, "everything stored there was removed"));
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    assert_eq!(fs::read(&keep).unwrap(), original);
    assert_eq!(fs::read(&empty).unwrap(), original);
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_keeps_a_form_that_shares_the_information() {
    let Some(scratch) = Scratch::new("strip-shared-form") else {
        return;
    };
    // The catalog's form, with its field, is also the document information: it holds more than values, so
    // it is never emptied, and keeps what is not information whatever the request says. Its default
    // appearance is bytes qpdf shows undecoded, so it can be kept exactly; kept, it is not reported as
    // removed information found in the copy.
    let mut objects = rich_objects();
    objects[0] = objects[0].replace("/AcroForm << /Fields [10 0 R] >>", "/AcroForm 9 0 R");
    objects[8] = objects[8].replace(
        "<< /Author",
        "<< /Fields [10 0 R] /NeedAppearances true /DA <E9E9E9E9> /Author",
    );
    assert!(objects[0].contains("/AcroForm 9 0 R") && objects[8].contains("/Fields [10 0 R]"));
    let original = build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R");
    let path = scratch.write("form.pdf", &original);
    assert!(!scratch.inspect(&path).unwrap().info_shared);
    let request = PdfStripRequest {
        shared_info: SharedInfo::EmptyAll,
        ..PdfStripRequest::default()
    };
    let outcome = scratch.strip_with(scratch.add(&path), &request).unwrap();
    let written = scratch.qpdf_objects(&outcome.output_path);
    let form = pointed(&written, &find_typed(&written, "/Catalog")["/AcroForm"]);
    assert_eq!(
        form.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["/DA", "/Fields", "/NeedAppearances"]
    );
    assert_eq!(form["/DA"], "b:e9e9e9e9");
    assert_eq!(
        pointed(&written, &form["/Fields"][0])["/V"],
        "u:Filled In Value"
    );
    let output = fs::read(&outcome.output_path).unwrap();
    for removed in ["Fictional Writer", "Jane Example"] {
        assert!(!contains(&output, removed), "{removed}");
    }
    assert!(has_warning(
        &outcome,
        "the rest kept, so that part still works"
    ));
    assert!(
        !has_warning(&outcome, "still appear"),
        "{:?}",
        outcome.warnings
    );
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_refuses_text_it_cannot_rewrite_exactly() {
    let Some(scratch) = Scratch::new("inexact") else {
        return;
    };
    let mut objects = rich_objects();
    // The page must be rewritten (it holds its private data directly), and it also holds a comment whose
    // text is UTF-16, which qpdf would write back in a different encoding.
    objects[2] = objects[2].replace(
        "/Annots [10 0 R 11 0 R]",
        "/Annots [10 0 R 11 0 R << /Type /Annot /Subtype /Square /Rect [0 0 5 5] /Contents <FEFF0041> >>]",
    );
    assert!(objects[2].contains("<FEFF0041>"));
    let original = build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R");
    let path = scratch.write("inexact.pdf", &original);
    let id = scratch.add(&path);
    let error = scratch.strip(id, false).unwrap_err().error;
    assert!(
        matches!(&error, AppError::UnsupportedFormat(message) if message.contains("stores some text")),
        "{error:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(scratch.docs_entries(), ["inexact.pdf"]);
    scratch.assert_private_folder_empty();
}

/// The rich document with more comments: a pop-up, a dated reply and a review status for the note
/// (object 11); a text box with a style, an empty subject and a pop-up it holds directly; a highlight
/// without an author whose text names another author; a measured line holding its measure dictionary;
/// and a comment and a link the page holds directly. Authors are written in ASCII, PDFDocEncoding and
/// UTF-16; the comments' text too. The page's viewport points to a measure dictionary (object 19), whose
/// `/T` (its angle formats) names no author.
fn commented_objects() -> Vec<String> {
    let mut objects = rich_objects();
    objects[10] = objects[10].replace(
        "/T (Note Author)",
        "/T (Note Author) /M (D:20200101120000Z) /CreationDate (D:20191231120000Z) /Popup 13 0 R",
    );
    objects[2] = objects[2].replace(
        "/Annots [10 0 R 11 0 R]",
        "/Annots [10 0 R 11 0 R 13 0 R 14 0 R 15 0 R 16 0 R 17 0 R 18 0 R \
         << /Type /Annot /Subtype /Square /Rect [0 0 5 5] /T (Inline Author) /Contents <FEFF0041> >> \
         << /Type /Annot /Subtype /Link /Rect [0 0 5 5] /Contents <FEFF00E9> \
            /A << /S /URI /URI (http://link.example) >> >>] \
         /VP [<< /Type /Viewport /BBox [0 0 612 792] /Measure 19 0 R >>]",
    );
    assert!(objects[2].contains("18 0 R") && objects[10].contains("/Popup 13 0 R"));
    objects.extend([
        // 13: the note's pop-up window.
        "<< /Type /Annot /Subtype /Popup /Parent 11 0 R /Rect [30 30 60 60] /M (D:20200101120000Z) >>"
            .to_owned(),
        // 14: a reply by an author with a Cyrillic name; "Caf\351" is PDFDocEncoding.
        "<< /Type /Annot /Subtype /Text /IRT 11 0 R /Rect [20 20 30 30] /T <FEFF04160430043D043D0430> \
           /Contents (Caf\\351 au lait) /M (D:20200102120000Z) >>"
            .to_owned(),
        // 15: a text box by an author whose name is PDFDocEncoding, its text in UTF-16.
        "<< /Type /Annot /Subtype /FreeText /Rect [0 0 50 20] /T (J\\351r\\364me Example) \
           /Contents <FEFF00480069> /DA (/Helv 12 Tf 0 g) /Subj () \
           /Popup << /Type /Annot /Subtype /Popup /Rect [0 0 1 1] /M (D:20200101120000Z) >> >>"
            .to_owned(),
        // 16: a highlight saved without an author, as some viewers do.
        "<< /Type /Annot /Subtype /Highlight /Rect [0 0 5 5] /QuadPoints [0 5 5 5 0 0 5 0] \
           /CreationDate (D:20251104093000Z) /M (D:20251105093000Z) /Contents (Check with Line Author) >>"
            .to_owned(),
        // 17: the note's review status, recorded as a hidden reply that says who set it.
        "<< /Type /Annot /Subtype /Text /IRT 11 0 R /Rect [0 0 1 1] /F 30 /State (Accepted) \
           /StateModel (Review) /T (Note Author) /Contents (Accepted set by Note Author) \
           /M (D:20200103120000Z) >>"
            .to_owned(),
        // 18: a measured line; its angle unit is a degree sign in UTF-16, and its scale's "\260" one
        // in PDFDocEncoding (which qpdf shows as bytes, so it is kept as they are).
        "<< /Type /Annot /Subtype /Line /Rect [0 0 50 50] /L [0 0 50 50] /T (Line Author) \
           /Contents (12 ft) /Measure << /Type /Measure /Subtype /RL /R (1\\260 = 1 ft) \
           /X [<< /U (ft) /C 1 >>] /D [<< /U (ft) /C 1 >>] /A [<< /U (sq ft) /C 1 >>] \
           /T [<< /U <FEFF00B0> /C 1 >>] >> >>"
            .to_owned(),
        // 19: the viewport's measure dictionary.
        "<< /Type /Measure /Subtype /RL /R (1 in = 1 ft) /X [<< /U (ft) /C 1 >>] \
           /D [<< /U (ft) /C 1 >>] /A [<< /U (sq ft) /C 1 >>] /T [<< /U (deg) /C 1 >>] >>"
            .to_owned(),
    ]);
    objects
}

/// [`build_pdf`] with some objects packed into object streams (each list in `packed` one stream, its
/// objects by number) and a cross-reference stream, as a PDF 1.5 writer saves a file, but with the
/// grouping chosen.
fn build_packed_pdf(
    version: &str,
    objects: &[String],
    packed: &[&[usize]],
    trailer: &str,
) -> Vec<u8> {
    let mut out = format!("%PDF-{version}\n").into_bytes();
    out.extend_from_slice(b"%\xe2\xe3\xcf\xd3\n");
    // Each object's cross-reference entry: its type and two fields. Object 0 heads the free list.
    let size = objects.len() + packed.len() + 2;
    let mut entries: Vec<(u8, u32, u16)> = vec![(0, 0, 0xFFFF); size];
    let offset = |out: &Vec<u8>| u32::try_from(out.len()).unwrap();
    for (index, body) in objects.iter().enumerate() {
        let number = index + 1;
        if packed.iter().any(|group| group.contains(&number)) {
            continue;
        }
        entries[number] = (1, offset(&out), 0);
        out.extend_from_slice(format!("{number} 0 obj\n{body}\nendobj\n").as_bytes());
    }
    for (group_index, group) in packed.iter().enumerate() {
        let number = objects.len() + 1 + group_index;
        let (mut header, mut body) = (String::new(), String::new());
        for (position, &member) in group.iter().enumerate() {
            header.push_str(&format!("{member} {} ", body.len()));
            body.push_str(&objects[member - 1]);
            body.push('\n');
            entries[member] = (
                2,
                u32::try_from(number).unwrap(),
                u16::try_from(position).unwrap(),
            );
        }
        entries[number] = (1, offset(&out), 0);
        out.extend_from_slice(
            format!(
                "{number} 0 obj\n<< /Type /ObjStm /N {} /First {} /Length {} >>\nstream\n{header}{body}\nendstream\nendobj\n",
                group.len(),
                header.len(),
                header.len() + body.len()
            )
            .as_bytes(),
        );
    }
    let number = size - 1;
    let xref = offset(&out);
    entries[number] = (1, xref, 0);
    let mut rows = Vec::new();
    for (kind, field, index) in entries {
        rows.push(kind);
        rows.extend_from_slice(&field.to_be_bytes());
        rows.extend_from_slice(&index.to_be_bytes());
    }
    out.extend_from_slice(
        format!(
            "{number} 0 obj\n<< /Type /XRef /Size {size} /W [1 4 2] {trailer} /Length {} >>\nstream\n",
            rows.len()
        )
        .as_bytes(),
    );
    out.extend_from_slice(&rows);
    out.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{xref}\n%%EOF\n").as_bytes());
    out
}

/// Every dictionary with a `/Subtype` in qpdf's JSON of a file.
fn typed_dicts(objects: &serde_json::Map<String, serde_json::Value>) -> Vec<serde_json::Value> {
    fn walk(value: &serde_json::Value, found: &mut Vec<serde_json::Value>) {
        match value {
            serde_json::Value::Object(map) => {
                if map.contains_key("/Subtype") {
                    found.push(value.clone());
                }
                map.values().for_each(|v| walk(v, found));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| walk(v, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    for object in objects.values() {
        if let Some(value) = object.get("value") {
            walk(value, &mut found);
        }
    }
    found
}

#[test]
fn strip_can_anonymise_comment_authors() {
    let Some(scratch) = Scratch::new("anonymise") else {
        return;
    };
    let original = build_pdf("1.7", &commented_objects(), "/Root 1 0 R /Info 9 0 R");
    let path = scratch.write("comments.pdf", &original);
    // The same document with its objects in object streams.
    scratch.qpdf(&["--object-streams=generate", "comments.pdf", "packed.pdf"]);
    let packed = scratch.root.join("docs").join("packed.pdf");
    // Six comments name an author: the note, its reply and status, the text box, the line and the
    // comment the page holds. Measure dictionaries and the form field do not count.
    assert_eq!(scratch.inspect(&path).unwrap().annotation_author_count, 6);

    // Without the option, the page (rewritten for its private data) holds a comment whose UTF-16 text
    // qpdf would re-encode, so the file is refused.
    let id = scratch.add(&path);
    let error = scratch.strip(id, false).unwrap_err().error;
    assert!(
        matches!(&error, AppError::UnsupportedFormat(message) if message.contains("stores some text")),
        "{error:?}"
    );

    let anonymise = PdfStripRequest {
        anonymise_comment_authors: true,
        ..PdfStripRequest::default()
    };
    for input in [&path, &packed] {
        let before = fs::read(input).unwrap();
        let id = if input == &path {
            id
        } else {
            scratch.add(input)
        };
        let outcome = scratch.strip_with(id, &anonymise).unwrap();
        assert_eq!(
            fs::read(input).unwrap(),
            before,
            "the original must not change"
        );
        assert!(scratch.qpdf_check_passes(&outcome.output_path));
        let output = fs::read(&outcome.output_path).unwrap();
        for name in ["Note Author", "Inline Author", "Example"] {
            assert!(!contains(&output, name), "{name}");
        }
        assert_eq!(
            scratch
                .inspect(&outcome.output_path)
                .unwrap()
                .annotation_author_count,
            0
        );

        // Checked on qpdf's own reading of the copy: every comment that had an author says "Author",
        // no comment has a date, every annotation keeps its text (a status reply without its author's
        // name), and measure dictionaries keep their angle formats.
        let objects = scratch.qpdf_objects(&outcome.output_path);
        let dicts = typed_dicts(&objects);
        let mut contents = Vec::new();
        let mut angle_units = Vec::new();
        let mut popups = 0;
        for dict in &dicts {
            match dict["/Subtype"].as_str().unwrap() {
                "/Widget" => assert_eq!(dict["/T"], "u:FullName"),
                "/RL" => angle_units.push(dict["/T"][0]["/U"].as_str().unwrap().to_owned()),
                subtype => {
                    assert!(
                        dict.get("/M").is_none() && dict.get("/CreationDate").is_none(),
                        "{dict}"
                    );
                    popups += usize::from(subtype == "/Popup");
                    if let Some(author) = dict.get("/T") {
                        assert_eq!(author, "u:Author", "{dict}");
                    }
                    if let Some(text) = dict.get("/Contents") {
                        contents.push(text.as_str().unwrap().to_owned());
                    }
                    if subtype == "/FreeText" {
                        assert_eq!(dict["/DA"], "u:/Helv 12 Tf 0 g");
                        assert_eq!(dict["/Subj"], "u:");
                    }
                }
            }
        }
        contents.sort();
        assert_eq!(
            contents,
            [
                "u:12 ft",
                "u:A",
                "u:A note",
                "u:Accepted set by Author",
                "u:Caf\u{e9} au lait",
                "u:Check with Line Author",
                "u:Hi",
                "u:\u{e9}"
            ],
            "{dicts:?}"
        );
        angle_units.sort();
        assert_eq!(angle_units, ["u:deg", "u:\u{b0}"]);
        assert_eq!(popups, 2);
        // A packed original gives a packed copy.
        let packs = objects
            .values()
            .any(|object| object["stream"]["dict"]["/Type"] == "/ObjStm");
        assert_eq!(packs, input == &packed);
        let warnings = outcome.warnings.join("\n");
        assert!(
            warnings.contains("\"Author\" as their author"),
            "{warnings}"
        );
        assert!(
            warnings.contains("1 comment(s) in this PDF still give a comment author's name"),
            "{warnings}"
        );
        assert!(!warnings.contains("still carry their author"), "{warnings}");
    }
    scratch.assert_private_folder_empty();
}

#[test]
fn changes_reach_objects_packed_in_an_object_stream_read_late() {
    let Some(scratch) = Scratch::new("packed-late") else {
        return;
    };
    // The comments, the form field and /Info share an object stream qpdf reads only while it writes a
    // copy; the catalog, page tree and page are in another, read when the file is opened. Changed objects
    // of such a stream must not come back as they were.
    let original = build_packed_pdf(
        "1.7",
        &commented_objects(),
        &[&[1, 2, 3], &[9, 10, 11, 13, 14, 15, 16, 17, 18, 19]],
        "/Root 1 0 R /Info 9 0 R",
    );
    let path = scratch.write("late.pdf", &original);
    assert!(scratch.qpdf_check_passes(&path));
    let id = scratch.add(&path);

    let anonymise = PdfStripRequest {
        anonymise_comment_authors: true,
        ..PdfStripRequest::default()
    };
    let outcome = scratch.strip_with(id, &anonymise).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    assert_eq!(
        scratch
            .inspect(&outcome.output_path)
            .unwrap()
            .annotation_author_count,
        0
    );
    let objects = scratch.qpdf_objects(&outcome.output_path);
    for dict in typed_dicts(&objects) {
        assert!(
            dict.get("/M").is_none() || dict["/Subtype"] == "/Widget",
            "{dict}"
        );
    }
    assert!(
        objects
            .values()
            .any(|object| object["stream"]["dict"]["/Type"] == "/ObjStm")
    );

    let request = PdfEditRequest {
        title: set("Packed late"),
        ..PdfEditRequest::default()
    };
    let edited = scratch.edit(id, &request).unwrap();
    let report = scratch.inspect(&edited.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some("Packed late"));
    assert_eq!(
        info_text(&report, "Author").as_deref(),
        Some("Jane Example")
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    scratch.assert_private_folder_empty();
}

#[test]
fn anonymising_refuses_comment_values_it_cannot_write_exactly() {
    let Some(scratch) = Scratch::new("anonymise-inexact") else {
        return;
    };
    let mut objects = rich_objects();
    // The note's appearance string holds a byte outside ASCII ("\351"). It is not one of a comment's text
    // entries, so it may be bytes rather than text, and MetaForge will not re-encode it.
    objects[10] = objects[10].replace(
        "/Contents (A note)",
        "/Contents (A note) /DA (/Helv 12 Tf (Caf\\351) Tj)",
    );
    assert!(objects[10].contains("/DA (/Helv"));
    let original = build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R");
    let path = scratch.write("style.pdf", &original);
    let id = scratch.add(&path);
    let anonymise = PdfStripRequest {
        anonymise_comment_authors: true,
        ..PdfStripRequest::default()
    };
    let error = scratch.strip_with(id, &anonymise).unwrap_err().error;
    assert!(
        matches!(&error, AppError::UnsupportedFormat(message)
            if message.contains("their authors cannot be anonymised")
                && message.contains("without anonymising comment authors")),
        "{error:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(scratch.docs_entries(), ["style.pdf"]);
    // Without the option the comment is not rewritten, and the file is saved with a note.
    let outcome = scratch.strip(id, false).unwrap();
    assert!(
        outcome
            .warnings
            .join("\n")
            .contains("still carry their author's name")
    );
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_keeps_binary_strings_that_look_like_text() {
    let Some(scratch) = Scratch::new("palette") else {
        return;
    };
    let mut objects = rich_objects();
    // A two-colour palette whose bytes begin like a UTF-16 byte-order mark.
    objects[6] = objects[6].replace(
        "/ColorSpace /DeviceGray",
        "/ColorSpace [/Indexed /DeviceRGB 1 <FFFE0AFEFF09>]",
    );
    assert!(objects[6].contains("<FFFE0AFEFF09>"));
    let path = scratch.write(
        "palette.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(contains(&output, "fffe0afeff09"));
    assert!(!contains(&output, "Jane Example"));
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
}

#[test]
fn unused_signatures_do_not_need_confirmation() {
    let Some(scratch) = Scratch::new("unused-signature") else {
        return;
    };
    let mut objects = rich_objects();
    // 13: a signature left over from an earlier edit, which nothing in the file points to.
    objects.push(format!(
        "<< /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange [0 0 0 0] /Contents <{}> >>",
        "00".repeat(64)
    ));
    let path = scratch.write(
        "leftover.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let report = scratch.inspect(&path).unwrap();
    assert!(!report.is_signed);
    assert_eq!(report.unused_object_count, 1);

    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&output, "adbe.pkcs7"));
    assert!(
        !outcome
            .warnings
            .iter()
            .any(|w| w.contains("digital signature"))
    );
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
}

#[test]
fn fields_inherit_their_type_from_parent_fields() {
    let Some(scratch) = Scratch::new("inherited") else {
        return;
    };
    // 13: a text field whose value is on its child (14), which inherits the field type.
    let mut objects = rich_objects();
    objects[0] = objects[0].replace("/Fields [10 0 R]", "/Fields [10 0 R 13 0 R]");
    objects.push("<< /FT /Tx /T (Parent) /Kids [14 0 R] >>".to_owned());
    objects.push(
        "<< /Parent 13 0 R /T (Child) /V (Inherited Value) /Subtype /Widget /Rect [0 0 1 1] /P 3 0 R >>"
            .to_owned(),
    );
    let path = scratch.write(
        "form.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let report = scratch.inspect(&path).unwrap();
    assert_eq!(report.form_value_count, 2);
    assert!(!report.is_signed);
    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.starts_with("2 form field(s)")),
        "{:?}",
        outcome.warnings
    );

    // The same tree as a signature field, whose value (15) does not say it is a signature.
    let mut objects = rich_objects();
    objects[0] = objects[0].replace("/Fields [10 0 R]", "/Fields [10 0 R 13 0 R] /SigFlags 3");
    objects.push("<< /FT /Sig /T (Signatures) /Kids [14 0 R] >>".to_owned());
    objects.push(
        "<< /Parent 13 0 R /T (Signature1) /V 15 0 R /Subtype /Widget /Rect [0 0 0 0] /P 3 0 R >>"
            .to_owned(),
    );
    objects.push(format!(
        "<< /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /ByteRange [0 0 0 0] /Contents <{}> >>",
        "00".repeat(64)
    ));
    let path = scratch.write(
        "signed-child.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    assert!(scratch.inspect(&path).unwrap().is_signed);
    let id = scratch.add(&path);
    assert_eq!(
        scratch.strip(id, false).unwrap_err().error,
        AppError::PdfSigned
    );
}

#[test]
fn strip_refuses_an_adobe_extension_older_than_the_file() {
    let Some(scratch) = Scratch::new("adbe-older") else {
        return;
    };
    let mut objects = rich_objects();
    objects[0] = objects[0].replacen(
        "<< /Type /Catalog",
        "<< /Type /Catalog /Extensions << /ADBE << /BaseVersion /1.6 /ExtensionLevel 3 >> >>",
        1,
    );
    let original = build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R");
    let path = scratch.write("older.pdf", &original);
    let id = scratch.add(&path);
    assert!(matches!(
        scratch.strip(id, false).unwrap_err().error,
        AppError::UnsupportedFormat(_)
    ));
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(scratch.docs_entries(), ["older.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn long_document_information_is_cut_short_in_reports() {
    let Some(scratch) = Scratch::new("long-info") else {
        return;
    };
    let mut objects = rich_objects();
    // 100 entries; the first (in name order) is 5,000 characters long.
    let mut info = format!("<< /A000 ({})", "x".repeat(5000));
    for n in 1..100 {
        info.push_str(&format!(" /K{n:03} (Value {n})"));
    }
    info.push_str(" >>");
    objects[8] = info;
    let path = scratch.write(
        "long.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let report = scratch.inspect(&path).unwrap();
    assert_eq!(report.info.len(), 64);
    assert_eq!(report.info_omitted, 36);
    assert_eq!(report.info[0].key, "A000");
    let InfoValue::Text { text, truncated } = &report.info[0].value else {
        panic!("expected text: {:?}", report.info[0].value);
    };
    assert!(*truncated);
    assert_eq!(text.chars().count(), 4096);

    // Strip still removes all of it.
    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&output, "Value 99") && !contains(&output, "xxxxxxxx"));
}

#[test]
fn strip_saves_files_whose_content_was_already_damaged() {
    let Some(scratch) = Scratch::new("damaged-content") else {
        return;
    };
    let mut objects = rich_objects();
    // The picture says its data is compressed, but the data is not: qpdf's check reports this for the
    // original and for the copy, which keeps the bytes unchanged.
    objects[6] = objects[6].replace(
        "/BitsPerComponent 8 /Metadata 8 0 R",
        "/BitsPerComponent 8 /Filter /FlateDecode /Metadata 8 0 R",
    );
    assert!(objects[6].contains("/FlateDecode"));
    let original = build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R");
    let path = scratch.write("damaged-picture.pdf", &original);
    assert!(!scratch.qpdf_check_passes(&path));

    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&output, "Jane Example"));
    assert!(contains(&output, "/FlateDecode"));
    // The one data byte, unchanged (qpdf ends the line after a stream's data, outside its length).
    assert!(contains(&output, "/Length 1 >>\nstream\nB\nendstream"));
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("already damaged in the original")),
        "{:?}",
        outcome.warnings
    );
    scratch.assert_private_folder_empty();
}

#[test]
fn numbers_qpdf_cannot_describe_are_refused_as_unreadable() {
    let Some(scratch) = Scratch::new("plus-sign") else {
        return;
    };
    let mut objects = rich_objects();
    // A real number with a plus sign is valid PDF, but qpdf copies it into its JSON as it is, and `+612.50`
    // is not valid JSON.
    objects[2] = objects[2].replace("/MediaBox [0 0 612.50 792]", "/MediaBox [0 0 +612.50 792]");
    assert!(objects[2].contains("+612.50"));
    let original = build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R");
    let path = scratch.write("plus-sign.pdf", &original);
    assert!(scratch.qpdf_check_passes(&path));
    assert_eq!(scratch.inspect(&path).unwrap_err(), AppError::PdfDamaged);
    let id = scratch.add(&path);
    assert_eq!(
        scratch.strip(id, false).unwrap_err().error,
        AppError::PdfDamaged
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(scratch.docs_entries(), ["plus-sign.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_sets_fields_and_writes_a_matching_xmp_packet() {
    let Some(scratch) = Scratch::new("edit") else {
        return;
    };
    let original = edit_pdf(true);
    let path = scratch.write("report.pdf", &original);
    let id = scratch.add(&path);
    let title = "\u{041E}\u{0442}\u{0447}\u{0451}\u{0442}";
    let subject = "\u{62A5}\u{544A}";
    let request = PdfEditRequest {
        title: set(title),
        author: FieldEdit::Clear,
        subject: set(subject),
        created: FieldEdit::Set {
            value: TypedTime::parse_iso("2021-03-04T05:06:07+01:00").unwrap(),
        },
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        original,
        "the original must not change"
    );
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let output = fs::read(&outcome.output_path).unwrap();

    let report = scratch.inspect(&outcome.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some(title));
    assert_eq!(info_text(&report, "Subject").as_deref(), Some(subject));
    assert_eq!(info_text(&report, "Author"), None);
    assert_eq!(
        info_text(&report, "CreationDate").as_deref(),
        Some("D:20210304050607+01'00'")
    );
    // Entries the request leaves alone are kept.
    assert_eq!(
        info_text(&report, "Producer").as_deref(),
        Some("Fictional Writer 1.0")
    );
    assert_eq!(
        info_text(&report, "Department").as_deref(),
        Some("Fictional Unit")
    );

    // The packet holds the new information, the values only the old packet had, and the PDF/A claim; the
    // old author, title and editing history are gone.
    let fields = BTreeMap::from([
        (Field::Title, vec![title.to_owned()]),
        (Field::Subject, vec![subject.to_owned()]),
        (Field::Keywords, vec!["alpha, beta".to_owned()]),
        (Field::Creator, vec!["Fictional Editor 2.0".to_owned()]),
        (Field::Producer, vec!["Fictional Writer 1.0".to_owned()]),
        (
            Field::CreationDate,
            vec!["2021-03-04T05:06:07+01:00".to_owned()],
        ),
    ]);
    let pdfa = PdfaId {
        part: "1".to_owned(),
        conformance: Some("B".to_owned()),
        amendment: None,
        revision: None,
    };
    assert_eq!(
        packets(&output),
        [xmp::packet(&fields, Some(&pdfa)).unwrap()]
    );
    // PDF/A asks for an end of line before `endstream`; it is outside the stream's length.
    assert!(contains(&output, "<?xpacket end=\"w\"?>\nendstream"));
    assert!(report.has_xmp);
    assert!(!contains(&output, "Jane Example"));
    assert!(!contains(&output, "Old title") && !contains(&output, "uuid:fictional"));

    // The permanent identifier is kept, with a note; the second one is new.
    let (first, second) = ids(&output);
    assert_eq!(first, ORIGINAL_ID);
    assert_ne!(second, ORIGINAL_ID);
    assert_eq!(second.len(), 32);
    assert!(has_warning(&outcome, "permanent file identifier"));

    assert!(has_warning(&outcome, "short version"));
    assert!(has_warning(&outcome, "PDF/A"));
    assert!(has_warning(&outcome, "Strip removes it"));
    assert_eq!(scratch.docs_entries(), ["report.pdf", "report_edited.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_in_place_can_replace_the_identifier_and_drop_other_entries() {
    let Some(scratch) = Scratch::new("edit-in-place") else {
        return;
    };
    let path = scratch.write("report.pdf", &edit_pdf(false));
    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("Plain title"),
        remove_other_entries: true,
        new_document_id: true,
        ..PdfEditRequest::default()
    };
    let outcome = save_pdf_edit(
        &scratch.qpdf,
        &scratch.journal,
        &scratch.registry,
        id,
        &request,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
            remove_other_streams: false,
        },
        TargetOsTimestamps::default(),
        false,
    )
    .unwrap();
    assert_eq!(
        fs::canonicalize(&outcome.output_path).unwrap(),
        fs::canonicalize(&path).unwrap()
    );
    assert_eq!(scratch.docs_entries(), ["report.pdf"]);
    assert!(scratch.qpdf_check_passes(&path));

    // The registry was refreshed, so the same id opens the edited file.
    let report = inspect_pdf(&scratch.qpdf, &scratch.registry, id, false).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some("Plain title"));
    assert_eq!(
        info_text(&report, "Author").as_deref(),
        Some("Jane Example")
    );
    assert_eq!(info_text(&report, "Department"), None);
    let output = fs::read(&path).unwrap();
    assert!(!contains(&output, "Fictional Unit"));
    let (first, second) = ids(&output);
    assert!(first != ORIGINAL_ID && second != ORIGINAL_ID && first != second);
    assert!(!has_warning(&outcome, "permanent file identifier"));
    assert!(!has_warning(&outcome, "PDF/A"));
    scratch.assert_private_folder_empty();
}

#[test]
fn clearing_every_field_removes_the_information_and_the_xmp() {
    for pdfa in [false, true] {
        let Some(scratch) = Scratch::new(if pdfa { "clear-pdfa" } else { "clear" }) else {
            return;
        };
        let path = scratch.write("report.pdf", &edit_pdf(pdfa));
        let id = scratch.add(&path);
        let request = PdfEditRequest {
            title: FieldEdit::Clear,
            author: FieldEdit::Clear,
            subject: FieldEdit::Clear,
            keywords: FieldEdit::Clear,
            creator: FieldEdit::Clear,
            producer: FieldEdit::Clear,
            created: FieldEdit::Clear,
            modified: FieldEdit::Clear,
            remove_other_entries: true,
            ..PdfEditRequest::default()
        };
        let outcome = scratch.edit(id, &request).unwrap();
        assert!(scratch.qpdf_check_passes(&outcome.output_path));
        let output = fs::read(&outcome.output_path).unwrap();
        let report = scratch.inspect(&outcome.output_path).unwrap();
        assert!(report.info.is_empty());
        assert!(!contains(&output, "/Info"));
        for gone in [
            "Jane Example",
            "Fictional Writer",
            "Fictional Editor",
            "Fictional Unit",
            "alpha, beta",
        ] {
            assert!(!contains(&output, gone), "{gone}");
        }
        if pdfa {
            // Only the PDF/A claim is left.
            let claim = PdfaId {
                part: "1".to_owned(),
                conformance: Some("B".to_owned()),
                amendment: None,
                revision: None,
            };
            assert_eq!(
                packets(&output),
                [xmp::packet(&BTreeMap::new(), Some(&claim)).unwrap()]
            );
            assert!(report.has_xmp);
            assert!(has_warning(&outcome, "PDF/A"));
        } else {
            assert!(packets(&output).is_empty());
            assert!(!report.has_xmp);
            assert!(has_warning(&outcome, "XMP metadata was removed"));
        }
        scratch.assert_private_folder_empty();
    }
}

#[test]
fn edit_adds_information_but_no_xmp_to_a_bare_file() {
    let Some(scratch) = Scratch::new("edit-bare") else {
        return;
    };
    let objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> /Contents 4 0 R >>"
            .to_owned(),
        stream("", "0 0 m 10 10 l S"),
    ];
    let path = scratch.write("bare.pdf", &build_pdf("1.4", &objects, "/Root 1 0 R"));
    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("Fresh title"),
        author: set("A. Writer"),
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let output = fs::read(&outcome.output_path).unwrap();
    let report = scratch.inspect(&outcome.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some("Fresh title"));
    assert_eq!(info_text(&report, "Author").as_deref(), Some("A. Writer"));
    assert!(!report.has_xmp && packets(&output).is_empty());
    let (first, second) = ids(&output);
    assert!(first != second && first.len() == 32);
    assert!(
        outcome
            .warnings
            .iter()
            .all(|w| !w.contains("XMP") && !w.contains("identifier")),
        "{:?}",
        outcome.warnings
    );
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_handles_object_and_cross_reference_streams() {
    let Some(scratch) = Scratch::new("edit-objstm") else {
        return;
    };
    scratch.write("plain.pdf", &edit_pdf(true));
    scratch.qpdf(&["--object-streams=generate", "plain.pdf", "packed.pdf"]);
    let path = scratch.root.join("docs").join("packed.pdf");
    assert!(contains(&fs::read(&path).unwrap(), "/ObjStm"));

    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("Packed title"),
        author: FieldEdit::Clear,
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(contains(&output, "/XRef"));
    let report = scratch.inspect(&outcome.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some("Packed title"));
    assert_eq!(info_text(&report, "Author"), None);
    assert!(report.has_xmp);
    let packets = packets(&output);
    assert_eq!(packets.len(), 1);
    assert!(contains(&packets[0], "Packed title") && !contains(&packets[0], "Jane Example"));
    assert_eq!(ids(&output).0, ORIGINAL_ID);
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_replaces_xmp_it_cannot_read_without_keeping_any_of_it() {
    let Some(scratch) = Scratch::new("edit-unreadable") else {
        return;
    };
    let mut objects = rich_objects();
    // A packet with a document type declaration, which MetaForge never parses.
    objects[4] = stream(
        "/Type /Metadata /Subtype /XML",
        "<!DOCTYPE x [<!ENTITY a \"Hidden Name\">]><x:xmpmeta xmlns:x=\"adobe:ns:meta/\">&a;</x:xmpmeta>",
    );
    let path = scratch.write(
        "unreadable.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("Readable title"),
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    assert!(has_warning(&outcome, "could not read"));
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&output, "Hidden Name") && !contains(&output, "<!DOCTYPE"));
    let written = packets(&output);
    assert_eq!(written.len(), 1);
    assert!(contains(&written[0], "Readable title"));
    // The author is still in /Info, so the new packet holds it too.
    assert!(contains(&written[0], "Jane Example"));

    // With nothing left to write, the packet is removed, and the note says so.
    let request = PdfEditRequest {
        title: FieldEdit::Clear,
        author: FieldEdit::Clear,
        subject: FieldEdit::Clear,
        producer: FieldEdit::Clear,
        created: FieldEdit::Clear,
        remove_other_entries: true,
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    assert!(has_warning(&outcome, "so it was removed"));
    assert!(!has_warning(&outcome, "replaced"));
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(packets(&output).is_empty() && !contains(&output, "Hidden Name"));
    assert!(!scratch.inspect(&outcome.output_path).unwrap().has_xmp);
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_refuses_document_information_other_parts_also_use() {
    let Some(scratch) = Scratch::new("edit-shared-info") else {
        return;
    };
    // The page also uses the /Info dictionary as a graphics state, so changing it would change the page.
    let original = build_pdf("1.7", &shared_info_objects(), "/Root 1 0 R /Info 9 0 R");
    let path = scratch.write("shared-info.pdf", &original);
    let id = scratch.add(&path);
    let request = PdfEditRequest {
        author: FieldEdit::Clear,
        remove_other_entries: true,
        ..PdfEditRequest::default()
    };
    let error = scratch.edit(id, &request).unwrap_err().error;
    assert!(
        matches!(&error, AppError::UnsupportedFormat(message) if message.contains("document information")),
        "{error:?}"
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(scratch.docs_entries(), ["shared-info.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_refuses_values_pdf_metadata_cannot_hold() {
    let Some(scratch) = Scratch::new("edit-invalid") else {
        return;
    };
    let original = edit_pdf(false);
    let path = scratch.write("report.pdf", &original);
    let id = scratch.add(&path);
    for request in [
        PdfEditRequest {
            title: set("bell\u{7}"),
            ..PdfEditRequest::default()
        },
        PdfEditRequest {
            keywords: set(&"k".repeat(4097)),
            ..PdfEditRequest::default()
        },
    ] {
        let error = scratch.edit(id, &request).unwrap_err().error;
        assert!(matches!(error, AppError::InvalidProperty(_)), "{error:?}");
    }
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(scratch.docs_entries(), ["report.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_writes_accented_text_exactly_and_keeps_utf16_values() {
    let Some(scratch) = Scratch::new("edit-accents") else {
        return;
    };
    let mut objects = edit_objects(false);
    // A kept value stored as UTF-16, as many writers store text that is not ASCII: "Jos" + U+00E9.
    objects[8] = objects[8].replace(
        "<< /Department",
        "<< /Keywords <FEFF004A006F007300E9> /Department",
    );
    let path = scratch.write(
        "accents.pdf",
        &build_pdf(
            "1.7",
            &objects,
            &format!("/Root 1 0 R /Info 9 0 R /ID [<{ORIGINAL_ID}><{ORIGINAL_ID}>]"),
        ),
    );
    let id = scratch.add(&path);
    let author = "Jos\u{e9} M\u{fc}ller";
    let title = "Caf\u{e9} \u{2014} Zo\u{eb}";
    let request = PdfEditRequest {
        title: set(title),
        author: set(author),
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let report = scratch.inspect(&outcome.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some(title));
    assert_eq!(info_text(&report, "Author").as_deref(), Some(author));
    assert_eq!(info_text(&report, "Keywords").as_deref(), Some("Jos\u{e9}"));
    let output = fs::read(&outcome.output_path).unwrap();
    let written = packets(&output);
    assert_eq!(written.len(), 1);
    let packet = String::from_utf8(written[0].clone()).unwrap();
    assert!(packet.contains(title) && packet.contains(author));
    assert!(packet.contains("<pdf:Keywords>Jos\u{e9}</pdf:Keywords>"));
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_gives_a_new_identifier_when_the_old_one_also_occurs_in_copied_data() {
    let Some(scratch) = Scratch::new("edit-id-copy") else {
        return;
    };
    let mut objects = edit_objects(false);
    // An uncompressed copy of an older revision's trailer, kept in a stream qpdf copies unchanged.
    objects[0] = objects[0].replacen("<< /Type /Catalog", "<< /Type /Catalog /Extra 13 0 R", 1);
    objects.push(stream(
        "",
        &format!("trailer << /ID [<{ORIGINAL_ID}><{ORIGINAL_ID}>] >>"),
    ));
    let path = scratch.write(
        "old-copy.pdf",
        &build_pdf(
            "1.7",
            &objects,
            &format!("/Root 1 0 R /Info 9 0 R /ID [<{ORIGINAL_ID}><{ORIGINAL_ID}>]"),
        ),
    );
    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("New title"),
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let output = fs::read(&outcome.output_path).unwrap();
    // The stream is unchanged, and the trailer has two new strings.
    assert!(contains(
        &output,
        &format!("trailer << /ID [<{ORIGINAL_ID}><{ORIGINAL_ID}>] >>")
    ));
    // The last /ID in the file is the trailer's (qpdf writes it last).
    let trailer_id = output.windows(6).rposition(|w| w == b"/ID [<").unwrap();
    let (first, second) = ids(&output[trailer_id..]);
    assert!(first != ORIGINAL_ID && second != ORIGINAL_ID && first != second);
    assert!(has_warning(&outcome, "could not keep"));
    assert!(!has_warning(&outcome, "keeps the original's permanent"));
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_writes_new_information_when_info_points_to_something_else() {
    let Some(scratch) = Scratch::new("edit-info-pages") else {
        return;
    };
    // The trailer's /Info points to the page tree, which holds no document information, or to a
    // dictionary whose /Type, held in another object, names the page tree too (13 and 14).
    let mut indirect_type = rich_objects();
    indirect_type.push("<< /Type 14 0 R /Department (Fictional Unit) >>".to_owned());
    indirect_type.push("/Pages".to_owned());
    let files = [
        (
            "info-pages.pdf",
            build_pdf("1.7", &rich_objects(), "/Root 1 0 R /Info 2 0 R"),
        ),
        (
            "info-indirect-type.pdf",
            build_pdf("1.7", &indirect_type, "/Root 1 0 R /Info 13 0 R"),
        ),
    ];
    for (name, bytes) in files {
        let path = scratch.write(name, &bytes);
        // Inspection does not list its entries as document information either.
        assert!(scratch.inspect(&path).unwrap().info.is_empty(), "{name}");
        let id = scratch.add(&path);
        let request = PdfEditRequest {
            title: set("Fresh title"),
            ..PdfEditRequest::default()
        };
        let outcome = scratch.edit(id, &request).unwrap();
        assert!(scratch.qpdf_check_passes(&outcome.output_path), "{name}");
        let report = scratch.inspect(&outcome.output_path).unwrap();
        assert_eq!(report.page_count, 1, "{name}");
        assert_eq!(
            report
                .info
                .iter()
                .map(|entry| entry.key.as_str())
                .collect::<Vec<_>>(),
            ["Title"],
            "{name}"
        );
        assert_eq!(info_text(&report, "Title").as_deref(), Some("Fresh title"));
    }
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_reads_information_whose_type_is_held_in_another_object() {
    let Some(scratch) = Scratch::new("edit-info-indirect-info-type") else {
        return;
    };
    // A /Type held in another object (13) that holds the name /Info, or pointing to an object the file
    // does not have (which reads as no entry), leaves the dictionary document information like any
    // other: inspection lists its entries and Edit keeps those the request leaves alone.
    for (name, type_object) in [
        ("info-type-in-object.pdf", Some("/Info")),
        ("info-type-missing.pdf", None),
    ] {
        let mut objects = edit_objects(false);
        objects[8] = objects[8].replace("<< /Department", "<< /Type 13 0 R /Department");
        assert!(objects[8].contains("/Type 13 0 R"));
        objects.extend(type_object.map(str::to_owned));
        let path = scratch.write(name, &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"));
        let before = scratch.inspect(&path).unwrap();
        assert_eq!(
            info_text(&before, "Department").as_deref(),
            Some("Fictional Unit"),
            "{name}"
        );
        assert_eq!(
            info_text(&before, "Author").as_deref(),
            Some("Jane Example"),
            "{name}"
        );
        let id = scratch.add(&path);
        let request = PdfEditRequest {
            title: set("Typed title"),
            author: FieldEdit::Clear,
            ..PdfEditRequest::default()
        };
        let outcome = scratch.edit(id, &request).unwrap();
        assert!(scratch.qpdf_check_passes(&outcome.output_path), "{name}");
        assert!(
            !contains(&fs::read(&outcome.output_path).unwrap(), "Jane Example"),
            "{name}"
        );
        let report = scratch.inspect(&outcome.output_path).unwrap();
        assert_eq!(
            info_text(&report, "Title").as_deref(),
            Some("Typed title"),
            "{name}"
        );
        assert_eq!(info_text(&report, "Author"), None, "{name}");
        for (key, value) in [
            ("Department", "Fictional Unit"),
            ("Producer", "Fictional Writer 1.0"),
            ("CreationDate", "D:20200101120000Z"),
        ] {
            assert_eq!(info_text(&report, key).as_deref(), Some(value), "{name}");
        }
    }
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_and_strip_treat_a_text_type_entry_as_information() {
    let Some(scratch) = Scratch::new("edit-info-text-type") else {
        return;
    };
    // Some writers record the kind of document as a text /Type in the document information (two files
    // of the spike corpus do); only a name /Type other than /Info makes it some other part of the file.
    let mut objects = edit_objects(false);
    objects[8] = objects[8].replace("<< /Department", "<< /Type (Article) /Department");
    assert!(objects[8].contains("/Type (Article)"));
    let path = scratch.write(
        "info-text-type.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("Typed title"),
        author: FieldEdit::Clear,
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let report = scratch.inspect(&outcome.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some("Typed title"));
    assert_eq!(info_text(&report, "Author"), None);
    // Every entry the request leaves alone is kept, the text /Type too.
    assert_eq!(info_text(&report, "Type").as_deref(), Some("Article"));
    assert_eq!(
        info_text(&report, "Department").as_deref(),
        Some("Fictional Unit")
    );
    assert_eq!(
        info_text(&report, "Producer").as_deref(),
        Some("Fictional Writer 1.0")
    );
    assert_eq!(
        info_text(&report, "CreationDate").as_deref(),
        Some("D:20200101120000Z")
    );

    // Strip empties the dictionary where it is, so no copy of it is left.
    let outcome = scratch.strip(id, false).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let bytes = fs::read(&outcome.output_path).unwrap();
    assert!(!contains(&bytes, "Fictional Unit") && !contains(&bytes, "Article"));
    assert!(
        scratch
            .inspect(&outcome.output_path)
            .unwrap()
            .info
            .is_empty()
    );
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_accepts_information_values_that_share_one_object() {
    let Some(scratch) = Scratch::new("edit-shared-dates") else {
        return;
    };
    let mut objects = edit_objects(false);
    // Apple's writer gives both dates one indirect object.
    objects[8] = objects[8].replace(
        "/CreationDate (D:20200101120000Z)",
        "/CreationDate 13 0 R /ModDate 13 0 R",
    );
    objects.push("(D:20200101120000Z)".to_owned());
    assert!(objects[8].contains("/ModDate 13 0 R"));
    let path = scratch.write(
        "shared-dates.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let id = scratch.add(&path);
    let request = PdfEditRequest {
        title: set("Dated title"),
        modified: FieldEdit::Clear,
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    assert!(scratch.qpdf_check_passes(&outcome.output_path));
    let report = scratch.inspect(&outcome.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some("Dated title"));
    assert_eq!(
        info_text(&report, "CreationDate").as_deref(),
        Some("D:20200101120000Z")
    );
    assert_eq!(info_text(&report, "ModDate"), None);
    scratch.assert_private_folder_empty();
}

/// Text from Unicode code points, so that the source stays ASCII.
fn text(codes: &[u32]) -> String {
    codes
        .iter()
        .map(|&code| char::from_u32(code).unwrap())
        .collect()
}

/// `value`'s bytes in hexadecimal, for a PDF hex string.
fn hex(value: &str) -> String {
    value.bytes().map(|byte| format!("{byte:02X}")).collect()
}

const HELVETICA: &str = "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>";

/// A two-page document whose content repeats the metadata Strip removes: page 1 draws the author's name
/// in kerned pieces; page 2 draws it again with the keywords (a name with an s caron, drawn in
/// WinAnsiEncoding, whose code for it PDFDocEncoding reads as another letter) and gives the title as the
/// actual text of its marked content; a bookmark holds the title, a comment by the author holds the
/// subject, and a form field holds the author's name. The author is a hex string; the keywords are in
/// PDFDocEncoding; the title (Cyrillic) and the subject (Chinese) are UTF-16, and so is the form field's
/// value, without a byte-order mark.
fn residue_objects() -> Vec<String> {
    let author = hex("Jane Example");
    let author_utf16: String = "Jane Example"
        .encode_utf16()
        .map(|unit| format!("{unit:04X}"))
        .collect();
    let title = "FEFF0422043504410442";
    let subject = "FEFF6D4B8BD5";
    // "Tomas Novak" with an a acute in each and an s caron (0x9D in PDFDocEncoding, 0x9A in WinAnsi).
    let keywords = "546F6DE19D204E6F76E16B";
    vec![
        // 1: the catalog, with an XMP packet (object 12).
        "<< /Type /Catalog /Pages 2 0 R /Outlines 7 0 R /AcroForm << /Fields [10 0 R] >> \
           /Metadata 12 0 R >>"
            .to_owned(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
        // 3 and 4: the pages.
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
               /Resources << {HELVETICA} >> /Annots [9 0 R 10 0 R] >>"
        ),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R \
               /Resources << {HELVETICA} >> >>"
        ),
        // 5: "Prepared by Jane EXAMPLE", the name in pieces with kerning and a word space between them.
        stream(
            "",
            "BT /F1 12 Tf 72 700 Td [(Prepared by J) 30 (ane) -250 (EXAMPLE)] TJ ET",
        ),
        stream(
            "",
            &format!(
                "/Span << /ActualText <{title}> >> BDC BT /F1 12 Tf 72 700 Td \
                 (By Jane Example, keywords Tom\\341\\232 Nov\\341k) Tj ET EMC"
            ),
        ),
        // 7 and 8: the outline and its one bookmark.
        "<< /Type /Outlines /First 8 0 R /Last 8 0 R /Count 1 >>".to_owned(),
        format!("<< /Title <{title}> /Parent 7 0 R /Dest [3 0 R /Fit] >>"),
        // 9: a comment by the author, its text the subject.
        format!(
            "<< /Type /Annot /Subtype /Text /Rect [0 0 10 10] /T (Jane Example) /Contents <{subject}> >>"
        ),
        // 10: a filled-in form field.
        format!(
            "<< /FT /Tx /T (Name) /V <{author_utf16}> /Subtype /Widget /Rect [0 0 10 10] /P 3 0 R >>"
        ),
        // 11: the document information.
        format!(
            "<< /Author <{author}> /Title <{title}> /Subject <{subject}> /Keywords <{keywords}> \
               /Producer (Fictional Writer) >>"
        ),
        stream(
            "/Type /Metadata /Subtype /XML",
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><dc:creator>Jane Example</dc:creator></x:xmpmeta>",
        ),
    ]
}

/// The notes of `outcome` must include each of `expected`, and none may repeat one of `values`.
fn assert_notes(outcome: &ReplaceOutcome, expected: &[&str], values: &[&str]) {
    for note in expected {
        assert!(
            outcome.warnings.iter().any(|warning| warning == note),
            "missing: {note}\n{:#?}",
            outcome.warnings
        );
    }
    let all = outcome.warnings.join("\n").to_lowercase();
    for value in values {
        assert!(!all.contains(&value.to_lowercase()), "{value}: {all}");
    }
}

#[test]
fn strip_reports_removed_values_still_in_the_content() {
    let Some(scratch) = Scratch::new("residue") else {
        return;
    };
    scratch.write(
        "residue.pdf",
        &build_pdf("1.7", &residue_objects(), "/Root 1 0 R /Info 11 0 R"),
    );
    // The same document with its objects packed into object streams and its streams compressed.
    scratch.qpdf(&[
        "--object-streams=generate",
        "--compress-streams=y",
        "residue.pdf",
        "packed.pdf",
    ]);
    let packed = fs::read(scratch.root.join("docs").join("packed.pdf")).unwrap();
    assert!(contains(&packed, "/ObjStm") && !contains(&packed, "Prepared by"));

    let title = text(&[0x0422, 0x0435, 0x0441, 0x0442]);
    let subject = text(&[0x6D4B, 0x8BD5]);
    for name in ["residue.pdf", "packed.pdf"] {
        let id = scratch.add(&scratch.root.join("docs").join(name));
        // Found where the content repeats them: noted by place, and the copy is saved.
        let outcome = scratch.strip(id, false).unwrap();
        assert!(scratch.qpdf_check_passes(&outcome.output_path));
        assert_notes(
            &outcome,
            &[
                "The author removed from the metadata still appears in the text of pages 1 and 2, in the author or dates of 1 comment, and in 1 form field.",
                "The title removed from the metadata still appears in the text of page 2, and in 1 bookmark.",
                "The subject removed from the metadata still appears in the text of 1 comment.",
                "The keywords removed from the metadata still appear in the text of page 2.",
            ],
            &[
                "Jane",
                "Example",
                &title,
                &subject,
                "Tom",
                "Nov",
                "PDF producer",
            ],
        );
        let report = scratch.inspect(&outcome.output_path).unwrap();
        assert!(report.info.is_empty() && !report.has_xmp);
    }
    scratch.assert_private_folder_empty();
}

#[test]
fn strip_refuses_removed_values_left_in_metadata_it_cannot_remove() {
    let Some(scratch) = Scratch::new("leftover") else {
        return;
    };
    // A second XMP packet that the catalog keeps under a name of its own (Strip removes the packets that
    // `/Metadata` entries point to), naming the author with a character reference: once with the
    // dictionary of a packet, once without, known by how its data starts.
    for (name, dict) in [
        ("typed.pdf", "/Type /Metadata /Subtype /XML"),
        ("untyped.pdf", ""),
    ] {
        let mut objects = residue_objects();
        objects[0] = objects[0].replace(
            "/Metadata 12 0 R",
            "/Metadata 12 0 R /FictionalPacket 13 0 R",
        );
        objects.push(stream(
            dict,
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><x:note>by JANE&#32;example</x:note></x:xmpmeta>",
        ));
        assert!(objects[0].contains("13 0 R"));
        let original = build_pdf("1.7", &objects, "/Root 1 0 R /Info 11 0 R");
        let path = scratch.write(name, &original);
        let id = scratch.add(&path);
        let error = scratch.strip(id, false).unwrap_err().error;
        assert!(
            matches!(&error, AppError::UnsupportedFormat(message) if message.contains("also stored elsewhere in this PDF")),
            "{name}: {error:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), original);
    }
    assert_eq!(scratch.docs_entries(), ["typed.pdf", "untyped.pdf"]);
    scratch.assert_private_folder_empty();
}

#[test]
fn anonymising_reports_author_names_still_in_the_content() {
    let Some(scratch) = Scratch::new("anonymise-residue") else {
        return;
    };
    // A reviewed page whose text names the comment's author; `leftover` adds an XMP packet the catalog
    // keeps under a name of its own, which names the author too.
    let document = |leftover: bool| {
        let extra = if leftover {
            " /FictionalPacket 6 0 R"
        } else {
            ""
        };
        let mut objects = vec![
            format!("<< /Type /Catalog /Pages 2 0 R{extra} >>"),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
                   /Resources << {HELVETICA} >> /Annots [5 0 R] >>"
            ),
            stream(
                "",
                "BT /F1 12 Tf 72 700 Td (Reviewed by Ivy Reviewer) Tj ET",
            ),
            "<< /Type /Annot /Subtype /Text /Rect [0 0 10 10] /T (Ivy Reviewer) \
               /Contents (Looks fine) /M (D:20200101120000Z) >>"
                .to_owned(),
        ];
        if leftover {
            objects.push(stream(
                "/Type /Metadata /Subtype /XML",
                "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><x:by>Ivy Reviewer</x:by></x:xmpmeta>",
            ));
        }
        build_pdf("1.7", &objects, "/Root 1 0 R")
    };
    let anonymise = PdfStripRequest {
        anonymise_comment_authors: true,
        ..PdfStripRequest::default()
    };

    let path = scratch.write("reviewed.pdf", &document(false));
    let id = scratch.add(&path);
    let outcome = scratch.strip_with(id, &anonymise).unwrap();
    assert_notes(
        &outcome,
        &[
            "The names of the comment authors that were replaced still appear in the text of page 1.",
        ],
        &["Ivy", "Reviewer"],
    );
    // The page's text is content, kept as it is.
    let output = fs::read(&outcome.output_path).unwrap();
    assert!(contains(&output, "Reviewed by Ivy Reviewer") && contains(&output, "(Author)"));

    // A packet Strip keeps still names the author: the names cannot be said to be replaced.
    let path = scratch.write("leftover.pdf", &document(true));
    let id = scratch.add(&path);
    let error = scratch.strip_with(id, &anonymise).unwrap_err().error;
    assert!(
        matches!(&error, AppError::UnsupportedFormat(message) if message.contains("also stored elsewhere in this PDF")),
        "{error:?}"
    );
    // Without anonymising, comment authors are kept and not searched for.
    let outcome = scratch.strip(id, false).unwrap();
    assert!(!has_warning(&outcome, "comment authors that were replaced"));
    assert_eq!(
        scratch.docs_entries(),
        [
            "leftover.pdf",
            "leftover_clean.pdf",
            "reviewed.pdf",
            "reviewed_clean.pdf"
        ]
    );
    scratch.assert_private_folder_empty();
}

#[test]
fn edit_reports_previous_values_still_in_the_document() {
    // With and without a PDF/A claim, which the packet Edit writes keeps.
    for pdfa in [false, true] {
        let Some(scratch) = Scratch::new(if pdfa {
            "edit-residue-pdfa"
        } else {
            "edit-residue"
        }) else {
            return;
        };
        let mut objects = edit_objects(pdfa);
        // The page holds no application data (so ExifTool reads XMP from the document's packet only, and
        // must read exactly the packet Edit wrote) and draws the author's name and the department; the
        // picture's XMP names the author; the note quotes the previous title; the catalog's application
        // data, an object of its own, gives the previous creation date as XMP writes it.
        objects[2] = objects[2]
            .replace(
                " /PieceInfo << /FictionalApp << /Private (page data) >> >>",
                "",
            )
            .replace(
                "/Resources << /XObject << /Im1 7 0 R >> >>",
                &format!("/Resources << /XObject << /Im1 7 0 R >> {HELVETICA} >>"),
            );
        assert!(!objects[2].contains("/PieceInfo") && objects[2].contains("/F1"));
        objects[3] = stream(
            "",
            "BT /F1 12 Tf 72 700 Td (Drawn by Jane Example for the Fictional Unit) Tj ET",
        );
        objects[7] = stream(
            "/Type /Metadata /Subtype /XML",
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><owner>Jane Example</owner></x:xmpmeta>",
        );
        objects[10] = objects[10].replace("/Contents (A note)", "/Contents (About the old title)");
        assert!(objects[10].contains("old title"));
        objects[11] = objects[11].replace("(catalog data)", "(Saved 2020-01-01T12:00:00Z)");
        assert!(objects[11].contains("Saved"));
        let path = scratch.write(
            "report.pdf",
            &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
        );
        let id = scratch.add(&path);
        let request = PdfEditRequest {
            author: set("New Person"),
            title: FieldEdit::Clear,
            created: FieldEdit::Set {
                value: TypedTime::parse_iso("2021-03-04T05:06:07+01:00").unwrap(),
            },
            remove_other_entries: true,
            ..PdfEditRequest::default()
        };
        let outcome = scratch.edit(id, &request).unwrap();
        assert!(scratch.qpdf_check_passes(&outcome.output_path));
        assert_notes(
            &outcome,
            &[
                "The previous author still appears in the text of page 1, and in the XMP metadata of 1 part of the document (such as a picture), which was not changed.",
                "The previous title still appears in the text of 1 comment.",
                "Document information that was removed still appears in the text of page 1.",
                "The previous creation date still appears in the private data of applications that edited the file, which was not changed.",
            ],
            &[
                "Jane",
                "Example",
                "old title",
                "Fictional Unit",
                "2020",
                &text(&[0x0422, 0x0435, 0x0441, 0x0442]),
            ],
        );
        assert_eq!(has_warning(&outcome, "PDF/A"), pdfa);
        let report = scratch.inspect(&outcome.output_path).unwrap();
        assert_eq!(info_text(&report, "Author").as_deref(), Some("New Person"));
        assert_eq!(info_text(&report, "Title"), None);
        assert_eq!(info_text(&report, "Department"), None);
        assert_eq!(
            info_text(&report, "CreationDate").as_deref(),
            Some("D:20210304050607+01'00'")
        );
        scratch.assert_private_folder_empty();
    }
}

#[test]
fn information_named_like_catalog_entries_is_told_apart() {
    let Some(scratch) = Scratch::new("structural") else {
        return;
    };
    // ExifTool gives the catalog's page mode and layout and the page tree's media box the same tags as
    // document information entries with these names; after Strip or Edit removes the entries, the tags
    // it still reads are the catalog's and the page tree's.
    let mut objects = rich_objects();
    objects[0] = objects[0].replacen(
        "<< /Type /Catalog",
        "<< /Type /Catalog /PageMode /UseOutlines /PageLayout /OneColumn",
        1,
    );
    objects[1] = "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_owned();
    objects[8] = objects[8].replace(
        "<< /Author",
        "<< /PageMode (Outline view) /PageLayout (Single column) /MediaBox (Letter size) /Author",
    );
    assert!(objects[8].contains("/MediaBox"));
    let path = scratch.write(
        "named.pdf",
        &build_pdf("1.7", &objects, "/Root 1 0 R /Info 9 0 R"),
    );
    let id = scratch.add(&path);
    let outcome = scratch.strip(id, false).unwrap();
    assert!(
        scratch
            .inspect(&outcome.output_path)
            .unwrap()
            .info
            .is_empty()
    );
    let request = PdfEditRequest {
        title: set("Plain title"),
        remove_other_entries: true,
        ..PdfEditRequest::default()
    };
    let outcome = scratch.edit(id, &request).unwrap();
    let report = scratch.inspect(&outcome.output_path).unwrap();
    assert_eq!(info_text(&report, "Title").as_deref(), Some("Plain title"));
    assert_eq!(info_text(&report, "PageMode"), None);
    scratch.assert_private_folder_empty();
}

/// A one-page document whose page draws in a colour space with an ICC profile, `profile` (object 5).
/// ExifTool reads the profiles of colour spaces with some names (`CS0`, `Cs1`, `DefaultRGB`,
/// `DefaultCMYK`) on the pages directly under the root of the page tree.
fn profile_pdf(name: &str, profile: &str) -> Vec<u8> {
    let objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
               /Resources << /ColorSpace << /{name} [/ICCBased 5 0 R] >> >> >>"
        ),
        stream("", &format!("/{name} cs 0.5 0.5 0.5 sc 0 0 100 100 re f")),
        profile.to_owned(),
        "<< /Author (Jane Example) /Title (Colour sample) >>".to_owned(),
    ];
    build_pdf("1.7", &objects, "/Root 1 0 R /Info 6 0 R")
}

/// Big-endian 32-bit numbers, as ICC profiles store them.
fn be32(numbers: &[u32]) -> Vec<u8> {
    numbers
        .iter()
        .flat_map(|number| number.to_be_bytes())
        .collect()
}

/// The stream of an RGB colour space whose ICC profile has one tag, `signature`, holding `data`: a header
/// and tag table ExifTool reads, then the tag's data at offset 256. The stream has no filter, because
/// ExifTool 13.64 reads an `/ASCIIHexDecode` stream as empty (it deletes the hex digits rather than
/// keeping them), so every byte of the profile is kept below 128 for the text the PDF is built from.
fn icc_stream(signature: &[u8; 4], data: &[u8]) -> String {
    const START: u32 = 256;
    let length = u32::try_from(data.len()).unwrap();
    assert!(length < 128, "the profile's size must stay in ASCII bytes");
    let mut profile = vec![0; 128];
    profile[..4].copy_from_slice(&(START + length).to_be_bytes());
    profile[8..12].copy_from_slice(&[4, 0x30, 0, 0]);
    profile[12..16].copy_from_slice(b"mntr");
    profile[16..20].copy_from_slice(b"RGB ");
    profile[20..24].copy_from_slice(b"XYZ ");
    profile[36..40].copy_from_slice(b"acsp");
    profile.extend_from_slice(&be32(&[1]));
    profile.extend_from_slice(signature);
    profile.extend_from_slice(&be32(&[START, length]));
    profile.resize(usize::try_from(START).unwrap(), 0);
    profile.extend_from_slice(data);
    let text = String::from_utf8(profile).expect("every byte of the profile is ASCII");
    stream("/N 3", &text)
}

#[test]
fn colour_profiles_exiftool_cannot_read_do_not_stop_a_save() {
    let Some(scratch) = Scratch::new("profiles") else {
        return;
    };
    // ExifTool warns about each of these profiles, in the original as in the copy, which keeps the
    // stream's bytes: data that is not a profile at all, a profile compressed in a way ExifTool cannot
    // undo, compressed data that is damaged (which qpdf's check reports for the original too), a text tag
    // that says it holds two translations but has room for one, and a metadata dictionary whose entry
    // points into its own table.
    let short_text = [
        b"mluc\0\0\0\0".as_slice(),
        &be32(&[2, 12]),
        b"enUS",
        &be32(&[8, 28]),
        &[0, b'T', 0, b'e', 0, b's', 0, b't'],
    ]
    .concat();
    let bad_dictionary = [b"dict\0\0\0\0".as_slice(), &be32(&[1, 16, 1, 4, 1, 4])].concat();
    let cases = [
        (
            "not-a-profile.pdf",
            profile_pdf("Cs1", &stream("/N 3", &"x".repeat(200))),
            true,
        ),
        (
            "run-length.pdf",
            profile_pdf("CS0", &stream("/N 3 /Filter /RunLengthDecode", "\x02abc")),
            true,
        ),
        (
            "damaged.pdf",
            profile_pdf(
                "Cs1",
                &stream("/N 3 /Filter /FlateDecode", "not compressed"),
            ),
            false,
        ),
        (
            "short-text.pdf",
            profile_pdf("Cs1", &icc_stream(b"desc", &short_text)),
            true,
        ),
        (
            "bad-dictionary.pdf",
            profile_pdf("DefaultRGB", &icc_stream(b"meta", &bad_dictionary)),
            true,
        ),
    ];
    for (name, original, sound) in cases {
        let path = scratch.write(name, &original);
        assert_eq!(scratch.qpdf_check_passes(&path), sound, "{name}");
        let id = scratch.add(&path);
        let stripped = scratch.strip(id, false).unwrap();
        let edited = scratch
            .edit(
                id,
                &PdfEditRequest {
                    title: set("New title"),
                    ..PdfEditRequest::default()
                },
            )
            .unwrap();
        for outcome in [&stripped, &edited] {
            assert_eq!(
                has_warning(outcome, "already damaged in the original"),
                !sound,
                "{name}: {:?}",
                outcome.warnings
            );
        }
        assert!(
            scratch
                .inspect(&stripped.output_path)
                .unwrap()
                .info
                .is_empty()
        );
        let report = scratch.inspect(&edited.output_path).unwrap();
        assert_eq!(info_text(&report, "Title").as_deref(), Some("New title"));
        assert_eq!(fs::read(&path).unwrap(), original);
    }
    scratch.assert_private_folder_empty();
}

#[test]
fn copies_are_not_saved_without_a_working_exiftool() {
    let Some(scratch) = Scratch::new("no-exiftool") else {
        return;
    };
    let path = scratch.write("report.pdf", &rich_pdf());
    let id = scratch.add(&path);
    let private = scratch.root.join("private");
    let sidecar = scratch.root.join("sidecar");
    let qpdf = || Qpdf::new(scratch.program.clone(), private.clone());
    // The errors that a Strip and an Edit of `id` saved with `qpdf` end in.
    let errors = |qpdf: &Qpdf, id: FileId| {
        let strip = save_pdf_strip(
            qpdf,
            &scratch.journal,
            &scratch.registry,
            id,
            &PdfStripRequest::default(),
            SaveMode::Copy {
                suffix: "_clean".to_owned(),
            },
            TargetOsTimestamps::default(),
            false,
        );
        let edit = save_pdf_edit(
            qpdf,
            &scratch.journal,
            &scratch.registry,
            id,
            &PdfEditRequest {
                title: set("New title"),
                ..PdfEditRequest::default()
            },
            SaveMode::Copy {
                suffix: "_edited".to_owned(),
            },
            TargetOsTimestamps::default(),
            false,
        );
        [strip.unwrap_err().error, edit.unwrap_err().error]
    };
    let cases = [
        // None given: nothing is done.
        (qpdf(), AppError::PdfToolUnavailable),
        // One that cannot be started.
        (
            qpdf().with_exiftool(
                launch_spec(&scratch.root.join("no-such-exiftool.exe"), &sidecar).unwrap(),
            ),
            AppError::PdfToolUnavailable,
        ),
        // A program that gives no reading: qpdf, which refuses ExifTool's arguments.
        (
            qpdf().with_exiftool(launch_spec(&scratch.program, &sidecar).unwrap()),
            AppError::PdfToolFailed,
        ),
    ];
    for (qpdf, expected) in cases {
        for error in errors(&qpdf, id) {
            assert_eq!(error, expected);
        }
    }
    // Without ExifTool nothing is done at all: the file is not even opened. A file that is gone once it
    // was added shows this, as a save that has ExifTool finds it missing.
    let gone = scratch.write("gone.pdf", &rich_pdf());
    let gone_id = scratch.add(&gone);
    fs::remove_file(&gone).unwrap();
    for error in errors(&qpdf(), gone_id) {
        assert_eq!(error, AppError::PdfToolUnavailable);
    }
    for error in errors(&scratch.qpdf, gone_id) {
        assert_eq!(error, AppError::FileMissing);
    }
    assert_eq!(scratch.docs_entries(), ["report.pdf"]);
    scratch.assert_private_folder_empty();
}
