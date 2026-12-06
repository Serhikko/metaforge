//! Comment-author anonymisation for Strip (PLAN §5.2, "On Strip"). On request, every comment's author
//! (`/T`) becomes [`ANONYMISED_AUTHOR`] and its dates (`/M`, `/CreationDate`) are removed: the comments
//! stay, but no longer say who wrote them or when. A comment is a markup annotation (a note, a highlight,
//! a drawing, a stamp and the like), a pop-up window (which shows its comment's author and dates), or
//! another annotation whose `/T` names an author ([`is_comment`]). A status reply (a review state such as
//! "Accepted", which Acrobat records as a hidden reply saying who set it) also loses its author's name
//! from its text. Other text that names an author stays as written; Strip says how many comments still
//! do ([`author_mentions`]).
//!
//! An object holding a comment is rewritten whole through qpdf's JSON, which shows text strings decoded
//! (`u:`) and would write them back in its own encoding. MetaForge writes the text of every annotation in
//! such an object itself, as `b:` bytes: text made only of printable ASCII, tabs and line ends as those
//! bytes; other text of an entry PDF defines as text ([`TEXT_KEYS`], [`nested_text_keys`]) as UTF-16BE
//! with a byte-order mark, which every reader takes as the same text. Other text that needs more than
//! those bytes may be binary data qpdf happened to decode, so the file is refused
//! ([`INEXACT_COMMENT_TEXT`]). After the save, the text of every annotation on every page is compared
//! with the original's ([`same_comment_texts`]).
//!
//! qpdf decodes UTF-16 text that is not well formed (an unpaired surrogate, an odd last byte) without
//! the units it cannot read, and such text is written as qpdf decoded it. The comparison reads both files
//! through qpdf, so it cannot see that difference.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::json::{JsonError, Node, PdfJson, is_reference};
use super::{json_error, strips};
use crate::error::AppError;

/// Written in place of every comment author: the name the OOXML engine also writes for an anonymised
/// author.
pub const ANONYMISED_AUTHOR: &str = "Author";

/// Why Strip refuses to anonymise comments whose text it cannot rewrite exactly. Strip without the
/// option does not rewrite them, so it may still succeed.
pub const INEXACT_COMMENT_TEXT: &str = "Some comments in this PDF hold text MetaForge cannot rewrite exactly, so their authors cannot be anonymised and the file was not changed. Strip may still work without anonymising comment authors.";

/// Markup annotations (ISO 32000-2, 12.5.6.2): the comments a reader lists, each with an author (`/T`)
/// and dates.
const MARKUP: [&str; 18] = [
    "/Text",
    "/FreeText",
    "/Line",
    "/Square",
    "/Circle",
    "/Polygon",
    "/PolyLine",
    "/Highlight",
    "/Underline",
    "/Squiggly",
    "/StrikeOut",
    "/Caret",
    "/Stamp",
    "/Ink",
    "/FileAttachment",
    "/Sound",
    "/Redact",
    "/Projection",
];

/// The other annotation types PDF defines (ISO 32000-2, 12.5.6.1).
const OTHER_ANNOTATIONS: [&str; 10] = [
    "/Popup",
    "/Link",
    "/Widget",
    "/Screen",
    "/Movie",
    "/PrinterMark",
    "/TrapNet",
    "/Watermark",
    "/3D",
    "/RichMedia",
];

/// Annotation types whose `/T` is not an author: a form field's name, a screen's or a movie's title.
const NOT_AUTHORED: [&str; 3] = ["/Widget", "/Screen", "/Movie"];

/// The entries that hold a comment's dates.
const DATE_KEYS: [&str; 2] = ["/M", "/CreationDate"];

/// Annotation entries PDF defines as text strings: those of every annotation and markup annotation, of
/// free text and redaction annotations (ISO 32000-2, 12.5.2, 12.5.6.2, 12.5.6.6, 12.5.6.23), and a form
/// field's alternate and mapping names.
const TEXT_KEYS: [&str; 9] = [
    "/Contents",
    "/T",
    "/Subj",
    "/NM",
    "/RC",
    "/DS",
    "/OverlayText",
    "/TU",
    "/TM",
];

/// The entries of a status reply that may give its author's name ("Accepted set by ...").
const STATUS_TEXT_KEYS: [&str; 2] = ["/Contents", "/RC"];

/// The entries searched for authors' names a comment's text still gives.
const MENTION_KEYS: [&str; 3] = ["/Contents", "/RC", "/Subj"];

/// Text that may be written as its own bytes: what PDFDocEncoding and ASCII share, for text.
fn is_plain(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='~')
}

/// A PDF string as qpdf's JSON writes it (decoded text or hex bytes).
fn is_string(text: &str) -> bool {
    text.starts_with("u:") || text.starts_with("b:")
}

fn subtype(dict: &BTreeMap<String, Node>) -> Option<String> {
    dict.get("/Subtype")
        .and_then(Node::as_text)
        .filter(|name| name.starts_with('/'))
}

/// The type (`/Subtype`) of an annotation, or `None` for a dictionary that is not one. An annotation is
/// typed `/Annot` or not typed at all; untyped, it has a type PDF defines or the rectangle every
/// annotation has, which tells it from other dictionaries with a `/Subtype` (a measure dictionary, say).
fn annotation_type(dict: &BTreeMap<String, Node>) -> Option<String> {
    let kind = subtype(dict)?;
    let annotation = match dict.get("/Type") {
        Some(name) => name.is_name("/Annot"),
        None => {
            MARKUP.contains(&kind.as_str())
                || OTHER_ANNOTATIONS.contains(&kind.as_str())
                || dict.contains_key("/Rect")
        }
    };
    annotation.then_some(kind)
}

/// A comment: a markup annotation, a pop-up, or another annotation with a `/T`, unless that `/T` is a
/// form field's name or a screen's or a movie's title ([`NOT_AUTHORED`]).
pub fn is_comment(dict: &BTreeMap<String, Node>) -> bool {
    annotation_type(dict).is_some_and(|kind| {
        MARKUP.contains(&kind.as_str())
            || kind == "/Popup"
            || (dict.contains_key("/T") && !NOT_AUTHORED.contains(&kind.as_str()))
    })
}

/// A comment's author entry, as qpdf's JSON gives it: a string, or a reference to one.
fn author(dict: &BTreeMap<String, Node>) -> Option<String> {
    dict.get("/T")
        .and_then(Node::as_text)
        .filter(|text| is_string(text) || is_reference(text))
}

/// A comment whose `/T` names an author other than [`ANONYMISED_AUTHOR`].
pub fn names_author(dict: &BTreeMap<String, Node>) -> bool {
    is_comment(dict)
        && author(dict).is_some_and(|author| author != format!("u:{ANONYMISED_AUTHOR}"))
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

/// The name a status reply may give in its text: the author of a comment that sets a review state
/// (`/State`), when given directly as text.
fn status_author(dict: &BTreeMap<String, Node>) -> Option<String> {
    if !is_comment(dict) || !dict.contains_key("/State") {
        return None;
    }
    let author = dict.get("/T").and_then(Node::as_text)?;
    let name = author.strip_prefix("u:")?.trim();
    (!name.is_empty() && name != ANONYMISED_AUTHOR).then(|| name.to_owned())
}

/// The places in `text` where `name` stands as a word of its own (not inside a longer word).
fn name_places(text: &str, name: &str) -> Vec<Range<usize>> {
    let mut places = Vec::new();
    if name.is_empty() {
        return places;
    }
    let mut from = 0;
    while let Some(found) = text[from..].find(name) {
        let start = from + found;
        let end = start + name.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        if before.is_some_and(char::is_alphanumeric) || after.is_some_and(char::is_alphanumeric) {
            from = start + text[start..].chars().next().map_or(1, char::len_utf8);
        } else {
            places.push(start..end);
            from = end;
        }
    }
    places
}

/// `text` with [`ANONYMISED_AUTHOR`] in every place `name` stands as a word of its own.
fn without_name(text: &str, name: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for place in name_places(text, name) {
        out.push_str(&text[copied..place.start]);
        out.push_str(ANONYMISED_AUTHOR);
        copied = place.end;
    }
    out.push_str(&text[copied..]);
    out
}

/// Anonymises every comment in `node`: its author becomes [`ANONYMISED_AUTHOR`] (where it has one), a
/// status reply's text loses its author's name ([`status_author`]), and its dates are removed. Then the
/// text of every annotation in `node`, comment or not, is written as bytes ([`write_text`]); text that
/// cannot be is refused ([`INEXACT_COMMENT_TEXT`]).
pub fn anonymise(node: &mut Node) -> Result<(), AppError> {
    match node {
        Node::Dict(dict) => {
            // Annotations held directly by this one (a pop-up given directly) are written first.
            for value in dict.values_mut() {
                anonymise(value)?;
            }
            if is_comment(dict) {
                if let Some(name) = status_author(dict) {
                    for key in STATUS_TEXT_KEYS {
                        let Some(text) = dict.get(key).and_then(Node::as_text) else {
                            continue;
                        };
                        let Some(text) = text.strip_prefix("u:") else {
                            continue;
                        };
                        let text = format!("u:{}", without_name(text, &name));
                        dict.insert(key.to_owned(), Node::string(&text).map_err(json_error)?);
                    }
                }
                if author(dict).is_some() {
                    dict.insert("/T".to_owned(), bytes_leaf(ANONYMISED_AUTHOR.as_bytes())?);
                }
                for key in DATE_KEYS {
                    dict.remove(key);
                }
            }
            if annotation_type(dict).is_some() {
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

/// Replaces each `u:` text in `node` with the bytes MetaForge writes for it: plain text as itself; other
/// text, when `node` is the value of an entry PDF defines as text (`text_entry`), as UTF-16BE with a
/// byte-order mark. A dictionary inside is written with its own text entries ([`nested_text_keys`]).
fn write_text(node: &mut Node, text_entry: bool) -> Result<(), AppError> {
    match node {
        Node::Dict(dict) => {
            let text_keys = nested_text_keys(dict);
            for (key, value) in dict.iter_mut() {
                write_text(value, text_keys.contains(&key.as_str()))?;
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
                return Err(AppError::UnsupportedFormat(INEXACT_COMMENT_TEXT.to_owned()));
            };
            *node = bytes_leaf(&bytes)?;
        }
    }
    Ok(())
}

/// The text entries of a dictionary an annotation may hold directly: a file specification's (`/UF`,
/// `/Desc`), a measure dictionary's scale (`/R`) and a number format's labels (ISO 32000-2, 7.11.3 and
/// 12.9). Each is told by its `/Type` or, without one, by entries only it has.
fn nested_text_keys(dict: &BTreeMap<String, Node>) -> &'static [&'static str] {
    let typed = |name: &str| dict.get("/Type").is_some_and(|value| value.is_name(name));
    if typed("/Filespec") || dict.contains_key("/UF") {
        &["/UF", "/Desc"]
    } else if typed("/Measure")
        || dict
            .get("/Subtype")
            .is_some_and(|value| value.is_name("/RL"))
    {
        &["/R"]
    } else if typed("/NumberFormat") || (dict.contains_key("/U") && dict.contains_key("/C")) {
        &["/U", "/RT", "/RD", "/PS", "/SS"]
    } else {
        &[]
    }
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
/// `input`, as anonymising leaves it: each text string reads back as the same text at the same place, but
/// for the entries Strip removes, a comment's author and dates, and a status reply's text, which is
/// expected without its author's name. Pages and their annotations are matched by position, since qpdf
/// renumbers objects.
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
        if before.len() != after.len()
            || !before
                .iter()
                .zip(&after)
                .all(|(expected, found)| same_dict_texts(expected, Some(found)))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// How many annotations on the pages of `output` give, in their text, the name of an author that
/// `input`'s comments named: a name of two characters or more, standing as words of its own, compared
/// ignoring case.
pub fn author_mentions(input: &PdfJson, output: &PdfJson) -> Result<usize, JsonError> {
    let anonymised = ANONYMISED_AUTHOR.to_lowercase();
    let mut names = BTreeSet::new();
    for page in &input.page_objects {
        for dict in annotations(input, page)? {
            if !is_comment(&dict) {
                continue;
            }
            let Some(author) = dict.get("/T") else {
                continue;
            };
            let Some(author) = input.resolve(author)?.and_then(|value| value.as_text()) else {
                continue;
            };
            let Some(name) = author.strip_prefix("u:") else {
                continue;
            };
            let name = name.trim().to_lowercase();
            if name.chars().count() >= 2 && name != anonymised {
                names.insert(name);
            }
        }
    }
    if names.is_empty() {
        return Ok(0);
    }
    let mut mentions = 0;
    for page in &output.page_objects {
        for dict in annotations(output, page)? {
            let mentioned = MENTION_KEYS
                .iter()
                .filter_map(|key| dict.get(*key).and_then(Node::as_text))
                .filter_map(|text| text.strip_prefix("u:").map(str::to_lowercase))
                .any(|text| {
                    names
                        .iter()
                        .any(|name| !name_places(&text, name).is_empty())
                });
            mentions += usize::from(mentioned);
        }
    }
    Ok(mentions)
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
/// compared decoded, bytes as bytes). Nothing but strings is compared; dictionaries as
/// [`same_dict_texts`] says.
fn same_texts(expected: &Node, found: Option<&Node>) -> bool {
    match expected {
        Node::Leaf(_) => match expected.as_text() {
            Some(text) if is_string(&text) => {
                found.and_then(Node::as_text).as_deref() == Some(text.as_str())
            }
            _ => true,
        },
        Node::Dict(dict) => same_dict_texts(dict, found.and_then(Node::as_dict)),
        Node::Array(items) => match found.and_then(Node::as_array) {
            Some(found) if found.len() == items.len() => items
                .iter()
                .zip(found)
                .all(|(item, found)| same_texts(item, Some(found))),
            _ => items.iter().all(|item| same_texts(item, None)),
        },
    }
}

/// [`same_texts`] for a dictionary: the entries Strip removes are not compared, nor a comment's author and
/// dates (anonymising replaces and removes them, and Strip checks that separately); a status reply's text
/// is expected without its author's name ([`without_name`]).
fn same_dict_texts(
    expected: &BTreeMap<String, Node>,
    found: Option<&BTreeMap<String, Node>>,
) -> bool {
    let comment = is_comment(expected);
    let status = status_author(expected);
    expected.iter().all(|(key, value)| {
        let found = found.and_then(|found| found.get(key));
        if strips(expected, key) || (comment && (key == "/T" || DATE_KEYS.contains(&key.as_str())))
        {
            return true;
        }
        match (&status, value.as_text()) {
            (Some(name), Some(text))
                if STATUS_TEXT_KEYS.contains(&key.as_str()) && text.starts_with("u:") =>
            {
                let text = format!("u:{}", without_name(&text[2..], name));
                found.and_then(Node::as_text).as_deref() == Some(text.as_str())
            }
            _ => same_texts(value, found),
        }
    })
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

    /// qpdf's JSON of a one-page document whose page (object 3) has the annotations `annots`, and the
    /// other objects `objects` (`"obj:N 0 R":{...},` each).
    fn doc(annots: &str, objects: &str) -> PdfJson {
        let text = format!(
            r#"{{"version":2,"pages":[{{"object":"3 0 R"}}],"encrypt":{{"encrypted":false}},
               "qpdf":[{{"jsonversion":2,"pdfversion":"1.7","maxobjectid":20}},
                 {{{objects}"obj:3 0 R":{{"value":{{"/Type":"/Page","/Annots":{annots}}}}},
                   "trailer":{{"value":{{"/Root":"1 0 R"}}}}}}]}}"#
        );
        PdfJson::parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn tells_comments_from_other_annotations() {
        let note = dict(r#"{"/Subtype":"/Text","/T":"u:Jane"}"#);
        assert!(is_comment(&note) && names_author(&note) && !is_dated_comment(&note));
        let anonymised = dict(r#"{"/Subtype":"/Text","/T":"u:Author","/M":"u:D:2020"}"#);
        assert!(!names_author(&anonymised) && is_dated_comment(&anonymised));
        // An author held elsewhere, or given as bytes, is still an author; a /T that is no string is not.
        assert!(names_author(&dict(r#"{"/Subtype":"/Ink","/T":"7 0 R"}"#)));
        assert!(names_author(&dict(
            r#"{"/Subtype":"/Ink","/T":"b:417574686f72"}"#
        )));
        assert!(!names_author(&dict(r#"{"/Subtype":"/Ink","/T":[1]}"#)));
        // Markup annotations are comments with or without an author; a pop-up shows its comment's
        // author and date.
        let highlight = dict(r#"{"/Type":"/Annot","/Subtype":"/Highlight","/M":"u:D:2020"}"#);
        assert!(is_comment(&highlight) && is_dated_comment(&highlight));
        assert!(!names_author(&highlight));
        let popup = dict(r#"{"/Subtype":"/Popup","/Parent":"5 0 R","/M":"u:D:2020"}"#);
        assert!(is_comment(&popup) && is_dated_comment(&popup) && !names_author(&popup));
        // Other annotations with a /T name their author, unless it is a field's name or a title.
        for other in [
            r#"{"/Subtype":"/Link","/T":"u:Jane"}"#,
            r#"{"/Subtype":"/Custom","/Rect":[0,0,1,1],"/T":"u:Jane"}"#,
            r#"{"/Type":"/Annot","/Subtype":"/Custom","/T":"u:Jane"}"#,
        ] {
            let other = dict(other);
            assert!(is_comment(&other) && names_author(&other), "{other:?}");
        }
        for other in [
            r#"{"/Subtype":"/Widget","/T":"u:Name","/M":"u:D:2020"}"#,
            r#"{"/Subtype":"/Screen","/T":"u:Clip"}"#,
            r#"{"/Subtype":"/Movie","/T":"u:Clip"}"#,
            r#"{"/Subtype":"/Link","/M":"u:D:2020"}"#,
            r#"{"/T":"u:No type"}"#,
            r#"{"/Subtype":5,"/T":"u:Odd"}"#,
            // A measure dictionary's /T is its angle formats; untyped, it has no rectangle.
            r#"{"/Type":"/Measure","/Subtype":"/RL","/R":"u:1 in = 1 ft","/T":[{"/U":"u:deg","/C":1}]}"#,
            r#"{"/Subtype":"/RL","/R":"u:1 in = 1 ft","/T":[{"/U":"u:deg","/C":1}]}"#,
            r#"{"/Type":"/Measure","/Subtype":"/Text","/T":"u:Jane"}"#,
        ] {
            let other = dict(other);
            assert!(
                !is_comment(&other) && !names_author(&other) && !is_dated_comment(&other),
                "{other:?}"
            );
        }
        assert!(needs_anonymising(&node(
            r#"[{"/Annots":[{"/Subtype":"/Text","/T":"u:J"}]}]"#
        )));
        assert!(needs_anonymising(&node(
            r#"{"/Subtype":"/Square","/CreationDate":"u:D:2020"}"#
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
                {"/Subtype":"/Highlight","/CreationDate":"u:D:2021","/Contents":"u:Check"},
                {"/Subtype":"/Link","/Contents":"u:\u00e9","/A":{"/S":"/URI","/URI":"u:http://x.example"}},
                {"/Subtype":"/Widget","/T":"u:Field","/M":"u:D:2020"}]}"#,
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
        // A comment without an author loses its dates and gains no author.
        let highlight = annots[1].as_dict().unwrap();
        assert!(!highlight.contains_key("/CreationDate") && !highlight.contains_key("/T"));
        assert_eq!(
            highlight["/Contents"].as_text().as_deref(),
            Some("b:436865636b")
        );
        // Other annotations keep their entries, with their text written as bytes too.
        let link = annots[2].as_dict().unwrap();
        assert_eq!(link["/Contents"].as_text().as_deref(), Some("b:feff00e9"));
        assert_eq!(
            link["/A"].as_dict().unwrap()["/URI"].as_text().as_deref(),
            Some("b:687474703a2f2f782e6578616d706c65")
        );
        let widget = annots[3].as_dict().unwrap();
        assert_eq!(widget["/T"].as_text().as_deref(), Some("b:4669656c64"));
        assert_eq!(widget["/M"].as_text().as_deref(), Some("b:443a32303230"));
    }

    #[test]
    fn writes_text_held_in_an_annotation_by_its_entries() {
        // A measured line holds its measure dictionary and number formats; an attachment its file
        // specification. Their text entries may need UTF-16; the attachment's file name may not.
        let mut line = node(
            r#"{"/Subtype":"/Line","/T":"u:J","/Measure":{"/Type":"/Measure","/Subtype":"/RL",
                "/R":"u:1 in = 1 \u00b5m","/X":[{"/U":"u:\u00b5m","/C":1}],"/A":[{"/U":"u:\u00b0","/C":1,"/RT":"u:"}]}}"#,
        );
        anonymise(&mut line).unwrap();
        let measure = line.as_dict().unwrap()["/Measure"].as_dict().unwrap();
        assert_eq!(
            measure["/R"].as_text().as_deref(),
            Some("b:feff003100200069006e0020003d00200031002000b5006d")
        );
        let angle = measure["/A"].as_array().unwrap()[0].as_dict().unwrap();
        assert_eq!(angle["/U"].as_text().as_deref(), Some("b:feff00b0"));
        assert_eq!(angle["/RT"].as_text().as_deref(), Some("b:"));

        let attachment = r#"{"/Subtype":"/FileAttachment","/T":"u:J","/FS":{"/Type":"/Filespec",
            "/UF":"u:\u041e\u0442\u0447\u0451\u0442.pdf","/F":"u:report.pdf"}}"#;
        let mut written = node(attachment);
        anonymise(&mut written).unwrap();
        let spec = written.as_dict().unwrap()["/FS"].as_dict().unwrap();
        assert_eq!(
            spec["/UF"].as_text().as_deref(),
            Some("b:feff041e0442044704510442002e007000640066")
        );
        assert_eq!(
            spec["/F"].as_text().as_deref(),
            Some("b:7265706f72742e706466")
        );
        // A file name that needs more than plain bytes is not text, so the comment is refused.
        let mut refused = node(&attachment.replace("u:report.pdf", "u:r\u{e9}port.pdf"));
        assert_eq!(
            anonymise(&mut refused),
            Err(AppError::UnsupportedFormat(INEXACT_COMMENT_TEXT.to_owned()))
        );
    }

    #[test]
    fn replaces_a_status_replys_author_in_its_text() {
        let mut reply = node(
            r#"{"/Subtype":"/Text","/IRT":"4 0 R","/State":"u:Accepted","/StateModel":"u:Review",
                "/T":"u:Jane Example","/Contents":"u:Accepted set by Jane Example",
                "/RC":"u:<p>Accepted set by Jane Example</p>","/Subj":"u:Jane Examples"}"#,
        );
        anonymise(&mut reply).unwrap();
        let reply = reply.as_dict().unwrap();
        let text = |key: &str| reply[key].as_text();
        // "Accepted set by Author", as plain bytes.
        assert_eq!(
            text("/Contents").as_deref(),
            Some("b:41636365707465642073657420627920417574686f72")
        );
        assert_eq!(
            text("/RC").as_deref(),
            Some("b:3c703e41636365707465642073657420627920417574686f723c2f703e")
        );
        // Only the status text changes, and only where the name stands as words of its own.
        assert_eq!(
            text("/Subj").as_deref(),
            Some("b:4a616e65204578616d706c6573")
        );
        assert_eq!(text("/State").as_deref(), Some("b:4163636570746564"));
        assert_eq!(
            without_name("Jane, Janet and Jane", "Jane"),
            "Author, Janet and Author"
        );
        assert_eq!(without_name("\u{e9}Jane", "Jane"), "\u{e9}Jane");
    }

    #[test]
    fn refuses_text_it_cannot_write_as_plain_bytes_outside_text_entries() {
        let mut comment =
            node(r#"{"/Subtype":"/Link","/T":"u:J","/A":{"/URI":"u:http://\u00e9.example"}}"#);
        assert_eq!(
            anonymise(&mut comment),
            Err(AppError::UnsupportedFormat(INEXACT_COMMENT_TEXT.to_owned()))
        );
        // The same text in a text entry is written as UTF-16.
        let mut comment = node(r#"{"/Subtype":"/Text","/T":"u:J","/Contents":"u:\u00e9"}"#);
        anonymise(&mut comment).unwrap();
        // Outside annotations nothing is touched.
        let mut other = node(r#"{"/Type":"/Page","/PZ":1,"/Label":"u:\u00e9"}"#);
        anonymise(&mut other).unwrap();
        assert_eq!(
            other.as_dict().unwrap()["/Label"].as_text().as_deref(),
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
        // Nor the details producers keep, which Strip removes too (here a layer held in the comment).
        assert!(same(
            r#"{"/OC":{"/Type":"/OCG","/Name":"u:Lamps","/Usage":{"/CreatorInfo":{"/Creator":"u:Inkwell"}}}}"#,
            r#"{"/OC":{"/Type":"/OCG","/Name":"u:Lamps","/Usage":{}}}"#
        ));
        assert!(!same(
            r#"{"/OC":{"/Type":"/OCG","/Name":"u:Lamps"}}"#,
            r#"{"/OC":{"/Type":"/OCG","/Name":"u:Boats"}}"#
        ));
        assert!(same(r#"{"/Border":[0,0,1]}"#, r#"{"/Border":[0,0]}"#));
        // A comment's author and dates are not compared, at any depth; other annotations' are.
        assert!(same(
            r#"{"/Subtype":"/Text","/T":"u:J","/M":"u:D:1","/Popup":{"/Subtype":"/Popup","/M":"u:D:1"}}"#,
            r#"{"/Subtype":"/Text","/T":"u:Author","/Popup":{"/Subtype":"/Popup"}}"#
        ));
        assert!(!same(
            r#"{"/Subtype":"/Widget","/T":"u:Name"}"#,
            r#"{"/Subtype":"/Widget","/T":"u:Author"}"#
        ));
        // A status reply's text is expected without its author's name.
        let reply = r#"{"/Subtype":"/Text","/State":"u:Accepted","/T":"u:Jane","/Contents":"u:Accepted set by Jane"}"#;
        assert!(same(
            reply,
            r#"{"/Subtype":"/Text","/State":"u:Accepted","/T":"u:Author","/Contents":"u:Accepted set by Author"}"#
        ));
        assert!(!same(reply, reply));
    }

    #[test]
    fn compares_pages_and_counts_names_left_in_text() {
        let input = doc(
            r#"["4 0 R",{"/Subtype":"/Square","/T":"u:Jane Example","/Contents":"u:Box"}]"#,
            r#""obj:4 0 R":{"value":{"/Subtype":"/Text","/T":"5 0 R","/M":"u:D:2020","/Contents":"u:Ask Bo"}},
               "obj:5 0 R":{"value":"u:Bo"},"#,
        );
        let output = doc(
            r#"[{"/Subtype":"/Text","/T":"u:Author","/Contents":"u:Ask Bo"},
                {"/Subtype":"/Square","/T":"u:Author","/Contents":"u:Box"}]"#,
            "",
        );
        assert!(same_comment_texts(&input, &output).unwrap());
        // "Bo" (held elsewhere) is still named in the note's text; "Box" is another word.
        assert_eq!(author_mentions(&input, &output).unwrap(), 1);
        let changed = doc(
            r#"[{"/Subtype":"/Text","/T":"u:Author","/Contents":"u:Ask"},
                {"/Subtype":"/Square","/T":"u:Author","/Contents":"u:Box"}]"#,
            "",
        );
        assert!(!same_comment_texts(&input, &changed).unwrap());
        assert_eq!(author_mentions(&input, &changed).unwrap(), 0);
        let fewer = doc(r#"[{"/Subtype":"/Text","/Contents":"u:Ask Bo"}]"#, "");
        assert!(!same_comment_texts(&input, &fewer).unwrap());
        // Names in the text of any annotation count, ignoring case.
        let shouted = doc(
            r#"[{"/Subtype":"/Link","/Contents":"u:JANE EXAMPLE"},{"/Subtype":"/Text","/Subj":"u:x"}]"#,
            "",
        );
        assert_eq!(author_mentions(&input, &shouted).unwrap(), 1);
    }
}
