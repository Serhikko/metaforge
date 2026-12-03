//! Strict magic-byte + OPC content-type file router with ZIP+PDF polyglot rejection
//! (PLAN.md §4, O12, P6).

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde::Serialize;

use crate::engines::ooxml::container::{
    InflationBudget, MAX_XML_PART_BYTES, open_validated_archive, read_entry_bounded,
    validate_zip_container,
};
use crate::engines::ooxml::ole2::{OLE2_MAGIC, Ole2Kind, classify_ole2};
use crate::engines::ooxml::parts::{
    OoxmlKind, OoxmlSupport, REL_DIGITAL_SIGNATURE_ORIGIN, REL_OFFICE_DOCUMENT_STRICT,
    REL_OFFICE_DOCUMENT_TRANSITIONAL, classify_main_part, resolve_target,
};
use crate::engines::ooxml::props::{ContentTypes, Relationships};
use crate::error::AppError;
use crate::platform;

/// Result of classifying a file by its magic bytes and (for Office packages) OPC main-part content type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "engine", rename_all = "camelCase")]
pub enum RouteDecision {
    Ooxml {
        kind: OoxmlKind,
        support: OoxmlSupport,
    },
    UnsupportedOle2 {
        kind: Ole2Kind,
        reason: String,
    },
    Pdf,
    MediaOrOther,
}

/// Routes a file on disk without updating its last-access time (N5) or trusting its filename extension.
pub fn route_file(path: &Path) -> Result<RouteDecision, AppError> {
    let (mut file, _) = platform::open_read_no_atime(path)?;
    route_reader(&mut file)
}

/// Routes any seekable byte stream using magic bytes + OPC `/_rels/.rels` content-type inspection.
pub fn route_reader<R: Read + Seek>(reader: &mut R) -> Result<RouteDecision, AppError> {
    reader.seek(SeekFrom::Start(0))?;
    let mut head = [0u8; 1024];
    let n = reader.read(&mut head)?;
    let slice = &head[..n];

    let has_zip_at_0 = slice.starts_with(b"PK\x03\x04");
    let has_pdf_header = slice.windows(5).any(|w| w == b"%PDF-");

    // P6: reject ZIP + PDF polyglots explicitly.
    if has_zip_at_0 && has_pdf_header {
        return Err(AppError::PolyglotFile);
    }

    // O12: distinguish password-encrypted OOXML, RMS/IRM, and legacy .doc/.xls/.ppt inside OLE2.
    if slice.starts_with(&OLE2_MAGIC) {
        reader.seek(SeekFrom::Start(0))?;
        let kind = classify_ole2(reader);
        return Ok(RouteDecision::UnsupportedOle2 {
            kind,
            reason: kind.explanation().to_owned(),
        });
    }

    if has_pdf_header {
        return Ok(RouteDecision::Pdf);
    }

    if has_zip_at_0 {
        reader.seek(SeekFrom::Start(0))?;
        if let Some(decision) = try_classify_ooxml_zip(reader)? {
            return Ok(decision);
        }
    }

    Ok(RouteDecision::MediaOrOther)
}

fn try_classify_ooxml_zip<R: Read + Seek>(
    reader: &mut R,
) -> Result<Option<RouteDecision>, AppError> {
    let validated = validate_zip_container(reader)?;

    let (Some(ct_entry), Some(rels_entry)) = (
        validated.find_entry("[Content_Types].xml"),
        validated.find_entry("_rels/.rels"),
    ) else {
        // Ordinary non-Office ZIP archive (no OPC structure).
        return Ok(None);
    };

    let ct_name = ct_entry.name.clone();
    let rels_name = rels_entry.name.clone();
    reader.seek(SeekFrom::Start(0))?;
    let mut archive = open_validated_archive(reader, &validated)?;
    let mut budget = InflationBudget::default_ooxml();

    let ct = ContentTypes::parse(&read_entry_bounded(
        &mut archive,
        &ct_name,
        &mut budget,
        MAX_XML_PART_BYTES,
    )?)?;
    let rels = Relationships::parse(&read_entry_bounded(
        &mut archive,
        &rels_name,
        &mut budget,
        MAX_XML_PART_BYTES,
    )?)?;

    let mut signed = validated
        .entries
        .iter()
        .any(|e| e.name.to_ascii_lowercase().starts_with("_xmlsignatures/"));
    let mut main_rel: Option<(String, String)> = None;

    for rel in &rels.items {
        if rel.is_external() {
            continue;
        }
        if rel.rel_type == REL_DIGITAL_SIGNATURE_ORIGIN {
            signed = true;
        }
        if (rel.rel_type == REL_OFFICE_DOCUMENT_TRANSITIONAL
            || rel.rel_type == REL_OFFICE_DOCUMENT_STRICT)
            && let Some(resolved) = resolve_target("", &rel.target)
            && let Some(actual) = validated.find_entry(&resolved)
        {
            main_rel = Some((rel.rel_type.clone(), actual.name.clone()));
        }
    }

    let Some((rel_type, main_part)) = main_rel else {
        return Ok(None);
    };
    let (kind, support) = classify_main_part(&rel_type, ct.content_type_for(&main_part), signed);
    Ok(Some(RouteDecision::Ooxml { kind, support }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn rejects_zip_pdf_polyglot_and_routes_pdf_and_plain_bytes() {
        let mut polyglot = b"PK\x03\x04padding...".to_vec();
        polyglot.extend_from_slice(b"%PDF-1.7\n");
        assert_eq!(
            route_reader(&mut Cursor::new(polyglot)),
            Err(AppError::PolyglotFile)
        );

        let pdf = b"junk%PDF-1.7\n%...".to_vec();
        assert_eq!(route_reader(&mut Cursor::new(pdf)), Ok(RouteDecision::Pdf));

        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        assert_eq!(
            route_reader(&mut Cursor::new(jpeg)),
            Ok(RouteDecision::MediaOrOther)
        );
    }
}
