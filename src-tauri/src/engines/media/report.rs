//! What the panel shows about a media file: its type and what MetaForge can do with it, what it reveals
//! (findings), the current values of the fields a person can change, and every tag (read-only, E2).

use serde::Serialize;

use crate::engines::exiftool::capability::{Capability, MediaKind};
use crate::engines::exiftool::catalog::{FIELDS, MediaField, shown_tag};
use crate::engines::exiftool::tags::{FileTags, Tag};

/// Most tags a report lists; a deep scan of a long video can read many thousands.
pub const MAX_TAGS: usize = 20_000;
/// Longest value a report gives in full, in characters.
pub const MAX_VALUE_CHARS: usize = 2000;
/// Most examples a finding names.
const MAX_EXAMPLES: usize = 6;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaReport {
    /// ExifTool's name for the type (`JPEG`, `MP4`...), or empty when it did not recognise the file.
    pub file_type: String,
    pub mime_type: String,
    pub capability: Capability,
    pub findings: Vec<Finding>,
    /// The fields a person can change, with their current values (images that can be edited only).
    pub fields: Vec<FieldValue>,
    pub tags: Vec<TagRow>,
    /// More tags than [`MAX_TAGS`] were read; the rest are not listed.
    pub tags_truncated: bool,
    /// ExifTool's warnings about the file.
    pub warnings: Vec<String>,
    /// Embedded and timed metadata (`-ee`) was read.
    pub deep_scan: bool,
}

/// One tag, as the read-only table shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagRow {
    /// Family 0 group: the kind of metadata.
    pub group: String,
    /// Family 1 group: where in the file.
    pub location: String,
    /// Family 2 group: ExifTool's category.
    pub category: String,
    /// Family 3 group: `Main` for the file itself, `Doc1`... for an embedded document or a sample of
    /// timed metadata.
    pub document: String,
    pub name: String,
    pub description: String,
    pub value: String,
    /// The number behind the value, when ExifTool gives one that differs.
    pub number: Option<String>,
    /// The value was longer than [`MAX_VALUE_CHARS`] and is cut there.
    pub value_truncated: bool,
}

/// What a file reveals, by kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FindingKind {
    /// GPS and place names.
    Location,
    /// Names of people: authors, owners, copyright holders.
    People,
    /// Camera and device make, model, serial numbers and settings.
    Device,
    /// Camera makers' own notes.
    MakerNotes,
    /// Dates and times.
    Dates,
    /// Embedded previews and thumbnails, which can show what was cropped or edited out.
    Previews,
    /// Titles, descriptions, comments and keywords.
    Descriptions,
    /// Editing software and history.
    History,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub kind: FindingKind,
    pub count: usize,
    /// Descriptions of a few of the tags.
    pub examples: Vec<String>,
}

/// A field's current value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldValue {
    pub field: MediaField,
    /// The values (one for most fields, any number of keywords); empty when the file has none.
    pub values: Vec<String>,
}

/// Groups that describe the reading rather than the file's own metadata: ExifTool's computed tags, its
/// messages and the file's type and size. A JPEG's comment, which ExifTool puts with those, is the file's.
fn is_about_the_reading(tag: &Tag) -> bool {
    match tag.family0.as_str() {
        "Composite" | "ExifTool" | "System" => true,
        "File" => tag.name != "Comment",
        _ => false,
    }
}

const DESCRIPTION_NAMES: [&str; 23] = [
    "ImageDescription",
    "Description",
    "Caption-Abstract",
    "Title",
    "ObjectName",
    "Headline",
    "Comment",
    "UserComment",
    "XPComment",
    "XPTitle",
    "XPSubject",
    "XPKeywords",
    "Keywords",
    "Subject",
    "Label",
    "DocumentName",
    "PageName",
    "SecurityClassification",
    "ReelName",
    "Instructions",
    "TransmissionReference",
    "PStringCaption",
    "WorkflowURL",
];

const HISTORY_NAMES: [&str; 27] = [
    "ImageID",
    "Software",
    "CreatorTool",
    "ProcessingSoftware",
    "HostComputer",
    "History",
    "DocumentID",
    "InstanceID",
    "OriginalDocumentID",
    "DocumentAncestors",
    "DerivedFrom",
    "Encoder",
    "EncodingSettings",
    "ImageHistory",
    "ImageUniqueID",
    "Identifier",
    "RawFile",
    "RawFileName",
    "OriginalRawFileName",
    "OriginalRawFileData",
    "RawDataUniqueID",
    "PreservedFileName",
    "AutoSaveFilePath",
    "URL_List",
    "LightroomWorkflow",
    "ImageReadyVariables",
    "ImageReadyDataSets",
];

/// Tags that tell which camera, lens, printer or other device made or handled the picture, whatever group
/// ExifTool puts them in: many EXIF and Photoshop ones have the family 2 group `Image`.
const DEVICE_NAMES: [&str; 23] = [
    "SerialNumber",
    "CameraSerialNumber",
    "BodySerialNumber",
    "InternalSerialNumber",
    "LensSerialNumber",
    "LensMake",
    "LensModel",
    "Lens",
    "LensID",
    "LensInfo",
    "UniqueCameraModel",
    "LocalizedCameraModel",
    "CameraLabel",
    "CameraModelID",
    "ImageNumber",
    "SEMInfo",
    "TargetPrinter",
    "WindowsDEVMODE",
    "MacintoshPrintInfo",
    "MacintoshNSPrintInfo",
    "PrintInfo",
    "PrintInfo2",
    "PrintStyle",
];

/// Tags that name a person, whatever group ExifTool puts them in.
const PEOPLE_NAMES: [&str; 2] = ["OwnerName", "CameraOwnerName"];

/// Colour tags of an image's first directory that ExifTool puts with the camera's (family 2 `Camera`):
/// they say how to show the colours, not which camera took the picture.
const COLOUR_NAMES: [&str; 2] = ["WhitePoint", "PrimaryChromaticities"];

/// The kinds of finding a tag counts towards.
pub fn kinds_of(tag: &Tag) -> Vec<FindingKind> {
    // A colour profile describes colours (its own date and maker are the profile's, not the picture's),
    // and Strip keeps it unless asked otherwise.
    if is_about_the_reading(tag)
        || tag.family0 == "ICC_Profile"
        || (tag.family0 == "EXIF" && COLOUR_NAMES.contains(&tag.name.as_str()))
    {
        return Vec::new();
    }
    let mut kinds = Vec::new();
    match tag.family2.as_str() {
        "Location" => kinds.push(FindingKind::Location),
        "Author" => kinds.push(FindingKind::People),
        "Camera" | "Device" => kinds.push(FindingKind::Device),
        "Time" => kinds.push(FindingKind::Dates),
        "Preview" => kinds.push(FindingKind::Previews),
        _ => {}
    }
    if tag.family0 == "MakerNotes" {
        kinds.push(FindingKind::MakerNotes);
    }
    if DEVICE_NAMES.contains(&tag.name.as_str()) {
        kinds.push(FindingKind::Device);
    }
    if PEOPLE_NAMES.contains(&tag.name.as_str()) {
        kinds.push(FindingKind::People);
    }
    let base = tag.name.split('-').next().unwrap_or(&tag.name);
    if DESCRIPTION_NAMES.contains(&tag.name.as_str()) || DESCRIPTION_NAMES.contains(&base) {
        kinds.push(FindingKind::Descriptions);
    }
    if HISTORY_NAMES.contains(&tag.name.as_str())
        || tag.name.starts_with("History")
        || tag.name.starts_with("DerivedFrom")
    {
        kinds.push(FindingKind::History);
    }
    kinds.sort();
    kinds.dedup();
    kinds
}

pub fn findings(tags: &FileTags) -> Vec<Finding> {
    let mut found: Vec<Finding> = Vec::new();
    for tag in &tags.tags {
        for kind in kinds_of(tag) {
            let finding = match found.iter_mut().find(|finding| finding.kind == kind) {
                Some(finding) => finding,
                None => {
                    found.push(Finding {
                        kind,
                        count: 0,
                        examples: Vec::new(),
                    });
                    let last = found.len() - 1;
                    &mut found[last]
                }
            };
            finding.count += 1;
            let label = if tag.description.is_empty() {
                tag.name.clone()
            } else {
                tag.description.clone()
            };
            if finding.examples.len() < MAX_EXAMPLES && !finding.examples.contains(&label) {
                finding.examples.push(label);
            }
        }
    }
    found.sort_by_key(|finding| finding.kind);
    found
}

/// The current values of the fields a person can change.
pub fn field_values(tags: &FileTags) -> Vec<FieldValue> {
    FIELDS
        .iter()
        .map(|spec| {
            let (family1, name) = shown_tag(spec.field);
            let values = tags
                .find(family1, name)
                .next()
                .map(|tag| {
                    if spec.list {
                        tag.value.items()
                    } else {
                        vec![tag.text()]
                    }
                })
                .unwrap_or_default();
            FieldValue {
                field: spec.field,
                values,
            }
        })
        .collect()
}

fn row(tag: &Tag) -> TagRow {
    let (value, value_truncated) = cut(&tag.text());
    TagRow {
        group: tag.family0.clone(),
        location: tag.family1.clone(),
        category: tag.family2.clone(),
        document: tag.document.clone(),
        name: tag.name.clone(),
        description: tag.description.clone(),
        value,
        number: tag.number.as_ref().map(|number| cut(&number.display()).0),
        value_truncated,
    }
}

fn cut(text: &str) -> (String, bool) {
    match text.char_indices().nth(MAX_VALUE_CHARS) {
        Some((at, _)) => (text[..at].to_owned(), true),
        None => (text.to_owned(), false),
    }
}

/// ExifTool's warnings and errors about the file, with the private copy's name taken out.
pub fn messages(tags: &FileTags, private_name: &str) -> Vec<String> {
    tags.errors()
        .chain(tags.warnings())
        .map(|tag| {
            let text = tag.text().replace(private_name, "the file");
            cut(&text).0
        })
        .collect()
}

pub fn build(
    tags: &FileTags,
    capability: Capability,
    private_name: &str,
    deep_scan: bool,
) -> MediaReport {
    let file_type = tags
        .first_in("File", "FileType")
        .map(Tag::text)
        .unwrap_or_default();
    let mime_type = tags
        .first_in("File", "MIMEType")
        .map(Tag::text)
        .unwrap_or_default();
    let fields = if capability.can_edit && capability.kind == MediaKind::Image {
        field_values(tags)
    } else {
        Vec::new()
    };
    let rows: Vec<TagRow> = tags
        .tags
        .iter()
        .filter(|tag| tag.family0 != "ExifTool")
        .take(MAX_TAGS)
        .map(row)
        .collect();
    let listed = tags
        .tags
        .iter()
        .filter(|tag| tag.family0 != "ExifTool")
        .count();
    MediaReport {
        file_type,
        mime_type,
        findings: findings(tags),
        fields,
        tags_truncated: listed > rows.len(),
        tags: rows,
        warnings: messages(tags, private_name),
        deep_scan,
        capability,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::exiftool::tags::Value;

    fn tag(family0: &str, family1: &str, family2: &str, name: &str, value: Value) -> Tag {
        Tag {
            family0: family0.into(),
            family1: family1.into(),
            family2: family2.into(),
            document: "Main".into(),
            copy: None,
            name: name.into(),
            description: format!("{name} description"),
            value,
            number: None,
        }
    }

    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }

    fn sample() -> FileTags {
        FileTags {
            source: "media-input.metaforge.tmp.0123456789abcdef.jpg".into(),
            tags: vec![
                tag("File", "File", "Other", "FileType", text("JPEG")),
                tag("File", "File", "Other", "MIMEType", text("image/jpeg")),
                tag("File", "File", "Image", "ImageWidth", text("8")),
                tag("File", "File", "Image", "Comment", text("Shot at home")),
                tag("EXIF", "GPS", "Location", "GPSLatitude", text("48 deg")),
                tag("EXIF", "IFD0", "Camera", "Make", text("SynthCam")),
                tag("EXIF", "IFD0", "Author", "Artist", text("Alex")),
                tag(
                    "EXIF",
                    "ExifIFD",
                    "Time",
                    "DateTimeOriginal",
                    text("2026:01:02 03:04:05"),
                ),
                tag(
                    "EXIF",
                    "IFD1",
                    "Preview",
                    "ThumbnailImage",
                    text("(Binary data 9 bytes)"),
                ),
                tag("MakerNotes", "Canon", "Camera", "SerialNumber", text("123")),
                tag("XMP", "XMP-dc", "Image", "Title-de", text("Urlaub")),
                tag("XMP", "XMP-xmpMM", "Other", "HistoryAction", text("saved")),
                tag(
                    "ICC_Profile",
                    "ICC-header",
                    "Time",
                    "ProfileDateTime",
                    text("2007:07:25 00:05:37"),
                ),
                tag("IFD0", "IFD0", "Image", "Software", text("Editor 1")),
                tag(
                    "Composite",
                    "Composite",
                    "Location",
                    "GPSPosition",
                    text("48 deg"),
                ),
                tag(
                    "Composite",
                    "MWG",
                    "Author",
                    "Creator",
                    Value::List(vec![text("Alex")]),
                ),
                tag(
                    "Composite",
                    "MWG",
                    "Image",
                    "Keywords",
                    Value::List(vec![text("a"), text("b")]),
                ),
                tag(
                    "ExifTool",
                    "ExifTool",
                    "ExifTool",
                    "Warning",
                    text("[minor] Odd thing in media-input.metaforge.tmp.0123456789abcdef.jpg"),
                ),
            ],
        }
    }

    #[test]
    fn findings_follow_exiftool_categories_and_skip_computed_tags() {
        let found = findings(&sample());
        let count = |kind| {
            found
                .iter()
                .find(|finding| finding.kind == kind)
                .map_or(0, |finding| finding.count)
        };
        // The composite GPS position repeats the GPS tag and is not counted again.
        assert_eq!(count(FindingKind::Location), 1);
        assert_eq!(count(FindingKind::People), 1);
        assert_eq!(count(FindingKind::Device), 2);
        assert_eq!(count(FindingKind::MakerNotes), 1);
        assert_eq!(count(FindingKind::Dates), 1);
        assert_eq!(count(FindingKind::Previews), 1);
        // The title and the JPEG comment; not the file's own description of its type and size.
        assert_eq!(count(FindingKind::Descriptions), 2);
        assert_eq!(count(FindingKind::History), 2);
        let sorted: Vec<FindingKind> = found.iter().map(|finding| finding.kind).collect();
        let mut expected = sorted.clone();
        expected.sort();
        assert_eq!(sorted, expected);
    }

    #[test]
    fn identifying_tags_count_whatever_their_group() {
        // ExifTool files these with the picture's own tags (family 2 `Image`).
        let kinds = |family0: &str, family1: &str, name: &str| {
            kinds_of(&tag(family0, family1, "Image", name, text("x")))
        };
        assert_eq!(kinds("EXIF", "ExifIFD", "OwnerName"), [FindingKind::People]);
        assert_eq!(kinds("EXIF", "IFD0", "SerialNumber"), [FindingKind::Device]);
        assert_eq!(kinds("EXIF", "ExifIFD", "LensModel"), [FindingKind::Device]);
        assert_eq!(
            kinds("EXIF", "IFD0", "TargetPrinter"),
            [FindingKind::Device]
        );
        assert_eq!(
            kinds("EXIF", "IFD0", "OriginalRawFileName"),
            [FindingKind::History]
        );
        assert_eq!(
            kinds("EXIF", "IFD0", "SecurityClassification"),
            [FindingKind::Descriptions]
        );
        assert_eq!(
            kinds("Photoshop", "Photoshop", "WindowsDEVMODE"),
            [FindingKind::Device]
        );
        assert_eq!(
            kinds("Photoshop", "Photoshop", "AutoSaveFilePath"),
            [FindingKind::History]
        );
        assert_eq!(
            kinds("Photoshop", "Photoshop", "PStringCaption"),
            [FindingKind::Descriptions]
        );
        // Colour tags ExifTool files with the camera's say nothing about the camera.
        assert!(kinds_of(&tag("EXIF", "IFD0", "Camera", "WhitePoint", text("0.31"))).is_empty());
        assert!(kinds("EXIF", "IFD0", "ImageWidth").is_empty());
    }

    #[test]
    fn report_lists_tags_fields_and_cleaned_messages() {
        let capability = Capability {
            kind: MediaKind::Image,
            can_edit: true,
            can_strip: true,
            reason: None,
        };
        let report = build(
            &sample(),
            capability,
            "media-input.metaforge.tmp.0123456789abcdef.jpg",
            false,
        );
        assert_eq!(report.file_type, "JPEG");
        assert_eq!(report.mime_type, "image/jpeg");
        assert_eq!(report.tags.len(), 17);
        assert!(report.tags.iter().all(|row| row.group != "ExifTool"));
        assert_eq!(report.warnings, ["[minor] Odd thing in the file"]);
        let creator = report
            .fields
            .iter()
            .find(|field| field.field == MediaField::Creator)
            .unwrap();
        assert_eq!(creator.values, ["Alex"]);
        let keywords = report
            .fields
            .iter()
            .find(|field| field.field == MediaField::Keywords)
            .unwrap();
        assert_eq!(keywords.values, ["a", "b"]);
        let title = report
            .fields
            .iter()
            .find(|field| field.field == MediaField::Title)
            .unwrap();
        assert!(title.values.is_empty());
    }

    #[test]
    fn long_values_are_cut_at_a_character_boundary() {
        let long = "Ю".repeat(MAX_VALUE_CHARS + 5);
        let (value, truncated) = cut(&long);
        assert!(truncated);
        assert_eq!(value.chars().count(), MAX_VALUE_CHARS);
        assert_eq!(cut("short"), ("short".to_owned(), false));
    }
}
