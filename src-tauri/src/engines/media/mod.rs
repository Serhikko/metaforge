//! Media engine (M5): inspection, Strip and Edit of images and videos through the bundled ExifTool
//! (ADR-001, ADR-007, ADR-012; PLAN §5.3).
//!
//! ExifTool never touches the user's file (E5). The flow for every job:
//!
//! 1. The original is read through the verified handle into a private copy (after the magic-byte router,
//!    which sends PDFs and Office files to their own engines). The copy keeps the original's extension,
//!    which ExifTool takes as a hint to the type (it tells camera raw files from TIFF). ExifTool is given
//!    only that copy's plain ASCII name, in MetaForge's private folder, so a long or non-ASCII path never
//!    reaches it (E14).
//! 2. ExifTool reads the copy; what MetaForge may do with it follows from the type it finds
//!    ([`capability`](crate::engines::exiftool::capability)).
//! 3. A save runs ExifTool once more, writing a second private file (`-o`): Strip removes everything an
//!    image can lose and copies back its colour and orientation tags, or removes a video's container tags
//!    and zeroes its header dates; Edit writes the chosen fields, each value from a private file. The run is
//!    stopped if its output stops growing, grows too large, takes too long or the save is cancelled.
//! 4. ExifTool reads both files again, and the output must keep the original's picture or media data
//!    (ExifTool's `ImageDataHash`, or MetaForge's own comparison for GIF, PSD and video), orientation and
//!    colour information, and, after an Edit, read back exactly the values written. What a Strip could not
//!    remove is listed for the user, and after a video Strip a scan of its tracks (`-ee3`) reports the timed
//!    metadata that container tags do not cover (E9).
//! 5. The output is copied into a staged file beside the original, compared byte for byte and committed by
//!    the safe-replace pipeline, as for every engine.

pub mod report;
pub mod service;
mod structure;

use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Deserialize;

use crate::engines::exiftool::capability::{
    Capability, MediaKind, WritableTypes, avif_sequence, base_type, capability, is_bare_jxl,
    raw_in_tiff,
};
use crate::engines::exiftool::catalog::{
    FieldChange, FieldSpec, MediaEditRequest, MediaField, check_request, label, parse_date,
    shown_tag, spec,
};
use crate::engines::exiftool::reader::OUTPUT_CAP;
use crate::engines::exiftool::sidecar::{Stopped, Watch, run_once_until, run_watched};
use crate::engines::exiftool::tags::{FileTags, Tag, Value, parse};
use crate::error::AppError;
use crate::registry::{FileId, FileRegistry};
use crate::router::{RouteDecision, route_reader};
use crate::safety::replace::{
    ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps, commit_staged_file,
};
use crate::safety::staging::{
    PrivateTempFile, STAGING_MARKER, StagedFile, StagingJournal, check_free_space, same_contents,
};
pub use report::MediaReport;
use report::kinds_of;
pub use service::MediaService;
use service::Tools;

/// What Strip does beyond its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaStripRequest {
    /// Also remove an image's colour profile. Off by default: without it, colours can look different.
    #[serde(default)]
    pub remove_colour_profile: bool,
}

/// Every reading: JSON with groups of families 0 to 3 and copy numbers, never shortened (see
/// [`parse`]), both values and descriptions, structures whole, duplicates kept, the composite tags of the
/// Metadata Working Group (for the fields' current values), and nothing about the private copy itself in
/// the file system. Tags ExifTool does not show by default are read too (`-u`): a Photoshop file's
/// printer, caption and autosave path, and tags it does not know at all, which it cannot remove, so
/// that inspection lists them and a Strip that leaves them says so.
const READ_ARGS: [&str; 9] = [
    "-use",
    "MWG",
    "-j",
    "-l",
    "-G:0:1:2:3:4",
    "-a",
    "-u",
    "-struct",
    "--System:all",
];
/// Added to a reading that checks picture data: ExifTool's SHA-256 of it.
const HASH_ARGS: [&str; 4] = [
    "-api",
    "ImageHashType=SHA256",
    "-api",
    "RequestTags=ImageDataHash",
];
/// Added to a reading of embedded and timed metadata, in every track ExifTool knows.
const DEEP_ARG: &str = "-ee3";

/// Types whose picture data ExifTool hashes.
const HASHED_TYPES: [&str; 7] = ["JPEG", "PNG", "WEBP", "HEIC", "AVIF", "TIFF", "JXL"];

/// QuickTime header dates a video Strip sets to zero (the date ExifTool writes as all zeros).
const VIDEO_DATES: [&str; 6] = [
    "-QuickTime:CreateDate=0000:00:00 00:00:00",
    "-QuickTime:ModifyDate=0000:00:00 00:00:00",
    "-QuickTime:TrackCreateDate=0000:00:00 00:00:00",
    "-QuickTime:TrackModifyDate=0000:00:00 00:00:00",
    "-QuickTime:MediaCreateDate=0000:00:00 00:00:00",
    "-QuickTime:MediaModifyDate=0000:00:00 00:00:00",
];
const ZERO_DATE: &str = "0000:00:00 00:00:00";

/// Tags of a TIFF's image directories (`IFD0`, `IFD1`... and `SubIFD`...) that say how to show the picture
/// or where its data is, and a layered TIFF's layers. ExifTool cannot delete these directories, so a
/// Strip keeps these tags and deletes every other tag in them by name.
const TIFF_IMAGE_TAGS: [&str; 84] = [
    "SubfileType",
    "OldSubfileType",
    "ImageWidth",
    "ImageHeight",
    "BitsPerSample",
    "Compression",
    "PhotometricInterpretation",
    "Thresholding",
    "CellWidth",
    "CellLength",
    "FillOrder",
    "StripOffsets",
    "Orientation",
    "SamplesPerPixel",
    "RowsPerStrip",
    "StripByteCounts",
    "MinSampleValue",
    "MaxSampleValue",
    "XResolution",
    "YResolution",
    "PlanarConfiguration",
    "XPosition",
    "YPosition",
    "GrayResponseUnit",
    "GrayResponseCurve",
    "T4Options",
    "T6Options",
    "ResolutionUnit",
    "PageNumber",
    "TransferFunction",
    "Predictor",
    "WhitePoint",
    "PrimaryChromaticities",
    "ColorMap",
    "HalftoneHints",
    "TileWidth",
    "TileLength",
    "TileOffsets",
    "TileByteCounts",
    "BadFaxLines",
    "CleanFaxData",
    "ConsecutiveBadFaxLines",
    "InkSet",
    "InkNames",
    "NumberofInks",
    "DotRange",
    "ExtraSamples",
    "SampleFormat",
    "SMinSampleValue",
    "SMaxSampleValue",
    "TransferRange",
    "ClipPath",
    "XClipPathUnits",
    "YClipPathUnits",
    "Indexed",
    "JPEGTables",
    "OPIProxy",
    "ProfileType",
    "FaxProfile",
    "CodingMethods",
    "VersionYear",
    "ModeNumber",
    "Decode",
    "DefaultImageColor",
    "JPEGProc",
    "ThumbnailOffset",
    "ThumbnailLength",
    "JPEGRestartInterval",
    "JPEGLosslessPredictors",
    "JPEGPointTransforms",
    "JPEGQTables",
    "JPEGDCTables",
    "JPEGACTables",
    "YCbCrCoefficients",
    "YCbCrSubSampling",
    "YCbCrPositioning",
    "ReferenceBlackWhite",
    "StripRowCounts",
    "Matteing",
    "DataType",
    "ImageDepth",
    "TileDepth",
    "ImageLayer",
    "ImageSourceData",
];

/// Tags a Strip keeps or that ExifTool adds when it writes EXIF: not reported as left behind.
const KEPT_NAMES: [&str; 15] = [
    "Orientation",
    "ColorSpace",
    "Gamma",
    "InteropIndex",
    "InteropVersion",
    "SRGBRendering",
    "ExifVersion",
    "ComponentsConfiguration",
    "YCbCrPositioning",
    "XResolution",
    "YResolution",
    "ResolutionUnit",
    "ExifByteOrder",
    "WhitePoint",
    "PrimaryChromaticities",
];

/// How long ExifTool's output may go without growing before a write is stopped.
const WRITE_STALL: Duration = Duration::from_secs(60);
/// Room a write's output may take beyond the original's size.
const WRITE_SLACK_BYTES: u64 = 64 * 1024 * 1024;

/// Inspects a file the registry holds. A file stored online only is read, which makes its sync program
/// download it, only when `allow_cloud_recall` is `true`. `deep_scan` also reads embedded and timed
/// metadata (`-ee3`), which takes longer on a long video.
pub fn inspect_media(
    service: &MediaService,
    registry: &FileRegistry,
    id: FileId,
    allow_cloud_recall: bool,
    deep_scan: bool,
) -> Result<MediaReport, AppError> {
    let tools = service.tools()?;
    let _inspection = service.inspection();
    // An inspection is not cancelled.
    let never = AtomicBool::new(false);
    let mut verified = registry.open_verified(id, allow_cloud_recall)?;
    let extension = extension_of(&verified.path);
    let size = verified.snapshot.size;
    let input = copy_to_private(
        tools,
        &mut verified.file,
        size,
        extension.as_deref(),
        1,
        &never,
    )?;
    drop(verified);
    let tags = if deep_scan {
        read_once(tools, &[&input], ReadKind::Deep, size, &never)?
            .pop()
            .ok_or(AppError::Internal)?
    } else {
        read_persistent(service, &input, size, &never)?
    };
    let capability = capability_of(service.writable()?, &tags, &input)?;
    Ok(report::build(&tags, capability, input.name(), deep_scan))
}

/// Strip (PLAN §5.3): an image loses all metadata ExifTool can remove, keeping its colour space tags,
/// colour profile (unless `request` says otherwise) and orientation; a video loses its container tags and
/// its header dates are set to zero. Saved through the safe-replace pipeline.
#[allow(clippy::too_many_arguments)]
pub fn save_media_strip(
    service: &MediaService,
    journal: &Arc<StagingJournal>,
    registry: &FileRegistry,
    id: FileId,
    request: &MediaStripRequest,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
    allow_cloud_recall: bool,
    cancel: &AtomicBool,
) -> Result<ReplaceOutcome, SaveError> {
    save_checked(
        service,
        journal,
        registry,
        id,
        mode,
        final_os_times,
        allow_cloud_recall,
        cancel,
        |job| strip_private(job, request),
    )
}

/// Edit (PLAN §5.3): writes the requested fields of an image and saves it through the safe-replace
/// pipeline.
#[allow(clippy::too_many_arguments)]
pub fn save_media_edit(
    service: &MediaService,
    journal: &Arc<StagingJournal>,
    registry: &FileRegistry,
    id: FileId,
    request: &MediaEditRequest,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
    allow_cloud_recall: bool,
    cancel: &AtomicBool,
) -> Result<ReplaceOutcome, SaveError> {
    check_request(request)?;
    let request = request.normalized();
    save_checked(
        service,
        journal,
        registry,
        id,
        mode,
        final_os_times,
        allow_cloud_recall,
        cancel,
        |job| edit_private(job, &request),
    )
}

/// One save's private copy and what it needs to work on it.
struct Job<'a> {
    service: &'a MediaService,
    tools: &'a Tools,
    writable: &'a WritableTypes,
    input: &'a PrivateTempFile,
    size: u64,
    extension: Option<String>,
    cancel: &'a AtomicBool,
}

/// A checked output in the private folder, and what to tell the user about it.
struct Checked {
    output: PrivateTempFile,
    notes: Vec<String>,
}

/// The save every media change shares (as the PDF engine's): the verified original is copied into a
/// private file, `work` turns it into a checked output, and the output is copied into a staged file beside
/// the original, compared byte for byte and committed. The outcome's warnings end with `work`'s notes.
#[allow(clippy::too_many_arguments)]
fn save_checked(
    service: &MediaService,
    journal: &Arc<StagingJournal>,
    registry: &FileRegistry,
    id: FileId,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
    allow_cloud_recall: bool,
    cancel: &AtomicBool,
    work: impl FnOnce(&Job) -> Result<Checked, AppError>,
) -> Result<ReplaceOutcome, SaveError> {
    let tools = service.tools()?;
    let writable = service.writable()?;
    let mut verified_input = registry.open_verified(id, allow_cloud_recall)?;
    let parent = verified_input
        .path
        .parent()
        .ok_or(AppError::Internal)?
        .to_path_buf();
    let hint = verified_input
        .path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media")
        .to_owned();
    let extension = extension_of(&verified_input.path);
    let size = verified_input.snapshot.size;
    // The copy, ExifTool's output and a copy of the input when nothing was removed may all exist at once.
    let input = copy_to_private(
        tools,
        &mut verified_input.file,
        size,
        extension.as_deref(),
        3,
        cancel,
    )?;
    let job = Job {
        service,
        tools,
        writable,
        input: &input,
        size,
        extension,
        cancel,
    };
    let checked = work(&job)?;
    drop(input);
    stop_if_cancelled(cancel)?;

    let output_len = std::fs::metadata(checked.output.path())
        .map_err(AppError::private)?
        .len();
    let mut staged = StagedFile::create_in(journal, &parent, &hint, output_len)?;
    {
        let writer = staged.writer()?;
        let mut source = File::open(checked.output.path()).map_err(AppError::private)?;
        copy_unless_cancelled(
            &mut source,
            writer,
            cancel,
            AppError::private,
            AppError::from,
        )?;
    }
    let reference = checked.output.path().to_path_buf();
    let verified_staged =
        staged.verify_with(|staged_path| match same_contents(staged_path, &reference) {
            Ok(true) => Ok(()),
            _ => Err(()),
        })?;
    drop(checked.output);

    // The last moment a cancel can stop the save: from here on it is committed or rolled back.
    stop_if_cancelled(cancel)?;
    let is_in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
    match commit_staged_file(
        verified_staged,
        &verified_input.path,
        verified_input.snapshot,
        mode,
        final_os_times,
    ) {
        Ok(mut outcome) => {
            if is_in_place && let Some(placed) = outcome.placed {
                let _ = registry.refresh_after_save(id, placed);
            }
            outcome.warnings.extend(checked.notes);
            Ok(outcome)
        }
        Err(failure) => {
            if let Some(original_after) = failure.original_after {
                let _ = registry.refresh_after_save(id, original_after);
            }
            Err(failure)
        }
    }
}

fn strip_private(job: &Job, request: &MediaStripRequest) -> Result<Checked, AppError> {
    let first = read_persistent(job.service, job.input, job.size, job.cancel)?;
    let capability = capability_of(job.writable, &first, job.input)?;
    if !capability.can_strip {
        return Err(refusal(&capability));
    }
    let file_type = file_type(&first);
    let video = capability.kind == MediaKind::Video;
    let tiff = file_type == "TIFF";
    // ExifTool cannot delete a TIFF's image directories, which hold the picture: every other tag in them
    // is deleted by name.
    let tiff_deletions = if tiff {
        tiff_deletions(&first)
    } else {
        Vec::new()
    };
    let mut args: Vec<&str> = vec!["-all="];
    if video {
        args.extend(VIDEO_DATES);
    } else {
        if tiff {
            args.push("-CommonIFD0=");
            args.extend(tiff_deletions.iter().map(String::as_str));
        }
        args.extend(["-tagsfromfile", "@"]);
        if request.remove_colour_profile {
            args.extend([
                "-ExifIFD:ColorSpace",
                "-ExifIFD:Gamma",
                "-InteropIFD:InteropIndex",
            ]);
        } else {
            args.push("-ColorSpaceTags");
        }
        // Each orientation goes back into its own group: one moved from XMP into EXIF, which browsers and
        // most programs follow, would turn a picture they show upright.
        args.extend(["-EXIF:Orientation", "-XMP-tiff:Orientation"]);
        if file_type == "PNG" {
            args.extend(["-PNG:Gamma", "-PNG:SRGBRendering"]);
        }
    }
    args.push("-XMPToolkit=");
    let (output, mut notes) = write(job, &args, &[])?;
    // ExifTool warns that it deleted the colour profile even when it copies the profile back; whether it
    // is still there is checked below, and the note for its removal is MetaForge's own. It also reads the
    // original's maker notes whenever it copies tags from it, and warns when it cannot rebuild them: the
    // copy has none.
    notes.retain(|note| {
        !note.contains("ICC_Profile deleted") && !note.contains("Error rebuilding maker notes")
    });

    let (before, after) = read_pair(job, &output, &file_type, video)?;
    check_same_data(job, &output, &before, &after, &file_type, video)?;
    check_presentation(&before, &after, !request.remove_colour_profile)?;
    let has_profile = |tags: &FileTags| tags.tags.iter().any(|tag| tag.family0 == "ICC_Profile");
    if request.remove_colour_profile {
        if has_profile(&after) {
            return Err(AppError::VerificationFailed);
        }
        if has_profile(&before) {
            notes.push(
                "The colour profile was removed, so the picture's colours can look different in some programs."
                    .to_owned(),
            );
        }
    }
    if video {
        check_dates_zeroed(&after)?;
    }
    notes.extend(left_behind(&after, tiff, video));
    if file_type == "PNG" {
        notes.extend(png_unread_note(&output)?);
    }
    if video {
        notes.extend(timed_residue(job, &output));
    }
    Ok(Checked { output, notes })
}

/// For a TIFF Strip, `-EXIF:Name=` for every tag of the file's image directories that is not one of
/// [`TIFF_IMAGE_TAGS`]: ExifTool deletes the tag wherever EXIF holds it. Tags ExifTool does not know
/// cannot be deleted, so are not asked for; the note on what was left names them.
fn tiff_deletions(tags: &FileTags) -> Vec<String> {
    let mut deletions: Vec<String> = Vec::new();
    for tag in &tags.tags {
        if !in_tiff_image_directory(tag)
            || TIFF_IMAGE_TAGS.contains(&tag.name.as_str())
            || is_unknown_tag(tag)
            || !is_plain_tag_name(&tag.name)
        {
            continue;
        }
        let deletion = format!("-EXIF:{}=", tag.name);
        if !deletions.contains(&deletion) {
            deletions.push(deletion);
        }
    }
    deletions
}

/// An EXIF tag of the file itself in one of a TIFF's image directories: `IFD0`, `IFD1`... (its pages)
/// and `SubIFD`, `SubIFD1`... (their reduced copies).
fn in_tiff_image_directory(tag: &Tag) -> bool {
    let number = tag
        .family1
        .strip_prefix("SubIFD")
        .or_else(|| tag.family1.strip_prefix("IFD").filter(|n| !n.is_empty()));
    tag.family0 == "EXIF"
        && tag.document == "Main"
        && number.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
}

/// A tag ExifTool does not know, which it names after its number (`Exif_0xc5d8`, `Photoshop_0x0fa0`)
/// and cannot write.
fn is_unknown_tag(tag: &Tag) -> bool {
    tag.name.rsplit_once("_0x").is_some_and(|(prefix, hex)| {
        !prefix.is_empty() && !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// A name that can stand in an argument as it is: ASCII letters, digits, `_` and `-`, starting with a
/// letter.
fn is_plain_tag_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn edit_private(job: &Job, request: &MediaEditRequest) -> Result<Checked, AppError> {
    let first = read_persistent(job.service, job.input, job.size, job.cancel)?;
    let capability = capability_of(job.writable, &first, job.input)?;
    if !capability.can_edit {
        return Err(refusal(&capability));
    }
    let file_type = file_type(&first);
    let has_iptc = first.tags.iter().any(|tag| tag.family0 == "IPTC");

    let mut args: Vec<&str> = Vec::new();
    if request
        .changes
        .iter()
        .any(|change| spec(change.field()).mwg)
    {
        args.extend(["-use", "MWG"]);
    }
    args.push("-XMPToolkit=");
    if has_iptc && iptc_needs_utf8(&first, request)? {
        args.push("-IPTC:CodedCharacterSet=UTF8");
    }

    // Each value goes into its own private file: ExifTool reads its bytes as the value, so no value is ever
    // an argument (ADR-012 as amended).
    let mut value_files: Vec<PrivateTempFile> = Vec::new();
    let mut assignments: Vec<String> = Vec::new();
    for change in &request.changes {
        let spec = spec(change.field());
        // The field's tag and, for the title, which no MWG tag covers, its IPTC copy where the file has
        // IPTC, as the MWG tags write theirs.
        let mut targets = vec![spec.tag.to_owned()];
        if let Some((name, _)) = spec.iptc
            && !spec.mwg
            && has_iptc
        {
            targets.push(format!("IPTC:{name}"));
        }
        let files = change
            .values()
            .iter()
            .map(|value| value_file(&job.tools.private_dir, value))
            .collect::<Result<Vec<_>, _>>()?;
        for target in &targets {
            if files.is_empty() {
                assignments.push(format!("-{target}="));
            }
            for file in &files {
                assignments.push(format!("-{target}<={}", file.name()));
            }
        }
        value_files.extend(files);
        // Copies of the field that some programs keep elsewhere would still hold the old value.
        assignments.extend(spec.duplicates.iter().map(|tag| format!("-{tag}=")));
        // ExifTool gives the IPTC copy of a time without a time zone the computer's own time zone (IPTC
        // has no time without one), which would tell where the computer is: that copy keeps the day only.
        // The removal must come after the date, which would otherwise write the time again.
        if spec.date
            && change
                .values()
                .first()
                .is_some_and(|value| time_zone(value).is_empty())
        {
            assignments.push("-IPTC:TimeCreated=".to_owned());
        }
    }
    let assignment_refs: Vec<&str> = assignments.iter().map(String::as_str).collect();
    let (output, mut notes) = write(job, &args, &assignment_refs)?;
    drop(value_files);
    // ExifTool says when it cuts an IPTC copy to the IPTC standard's limit; MetaForge's note says it in
    // plain words.
    notes.retain(|note| !note.contains("exceeds length limit"));

    let (before, after) = read_pair(job, &output, &file_type, false)?;
    check_same_data(job, &output, &before, &after, &file_type, false)?;
    check_presentation(&before, &after, true)?;
    for change in &request.changes {
        check_written(&after, change)?;
        notes.extend(iptc_cut(&after, change));
    }
    notes.extend(old_values_left(&before, &after, request));
    Ok(Checked { output, notes })
}

/// Whether the file's IPTC must be switched to UTF-8 to hold the new values: ExifTool writes IPTC in the
/// Latin character set unless the file says it is UTF-8, and puts `?` for every character Latin does not
/// have. The switch is made only when the IPTC values already in the file are plain ASCII, which reads the
/// same either way; otherwise the Edit is refused, as the switch would garble them.
fn iptc_needs_utf8(first: &FileTags, request: &MediaEditRequest) -> Result<bool, AppError> {
    let new_text_beyond_ascii = request
        .changes
        .iter()
        .filter(|change| spec(change.field()).iptc.is_some())
        .flat_map(FieldChange::values)
        .any(|value| !value.is_ascii());
    let utf8 = first
        .first_in("IPTC", "CodedCharacterSet")
        .is_some_and(|tag| tag.text().eq_ignore_ascii_case("UTF8"));
    if !new_text_beyond_ascii || utf8 {
        return Ok(false);
    }
    let iptc_ascii = first
        .tags
        .iter()
        .filter(|tag| tag.family0 == "IPTC")
        .all(|tag| tag.text().is_ascii());
    if iptc_ascii {
        Ok(true)
    } else {
        Err(AppError::InvalidProperty(
            "This file's IPTC metadata uses an older character set that cannot hold some of the new \
             characters, and switching it would garble the file's other IPTC values. Strip the file first, \
             or leave out accented and non-Latin characters."
                .to_owned(),
        ))
    }
}

/// The time zone of a date the catalogue accepted: `Z`, an offset such as `+02:00`, or nothing.
fn time_zone(value: &str) -> &str {
    parse_date(value).map_or("", |(_, zone)| zone)
}

/// A private file holding `value` as UTF-8, for `-Group:Tag<=file`.
fn value_file(dir: &Path, value: &str) -> Result<PrivateTempFile, AppError> {
    let (file, mut writer) = PrivateTempFile::create(dir, "value")?;
    writer
        .write_all(value.as_bytes())
        .and_then(|()| writer.sync_all())
        .map_err(AppError::private)?;
    Ok(file)
}

/// Runs the write: `args`, then `assignments`, then `-o <output> <input>`. Returns the output and the
/// notes to show (ExifTool's warnings, cleaned).
fn write(
    job: &Job,
    args: &[&str],
    assignments: &[&str],
) -> Result<(PrivateTempFile, Vec<String>), AppError> {
    // A fresh name for ExifTool to create: it refuses to write over an existing file.
    let (output, handle) = PrivateTempFile::create_with_extension(
        &job.tools.private_dir,
        "media-output",
        job.extension.as_deref(),
    )?;
    drop(handle);
    std::fs::remove_file(output.path()).map_err(AppError::private)?;

    let mut argv: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    argv.extend(assignments.iter().map(OsStr::new));
    argv.extend([
        OsStr::new("-o"),
        OsStr::new(output.name()),
        OsStr::new(job.input.name()),
    ]);
    let gib = job.size.div_ceil(1 << 30).max(1);
    let watch = Watch {
        output: output.path(),
        max_output_bytes: job.size.saturating_add(WRITE_SLACK_BYTES),
        stall: WRITE_STALL,
        ceiling: Duration::from_secs(600 + 300 * gib),
        cancel: job.cancel,
    };
    let ran =
        run_watched(&job.tools.spec, &argv, &watch).map_err(|_| AppError::MediaToolUnavailable)?;
    let names = [output.name(), job.input.name()];
    let status = match ran.status {
        Ok(status) => status,
        Err(Stopped::Cancelled) => return Err(AppError::SaveCancelled),
        Err(Stopped::Stalled) => {
            return Err(AppError::MediaToolFailed(
                "it stopped making progress".to_owned(),
            ));
        }
        Err(Stopped::OutputTooLarge) => {
            return Err(AppError::MediaToolFailed(
                "the file it wrote grew far larger than the original".to_owned(),
            ));
        }
        Err(Stopped::TimedOut) => {
            return Err(AppError::MediaToolFailed(
                "it did not finish in time".to_owned(),
            ));
        }
    };
    let stdout = String::from_utf8_lossy(&ran.stdout);
    let stderr = String::from_utf8_lossy(&ran.stderr);
    let error = stderr.lines().find(|line| line.starts_with("Error"));
    if !status.success() || error.is_some() {
        let reason = error
            .map(|line| clean_message(line, &names))
            .filter(|reason| !reason.is_empty())
            .unwrap_or_else(|| "it stopped with an error".to_owned());
        return Err(AppError::MediaToolFailed(reason));
    }
    if !output.path().is_file() {
        // Nothing to change: ExifTool leaves the file as it is and writes no output.
        if stdout.contains("unchanged") {
            std::fs::copy(job.input.path(), output.path()).map_err(AppError::private)?;
        } else {
            return Err(AppError::MediaToolFailed("it wrote no file".to_owned()));
        }
    }
    let notes = warning_notes(&stderr, &names);
    Ok((output, notes))
}

/// ExifTool's warnings as notes for the user, cleaned, but for [`INTERNAL_WARNINGS`].
fn warning_notes(stderr: &str, private_names: &[&str]) -> Vec<String> {
    stderr
        .lines()
        .filter(|line| line.starts_with("Warning"))
        .filter(|line| {
            !INTERNAL_WARNINGS
                .iter()
                .any(|internal| line.contains(internal))
        })
        .map(|line| format!("ExifTool: {}", clean_message(line, private_names)))
        .collect()
}

/// ExifTool warnings that tell the user nothing: it cannot delete a TIFF's first directory (MetaForge
/// deletes its tags one by one instead), a tag a Strip asked it to delete is not one it can write or
/// knows (the note on what was left names any that stayed), and a Strip found no orientation or colour
/// tags to copy back.
const INTERNAL_WARNINGS: [&str; 4] = [
    "Can't delete IFD0",
    "doesn't exist or isn't writable",
    "is not defined",
    "No writable tags set from",
];

/// An ExifTool message as plain text for the user: without its "Error:"/"Warning:" label and the name of
/// the private file it was about (any other private file, such as one holding a value, is "a private
/// file"), printable ASCII only, at most 160 characters.
fn clean_message(line: &str, private_names: &[&str]) -> String {
    let mut text = line
        .trim_start_matches("Error:")
        .trim_start_matches("Warning:")
        .trim()
        .to_owned();
    for name in private_names {
        text = text
            .replace(&format!(" - {name}"), "")
            .replace(name, "the file");
    }
    if text.contains(STAGING_MARKER) {
        text = text
            .split(' ')
            .map(|word| {
                if word.contains(STAGING_MARKER) {
                    "a private file"
                } else {
                    word
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
    }
    let plain: String = text
        .chars()
        .filter(|c| (' '..='~').contains(c))
        .take(160)
        .collect();
    plain.trim().to_owned()
}

/// Which reading to run.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadKind {
    Plain,
    /// With the picture data hash.
    Hash,
    /// With embedded and timed metadata.
    Deep,
}

fn read_args(kind: ReadKind) -> Vec<&'static str> {
    let mut args: Vec<&str> = READ_ARGS.to_vec();
    match kind {
        ReadKind::Plain => {}
        ReadKind::Hash => args.extend(HASH_ARGS),
        ReadKind::Deep => args.push(DEEP_ARG),
    }
    args
}

/// Deadline for a reading of files of `size` bytes: longer for every GiB, whole or begun.
fn read_timeout(size: u64, kind: ReadKind) -> Duration {
    let gib = size.div_ceil(1 << 30).max(1);
    let (base, per_gib) = match kind {
        ReadKind::Plain => (60, 30),
        ReadKind::Hash => (120, 60),
        ReadKind::Deep => (120, 180),
    };
    Duration::from_secs(base + per_gib * gib)
}

/// Reads one private file on the persistent reader. Stopped when `cancel` is set.
fn read_persistent(
    service: &MediaService,
    file: &PrivateTempFile,
    size: u64,
    cancel: &AtomicBool,
) -> Result<FileTags, AppError> {
    let mut args = read_args(ReadKind::Plain);
    args.push(file.name());
    let output = service.read(&args, read_timeout(size, ReadKind::Plain), cancel)?;
    let mut files = parse(&output.stdout).ok_or_else(|| {
        AppError::MediaToolFailed("it gave an answer MetaForge could not read".to_owned())
    })?;
    if files.len() != 1 {
        return Err(AppError::MediaToolFailed(
            "it gave an answer MetaForge could not read".to_owned(),
        ));
    }
    files.pop().ok_or(AppError::Internal)
}

/// Reads private files in a process of their own, so a long reading never holds up the persistent reader.
/// Stopped when `cancel` is set.
fn read_once(
    tools: &Tools,
    files: &[&PrivateTempFile],
    kind: ReadKind,
    size: u64,
    cancel: &AtomicBool,
) -> Result<Vec<FileTags>, AppError> {
    let mut args = read_args(kind);
    args.extend(files.iter().map(|file| file.name()));
    let argv: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    let ran = run_once_until(
        &tools.spec,
        &argv,
        read_timeout(size, kind),
        OUTPUT_CAP,
        cancel,
    )
    .map_err(|_| AppError::MediaToolUnavailable)?;
    if ran.cancelled {
        return Err(AppError::SaveCancelled);
    }
    if ran.stdout_over_cap {
        return Err(AppError::MediaTooMuchMetadata);
    }
    if ran.status.is_none() {
        return Err(AppError::MediaToolFailed(
            "it did not finish in time".to_owned(),
        ));
    }
    let parsed = parse(&ran.stdout)
        .filter(|parsed| parsed.len() == files.len())
        .ok_or_else(|| {
            AppError::MediaToolFailed("it gave an answer MetaForge could not read".to_owned())
        })?;
    Ok(parsed)
}

/// Reads the input and the output together, with the picture data hash where ExifTool has one.
fn read_pair(
    job: &Job,
    output: &PrivateTempFile,
    file_type: &str,
    video: bool,
) -> Result<(FileTags, FileTags), AppError> {
    let kind = if !video && HASHED_TYPES.contains(&file_type) {
        ReadKind::Hash
    } else {
        ReadKind::Plain
    };
    let mut both = read_once(
        job.tools,
        &[job.input, output],
        kind,
        job.size.saturating_mul(2),
        job.cancel,
    )?;
    let after = both.pop().ok_or(AppError::Internal)?;
    let before = both.pop().ok_or(AppError::Internal)?;
    if after.errors().next().is_some() || self::file_type(&after) != file_type {
        return Err(AppError::VerificationFailed);
    }
    Ok((before, after))
}

/// The output keeps the input's picture or media data.
fn check_same_data(
    job: &Job,
    output: &PrivateTempFile,
    before: &FileTags,
    after: &FileTags,
    file_type: &str,
    video: bool,
) -> Result<(), AppError> {
    let same = if video {
        structure::same_video_data(job.input.path(), output.path())?
    } else if HASHED_TYPES.contains(&file_type) {
        let hash = |tags: &FileTags| tags.first_in("File", "ImageDataHash").map(Tag::text);
        matches!((hash(before), hash(after)), (Some(a), Some(b)) if !a.is_empty() && a == b)
    } else if file_type == "GIF" {
        structure::same_gif_data(job.input.path(), output.path())?
    } else if file_type == "PSD" {
        structure::same_psd_data(job.input.path(), output.path())?
    } else {
        false
    };
    if same {
        Ok(())
    } else {
        Err(AppError::VerificationFailed)
    }
}

/// The output is shown as the input was: the same EXIF orientation, which browsers and most programs
/// follow, and the same XMP orientation, each where it was; the same rotation of a HEIF image and of a
/// video's tracks; the same colour space tags, PNG gamma and rendering intent and, when `keep_profile`,
/// the same colour profile.
fn check_presentation(
    before: &FileTags,
    after: &FileTags,
    keep_profile: bool,
) -> Result<(), AppError> {
    // No orientation reads as the normal one.
    let orientation_kept = |family0: &str| {
        let orientation = |tags: &FileTags| tags.first_in(family0, "Orientation").map(Tag::numeric);
        match (orientation(before), orientation(after)) {
            (None, None) => true,
            (None, Some(after)) => after == "1",
            (Some(before), None) => before == "1",
            (Some(before), Some(after)) => before == after,
        }
    };
    // A HEIF image's rotation and the one ExifTool works out from a video's tracks; camera makers' notes
    // have tags of the same name, which say how the camera was held and which a Strip removes.
    let rotation = |tags: &FileTags| -> Vec<String> {
        tags.tags
            .iter()
            .filter(|tag| {
                tag.name == "Rotation" && matches!(tag.family0.as_str(), "QuickTime" | "Composite")
            })
            .map(Tag::numeric)
            .collect()
    };
    let numeric =
        |tags: &FileTags, family0: &str, name: &str| tags.first_in(family0, name).map(Tag::numeric);
    let kept_where_present = |family0: &str, name: &str| {
        numeric(before, family0, name)
            .is_none_or(|value| numeric(after, family0, name) == Some(value))
    };
    let profile = |tags: &FileTags| -> Vec<(String, String)> {
        tags.tags
            .iter()
            .filter(|tag| tag.family0 == "ICC_Profile")
            .map(|tag| (tag.name.clone(), tag.text()))
            .collect()
    };
    let ok = orientation_kept("EXIF")
        && orientation_kept("XMP")
        && rotation(before) == rotation(after)
        && kept_where_present("EXIF", "ColorSpace")
        && kept_where_present("PNG", "Gamma")
        && kept_where_present("PNG", "SRGBRendering")
        && (!keep_profile || profile(before) == profile(after));
    if ok {
        Ok(())
    } else {
        Err(AppError::VerificationFailed)
    }
}

/// After a video Strip, every header date reads as zero.
fn check_dates_zeroed(after: &FileTags) -> Result<(), AppError> {
    let names = [
        "CreateDate",
        "ModifyDate",
        "TrackCreateDate",
        "TrackModifyDate",
        "MediaCreateDate",
        "MediaModifyDate",
    ];
    let left = after
        .tags
        .iter()
        .filter(|tag| tag.family0 == "QuickTime" && names.contains(&tag.name.as_str()))
        .any(|tag| tag.text() != ZERO_DATE);
    if left {
        Err(AppError::VerificationFailed)
    } else {
        Ok(())
    }
}

/// After an Edit, every copy of the field reads back exactly as written (E4): its XMP copy, which every
/// format MetaForge edits holds; its EXIF and IPTC copies wherever the output has them (an IPTC copy may be
/// cut to the IPTC standard's limit, as ExifTool cuts it); the value the Metadata Working Group's rules
/// give, which programs that follow them show; and none of the duplicates the Edit removes is left. A
/// cleared field has no copy left.
fn check_written(after: &FileTags, change: &FieldChange) -> Result<(), AppError> {
    let spec = spec(change.field());
    let duplicates_gone = spec.duplicates.iter().all(|duplicate| {
        let (group, name) = duplicate.split_once(':').unwrap_or_default();
        !after
            .tags
            .iter()
            .any(|tag| tag.name == name && (tag.family0 == group || tag.family1 == group))
    });
    let written = if spec.date {
        date_written(after, change.values().first().map(String::as_str))
    } else {
        text_written(after, spec, change.values())
    };
    if duplicates_gone && written {
        Ok(())
    } else {
        Err(AppError::VerificationFailed)
    }
}

/// The tags with this family 0 group and name.
fn tags_in<'a>(tags: &'a FileTags, family0: &str, name: &str) -> Vec<&'a Tag> {
    tags.tags
        .iter()
        .filter(|tag| tag.family0 == family0 && tag.name == name)
        .collect()
}

/// A text field's copies hold `values`, or none is left when there are none.
fn text_written(after: &FileTags, spec: &FieldSpec, values: &[String]) -> bool {
    let (family1, name) = spec.check;
    let xmp: Vec<&Tag> = after.find(family1, name).collect();
    let exif = spec
        .exif
        .map(|name| tags_in(after, "EXIF", name))
        .unwrap_or_default();
    let iptc = spec
        .iptc
        .map(|(name, _)| tags_in(after, "IPTC", name))
        .unwrap_or_default();
    let reconciled: Vec<&Tag> = if spec.mwg {
        let (group, name) = shown_tag(spec.field);
        after.find(group, name).collect()
    } else {
        Vec::new()
    };
    if values.is_empty() {
        return xmp.is_empty() && exif.is_empty() && iptc.is_empty() && reconciled.is_empty();
    }
    let limit = spec.iptc.map_or(usize::MAX, |(_, limit)| limit);
    !xmp.is_empty()
        && xmp.iter().all(|tag| holds(&tag.value, values))
        && exif.iter().all(|tag| holds(&tag.value, values))
        && iptc.iter().all(|tag| holds_cut(&tag.value, values, limit))
        && (!spec.mwg
            || (!reconciled.is_empty() && reconciled.iter().all(|tag| holds(&tag.value, values))))
}

/// Whether `value` is exactly `expected`: one value, or a list of them in order.
fn holds(value: &Value, expected: &[String]) -> bool {
    match value {
        Value::List(items) => {
            items.len() == expected.len()
                && items
                    .iter()
                    .zip(expected)
                    .all(|(item, want)| item.reads_as(want))
        }
        single => matches!(expected, [want] if single.reads_as(want)),
    }
}

/// As [`holds`], for an IPTC copy, each of whose values may be cut to `limit` bytes.
fn holds_cut(value: &Value, expected: &[String], limit: usize) -> bool {
    let items: Vec<&Value> = match value {
        Value::List(items) => items.iter().collect(),
        single => vec![single],
    };
    items.len() == expected.len()
        && items
            .iter()
            .zip(expected)
            .all(|(item, want)| item.reads_as(want) || is_cut(&item.display(), want, limit))
}

/// Whether `read` is `written` cut to `limit` bytes as ExifTool cuts an IPTC value: the first `limit`
/// bytes, with a `.` for each byte of a character the cut split.
fn is_cut(read: &str, written: &str, limit: usize) -> bool {
    let (read, written) = (read.as_bytes(), written.as_bytes());
    written.len() > limit
        && read.len() == limit
        && read
            .iter()
            .zip(written)
            .all(|(read, written)| read == written || (*read == b'.' && *written >= 0x80))
}

/// The date's copies hold `value`, or none is left when there is none: XMP's as written; EXIF's date and
/// time, with no fraction of a second, and its time zone as an offset (`Z` as `+00:00`) or none; IPTC's
/// day and, only when the value has a time zone, its time; and the MWG's value, which comes from EXIF or,
/// in a file without EXIF, from XMP.
fn date_written(after: &FileTags, value: Option<&str>) -> bool {
    let texts = |family0: &str, name: &str| -> Vec<String> {
        tags_in(after, family0, name)
            .iter()
            .map(|tag| tag.text())
            .collect()
    };
    let xmp: Vec<String> = after
        .find("XMP-photoshop", "DateCreated")
        .map(Tag::text)
        .collect();
    let exif_date = texts("EXIF", "DateTimeOriginal");
    let exif_fraction = texts("EXIF", "SubSecTimeOriginal");
    let exif_zone = texts("EXIF", "OffsetTimeOriginal");
    let iptc_day = texts("IPTC", "DateCreated");
    let iptc_time = texts("IPTC", "TimeCreated");
    let reconciled: Vec<String> = after
        .find("MWG", "DateTimeOriginal")
        .map(Tag::text)
        .collect();
    let Some(value) = value else {
        return [
            xmp,
            exif_date,
            exif_fraction,
            exif_zone,
            iptc_day,
            iptc_time,
            reconciled,
        ]
        .iter()
        .all(Vec::is_empty);
    };
    let zone = time_zone(value);
    let offset = if zone == "Z" { "+00:00" } else { zone };
    let (Some(date_time), Some(day), Some(time)) =
        (value.get(..19), value.get(..10), value.get(11..19))
    else {
        return false;
    };
    let all_are = |found: &[String], want: &str| found.iter().all(|text| text == want);
    xmp == [value]
        && all_are(&exif_date, date_time)
        && exif_fraction.is_empty()
        && if offset.is_empty() {
            exif_zone.is_empty() && iptc_time.is_empty()
        } else {
            all_are(&exif_zone, offset) && all_are(&iptc_time, &format!("{time}{offset}"))
        }
        && all_are(&iptc_day, day)
        && !reconciled.is_empty()
        && reconciled
            .iter()
            .all(|text| text == value || *text == format!("{date_time}{offset}"))
}

/// A note on the IPTC copies of the field that hold only the start of a value, as the IPTC standard's
/// limit asks.
fn iptc_cut(after: &FileTags, change: &FieldChange) -> Option<String> {
    let spec = spec(change.field());
    let (name, limit) = spec.iptc?;
    let cut = change.values().iter().any(|value| value.len() > limit)
        && !tags_in(after, "IPTC", name).is_empty();
    cut.then(|| {
        format!(
            "The IPTC standard lets the file's IPTC copy of the {} hold at most {limit} bytes of each value, \
             so it keeps only the start of a longer one; the XMP copy keeps all of it.",
            label(spec.field)
        )
    })
}

/// Notes naming the tags of the output that still hold a changed field's old value: copies of it that
/// neither the MWG tags nor the duplicates an Edit removes cover, such as a date also kept as the date the
/// picture was digitised. Only tags that reveal something ([`kinds_of`]) are searched; a date matches on
/// its date and time.
fn old_values_left(before: &FileTags, after: &FileTags, request: &MediaEditRequest) -> Vec<String> {
    let mut notes = Vec::new();
    for change in &request.changes {
        let field = change.field();
        let date = spec(field).date;
        let old_values = old_field_values(before, field);
        let new_values = change.values();
        let gone: Vec<&String> = old_values
            .iter()
            .filter(|value| {
                !value.trim().is_empty()
                    && if date {
                        // A date that keeps its date and time (and changes only its time zone) is not gone.
                        value.get(..19).is_some_and(|date_time| {
                            !new_values
                                .iter()
                                .any(|new| new.get(..19) == Some(date_time))
                        })
                    } else {
                        !new_values.contains(value)
                    }
            })
            .collect();
        let still_holds = |item: &String| {
            gone.iter().any(|old| {
                if date {
                    old.get(..19)
                        .is_some_and(|date_time| item.starts_with(date_time))
                } else {
                    item == *old
                }
            })
        };
        let mut names: Vec<String> = Vec::new();
        for tag in &after.tags {
            if kinds_of(tag).is_empty() || !tag.value.items().iter().any(still_holds) {
                continue;
            }
            let name = format!("{} ({})", tag.name, tag.family1);
            if !names.contains(&name) {
                names.push(name);
            }
        }
        if !names.is_empty() {
            notes.push(format!(
                "These tags still hold the old {}: {}.",
                label(field),
                names.join(", ")
            ));
        }
    }
    notes
}

/// Every value `field` has in `tags`: the one inspection shows, and those of each copy of the field that
/// an Edit writes or removes (its XMP, EXIF and IPTC tags, a PNG file's text and the other duplicates),
/// each once. A copy can hold a value the others do not, such as a title only a PNG's text holds.
fn old_field_values(tags: &FileTags, field: MediaField) -> Vec<String> {
    let spec = spec(field);
    let mut values: Vec<String> = report::field_values(tags)
        .into_iter()
        .find(|shown| shown.field == field)
        .map(|shown| shown.values)
        .unwrap_or_default();
    let mut copies: Vec<&Tag> = tags.find(spec.check.0, spec.check.1).collect();
    if let Some(name) = spec.exif {
        copies.extend(tags_in(tags, "EXIF", name));
    }
    if let Some((name, _)) = spec.iptc {
        copies.extend(tags_in(tags, "IPTC", name));
    }
    for duplicate in spec.duplicates {
        let (group, name) = duplicate.split_once(':').unwrap_or_default();
        copies.extend(
            tags.tags
                .iter()
                .filter(|tag| tag.name == name && (tag.family0 == group || tag.family1 == group)),
        );
    }
    for item in copies.iter().flat_map(|tag| tag.value.items()) {
        if !values.contains(&item) {
            values.push(item);
        }
    }
    values
}

/// Notes naming the tags still in the output that ExifTool could not remove: those that reveal something
/// (a video's track details, a Photoshop file's printer), those it does not know, which may hold
/// anything, and in a TIFF every tag of its image directories the Strip asked it to delete.
fn left_behind(after: &FileTags, tiff: bool, video: bool) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for tag in &after.tags {
        if KEPT_NAMES.contains(&tag.name.as_str()) || tag.family0 == "ICC_Profile" {
            continue;
        }
        if video && tag.family0 == "QuickTime" && tag.text() == ZERO_DATE {
            continue;
        }
        let asked_to_delete =
            tiff && in_tiff_image_directory(tag) && !TIFF_IMAGE_TAGS.contains(&tag.name.as_str());
        if kinds_of(tag).is_empty() && !asked_to_delete && !is_unknown_tag(tag) {
            continue;
        }
        let label = format!("{} ({})", tag.name, tag.family1);
        if !names.contains(&label) {
            names.push(label);
        }
    }
    if names.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "ExifTool could not remove these tags, so they are still in the file: {}.",
        short_list(&names)
    )]
}

/// The first dozen of `names`, joined, and how many more there are.
fn short_list(names: &[String]) -> String {
    let shown: Vec<&str> = names.iter().take(12).map(String::as_str).collect();
    let more = names.len() - shown.len();
    let mut list = shown.join(", ");
    if more > 0 {
        list.push_str(&format!(" and {more} more"));
    }
    list
}

/// After a PNG Strip, a note on the parts (chunks) of the output that neither hold the picture nor are
/// read by ExifTool, such as a program's own data: ExifTool keeps them, and nothing tells what they hold.
fn png_unread_note(output: &PrivateTempFile) -> Result<Vec<String>, AppError> {
    let unread =
        structure::png_unread_chunks(output.path()).map_err(|_| AppError::VerificationFailed)?;
    if unread.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec![format!(
        "The file still holds parts that neither ExifTool nor MetaForge can read, so they may hold \
         anything, personal information included: {}.",
        short_list(&unread)
    )])
}

/// After a video Strip, a note on the timed metadata its tracks still hold (`-ee3`), which container
/// tags do not cover (E9).
fn timed_residue(job: &Job, output: &PrivateTempFile) -> Vec<String> {
    let label = "Container tags only: the video's own tracks were not changed.";
    let read = match read_once(job.tools, &[output], ReadKind::Deep, job.size, job.cancel) {
        Ok(mut files) => files.pop(),
        Err(AppError::MediaTooMuchMetadata) => {
            return vec![format!(
                "{label} They hold more timed metadata than MetaForge can list, so check the video before sharing it."
            )];
        }
        Err(_) => None,
    };
    let Some(tags) = read else {
        return vec![format!(
            "{label} MetaForge could not finish looking for timed metadata (such as GPS tracks) in them."
        )];
    };
    let timed: Vec<&Tag> = tags
        .tags
        .iter()
        .filter(|tag| tag.document != "Main" && !kinds_of(tag).is_empty())
        .collect();
    if timed.is_empty() {
        return vec![format!(
            "{label} A scan of them found no timed metadata such as GPS tracks."
        )];
    }
    let locations = timed.iter().filter(|tag| tag.family2 == "Location").count();
    let samples = {
        let mut seen: Vec<(&str, &str)> = timed
            .iter()
            .map(|tag| (tag.family1.as_str(), tag.document.as_str()))
            .collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len()
    };
    vec![format!(
        "{label} They still hold timed metadata that MetaForge cannot remove: {} values in {samples} samples, {locations} of them locations.",
        timed.len()
    )]
}

/// Ends the save when the user has asked to cancel it.
fn stop_if_cancelled(cancel: &AtomicBool) -> Result<(), AppError> {
    if cancel.load(Ordering::Relaxed) {
        Err(AppError::SaveCancelled)
    } else {
        Ok(())
    }
}

/// Copies what `reader` yields into `writer`, as `io::copy` does, and returns how many bytes that was.
/// Stopped with [`AppError::SaveCancelled`] as soon as `cancel` is set; a failure to read or to write is
/// told by `read_error` or `write_error`, as the file it happened on calls for.
fn copy_unless_cancelled(
    reader: &mut impl Read,
    writer: &mut impl Write,
    cancel: &AtomicBool,
    read_error: fn(io::Error) -> AppError,
    write_error: fn(io::Error) -> AppError,
) -> Result<u64, AppError> {
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut copied = 0u64;
    loop {
        stop_if_cancelled(cancel)?;
        let read = match reader.read(&mut buffer) {
            Ok(0) => return Ok(copied),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(read_error(error)),
        };
        writer.write_all(&buffer[..read]).map_err(write_error)?;
        copied += read as u64;
    }
}

fn refusal(capability: &Capability) -> AppError {
    AppError::UnsupportedFormat(
        capability
            .reason
            .clone()
            .unwrap_or_else(|| "MetaForge cannot change this file.".to_owned()),
    )
}

/// ExifTool's name for the file's type, in capitals and without the words it adds for some variants.
fn file_type(tags: &FileTags) -> String {
    base_type(
        &tags
            .first_in("File", "FileType")
            .map(Tag::text)
            .unwrap_or_default(),
    )
}

/// What MetaForge may do with the file these tags describe.
fn capability_of(
    writable: &WritableTypes,
    tags: &FileTags,
    input: &PrivateTempFile,
) -> Result<Capability, AppError> {
    let file_type = file_type(tags);
    let extension = tags
        .first_in("File", "FileTypeExtension")
        .map(Tag::text)
        .unwrap_or_default();
    let bare_jxl = file_type == "JXL" && {
        let mut head = [0u8; 2];
        let mut file = File::open(input.path()).map_err(AppError::private)?;
        file.read_exact(&mut head).is_ok() && is_bare_jxl(&head)
    };
    let found = capability(&file_type, &extension, writable, bare_jxl);
    if file_type == "TIFF" && holds_raw_data(tags) {
        return Ok(raw_in_tiff());
    }
    if file_type == "AVIF" && is_image_sequence(tags) && found.can_strip {
        return Ok(avif_sequence());
    }
    Ok(found)
}

/// An AVIF file that holds an image sequence (an animation): its brand is `avis`, or it has tracks.
fn is_image_sequence(tags: &FileTags) -> bool {
    let brand_avis = |name: &str| {
        tags.first_in("QuickTime", name).is_some_and(|tag| {
            tag.value.items().iter().any(|brand| brand.trim() == "avis")
                || tag
                    .number
                    .as_ref()
                    .is_some_and(|number| number.items().iter().any(|brand| brand.trim() == "avis"))
        })
    };
    brand_avis("MajorBrand")
        || brand_avis("CompatibleBrands")
        || tags
            .tags
            .iter()
            .any(|tag| tag.family0 == "QuickTime" && tag.family1.starts_with("Track"))
}

/// A TIFF whose images are a camera's sensor data: a colour filter array or linear raw image, or DNG tags.
fn holds_raw_data(tags: &FileTags) -> bool {
    tags.tags.iter().any(|tag| {
        (tag.name == "PhotometricInterpretation"
            && matches!(tag.numeric().as_str(), "32803" | "34892"))
            || tag.name == "DNGVersion"
    })
}

/// The original's extension, as a hint for ExifTool: plain ASCII letters and digits only.
fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .and_then(OsStr::to_str)
        .filter(|extension| {
            (1..=8).contains(&extension.len())
                && extension.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map(str::to_ascii_lowercase)
}

/// Copies `size` bytes from `reader` into a new private file, after the magic-byte router and a check
/// that the private folder has room for `room` times the file. Stopped when `cancel` is set.
fn copy_to_private<R: Read + Seek>(
    tools: &Tools,
    reader: &mut R,
    size: u64,
    extension: Option<&str>,
    room: u64,
    cancel: &AtomicBool,
) -> Result<PrivateTempFile, AppError> {
    match route_reader(reader)? {
        RouteDecision::MediaOrOther => {}
        RouteDecision::Pdf => {
            return Err(AppError::UnsupportedFormat(
                "This file is a PDF; MetaForge reads it with its PDF engine.".to_owned(),
            ));
        }
        RouteDecision::Ooxml { .. } | RouteDecision::UnsupportedOle2 { .. } => {
            return Err(AppError::UnsupportedFormat(
                "This file is an Office document; MetaForge reads it with its Office engine."
                    .to_owned(),
            ));
        }
    }
    check_free_space(
        &tools.private_dir,
        size.saturating_mul(room).saturating_add(WRITE_SLACK_BYTES),
    )?;
    let (private, mut writer) =
        PrivateTempFile::create_with_extension(&tools.private_dir, "media-input", extension)?;
    reader.seek(SeekFrom::Start(0))?;
    let copied = copy_unless_cancelled(
        &mut reader.by_ref().take(size.saturating_add(1)),
        &mut writer,
        cancel,
        AppError::from,
        AppError::private,
    )?;
    if copied != size {
        return Err(AppError::FileChanged);
    }
    writer.flush().map_err(AppError::private)?;
    drop(writer);
    Ok(private)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::exiftool::tags::Value;

    fn tag(
        family0: &str,
        family1: &str,
        family2: &str,
        name: &str,
        value: &str,
        number: Option<&str>,
    ) -> Tag {
        Tag {
            family0: family0.into(),
            family1: family1.into(),
            family2: family2.into(),
            document: "Main".into(),
            copy: None,
            name: name.into(),
            description: String::new(),
            value: Value::Text(value.into()),
            number: number.map(|number| Value::Number(number.into())),
        }
    }

    fn tags(list: Vec<Tag>) -> FileTags {
        FileTags {
            source: String::new(),
            tags: list,
        }
    }

    #[test]
    fn copies_stop_when_the_save_is_cancelled() {
        let data = vec![7u8; 3 * 1024 * 1024 + 5];
        let mut copy = Vec::new();
        let never = AtomicBool::new(false);
        let copied = copy_unless_cancelled(
            &mut data.as_slice(),
            &mut copy,
            &never,
            AppError::from,
            AppError::private,
        );
        assert_eq!(copied, Ok(data.len() as u64));
        assert_eq!(copy, data);
        let mut copy = Vec::new();
        let cancelled = copy_unless_cancelled(
            &mut data.as_slice(),
            &mut copy,
            &AtomicBool::new(true),
            AppError::from,
            AppError::private,
        );
        assert_eq!(cancelled, Err(AppError::SaveCancelled));
        assert!(copy.is_empty());
    }

    #[test]
    fn messages_lose_their_label_private_names_and_odd_characters() {
        let names = ["media-input.metaforge.tmp.0123456789abcdef.jpg"];
        assert_eq!(
            clean_message(
                "Error: Not a valid JPEG - media-input.metaforge.tmp.0123456789abcdef.jpg",
                &names
            ),
            "Not a valid JPEG"
        );
        assert_eq!(
            clean_message(
                "Warning: [minor] Bad \u{202e}thing\u{7} in media-input.metaforge.tmp.0123456789abcdef.jpg",
                &names
            ),
            "[minor] Bad thing in the file"
        );
        assert_eq!(
            clean_message(&format!("Error: {}", "x".repeat(400)), &names).len(),
            160
        );
        // Any other private file, such as one holding a value, is not named either.
        assert_eq!(
            clean_message(
                "Error: Error opening file value.metaforge.tmp.fedcba9876543210",
                &names
            ),
            "Error opening file a private file"
        );
    }

    #[test]
    fn warnings_that_say_nothing_are_not_notes() {
        let stderr = "Warning: [minor] Can't delete IFD0 from TIFF - in.metaforge.tmp.0123456789abcdef.tif\n\
                      Warning: Sorry, EXIF:ImageID doesn't exist or isn't writable\n\
                      Warning: Tag 'EXIF:Exif_0xc5d8' is not defined\n\
                      Warning: No writable tags set from in.metaforge.tmp.0123456789abcdef.tif\n\
                      Warning: Bad PrintIM data\n\
                      Nothing to do.";
        assert_eq!(
            warning_notes(stderr, &["in.metaforge.tmp.0123456789abcdef.tif"]),
            ["ExifTool: Bad PrintIM data"]
        );
    }

    #[test]
    fn orientation_rotation_and_colour_must_survive() {
        let before = tags(vec![
            tag(
                "EXIF",
                "IFD0",
                "Image",
                "Orientation",
                "Rotate 90 CW",
                Some("6"),
            ),
            tag("EXIF", "ExifIFD", "Image", "ColorSpace", "sRGB", Some("1")),
            tag(
                "ICC_Profile",
                "ICC-header",
                "Image",
                "ProfileVersion",
                "4.3.0",
                None,
            ),
        ]);
        let same = tags(before.tags.clone());
        assert!(check_presentation(&before, &same, true).is_ok());
        let turned = tags(vec![
            tag(
                "EXIF",
                "IFD0",
                "Image",
                "Orientation",
                "Horizontal (normal)",
                Some("1"),
            ),
            before.tags[1].clone(),
            before.tags[2].clone(),
        ]);
        assert!(check_presentation(&before, &turned, true).is_err());
        let no_profile = tags(before.tags[..2].to_vec());
        assert!(check_presentation(&before, &no_profile, true).is_err());
        assert!(check_presentation(&before, &no_profile, false).is_ok());
        let no_colour_space = tags(vec![before.tags[0].clone(), before.tags[2].clone()]);
        assert!(check_presentation(&before, &no_colour_space, true).is_err());
        // An orientation tag that says "normal" may come or go.
        let plain = tags(Vec::new());
        let normal = tags(vec![tag(
            "EXIF",
            "IFD0",
            "Image",
            "Orientation",
            "Horizontal (normal)",
            Some("1"),
        )]);
        assert!(check_presentation(&plain, &normal, true).is_ok());
        assert!(check_presentation(&normal, &plain, true).is_ok());
        // A video's rotation, and a HEIF image's.
        for family0 in ["Composite", "QuickTime"] {
            let rotated = tags(vec![tag(family0, family0, "Video", "Rotation", "90", None)]);
            assert!(check_presentation(&rotated, &plain, true).is_err());
            assert!(check_presentation(&rotated, &rotated, true).is_ok());
        }
        // A camera maker's note of how the camera was held goes with the maker notes.
        let held = tags(vec![tag(
            "MakerNotes",
            "Panasonic",
            "Camera",
            "Rotation",
            "1",
            Some("1"),
        )]);
        assert!(check_presentation(&held, &plain, true).is_ok());
    }

    #[test]
    fn each_orientation_must_stay_where_it_was() {
        let orientation = |family0: &str, family1: &str, number: &str| {
            tag(family0, family1, "Image", "Orientation", "", Some(number))
        };
        let plain = tags(Vec::new());
        let xmp_only = tags(vec![orientation("XMP", "XMP-tiff", "6")]);
        let exif_only = tags(vec![orientation("EXIF", "IFD0", "6")]);
        assert!(check_presentation(&xmp_only, &xmp_only, true).is_ok());
        assert!(check_presentation(&xmp_only, &plain, true).is_err());
        // Browsers and most programs follow only EXIF's: an XMP orientation moved into EXIF would turn
        // a picture they show upright.
        assert!(check_presentation(&xmp_only, &exif_only, true).is_err());
        assert!(check_presentation(&exif_only, &xmp_only, true).is_err());
        let both = tags(vec![
            orientation("EXIF", "IFD0", "6"),
            orientation("XMP", "XMP-tiff", "6"),
        ]);
        assert!(check_presentation(&both, &both, true).is_ok());
        assert!(check_presentation(&both, &exif_only, true).is_err());
        assert!(check_presentation(&both, &xmp_only, true).is_err());
    }

    #[test]
    fn written_values_must_read_back_exactly() {
        let text = |value: &str| Value::Text(value.into());
        let list = |values: &[&str]| Value::List(values.iter().map(|value| text(value)).collect());
        let copy = |family0: &str, family1: &str, name: &str, value: Value| Tag {
            value,
            ..tag(family0, family1, "Author", name, "", None)
        };
        // The creator in each copy: XMP, the value the Metadata Working Group's rules give, EXIF and IPTC.
        let creator = |xmp: &str, exif: &str, iptc: &str| {
            tags(vec![
                copy("XMP", "XMP-dc", "Creator", list(&[xmp])),
                copy("Composite", "MWG", "Creator", list(&[xmp])),
                copy("EXIF", "IFD0", "Artist", text(exif)),
                copy("IPTC", "IPTC", "By-line", text(iptc)),
            ])
        };
        let set = |field, value: &str| FieldChange::Set {
            field,
            value: value.into(),
        };
        let sam = set(MediaField::Creator, "Sam Doe");
        let written = creator("Sam Doe", "Sam Doe", "Sam Doe");
        assert!(check_written(&written, &sam).is_ok());
        assert!(check_written(&written, &set(MediaField::Creator, "Sam Doe ")).is_err());
        assert!(check_written(&written, &set(MediaField::Title, "x")).is_err());
        // Every copy must hold the value.
        assert!(check_written(&creator("Sam Doe", "Old", "Sam Doe"), &sam).is_err());
        assert!(check_written(&creator("Sam Doe", "Sam Doe", "Old"), &sam).is_err());
        let mut unreconciled = written.clone();
        unreconciled.tags.remove(1);
        assert!(check_written(&unreconciled, &sam).is_err());
        // No duplicate the Edit removes may be left.
        let mut duplicated = written.clone();
        duplicated
            .tags
            .push(tag("EXIF", "IFD0", "Author", "XPAuthor", "Old", None));
        assert!(check_written(&duplicated, &sam).is_err());
        // The IPTC copy keeps at most 32 bytes of a creator, cut as ExifTool cuts it: the bytes of a
        // character the cut splits become dots.
        let long = "Олександр Петренко";
        let cut = "Олександр Петрен.";
        assert_eq!(cut.len(), 32);
        let long_change = set(MediaField::Creator, long);
        assert!(check_written(&creator(long, long, cut), &long_change).is_ok());
        assert!(check_written(&creator(long, long, "Олександр Петре"), &long_change).is_err());
        assert!(check_written(&creator(long, cut, cut), &long_change).is_err());

        let keywords = tags(vec![
            Tag {
                value: list(&["a", "b"]),
                ..tag("XMP", "XMP-dc", "Image", "Subject", "", None)
            },
            Tag {
                value: list(&["a", "b"]),
                ..tag("Composite", "MWG", "Image", "Keywords", "", None)
            },
        ]);
        let set_list = |values: &[&str]| FieldChange::SetList {
            field: MediaField::Keywords,
            values: values.iter().map(|value| (*value).to_owned()).collect(),
        };
        assert!(check_written(&keywords, &set_list(&["a", "b"])).is_ok());
        assert!(check_written(&keywords, &set_list(&["b", "a"])).is_err());
        let clear = |field| FieldChange::Clear { field };
        assert!(check_written(&keywords, &clear(MediaField::Title)).is_ok());
        assert!(check_written(&keywords, &clear(MediaField::Keywords)).is_err());
        // A cleared field has no copy left, not even the reconciled value.
        let mut reconciled_only = keywords.clone();
        reconciled_only.tags.remove(0);
        assert!(check_written(&reconciled_only, &clear(MediaField::Keywords)).is_err());
        reconciled_only.tags.clear();
        assert!(check_written(&reconciled_only, &clear(MediaField::Keywords)).is_ok());
    }

    #[test]
    fn what_is_left_behind_is_named_once() {
        let after = tags(vec![
            tag("EXIF", "IFD0", "Camera", "Make", "Acme", None),
            tag(
                "EXIF",
                "IFD0",
                "Image",
                "Orientation",
                "Rotate 90 CW",
                Some("6"),
            ),
            tag("EXIF", "IFD0", "Image", "ImageWidth", "32", None),
            tag(
                "QuickTime",
                "QuickTime",
                "Time",
                "CreateDate",
                ZERO_DATE,
                None,
            ),
            tag(
                "Composite",
                "Composite",
                "Location",
                "GPSPosition",
                "x",
                None,
            ),
        ]);
        assert_eq!(
            left_behind(&after, false, true),
            ["ExifTool could not remove these tags, so they are still in the file: Make (IFD0)."]
        );
        assert!(left_behind(&tags(after.tags[1..].to_vec()), false, true).is_empty());
    }

    #[test]
    fn a_tiff_strip_deletes_and_names_every_tag_but_the_pictures() {
        let first = tags(vec![
            tag("EXIF", "IFD0", "Image", "ImageWidth", "24", None),
            tag("EXIF", "IFD0", "Image", "StripOffsets", "624", None),
            tag("EXIF", "IFD0", "Image", "Orientation", "", Some("1")),
            tag("EXIF", "IFD0", "Image", "OwnerName", "Alex Mercer", None),
            tag("EXIF", "IFD0", "Image", "TargetPrinter", "Office", None),
            tag("EXIF", "IFD0", "Image", "Exif_0xc5d8", "secret", None),
            tag("EXIF", "IFD0", "Image", "Odd name", "x", None),
            // The second page, and a reduced copy.
            tag("EXIF", "IFD1", "Author", "Artist", "Alex Mercer", None),
            tag("EXIF", "IFD1", "Image", "OwnerName", "Alex Mercer", None),
            tag("EXIF", "SubIFD", "Image", "ImageHistory", "Edited", None),
            // Not an image directory: -all= removes it whole.
            tag("EXIF", "ExifIFD", "Image", "LensModel", "50mm", None),
            tag("XMP", "XMP-dc", "Author", "Creator", "Alex Mercer", None),
        ]);
        assert_eq!(
            tiff_deletions(&first),
            [
                "-EXIF:OwnerName=",
                "-EXIF:TargetPrinter=",
                "-EXIF:Artist=",
                "-EXIF:ImageHistory="
            ]
        );
        // What stayed: every tag of the image directories but the picture's own, unknown ones included,
        // whatever it reveals.
        let after = tags(vec![
            first.tags[0].clone(),
            first.tags[1].clone(),
            first.tags[2].clone(),
            first.tags[5].clone(),
            tag("EXIF", "IFD0", "Image", "Rating", "5", None),
            tag("EXIF", "IFD0", "Camera", "WhitePoint", "0.31 0.32", None),
        ]);
        assert_eq!(
            left_behind(&after, true, false),
            [
                "ExifTool could not remove these tags, so they are still in the file: Exif_0xc5d8 (IFD0), Rating (IFD0)."
            ]
        );
        // Outside a TIFF, a tag ExifTool does not know is still named; one that reveals nothing is not.
        assert_eq!(
            left_behind(&after, false, false),
            [
                "ExifTool could not remove these tags, so they are still in the file: Exif_0xc5d8 (IFD0)."
            ]
        );
    }

    #[test]
    fn unknown_tags_are_told_by_their_number() {
        let named = |name: &str| tag("Photoshop", "Photoshop", "Image", name, "", None);
        for unknown in ["Photoshop_0x0fa0", "Exif_0xc5d8", "Canon_0x00ff"] {
            assert!(is_unknown_tag(&named(unknown)), "{unknown}");
        }
        for known in [
            "WindowsDEVMODE",
            "_0x0fa0",
            "Photoshop_0x",
            "Photoshop_0xzz",
            "Lens",
        ] {
            assert!(!is_unknown_tag(&named(known)), "{known}");
        }
        assert!(is_plain_tag_name("URL_List"));
        assert!(is_plain_tag_name("Caption-Abstract"));
        for odd in ["", "1Name", "Name=", "Name<x", "Na me", "-Name", "Name\n"] {
            assert!(!is_plain_tag_name(odd), "{odd:?}");
        }
    }

    #[test]
    fn an_animated_avif_is_told_from_a_still_one() {
        let brand = |name: &str, value: Value| Tag {
            value,
            ..tag("QuickTime", "QuickTime", "Video", name, "", None)
        };
        let text = |value: &str| Value::Text(value.into());
        let still = tags(vec![
            brand("MajorBrand", text("AV1 Image File Format (.AVIF)")),
            brand(
                "CompatibleBrands",
                Value::List(vec![text("mif1"), text("avif"), text("miaf")]),
            ),
        ]);
        assert!(!is_image_sequence(&still));
        let by_brand = tags(vec![Tag {
            number: Some(text("avis")),
            ..brand("MajorBrand", text("AVIF Image Sequence"))
        }]);
        assert!(is_image_sequence(&by_brand));
        let by_compatible = tags(vec![brand(
            "CompatibleBrands",
            Value::List(vec![text("msf1"), text("avis")]),
        )]);
        assert!(is_image_sequence(&by_compatible));
        let by_track = tags(vec![tag(
            "QuickTime",
            "Track1",
            "Video",
            "TrackID",
            "1",
            None,
        )]);
        assert!(is_image_sequence(&by_track));
    }

    #[test]
    fn old_values_are_found_in_every_copy_of_the_field() {
        let before = tags(vec![
            tag("PNG", "PNG", "Image", "Title", "Holiday at the lake", None),
            tag("PNG", "PNG", "Author", "Author", "Alex Mercer", None),
            tag("EXIF", "IFD0", "Author", "Artist", "A. Mercer", None),
            tag("XMP", "XMP-dc", "Author", "Creator", "Alex Mercer", None),
        ]);
        assert_eq!(
            old_field_values(&before, MediaField::Title),
            ["Holiday at the lake"]
        );
        assert_eq!(
            old_field_values(&before, MediaField::Creator),
            ["Alex Mercer", "A. Mercer"]
        );
        assert!(old_field_values(&before, MediaField::Keywords).is_empty());
        // After an Edit of the creator, a copy no Edit writes that still holds an old value is named.
        let after = tags(vec![
            tag("XMP", "XMP-dc", "Author", "Creator", "Sam Doe", None),
            tag("EXIF", "ExifIFD", "Image", "OwnerName", "A. Mercer", None),
        ]);
        let request = MediaEditRequest {
            changes: vec![FieldChange::Set {
                field: MediaField::Creator,
                value: "Sam Doe".into(),
            }],
        };
        assert_eq!(
            old_values_left(&before, &after, &request),
            ["These tags still hold the old creator: OwnerName (ExifIFD)."]
        );
    }

    #[test]
    fn raw_sensor_data_in_a_tiff_is_recognised() {
        let raw = tags(vec![tag(
            "EXIF",
            "SubIFD",
            "Image",
            "PhotometricInterpretation",
            "Color Filter Array",
            Some("32803"),
        )]);
        assert!(holds_raw_data(&raw));
        let rgb = tags(vec![tag(
            "EXIF",
            "IFD0",
            "Image",
            "PhotometricInterpretation",
            "RGB",
            Some("2"),
        )]);
        assert!(!holds_raw_data(&rgb));
    }

    #[test]
    fn extensions_are_passed_only_when_plain() {
        assert_eq!(
            extension_of(Path::new("D:/a/photo.JPG")).as_deref(),
            Some("jpg")
        );
        assert_eq!(extension_of(Path::new("D:/a/photo")), None);
        assert_eq!(extension_of(Path::new("D:/a/photo.j p g")), None);
        assert_eq!(extension_of(Path::new("D:/a/photo.verylongext")), None);
    }

    #[test]
    fn reading_arguments_are_fixed_and_plain() {
        for kind in [ReadKind::Plain, ReadKind::Hash, ReadKind::Deep] {
            let args = read_args(kind);
            assert_eq!(&args[..9], READ_ARGS);
            assert!(args.iter().all(|arg| !arg.contains(['\n', '\r'])));
        }
        assert!(read_args(ReadKind::Hash).contains(&"RequestTags=ImageDataHash"));
        assert!(read_args(ReadKind::Deep).contains(&"-ee3"));
        assert!(read_timeout(5 << 30, ReadKind::Plain) > read_timeout(1, ReadKind::Plain));
    }
}
