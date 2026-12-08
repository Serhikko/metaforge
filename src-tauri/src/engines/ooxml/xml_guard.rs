//! XML security pre-check for untrusted OOXML parts (T2 #3, O6).
//!
//! Enforces:
//! - Only UTF-8 or UTF-16 (LE/BE) encodings are accepted. UTF-16 is decoded to UTF-8 and its XML
//!   declaration is rewritten to `encoding="UTF-8"`, so every consumer (and every rewritten part)
//!   sees bytes whose declaration matches their actual encoding.
//! - UTF-8 bytes that declare a UTF-16 encoding are rejected, as Office and .NET refuse them.
//! - Any `<!DOCTYPE ...>` declaration is rejected (`AppError::MalformedPackage`).
//! - Nesting depth is strictly capped (`MAX_XML_DEPTH = 256`).

use std::borrow::Cow;

use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::{NsReader, Reader};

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

/// Stricter check used on rewritten parts before a save is committed (F2): the part must pass
/// [`validate_and_decode_xml`] and every element and attribute prefix must be bound to a declared
/// namespace (an undeclared prefix makes .NET, and therefore Office tooling, reject the part).
pub fn validate_xml_namespaces(raw: &[u8]) -> Result<(), AppError> {
    let xml = validate_and_decode_xml(raw)?;
    let mut reader = NsReader::from_reader(xml.as_ref());
    reader.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let (ns, event) = reader
            .read_resolved_event_into(&mut buf)
            .map_err(|_| AppError::MalformedPackage)?;
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                if matches!(ns, ResolveResult::Unknown(_)) {
                    return Err(AppError::MalformedPackage);
                }
                for attr in e.attributes() {
                    let attr = attr.map_err(|_| AppError::MalformedPackage)?;
                    let (attr_ns, _) = reader.resolver().resolve_attribute(attr.key);
                    if matches!(attr_ns, ResolveResult::Unknown(_)) {
                        return Err(AppError::MalformedPackage);
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(())
}

fn decode_utf8_or_utf16(raw: &[u8]) -> Result<Cow<'_, [u8]>, AppError> {
    let decoded = decode_body(raw)?;
    // A second byte-order mark after the first is text before the root element: some parsers
    // skip it and others reject the part, so the part is refused.
    if decoded.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(AppError::MalformedPackage);
    }
    Ok(decoded)
}

fn decode_body(raw: &[u8]) -> Result<Cow<'_, [u8]>, AppError> {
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
    Ok(rewrite_declared_encoding_to_utf8(s).into_bytes())
}

/// The bytes handed to callers are UTF-8 after decoding, so an `encoding="UTF-16"` pseudo-attribute
/// in the XML declaration is rewritten to `UTF-8`. Otherwise a rewritten part would be BOM-less UTF-8
/// that claims to be UTF-16, which XML parsers must reject.
fn rewrite_declared_encoding_to_utf8(s: String) -> String {
    if !s.starts_with("<?xml") {
        return s;
    }
    let Some(decl_end) = s.find("?>") else {
        return s;
    };
    let decl = &s[..decl_end];
    let Some(enc_pos) = decl.find("encoding") else {
        return s;
    };
    let after_key = &decl[enc_pos + "encoding".len()..];
    let trimmed = after_key.trim_start();
    let Some(after_eq) = trimmed.strip_prefix('=') else {
        return s;
    };
    let value_part = after_eq.trim_start();
    let Some(quote) = value_part
        .chars()
        .next()
        .filter(|c| *c == '"' || *c == '\'')
    else {
        return s;
    };
    let value_start_in_decl = decl.len() - value_part.len() + 1;
    let Some(value_len) = decl[value_start_in_decl..].find(quote) else {
        return s;
    };
    let mut out = String::with_capacity(s.len());
    out.push_str(&s[..value_start_in_decl]);
    out.push_str("UTF-8");
    out.push_str(&s[value_start_in_decl + value_len..]);
    out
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

/// Encodings accepted in the declaration of the (already UTF-8) bytes being scanned. UTF-16 input
/// had its declaration rewritten during decoding, so a remaining UTF-16 declaration means UTF-8 bytes
/// that claim to be UTF-16, which .NET refuses ("There is no Unicode byte order mark").
pub(super) fn is_allowed_encoding(enc: &str) -> bool {
    matches!(
        enc.trim().to_ascii_uppercase().as_str(),
        "UTF-8" | "UTF8" | "US-ASCII" | "ASCII"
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
        let text = std::str::from_utf8(&decoded).unwrap();
        assert!(text.contains("<root>ok</root>"));
        // The declaration now matches the UTF-8 bytes it is attached to.
        assert!(text.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));

        // Big-endian, single-quoted, with a standalone pseudo-attribute after the encoding.
        let be_str = "<?xml version='1.0' encoding='utf-16' standalone='yes'?><r/>";
        let mut be = vec![0xFEu8, 0xFFu8];
        for u in be_str.encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        let decoded_be = validate_and_decode_xml(&be).unwrap();
        assert_eq!(
            std::str::from_utf8(&decoded_be).unwrap(),
            "<?xml version='1.0' encoding='UTF-8' standalone='yes'?><r/>"
        );
    }

    #[test]
    fn rejects_a_second_byte_order_mark() {
        const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
        let utf8_twice = [&BOM[..], &BOM, b"<root/>"].concat();
        assert_eq!(
            validate_and_decode_xml(&utf8_twice),
            Err(AppError::MalformedPackage)
        );
        let mut utf16_twice = vec![0xFFu8, 0xFE, 0xFF, 0xFE];
        for u in "<root/>".encode_utf16() {
            utf16_twice.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(
            validate_and_decode_xml(&utf16_twice),
            Err(AppError::MalformedPackage)
        );
        assert!(validate_and_decode_xml(&[&BOM[..], b"<root/>"].concat()).is_ok());
    }

    #[test]
    fn rejects_utf8_bytes_that_declare_utf16() {
        let lying = b"<?xml version=\"1.0\" encoding=\"UTF-16\"?><root/>";
        assert_eq!(
            validate_and_decode_xml(lying),
            Err(AppError::MalformedPackage)
        );
    }

    #[test]
    fn namespace_check_rejects_undeclared_prefixes() {
        let ok = br#"<a:root xmlns:a="urn:a" xml:lang="en"><a:child a:x="1"/></a:root>"#;
        assert_eq!(validate_xml_namespaces(ok), Ok(()));

        let undeclared_element = br#"<root xmlns="urn:r"><ns0:Pages>1</ns0:Pages></root>"#;
        assert_eq!(
            validate_xml_namespaces(undeclared_element),
            Err(AppError::MalformedPackage)
        );

        let undeclared_attr = br#"<root xmlns="urn:r"><child ns1:x="1"/></root>"#;
        assert_eq!(
            validate_xml_namespaces(undeclared_attr),
            Err(AppError::MalformedPackage)
        );
    }
}
