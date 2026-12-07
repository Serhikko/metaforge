//! What MetaForge lets a person change in a media file, and how each value reaches ExifTool (E2, E4).
//!
//! The frontend names a field from a fixed list ([`MediaField`]); it never sends a tag name. Each field
//! writes one tag that is a Rust constant, in `Group:Tag` form. Most are the Metadata Working Group's
//! composite tags (`-use MWG`), which keep the EXIF, IPTC (where the file already has it) and XMP copies of
//! a value the same. A value is never an argument either: it is written, as UTF-8, to a private file whose
//! name is given as `-Group:Tag<=file`, so ExifTool takes its bytes exactly as they are (decided by the
//! project owner on 2026-12-07; ADR-012 as amended). Values are still checked here: no NUL or other control
//! character except tab and line breaks, and a length limit.

use serde::{Deserialize, Serialize};

use crate::error::AppError;

/// The fields a person can change in an image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaField {
    Title,
    Description,
    Creator,
    Copyright,
    Keywords,
    DateTaken,
}

/// How one field is written and read back.
#[derive(Clone, Copy, Debug)]
pub struct FieldSpec {
    pub field: MediaField,
    /// The tag written: a fixed `Group:Tag`.
    pub tag: &'static str,
    /// The tag is one of the Metadata Working Group's, which needs `-use MWG`.
    pub mwg: bool,
    /// The XMP tag (family 1 group, name) read back to check what was written; every format MetaForge
    /// edits can hold XMP, and the MWG tags always write it.
    pub check: (&'static str, &'static str),
    /// The EXIF tag the MWG tag also writes (in UTF-8, as the MWG asks), checked wherever the output has
    /// it. The date's EXIF copies are checked on their own.
    pub exif: Option<&'static str>,
    /// The IPTC tag that holds the field where the file has IPTC (written by the MWG tag, or by MetaForge
    /// for the title, which IPTC calls the object name), and the most bytes the IPTC standard lets it hold:
    /// ExifTool cuts a longer value there and says so, and readers that follow the MWG take the whole value
    /// from XMP. The date's IPTC copies are checked on their own.
    pub iptc: Option<(&'static str, usize)>,
    /// Other copies of the field that some programs write, which an Edit of it removes so that none keeps
    /// the old value: Windows' own tags, which Explorer shows, XMP copies of the EXIF tags, and a PNG
    /// file's own text.
    pub duplicates: &'static [&'static str],
    /// The value may hold line breaks: not keywords, and not a copyright notice, whose EXIF copy keeps a
    /// photographer's and an editor's notice apart with one.
    pub line_breaks: bool,
    /// A list of values (keywords) rather than one.
    pub list: bool,
    /// The value is a date and time ([`check_date`]).
    pub date: bool,
}

pub const FIELDS: [FieldSpec; 6] = [
    FieldSpec {
        field: MediaField::Title,
        tag: "XMP-dc:Title",
        mwg: false,
        check: ("XMP-dc", "Title"),
        exif: None,
        iptc: Some(("ObjectName", 64)),
        duplicates: &["EXIF:XPTitle", "PNG:Title"],
        line_breaks: true,
        list: false,
        date: false,
    },
    FieldSpec {
        field: MediaField::Description,
        tag: "MWG:Description",
        mwg: true,
        check: ("XMP-dc", "Description"),
        exif: Some("ImageDescription"),
        iptc: Some(("Caption-Abstract", 2000)),
        duplicates: &[
            "EXIF:XPComment",
            "XMP-tiff:ImageDescription",
            "PNG:Description",
        ],
        line_breaks: true,
        list: false,
        date: false,
    },
    FieldSpec {
        field: MediaField::Creator,
        tag: "MWG:Creator",
        mwg: true,
        check: ("XMP-dc", "Creator"),
        exif: Some("Artist"),
        iptc: Some(("By-line", 32)),
        duplicates: &["EXIF:XPAuthor", "XMP-tiff:Artist", "PNG:Author"],
        line_breaks: true,
        list: false,
        date: false,
    },
    FieldSpec {
        field: MediaField::Copyright,
        tag: "MWG:Copyright",
        mwg: true,
        check: ("XMP-dc", "Rights"),
        exif: Some("Copyright"),
        iptc: Some(("CopyrightNotice", 128)),
        duplicates: &["XMP-tiff:Copyright", "PNG:Copyright"],
        line_breaks: false,
        list: false,
        date: false,
    },
    FieldSpec {
        field: MediaField::Keywords,
        tag: "MWG:Keywords",
        mwg: true,
        check: ("XMP-dc", "Subject"),
        exif: None,
        iptc: Some(("Keywords", 64)),
        duplicates: &["EXIF:XPKeywords"],
        line_breaks: false,
        list: true,
        date: false,
    },
    FieldSpec {
        field: MediaField::DateTaken,
        tag: "MWG:DateTimeOriginal",
        mwg: true,
        check: ("XMP-photoshop", "DateCreated"),
        exif: None,
        iptc: None,
        duplicates: &["XMP-exif:DateTimeOriginal"],
        line_breaks: false,
        list: false,
        date: true,
    },
];

/// The field's name in plain words, for messages.
pub fn label(field: MediaField) -> &'static str {
    match field {
        MediaField::Title => "title",
        MediaField::Description => "description",
        MediaField::Creator => "creator",
        MediaField::Copyright => "copyright notice",
        MediaField::Keywords => "keywords",
        MediaField::DateTaken => "date taken",
    }
}

/// The tag (family 1 group, name) whose value a field shows when a file is inspected: for an MWG field the
/// composite tag ExifTool reconciles from the file's EXIF, IPTC and XMP copies (read with `-use MWG`),
/// otherwise the tag written.
pub fn shown_tag(field: MediaField) -> (&'static str, &'static str) {
    let spec = spec(field);
    match spec.tag.split_once(':') {
        Some(("MWG", name)) => ("MWG", name),
        _ => spec.check,
    }
}

pub fn spec(field: MediaField) -> &'static FieldSpec {
    // FIELDS lists every field once (tested), so the search always succeeds.
    FIELDS
        .iter()
        .find(|spec| spec.field == field)
        .unwrap_or(&FIELDS[0])
}

/// Tag names that do something other than store a value: rename, move or link the file, change its
/// times or permissions, read another file, or take values from JSON or CSV (E2). No catalogue tag may
/// be one of these (tested), and [`is_catalogue_tag`] refuses them too.
pub const DENIED_NAMES: [&str; 22] = [
    "FileName",
    "Directory",
    "HardLink",
    "SymLink",
    "TestName",
    "FilePermissions",
    "FileAttributes",
    "FileModifyDate",
    "FileCreateDate",
    "FileAccessDate",
    "FileInodeChangeDate",
    "FileUserID",
    "FileGroupID",
    "MDItemTags",
    "XAttrQuarantine",
    "Geotag",
    "Geosync",
    "Geotime",
    "json",
    "j",
    "csv",
    "all",
];

/// Groups whose tags describe the file in the file system rather than in its content.
pub const DENIED_GROUPS: [&str; 3] = ["System", "File", "ExifTool"];

/// A plain `Group:Tag` name that stores a value: letters, digits and `-` in the group, letters and digits
/// in the name, neither group nor name denied, and no operator character after it.
pub fn is_catalogue_tag(tag: &str) -> bool {
    let Some((group, name)) = tag.split_once(':') else {
        return false;
    };
    let group_ok = group.starts_with(|c: char| c.is_ascii_alphabetic())
        && group.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let name_ok = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric());
    group_ok
        && name_ok
        && !DENIED_GROUPS
            .iter()
            .any(|denied| denied.eq_ignore_ascii_case(group))
        && !DENIED_NAMES
            .iter()
            .any(|denied| denied.eq_ignore_ascii_case(name))
}

/// Longest text value, in characters.
pub const MAX_TEXT_CHARS: usize = 2000;
/// Most keywords, and the longest one.
pub const MAX_KEYWORDS: usize = 100;
pub const MAX_KEYWORD_CHARS: usize = 256;

/// One change to a field, as the frontend asks for it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum FieldChange {
    /// Gives a one-value field this value.
    Set { field: MediaField, value: String },
    /// Gives the keywords exactly these values, in this order.
    SetList {
        field: MediaField,
        values: Vec<String>,
    },
    /// Removes the field.
    Clear { field: MediaField },
}

impl FieldChange {
    pub fn field(&self) -> MediaField {
        match self {
            Self::Set { field, .. } | Self::SetList { field, .. } | Self::Clear { field } => *field,
        }
    }

    /// The values the change gives the field: none for a Clear.
    pub fn values(&self) -> &[String] {
        match self {
            Self::Set { value, .. } => std::slice::from_ref(value),
            Self::SetList { values, .. } => values,
            Self::Clear { .. } => &[],
        }
    }
}

/// An Edit of a media file.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaEditRequest {
    pub changes: Vec<FieldChange>,
}

impl MediaEditRequest {
    /// The request as MetaForge writes it: a date's `-00:00` offset, which [`check_date`] accepts and
    /// which names the same moment as `+00:00`, is given as `+00:00`, since ExifTool writes `+00:00` in
    /// some of the date's copies whichever it is given.
    pub fn normalized(&self) -> Self {
        let changes = self
            .changes
            .iter()
            .map(|change| match change {
                FieldChange::Set { field, value } if spec(*field).date => {
                    match value.strip_suffix("-00:00") {
                        Some(date_time) if date_time.len() == 19 => FieldChange::Set {
                            field: *field,
                            value: format!("{date_time}+00:00"),
                        },
                        _ => change.clone(),
                    }
                }
                other => other.clone(),
            })
            .collect();
        Self { changes }
    }
}

/// Checks a whole request: at least one change, each field once, the right kind of change for each field,
/// and every value allowed.
pub fn check_request(request: &MediaEditRequest) -> Result<(), AppError> {
    if request.changes.is_empty() {
        return Err(invalid("Nothing to change was given."));
    }
    let mut seen = Vec::new();
    for change in &request.changes {
        let field = change.field();
        if seen.contains(&field) {
            return Err(invalid("A field was given more than once."));
        }
        seen.push(field);
        let spec = spec(field);
        match change {
            FieldChange::Set { value, .. } => {
                if spec.list {
                    return Err(invalid("Keywords take a list of values."));
                }
                if spec.date {
                    check_date(value)?;
                } else {
                    check_text(value, MAX_TEXT_CHARS, spec.line_breaks)?;
                }
                // EXIF's copyright tag drops spaces at the end of the notice.
                if field == MediaField::Copyright && value.ends_with(' ') {
                    return Err(invalid("A copyright notice cannot end with a space."));
                }
            }
            FieldChange::SetList { values, .. } => {
                if !spec.list {
                    return Err(invalid("Only keywords take a list of values."));
                }
                if values.len() > MAX_KEYWORDS {
                    return Err(invalid(&format!(
                        "A file can be given at most {MAX_KEYWORDS} keywords here."
                    )));
                }
                for value in values {
                    check_text(value, MAX_KEYWORD_CHARS, false)?;
                }
            }
            FieldChange::Clear { .. } => {}
        }
    }
    Ok(())
}

fn invalid(message: &str) -> AppError {
    AppError::InvalidProperty(message.to_owned())
}

/// Text that may be written: not empty (removing a field is its own change), at most `max_chars`
/// characters, no NUL or other control character, except tab and, where `line_breaks` allows, CR and LF,
/// and no Unicode noncharacter.
pub fn check_text(value: &str, max_chars: usize, line_breaks: bool) -> Result<(), AppError> {
    if value.is_empty() {
        return Err(invalid(
            "A value cannot be empty. To remove a field, clear it instead.",
        ));
    }
    if value.chars().count() > max_chars {
        return Err(invalid(&format!(
            "A value can be at most {max_chars} characters long."
        )));
    }
    let allowed = |c: char| c == '\t' || (line_breaks && (c == '\n' || c == '\r'));
    if value.chars().any(|c| {
        (c.is_control() && !allowed(c)) || c == '\u{2028}' || c == '\u{2029}' || is_noncharacter(c)
    }) {
        return Err(invalid(if line_breaks {
            "A value cannot contain control characters other than tabs and line breaks, or Unicode \
             noncharacters."
        } else {
            "Keywords and copyright notices cannot contain line breaks, other control characters or Unicode \
             noncharacters."
        }));
    }
    Ok(())
}

/// The code points Unicode keeps out of text. ExifTool cannot give two of them back (U+FFFE and U+FFFF,
/// which its reading replaces), and XML does not allow them.
fn is_noncharacter(c: char) -> bool {
    let code = u32::from(c);
    (0xFDD0..=0xFDEF).contains(&code) || code & 0xFFFE == 0xFFFE
}

/// A date and time as EXIF writes it: `YYYY:MM:DD HH:MM:SS`, optionally followed by a UTC offset
/// (`+HH:MM`, `-HH:MM` or `Z`), with a real calendar date.
pub fn check_date(value: &str) -> Result<(), AppError> {
    parse_date(value)
        .map(|_| ())
        .ok_or_else(|| invalid("A date must look like 2024:05:31 14:30:00, optionally followed by a time zone such as +02:00."))
}

/// The parts of a date [`check_date`] accepts, and its offset text (empty when there is none).
pub fn parse_date(value: &str) -> Option<([u32; 6], &str)> {
    let bytes = value.as_bytes();
    if bytes.len() < 19 || !value.is_ascii() {
        return None;
    }
    let (main, offset) = value.split_at(19);
    let shape = main.as_bytes();
    let separators = [(4, b':'), (7, b':'), (10, b' '), (13, b':'), (16, b':')];
    if separators.iter().any(|(at, c)| shape[*at] != *c) {
        return None;
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let digits = &main[range];
        digits
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| digits.parse().ok())
            .flatten()
    };
    let parts = [
        number(0..4)?,
        number(5..7)?,
        number(8..10)?,
        number(11..13)?,
        number(14..16)?,
        number(17..19)?,
    ];
    let [year, month, day, hour, minute, second] = parts;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if year == 0 || day == 0 || day > days || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let offset_ok = match offset.as_bytes() {
        [] | [b'Z'] => true,
        [sign, h1, h2, b':', m1, m2]
            if (*sign == b'+' || *sign == b'-')
                && [h1, h2, m1, m2].iter().all(|b| b.is_ascii_digit()) =>
        {
            let digit = |b: &u8| u32::from(*b - b'0');
            let hours = digit(h1) * 10 + digit(h2);
            let minutes = digit(m1) * 10 + digit(m2);
            minutes <= 59 && (hours < 14 || (hours == 14 && minutes == 0))
        }
        _ => false,
    };
    offset_ok.then_some((parts, offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_has_one_safe_tag() {
        for (index, spec) in FIELDS.iter().enumerate() {
            assert!(is_catalogue_tag(spec.tag), "{}", spec.tag);
            assert_eq!(spec.mwg, spec.tag.starts_with("MWG:"), "{}", spec.tag);
            assert!(spec.check.0.starts_with("XMP-"), "{:?}", spec.check);
            assert!(
                FIELDS[..index]
                    .iter()
                    .all(|other| other.field != spec.field),
                "{:?} twice",
                spec.field
            );
            assert_eq!(super::spec(spec.field).tag, spec.tag);
            // What MetaForge writes itself is a catalogue tag too: an IPTC copy outside the MWG tags, and
            // the duplicates it removes.
            if let Some((name, limit)) = spec.iptc {
                assert!(limit > 0);
                assert!(
                    spec.mwg || is_catalogue_tag(&format!("IPTC:{name}")),
                    "{name}"
                );
            }
            if let Some(name) = spec.exif {
                assert!(is_catalogue_tag(&format!("EXIF:{name}")), "{name}");
            }
            for duplicate in spec.duplicates {
                assert!(is_catalogue_tag(duplicate), "{duplicate}");
            }
            assert!(!label(spec.field).is_empty());
        }
        assert_eq!(FIELDS.len(), 6);
        assert_eq!(shown_tag(MediaField::Title), ("XMP-dc", "Title"));
        assert_eq!(shown_tag(MediaField::Keywords), ("MWG", "Keywords"));
        assert_eq!(
            shown_tag(MediaField::DateTaken),
            ("MWG", "DateTimeOriginal")
        );
    }

    #[test]
    fn a_minus_zero_offset_is_written_as_plus_zero() {
        let date = |value: &str| FieldChange::Set {
            field: MediaField::DateTaken,
            value: value.to_owned(),
        };
        let title = FieldChange::Set {
            field: MediaField::Title,
            value: "Noon -00:00".to_owned(),
        };
        let request = MediaEditRequest {
            changes: vec![date("2024:05:31 14:30:00-00:00"), title.clone()],
        };
        assert!(check_request(&request).is_ok());
        assert_eq!(
            request.normalized().changes,
            [date("2024:05:31 14:30:00+00:00"), title]
        );
        for kept in [
            "2024:05:31 14:30:00+00:00",
            "2024:05:31 14:30:00-05:00",
            "2024:05:31 14:30:00Z",
            "2024:05:31 14:30:00",
        ] {
            let request = MediaEditRequest {
                changes: vec![date(kept)],
            };
            assert_eq!(request.normalized(), request, "{kept}");
        }
    }

    #[test]
    fn denied_and_malformed_tags_are_refused() {
        for name in DENIED_NAMES {
            assert!(!is_catalogue_tag(&format!("XMP-dc:{name}")), "{name}");
            assert!(
                !is_catalogue_tag(&format!("EXIF:{}", name.to_uppercase())),
                "{name}"
            );
        }
        for bad in [
            "Title",
            "System:FileName",
            "File:Comment",
            "exiftool:Warning",
            "XMP-dc:Title-",
            "XMP-dc:Title+",
            "XMP-dc:Title<",
            "XMP-dc:Title=x",
            "XMP-dc:Ti tle",
            "XMP-dc:Title\n-FileName=x",
            ":Title",
            "XMP-dc:",
            "-XMP-dc:Title",
            "XMP:dc:Title",
            "XMP-dc:*",
            "all:all",
        ] {
            assert!(!is_catalogue_tag(bad), "{bad:?}");
        }
        assert!(is_catalogue_tag("MWG:Description"));
        assert!(is_catalogue_tag("XMP-photoshop:DateCreated"));
    }

    #[test]
    fn text_values_keep_everything_but_control_characters() {
        for good in [
            "Line one\nLine two\r\n",
            "\n-FileName=x",
            "#[CSTR]$HOME @x \\n",
            "  leading and trailing spaces  ",
            "<x>=\"y\" & 'z'",
            "Ю тест 測試 🎉",
            "tab\there",
        ] {
            assert!(check_text(good, MAX_TEXT_CHARS, true).is_ok(), "{good:?}");
        }
        for bad in [
            "",
            "a\0b",
            "bell\u{7}",
            "esc\u{1b}[31m",
            "del\u{7f}",
            "next\u{85}line",
            "ls\u{2028}",
            "non\u{FFFE}character",
            "\u{FFFF}",
            "\u{FDD0}",
            "plane one \u{1FFFF}",
        ] {
            assert!(check_text(bad, MAX_TEXT_CHARS, true).is_err(), "{bad:?}");
        }
        // Next to the noncharacters, and the byte-order mark, which ExifTool keeps.
        for good in ["\u{FDCF}\u{FDF0}\u{FFFD}", "\u{FEFF}title", "\u{1FFFD}"] {
            assert!(check_text(good, MAX_TEXT_CHARS, true).is_ok(), "{good:?}");
        }
        assert!(check_text("a\nb", MAX_KEYWORD_CHARS, false).is_err());
        assert!(check_text(&"x".repeat(MAX_TEXT_CHARS), MAX_TEXT_CHARS, true).is_ok());
        assert!(check_text(&"x".repeat(MAX_TEXT_CHARS + 1), MAX_TEXT_CHARS, true).is_err());
        // Characters, not bytes.
        assert!(check_text(&"Ю".repeat(MAX_TEXT_CHARS), MAX_TEXT_CHARS, true).is_ok());
    }

    #[test]
    fn dates_must_be_real_and_in_exif_form() {
        for good in [
            "2024:05:31 14:30:00",
            "2024:02:29 00:00:00",
            "2000:02:29 23:59:59+14:00",
            "1999:12:31 23:59:59-05:30",
            "2024:05:31 14:30:00Z",
        ] {
            assert!(check_date(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "2024-05-31 14:30:00",
            "2024:05:31T14:30:00",
            "2023:02:29 00:00:00",
            "1900:02:29 00:00:00",
            "2024:13:01 00:00:00",
            "2024:00:10 00:00:00",
            "2024:04:31 00:00:00",
            "2024:05:31 24:00:00",
            "2024:05:31 14:60:00",
            "2024:05:31 14:30:60",
            "0000:01:01 00:00:00",
            "2024:05:31 14:30:00+15:00",
            "2024:05:31 14:30:00+14:30",
            "2024:05:31 14:30:00+0200",
            "2024:05:31 14:30:00 ",
            "2024:05:31 14:30",
            "+024:05:31 14:30:00",
            "2024:05:31 14:30:00\n-FileName=x",
            "２０２４:05:31 14:30:00",
        ] {
            assert!(check_date(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn requests_are_checked_whole() {
        let parse = |text: &str| serde_json::from_str::<MediaEditRequest>(text);
        let request = parse(
            r#"{"changes":[{"action":"set","field":"title","value":"Holiday"},{"action":"setList","field":"keywords","values":["a","b"]},{"action":"clear","field":"dateTaken"}]}"#,
        )
        .unwrap();
        assert!(check_request(&request).is_ok());

        for bad in [
            r#"{"changes":[]}"#,
            r#"{"changes":[{"action":"set","field":"title","value":"a"},{"action":"clear","field":"title"}]}"#,
            r#"{"changes":[{"action":"set","field":"keywords","value":"a"}]}"#,
            r#"{"changes":[{"action":"setList","field":"title","values":["a"]}]}"#,
            r#"{"changes":[{"action":"set","field":"dateTaken","value":"yesterday"}]}"#,
            r#"{"changes":[{"action":"setList","field":"keywords","values":["a\nb"]}]}"#,
            r#"{"changes":[{"action":"set","field":"title","value":""}]}"#,
            // A copyright notice is one line and does not end with a space: its EXIF copy would differ.
            r#"{"changes":[{"action":"set","field":"copyright","value":"A\nB"}]}"#,
            r#"{"changes":[{"action":"set","field":"copyright","value":"A\rB"}]}"#,
            r#"{"changes":[{"action":"set","field":"copyright","value":"A "}]}"#,
            r#"{"changes":[{"action":"set","field":"copyright","value":" "}]}"#,
        ] {
            let request = parse(bad).unwrap();
            assert!(check_request(&request).is_err(), "{bad}");
        }
        for good in [
            r#"{"changes":[{"action":"set","field":"copyright","value":" A\tB\t"}]}"#,
            r#"{"changes":[{"action":"set","field":"description","value":"A\r\nB "}]}"#,
            r#"{"changes":[{"action":"set","field":"creator","value":"A\nB "}]}"#,
        ] {
            let request = parse(good).unwrap();
            assert!(check_request(&request).is_ok(), "{good}");
        }
        // Unknown fields, actions and tag names never parse.
        for bad in [
            r#"{"changes":[{"action":"set","field":"FileName","value":"x"}]}"#,
            r#"{"changes":[{"action":"set","field":"title","value":"x","tag":"System:FileName"}]}"#,
            r#"{"changes":[{"action":"append","field":"title","value":"x"}]}"#,
            r#"{"changes":[],"extra":1}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let many: Vec<String> = (0..=MAX_KEYWORDS).map(|i| format!("k{i}")).collect();
        let request = MediaEditRequest {
            changes: vec![FieldChange::SetList {
                field: MediaField::Keywords,
                values: many,
            }],
        };
        assert!(check_request(&request).is_err());
    }
}
