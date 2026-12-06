//! qpdf's JSON (version 2), as the PDF engine reads it and writes edits back (`--update-from-json`).
//!
//! Every value that is not a dictionary or an array is kept as its exact JSON text ([`RawValue`]), so a
//! number such as `612.50` goes back to qpdf as `612.50`: nothing is ever converted through `f64`
//! (PLAN §5.2). PDF values appear in qpdf's JSON as:
//!
//! - names: `"/Name"`; indirect references: `"12 0 R"`;
//! - strings: `"u:text"` (text qpdf could decode) or `"b:0a1b..."` (bytes as hex);
//! - numbers, `true`, `false` and `null` as JSON values;
//! - each object as `"obj:N G R": {"value": ...}` or `{"stream": {"dict": {...}}}` (no stream data is
//!   requested), and the trailer as `"trailer": {"value": {...}}`.

use std::collections::BTreeMap;

use serde::ser::{SerializeMap, SerializeSeq, SerializeTuple};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::value::RawValue;

/// Deepest dictionary/array nesting the engine reads. Real documents stay far below this; a deeper one is
/// refused rather than risk a stack overflow, or time spent re-scanning nested text, on a hostile file.
const MAX_DEPTH: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum JsonError {
    #[error("qpdf's JSON could not be read")]
    Malformed(#[from] serde_json::Error),
    #[error("qpdf's JSON has an unexpected shape")]
    Unexpected,
    #[error("the PDF nests values too deeply")]
    TooDeep,
}

/// One PDF as qpdf's JSON describes it (`--json=2 --json-key=encrypt --json-key=pages --json-key=qpdf
/// --json-stream-data=none`).
pub struct PdfJson {
    /// qpdf's header object (`qpdf[0]`), passed back unchanged in an update.
    pub header: Box<RawValue>,
    pub pdf_version: String,
    pub max_object_id: u64,
    pub encrypted: bool,
    pub page_count: usize,
    /// Each page's object (`"N G R"`), in page order, as qpdf lists them.
    pub page_objects: Vec<String>,
    /// Every object by its key (`"obj:N G R"` or `"trailer"`), as exact JSON text.
    pub objects: BTreeMap<String, Box<RawValue>>,
}

#[derive(Deserialize)]
struct RawDocument {
    version: u32,
    encrypt: RawEncrypt,
    pages: Vec<RawPage>,
    qpdf: (Box<RawValue>, BTreeMap<String, Box<RawValue>>),
}

#[derive(Deserialize)]
struct RawPage {
    #[serde(default)]
    object: Option<String>,
}

#[derive(Deserialize)]
struct RawEncrypt {
    encrypted: bool,
}

#[derive(Deserialize)]
struct RawHeader {
    jsonversion: u32,
    pdfversion: String,
    maxobjectid: u64,
}

impl PdfJson {
    pub fn parse(bytes: &[u8]) -> Result<Self, JsonError> {
        let document: RawDocument = serde_json::from_slice(bytes)?;
        let (header, objects) = document.qpdf;
        let parsed: RawHeader = serde_json::from_str(header.get())?;
        if document.version != 2 || parsed.jsonversion != 2 || !objects.contains_key("trailer") {
            return Err(JsonError::Unexpected);
        }
        Ok(Self {
            header,
            pdf_version: parsed.pdfversion,
            max_object_id: parsed.maxobjectid,
            encrypted: document.encrypt.encrypted,
            page_count: document.pages.len(),
            page_objects: document
                .pages
                .into_iter()
                .filter_map(|page| page.object.filter(|object| is_reference(object)))
                .collect(),
            objects,
        })
    }

    /// The object an indirect reference (`"N G R"`) points to, if the file has it.
    pub fn object(&self, reference: &str) -> Option<Result<PdfObject, JsonError>> {
        if !is_reference(reference) {
            return None;
        }
        self.objects
            .get(&format!("obj:{reference}"))
            .map(|raw| PdfObject::parse(raw))
    }

    pub fn trailer(&self) -> Result<PdfObject, JsonError> {
        let raw = self.objects.get("trailer").ok_or(JsonError::Unexpected)?;
        PdfObject::parse(raw)
    }

    /// The document catalog (`/Root`), when the trailer points to one.
    pub fn catalog(&self) -> Result<Option<PdfObject>, JsonError> {
        let trailer = self.trailer()?;
        let Some(root) = trailer
            .dict()
            .and_then(|d| d.get("/Root"))
            .and_then(Node::as_text)
        else {
            return Ok(None);
        };
        self.object(&root).transpose()
    }

    /// `value`, or what it points to when it is an indirect reference (one level, as PDF allows).
    pub fn resolve(&self, value: &Node) -> Result<Option<Node>, JsonError> {
        match value.as_text() {
            Some(text) if is_reference(&text) => match self.object(&text).transpose()? {
                Some(PdfObject::Value(node))
                | Some(PdfObject::Stream { dict: node })
                | Some(PdfObject::StreamData { dict: node, .. }) => Ok(Some(node)),
                None => Ok(None),
            },
            _ => Ok(Some(value.clone())),
        }
    }
}

/// Every indirect reference in an object's JSON text, in order: each JSON string of the form `"N G R"`.
/// qpdf writes PDF strings with a `u:` or `b:` prefix and names with a slash, so nothing else matches.
/// This reads the text without parsing it, so it is cheap enough to run over every object.
pub fn references(raw: &str) -> Vec<&str> {
    let bytes = raw.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'"' {
            at += 1;
            continue;
        }
        let start = at + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'"' {
            end += if bytes[end] == b'\\' { 2 } else { 1 };
        }
        let end = end.min(bytes.len());
        if let Some(text) = raw.get(start..end)
            && is_reference(text)
        {
            found.push(text);
        }
        at = end + 1;
    }
    found
}

/// Whether `text` has the form of an indirect reference: `N G R`.
pub fn is_reference(text: &str) -> bool {
    let mut parts = text.split(' ');
    let number = |part: Option<&str>| {
        part.is_some_and(|p| {
            !p.is_empty() && p.len() <= 10 && p.bytes().all(|b| b.is_ascii_digit())
        })
    };
    number(parts.next())
        && number(parts.next())
        && parts.next() == Some("R")
        && parts.next().is_none()
}

/// A PDF value: dictionaries and arrays are opened up, everything else stays exact JSON text.
#[derive(Clone, Debug)]
pub enum Node {
    Dict(BTreeMap<String, Node>),
    Array(Vec<Node>),
    Leaf(Box<RawValue>),
}

impl Node {
    pub fn parse(raw: &RawValue) -> Result<Self, JsonError> {
        Self::parse_at(raw, 0)
    }

    /// Each level borrows its children's text from the parent's (no copy per level); only leaves are
    /// copied, so memory stays close to the object's own size however deep it nests.
    fn parse_at(raw: &RawValue, depth: usize) -> Result<Self, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError::TooDeep);
        }
        match raw.get().trim_start().as_bytes().first() {
            Some(b'{') => {
                let entries: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get())?;
                let mut dict = BTreeMap::new();
                for (key, value) in entries {
                    dict.insert(key, Self::parse_at(value, depth + 1)?);
                }
                Ok(Self::Dict(dict))
            }
            Some(b'[') => {
                let items: Vec<&RawValue> = serde_json::from_str(raw.get())?;
                items
                    .into_iter()
                    .map(|item| Self::parse_at(item, depth + 1))
                    .collect::<Result<Vec<_>, _>>()
                    .map(Self::Array)
            }
            _ => Ok(Self::Leaf(raw.to_owned())),
        }
    }

    /// A JSON string leaf (as qpdf wrote it: a name, a reference, `u:` text or `b:` hex).
    pub fn string(text: &str) -> Result<Self, JsonError> {
        Ok(Self::Leaf(RawValue::from_string(serde_json::to_string(
            text,
        )?)?))
    }

    /// The JSON `null` (an emptied object, when it replaces one in an update).
    pub fn null() -> Result<Self, JsonError> {
        Ok(Self::Leaf(RawValue::from_string("null".to_owned())?))
    }

    /// A number leaf from its exact text.
    pub fn number(text: &str) -> Result<Self, JsonError> {
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(JsonError::Unexpected);
        }
        Ok(Self::Leaf(RawValue::from_string(text.to_owned())?))
    }

    pub fn as_dict(&self) -> Option<&BTreeMap<String, Node>> {
        match self {
            Self::Dict(dict) => Some(dict),
            _ => None,
        }
    }

    pub fn as_dict_mut(&mut self) -> Option<&mut BTreeMap<String, Node>> {
        match self {
            Self::Dict(dict) => Some(dict),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Node]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The decoded JSON string of a leaf, or `None` for anything else.
    pub fn as_text(&self) -> Option<String> {
        match self {
            Self::Leaf(raw) if raw.get().starts_with('"') => serde_json::from_str(raw.get()).ok(),
            _ => None,
        }
    }

    /// The exact JSON text of a leaf.
    pub fn raw_text(&self) -> Option<&str> {
        match self {
            Self::Leaf(raw) => Some(raw.get()),
            _ => None,
        }
    }

    /// Whether this is the PDF name `name` (given with its slash).
    pub fn is_name(&self, name: &str) -> bool {
        self.as_text().is_some_and(|text| text == name)
    }

    /// Removes every entry for which `remove(dictionary, key)` holds from this dictionary and from every
    /// dictionary nested inside it (each dictionary is judged as it was, before any of its entries went);
    /// returns how many were removed.
    pub fn remove_entries(
        &mut self,
        remove: &impl Fn(&BTreeMap<String, Node>, &str) -> bool,
    ) -> usize {
        match self {
            Self::Dict(dict) => {
                let doomed: Vec<String> = dict
                    .keys()
                    .filter(|key| remove(dict, key))
                    .cloned()
                    .collect();
                for key in &doomed {
                    dict.remove(key);
                }
                let mut removed = doomed.len();
                for value in dict.values_mut() {
                    removed += value.remove_entries(remove);
                }
                removed
            }
            Self::Array(items) => items
                .iter_mut()
                .map(|item| item.remove_entries(remove))
                .sum(),
            Self::Leaf(_) => 0,
        }
    }

    /// Calls `visit` for this dictionary and every dictionary nested inside it.
    pub fn for_each_dict<'a>(&'a self, visit: &mut impl FnMut(&'a BTreeMap<String, Node>)) {
        match self {
            Self::Dict(dict) => {
                visit(dict);
                for value in dict.values() {
                    value.for_each_dict(visit);
                }
            }
            Self::Array(items) => {
                for item in items {
                    item.for_each_dict(visit);
                }
            }
            Self::Leaf(_) => {}
        }
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Dict(dict) => {
                let mut map = serializer.serialize_map(Some(dict.len()))?;
                for (key, value) in dict {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Leaf(raw) => raw.serialize(serializer),
        }
    }
}

/// One object of the file: a plain value, or a stream (only its dictionary is read or replaced; qpdf
/// keeps a stream's data when an update gives only the dictionary).
#[derive(Clone, Debug)]
pub enum PdfObject {
    Value(Node),
    Stream {
        dict: Node,
    },
    /// A stream an update gives new data: its dictionary (which must describe `data` as it is, so no
    /// `/Filter` for plain bytes) and the bytes. qpdf sets `/Length` itself. Never read from qpdf's JSON.
    StreamData {
        dict: Node,
        data: Vec<u8>,
    },
}

#[derive(Deserialize)]
struct RawObject {
    value: Option<Box<RawValue>>,
    stream: Option<RawStream>,
}

#[derive(Deserialize)]
struct RawStream {
    dict: Box<RawValue>,
}

impl PdfObject {
    pub fn parse(raw: &RawValue) -> Result<Self, JsonError> {
        let object: RawObject = serde_json::from_str(raw.get())?;
        match (object.stream, object.value) {
            (Some(stream), _) => Ok(Self::Stream {
                dict: Node::parse(&stream.dict)?,
            }),
            (None, Some(value)) => Ok(Self::Value(Node::parse(&value)?)),
            (None, None) => Ok(Self::Value(Node::null()?)),
        }
    }

    /// The object's dictionary: its value when that is a dictionary, or its stream dictionary.
    pub fn dict(&self) -> Option<&BTreeMap<String, Node>> {
        self.node().as_dict()
    }

    pub fn node(&self) -> &Node {
        match self {
            Self::Value(node)
            | Self::Stream { dict: node }
            | Self::StreamData { dict: node, .. } => node,
        }
    }

    pub fn node_mut(&mut self) -> &mut Node {
        match self {
            Self::Value(node)
            | Self::Stream { dict: node }
            | Self::StreamData { dict: node, .. } => node,
        }
    }

    pub fn is_stream(&self) -> bool {
        !matches!(self, Self::Value(_))
    }
}

impl Serialize for PdfObject {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct StreamBody<'a>(&'a Node, Option<&'a [u8]>);
        impl Serialize for StreamBody<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(None)?;
                map.serialize_entry("dict", self.0)?;
                if let Some(data) = self.1 {
                    map.serialize_entry("data", &base64(data))?;
                }
                map.end()
            }
        }
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::Value(node) => map.serialize_entry("value", node)?,
            Self::Stream { dict } => map.serialize_entry("stream", &StreamBody(dict, None))?,
            Self::StreamData { dict, data } => {
                map.serialize_entry("stream", &StreamBody(dict, Some(data)))?;
            }
        }
        map.end()
    }
}

/// Standard base64 with padding (RFC 4648), the form qpdf's JSON takes stream data in.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, &b)| acc | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(
                    ALPHABET[((triple >> (18 - 6 * i)) & 0x3F) as usize],
                ));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Bytes from standard base64 with padding (RFC 4648), the form qpdf's JSON gives stream data in; white
/// space is skipped. `None` for text that is not such base64.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let sextet = |c: u8| -> Option<u32> {
        Some(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    };
    // Copied only when there is white space to leave out (qpdf writes none).
    let filtered: Vec<u8>;
    let bytes: &[u8] = if text.bytes().any(|byte| byte.is_ascii_whitespace()) {
        filtered = text
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .collect();
        &filtered
    } else {
        text.as_bytes()
    };
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = (index + 1) * 4 == bytes.len();
        let padding = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if padding > 2 || (padding > 0 && !last) {
            return None;
        }
        let mut triple = 0u32;
        for &c in &chunk[..4 - padding] {
            triple = (triple << 6) | sextet(c)?;
        }
        triple <<= 6 * padding as u32;
        let decoded = [(triple >> 16) as u8, (triple >> 8) as u8, triple as u8];
        out.extend_from_slice(&decoded[..3 - padding]);
    }
    Some(out)
}

/// Builds the document qpdf's `--update-from-json` takes: the header of the JSON it was read from, and the
/// objects to replace, each replaced whole.
pub fn update_document(
    header: &RawValue,
    replacements: &BTreeMap<String, PdfObject>,
) -> Result<Vec<u8>, JsonError> {
    struct Body<'a>(&'a RawValue, &'a BTreeMap<String, PdfObject>);
    impl Serialize for Body<'_> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let mut tuple = serializer.serialize_tuple(2)?;
            tuple.serialize_element(self.0)?;
            tuple.serialize_element(self.1)?;
            tuple.end()
        }
    }
    let mut document = BTreeMap::new();
    document.insert("qpdf", Body(header, replacements));
    Ok(serde_json::to_vec(&document)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(text: &str) -> Box<RawValue> {
        RawValue::from_string(text.to_owned()).unwrap()
    }

    #[test]
    fn numbers_keep_their_exact_text() {
        // Keys come back sorted; every number comes back as it was written.
        let text = r#"{"/Big":123456789012345678901234567890,"/MediaBox":[0,0,612.50,792],"/Rotate":0.0000001}"#;
        let node = Node::parse(&raw(text)).unwrap();
        assert_eq!(serde_json::to_string(&node).unwrap(), text);
    }

    #[test]
    fn removes_entries_at_every_depth() {
        let text = r#"{"/Metadata":"5 0 R","/Kids":[{"/Metadata":"6 0 R","/A":1}],"/B":{"/PieceInfo":{}}}"#;
        let mut node = Node::parse(&raw(text)).unwrap();
        let named =
            |_: &BTreeMap<String, Node>, key: &str| ["/Metadata", "/PieceInfo"].contains(&key);
        assert_eq!(node.remove_entries(&named), 3);
        assert_eq!(
            serde_json::to_string(&node).unwrap(),
            r#"{"/B":{},"/Kids":[{"/A":1}]}"#
        );
        // Each dictionary is judged with all its entries: /X goes only where /Y is beside it.
        let text = r#"{"/X":1,"/Y":2,"/Z":{"/X":3}}"#;
        let mut node = Node::parse(&raw(text)).unwrap();
        let beside_y = |dict: &BTreeMap<String, Node>, key: &str| {
            dict.contains_key("/Y") && (key == "/X" || key == "/Y")
        };
        assert_eq!(node.remove_entries(&beside_y), 2);
        assert_eq!(serde_json::to_string(&node).unwrap(), r#"{"/Z":{"/X":3}}"#);
    }

    #[test]
    fn refuses_values_nested_too_deeply() {
        let deep = format!("{}{}", "[".repeat(MAX_DEPTH + 2), "]".repeat(MAX_DEPTH + 2));
        assert!(matches!(Node::parse(&raw(&deep)), Err(JsonError::TooDeep)));
        let fine = format!("{}{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(Node::parse(&raw(&fine)).is_ok());
    }

    #[test]
    fn reads_objects_and_streams_and_writes_them_back() {
        let stream = PdfObject::parse(&raw(r#"{"stream":{"dict":{"/Length":9}}}"#)).unwrap();
        assert!(matches!(stream, PdfObject::Stream { .. }));
        assert_eq!(
            serde_json::to_string(&stream).unwrap(),
            r#"{"stream":{"dict":{"/Length":9}}}"#
        );
        let value = PdfObject::parse(&raw(r#"{"value":"u:text"}"#)).unwrap();
        assert_eq!(value.node().as_text().as_deref(), Some("u:text"));
        let null = PdfObject::parse(&raw(r#"{"value":null}"#)).unwrap();
        assert_eq!(null.node().raw_text(), Some("null"));
    }

    #[test]
    fn finds_references_only_in_reference_strings() {
        let text = r#"{"/A":"1 0 R","/B":["22 3 R","u:4 0 R","/5 0 R"],"/C":"b:6 0 R","/D":"a\"b 7 0 R","/E":{"/F":"8 0 R"}}"#;
        assert_eq!(references(text), ["1 0 R", "22 3 R", "8 0 R"]);
        assert!(references("").is_empty());
        // Unterminated text (never produced by qpdf) is read to its end without panicking.
        assert_eq!(references("\"1 0 R"), ["1 0 R"]);
        assert!(references("\"\\").is_empty());
    }

    #[test]
    fn recognises_references() {
        for good in ["1 0 R", "12345 2 R"] {
            assert!(is_reference(good), "{good}");
        }
        for bad in ["1 0", "1 0 R ", "a 0 R", "1  0 R", "/Name", "u:1 0 R", ""] {
            assert!(!is_reference(bad), "{bad}");
        }
    }

    #[test]
    fn encodes_base64() {
        for (bytes, encoded) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
            (&[0xFF, 0xFE, 0x00, 0x3F], "//4APw=="),
        ] {
            assert_eq!(base64(bytes), encoded);
            assert_eq!(base64_decode(encoded).as_deref(), Some(bytes));
        }
        for bad in ["Zg=", "Zg==Zg==", "Z===", "Zm9v!A==", "Zm=v"] {
            assert_eq!(base64_decode(bad), None, "{bad}");
        }
        let stream = PdfObject::StreamData {
            dict: Node::parse(&raw(r#"{"/Type":"/Metadata"}"#)).unwrap(),
            data: b"<x/>".to_vec(),
        };
        assert_eq!(
            serde_json::to_string(&stream).unwrap(),
            r#"{"stream":{"dict":{"/Type":"/Metadata"},"data":"PHgvPg=="}}"#
        );
    }

    #[test]
    fn builds_an_update_document() {
        let header = raw(r#"{"jsonversion":2,"pdfversion":"1.7","maxobjectid":3}"#);
        let mut replacements = BTreeMap::new();
        replacements.insert(
            "trailer".to_owned(),
            PdfObject::parse(&raw(r#"{"value":{"/Root":"1 0 R","/Size":4}}"#)).unwrap(),
        );
        let bytes = update_document(&header, &replacements).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            r#"{"qpdf":[{"jsonversion":2,"pdfversion":"1.7","maxobjectid":3},{"trailer":{"value":{"/Root":"1 0 R","/Size":4}}}]}"#
        );
    }

    #[test]
    fn parses_qpdf_document_shape() {
        let text = r#"{"version":2,"parameters":{},"pages":[{"object":"3 0 R"}],
            "encrypt":{"encrypted":false},
            "qpdf":[{"jsonversion":2,"pdfversion":"1.6","maxobjectid":3},
                    {"obj:1 0 R":{"value":{"/Type":"/Catalog","/Pages":"2 0 R"}},
                     "trailer":{"value":{"/Root":"1 0 R","/Size":4}}}]}"#;
        let doc = PdfJson::parse(text.as_bytes()).unwrap();
        assert_eq!(doc.pdf_version, "1.6");
        assert_eq!(doc.page_count, 1);
        assert!(!doc.encrypted);
        let catalog = doc.catalog().unwrap().unwrap();
        assert!(catalog.dict().unwrap()["/Type"].is_name("/Catalog"));
        assert!(PdfJson::parse(br#"{"version":1}"#).is_err());
    }
}
