//! ExifTool's JSON read into tags (E7).
//!
//! Every reading uses `-j -l -G:0:1:2:3:4 -a -struct`: JSON, each tag keyed by its family 0, 1, 2 and 3
//! groups and, for a second tag of the same name, its copy number (`-G4`, empty for the first), so
//! duplicates are kept (`-a`) under unique keys. The colon before the first family keeps ExifTool from
//! shortening the key: without it, a group named like the one before it is left out (`File:Other:FileType`
//! for `File:File:Other`) and so is a family 3 group of `Main`, so a key would not say which group is which.
//! Each value is an object holding the printed value (`val`), the number behind it when that differs
//! (`num`) and ExifTool's description (`desc`); structures are kept whole (`-struct`). ExifTool's output is
//! read as bytes and decoded leniently, since a tag can hold any bytes.

use std::fmt;

use serde::Deserialize;
use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;

/// One tag of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    /// Family 0 group: the kind of metadata (`EXIF`, `XMP`, `IPTC`, `QuickTime`, `File`, `Composite`...).
    pub family0: String,
    /// Family 1 group: where in the file (`IFD0`, `GPS`, `XMP-dc`, `Track1`...).
    pub family1: String,
    /// Family 2 group: ExifTool's category (`Author`, `Location`, `Time`, `Camera`, `Device`, `Image`...).
    pub family2: String,
    /// Family 3 group: `Main` for the file itself, `Doc1`, `Doc2`... for an embedded document or, with
    /// `-ee`, a sample of timed metadata.
    pub document: String,
    /// The copy number of a second (third...) tag of the same name, as `-G4` gives it.
    pub copy: Option<u32>,
    pub name: String,
    pub description: String,
    pub value: Value,
    /// The value before ExifTool's print conversion, when it differs.
    pub number: Option<Value>,
}

impl Tag {
    /// The value as text.
    pub fn text(&self) -> String {
        self.value.display()
    }

    /// The number behind the value: `num` when ExifTool gives one, otherwise the value itself.
    pub fn numeric(&self) -> String {
        self.number.as_ref().unwrap_or(&self.value).display()
    }
}

/// A value as ExifTool's JSON writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(String),
    /// Text that has the form of a JSON number, kept as ExifTool wrote it.
    Number(String),
    /// ExifTool writes the words `true` and `false`, in any case, as JSON booleans.
    Bool(bool),
    List(Vec<Value>),
    /// A structure (`-struct`): its fields in ExifTool's order.
    Struct(Vec<(String, Value)>),
    Null,
}

impl Value {
    /// The value as text: a list joined with ", ", a structure as ExifTool prints one (`{Field=Value,...}`).
    pub fn display(&self) -> String {
        match self {
            Self::Text(text) | Self::Number(text) => text.clone(),
            Self::Bool(true) => "true".to_owned(),
            Self::Bool(false) => "false".to_owned(),
            Self::List(items) => items
                .iter()
                .map(Self::display)
                .collect::<Vec<_>>()
                .join(", "),
            Self::Struct(fields) => {
                let inner: Vec<String> = fields
                    .iter()
                    .map(|(name, value)| format!("{name}={}", value.display()))
                    .collect();
                format!("{{{}}}", inner.join(","))
            }
            Self::Null => String::new(),
        }
    }

    /// The items of a list, or the value alone.
    pub fn items(&self) -> Vec<String> {
        match self {
            Self::List(items) => items.iter().map(Self::display).collect(),
            Self::Null => Vec::new(),
            other => vec![other.display()],
        }
    }

    /// Whether this is the text `expected` as ExifTool writes it back: a value that looks like a JSON
    /// number comes back as that number, and `true` or `false` in any case as a boolean.
    pub fn reads_as(&self, expected: &str) -> bool {
        match self {
            Self::Text(text) | Self::Number(text) => text == expected,
            Self::Bool(value) => {
                expected.eq_ignore_ascii_case(if *value { "true" } else { "false" })
            }
            Self::List(items) => matches!(items.as_slice(), [item] if item.reads_as(expected)),
            Self::Struct(_) | Self::Null => false,
        }
    }
}

/// The tags of one file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileTags {
    /// The name ExifTool was given.
    pub source: String,
    pub tags: Vec<Tag>,
}

impl FileTags {
    /// The tags with this family 1 group and name.
    pub fn find<'a>(&'a self, family1: &'a str, name: &'a str) -> impl Iterator<Item = &'a Tag> {
        self.tags
            .iter()
            .filter(move |tag| tag.family1 == family1 && tag.name == name)
    }

    /// The first tag with this family 0 group and name.
    pub fn first_in(&self, family0: &str, name: &str) -> Option<&Tag> {
        self.tags
            .iter()
            .find(|tag| tag.family0 == family0 && tag.name == name)
    }

    /// The first tag with this name in any group.
    pub fn first(&self, name: &str) -> Option<&Tag> {
        self.tags.iter().find(|tag| tag.name == name)
    }

    /// ExifTool's own errors about the file.
    pub fn errors(&self) -> impl Iterator<Item = &Tag> {
        self.tags
            .iter()
            .filter(|tag| tag.family0 == "ExifTool" && tag.name == "Error")
    }

    /// ExifTool's warnings about the file.
    pub fn warnings(&self) -> impl Iterator<Item = &Tag> {
        self.tags
            .iter()
            .filter(|tag| tag.family0 == "ExifTool" && tag.name == "Warning")
    }
}

/// How many lists and structures deep a value is read. ExifTool's structures are a few levels deep; a
/// file can nest its XMP far deeper, and each level is read again from its own text, so the limit also
/// bounds the work and keeps the recursion off the end of a small stack.
const MAX_VALUE_DEPTH: usize = 16;

/// What a list or structure deeper than [`MAX_VALUE_DEPTH`] reads as.
pub const TOO_DEEP: &str = "(nested too deeply to show)";

/// An object's entries in the order the JSON gives them, each value still the JSON text it was written
/// as (borrowed, not copied).
struct Ordered<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Ordered<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedVisitor;
        impl<'de> Visitor<'de> for OrderedVisitor {
            type Value = Ordered<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Ordered<'de>, A::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry::<String, &'de RawValue>()? {
                    entries.push(entry);
                }
                Ok(Ordered(entries))
            }
        }
        deserializer.deserialize_map(OrderedVisitor)
    }
}

/// Reads ExifTool's JSON for one or more files. `None` when it is not the JSON that ExifTool writes.
pub fn parse(stdout: &[u8]) -> Option<Vec<FileTags>> {
    let text = String::from_utf8_lossy(stdout);
    let files: Vec<Ordered> = serde_json::from_str(&text).ok()?;
    files.into_iter().map(file_tags).collect()
}

fn file_tags(object: Ordered<'_>) -> Option<FileTags> {
    let mut file = FileTags::default();
    for (key, raw) in object.0 {
        if key == "SourceFile" {
            file.source = serde_json::from_str(raw.get()).ok()?;
            continue;
        }
        // Five groups, the last empty or `CopyN`, then the name.
        let parts: Vec<&str> = key.split(':').collect();
        let [family0, family1, family2, document, copy, name] = parts.as_slice() else {
            return None;
        };
        if [family0, family1, family2, document, name]
            .iter()
            .any(|part| part.is_empty())
        {
            return None;
        }
        let copy = match *copy {
            "" => None,
            copy => Some(copy.strip_prefix("Copy")?.parse().ok()?),
        };
        let fields = match value(raw, 0) {
            Value::Struct(fields) => fields,
            // Without `-l` a value stands alone; read it as the printed value.
            other => vec![("val".to_owned(), other)],
        };
        let mut tag = Tag {
            family0: (*family0).to_owned(),
            family1: (*family1).to_owned(),
            family2: (*family2).to_owned(),
            document: (*document).to_owned(),
            copy,
            name: (*name).to_owned(),
            description: String::new(),
            value: Value::Null,
            number: None,
        };
        for (field, inner) in fields {
            match field.as_str() {
                "val" => tag.value = inner,
                "num" => tag.number = Some(inner),
                "desc" => tag.description = inner.display(),
                _ => {}
            }
        }
        file.tags.push(tag);
    }
    Some(file)
}

/// Reads one value, `depth` lists or structures down from the tag's own object.
fn value(raw: &RawValue, depth: usize) -> Value {
    let text = raw.get().trim();
    match text.as_bytes().first() {
        Some(b'"') => serde_json::from_str(text).map_or(Value::Null, Value::Text),
        Some(b'[' | b'{') if depth >= MAX_VALUE_DEPTH => Value::Text(TOO_DEEP.to_owned()),
        Some(b'[') => serde_json::from_str::<Vec<&RawValue>>(text)
            .map(|items| {
                Value::List(
                    items
                        .into_iter()
                        .map(|item| value(item, depth + 1))
                        .collect(),
                )
            })
            .unwrap_or(Value::Null),
        Some(b'{') => serde_json::from_str::<Ordered>(text)
            .map(|object| {
                Value::Struct(
                    object
                        .0
                        .into_iter()
                        .map(|(name, inner)| (name, value(inner, depth + 1)))
                        .collect(),
                )
            })
            .unwrap_or(Value::Null),
        _ if text == "true" => Value::Bool(true),
        _ if text == "false" => Value::Bool(false),
        _ if text == "null" => Value::Null,
        _ => Value::Number(text.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As ExifTool 13.64 writes it with `-j -l -G:0:1:2:3:4 -a -struct`.
    const SAMPLE: &str = r#"[{
  "SourceFile": "in.metaforge.tmp.0123456789abcdef",
  "File:File:Other:Main::FileType": {"desc": "File Type", "val": "JPEG"},
  "EXIF:IFD0:Image:Main::Orientation": {"desc": "Orientation", "num": 6, "val": "Rotate 90 CW"},
  "EXIF:GPS:Location:Main:Copy1:GPSLatitude": {"desc": "GPS Latitude", "num": 48.1, "val": "48 deg 6' 0.00\""},
  "XMP:XMP-dc:Author:Main::Creator": {"desc": "Creator", "val": ["Ю тест", "B"]},
  "XMP:XMP-dc:Image:Main::Title": {"desc": "Title", "val": true},
  "XMP:XMP-iptcCore:Author:Main::CreatorContactInfo": {"desc": "Creator Contact Info", "val": {"CiAdrCity": "X", "CiEmailWork": "y"}},
  "QuickTime:Track2:Location:Doc2:Copy1:GPSLatitude": {"desc": "GPS Latitude", "val": "48 deg 7' 2.40\" N"},
  "ExifTool:ExifTool:ExifTool:Main::Warning": {"desc": "Warning", "val": "[minor] Bad thing"}
}]"#;

    #[test]
    fn reads_groups_copies_and_both_values_in_order() {
        let files = parse(SAMPLE.as_bytes()).unwrap();
        assert_eq!(files.len(), 1);
        let file = &files[0];
        assert_eq!(file.source, "in.metaforge.tmp.0123456789abcdef");
        let names: Vec<&str> = file.tags.iter().map(|tag| tag.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "FileType",
                "Orientation",
                "GPSLatitude",
                "Creator",
                "Title",
                "CreatorContactInfo",
                "GPSLatitude",
                "Warning"
            ]
        );
        let orientation = file.find("IFD0", "Orientation").next().unwrap();
        assert_eq!(orientation.family0, "EXIF");
        assert_eq!(orientation.family2, "Image");
        assert_eq!(orientation.document, "Main");
        assert_eq!(orientation.copy, None);
        assert_eq!(orientation.text(), "Rotate 90 CW");
        assert_eq!(orientation.numeric(), "6");
        let latitude = file.find("GPS", "GPSLatitude").next().unwrap();
        assert_eq!(latitude.copy, Some(1));
        assert_eq!(latitude.family2, "Location");
        let sample = file.find("Track2", "GPSLatitude").next().unwrap();
        assert_eq!((sample.document.as_str(), sample.copy), ("Doc2", Some(1)));
        let file_type = file.first_in("File", "FileType").unwrap();
        assert_eq!(
            (file_type.family1.as_str(), file_type.text().as_str()),
            ("File", "JPEG")
        );
        let creator = file.find("XMP-dc", "Creator").next().unwrap();
        assert_eq!(creator.text(), "Ю тест, B");
        assert_eq!(creator.value.items(), ["Ю тест", "B"]);
        let title = file.find("XMP-dc", "Title").next().unwrap();
        assert!(title.value.reads_as("True"));
        assert!(!title.value.reads_as("yes"));
        let contact = file
            .find("XMP-iptcCore", "CreatorContactInfo")
            .next()
            .unwrap();
        assert_eq!(contact.text(), "{CiAdrCity=X,CiEmailWork=y}");
        assert_eq!(file.warnings().count(), 1);
        assert_eq!(file.errors().count(), 0);
    }

    #[test]
    fn deep_nesting_is_cut_short_on_a_small_stack() {
        // Far deeper than any real structure, read on a thread with the 2 MiB stack inspections run on.
        // Each level used to be read again from its own text, and recursed into without end.
        const LEVELS: usize = 50_000;
        let mut json = String::from(r#"[{"SourceFile":"a","XMP:XMP-x:Other:Main::Deep":{"val":"#);
        json.push_str(&"[".repeat(LEVELS));
        json.push_str("\"x\"");
        json.push_str(&"]".repeat(LEVELS));
        json.push_str("}}]");
        let files = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || parse(json.as_bytes()))
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
        let mut value = &files[0].tags[0].value;
        let mut lists = 0;
        while let Value::List(items) = value {
            lists += 1;
            value = &items[0];
        }
        // The tag's own object is the first level.
        assert_eq!(lists, MAX_VALUE_DEPTH - 1);
        assert_eq!(value, &Value::Text(TOO_DEEP.to_owned()));
        // Structures count the same way, and shallow ones are read whole.
        let nested =
            r#"[{"SourceFile":"a","XMP:XMP-x:Other:Main::S":{"val":{"A":{"B":[1,{"C":"d"}]}}}}]"#;
        let files = parse(nested.as_bytes()).unwrap();
        assert_eq!(files[0].tags[0].text(), "{A={B=1, {C=d}}}");
    }

    #[test]
    fn invalid_utf8_and_unexpected_shapes() {
        let mut bytes = br#"[{"SourceFile":"a","XMP:XMP-dc:Image:Main::Title":{"val":""#.to_vec();
        bytes.extend_from_slice(&[0xff, 0xfe]);
        bytes.extend_from_slice(br#""}}]"#);
        let files = parse(&bytes).unwrap();
        assert_eq!(files[0].tags[0].text(), "\u{fffd}\u{fffd}");

        assert!(parse(b"not json").is_none());
        assert!(parse(br#"[{"Bad:Key":{"val":1}}]"#).is_none());
        // A shortened key, as ExifTool writes it without the leading colon.
        assert!(parse(br#"[{"File:Other:FileType":{"val":"JPEG"}}]"#).is_none());
        assert!(parse(br#"[{"A:B:C:Main:Twin:Name":{"val":1}}]"#).is_none());
        assert!(parse(br#"[{"A:B:C:::Name":{"val":1}}]"#).is_none());
        assert_eq!(parse(b"[]").unwrap().len(), 0);
    }
}
