//! Comment-author anonymisation for Strip (PLAN §5.2, "On Strip"). On request, every comment's author
//! (`/T`) becomes [`ANONYMISED_AUTHOR`] and its dates (`/M`, `/CreationDate`) are removed: the comments
//! stay, but no longer say who wrote them or when.
//!
//! A comment is rewritten whole through qpdf's JSON, which shows its text strings decoded (`u:`) and
//! would write them back in its own encoding. MetaForge writes them itself, as `b:` bytes: text made only
//! of printable ASCII, tabs and line ends as those bytes; other text of the entries PDF defines as text
//! ([`TEXT_KEYS`]) as UTF-16BE with a byte-order mark, which every reader takes as the same text. Text
//! anywhere else in a comment that needs more than those bytes may be binary data that qpdf happened to
//! decode, so the file is refused. After the save, the text of every comment on every page is compared
//! with the original's ([`same_comment_texts`]).

use std::collections::BTreeMap;

use super::json::{JsonError, Node, PdfJson};
use super::{INEXACT_TEXT, STRIPPED_KEYS, json_error};
use crate::error::AppError;

/// Written in place of every comment author: the name the OOXML engine also writes for an anonymised
/// author.
pub const ANONYMISED_AUTHOR: &str = "Author";

/// Annotation types whose `/T` is not an author: a form field's name, a screen's or a movie's title.
const NOT_AUTHORED: [&str; 3] = ["/Widget", "/Screen", "/Movie"];

/// The entries that hold a comment's dates.
const DATE_KEYS: [&str; 2] = ["/M", "/CreationDate"];

/// Comment entries PDF defines as text strings (ISO 32000-2, 12.5.2, 12.5.6.2, 12.5.6.6, 12.5.6.23).
const TEXT_KEYS: [&str; 7] = [
    "/Contents",
    "/T",
    "/Subj",
    "/NM",
    "/RC",
    "/DS",
    "/OverlayText",
];

/// Text that may be written as its own bytes: what PDFDocEncoding and ASCII share, for text.
fn is_plain(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='~')
}

fn subtype(dict: &BTreeMap<String, Node>) -> Option<String> {
    dict.get("/Subtype")
        .and_then(Node::as_text)
        .filter(|name| name.starts_with('/'))
}

/// An annotation whose `/T` names its author: one with a `/T` and a `/Subtype` other than those in
/// [`NOT_AUTHORED`]. (Widgets, screens and movies are found by the same test with their type.)
fn has_author(dict: &BTreeMap<String, Node>) -> bool {
    dict.contains_key("/T")
        && subtype(dict).is_some_and(|name| !NOT_AUTHORED.contains(&name.as_str()))
}

/// An annotation whose `/T` names an author other than [`ANONYMISED_AUTHOR`].
pub fn names_author(dict: &BTreeMap<String, Node>) -> bool {
    let anonymised = format!("u:{ANONYMISED_AUTHOR}");
    has_author(dict)
        && dict
            .get("/T")
            .and_then(Node::as_text)
            .is_none_or(|author| author != anonymised)
}

/// A comment: an annotation with an author, or a pop-up window (which shows the author and the date of
/// the comment it belongs to).
pub fn is_comment(dict: &BTreeMap<String, Node>) -> bool {
    has_author(dict) || subtype(dict).as_deref() == Some("/Popup")
}

/// A comment that still says when it was written or changed.
pub fn is_dated_comment(dict: &BTreeMap<String, Node>) -> bool {
    is_comment(dict) && DATE_KEYS.iter().any(|key| dict.contains_key(*key))
}

/// Whether `node` holds a comment that names its author or carries a date.
pub fn needs_anonymising(node: &Node) -> bool {
    let mut found = false;
    node.for_each_dict(&mut |dict| found |= names_author(dict) || is_dated_comment(dict));
    found
}

/// Gives every comment in `node` the author [`ANONYMISED_AUTHOR`] (where it has one), removes its dates,
/// and writes all the text it holds as bytes. Refuses ([`INEXACT_TEXT`]) a comment holding text outside
/// [`TEXT_KEYS`] that needs more than plain bytes.
pub fn anonymise(node: &mut Node) -> Result<(), AppError> {
    match node {
        Node::Dict(dict) => {
            // Comments nested in a comment (a pop-up given directly) are written first, with their own
            // text entries.
            for value in dict.values_mut() {
                anonymise(value)?;
            }
            if is_comment(dict) {
                if dict.contains_key("/T") {
                    dict.insert("/T".to_owned(), bytes_leaf(ANONYMISED_AUTHOR.as_bytes())?);
                }
                for key in DATE_KEYS {
                    dict.remove(key);
                }
                for (key, value) in dict.iter_mut() {
                    write_text(value, TEXT_KEYS.contains(&key.as_str()))?;
                }
            }
        }
        Node::Array(items) => {
            for item in items {
                anonymise(item)?;
            }
        }
        Node::Leaf(_) => {}
    }
    Ok(())
}

/// Replaces each `u:` text in `node` with the bytes MetaForge writes for it: plain text as itself, other
/// text of a text entry (`text_entry`, which applies to the entry's own value only) as UTF-16BE with a
/// byte-order mark.
fn write_text(node: &mut Node, text_entry: bool) -> Result<(), AppError> {
    match node {
        Node::Dict(dict) => {
            for value in dict.values_mut() {
                write_text(value, false)?;
            }
        }
        Node::Array(items) => {
            for item in items {
                write_text(item, false)?;
            }
        }
        Node::Leaf(_) => {
            let Some(text) = node.as_text() else {
                return Ok(());
            };
            let Some(text) = text.strip_prefix("u:") else {
                return Ok(());
            };
            let bytes = if text.chars().all(is_plain) {
                text.as_bytes().to_vec()
            } else if text_entry {
                let mut bytes = vec![0xFE, 0xFF];
                for unit in text.encode_utf16() {
                    bytes.extend_from_slice(&unit.to_be_bytes());
                }
                bytes
            } else {
                return Err(AppError::UnsupportedFormat(INEXACT_TEXT.to_owned()));
            };
            *node = bytes_leaf(&bytes)?;
        }
    }
    Ok(())
}

/// A string given to qpdf as its exact bytes (`b:` hex).
fn bytes_leaf(bytes: &[u8]) -> Result<Node, AppError> {
    let mut hex = String::with_capacity(2 + bytes.len() * 2);
    hex.push_str("b:");
    for byte in bytes {
        hex.push_str(&format!("{byte:02x}"));
    }
    Node::string(&hex).map_err(json_error)
}

/// Whether every annotation on every page of `output` holds the same text as the one at the same place in
/// `input`: each text string (outside the entries Strip removes, and a comment's author and dates) reads
/// back as the same text at the same place. Pages and their annotations are matched by position, since
/// qpdf renumbers objects.
pub fn same_comment_texts(input: &PdfJson, output: &PdfJson) -> Result<bool, JsonError> {
    if input.page_objects.len() != input.page_count
        || output.page_objects.len() != output.page_count
        || input.page_count != output.page_count
    {
        return Ok(false);
    }
    for (before, after) in input.page_objects.iter().zip(&output.page_objects) {
        let before = annotations(input, before)?;
        let after = annotations(output, after)?;
        if before.len() != after.len() {
            return Ok(false);
        }
        for (expected, found) in before.iter().zip(&after) {
            let comment = is_comment(expected);
            let same = expected.iter().all(|(key, value)| {
                (comment && (key == "/T" || DATE_KEYS.contains(&key.as_str())))
                    || STRIPPED_KEYS.contains(&key.as_str())
                    || same_texts(value, found.get(key))
            });
            if !same {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// The annotation dictionaries of the page `page` (`"N G R"`), in order.
fn annotations(doc: &PdfJson, page: &str) -> Result<Vec<BTreeMap<String, Node>>, JsonError> {
    let Some(page) = doc.object(page).transpose()? else {
        return Ok(Vec::new());
    };
    let Some(list) = page.dict().and_then(|dict| dict.get("/Annots")) else {
        return Ok(Vec::new());
    };
    let Some(Node::Array(items)) = doc.resolve(list)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for item in &items {
        if let Some(Node::Dict(dict)) = doc.resolve(item)? {
            found.push(dict);
        }
    }
    Ok(found)
}

/// Whether every text string in `expected` is at the same place in `found`, as the same text (text
/// compared decoded, bytes as bytes). Entries Strip removes are not compared, nor anything but strings.
fn same_texts(expected: &Node, found: Option<&Node>) -> bool {
    match expected {
        Node::Leaf(_) => match expected.as_text() {
            Some(text) if is_string(&text) => {
                found.and_then(Node::as_text).as_deref() == Some(text.as_str())
            }
            _ => true,
        },
        Node::Dict(dict) => {
            let found = found.and_then(Node::as_dict);
            dict.iter().all(|(key, value)| {
                STRIPPED_KEYS.contains(&key.as_str())
                    || same_texts(value, found.and_then(|found| found.get(key)))
            })
        }
        Node::Array(items) => match found.and_then(Node::as_array) {
            Some(found) if found.len() == items.len() => items
                .iter()
                .zip(found)
                .all(|(item, found)| same_texts(item, Some(found))),
            _ => items.iter().all(|item| same_texts(item, None)),
        },
    }
}

/// A PDF string as qpdf's JSON writes it (decoded text or hex bytes).
fn is_string(text: &str) -> bool {
    text.starts_with("u:") || text.starts_with("b:")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::value::RawValue;

    fn node(text: &str) -> Node {
        Node::parse(&RawValue::from_string(text.to_owned()).unwrap()).unwrap()
    }

    fn dict(text: &str) -> BTreeMap<String, Node> {
        node(text).as_dict().unwrap().clone()
    }

    #[test]
    fn tells_comments_from_other_annotations() {
        let note = dict(r#"{"/Subtype":"/Text","/T":"u:Jane"}"#);
        assert!(is_comment(&note) && names_author(&note) && !is_dated_comment(&note));
        let anonymised = dict(r#"{"/Subtype":"/Text","/T":"u:Author","/M":"u:D:2020"}"#);
        assert!(!names_author(&anonymised) && is_dated_comment(&anonymised));
        // An author held elsewhere, or given as bytes, is still an author.
        assert!(names_author(&dict(r#"{"/Subtype":"/Ink","/T":"7 0 R"}"#)));
        assert!(names_author(&dict(
            r#"{"/Subtype":"/Ink","/T":"b:417574686f72"}"#
        )));
        // A pop-up shows its comment's author and date.
        let popup = dict(r#"{"/Subtype":"/Popup","/Parent":"5 0 R","/M":"u:D:2020"}"#);
        assert!(is_comment(&popup) && is_dated_comment(&popup) && !names_author(&popup));
        // A field's name, a screen's title and an annotation without an author are not comments.
        for other in [
            r#"{"/Subtype":"/Widget","/T":"u:Name","/M":"u:D:2020"}"#,
            r#"{"/Subtype":"/Screen","/T":"u:Clip"}"#,
            r#"{"/Subtype":"/Movie","/T":"u:Clip"}"#,
            r#"{"/Subtype":"/Square","/M":"u:D:2020"}"#,
            r#"{"/T":"u:No type"}"#,
            r#"{"/Subtype":5,"/T":"u:Odd"}"#,
        ] {
            let other = dict(other);
            assert!(!is_comment(&other) && !names_author(&other), "{other:?}");
        }
        assert!(needs_anonymising(&node(
            r#"[{"/Annots":[{"/Subtype":"/Text","/T":"u:J"}]}]"#
        )));
        assert!(!needs_anonymising(&node(
            r#"{"/Subtype":"/Text","/T":"u:Author"}"#
        )));
    }

    #[test]
    fn anonymises_comments_and_writes_their_text_as_bytes() {
        let mut page = node(
            r#"{"/Type":"/Page","/Annots":[
                {"/Subtype":"/FreeText","/T":"u:Jane Example","/M":"u:D:20200101","/CreationDate":"u:D:2019",
                 "/Contents":"u:Caf\u00e9\nLine","/Subj":"u:Plain\ttext","/NM":"u:","/RC":"9 0 R",
                 "/DA":"u:/Helv 12 Tf 0 g","/Border":[0,0,1],"/Popup":
                   {"/Subtype":"/Popup","/M":"u:D:2020","/Contents":"u:\u0416"}},
                {"/Subtype":"/Widget","/T":"u:Field"}]}"#,
        );
        anonymise(&mut page).unwrap();
        let annots = page.as_dict().unwrap()["/Annots"].as_array().unwrap();
        let comment = annots[0].as_dict().unwrap();
        let text = |key: &str| comment.get(key).and_then(Node::as_text);
        assert_eq!(text("/T").as_deref(), Some("b:417574686f72"));
        assert!(!comment.contains_key("/M") && !comment.contains_key("/CreationDate"));
        // "Caf\u{e9}\nLine" needs UTF-16; plain text keeps its bytes; an empty name stays empty.
        assert_eq!(
            text("/Contents").as_deref(),
            Some("b:feff00430061006600e9000a004c0069006e0065")
        );
        assert_eq!(text("/Subj").as_deref(), Some("b:506c61696e0974657874"));
        assert_eq!(text("/NM").as_deref(), Some("b:"));
        assert_eq!(text("/RC").as_deref(), Some("9 0 R"));
        assert_eq!(
            text("/DA").as_deref(),
            Some("b:2f48656c7620313220546620302067")
        );
        let popup = comment["/Popup"].as_dict().unwrap();
        assert!(!popup.contains_key("/M"));
        assert_eq!(popup["/Contents"].as_text().as_deref(), Some("b:feff0416"));
        // A form field keeps its name (it is not a comment).
        assert_eq!(
            annots[1].as_dict().unwrap()["/T"].as_text().as_deref(),
            Some("u:Field")
        );
    }

    #[test]
    fn refuses_text_it_cannot_write_as_plain_bytes_outside_text_entries() {
        let mut comment =
            node(r#"{"/Subtype":"/Link","/T":"u:J","/A":{"/URI":"u:http://\u00e9.example"}}"#);
        assert_eq!(
            anonymise(&mut comment),
            Err(AppError::UnsupportedFormat(INEXACT_TEXT.to_owned()))
        );
        // The same text in a text entry is written as UTF-16.
        let mut comment = node(r#"{"/Subtype":"/Text","/T":"u:J","/Contents":"u:\u00e9"}"#);
        anonymise(&mut comment).unwrap();
        // Outside comments nothing is touched.
        let mut other = node(r#"{"/Subtype":"/Widget","/T":"u:\u00e9","/V":"u:\u00e9"}"#);
        anonymise(&mut other).unwrap();
        assert_eq!(
            other.as_dict().unwrap()["/V"].as_text().as_deref(),
            Some("u:\u{e9}")
        );
    }

    #[test]
    fn compares_text_by_place() {
        let same = |expected: &str, found: &str| same_texts(&node(expected), Some(&node(found)));
        assert!(same(
            r#"{"/Contents":"u:A","/Rect":[0,1]}"#,
            r#"{"/Contents":"u:A","/Rect":[0,2]}"#
        ));
        assert!(!same(r#"{"/Contents":"u:A"}"#, r#"{"/Contents":"u:B"}"#));
        assert!(!same(r#"{"/Contents":"u:A"}"#, r#"{"/Contents":"b:41"}"#));
        assert!(!same(r#"{"/Contents":"u:A"}"#, r#"{}"#));
        assert!(!same(r#"{"/A":["u:x","u:y"]}"#, r#"{"/A":["u:y","u:x"]}"#));
        assert!(!same(r#"{"/A":{"/URI":"u:x"}}"#, r#"{"/A":"5 0 R"}"#));
        // References, numbers and names are not compared; entries Strip removes neither.
        assert!(same(
            r#"{"/P":"3 0 R","/F":4,"/IT":"/A"}"#,
            r#"{"/P":"8 0 R"}"#
        ));
        assert!(same(
            r#"{"/PieceInfo":{"/X":{"/Private":"u:data"}}}"#,
            r#"{}"#
        ));
        assert!(same(r#"{"/Border":[0,0,1]}"#, r#"{"/Border":[0,0]}"#));
    }
}
