//! XML security pre-check for untrusted OOXML parts (T2 #3, O6).
//!
//! Enforces:
//! - Only UTF-8 or UTF-16 (LE/BE) encodings are accepted; UTF-16 is decoded to UTF-8.
//! - Any `<!DOCTYPE ...>` declaration is rejected (`AppError::MalformedPackage`).
//! - Nesting depth is strictly capped (`MAX_XML_DEPTH = 256`).

use std::borrow::Cow;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::error::AppError;

/// Maximum element nesting depth accepted in any OOXML XML part (T2 #3).
pub const MAX_XML_DEPTH: usize = 256;

/// Decodes UTF-8 or UTF-16 XML bytes to UTF-8 (rejecting any other declared encoding), and verifies
/// that the XML has no `DOCTYPE` declaration, stays within [`MAX_XML_DEPTH`], and is well-formed.
pub fn validate_and_decode_xml(raw: &[u8]) -> Result<Cow<'_, [u8]>, AppError> {
    let utf8 = decode_utf8_or_utf16(raw)?;
    scan_xml_safety(utf8.as_ref())?;
    Ok(utf8)
}

fn decode_utf8_or_utf16(raw: &[u8]) -> Result<Cow<'_, [u8]>, AppError> {
    // Reject UTF-32 BOMs explicitly before checking UTF-16 BOMs (FF FE 00 00 starts with FF FE).
    if raw.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) || raw.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        return Err(AppError::MalformedPackage);
    }
    if let Some(body) = raw.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(body, true).map(Cow::Owned);
    }
    if let Some(body) = raw.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(body, false).map(Cow::Owned);
    }
    // Check for BOM-less UTF-16 (`<?xml` in UTF-16LE/BE).
    if raw.starts_with(&[b'<', 0x00, b'?', 0x00]) {
        return decode_utf16(raw, true).map(Cow::Owned);
    }
    if raw.starts_with(&[0x00, b'<', 0x00, b'?']) {
        return decode_utf16(raw, false).map(Cow::Owned);
    }

    // Must be valid UTF-8 (strip optional UTF-8 BOM only for validation; preserve bytes if no BOM).
    let stripped = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    if std::str::from_utf8(stripped).is_err() {
        return Err(AppError::MalformedPackage);
    }
    Ok(Cow::Borrowed(stripped))
}

fn decode_utf16(body: &[u8], little_endian: bool) -> Result<Vec<u8>, AppError> {
    if !body.len().is_multiple_of(2) {
        return Err(AppError::MalformedPackage);
    }
    let units = body.as_chunks::<2>().0.iter().map(|pair| {
        if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        }
    });
    let mut s = String::with_capacity(body.len() / 2);
    for decoded in char::decode_utf16(units) {
        let ch = decoded.map_err(|_| AppError::MalformedPackage)?;
        s.push(ch);
    }
    Ok(s.into_bytes())
}

fn scan_xml_safety(utf8_bytes: &[u8]) -> Result<(), AppError> {
    let mut reader = Reader::from_reader(utf8_bytes);
    reader.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    let mut depth: usize = 0;

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Decl(decl)) => {
                if let Some(enc_res) = decl.encoding() {
                    let enc = enc_res.map_err(|_| AppError::MalformedPackage)?;
                    if !is_allowed_encoding(enc.as_ref()) {
                        return Err(AppError::MalformedPackage);
                    }
                }
            }
            Ok(Event::DocType(_)) => return Err(AppError::MalformedPackage),
            Ok(Event::Start(_)) => {
                depth += 1;
                if depth > MAX_XML_DEPTH {
                    return Err(AppError::MalformedPackage);
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(_) => return Err(AppError::MalformedPackage),
        }
    }
    if depth != 0 {
        return Err(AppError::MalformedPackage);
    }
    Ok(())
}

fn is_allowed_encoding(enc: &str) -> bool {
    matches!(
        enc.trim().to_ascii_uppercase().as_str(),
        "UTF-8" | "UTF8" | "UTF-16" | "UTF-16LE" | "UTF-16BE" | "US-ASCII" | "ASCII"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_doctype_bad_encoding_and_excessive_nesting() {
        let doctype = b"<?xml version=\"1.0\"?><!DOCTYPE x [<!ENTITY e \"v\">]><x/>";
        assert_eq!(
            validate_and_decode_xml(doctype),
            Err(AppError::MalformedPackage)
        );

        let latin1 = b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><x/>";
        assert_eq!(
            validate_and_decode_xml(latin1),
            Err(AppError::MalformedPackage)
        );

        let mut deep = String::new();
        for _ in 0..=MAX_XML_DEPTH {
            deep.push_str("<a>");
        }
        for _ in 0..=MAX_XML_DEPTH {
            deep.push_str("</a>");
        }
        assert_eq!(
            validate_and_decode_xml(deep.as_bytes()),
            Err(AppError::MalformedPackage)
        );
    }

    #[test]
    fn accepts_utf8_and_decodes_utf16_le() {
        let ok = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><root>hello</root>";
        assert!(validate_and_decode_xml(ok).is_ok());

        let xml_str = "<?xml version=\"1.0\" encoding=\"UTF-16\"?><root>ok</root>";
        let mut utf16 = vec![0xFFu8, 0xFEu8];
        for u in xml_str.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        let decoded = validate_and_decode_xml(&utf16).unwrap();
        assert!(
            std::str::from_utf8(&decoded)
                .unwrap()
                .contains("<root>ok</root>")
        );
    }
}
