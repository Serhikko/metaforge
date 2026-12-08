//! Generates MetaForge-edited and cleaned OOXML outputs from the checked-in fixtures into a caller-
//! specified directory so `scripts/labs/check-ooxml-office.ps1` can open every file in desktop Word,
//! Excel, and PowerPoint.

use std::env;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use metaforge_lib::engines::ooxml::parts::OoxmlKind;
use metaforge_lib::engines::ooxml::presets::{FieldEdit, OoxmlEditRequest};
use metaforge_lib::engines::ooxml::w3cdtf::OoxmlDate;
use metaforge_lib::engines::ooxml::{rewrite_ooxml_stream, verify_ooxml_staged};

fn run_case(
    fixtures: &Path,
    out_dir: &Path,
    src_name: &str,
    dst_name: &str,
    req: &OoxmlEditRequest,
) -> Result<(), Box<dyn std::error::Error>> {
    let raw = fs::read(fixtures.join(src_name))?;
    let (out_cursor, inv) = rewrite_ooxml_stream(Cursor::new(raw), Cursor::new(Vec::new()), req)?;
    let out_path = out_dir.join(dst_name);
    fs::write(&out_path, out_cursor.into_inner())?;
    verify_ooxml_staged(&out_path, &inv)?;
    println!("WROTE_VERIFIED {dst_name}");
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .ok_or("usage: ooxml_office_gate <output-dir>")?;
    fs::create_dir_all(&out_dir)?;

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("ooxml");
    let fixed_now = UNIX_EPOCH + Duration::from_secs(1_764_620_077); // 2025-12-01T20:14:37Z

    run_case(
        &fixtures,
        &out_dir,
        "word_sample.docx",
        "word_noop.docx",
        &OoxmlEditRequest::default(),
    )?;
    run_case(
        &fixtures,
        &out_dir,
        "word_sample.docx",
        "word_corporate_clean.docx",
        &OoxmlEditRequest::corporate_clean(false),
    )?;
    run_case(
        &fixtures,
        &out_dir,
        "word_sample.docx",
        "word_fresh_doc.docx",
        &OoxmlEditRequest::fresh_document(OoxmlKind::Docx, fixed_now, true, true)?,
    )?;
    run_case(
        &fixtures,
        &out_dir,
        "word_sample.docx",
        "word_date_only.docx",
        &OoxmlEditRequest {
            title: FieldEdit::Set {
                value: "Edited Date-Only Title".to_owned(),
            },
            created: FieldEdit::Set {
                value: OoxmlDate::from_date_only(2020, 1, 1)?,
            },
            ..OoxmlEditRequest::default()
        },
    )?;
    run_case(
        &fixtures,
        &out_dir,
        "word_tracked.docx",
        "word_tracked_anonymised.docx",
        &OoxmlEditRequest::corporate_clean(true),
    )?;
    run_case(
        &fixtures,
        &out_dir,
        "excel_sample.xlsx",
        "excel_corporate_clean.xlsx",
        &OoxmlEditRequest::corporate_clean(false),
    )?;
    run_case(
        &fixtures,
        &out_dir,
        "excel_sample.xlsx",
        "excel_fresh_doc.xlsx",
        // With the identifier option, on by default in the app: Excel's revision identifiers go
        // from every part, the notes Fresh Document keeps included.
        &OoxmlEditRequest::fresh_document(OoxmlKind::Xlsx, fixed_now, true, true)?,
    )?;
    run_case(
        &fixtures,
        &out_dir,
        "ppt_sample.pptx",
        "ppt_corporate_clean.pptx",
        &OoxmlEditRequest::corporate_clean(false),
    )?;
    run_case(
        &fixtures,
        &out_dir,
        "ppt_sample.pptx",
        "ppt_fresh_doc.pptx",
        &OoxmlEditRequest::fresh_document(OoxmlKind::Pptx, fixed_now, true, false)?,
    )?;

    Ok(())
}
