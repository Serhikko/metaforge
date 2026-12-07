//! What MetaForge does with each kind of media file (E1, E15, ADR-001): the v1 policy, intersected with
//! the file types the bundled ExifTool can write (`-listwf`, read once).

use std::collections::BTreeSet;

use serde::Serialize;

/// Images MetaForge inspects, edits and strips: ExifTool's `FileType` names.
pub const EDITABLE_IMAGES: [&str; 9] = [
    "JPEG", "PNG", "WEBP", "HEIC", "AVIF", "TIFF", "GIF", "JXL", "PSD",
];
/// Videos MetaForge inspects and strips of their container tags.
pub const STRIPPABLE_VIDEOS: [&str; 2] = ["MP4", "MOV"];

/// Audio that ExifTool reads but v1 only inspects.
const AUDIO: [&str; 9] = [
    "MP3", "FLAC", "WAV", "OGG", "OPUS", "AAC", "AIFF", "M4A", "WMA",
];
/// Matroska, which ExifTool cannot write.
const MATROSKA: [&str; 2] = ["MKV", "WEBM"];
/// Camera raw formats, which ExifTool can write but v1 only inspects: a damaged raw file cannot be
/// recovered (E15).
const RAW: [&str; 30] = [
    "3FR", "ARI", "ARQ", "ARW", "CR2", "CR3", "CRW", "CIFF", "DCR", "DNG", "ERF", "FFF", "GPR",
    "IIQ", "K25", "KDC", "MEF", "MOS", "MRW", "NEF", "NRW", "ORF", "ORI", "PEF", "RAF", "RAW",
    "RW2", "RWL", "SR2", "SRW",
];

/// ExifTool's name for an animated PNG file. Its picture data hash covers only the first frame, so
/// MetaForge cannot check that a write kept the others.
const ANIMATED_PNG: &str = "APNG";

/// ExifTool's `FileType` in capitals, with the words it adds for some variants taken off: an extended WebP
/// file (`Extended WEBP`: one with metadata, transparency or animation) and a lossless one (`WEBP
/// (lossless)`) are WebP files, and a bare JPEG XL codestream (`JXL Codestream`) is a JPEG XL file.
pub fn base_type(file_type: &str) -> String {
    let upper = file_type.trim().to_ascii_uppercase();
    match upper.as_str() {
        "EXTENDED WEBP" | "WEBP (LOSSLESS)" | "EXTENDED WEBP (LOSSLESS)" => "WEBP".to_owned(),
        "JXL CODESTREAM" => "JXL".to_owned(),
        _ => upper,
    }
}

/// The kind of media, as the panel shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    Other,
}

/// What MetaForge can do with one file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub kind: MediaKind,
    /// Change the curated fields (images only).
    pub can_edit: bool,
    /// Remove metadata: everything an image can lose, or a video's container tags.
    pub can_strip: bool,
    /// Why the file can only be inspected, when it can.
    pub reason: Option<String>,
}

/// The file extensions the bundled ExifTool can write, as `-listwf` lists them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WritableTypes(BTreeSet<String>);

impl WritableTypes {
    pub fn contains(&self, extension: &str) -> bool {
        self.0.contains(&extension.to_ascii_uppercase())
    }
}

/// Reads `exiftool -listwf`: a heading line, then extensions separated by spaces. `None` when the output
/// does not look like that, or lists none of the types MetaForge writes.
pub fn parse_listwf(stdout: &[u8]) -> Option<WritableTypes> {
    let text = String::from_utf8_lossy(stdout);
    let mut lines = text.lines();
    if !lines
        .next()?
        .trim_start()
        .starts_with("Writable file extensions")
    {
        return None;
    }
    let extensions: BTreeSet<String> = lines
        .flat_map(str::split_whitespace)
        .filter(|word| {
            word.len() <= 8
                && word
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        })
        .map(str::to_owned)
        .collect();
    let writable = WritableTypes(extensions);
    ["JPG", "PNG", "MP4"]
        .iter()
        .all(|extension| writable.contains(extension))
        .then_some(writable)
}

/// What can be done with a file ExifTool identified as `file_type` (its `FileType`), whose usual extension
/// is `extension` (its `FileTypeExtension`). `bare_jxl` marks a JPEG XL file that is a bare codestream:
/// ExifTool would have to wrap it in a container to write it, which MetaForge does not do.
pub fn capability(
    file_type: &str,
    extension: &str,
    writable: &WritableTypes,
    bare_jxl: bool,
) -> Capability {
    let file_type = base_type(file_type);
    let is = |list: &[&str]| list.contains(&file_type.as_str());
    let inspect_only = |kind: MediaKind, reason: &str| Capability {
        kind,
        can_edit: false,
        can_strip: false,
        reason: Some(reason.to_owned()),
    };
    let can_write = !extension.is_empty() && writable.contains(extension);
    if is(&EDITABLE_IMAGES) {
        if bare_jxl {
            return inspect_only(
                MediaKind::Image,
                "This JPEG XL file is a bare image stream. Writing metadata to it would mean rewrapping it \
                 in a container, so MetaForge only shows what it carries.",
            );
        }
        if !can_write {
            return inspect_only(
                MediaKind::Image,
                "The bundled ExifTool cannot write this kind of image, so MetaForge only shows what it carries.",
            );
        }
        return Capability {
            kind: MediaKind::Image,
            can_edit: true,
            can_strip: true,
            reason: None,
        };
    }
    if is(&STRIPPABLE_VIDEOS) {
        if !can_write {
            return inspect_only(
                MediaKind::Video,
                "The bundled ExifTool cannot write this kind of video, so MetaForge only shows what it carries.",
            );
        }
        return Capability {
            kind: MediaKind::Video,
            can_edit: false,
            can_strip: true,
            reason: None,
        };
    }
    if is(&AUDIO) {
        return inspect_only(
            MediaKind::Audio,
            "MetaForge 1.0 shows the metadata of audio files but does not change them.",
        );
    }
    if is(&MATROSKA) {
        return inspect_only(
            MediaKind::Video,
            "ExifTool cannot write Matroska and WebM files, so MetaForge only shows what they carry.",
        );
    }
    if is(&RAW) {
        return inspect_only(
            MediaKind::Image,
            "Camera raw files are only inspected: a raw file damaged by a write cannot be recovered.",
        );
    }
    if file_type == ANIMATED_PNG {
        return inspect_only(
            MediaKind::Image,
            "MetaForge cannot yet check that a change keeps every frame of an animated PNG, so it only \
             shows what the file carries.",
        );
    }
    inspect_only(
        MediaKind::Other,
        "MetaForge 1.0 does not change this kind of file; it only shows what it carries.",
    )
}

/// For a file ExifTool reads as TIFF but whose content is a camera's raw sensor data (a colour filter
/// array or linear raw image, or DNG tags): only inspected, as raw formats are (E15).
pub fn raw_in_tiff() -> Capability {
    Capability {
        kind: MediaKind::Image,
        can_edit: false,
        can_strip: false,
        reason: Some(
            "This file holds a camera's raw sensor data. Camera raw files are only inspected: a raw file \
             damaged by a write cannot be recovered."
                .to_owned(),
        ),
    }
}

/// For an AVIF file that holds an image sequence (an animation): ExifTool reads it as AVIF but gives no
/// picture data hash for its frames, so, as for an animated PNG, MetaForge cannot check that a change
/// keeps them.
pub fn avif_sequence() -> Capability {
    Capability {
        kind: MediaKind::Image,
        can_edit: false,
        can_strip: false,
        reason: Some(
            "MetaForge cannot yet check that a change keeps every frame of an animated AVIF, so it only \
             shows what the file carries."
                .to_owned(),
        ),
    }
}

/// Whether `head` (the start of a file) is a bare JPEG XL codestream rather than one in its container.
pub fn is_bare_jxl(head: &[u8]) -> bool {
    head.starts_with(&[0xFF, 0x0A])
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTWF: &str = "Writable file extensions:\n  360 3G2 AVIF GIF HEIC HEIF JPEG JPG JXL MOV MP4\r\n  PNG PSD TIF TIFF WEBP DNG CR2 M4A\n";

    #[test]
    fn listwf_is_read_and_checked() {
        let writable = parse_listwf(LISTWF.as_bytes()).unwrap();
        for extension in [
            "jpg", "JPG", "png", "tif", "webp", "heic", "avif", "gif", "jxl", "psd", "mp4", "mov",
        ] {
            assert!(writable.contains(extension), "{extension}");
        }
        assert!(!writable.contains("mkv"));
        assert!(parse_listwf(b"").is_none());
        assert!(parse_listwf(b"Error: something\n JPG PNG MP4\n").is_none());
        assert!(parse_listwf(b"Writable file extensions:\n  GIF\n").is_none());
    }

    #[test]
    fn policy_meets_what_exiftool_writes() {
        let writable = parse_listwf(LISTWF.as_bytes()).unwrap();
        let jpeg = capability("JPEG", "jpg", &writable, false);
        assert!(jpeg.can_edit && jpeg.can_strip && jpeg.reason.is_none());
        assert_eq!(jpeg.kind, MediaKind::Image);
        for (file_type, extension) in [
            ("PNG", "png"),
            ("WEBP", "webp"),
            ("HEIC", "heic"),
            ("AVIF", "avif"),
            ("TIFF", "tif"),
            ("GIF", "gif"),
            ("JXL", "jxl"),
            ("PSD", "psd"),
        ] {
            let found = capability(file_type, extension, &writable, false);
            assert!(found.can_edit && found.can_strip, "{file_type}");
        }
        let video = capability("MP4", "mp4", &writable, false);
        assert_eq!(video.kind, MediaKind::Video);
        assert!(video.can_strip && !video.can_edit);
        assert!(capability("MOV", "mov", &writable, false).can_strip);

        // Inspect-only: writable by ExifTool but outside the policy, or not writable at all.
        for (file_type, extension, kind) in [
            ("DNG", "dng", MediaKind::Image),
            ("CR2", "cr2", MediaKind::Image),
            ("M4A", "m4a", MediaKind::Audio),
            ("MP3", "mp3", MediaKind::Audio),
            ("MKV", "mkv", MediaKind::Video),
            ("HEIF", "heif", MediaKind::Other),
            ("ZIP", "zip", MediaKind::Other),
        ] {
            let found = capability(file_type, extension, &writable, false);
            assert!(!found.can_edit && !found.can_strip, "{file_type}");
            assert!(found.reason.is_some(), "{file_type}");
            assert_eq!(found.kind, kind, "{file_type}");
        }
        // In the policy but not in this ExifTool's list.
        let without_webp = parse_listwf(b"Writable file extensions:\n JPG PNG MP4\n").unwrap();
        assert!(!capability("WEBP", "webp", &without_webp, false).can_strip);
        // A bare JPEG XL codestream.
        assert!(!capability("JXL", "jxl", &writable, true).can_edit);
        assert!(!capability("JXL Codestream", "jxl", &writable, true).can_edit);
        assert!(is_bare_jxl(&[0xFF, 0x0A, 0x00]));
        assert!(!is_bare_jxl(b"\0\0\0\x0cJXL \r\n\x87\n"));
        // The names ExifTool gives some variants.
        for variant in [
            "Extended WEBP",
            "WEBP (lossless)",
            "Extended WEBP (lossless)",
        ] {
            let found = capability(variant, "webp", &writable, false);
            assert!(found.can_edit && found.can_strip, "{variant}");
        }
        let animated = capability("APNG", "png", &writable, false);
        assert!(!animated.can_edit && !animated.can_strip);
        assert_eq!(animated.kind, MediaKind::Image);
        assert!(animated.reason.unwrap().contains("animated PNG"));
    }

    #[test]
    fn variant_names_come_down_to_their_type() {
        for (file_type, base) in [
            ("Extended WEBP", "WEBP"),
            ("WEBP (lossless)", "WEBP"),
            ("Extended WEBP (lossless)", "WEBP"),
            ("JXL Codestream", "JXL"),
            ("jpeg", "JPEG"),
            (" TIFF ", "TIFF"),
            ("APNG", "APNG"),
            ("", ""),
        ] {
            assert_eq!(base_type(file_type), base, "{file_type}");
        }
    }
}
