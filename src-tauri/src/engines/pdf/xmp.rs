//! XMP for PDF Edit (PLAN §5.2): the short packet Edit writes in place of a document's XMP, PDF dates in
//! XMP's form, and what Edit keeps from the packet it replaces.
//!
//! The old packet is read only for the document fields Edit writes (so a value a writer stored only in XMP,
//! as PDF 2.0 files may, is not lost) and for the PDF/A identification, which is kept. Everything else in
//! it (editing history, document and instance IDs, other schemas) is dropped.

use std::collections::BTreeMap;

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use quick_xml::{NsReader, XmlVersion};

use crate::engines::ooxml::xml_guard::validate_and_decode_xml;
use crate::engines::timestamps::typed_time::{TypedTime, civil_to_unix_secs, unix_secs_to_civil};
use crate::error::AppError;

const NS_RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const NS_DC: &str = "http://purl.org/dc/elements/1.1/";
const NS_XMP: &str = "http://ns.adobe.com/xap/1.0/";
const NS_PDF: &str = "http://ns.adobe.com/pdf/1.3/";
const NS_PDFAID: &str = "http://www.aiim.org/pdfa/ns/id/";
const NS_PDFUAID: &str = "http://www.aiim.org/pdfua/ns/id/";
const NS_XML: &str = "http://www.w3.org/XML/1998/namespace";

/// Most elements read from an old packet. Real packets hold a few hundred; a packet beyond this is treated
/// as unreadable rather than held in memory.
const MAX_ELEMENTS: usize = 100_000;

/// A document field Edit writes, in `/Info` and in XMP.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Field {
    Title,
    Author,
    Subject,
    Keywords,
    Creator,
    Producer,
    CreationDate,
    ModDate,
    Trapped,
}

impl Field {
    pub const ALL: [Field; 9] = [
        Field::Title,
        Field::Author,
        Field::Subject,
        Field::Keywords,
        Field::Creator,
        Field::Producer,
        Field::CreationDate,
        Field::ModDate,
        Field::Trapped,
    ];

    /// The `/Info` key (as qpdf's JSON writes it).
    pub fn info_key(self) -> &'static str {
        match self {
            Field::Title => "/Title",
            Field::Author => "/Author",
            Field::Subject => "/Subject",
            Field::Keywords => "/Keywords",
            Field::Creator => "/Creator",
            Field::Producer => "/Producer",
            Field::CreationDate => "/CreationDate",
            Field::ModDate => "/ModDate",
            Field::Trapped => "/Trapped",
        }
    }

    pub fn from_info_key(key: &str) -> Option<Field> {
        Field::ALL.into_iter().find(|field| field.info_key() == key)
    }

    pub fn is_date(self) -> bool {
        matches!(self, Field::CreationDate | Field::ModDate)
    }

    /// The XMP property: its namespace URI, prefix and local name.
    fn property(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Field::Title => (NS_DC, "dc", "title"),
            Field::Author => (NS_DC, "dc", "creator"),
            Field::Subject => (NS_DC, "dc", "description"),
            Field::Keywords => (NS_PDF, "pdf", "Keywords"),
            Field::Creator => (NS_XMP, "xmp", "CreatorTool"),
            Field::Producer => (NS_PDF, "pdf", "Producer"),
            Field::CreationDate => (NS_XMP, "xmp", "CreateDate"),
            Field::ModDate => (NS_XMP, "xmp", "ModifyDate"),
            Field::Trapped => (NS_PDF, "pdf", "Trapped"),
        }
    }

    fn from_property(namespace: &str, local: &str) -> Option<Field> {
        Field::ALL.into_iter().find(
            |field| matches!(field.property(), (ns, _, name) if ns == namespace && name == local),
        )
    }
}

/// A packet's PDF/A identification (ISO 19005): `pdfaid:part` and, where present, `conformance`,
/// `amd` and `rev`, each checked to have the form the PDF/A parts give it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PdfaId {
    pub part: String,
    pub conformance: Option<String>,
    pub amendment: Option<String>,
    pub revision: Option<String>,
}

/// What Edit keeps from the packet it replaces.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OldPacket {
    /// The document fields the packet holds: one value each, or each author for [`Field::Author`].
    pub fields: BTreeMap<Field, Vec<String>>,
    pub pdfa: Option<PdfaId>,
    /// The packet marks the document as accessible (PDF/UA, `pdfuaid:part`). Edit does not keep the mark.
    pub pdfua: bool,
}

/// Reads an XMP packet, or returns `None` when it is not well-formed XML that MetaForge reads safely
/// (no DTD, limited depth and size, UTF-8 or UTF-16).
pub fn read_packet(bytes: &[u8]) -> Option<OldPacket> {
    let xml = validate_and_decode_xml(bytes).ok()?;
    let root = parse_tree(&xml)?;
    let mut packet = OldPacket::default();
    let mut pdfa = BTreeMap::new();
    for rdf in root.descendants(NS_RDF, "RDF") {
        for description in rdf.children_named(NS_RDF, "Description") {
            for attribute in &description.attributes {
                let Some(namespace) = attribute.namespace.as_deref() else {
                    continue;
                };
                record(
                    &mut packet,
                    &mut pdfa,
                    namespace,
                    &attribute.local,
                    vec![attribute.value.clone()],
                );
            }
            for property in &description.children {
                let Some(namespace) = property.namespace.as_deref() else {
                    continue;
                };
                let values = match Field::from_property(namespace, &property.local) {
                    Some(Field::Title | Field::Subject) => alternative(property).map(|v| vec![v]),
                    Some(Field::Author) => sequence(property),
                    _ => property.simple_text().map(|v| vec![v]),
                };
                if let Some(values) = values {
                    record(&mut packet, &mut pdfa, namespace, &property.local, values);
                }
            }
        }
    }
    packet.pdfa = pdfa_id(&pdfa);
    Some(packet)
}

/// Keeps the first value found for each field and PDF/A property. An empty value is no value, so a later
/// one is still kept.
fn record(
    packet: &mut OldPacket,
    pdfa: &mut BTreeMap<String, String>,
    namespace: &str,
    local: &str,
    values: Vec<String>,
) {
    let mut values = values.into_iter().filter(|value| !value.trim().is_empty());
    if let Some(field) = Field::from_property(namespace, local) {
        let values: Vec<String> = values.filter(|value| xml_safe(value)).collect();
        if !values.is_empty() {
            packet.fields.entry(field).or_insert(values);
        }
    } else if namespace == NS_PDFAID {
        if let Some(value) = values.next() {
            pdfa.entry(local.to_owned()).or_insert(value);
        }
    } else if namespace == NS_PDFUAID && local == "part" {
        packet.pdfua = true;
    }
}

fn pdfa_id(found: &BTreeMap<String, String>) -> Option<PdfaId> {
    let text = |name: &str| found.get(name).map(|value| value.trim().to_owned());
    let part = text("part").filter(|part| matches!(part.as_str(), "1" | "2" | "3" | "4"))?;
    let conformance =
        text("conformance").filter(|c| c.len() == 1 && c.bytes().all(|b| b.is_ascii_alphabetic()));
    let amendment = text("amd").filter(|a| {
        (1..=32).contains(&a.len())
            && a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b":._- ".contains(&b))
    });
    let revision = text("rev").filter(|r| r.len() == 4 && r.bytes().all(|b| b.is_ascii_digit()));
    Some(PdfaId {
        part,
        conformance,
        amendment,
        revision,
    })
}

/// The packet Edit writes: each field with a value, and the PDF/A identification when the old packet
/// had one. `None` when there is nothing to write. Values that XML cannot hold are left out.
pub fn packet(fields: &BTreeMap<Field, Vec<String>>, pdfa: Option<&PdfaId>) -> Option<Vec<u8>> {
    let mut body = String::new();
    let mut namespaces: BTreeMap<&str, &str> = BTreeMap::new();
    for (field, values) in fields {
        let values: Vec<&String> = values.iter().filter(|v| xml_safe(v)).collect();
        if values.is_empty() {
            continue;
        }
        let (namespace, prefix, local) = field.property();
        namespaces.insert(prefix, namespace);
        let name = format!("{prefix}:{local}");
        match field {
            Field::Title | Field::Subject => body.push_str(&format!(
                "   <{name}><rdf:Alt><rdf:li xml:lang=\"x-default\">{}</rdf:li></rdf:Alt></{name}>\n",
                escape(values[0])
            )),
            Field::Author => {
                body.push_str(&format!("   <{name}><rdf:Seq>"));
                for value in values {
                    body.push_str(&format!("<rdf:li>{}</rdf:li>", escape(value)));
                }
                body.push_str(&format!("</rdf:Seq></{name}>\n"));
            }
            _ => body.push_str(&format!("   <{name}>{}</{name}>\n", escape(values[0]))),
        }
    }
    if let Some(id) = pdfa {
        namespaces.insert("pdfaid", NS_PDFAID);
        let properties = [
            ("part", Some(&id.part)),
            ("conformance", id.conformance.as_ref()),
            ("amd", id.amendment.as_ref()),
            ("rev", id.revision.as_ref()),
        ];
        for (local, value) in properties {
            if let Some(value) = value {
                body.push_str(&format!(
                    "   <pdfaid:{local}>{}</pdfaid:{local}>\n",
                    escape(value)
                ));
            }
        }
    }
    if body.is_empty() {
        return None;
    }
    let declarations: String = namespaces
        .iter()
        .map(|(prefix, namespace)| format!("\n    xmlns:{prefix}=\"{namespace}\""))
        .collect();
    Some(
        format!(
            "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
             <x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n \
             <rdf:RDF xmlns:rdf=\"{NS_RDF}\">\n  \
             <rdf:Description rdf:about=\"\"{declarations}>\n\
             {body}  \
             </rdf:Description>\n \
             </rdf:RDF>\n\
             </x:xmpmeta>\n\
             <?xpacket end=\"w\"?>"
        )
        .into_bytes(),
    )
}

/// Whether XML 1.0 can hold `text`: no control characters other than tab, line feed and carriage return,
/// and neither U+FFFE nor U+FFFF.
pub fn xml_safe(text: &str) -> bool {
    text.chars().all(|c| {
        !(c < ' ' && !matches!(c, '\t' | '\n' | '\r') || c == '\u{FFFE}' || c == '\u{FFFF}')
    })
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            // A parser turns a literal carriage return into a line feed.
            '\r' => out.push_str("&#xD;"),
            _ => out.push(c),
        }
    }
    out
}

/// A user's date as a PDF date: `D:YYYYMMDDHHmmSS` followed by `Z` for an instant, `+HH'mm'` for a time
/// with an offset, and nothing for a time whose zone is not known. Fractions of a second are dropped.
pub fn pdf_date(time: TypedTime) -> Result<String, AppError> {
    let (year, month, day, hour, minute, second, zone) = match time {
        TypedTime::Instant { secs, .. } => {
            let (year, month, day, hour, minute, second) = unix_secs_to_civil(secs);
            (year, month, day, hour, minute, second, "Z".to_owned())
        }
        TypedTime::Local {
            year,
            month,
            day,
            hour,
            minute,
            second,
            ..
        } => (year, month, day, hour, minute, second, String::new()),
        TypedTime::WithOffset {
            year,
            month,
            day,
            hour,
            minute,
            second,
            offset_minutes,
            ..
        } => {
            let sign = if offset_minutes < 0 { '-' } else { '+' };
            let offset = offset_minutes.unsigned_abs();
            if offset >= 24 * 60 {
                return Err(AppError::InvalidTimestamp);
            }
            let zone = format!("{sign}{:02}'{:02}'", offset / 60, offset % 60);
            (year, month, day, hour, minute, second, zone)
        }
    };
    if !(0..=9999).contains(&year)
        || civil_to_unix_secs(year, month, day, hour, minute, second).is_none()
    {
        return Err(AppError::InvalidTimestamp);
    }
    Ok(format!(
        "D:{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}{zone}"
    ))
}

/// A PDF date (`D:YYYYMMDDHHmmSSOHH'mm'`, every part after the year optional, the `D:` too) in XMP's form,
/// or `None` when the text is not a PDF date. A missing minute is the PDF default, `00`; a time zone is
/// written only with a time.
pub fn xmp_date(pdf: &str) -> Option<String> {
    let text = pdf.strip_prefix("D:").unwrap_or(pdf);
    let bytes = text.as_bytes();
    let two = |at: usize| -> Option<u8> {
        let pair = bytes.get(at..at + 2)?;
        pair.iter()
            .all(u8::is_ascii_digit)
            .then(|| (pair[0] - b'0') * 10 + (pair[1] - b'0'))
    };
    let year_digits = bytes.get(..4)?;
    if !year_digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let year: i32 = text[..4].parse().ok()?;
    let mut at = 4;
    let mut parts = [None::<u8>; 5];
    for part in &mut parts {
        match two(at) {
            Some(value) => {
                *part = Some(value);
                at += 2;
            }
            None => break,
        }
    }
    let [month, day, hour, minute, second] = parts;
    let mut zone = None;
    match bytes.get(at) {
        None => {}
        Some(b'Z') => {
            at += 1;
            // Some writers add `00'00'` after `Z`.
            let rest = &text[at..];
            if !matches!(rest, "" | "00'00'" | "00'00" | "00") {
                return None;
            }
            at = bytes.len();
            zone = Some("Z".to_owned());
        }
        Some(sign @ (b'+' | b'-')) => {
            let hours = two(at + 1)?;
            at += 3;
            if bytes.get(at) == Some(&b'\'') {
                at += 1;
            }
            let minutes = match two(at) {
                Some(minutes) => {
                    at += 2;
                    minutes
                }
                None => 0,
            };
            if bytes.get(at) == Some(&b'\'') {
                at += 1;
            }
            if hours > 23 || minutes > 59 {
                return None;
            }
            zone = Some(format!("{}{hours:02}:{minutes:02}", char::from(*sign)));
        }
        Some(_) => return None,
    }
    if at != bytes.len()
        || hour.is_some_and(|h| h > 23)
        || minute.is_some_and(|m| m > 59)
        || second.is_some_and(|s| s > 59)
        || civil_to_unix_secs(year, month.unwrap_or(1), day.unwrap_or(1), 0, 0, 0).is_none()
    {
        return None;
    }
    let mut out = format!("{year:04}");
    let Some(month) = month else {
        return Some(out);
    };
    out.push_str(&format!("-{month:02}"));
    let Some(day) = day else {
        return Some(out);
    };
    out.push_str(&format!("-{day:02}"));
    let Some(hour) = hour else {
        return Some(out);
    };
    out.push_str(&format!("T{hour:02}:{:02}", minute.unwrap_or(0)));
    if let Some(second) = second {
        out.push_str(&format!(":{second:02}"));
    }
    if let Some(zone) = zone {
        out.push_str(&zone);
    }
    Some(out)
}

// ---------------------------------------------------------------------------------------------------
// A small element tree of the old packet
// ---------------------------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Element {
    namespace: Option<String>,
    local: String,
    attributes: Vec<Attribute>,
    children: Vec<Element>,
    text: String,
}

#[derive(Debug)]
struct Attribute {
    namespace: Option<String>,
    local: String,
    value: String,
}

impl Element {
    fn is(&self, namespace: &str, local: &str) -> bool {
        self.namespace.as_deref() == Some(namespace) && self.local == local
    }

    fn children_named<'a>(
        &'a self,
        namespace: &'a str,
        local: &'a str,
    ) -> impl Iterator<Item = &'a Element> {
        self.children
            .iter()
            .filter(move |child| child.is(namespace, local))
    }

    /// Every element named so, at any depth, outermost first (not looking inside a match).
    fn descendants<'a>(&'a self, namespace: &str, local: &str) -> Vec<&'a Element> {
        let mut found = Vec::new();
        let mut pending: Vec<&Element> = self.children.iter().rev().collect();
        while let Some(element) = pending.pop() {
            if element.is(namespace, local) {
                found.push(element);
            } else {
                pending.extend(element.children.iter().rev());
            }
        }
        found
    }

    /// The text of a property that holds a simple value (no child elements).
    fn simple_text(&self) -> Option<String> {
        self.children.is_empty().then(|| self.text.clone())
    }

    fn attribute(&self, namespace: &str, local: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|a| a.namespace.as_deref() == Some(namespace) && a.local == local)
            .map(|a| a.value.as_str())
    }
}

/// The text of a language alternative (`rdf:Alt`): its `x-default` item, or else its first item that holds
/// text.
fn alternative(property: &Element) -> Option<String> {
    let list = property.children_named(NS_RDF, "Alt").next()?;
    let text = |item: &Element| item.simple_text().filter(|t| !t.trim().is_empty());
    list.children_named(NS_RDF, "li")
        .filter(|item| item.attribute(NS_XML, "lang") == Some("x-default"))
        .find_map(text)
        .or_else(|| list.children_named(NS_RDF, "li").find_map(text))
}

/// The items of an ordered or unordered list (`rdf:Seq`, `rdf:Bag`).
fn sequence(property: &Element) -> Option<Vec<String>> {
    let list = property
        .children
        .iter()
        .find(|child| child.is(NS_RDF, "Seq") || child.is(NS_RDF, "Bag"))?;
    let items: Vec<String> = list
        .children_named(NS_RDF, "li")
        .filter_map(Element::simple_text)
        .collect();
    (!items.is_empty()).then_some(items)
}

fn bound(result: &ResolveResult<'_>) -> Option<String> {
    match result {
        ResolveResult::Bound(namespace) => Some(namespace.as_ref().to_owned()),
        ResolveResult::Unbound | ResolveResult::Unknown(_) => None,
    }
}

fn parse_tree(xml: &[u8]) -> Option<Element> {
    let mut reader = NsReader::from_reader(xml);
    reader.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    let mut stack = vec![Element::default()];
    let mut count = 0usize;
    loop {
        buf.clear();
        let (namespace, event) = reader.read_resolved_event_into(&mut buf).ok()?;
        let namespace = bound(&namespace);
        match event {
            Event::Start(ref start) | Event::Empty(ref start) => {
                count += 1;
                if count > MAX_ELEMENTS {
                    return None;
                }
                let element = Element {
                    namespace,
                    local: start.local_name().as_ref().to_owned(),
                    attributes: attributes(&reader, start)?,
                    ..Element::default()
                };
                if matches!(event, Event::Start(_)) {
                    stack.push(element);
                } else {
                    stack.last_mut()?.children.push(element);
                }
            }
            Event::End(_) => {
                let done = stack.pop()?;
                stack.last_mut()?.children.push(done);
            }
            // Line ends as an XML 1.0 reader sees them: CR LF and a lone CR become LF.
            Event::Text(text) => stack.last_mut()?.text.push_str(&text.xml10_content()),
            Event::CData(data) => stack.last_mut()?.text.push_str(&data.xml10_content()),
            Event::GeneralRef(reference) => {
                let c = match reference.resolve_char_ref().ok()? {
                    Some(c) => c,
                    None => match reference.as_ref() {
                        "amp" => '&',
                        "lt" => '<',
                        "gt" => '>',
                        "quot" => '"',
                        "apos" => '\'',
                        _ => return None,
                    },
                };
                stack.last_mut()?.text.push(c);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let root = stack.pop()?;
    stack.is_empty().then_some(root)
}

fn attributes(reader: &NsReader<&[u8]>, start: &BytesStart<'_>) -> Option<Vec<Attribute>> {
    let mut found = Vec::new();
    for attribute in start.attributes() {
        let attribute = attribute.ok()?;
        let (namespace, local) = reader.resolver().resolve_attribute(attribute.key);
        let namespace = bound(&namespace)
            .or_else(|| (attribute.key.as_ref() == "xml:lang").then(|| NS_XML.to_owned()));
        found.push(Attribute {
            namespace,
            local: local.as_ref().to_owned(),
            value: attribute
                .normalized_value(XmlVersion::Explicit1_0)
                .ok()?
                .into_owned(),
        });
    }
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(pairs: &[(Field, &[&str])]) -> BTreeMap<Field, Vec<String>> {
        pairs
            .iter()
            .map(|(field, values)| (*field, values.iter().map(|v| (*v).to_owned()).collect()))
            .collect()
    }

    #[test]
    fn writes_a_packet_that_reads_back_the_same() {
        let written = fields(&[
            (Field::Title, &["\u{0422}\u{0435}\u{0441}\u{0442} & <more>"]),
            (Field::Author, &["Jane Example", "Second Example"]),
            (Field::Subject, &["Line one\r\nline two"]),
            (Field::Keywords, &["one, two"]),
            (Field::Creator, &["Fictional Editor"]),
            (Field::Producer, &["Fictional Writer 1.0"]),
            (Field::CreationDate, &["2020-01-01T12:00:00Z"]),
            (Field::ModDate, &["2021-06-30T08:15:00+02:00"]),
            (Field::Trapped, &["False"]),
        ]);
        let id = PdfaId {
            part: "2".to_owned(),
            conformance: Some("B".to_owned()),
            ..PdfaId::default()
        };
        let bytes = packet(&written, Some(&id)).unwrap();
        let text = String::from_utf8(bytes.clone()).unwrap();
        assert!(text.starts_with("<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>"));
        assert!(text.ends_with("<?xpacket end=\"w\"?>"));
        assert!(text.contains("&amp; &lt;more&gt;"));
        let read = read_packet(&bytes).unwrap();
        assert_eq!(read.fields, written);
        assert_eq!(read.pdfa, Some(id));
        assert!(!read.pdfua);
    }

    #[test]
    fn writes_nothing_without_values() {
        assert_eq!(packet(&BTreeMap::new(), None), None);
        // A value XML cannot hold is left out.
        assert_eq!(
            packet(&fields(&[(Field::Title, &["bell \u{7}"])]), None),
            None
        );
    }

    #[test]
    fn reads_attribute_forms_other_prefixes_and_language_alternatives() {
        let xml = r#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/"><r:RDF xmlns:r="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <r:Description r:about="" xmlns:p="http://ns.adobe.com/pdf/1.3/" xmlns:a="http://www.aiim.org/pdfa/ns/id/"
   xmlns:u="http://www.aiim.org/pdfua/ns/id/" p:Producer="Attr &amp; Co" a:part=" 3 " a:conformance="U" u:part="1"/>
 <r:Description r:about="" xmlns:d="http://purl.org/dc/elements/1.1/" xmlns:m="http://ns.adobe.com/xap/1.0/mm/">
  <d:title><r:Alt><r:li xml:lang="de">Titel</r:li><r:li xml:lang="x-default">Title<![CDATA[ <cdata>]]></r:li></r:Alt></d:title>
  <d:creator><r:Bag><r:li>One</r:li><r:li>Two &#x416;</r:li></r:Bag></d:creator>
  <m:History><r:Seq><r:li r:parseType="Resource"/></r:Seq></m:History>
 </r:Description>
</r:RDF></x:xmpmeta><?xpacket end="r"?>"#;
        let read = read_packet(xml.as_bytes()).unwrap();
        assert_eq!(
            read.fields,
            fields(&[
                (Field::Title, &["Title <cdata>"]),
                (Field::Author, &["One", "Two \u{416}"]),
                (Field::Producer, &["Attr & Co"]),
            ])
        );
        assert_eq!(
            read.pdfa,
            Some(PdfaId {
                part: "3".to_owned(),
                conformance: Some("U".to_owned()),
                ..PdfaId::default()
            })
        );
        assert!(read.pdfua);
    }

    #[test]
    fn skips_empty_values_and_reads_line_ends_as_xml_does() {
        let xml = "<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\
            <rdf:Description xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\" \
              pdf:Producer=\" \" pdfaid:part=\"\"/>\
            <rdf:Description xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
              xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\" pdfaid:part=\"2\">\
             <pdf:Producer>Real Producer</pdf:Producer>\
             <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\"><b>nested</b></rdf:li>\
               <rdf:li xml:lang=\"fr\"></rdf:li><rdf:li xml:lang=\"en\">English</rdf:li></rdf:Alt></dc:title>\
             <dc:description><rdf:Alt><rdf:li xml:lang=\"x-default\">line one\r\nline two\rthree<![CDATA[\r\nfour]]></rdf:li></rdf:Alt></dc:description>\
             <dc:creator><rdf:Seq><rdf:li></rdf:li><rdf:li>Only Author</rdf:li></rdf:Seq></dc:creator>\
            </rdf:Description></rdf:RDF>";
        let read = read_packet(xml.as_bytes()).unwrap();
        assert_eq!(
            read.fields,
            fields(&[
                (Field::Title, &["English"]),
                (Field::Author, &["Only Author"]),
                (Field::Subject, &["line one\nline two\nthree\nfour"]),
                (Field::Producer, &["Real Producer"]),
            ])
        );
        assert_eq!(read.pdfa.map(|id| id.part), Some("2".to_owned()));
    }

    #[test]
    fn refuses_packets_it_cannot_read_safely() {
        let doctype = r#"<!DOCTYPE x [<!ENTITY a "b">]><x:xmpmeta xmlns:x="adobe:ns:meta/"/>"#;
        assert_eq!(read_packet(doctype.as_bytes()), None);
        assert_eq!(read_packet(b"<x:xmpmeta xmlns:x='adobe:ns:meta/'>"), None);
        assert_eq!(read_packet(b"\xff\xfe\x00"), None);
        // An undefined entity.
        assert_eq!(read_packet(b"<a>&custom;</a>"), None);
        // A PDF/A part outside 1-4 is no identification.
        let odd = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:pdfaid="http://www.aiim.org/pdfa/ns/id/" pdfaid:part="9"/></rdf:RDF>"#;
        assert_eq!(read_packet(odd.as_bytes()).unwrap().pdfa, None);
    }

    #[test]
    fn converts_pdf_dates_to_xmp_dates() {
        for (pdf, xmp) in [
            ("D:2020", Some("2020")),
            ("D:202006", Some("2020-06")),
            ("D:20200630", Some("2020-06-30")),
            ("D:2020063008", Some("2020-06-30T08:00")),
            ("D:202006300815", Some("2020-06-30T08:15")),
            ("D:20200630081530", Some("2020-06-30T08:15:30")),
            ("D:20200630081530Z", Some("2020-06-30T08:15:30Z")),
            ("D:20200630081530Z00'00'", Some("2020-06-30T08:15:30Z")),
            ("D:20200630081530+02'00'", Some("2020-06-30T08:15:30+02:00")),
            ("D:20200630081530-05'30", Some("2020-06-30T08:15:30-05:30")),
            ("D:20200630081530+02", Some("2020-06-30T08:15:30+02:00")),
            ("20200630081530Z", Some("2020-06-30T08:15:30Z")),
            ("D:20200630Z", Some("2020-06-30")),
            ("D:20200231", None),
            ("D:20201301", None),
            ("D:2020063025", None),
            ("D:20200630081530X", None),
            ("D:20200630081530+24'00'", None),
            ("D:2020063008153", None),
            ("yesterday", None),
            ("D:\u{0416}020", None),
            ("", None),
        ] {
            assert_eq!(xmp_date(pdf).as_deref(), xmp, "{pdf}");
        }
    }

    #[test]
    fn writes_user_dates_as_pdf_dates() {
        let instant = TypedTime::parse_iso("2020-06-30T08:15:30.75Z").unwrap();
        assert_eq!(pdf_date(instant).unwrap(), "D:20200630081530Z");
        let offset = TypedTime::parse_iso("2020-06-30T08:15:30-05:30").unwrap();
        assert_eq!(pdf_date(offset).unwrap(), "D:20200630081530-05'30'");
        let local = TypedTime::Local {
            year: 2020,
            month: 6,
            day: 30,
            hour: 8,
            minute: 15,
            second: 30,
            nanos: 0,
        };
        assert_eq!(pdf_date(local).unwrap(), "D:20200630081530");
        let far = TypedTime::Local {
            year: 12_000,
            month: 6,
            day: 30,
            hour: 8,
            minute: 15,
            second: 30,
            nanos: 0,
        };
        assert_eq!(pdf_date(far), Err(AppError::InvalidTimestamp));
        // Each written date reads back as the same XMP date.
        for time in [instant, offset, local] {
            assert!(xmp_date(&pdf_date(time).unwrap()).is_some());
        }
    }

    #[test]
    fn knows_which_text_xml_can_hold() {
        assert!(xml_safe("tab\tline\nreturn\r \u{0416} \u{1F600}"));
        assert!(!xml_safe("nul\0"));
        assert!(!xml_safe("\u{FFFE}"));
        assert!(!xml_safe("\u{1B}[0m"));
    }
}
