//! Milestone M5 integration tests: the media engine with the real bundled ExifTool 13.64.
//!
//! Every picture and video here is synthetic and made by the test itself: JPEG, PNG, GIF, TIFF and WebP
//! pictures with the `image` crate, Photoshop files, MP4 and QuickTime videos and a WAV file box by box,
//! and their metadata written by running the bundled ExifTool directly (not through MetaForge), but for
//! one EXIF block with a camera maker's note, written byte by byte. All
//! names, places and values are fictional. The tests need ExifTool installed by
//! `scripts/fetch-exiftool.ps1`: they are skipped without it locally and fail without it in CI.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(windows)]
use std::sync::atomic::Ordering;
#[cfg(windows)]
use std::thread;
#[cfg(windows)]
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgb, RgbImage};
use metaforge_lib::engines::exiftool::capability::MediaKind;
use metaforge_lib::engines::exiftool::catalog::{FieldChange, MediaEditRequest, MediaField};
#[cfg(windows)]
use metaforge_lib::engines::exiftool::launch_spec;
#[cfg(windows)]
use metaforge_lib::engines::exiftool::sidecar::run_once;
use metaforge_lib::engines::media::report::FindingKind;
use metaforge_lib::engines::media::{
    MediaReport, MediaService, MediaStripRequest, inspect_media, prepare_media_strip,
    save_media_edit, save_media_strip,
};
use metaforge_lib::error::AppError;
use metaforge_lib::prepared::commit_checked;
use metaforge_lib::registry::{FileId, FileRegistry, Registration};
use metaforge_lib::safety::replace::{ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps};
use metaforge_lib::safety::staging::StagingJournal;
use serde_json::Value;
use serde_json::value::RawValue;

fn exiftool_program() -> Option<PathBuf> {
    let program = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("resources")
        .join("exiftool")
        .join("exiftool.exe");
    if program.is_file() {
        return Some(program);
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "ExifTool must be installed in CI (scripts/fetch-exiftool.ps1)"
    );
    eprintln!("skipped: run scripts/fetch-exiftool.ps1 to install ExifTool");
    None
}

/// A scratch folder per test: `docs/` for the files, `sidecar/` for the engine's private folders.
struct Scratch {
    root: PathBuf,
    exiftool: PathBuf,
    service: MediaService,
    registry: FileRegistry,
    journal: Arc<StagingJournal>,
}

impl Scratch {
    fn new(label: &str) -> Option<Self> {
        let exiftool = exiftool_program()?;
        let root =
            std::env::temp_dir().join(format!("metaforge-m5-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("docs")).unwrap();
        let service = MediaService::new(Some(exiftool.clone()), &root.join("sidecar"));
        let journal = Arc::new(StagingJournal::open(root.join("journal")));
        Some(Self {
            root,
            exiftool,
            service,
            registry: FileRegistry::default(),
            journal,
        })
    }

    fn docs(&self) -> PathBuf {
        self.root.join("docs")
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.docs().join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn add(&self, path: &Path) -> FileId {
        let Registration::Added(summary) = self.registry.register(path).unwrap() else {
            panic!("expected a new registration");
        };
        FileId::parse(&summary.id).unwrap()
    }

    fn inspect(&self, id: FileId, deep_scan: bool) -> Result<MediaReport, AppError> {
        inspect_media(&self.service, &self.registry, id, false, deep_scan)
    }

    fn strip_to(
        &self,
        id: FileId,
        request: &MediaStripRequest,
        mode: SaveMode,
    ) -> Result<ReplaceOutcome, SaveError> {
        save_media_strip(
            &self.service,
            &self.journal,
            &self.registry,
            id,
            request,
            mode,
            TargetOsTimestamps::default(),
            false,
            &AtomicBool::new(false),
        )
    }

    fn strip(&self, id: FileId) -> Result<ReplaceOutcome, SaveError> {
        self.strip_to(id, &MediaStripRequest::default(), copy_mode("_clean"))
    }

    fn edit_to(
        &self,
        id: FileId,
        request: &MediaEditRequest,
        mode: SaveMode,
    ) -> Result<ReplaceOutcome, SaveError> {
        save_media_edit(
            &self.service,
            &self.journal,
            &self.registry,
            id,
            request,
            mode,
            TargetOsTimestamps::default(),
            false,
            &AtomicBool::new(false),
        )
    }

    fn edit(&self, id: FileId, request: &MediaEditRequest) -> Result<ReplaceOutcome, SaveError> {
        self.edit_to(id, request, copy_mode("_edited"))
    }

    /// Runs the bundled ExifTool directly, in `docs/`, to prepare a test file or read one independently of
    /// the engine. Its configuration file is disabled, as the engine does.
    fn exiftool(&self, args: &[&OsStr]) -> std::process::Output {
        Command::new(&self.exiftool)
            .arg("-config")
            .arg("")
            .args(args)
            .current_dir(self.docs())
            .output()
            .unwrap()
    }

    /// Writes metadata into a test file in place (setup only: the engine itself never writes the original).
    fn plant(&self, path: &Path, args: &[&str]) {
        let mut all: Vec<&OsStr> = vec![OsStr::new("-overwrite_original")];
        all.extend(args.iter().map(OsStr::new));
        all.push(path.as_os_str());
        let output = self.exiftool(&all);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 image files updated"),
            "planting {args:?} in {path:?}: {stdout} {stderr}"
        );
        assert!(!stderr.contains("Warning"), "planting {args:?}: {stderr}");
    }

    /// Every tag ExifTool reads from `path`, keyed `Group1:Name` (duplicates with their copy number), read
    /// independently of the engine.
    fn tags(&self, path: &Path) -> BTreeMap<String, Value> {
        self.tags_with(path, &[])
    }

    fn tags_with(&self, path: &Path, extra: &[&str]) -> BTreeMap<String, Value> {
        let mut args: Vec<&OsStr> = ["-j", "-G1:4", "-a", "-n", "--System:all"]
            .iter()
            .map(OsStr::new)
            .collect();
        args.extend(extra.iter().map(OsStr::new));
        args.push(path.as_os_str());
        let output = self.exiftool(&args);
        let json: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("ExifTool's JSON for {path:?}"));
        json[0]
            .as_object()
            .unwrap()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// Every tag ExifTool reads from `path` with the MWG tags loaded (so EXIF text is read as UTF-8, as
    /// they ask), keyed `Group1:Name`, as the exact text of its values; read independently of the engine.
    /// ExifTool numbers a tag that shares its name with another (such as `IPTC:City` with the MWG's `City`)
    /// as a copy: the number is left out of the key unless two tags of one group share a name.
    fn texts(&self, path: &Path) -> BTreeMap<String, Vec<String>> {
        let mut args: Vec<&OsStr> = ["-j", "-G1:4", "-a", "-use", "MWG", "--System:all"]
            .iter()
            .map(OsStr::new)
            .collect();
        args.push(path.as_os_str());
        let output = self.exiftool(&args);
        let files: Vec<BTreeMap<String, Box<RawValue>>> = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("ExifTool's JSON for {path:?}"));
        let mut texts = BTreeMap::new();
        for (key, raw) in &files[0] {
            let parts: Vec<&str> = key.split(':').collect();
            let plain = match parts.as_slice() {
                [group, copy, name] if copy.starts_with("Copy") => format!("{group}:{name}"),
                _ => key.clone(),
            };
            let key = if texts.contains_key(&plain) {
                key.clone()
            } else {
                plain
            };
            texts.insert(key, raw_texts(raw));
        }
        texts
    }

    /// The bytes of one binary tag (`-b`), read independently of the engine.
    fn binary_tag(&self, path: &Path, tag: &str) -> Vec<u8> {
        let output = self.exiftool(&[
            OsStr::new("-b"),
            OsStr::new(&format!("-{tag}")),
            path.as_os_str(),
        ]);
        output.stdout
    }

    /// Nothing is left behind: the private folder is empty and no folder holds ExifTool's backups or
    /// temporary files, or a staged file.
    fn assert_nothing_left_behind(&self, folders: &[&Path]) {
        let private = self.root.join("sidecar").join("tmp");
        let left: Vec<String> = names_in(&private);
        assert!(left.is_empty(), "left in the private folder: {left:?}");
        for folder in folders {
            for name in names_in(folder) {
                assert!(
                    !name.contains("_original")
                        && !name.contains("_exiftool_tmp")
                        && !name.contains(".metaforge.tmp."),
                    "left behind in {folder:?}: {name}"
                );
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn copy_mode(suffix: &str) -> SaveMode {
    SaveMode::Copy {
        suffix: suffix.to_owned(),
    }
}

fn names_in(folder: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn saved(result: Result<ReplaceOutcome, SaveError>) -> ReplaceOutcome {
    match result {
        Ok(outcome) => outcome,
        Err(failure) => panic!("the save failed: {:?}", failure.error),
    }
}

fn refused(result: Result<ReplaceOutcome, SaveError>) -> AppError {
    match result {
        Ok(outcome) => panic!("expected a refusal, got {:?}", outcome.output_path),
        Err(failure) => failure.error,
    }
}

fn overwrite_in_place() -> SaveMode {
    SaveMode::OverwriteInPlace {
        confirmed_irreversible: true,
        allow_readonly: false,
        remove_other_streams: false,
    }
}

/// A JSON value from ExifTool as the text of each of its values, read raw: a value ExifTool writes as a
/// number or a boolean keeps its own text.
fn raw_texts(raw: &RawValue) -> Vec<String> {
    let text = raw.get();
    if text.starts_with('[') {
        let items: Vec<Box<RawValue>> = serde_json::from_str(text).unwrap();
        items.iter().flat_map(|item| raw_texts(item)).collect()
    } else if text.starts_with('"') {
        vec![serde_json::from_str(text).unwrap()]
    } else {
        vec![text.to_owned()]
    }
}

// ---------------------------------------------------------------------------------------------------
// Synthetic files
// ---------------------------------------------------------------------------------------------------

/// A 24 x 16 picture with a different colour in every pixel, so a turned or shifted picture differs.
fn pattern() -> RgbImage {
    RgbImage::from_fn(24, 16, |x, y| {
        Rgb([(x * 10) as u8, (y * 15) as u8, ((x + y) * 6) as u8])
    })
}

fn encode(format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    let picture = image::DynamicImage::ImageRgb8(pattern());
    let picture = if format == ImageFormat::Gif {
        image::DynamicImage::ImageRgba8(picture.to_rgba8())
    } else {
        picture
    };
    picture.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

/// The picture's decoded pixels, as RGBA.
fn pixels(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let picture = image::load_from_memory(bytes).unwrap().to_rgba8();
    (picture.width(), picture.height(), picture.into_raw())
}

/// A small ICC colour profile (version 4.3, display class) made for these tests.
fn icc_profile() -> Vec<u8> {
    fn mluc(text: &str) -> Vec<u8> {
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut tag = b"mluc\0\0\0\0".to_vec();
        tag.extend(1u32.to_be_bytes());
        tag.extend(12u32.to_be_bytes());
        tag.extend(b"enUS");
        tag.extend((utf16.len() as u32).to_be_bytes());
        tag.extend(28u32.to_be_bytes());
        tag.extend(utf16);
        tag
    }
    let mut white = b"XYZ \0\0\0\0".to_vec();
    for value in [0x0000_F6D6u32, 0x0001_0000, 0x0000_D32D] {
        white.extend(value.to_be_bytes());
    }
    let tags: [(&[u8; 4], Vec<u8>); 3] = [
        (b"desc", mluc("MetaForge synthetic RGB")),
        (b"cprt", mluc("No copyright, synthetic test data")),
        (b"wtpt", white),
    ];
    let table_len = 4 + 12 * tags.len();
    let mut table = (tags.len() as u32).to_be_bytes().to_vec();
    let mut data = Vec::new();
    for (signature, body) in &tags {
        let offset = 128 + table_len + data.len();
        table.extend(*signature);
        table.extend((offset as u32).to_be_bytes());
        table.extend((body.len() as u32).to_be_bytes());
        data.extend(body);
        while data.len() % 4 != 0 {
            data.push(0);
        }
    }
    let total = 128 + table.len() + data.len();
    let mut profile = (total as u32).to_be_bytes().to_vec();
    profile.extend([0; 4]); // preferred CMM
    profile.extend([4, 0x30, 0, 0]); // version 4.3
    profile.extend(b"mntrRGB XYZ ");
    for part in [2026u16, 1, 1, 0, 0, 0] {
        profile.extend(part.to_be_bytes());
    }
    profile.extend(b"acsp");
    profile.extend([0; 24]); // platform, flags, manufacturer, model, attributes
    profile.extend([0; 4]); // rendering intent
    for value in [0x0000_F6D6u32, 0x0001_0000, 0x0000_D32D] {
        profile.extend(value.to_be_bytes());
    }
    profile.extend([0; 4 + 16 + 28]); // creator, profile ID, reserved
    assert_eq!(profile.len(), 128);
    profile.extend(table);
    profile.extend(data);
    profile
}

/// A Photoshop file (RGB, 8 bits, raw image data) holding only a resolution resource.
fn psd() -> Vec<u8> {
    let (width, height) = (6u32, 4u32);
    let mut file = b"8BPS".to_vec();
    file.extend(1u16.to_be_bytes());
    file.extend([0; 6]);
    file.extend(3u16.to_be_bytes()); // channels
    file.extend(height.to_be_bytes());
    file.extend(width.to_be_bytes());
    file.extend(8u16.to_be_bytes()); // bits per channel
    file.extend(3u16.to_be_bytes()); // RGB
    file.extend(0u32.to_be_bytes()); // colour mode data
    let mut resolution = Vec::new();
    for part in [72u32 << 16, 1 << 16, 72 << 16, 1 << 16] {
        resolution.extend(part.to_be_bytes());
    }
    let mut resources = b"8BIM".to_vec();
    resources.extend(0x03EDu16.to_be_bytes());
    resources.extend([0, 0]); // empty name
    resources.extend((resolution.len() as u32).to_be_bytes());
    resources.extend(resolution);
    file.extend((resources.len() as u32).to_be_bytes());
    file.extend(resources);
    // Layer and mask information: no layers and no global mask, as two empty parts (ExifTool 13.64
    // misreads a section that is empty altogether).
    file.extend(8u32.to_be_bytes());
    file.extend([0; 8]);
    file.extend(0u16.to_be_bytes()); // raw image data
    for channel in 0..3u32 {
        for y in 0..height {
            for x in 0..width {
                file.push((channel * 80 + y * 20 + x * 7) as u8);
            }
        }
    }
    file
}

/// The parts of a Photoshop file that hold the picture: everything but the image resources.
fn psd_picture_parts(bytes: &[u8]) -> Vec<u8> {
    let be32 = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let colour_mode_end = 26 + 4 + be32(26);
    let resources_end = colour_mode_end + 4 + be32(colour_mode_end);
    let mut parts = bytes[..colour_mode_end].to_vec();
    parts.extend(&bytes[resources_end..]);
    parts
}

fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend(kind);
    out.extend(body);
    out
}

fn full_box(kind: &[u8; 4], flags: u32, body: &[u8]) -> Vec<u8> {
    let mut inner = flags.to_be_bytes().to_vec(); // version 0, then 24 bits of flags
    inner.extend(body);
    mp4_box(kind, &inner)
}

/// A movie's or track's matrix: identity, or turned 90 degrees clockwise.
fn matrix(turned: bool) -> Vec<u8> {
    let values: [u32; 9] = if turned {
        [0, 0x0001_0000, 0, 0xFFFF_0000, 0, 0, 0, 0, 0x4000_0000]
    } else {
        [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000]
    };
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

/// Seconds from 1904 (QuickTime's epoch) to 2026-01-02 03:04:05 UTC.
const QUICKTIME_2026: u32 = 3_850_167_845;

/// The GPS fixes the text track holds: NMEA sentences, which ExifTool reads as timed GPS.
const GPS_SAMPLES: [&str; 2] = [
    "$GPRMC,120000,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W*6A",
    "$GPRMC,120001,A,4807.040,N,01131.002,E,022.4,084.4,230394,003.1,W*6A",
];

/// A one-second video, turned 90 degrees, with a subtitle track of GPS fixes and a movie-level location,
/// title and date: an MP4 file, or a QuickTime one when `quicktime`.
fn video(quicktime: bool) -> Vec<u8> {
    let ftyp = if quicktime {
        mp4_box(b"ftyp", b"qt  \x20\x05\x03\x00qt  ")
    } else {
        mp4_box(b"ftyp", b"isom\0\0\x02\0isomiso2mp41")
    };
    let frame: Vec<u8> = (0..48u8).map(|i| i.wrapping_mul(37)).collect();
    let texts: Vec<Vec<u8>> = GPS_SAMPLES
        .iter()
        .map(|text| {
            let mut sample = (text.len() as u16).to_be_bytes().to_vec();
            sample.extend(text.as_bytes());
            sample
        })
        .collect();
    let mut payload = frame.clone();
    for text in &texts {
        payload.extend(text);
    }
    let mdat = mp4_box(b"mdat", &payload);
    let frame_offset = (ftyp.len() + 8) as u32;
    let text_offset = frame_offset + frame.len() as u32;

    let be32 = |value: u32| value.to_be_bytes().to_vec();
    let dates = [be32(QUICKTIME_2026), be32(QUICKTIME_2026)].concat();

    let mut mvhd = dates.clone();
    mvhd.extend(be32(1000)); // time scale
    mvhd.extend(be32(1000)); // duration
    mvhd.extend(be32(0x0001_0000)); // rate
    mvhd.extend([1, 0, 0, 0]); // volume, reserved
    mvhd.extend([0; 8]);
    mvhd.extend(matrix(false));
    mvhd.extend([0; 24]);
    mvhd.extend(be32(3)); // next track
    let mvhd = full_box(b"mvhd", 0, &mvhd);

    let tkhd = |id: u32, turned: bool, width: u32, height: u32| {
        let mut body = dates.clone();
        body.extend(be32(id));
        body.extend([0; 4]);
        body.extend(be32(1000));
        body.extend([0; 8]);
        body.extend([0; 8]); // layer, alternate group, volume, reserved
        body.extend(matrix(turned));
        body.extend(be32(width << 16));
        body.extend(be32(height << 16));
        full_box(b"tkhd", 3, &body)
    };
    let mdhd = || {
        let mut body = dates.clone();
        body.extend(be32(1000));
        body.extend(be32(1000));
        body.extend(0x55C4u16.to_be_bytes()); // "und"
        body.extend([0, 0]);
        full_box(b"mdhd", 0, &body)
    };
    let hdlr = |kind: &[u8; 4], name: &str| {
        let mut body = if quicktime {
            b"mhlr".to_vec()
        } else {
            vec![0; 4]
        };
        body.extend(kind);
        body.extend([0; 12]);
        body.extend(name.as_bytes());
        body.push(0);
        full_box(b"hdlr", 0, &body)
    };
    let dinf = mp4_box(
        b"dinf",
        &full_box(b"dref", 0, &[be32(1), full_box(b"url ", 1, &[])].concat()),
    );
    let stbl = |entry: Vec<u8>, sizes: &[u32], delta: u32, offset: u32| {
        let stsd = full_box(b"stsd", 0, &[be32(1), entry].concat());
        let stts = full_box(
            b"stts",
            0,
            &[be32(1), be32(sizes.len() as u32), be32(delta)].concat(),
        );
        let stsc = full_box(
            b"stsc",
            0,
            &[be32(1), be32(1), be32(sizes.len() as u32), be32(1)].concat(),
        );
        let mut stsz = [be32(0), be32(sizes.len() as u32)].concat();
        for size in sizes {
            stsz.extend(be32(*size));
        }
        let stsz = full_box(b"stsz", 0, &stsz);
        let stco = full_box(b"stco", 0, &[be32(1), be32(offset)].concat());
        mp4_box(b"stbl", &[stsd, stts, stsc, stsz, stco].concat())
    };

    let mut visual = vec![0; 6];
    visual.extend(1u16.to_be_bytes()); // data reference
    visual.extend([0; 16]);
    visual.extend(16u16.to_be_bytes());
    visual.extend(16u16.to_be_bytes());
    visual.extend(be32(0x0048_0000));
    visual.extend(be32(0x0048_0000));
    visual.extend([0; 4]);
    visual.extend(1u16.to_be_bytes()); // frame count
    visual.extend([0; 32]); // compressor name
    visual.extend(0x0018u16.to_be_bytes());
    visual.extend(0xFFFFu16.to_be_bytes());
    let visual = mp4_box(b"avc1", &visual);
    let video_track = mp4_box(
        b"trak",
        &[
            tkhd(1, true, 16, 16),
            mp4_box(
                b"mdia",
                &[
                    mdhd(),
                    hdlr(b"vide", "VideoHandler"),
                    mp4_box(
                        b"minf",
                        &[
                            full_box(b"vmhd", 1, &[0; 8]),
                            dinf.clone(),
                            stbl(visual, &[frame.len() as u32], 1000, frame_offset),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            ),
        ]
        .concat(),
    );

    let mut text_entry = vec![0; 6];
    text_entry.extend(1u16.to_be_bytes());
    text_entry.extend([0; 4]); // display flags
    text_entry.extend([1, 0xFF]); // justification
    text_entry.extend([0; 4]); // background colour
    text_entry.extend([0; 8]); // text box
    text_entry.extend([0, 0, 0, 0, 0, 1, 0, 18, 255, 255, 255, 255]); // style
    text_entry.extend(mp4_box(
        b"ftab",
        &[0, 1, 0, 1, 5, b'S', b'e', b'r', b'i', b'f'],
    ));
    let text_entry = mp4_box(b"tx3g", &text_entry);
    let text_sizes: Vec<u32> = texts.iter().map(|text| text.len() as u32).collect();
    let text_track = mp4_box(
        b"trak",
        &[
            tkhd(2, false, 0, 0),
            mp4_box(
                b"mdia",
                &[
                    mdhd(),
                    // A text track: ExifTool reads NMEA sentences in text tracks as GPS.
                    hdlr(b"text", "TextHandler"),
                    mp4_box(
                        b"minf",
                        &[
                            full_box(b"nmhd", 0, &[]),
                            dinf,
                            stbl(text_entry, &text_sizes, 500, text_offset),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            ),
        ]
        .concat(),
    );

    let string_atom = |kind: &[u8; 4], text: &str| {
        let mut body = (text.len() as u16).to_be_bytes().to_vec();
        body.extend(0x55C4u16.to_be_bytes());
        body.extend(text.as_bytes());
        mp4_box(kind, &body)
    };
    let udta = mp4_box(
        b"udta",
        &[
            string_atom(b"\xa9xyz", "+48.1173+011.5167/"),
            string_atom(b"\xa9nam", "Synthetic clip"),
            string_atom(b"\xa9day", "2026-01-02T03:04:05+0100"),
        ]
        .concat(),
    );
    let moov = mp4_box(b"moov", &[mvhd, video_track, text_track, udta].concat());
    [ftyp, mdat, moov].concat()
}

/// The payload of every top-level `mdat` box, read independently of the engine.
fn media_data(bytes: &[u8]) -> Vec<u8> {
    let mut at = 0;
    let mut data = Vec::new();
    while at + 8 <= bytes.len() {
        let size = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let kind = &bytes[at + 4..at + 8];
        let (header, size) = match size {
            0 => (8, bytes.len() - at),
            1 => (
                16,
                u64::from_be_bytes(bytes[at + 8..at + 16].try_into().unwrap()) as usize,
            ),
            size => (8, size),
        };
        if kind == b"mdat" {
            data.extend(&bytes[at + header..at + size]);
        }
        at += size;
    }
    data
}

/// A short WAV file: one channel, 8 bits, 8000 samples a second.
fn wav() -> Vec<u8> {
    let samples: Vec<u8> = (0..800u32)
        .map(|i| (128 + (i % 50) as i32 - 25) as u8)
        .collect();
    let mut fmt = 1u16.to_le_bytes().to_vec(); // PCM
    fmt.extend(1u16.to_le_bytes());
    fmt.extend(8000u32.to_le_bytes());
    fmt.extend(8000u32.to_le_bytes());
    fmt.extend(1u16.to_le_bytes());
    fmt.extend(8u16.to_le_bytes());
    let mut body = b"WAVE".to_vec();
    body.extend(b"fmt ");
    body.extend((fmt.len() as u32).to_le_bytes());
    body.extend(fmt);
    body.extend(b"data");
    body.extend((samples.len() as u32).to_le_bytes());
    body.extend(samples);
    let mut file = b"RIFF".to_vec();
    file.extend((body.len() as u32).to_le_bytes());
    file.extend(body);
    file
}

/// An 8 x 8 JPEG, to plant as a picture's thumbnail.
fn small_jpeg() -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(RgbImage::from_pixel(8, 8, Rgb([200, 10, 10])))
        .write_to(&mut bytes, ImageFormat::Jpeg)
        .unwrap();
    bytes.into_inner()
}

// ---------------------------------------------------------------------------------------------------
// Strip
// ---------------------------------------------------------------------------------------------------

const PROFILE: &str = "profile.icc";

const EXIF: [&str; 14] = [
    "-EXIF:Make=SynthCam",
    "-EXIF:Model=Model 7",
    "-EXIF:Artist=Alex Mercer",
    "-EXIF:Copyright=Northwind Research Lab",
    "-EXIF:Software=Synthetic Editor 1.0",
    "-EXIF:DateTimeOriginal=2026:01:02 03:04:05",
    "-EXIF:SerialNumber=SN-0001",
    "-EXIF:ImageDescription=Holiday at the lake",
    "-EXIF:Orientation#=6",
    "-EXIF:ColorSpace#=1",
    "-GPS:GPSLatitude=48.1173",
    "-GPS:GPSLatitudeRef=N",
    "-GPS:GPSLongitude=11.5167",
    "-GPS:GPSLongitudeRef=E",
];
const XMP: [&str; 5] = [
    "-XMP-dc:Creator=Alex Mercer",
    "-XMP-dc:Title=Holiday",
    "-XMP-dc:Subject=Northwind",
    "-XMP-photoshop:City=Lakeside",
    "-XMP-xmp:CreatorTool=Synthetic Editor 1.0",
];
const IPTC: [&str; 3] = [
    "-IPTC:By-line=Alex Mercer",
    "-IPTC:Keywords=Northwind",
    "-IPTC:City=Lakeside",
];

/// Every tag planted above that Strip removes, by name, wherever ExifTool reads it.
const PLANTED: [&str; 25] = [
    "Make",
    "Model",
    "Artist",
    "Copyright",
    "Software",
    "DateTimeOriginal",
    "SerialNumber",
    "ImageDescription",
    "GPSLatitude",
    "GPSLongitude",
    "GPSPosition",
    "Creator",
    "Title",
    "Subject",
    "City",
    "CreatorTool",
    "By-line",
    "Keywords",
    "Comment",
    "ThumbnailImage",
    "HostComputer",
    "DocumentName",
    "PageName",
    "XMPToolkit",
    "Rights",
];

struct ImageCase {
    name: &'static str,
    format: ImageFormat,
    plant: Vec<&'static str>,
    /// Where the planted orientation is read, `-G1` group and name.
    orientation: &'static str,
}

fn image_cases() -> Vec<ImageCase> {
    let with = |lists: &[&[&'static str]]| lists.concat();
    let profile: &[&str] = &["-ICC_Profile<=profile.icc"];
    let comment: &[&str] = &["-Comment=Shot at home"];
    vec![
        ImageCase {
            name: "photo.jpg",
            format: ImageFormat::Jpeg,
            plant: with(&[
                &EXIF,
                &XMP,
                &IPTC,
                comment,
                profile,
                &["-ThumbnailImage<=thumb.jpg"],
            ]),
            orientation: "IFD0:Orientation",
        },
        ImageCase {
            name: "photo.png",
            format: ImageFormat::Png,
            plant: with(&[&EXIF, &XMP, comment, profile]),
            orientation: "IFD0:Orientation",
        },
        ImageCase {
            name: "photo.tif",
            format: ImageFormat::Tiff,
            plant: with(&[
                &EXIF,
                &XMP,
                &IPTC,
                profile,
                &[
                    "-IFD0:HostComputer=Synthetic-PC",
                    "-IFD0:DocumentName=Holiday scan",
                    "-IFD0:PageName=Page 1",
                ],
            ]),
            orientation: "IFD0:Orientation",
        },
        ImageCase {
            name: "photo.webp",
            format: ImageFormat::WebP,
            plant: with(&[&EXIF, &XMP, profile]),
            orientation: "IFD0:Orientation",
        },
        ImageCase {
            name: "photo.gif",
            format: ImageFormat::Gif,
            plant: with(&[&XMP, comment, profile, &["-XMP-tiff:Orientation#=6"]]),
            orientation: "XMP-tiff:Orientation",
        },
    ]
}

/// The planted tags still in `tags`.
fn planted_left(tags: &BTreeMap<String, Value>) -> Vec<String> {
    tags.keys()
        .filter(|key| {
            let name = key.rsplit(':').next().unwrap_or(key);
            PLANTED.contains(&name)
        })
        .cloned()
        .collect()
}

#[test]
fn strip_removes_what_pictures_reveal_and_keeps_their_pixels_orientation_and_colours() {
    let Some(scratch) = Scratch::new("strip-images") else {
        return;
    };
    scratch.write(PROFILE, &icc_profile());
    scratch.write("thumb.jpg", &small_jpeg());
    for case in image_cases() {
        let path = scratch.write(case.name, &encode(case.format));
        scratch.plant(&path, &case.plant);
        let before = fs::read(&path).unwrap();
        let planted = scratch.tags(&path);
        // The GIF, which carries only XMP and a comment, has the fewest: seven.
        assert!(
            planted_left(&planted).len() >= 7,
            "{}: the test file must carry the planted tags: {planted:#?}",
            case.name
        );
        assert_eq!(planted.get(case.orientation), Some(&Value::from(6)));
        assert_eq!(scratch.binary_tag(&path, "ICC_Profile"), icc_profile());

        let id = scratch.add(&path);
        let outcome = saved(scratch.strip(id));
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "{}: the original",
            case.name
        );
        let copy = fs::read(&outcome.output_path).unwrap();
        assert_eq!(pixels(&copy), pixels(&before), "{}: the pixels", case.name);
        let after = scratch.tags(&outcome.output_path);
        assert_eq!(
            planted_left(&after),
            Vec::<String>::new(),
            "{}: still in the copy",
            case.name
        );
        assert_eq!(
            after.get(case.orientation),
            Some(&Value::from(6)),
            "{}: the orientation: {after:#?}",
            case.name
        );
        assert_eq!(
            scratch.binary_tag(&outcome.output_path, "ICC_Profile"),
            icc_profile(),
            "{}: the colour profile",
            case.name
        );
        // Nothing to report: ExifTool's warning about the profile it copied back is not passed on.
        assert_eq!(outcome.warnings, Vec::<String>::new(), "{}", case.name);
    }
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

/// Two-phase saves (PLAN M6): a prepared Strip waits in the private folder with the tags it changes, and
/// the commit saves exactly the file that was checked.
#[test]
fn a_prepared_strip_lists_the_tags_it_changes_and_saves_exactly_that() {
    let Some(scratch) = Scratch::new("prepared") else {
        return;
    };
    let path = scratch.write("photo.jpg", &encode(ImageFormat::Jpeg));
    scratch.plant(&path, &[&EXIF[..], &XMP[..]].concat());
    let before = fs::read(&path).unwrap();
    let id = scratch.add(&path);

    let change = prepare_media_strip(
        &scratch.service,
        &scratch.registry,
        id,
        &MediaStripRequest::default(),
        false,
        &AtomicBool::new(false),
    )
    .unwrap();
    // Nothing is written beside the original before the commit.
    assert_eq!(names_in(&scratch.docs()), ["photo.jpg"]);
    assert!(
        change
            .output
            .path()
            .starts_with(scratch.root.join("sidecar").join("tmp"))
    );

    let row = |section: &str, name: &str| {
        change
            .diff
            .rows
            .iter()
            .find(|row| row.section == section && row.name == name)
            .map(|row| (row.before.clone(), row.after.clone()))
    };
    assert_eq!(
        row("EXIF (IFD0)", "Artist"),
        Some((Some("Alex Mercer".to_owned()), None))
    );
    assert_eq!(
        row("EXIF (IFD0)", "Make"),
        Some((Some("SynthCam".to_owned()), None))
    );
    let (creator, after) = row("XMP (XMP-dc)", "Creator").unwrap();
    assert!(creator.unwrap().contains("Alex Mercer"));
    assert_eq!(after, None);
    // How the picture is shown is kept: not listed.
    assert!(
        change.diff.rows.iter().all(|row| row.name != "Orientation"),
        "{:#?}",
        change.diff.rows
    );
    assert!(change.diff.unchanged >= 1);

    let checked = fs::read(change.output.path()).unwrap();
    let outcome = saved(commit_checked(
        &change,
        &scratch.journal,
        &scratch.registry,
        copy_mode("_clean"),
        TargetOsTimestamps::default(),
        &AtomicBool::new(false),
    ));
    assert_eq!(fs::read(&outcome.output_path).unwrap(), checked);
    assert_eq!(
        planted_left(&scratch.tags(&outcome.output_path)),
        Vec::<String>::new()
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    // The prepared file goes with the change.
    drop(change);
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

#[test]
fn strip_can_also_remove_the_colour_profile() {
    let Some(scratch) = Scratch::new("strip-profile") else {
        return;
    };
    scratch.write(PROFILE, &icc_profile());
    let path = scratch.write("photo.jpg", &encode(ImageFormat::Jpeg));
    scratch.plant(&path, &[&EXIF[..], &["-ICC_Profile<=profile.icc"]].concat());
    let before = fs::read(&path).unwrap();
    let id = scratch.add(&path);
    let request = MediaStripRequest {
        remove_colour_profile: true,
    };
    let outcome = saved(scratch.strip_to(id, &request, copy_mode("_clean")));
    let copy = fs::read(&outcome.output_path).unwrap();
    assert_eq!(pixels(&copy), pixels(&before));
    let after = scratch.tags(&outcome.output_path);
    assert!(
        after.keys().all(|key| !key.starts_with("ICC")),
        "{after:#?}"
    );
    assert_eq!(after.get("IFD0:Orientation"), Some(&Value::from(6)));
    assert_eq!(after.get("ExifIFD:ColorSpace"), Some(&Value::from(1)));
    assert_eq!(planted_left(&after), Vec::<String>::new());
    assert_eq!(outcome.warnings.len(), 1, "{:?}", outcome.warnings);
    assert!(outcome.warnings[0].contains("colour profile was removed"));
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

/// One 12-byte entry of a little-endian TIFF directory.
fn ifd_entry(tag: u16, kind: u16, count: u32, value: [u8; 4]) -> Vec<u8> {
    let mut entry = Vec::with_capacity(12);
    entry.extend(tag.to_le_bytes());
    entry.extend(kind.to_le_bytes());
    entry.extend(count.to_le_bytes());
    entry.extend(value);
    entry
}

/// A JPEG whose EXIF block, written byte by byte, says the camera is a Panasonic and the picture upright,
/// and holds a Panasonic maker note of one entry (the camera's `Rotation`, 0x0030), which ExifTool 13.64
/// reads but cannot rebuild.
fn panasonic_jpeg() -> Vec<u8> {
    const ASCII: u16 = 2;
    const SHORT: u16 = 3;
    const LONG: u16 = 4;
    const UNDEFINED: u16 = 7;
    let make = b"Panasonic\0";
    let mut note = b"Panasonic\0\0\0".to_vec();
    note.extend(1u16.to_le_bytes());
    note.extend(ifd_entry(0x0030, SHORT, 1, [1, 0, 0, 0]));
    note.extend(0u32.to_le_bytes());
    let make_at: u32 = 8 + 2 + 3 * 12 + 4;
    let exif_at = make_at + make.len() as u32;
    let note_at = exif_at + 2 + 12 + 4;
    let mut tiff = b"II*\0".to_vec();
    tiff.extend(8u32.to_le_bytes());
    tiff.extend(3u16.to_le_bytes());
    tiff.extend(ifd_entry(
        0x010F,
        ASCII,
        make.len() as u32,
        make_at.to_le_bytes(),
    ));
    tiff.extend(ifd_entry(0x0112, SHORT, 1, [1, 0, 0, 0]));
    tiff.extend(ifd_entry(0x8769, LONG, 1, exif_at.to_le_bytes()));
    tiff.extend(0u32.to_le_bytes());
    tiff.extend(make);
    tiff.extend(1u16.to_le_bytes());
    tiff.extend(ifd_entry(
        0x927C,
        UNDEFINED,
        note.len() as u32,
        note_at.to_le_bytes(),
    ));
    tiff.extend(0u32.to_le_bytes());
    tiff.extend(note);
    let jpeg = encode(ImageFormat::Jpeg);
    let mut file = jpeg[..2].to_vec();
    file.extend([0xFF, 0xE1]);
    file.extend(u16::try_from(2 + 6 + tiff.len()).unwrap().to_be_bytes());
    file.extend(b"Exif\0\0");
    file.extend(tiff);
    file.extend(&jpeg[2..]);
    file
}

#[test]
fn maker_notes_a_strip_removes_give_no_note() {
    let Some(scratch) = Scratch::new("strip-maker-notes") else {
        return;
    };
    let path = scratch.write("lumix.jpg", &panasonic_jpeg());
    let planted = scratch.tags(&path);
    assert_eq!(
        planted.get("Panasonic:Rotation"),
        Some(&Value::from(1)),
        "{planted:#?}"
    );
    // ExifTool reads the original's maker notes whenever tags are copied from it, as a Strip copies the
    // orientation and colour tags back, and warns that it cannot rebuild these.
    let direct = scratch.exiftool(&[
        OsStr::new("-o"),
        OsStr::new("direct.jpg"),
        OsStr::new("-all="),
        OsStr::new("-tagsfromfile"),
        OsStr::new("@"),
        OsStr::new("-EXIF:Orientation"),
        path.as_os_str(),
    ]);
    assert!(
        String::from_utf8_lossy(&direct.stderr).contains("Error rebuilding maker notes"),
        "{direct:?}"
    );
    fs::remove_file(scratch.docs().join("direct.jpg")).unwrap();

    let before = fs::read(&path).unwrap();
    let id = scratch.add(&path);
    let outcome = saved(scratch.strip(id));
    // The copy has no maker notes, so the warning says nothing about it.
    assert_eq!(outcome.warnings, Vec::<String>::new());
    let after = scratch.tags(&outcome.output_path);
    assert!(
        after
            .keys()
            .all(|key| !key.starts_with("Panasonic:") && !key.ends_with(":Make")),
        "{after:#?}"
    );
    assert_eq!(after.get("IFD0:Orientation"), Some(&Value::from(1)));
    let copy = fs::read(&outcome.output_path).unwrap();
    assert_eq!(pixels(&copy), pixels(&before));
    assert_eq!(fs::read(&path).unwrap(), before);
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

#[test]
fn a_photoshop_file_keeps_its_picture() {
    let Some(scratch) = Scratch::new("strip-psd") else {
        return;
    };
    let path = scratch.write("layout.psd", &psd());
    scratch.plant(
        &path,
        &[
            &XMP[..],
            &IPTC[..],
            &["-EXIF:Make=SynthCam", "-EXIF:Artist=Alex Mercer"],
        ]
        .concat(),
    );
    let before = fs::read(&path).unwrap();
    assert!(planted_left(&scratch.tags(&path)).len() >= 8);
    let id = scratch.add(&path);
    let outcome = saved(scratch.strip(id));
    let copy = fs::read(&outcome.output_path).unwrap();
    assert_eq!(psd_picture_parts(&copy), psd_picture_parts(&before));
    let after = scratch.tags(&outcome.output_path);
    assert_eq!(planted_left(&after), Vec::<String>::new(), "{after:#?}");
    assert_eq!(after.get("File:FileType"), Some(&Value::from("PSD")));
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

#[test]
fn video_strip_removes_container_tags_and_reports_the_timed_gps_it_cannot_remove() {
    let Some(scratch) = Scratch::new("strip-video") else {
        return;
    };
    for (name, quicktime) in [("clip.mp4", false), ("clip.mov", true)] {
        let path = scratch.write(name, &video(quicktime));
        scratch.plant(
            &path,
            &[
                "-XMP-dc:Creator=Alex Mercer",
                "-ItemList:Artist=Alex Mercer",
            ],
        );
        let before = fs::read(&path).unwrap();
        let planted = scratch.tags(&path);
        for key in [
            "UserData:GPSCoordinates",
            "UserData:Title",
            "XMP-dc:Creator",
        ] {
            assert!(planted.contains_key(key), "{name}: {key} must be planted");
        }

        let id = scratch.add(&path);
        let outcome = saved(scratch.strip(id));
        assert_eq!(fs::read(&path).unwrap(), before, "{name}: the original");
        let copy = fs::read(&outcome.output_path).unwrap();
        assert_eq!(
            media_data(&copy),
            media_data(&before),
            "{name}: the media data"
        );
        let after = scratch.tags(&outcome.output_path);
        for name_gone in [
            "GPSCoordinates",
            "Title",
            "ContentCreateDate",
            "Artist",
            "Creator",
            "XMPToolkit",
        ] {
            assert!(
                after
                    .keys()
                    .all(|key| !key.ends_with(&format!(":{name_gone}"))),
                "{name}: {name_gone} is still there: {after:#?}"
            );
        }
        let dates: Vec<(&String, &Value)> = after
            .iter()
            .filter(|(key, _)| key.ends_with("CreateDate") || key.ends_with("ModifyDate"))
            .collect();
        assert_eq!(dates.len(), 10, "{name}: {dates:?}");
        for (key, value) in dates {
            assert_eq!(value, &Value::from("0000:00:00 00:00:00"), "{name}: {key}");
        }
        assert_eq!(
            after.get("Composite:Rotation"),
            Some(&Value::from(90)),
            "{name}"
        );

        // The tracks still hold the GPS fixes, as an independent reading of them shows, and the note
        // says so.
        let timed = scratch.tags_with(&outcome.output_path, &["-ee3"]);
        let fixes = timed
            .keys()
            .filter(|key| key.starts_with("Track2:") && key.ends_with(":GPSLatitude"))
            .count();
        assert_eq!(fixes, 2, "{name}: {timed:#?}");
        assert_eq!(outcome.warnings.len(), 1, "{name}: {:?}", outcome.warnings);
        let note = &outcome.warnings[0];
        assert!(
            note.starts_with("Container tags only")
                && note.contains("in 2 samples")
                && note.contains("of them locations"),
            "{name}: {note}"
        );
    }
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

// ---------------------------------------------------------------------------------------------------
// Edit
// ---------------------------------------------------------------------------------------------------

/// A seeded random number generator (xorshift64*): the same values on every run, so a failing case can
/// be found again.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Pieces of hostile values: ExifTool's own syntax (options, assignments and redirections, tag and file
/// name references, Perl in a tag reference, its argument file's escapes), XML and XMP markup, shell and
/// path syntax, the separators of lists, text ExifTool's JSON writes as a number or a boolean, and text
/// beyond ASCII: Cyrillic, Chinese, an emoji, a combining accent, Hebrew, a zero-width joiner. Line
/// breaks go only into fields that take them.
const HOSTILE: &[&str] = &[
    "-FileName=x.jpg",
    "-Directory=..",
    "#[CSTR]",
    "-@",
    "-execute",
    "-o",
    "-tagsFromFile",
    "-if",
    "<",
    "=",
    "<=",
    ">",
    "+=",
    "$Make",
    "${Make}",
    "${Make;$_=`whoami`}",
    "$$",
    "@",
    "%d%f.%e",
    "\\",
    "\\n",
    "\"",
    "'",
    "&amp;",
    "&",
    "&#0;",
    "<x:xmpmeta>",
    "</rdf:li>",
    "]]>",
    "<?xpacket end='w'?>",
    "base64:SGVsbG8=",
    "; ",
    ";",
    ", ",
    "*",
    "?",
    "|",
    "$(whoami)",
    "%TEMP%",
    "..\\..\\",
    "C:\\Windows\\",
    "NUL",
    "Ю",
    "Олександр",
    "測試",
    "🎉",
    "e\u{301}",
    "\u{5E9}\u{5DC}\u{5D5}\u{5DD}",
    "\u{200D}",
    "\t",
    " ",
    "true",
    "1.50",
    "\r\n",
    "\n",
    "\r",
];

/// A hostile value of one to six pieces, sometimes after a byte-order mark.
fn hostile(random: &mut Random, line_breaks: bool) -> String {
    let mut value = String::new();
    if random.below(10) == 0 {
        value.push('\u{FEFF}');
    }
    for _ in 0..1 + random.below(6) {
        let piece = HOSTILE[random.below(HOSTILE.len())];
        if line_breaks || !piece.contains(['\r', '\n']) {
            value.push_str(piece);
        }
    }
    if value.is_empty() {
        value.push('x');
    }
    value
}

/// A real date and time, with no time zone, `Z` or an offset.
fn random_date(random: &mut Random) -> String {
    let zones = ["", "Z", "+02:00", "-05:30", "+14:00", "-12:00", "+00:00"];
    format!(
        "{:04}:{:02}:{:02} {:02}:{:02}:{:02}{}",
        1900 + random.below(200),
        1 + random.below(12),
        1 + random.below(28),
        random.below(24),
        random.below(60),
        random.below(60),
        zones[random.below(zones.len())]
    )
}

fn set(field: MediaField, value: &str) -> FieldChange {
    FieldChange::Set {
        field,
        value: value.to_owned(),
    }
}

fn set_list(field: MediaField, values: &[&str]) -> FieldChange {
    FieldChange::SetList {
        field,
        values: values.iter().map(|value| (*value).to_owned()).collect(),
    }
}

fn request(changes: Vec<FieldChange>) -> MediaEditRequest {
    MediaEditRequest { changes }
}

/// Whether the IPTC copies `read` hold `written`: each value whole or, where it is longer than the IPTC
/// standard's `limit` bytes, its first `limit` bytes with a `.` for each byte of a character the cut split.
fn iptc_holds(read: &[String], written: &[String], limit: usize) -> bool {
    read.len() == written.len()
        && read.iter().zip(written).all(|(read, written)| {
            if written.len() <= limit {
                return read == written;
            }
            let start = (0..=limit)
                .rev()
                .find(|at| written.is_char_boundary(*at))
                .unwrap();
            let mut expected = written.as_bytes()[..limit].to_vec();
            expected[start..].fill(b'.');
            read.as_bytes() == expected.as_slice()
        })
}

/// What one Edit wrote, and where to find each copy in an independent reading.
struct Written {
    title: String,
    description: String,
    creator: String,
    copyright: String,
    keywords: Vec<String>,
    date: String,
}

impl Written {
    fn request(&self) -> MediaEditRequest {
        let keywords: Vec<&str> = self.keywords.iter().map(String::as_str).collect();
        request(vec![
            set(MediaField::Title, &self.title),
            set(MediaField::Description, &self.description),
            set(MediaField::Creator, &self.creator),
            set(MediaField::Copyright, &self.copyright),
            set_list(MediaField::Keywords, &keywords),
            set(MediaField::DateTaken, &self.date),
        ])
    }

    /// The fields whose IPTC copies are longer than the IPTC standard allows, with the limits.
    fn cut_in_iptc(&self) -> usize {
        [
            (self.title.len() > 64),
            (self.description.len() > 2000),
            (self.creator.len() > 32),
            (self.copyright.len() > 128),
            self.keywords.iter().any(|keyword| keyword.len() > 64),
        ]
        .iter()
        .filter(|cut| **cut)
        .count()
    }

    /// Every copy of every field in `read` holds what was written. `exif` and `iptc` say whether the
    /// file must have EXIF and IPTC copies (where it may not, any it has must hold the values too).
    fn check(&self, read: &BTreeMap<String, Vec<String>>, exif: bool, iptc: bool, context: &str) {
        let one = |value: &String| vec![value.clone()];
        let get = |key: &str| read.get(key).cloned();
        let zone = &self.date[19..];
        let offset = if zone == "Z" { "+00:00" } else { zone };
        let expect = |key: &str, values: Option<Vec<String>>, required: bool| {
            let found = get(key);
            if required || found.is_some() {
                assert_eq!(found, values, "{context}: {key}");
            }
        };
        // XMP and the MWG's values, in every file.
        expect("XMP-dc:Title", Some(one(&self.title)), true);
        expect("XMP-dc:Description", Some(one(&self.description)), true);
        expect("XMP-dc:Creator", Some(one(&self.creator)), true);
        expect("XMP-dc:Rights", Some(one(&self.copyright)), true);
        expect("XMP-dc:Subject", Some(self.keywords.clone()), true);
        expect(
            "XMP-photoshop:DateCreated",
            Some(vec![self.date.clone()]),
            true,
        );
        expect("MWG:Description", Some(one(&self.description)), true);
        expect("MWG:Creator", Some(one(&self.creator)), true);
        expect("MWG:Copyright", Some(one(&self.copyright)), true);
        expect("MWG:Keywords", Some(self.keywords.clone()), true);
        let reconciled = get("MWG:DateTimeOriginal").unwrap_or_default();
        let with_offset = format!("{}{offset}", &self.date[..19]);
        assert!(
            reconciled == [self.date.clone()] || reconciled == [with_offset],
            "{context}: MWG:DateTimeOriginal {reconciled:?}"
        );
        // EXIF.
        expect("IFD0:ImageDescription", Some(one(&self.description)), exif);
        expect("IFD0:Artist", Some(one(&self.creator)), exif);
        expect("IFD0:Copyright", Some(one(&self.copyright)), exif);
        expect(
            "ExifIFD:DateTimeOriginal",
            Some(vec![self.date[..19].to_owned()]),
            exif,
        );
        expect("ExifIFD:SubSecTimeOriginal", None, false);
        let exif_offset = (!offset.is_empty()).then(|| vec![offset.to_owned()]);
        expect("ExifIFD:OffsetTimeOriginal", exif_offset, exif);
        // IPTC, where the file has it: a value longer than the standard allows is cut.
        if iptc {
            for (key, written, limit) in [
                ("IPTC:ObjectName", one(&self.title), 64),
                ("IPTC:Caption-Abstract", one(&self.description), 2000),
                ("IPTC:By-line", one(&self.creator), 32),
                ("IPTC:CopyrightNotice", one(&self.copyright), 128),
                ("IPTC:Keywords", self.keywords.clone(), 64),
            ] {
                let found = get(key).unwrap_or_default();
                assert!(
                    iptc_holds(&found, &written, limit),
                    "{context}: {key} {found:?} for {written:?}"
                );
            }
            expect(
                "IPTC:DateCreated",
                Some(vec![self.date[..10].to_owned()]),
                true,
            );
            let time =
                (!offset.is_empty()).then(|| vec![format!("{}{offset}", &self.date[11..19])]);
            expect("IPTC:TimeCreated", time, true);
        } else {
            let iptc_keys: Vec<&String> =
                read.keys().filter(|key| key.starts_with("IPTC")).collect();
            assert!(iptc_keys.is_empty(), "{context}: {iptc_keys:?}");
        }
    }
}

#[test]
fn edit_writes_hostile_values_exactly_into_every_copy() {
    let Some(scratch) = Scratch::new("edit-hostile") else {
        return;
    };
    // A JPEG with EXIF, XMP and IPTC (whose values are ASCII), a PNG with XMP only, and a GIF, which
    // cannot hold EXIF.
    let jpeg = scratch.write("base.jpg", &encode(ImageFormat::Jpeg));
    scratch.plant(&jpeg, &[&EXIF[..], &XMP[..], &IPTC[..]].concat());
    let png = scratch.write("base.png", &encode(ImageFormat::Png));
    scratch.plant(&png, &XMP);
    let gif = scratch.write("base.gif", &encode(ImageFormat::Gif));
    scratch.plant(&gif, &XMP);
    let bases = [
        (&jpeg, "jpg", true, true),
        (&png, "png", false, false),
        (&gif, "gif", false, false),
    ];

    let mut random = Random(0x4D45_5441_464F_5247);
    let mut rounds: Vec<Written> = (0..18)
        .map(|_| {
            let mut copyright = hostile(&mut random, false);
            if copyright.ends_with(' ') {
                copyright.push('.');
            }
            Written {
                title: hostile(&mut random, true),
                description: hostile(&mut random, true),
                creator: hostile(&mut random, true),
                copyright,
                keywords: (0..1 + random.below(3))
                    .map(|_| hostile(&mut random, false))
                    .collect(),
                date: random_date(&mut random),
            }
        })
        .collect();
    // Values longer than IPTC allows, of characters of two, three and four bytes.
    rounds.push(Written {
        title: "測".repeat(30),
        description: "Ю".repeat(1500),
        creator: "Олександр Петренко-Іваненко".to_owned(),
        copyright: "© 🎉".repeat(30),
        keywords: vec!["ключ".repeat(20), "short".to_owned()],
        date: "2024:02:29 23:59:59-05:30".to_owned(),
    });

    for (round, written) in rounds.iter().enumerate() {
        let (base, extension, exif, iptc) = bases[round % bases.len()];
        let path = scratch.docs().join(format!("round{round}.{extension}"));
        fs::copy(base, &path).unwrap();
        let before = fs::read(&path).unwrap();
        let context = format!(
            "round {round} ({extension}): {:?} {:?} {:?} {:?} {:?} {:?}",
            written.title,
            written.description,
            written.creator,
            written.copyright,
            written.keywords,
            written.date
        );
        let id = scratch.add(&path);
        let outcome = match scratch.edit(id, &written.request()) {
            Ok(outcome) => outcome,
            Err(failure) => panic!("{context}: the edit failed: {:?}", failure.error),
        };
        assert_eq!(fs::read(&path).unwrap(), before, "{context}: the original");
        let copy = fs::read(&outcome.output_path).unwrap();
        assert_eq!(pixels(&copy), pixels(&before), "{context}: the pixels");
        written.check(&scratch.texts(&outcome.output_path), exif, iptc, &context);
        // The only notes say which IPTC copies were cut.
        let cut = if iptc { written.cut_in_iptc() } else { 0 };
        assert_eq!(
            outcome.warnings.len(),
            cut,
            "{context}: {:?}",
            outcome.warnings
        );
        assert!(
            outcome
                .warnings
                .iter()
                .all(|note| note.starts_with("The IPTC standard lets")),
            "{context}: {:?}",
            outcome.warnings
        );
        let utf8 = scratch
            .texts(&outcome.output_path)
            .get("IPTC:CodedCharacterSet")
            .cloned();
        if iptc
            && written.request().changes.iter().any(|change| match change {
                FieldChange::Set { field, value } => {
                    *field != MediaField::DateTaken && !value.is_ascii()
                }
                FieldChange::SetList { values, .. } => values.iter().any(|value| !value.is_ascii()),
                FieldChange::Clear { .. } => false,
            })
        {
            assert_eq!(utf8, Some(vec!["UTF8".to_owned()]), "{context}");
        }
    }
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

#[test]
fn edit_replaces_keywords_dates_and_their_duplicates_and_clears_every_copy() {
    let Some(scratch) = Scratch::new("edit-fields") else {
        return;
    };
    let path = scratch.write("photo.jpg", &encode(ImageFormat::Jpeg));
    scratch.plant(
        &path,
        &[
            &EXIF[..],
            &XMP[..],
            &IPTC[..],
            &[
                "-IPTC:ObjectName=Holiday",
                "-IPTC:DateCreated=2026:01:02",
                "-IPTC:TimeCreated=03:04:05+01:00",
                "-EXIF:OffsetTimeOriginal=+01:00",
                "-EXIF:CreateDate=2026:01:02 03:04:05",
                "-EXIF:XPAuthor=Alex Mercer",
                "-EXIF:XPTitle=Holiday",
                "-XMP-exif:DateTimeOriginal=2026:01:02 03:04:05+01:00",
                "-XMP-tiff:Artist=Alex Mercer",
            ],
        ]
        .concat(),
    );
    let planted = scratch.texts(&path);
    for key in [
        "IFD0:XPAuthor",
        "IFD0:XPTitle",
        "XMP-exif:DateTimeOriginal",
        "XMP-tiff:Artist",
    ] {
        assert!(
            planted.contains_key(key),
            "{key} must be planted: {planted:#?}"
        );
    }
    let id = scratch.add(&path);

    // Keywords replace the old ones, the duplicates go, and a date without a time zone leaves IPTC
    // without a time (ExifTool would otherwise give it this computer's time zone).
    let outcome = saved(scratch.edit(
        id,
        &request(vec![
            set_list(MediaField::Keywords, &["lake", "trip"]),
            set(MediaField::Creator, "Sam Doe"),
            set(MediaField::Title, "Lake view"),
            set(MediaField::DateTaken, "2024:05:31 14:30:00"),
        ]),
    ));
    let read = scratch.texts(&outcome.output_path);
    let get = |read: &BTreeMap<String, Vec<String>>, key: &str| read.get(key).cloned();
    let some = |values: &[&str]| {
        Some(
            values
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>(),
        )
    };
    for key in ["XMP-dc:Subject", "IPTC:Keywords", "MWG:Keywords"] {
        assert_eq!(get(&read, key), some(&["lake", "trip"]), "{key}");
    }
    for key in [
        "IFD0:Artist",
        "IPTC:By-line",
        "XMP-dc:Creator",
        "MWG:Creator",
    ] {
        assert_eq!(get(&read, key), some(&["Sam Doe"]), "{key}");
    }
    for key in ["XMP-dc:Title", "IPTC:ObjectName"] {
        assert_eq!(get(&read, key), some(&["Lake view"]), "{key}");
    }
    for key in [
        "IFD0:XPAuthor",
        "IFD0:XPTitle",
        "XMP-exif:DateTimeOriginal",
        "XMP-tiff:Artist",
        "IPTC:TimeCreated",
        "ExifIFD:OffsetTimeOriginal",
    ] {
        assert_eq!(get(&read, key), None, "{key}");
    }
    assert_eq!(
        get(&read, "ExifIFD:DateTimeOriginal"),
        some(&["2024:05:31 14:30:00"])
    );
    assert_eq!(get(&read, "IPTC:DateCreated"), some(&["2024:05:31"]));
    assert_eq!(
        get(&read, "XMP-photoshop:DateCreated"),
        some(&["2024:05:31 14:30:00"])
    );
    assert_eq!(
        get(&read, "MWG:DateTimeOriginal"),
        some(&["2024:05:31 14:30:00"])
    );
    // The date of digitising still holds the old date, and the note says so.
    assert_eq!(
        outcome.warnings,
        ["These tags still hold the old date taken: CreateDate (ExifIFD)."]
    );

    // The copy, changed in place: a date with an offset, then in UTC.
    let copy = outcome.output_path.clone();
    let copy_id = scratch.add(&copy);
    for (date, offset, xmp) in [
        (
            "2024:05:31 14:30:00+02:00",
            "+02:00",
            "2024:05:31 14:30:00+02:00",
        ),
        ("2024:05:31 14:30:00Z", "+00:00", "2024:05:31 14:30:00Z"),
    ] {
        let outcome = saved(scratch.edit_to(
            copy_id,
            &request(vec![set(MediaField::DateTaken, date)]),
            overwrite_in_place(),
        ));
        assert_eq!(outcome.output_path, copy);
        assert_eq!(outcome.warnings, Vec::<String>::new(), "{date}");
        let read = scratch.texts(&copy);
        assert_eq!(
            get(&read, "ExifIFD:DateTimeOriginal"),
            some(&["2024:05:31 14:30:00"])
        );
        assert_eq!(
            get(&read, "ExifIFD:OffsetTimeOriginal"),
            some(&[offset]),
            "{date}"
        );
        assert_eq!(
            get(&read, "IPTC:TimeCreated"),
            some(&[&format!("14:30:00{offset}")])
        );
        assert_eq!(get(&read, "XMP-photoshop:DateCreated"), some(&[xmp]));
        assert_eq!(
            get(&read, "MWG:DateTimeOriginal"),
            some(&[&format!("2024:05:31 14:30:00{offset}")])
        );
    }

    // Clearing every field leaves no copy of any.
    let outcome = saved(scratch.edit_to(
        copy_id,
        &request(vec![
            FieldChange::Clear {
                field: MediaField::Title,
            },
            FieldChange::Clear {
                field: MediaField::Description,
            },
            FieldChange::Clear {
                field: MediaField::Creator,
            },
            FieldChange::Clear {
                field: MediaField::Copyright,
            },
            FieldChange::Clear {
                field: MediaField::Keywords,
            },
            FieldChange::Clear {
                field: MediaField::DateTaken,
            },
        ]),
        overwrite_in_place(),
    ));
    assert_eq!(outcome.warnings, Vec::<String>::new());
    let read = scratch.texts(&copy);
    for key in [
        "XMP-dc:Title",
        "XMP-dc:Description",
        "XMP-dc:Creator",
        "XMP-dc:Rights",
        "XMP-dc:Subject",
        "XMP-photoshop:DateCreated",
        "IFD0:ImageDescription",
        "IFD0:Artist",
        "IFD0:Copyright",
        "ExifIFD:DateTimeOriginal",
        "ExifIFD:OffsetTimeOriginal",
        "IPTC:ObjectName",
        "IPTC:Caption-Abstract",
        "IPTC:By-line",
        "IPTC:CopyrightNotice",
        "IPTC:Keywords",
        "IPTC:DateCreated",
        "IPTC:TimeCreated",
        "MWG:Description",
        "MWG:Creator",
        "MWG:Copyright",
        "MWG:Keywords",
        "MWG:DateTimeOriginal",
    ] {
        assert_eq!(get(&read, key), None, "{key}");
    }
    // What the Edit does not cover is still there.
    assert_eq!(get(&read, "IPTC:City"), some(&["Lakeside"]));
    assert_eq!(get(&read, "IFD0:Make"), some(&["SynthCam"]));
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

#[test]
fn edit_refuses_what_it_cannot_write_exactly_and_writes_nothing() {
    let Some(scratch) = Scratch::new("edit-refusals") else {
        return;
    };
    let path = scratch.write("photo.jpg", &encode(ImageFormat::Jpeg));
    let before = fs::read(&path).unwrap();
    let id = scratch.add(&path);
    for changes in [
        vec![set(MediaField::Title, "bell\u{7}")],
        vec![set(MediaField::Title, "nul\u{0}")],
        vec![set(MediaField::Title, "")],
        vec![set(MediaField::Description, &"x".repeat(2001))],
        vec![set(MediaField::Creator, "non\u{FFFF}character")],
        vec![set(MediaField::DateTaken, "2024:02:30 10:00:00")],
        vec![set(MediaField::DateTaken, "2024-05-31 14:30:00")],
        vec![set_list(MediaField::Keywords, &["a\nb"])],
        vec![set(MediaField::Copyright, "A\nB")],
        vec![set(MediaField::Copyright, "A ")],
        vec![
            set(MediaField::Title, "a"),
            FieldChange::Clear {
                field: MediaField::Title,
            },
        ],
        vec![set(MediaField::Keywords, "a")],
        vec![],
    ] {
        let error = refused(scratch.edit(id, &request(changes.clone())));
        assert!(
            matches!(error, AppError::InvalidProperty(_)),
            "{changes:?}: {error:?}"
        );
    }
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(names_in(&scratch.docs()), ["photo.jpg"]);

    // IPTC kept in the Latin character set, with a value beyond ASCII: a value beyond ASCII would need
    // UTF-8, and switching would garble the value there. ASCII values are written as they are.
    scratch.write("city.txt", "Kraków".as_bytes());
    let latin = scratch.write("latin.jpg", &encode(ImageFormat::Jpeg));
    scratch.plant(
        &latin,
        &["-IPTC:City<=city.txt", "-IPTC:By-line=Alex Mercer"],
    );
    assert_eq!(
        scratch.texts(&latin).get("IPTC:City"),
        Some(&vec!["Kraków".to_owned()])
    );
    let latin_before = fs::read(&latin).unwrap();
    let latin_id = scratch.add(&latin);
    let error = refused(scratch.edit(
        latin_id,
        &request(vec![set(MediaField::Creator, "Олександр")]),
    ));
    assert!(
        matches!(&error, AppError::InvalidProperty(message) if message.contains("character set")),
        "{error:?}"
    );
    assert_eq!(fs::read(&latin).unwrap(), latin_before);
    let outcome = saved(scratch.edit(
        latin_id,
        &request(vec![set(MediaField::Creator, "Sam Doe")]),
    ));
    let read = scratch.texts(&outcome.output_path);
    assert_eq!(read.get("IPTC:By-line"), Some(&vec!["Sam Doe".to_owned()]));
    assert_eq!(read.get("IPTC:City"), Some(&vec!["Kraków".to_owned()]));
    assert_eq!(read.get("IPTC:CodedCharacterSet"), None);
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

#[test]
fn files_it_cannot_change_are_inspected_and_refused() {
    let Some(scratch) = Scratch::new("refusals") else {
        return;
    };
    // A TIFF with DNG's version tag, which ExifTool calls a DNG file, and one that holds a colour filter
    // array (a camera's sensor data) without it, which ExifTool calls TIFF.
    let dng = scratch.write("camera.tif", &encode(ImageFormat::Tiff));
    scratch.plant(&dng, &["-IFD0:DNGVersion=1.4.0.0", "-EXIF:Make=SynthCam"]);
    let cfa = scratch.write("sensor.tif", &encode(ImageFormat::Tiff));
    scratch.plant(
        &cfa,
        &[
            "-IFD0:PhotometricInterpretation#=32803",
            "-EXIF:Make=SynthCam",
        ],
    );
    let cases: [(&str, Vec<u8>, &str); 5] = [
        ("sound.wav", wav(), "audio files"),
        ("camera.tif", fs::read(&dng).unwrap(), "Camera raw files"),
        ("sensor.tif", fs::read(&cfa).unwrap(), "raw sensor data"),
        (
            "notes.bin",
            b"Not a picture, just some text.\n".repeat(20),
            "does not change",
        ),
        ("old.jpg.webp", encode(ImageFormat::Jpeg), ""),
    ];
    for (name, bytes, reason) in cases {
        let path = scratch.write(name, &bytes);
        let id = scratch.add(&path);
        let report = scratch.inspect(id, false).unwrap();
        if reason.is_empty() {
            // A JPEG named as a WebP file is read as what it is, and can be changed.
            assert_eq!(report.file_type, "JPEG", "{name}");
            assert!(report.capability.can_strip, "{name}");
            continue;
        }
        assert!(
            !report.capability.can_strip && !report.capability.can_edit,
            "{name}"
        );
        if name == "sound.wav" {
            assert_eq!(report.capability.kind, MediaKind::Audio);
        }
        let shown = report.capability.reason.clone().unwrap_or_default();
        assert!(shown.contains(reason), "{name}: {shown}");
        let strip = refused(scratch.strip(id));
        assert!(
            matches!(&strip, AppError::UnsupportedFormat(message) if message == &shown),
            "{name}: {strip:?}"
        );
        let edit = refused(scratch.edit(id, &request(vec![set(MediaField::Title, "x")])));
        assert!(
            matches!(edit, AppError::UnsupportedFormat(_)),
            "{name}: {edit:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes, "{name}");
    }

    // A PDF goes to the PDF engine.
    let pdf = scratch.write(
        "letter.pdf",
        b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF\n",
    );
    let pdf_id = scratch.add(&pdf);
    let error = scratch.inspect(pdf_id, false).unwrap_err();
    assert!(
        matches!(&error, AppError::UnsupportedFormat(message) if message.contains("PDF")),
        "{error:?}"
    );
    assert!(matches!(
        refused(scratch.strip(pdf_id)),
        AppError::UnsupportedFormat(_)
    ));
    let names = names_in(&scratch.docs());
    assert!(
        names
            .iter()
            .all(|name| !name.contains("_clean") && !name.contains("_edited")),
        "{names:?}"
    );
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

#[test]
fn a_cancelled_save_leaves_nothing() {
    let Some(scratch) = Scratch::new("cancel") else {
        return;
    };
    let path = scratch.write("photo.jpg", &encode(ImageFormat::Jpeg));
    scratch.plant(&path, &EXIF);
    let before = fs::read(&path).unwrap();
    let id = scratch.add(&path);
    let cancel = AtomicBool::new(true);
    let strip = save_media_strip(
        &scratch.service,
        &scratch.journal,
        &scratch.registry,
        id,
        &MediaStripRequest::default(),
        copy_mode("_clean"),
        TargetOsTimestamps::default(),
        false,
        &cancel,
    );
    assert!(matches!(refused(strip), AppError::SaveCancelled));
    let edit = save_media_edit(
        &scratch.service,
        &scratch.journal,
        &scratch.registry,
        id,
        &request(vec![set(MediaField::Title, "x")]),
        overwrite_in_place(),
        TargetOsTimestamps::default(),
        false,
        &cancel,
    );
    assert!(matches!(refused(edit), AppError::SaveCancelled));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(names_in(&scratch.docs()), ["photo.jpg"]);
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

#[test]
fn long_and_cyrillic_paths_work() {
    let Some(scratch) = Scratch::new("paths") else {
        return;
    };
    // Folders with Cyrillic names, nested past Windows' old limit of 260 characters.
    let mut folder = scratch.docs();
    while folder.to_string_lossy().chars().count() < 300 {
        folder.push("Папка з довгою назвою");
    }
    fs::create_dir_all(&folder).unwrap();
    // ExifTool plants the metadata in a short ASCII file, copied there.
    let source = scratch.write("source.jpg", &encode(ImageFormat::Jpeg));
    scratch.plant(&source, &[&EXIF[..], &XMP[..]].concat());
    let path = folder.join("фото з відпустки.jpg");
    fs::copy(&source, &path).unwrap();
    let id = scratch.add(&path);

    let report = scratch.inspect(id, false).unwrap();
    assert!(report.capability.can_strip && report.capability.can_edit);
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.kind == FindingKind::Location)
    );

    let outcome = saved(scratch.strip(id));
    let clean = folder.join("фото з відпустки_clean.jpg");
    assert!(clean.is_file(), "{:?}", outcome.output_path);
    assert_eq!(
        fs::read(&outcome.output_path).unwrap(),
        fs::read(&clean).unwrap()
    );
    let check = scratch.docs().join("check.jpg");
    fs::copy(&outcome.output_path, &check).unwrap();
    assert_eq!(planted_left(&scratch.tags(&check)), Vec::<String>::new());

    let outcome = saved(scratch.edit_to(
        id,
        &request(vec![set(MediaField::Title, "Відпустка")]),
        overwrite_in_place(),
    ));
    assert_eq!(outcome.output_path.file_name(), path.file_name());
    fs::copy(&path, &check).unwrap();
    assert_eq!(
        scratch.texts(&check).get("XMP-dc:Title"),
        Some(&vec!["Відпустка".to_owned()])
    );
    fs::remove_file(&check).unwrap();
    scratch.assert_nothing_left_behind(&[&scratch.docs(), &folder]);
}

#[test]
fn inspection_reports_findings_fields_and_timed_samples() {
    let Some(scratch) = Scratch::new("inspect") else {
        return;
    };
    scratch.write("thumb.jpg", &small_jpeg());
    let path = scratch.write("photo.jpg", &encode(ImageFormat::Jpeg));
    scratch.plant(
        &path,
        &[
            &EXIF[..],
            &XMP[..],
            &IPTC[..],
            &["-Comment=Shot at home", "-ThumbnailImage<=thumb.jpg"],
        ]
        .concat(),
    );
    let id = scratch.add(&path);
    let report = scratch.inspect(id, false).unwrap();
    assert_eq!(report.file_type, "JPEG");
    assert_eq!(report.mime_type, "image/jpeg");
    assert_eq!(report.capability.kind, MediaKind::Image);
    assert!(report.capability.can_edit && report.capability.can_strip);
    assert!(report.capability.reason.is_none());
    let kinds: Vec<FindingKind> = report.findings.iter().map(|finding| finding.kind).collect();
    for kind in [
        FindingKind::Location,
        FindingKind::People,
        FindingKind::Device,
        FindingKind::Dates,
        FindingKind::Previews,
        FindingKind::Descriptions,
        FindingKind::History,
    ] {
        assert!(kinds.contains(&kind), "{kind:?} in {:?}", report.findings);
    }
    let field = |field: MediaField| -> Vec<String> {
        report
            .fields
            .iter()
            .find(|value| value.field == field)
            .map(|value| value.values.clone())
            .unwrap_or_default()
    };
    assert_eq!(field(MediaField::Title), ["Holiday"]);
    assert_eq!(field(MediaField::Description), ["Holiday at the lake"]);
    assert_eq!(field(MediaField::Creator), ["Alex Mercer"]);
    assert_eq!(field(MediaField::Copyright), ["Northwind Research Lab"]);
    assert_eq!(field(MediaField::Keywords), ["Northwind"]);
    assert_eq!(field(MediaField::DateTaken), ["2026:01:02 03:04:05"]);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert!(!report.deep_scan);
    // Nothing about MetaForge's private copy or the file system.
    assert!(report.tags.iter().all(|row| row.group != "System"));
    assert!(
        report
            .tags
            .iter()
            .all(|row| !row.value.contains(".metaforge") && !row.value.contains("media-")),
        "{:?}",
        report.tags.iter().find(|row| row.value.contains("media-"))
    );

    // A video: only its container is changed, and a deep scan lists its timed samples.
    let clip = scratch.write("clip.mp4", &video(false));
    let clip_id = scratch.add(&clip);
    let shallow = scratch.inspect(clip_id, false).unwrap();
    assert_eq!(shallow.capability.kind, MediaKind::Video);
    assert!(shallow.capability.can_strip && !shallow.capability.can_edit);
    assert!(shallow.fields.is_empty());
    let deep = scratch.inspect(clip_id, true).unwrap();
    assert!(deep.deep_scan);
    let samples: Vec<&str> = deep
        .tags
        .iter()
        .filter(|row| row.name == "GPSLatitude" && row.document != "Main")
        .map(|row| row.document.as_str())
        .collect();
    assert_eq!(samples, ["Doc1", "Doc2"], "{:?}", deep.tags);
    scratch.assert_nothing_left_behind(&[&scratch.docs()]);
}

/// ExifTool runs in a job that lets it start no other program: Perl code in a tag reference (how
/// ExifTool's advanced formatting works; MetaForge never passes any) cannot run one.
#[cfg(windows)]
#[test]
fn exiftool_cannot_start_other_programs() {
    let Some(program) = exiftool_program() else {
        return;
    };
    let root = std::env::temp_dir().join(format!("metaforge-m5-job-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let spec = launch_spec(&program, &root.join("sidecar")).unwrap();
    let work = root.join("sidecar").join("cwd");
    fs::write(work.join("x.jpg"), encode(ImageFormat::Jpeg)).unwrap();
    // The full path: the sandbox gives ExifTool no search path.
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let shell = Path::new(&system_root).join("System32").join("cmd.exe");
    assert!(shell.is_file());
    // With backslashes: cmd.exe would read the "/cmd.exe" of a forward-slash path as its /c switch.
    // In Perl's single quotes a backslash before a letter stays a backslash.
    let shell = shell.to_string_lossy().into_owned();
    assert!(!shell.contains('\'') && !shell.ends_with('\\'));
    // ExifTool prints whether it sees cmd.exe, then what system() gives: 3 << 8 when cmd.exe ran and
    // exited with 3.
    let format = format!(
        "${{FileName;$_=(-e '{shell}' ? 'found' : 'missing') . ' ' . system('{shell}','/c','exit','3')}}"
    );
    let args = [OsStr::new("-p"), OsStr::new(&format), OsStr::new("x.jpg")];
    let ran = run_once(&spec, &args, Duration::from_secs(60), 1 << 20).unwrap();
    let printed = String::from_utf8_lossy(&ran.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(
        printed.starts_with("found ") && printed != "found 768",
        "{printed} {stderr}"
    );
    assert!(stderr.contains("Can't spawn"), "{stderr}");
    // Run without the job, the same command starts cmd.exe.
    let control = Command::new(&program)
        .args(["-config", ""])
        .args(args)
        .current_dir(&work)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&control.stdout).trim(), "found 768");
    let _ = fs::remove_dir_all(&root);
}

/// An XMP file with `count` properties of its own, which ExifTool takes a while to read: about 1.5 s for
/// 20,000 on a typical computer.
#[cfg(windows)]
fn slow_xmp(count: usize) -> Vec<u8> {
    let mut text = String::from(
        "<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?>\n<x:xmpmeta xmlns:x='adobe:ns:meta/'>\
         <rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
         <rdf:Description rdf:about='' xmlns:zz='http://example.com/zz/'>\n",
    );
    for n in 0..count {
        text.push_str(&format!("<zz:p{n}>v{n}</zz:p{n}>\n"));
    }
    text.push_str("</rdf:Description></rdf:RDF></x:xmpmeta>\n<?xpacket end='w'?>\n");
    text.into_bytes()
}

/// A read stopped at its deadline, or cancelled, ends only once ExifTool has let go of the file it was
/// reading, so MetaForge can delete its private copy at once; the next read starts ExifTool again.
#[cfg(windows)]
#[test]
fn a_stopped_read_lets_go_of_its_file_at_once() {
    let Some(scratch) = Scratch::new("stopped-read") else {
        return;
    };
    let service = &scratch.service;
    let private = service.tools().unwrap().private_dir.clone();
    let never = AtomicBool::new(false);
    // Started first, so the reads below spend their time reading the file.
    service
        .read(&["-ver"], Duration::from_secs(60), &never)
        .unwrap();
    for cancelled in [false, true] {
        let name = format!("slow-{cancelled}.xmp");
        let path = private.join(&name);
        fs::write(&path, slow_xmp(30_000)).unwrap();
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let read = thread::scope(|scope| {
            let timeout = if cancelled {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(300));
                    cancel.store(true, Ordering::Relaxed);
                });
                Duration::from_secs(60)
            } else {
                Duration::from_millis(300)
            };
            service.read(&["-j", &name], timeout, &cancel)
        });
        let expected = if cancelled {
            AppError::SaveCancelled
        } else {
            AppError::MediaToolFailed("it did not finish in time".to_owned())
        };
        assert_eq!(read.err(), Some(expected));
        assert!(started.elapsed() < Duration::from_secs(10));
        fs::remove_file(&path).unwrap_or_else(|error| {
            panic!("cancelled {cancelled}: the file is still in use: {error}")
        });
    }
    let version = service
        .read(&["-ver"], Duration::from_secs(60), &never)
        .unwrap();
    assert!(!version.stdout.is_empty());
}

/// A failed reading of the file types ExifTool can write is not kept: the next one tries again.
#[test]
fn a_failed_listing_of_writable_types_is_tried_again() {
    let Some(scratch) = Scratch::new("listwf") else {
        return;
    };
    let service = &scratch.service;
    let private = service.tools().unwrap().private_dir.clone();
    // ExifTool cannot start without its working folder.
    fs::remove_dir_all(&private).unwrap();
    assert_eq!(
        service.writable().err(),
        Some(AppError::MediaToolUnavailable)
    );
    fs::create_dir_all(&private).unwrap();
    assert!(service.writable().unwrap().contains("JPG"));
}
