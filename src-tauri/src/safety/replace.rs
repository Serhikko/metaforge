//! Windows-safe file saving and in-place replacement (ADR-004, ADR-010, F1–F7, W9).
//!
//! Rules this module keeps:
//! - Everything that can be refused (an unstorable timestamp, a bad suffix, a missing confirmation, a file
//!   that changed since it was added) is refused before anything on disk changes.
//! - Once the output is in place the save has happened: later problems (a timestamp or marker that could
//!   not be applied) are reported as warnings on a successful outcome, never as an error.
//! - Save-as-Copy (`SaveMode::Copy`) never overwrites anything: the new name is claimed atomically and the
//!   next free name is tried if another program got there first.
//! - Save As (`SaveMode::CopyToPath`) replaces only the destination the user picked in the system dialog,
//!   and never the original itself: overwriting the original needs `SaveMode::OverwriteInPlace` with its
//!   explicit confirmation.
//! - In-place overwrite uses `ReplaceFileW`, so Created time, permissions, attributes and named streams
//!   stay with the name. If Windows stops part-way, the original is found again by its file identity and
//!   put back; the one remaining copy of a document is never deleted.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Serialize, Serializer};

use crate::error::AppError;
use crate::platform::{self, AlternateStream, FileIdentity, ReplaceFailure, Snapshot, VolumeFs};
use crate::registry::compare_snapshots;
use crate::safety::staging::{StagedFile, VerifiedStagedFile, map_place_error};

/// Default suffix for Save-as-Copy (F7: configurable; avoids advertising the tool name in shared filenames).
pub const DEFAULT_COPY_SUFFIX: &str = "_clean";

/// Name of the NTFS stream that holds the Windows download marker (Mark-of-the-Web).
pub const ZONE_IDENTIFIER_STREAM: &str = "Zone.Identifier";

/// How many `_clean`, `_clean_2`, ... names Save-as-Copy tries before giving up.
const MAX_COPY_NAME_ATTEMPTS: u32 = 1_000;

/// A scanner or indexer may hold the freshly written temporary file for a moment. The placement is
/// retried this many times, this far apart (about 300 ms in total), and only while the target itself is
/// not open in another program.
const BUSY_RETRIES: u32 = 6;
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Upper bound on directory entries examined when looking for an original that Windows renamed aside.
const MAX_RECOVERY_SCAN: usize = 20_000;

const FALLBACK_INTRO: &str = "This drive does not support Windows' safe file replacement, so the original was replaced directly.";
const RECOVERY_INTRO: &str = "Windows could not finish replacing the file in one step, so the cleaned file was moved into place separately.";

/// Parsed NTFS `Zone.Identifier` stream (Mark-of-the-Web): security marker AND privacy finding (F1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MarkOfTheWeb {
    pub zone_id: Option<u32>,
    pub host_url: Option<String>,
    pub referrer_url: Option<String>,
    /// The stream decoded as text, for display. The stream itself is carried over byte for byte.
    pub raw: String,
}

impl MarkOfTheWeb {
    /// Parses `[ZoneTransfer]` key/value pairs from the raw bytes of a `Zone.Identifier` stream.
    pub fn parse(bytes: &[u8]) -> Self {
        let raw = decode_marker_text(bytes);
        let mut zone_id = None;
        let mut host_url = None;
        let mut referrer_url = None;
        let padding = |c: char| c.is_whitespace() || c == '\0';
        for line in raw.lines() {
            let trimmed = line.trim_matches(padding);
            if trimmed.is_empty() || trimmed.starts_with('[') || trimmed.starts_with(';') {
                continue;
            }
            let Some((key, value)) = trimmed.split_once('=') else {
                continue;
            };
            let value = value.trim_matches(padding);
            if value.is_empty() {
                continue;
            }
            match key.trim_matches(padding).to_ascii_lowercase().as_str() {
                "zoneid" => zone_id = value.parse::<u32>().ok(),
                "hosturl" => host_url = Some(value.to_owned()),
                "referrerurl" => referrer_url = Some(value.to_owned()),
                _ => {}
            }
        }
        Self {
            zone_id,
            host_url,
            referrer_url,
            raw,
        }
    }

    /// Reads and parses `Zone.Identifier` from `path`, returning `Ok(None)` if absent or unsupported.
    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        Ok(platform::read_zone_identifier(path)?
            .as_deref()
            .map(Self::parse))
    }
}

/// Windows writes the marker as ANSI/UTF-8 text; some tools write UTF-16 with a byte-order mark.
fn decode_marker_text(bytes: &[u8]) -> String {
    let text = if let Some(utf16) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = utf16
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        let without_bom = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        String::from_utf8_lossy(without_bom).into_owned()
    };
    text.trim_matches('\0').to_owned()
}

/// How a staged file should be committed to disk (ADR-004).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveMode {
    /// Default: write a new copy beside the original using `suffix` (auto-incrementing if taken).
    Copy { suffix: String },
    /// Save to an explicit destination chosen via Rust's native Save As dialog. An existing file there is
    /// replaced (the dialog asked); the original itself is refused.
    CopyToPath(PathBuf),
    /// Opt-in: replace the original in-place via `ReplaceFileW`. Session Undo is cut in v1 (ADR-004).
    OverwriteInPlace {
        /// Must be `true`; prevents accidental irreversible overwrites.
        confirmed_irreversible: bool,
        /// Must be `true` to temporarily clear & restore the Read-Only attribute on a read-only original (F1).
        allow_readonly: bool,
        /// Remove the named data streams the saved file carries over from the original, other than the
        /// download marker (decided by the project owner on 2026-12-07, ADR-021). Off unless asked for.
        remove_other_streams: bool,
    },
}

/// Optional OS timestamps to apply strictly AFTER final file placement (N7, N9).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TargetOsTimestamps {
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
}

/// Structured result of committing a staged file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplaceOutcome {
    /// Where the saved file is, for display. Paths are never accepted back from the frontend (ADR-009).
    #[serde(serialize_with = "serialize_display_path")]
    pub output_path: PathBuf,
    /// The original was replaced without `ReplaceFileW`; the warnings say what was carried over.
    pub used_fallback: bool,
    pub hard_link_count: u32,
    /// The saved file carries the Windows download marker (`Zone.Identifier`).
    pub carried_mark_of_the_web: bool,
    /// Every named data stream the saved file carries. Streams other than the download marker come from
    /// the original unchanged and are not examined or cleaned.
    pub carried_streams: Vec<String>,
    /// The saved file as MetaForge left it, for `FileRegistry::refresh_after_save`. `None` if it could not
    /// be read back, in which case the registry entry must not be refreshed.
    #[serde(skip)]
    pub placed: Option<Snapshot>,
    pub warnings: Vec<String>,
}

fn serialize_display_path<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&dunce::simplified(path).to_string_lossy())
}

/// Validates a user-configured Save-as-Copy filename suffix against Windows naming rules.
pub fn validate_suffix(suffix: &str) -> Result<(), AppError> {
    if suffix.is_empty() || suffix.len() > 64 {
        return Err(AppError::InvalidSuffix);
    }
    if suffix.ends_with('.') || suffix.ends_with(' ') {
        return Err(AppError::InvalidSuffix);
    }
    for ch in suffix.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'
            )
        {
            return Err(AppError::InvalidSuffix);
        }
    }
    Ok(())
}

/// The `attempt`-th copy name beside `original`: `report_clean.docx`, then `report_clean_2.docx`, ...
/// Built from the original's own name without any lossy text conversion.
fn copy_candidate(original: &Path, suffix: &str, attempt: u32) -> Result<PathBuf, AppError> {
    let parent = original.parent().ok_or(AppError::Internal)?;
    let stem = original
        .file_stem()
        .filter(|stem| !stem.is_empty())
        .unwrap_or(OsStr::new("file"));
    let mut name = OsString::from(stem);
    name.push(suffix);
    if attempt > 1 {
        name.push(format!("_{attempt}"));
    }
    if let Some(extension) = original.extension() {
        name.push(".");
        name.push(extension);
    }
    Ok(parent.join(name))
}

/// The copy name Save-as-Copy would use right now, for showing to the user before saving.
///
/// This is a preview, not a reservation: the save itself claims its name atomically and moves on to the
/// next one if this name has been taken in the meantime.
pub fn derive_copy_path(original: &Path, suffix: &str) -> Result<PathBuf, AppError> {
    validate_suffix(suffix)?;
    for attempt in 1..=MAX_COPY_NAME_ATTEMPTS {
        let candidate = copy_candidate(original, suffix, attempt)?;
        if std::fs::symlink_metadata(&candidate).is_err() {
            return Ok(candidate);
        }
    }
    Err(no_free_name())
}

fn no_free_name() -> AppError {
    AppError::SaveFailed("no free file name was found for the copy".to_owned())
}

/// A save that did not happen: what to tell the user, and what the attempt left behind.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{error}")]
pub struct SaveError {
    pub error: AppError,
    /// The original as the failed attempt left it, when the attempt had to touch it.
    ///
    /// An in-place overwrite clears a Read-only attribute before the replacement, and Windows may move the
    /// original aside for an instant. When the save then fails both are put back: content, size and
    /// modified time are as they were, but the file system's change time has moved, so the snapshot
    /// recorded when the file was added no longer matches. This is the snapshot that does. Pass it to
    /// `FileRegistry::refresh_after_save` so the user can try again without adding the file anew.
    ///
    /// `None` when the original was not touched (its recorded snapshot is still valid) or when it is no
    /// longer under its name.
    pub original_after: Option<Snapshot>,
}

impl From<AppError> for SaveError {
    fn from(error: AppError) -> Self {
        Self {
            error,
            original_after: None,
        }
    }
}

/// Commits a verified staged file according to `mode`.
///
/// `original` is re-checked against `expected_snapshot` immediately before anything is modified, and
/// `final_os_times` are applied strictly after placement.
pub fn commit_staged_file(
    staged: VerifiedStagedFile,
    original: &Path,
    expected_snapshot: Snapshot,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
) -> Result<ReplaceOutcome, SaveError> {
    // Refuse what can be refused while nothing has changed yet.
    platform::validate_os_timestamps(final_os_times.created, final_os_times.modified)?;
    match &mode {
        SaveMode::Copy { suffix } => validate_suffix(suffix)?,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: false,
            ..
        } => return Err(AppError::OverwriteNotConfirmed.into()),
        SaveMode::CopyToPath(_) | SaveMode::OverwriteInPlace { .. } => {}
    }
    // Re-verify the original immediately before commit (ADR-009).
    compare_snapshots(expected_snapshot, platform::snapshot(original)?)?;
    // The bytes must be on disk before the file takes over a name (an external tool may have written them).
    staged
        .flush_to_disk()
        .map_err(|error| staged_file_error(error, staged.path()))?;

    match mode {
        SaveMode::Copy { suffix } => Ok(commit_as_copy(staged, original, &suffix, final_os_times)?),
        SaveMode::CopyToPath(destination) => Ok(commit_to_path(
            staged,
            original,
            expected_snapshot.identity,
            &destination,
            final_os_times,
        )?),
        SaveMode::OverwriteInPlace {
            allow_readonly,
            remove_other_streams,
            ..
        } => commit_in_place_with(
            &platform::replace_file_w,
            staged,
            original,
            expected_snapshot,
            InPlaceOptions {
                allow_readonly,
                remove_other_streams,
            },
            final_os_times,
        ),
    }
}

/// Maps a failure to open or flush MetaForge's own temporary file. If something else holds it, that is a
/// scanner or indexer, never the user's document.
fn staged_file_error(error: io::Error, staged: &Path) -> AppError {
    if platform::classify_replace_error(&error) == ReplaceFailure::Busy {
        return AppError::StagedFileBusy;
    }
    map_place_error(error, staged)
}

/// Maps a failed placement onto `target`. A sharing violation while `target` is not held by anyone can
/// only be about MetaForge's own temporary file.
fn place_error(error: io::Error, target: &Path) -> AppError {
    // Windows reports a target that another program holds open under several different codes; the open
    // handle itself is the reliable evidence, and nothing can be placed there until it is closed.
    if platform::is_in_use(target) {
        return AppError::FileInUse;
    }
    if platform::classify_replace_error(&error) == ReplaceFailure::Busy {
        return AppError::StagedFileBusy;
    }
    map_place_error(error, target)
}

/// Runs `attempt`, retrying briefly while it fails only because something holds the temporary file.
fn with_busy_retry(target: &Path, attempt: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match attempt() {
            Err(error)
                if tries < BUSY_RETRIES
                    && platform::classify_replace_error(&error) == ReplaceFailure::Busy
                    && !platform::is_in_use(target) =>
            {
                tries += 1;
                std::thread::sleep(BUSY_RETRY_DELAY);
            }
            other => return other,
        }
    }
}

fn identity_at(path: &Path) -> Option<FileIdentity> {
    platform::open_attributes_only(path)
        .and_then(|file| platform::read_identity(&file))
        .ok()
}

fn created_time(path: &Path) -> Option<SystemTime> {
    platform::open_attributes_only(path)
        .and_then(|file| platform::read_basic_times(&file))
        .ok()
        .and_then(|times| times.created)
}

fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The original's download marker as captured before saving.
enum CapturedMarker {
    Absent,
    Bytes(Vec<u8>),
    Unreadable,
}

fn capture_marker(original: &Path) -> CapturedMarker {
    match platform::read_zone_identifier(original) {
        Ok(Some(bytes)) => CapturedMarker::Bytes(bytes),
        Ok(None) => CapturedMarker::Absent,
        Err(_) => CapturedMarker::Unreadable,
    }
}

/// Copies the original's download marker onto a newly saved copy (ADR-010): a cleaned copy of a downloaded
/// file must not look more trustworthy to Windows than the download was.
fn carry_marker_onto_copy(marker: &CapturedMarker, destination: &Path, warnings: &mut Vec<String>) {
    match marker {
        CapturedMarker::Absent => {}
        CapturedMarker::Bytes(bytes) => {
            if platform::write_zone_identifier(destination, bytes).is_err() {
                warnings.push(
                    "The Windows download marker (Zone.Identifier) of the original could not be added to \
                     the saved file. The destination drive may not support it."
                        .to_owned(),
                );
            }
        }
        CapturedMarker::Unreadable => warnings.push(
            "The Windows download marker (Zone.Identifier) of the original could not be read, so it was \
             not added to the saved file."
                .to_owned(),
        ),
    }
}

/// Windows can hand a newly named file the creation date of a file that had the same name seconds
/// earlier ("tunnelling", N8). The saved copy must keep its own creation date, so it is put back.
fn undo_tunnelled_created(
    destination: &Path,
    own_created: Option<SystemTime>,
    warnings: &mut Vec<String>,
) {
    let Some(own_created) = own_created else {
        return;
    };
    if created_time(destination) == Some(own_created) {
        return;
    }
    if platform::set_os_timestamps(destination, Some(own_created), None).is_err() {
        warnings.push(
            "Windows gave the saved file the creation date of an earlier file with the same name, and \
             that could not be corrected."
                .to_owned(),
        );
    }
}

/// Applies the requested dates, reads back what is on disk and builds the outcome. Runs only after the
/// output is in place, so nothing here can fail the save.
fn finish_outcome(
    output_path: PathBuf,
    used_fallback: bool,
    hard_link_count: u32,
    final_os_times: TargetOsTimestamps,
    mut warnings: Vec<String>,
) -> ReplaceOutcome {
    if final_os_times.created.is_some() || final_os_times.modified.is_some() {
        match platform::set_os_timestamps(
            &output_path,
            final_os_times.created,
            final_os_times.modified,
        ) {
            Ok(stored) => {
                let differs = |wanted: Option<SystemTime>, got: Option<SystemTime>| {
                    wanted.is_some() && wanted != got
                };
                if differs(final_os_times.created, stored.created)
                    || differs(final_os_times.modified, stored.modified)
                {
                    warnings.push(
                        "This drive stores file dates less precisely than requested, so the stored \
                         dates differ slightly from the ones asked for."
                            .to_owned(),
                    );
                }
            }
            Err(_) => warnings
                .push("The file was saved, but its file-system dates could not be set.".to_owned()),
        }
    }

    let (carried_streams, placed) = match platform::open_attributes_only(&output_path) {
        Ok(handle) => (
            platform::list_alternate_streams(&handle)
                .unwrap_or_default()
                .into_iter()
                .map(|stream| stream.name)
                .collect::<Vec<_>>(),
            platform::snapshot_handle(&handle).ok(),
        ),
        Err(_) => (Vec::new(), None),
    };
    if placed.is_none() {
        warnings.push(
            "The file was saved, but it could not be read back afterwards. Add it again before making \
             further changes."
                .to_owned(),
        );
    }
    let is_marker = |name: &String| name.eq_ignore_ascii_case(ZONE_IDENTIFIER_STREAM);
    let others: Vec<&str> = carried_streams
        .iter()
        .filter(|name| !is_marker(name))
        .map(String::as_str)
        .collect();
    if !others.is_empty() {
        warnings.push(format!(
            "The saved file still carries {} other named data stream(s) from the original ({}). \
             MetaForge does not examine or clean these.",
            others.len(),
            others.join(", ")
        ));
    }
    ReplaceOutcome {
        carried_mark_of_the_web: carried_streams.iter().any(is_marker),
        output_path,
        used_fallback,
        hard_link_count,
        carried_streams,
        placed,
        warnings,
    }
}

fn commit_as_copy(
    staged: VerifiedStagedFile,
    original: &Path,
    suffix: &str,
    final_os_times: TargetOsTimestamps,
) -> Result<ReplaceOutcome, AppError> {
    let mut warnings = Vec::new();
    let marker = capture_marker(original);
    let own_created = created_time(staged.path());

    // Claim a name atomically: the move fails if the name exists, so a file that another program created
    // a moment ago is never overwritten; the next name is tried instead.
    let mut destination = None;
    for attempt in 1..=MAX_COPY_NAME_ATTEMPTS {
        let candidate = copy_candidate(original, suffix, attempt)?;
        match with_busy_retry(&candidate, || {
            platform::move_file_no_replace(staged.path(), &candidate)
        }) {
            Ok(()) => {
                destination = Some(candidate);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(place_error(error, &candidate)),
        }
    }
    let destination = destination.ok_or_else(no_free_name)?;
    staged.mark_placed();

    if final_os_times.created.is_none() {
        undo_tunnelled_created(&destination, own_created, &mut warnings);
    }
    carry_marker_onto_copy(&marker, &destination, &mut warnings);
    Ok(finish_outcome(
        destination,
        false,
        1,
        final_os_times,
        warnings,
    ))
}

/// True when `destination` is the original itself: the same file under any name (another hard link, a
/// different spelling of the path), or the same path when the file system reports no file identity.
pub(crate) fn is_the_original(
    destination: &Path,
    original: &Path,
    original_identity: FileIdentity,
) -> bool {
    if original_identity.is_known() && identity_at(destination) == Some(original_identity) {
        return true;
    }
    let normalized = |path: &Path| {
        std::path::absolute(path)
            .ok()
            .map(|full| dunce::simplified(&full).to_string_lossy().to_lowercase())
    };
    match (normalized(destination), normalized(original)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn commit_to_path(
    staged: VerifiedStagedFile,
    original: &Path,
    original_identity: FileIdentity,
    destination: &Path,
    final_os_times: TargetOsTimestamps,
) -> Result<ReplaceOutcome, AppError> {
    // Saving "as" the original would overwrite it without the confirmation in-place overwrite requires.
    // The commands refuse this as soon as the Save As dialog returns; this check stays for any other way in.
    if is_the_original(destination, original, original_identity) {
        return Err(AppError::SaveAsOriginal);
    }
    let mut warnings = Vec::new();
    let marker = capture_marker(original);
    let mut own_created = created_time(staged.path());

    let moved = with_busy_retry(destination, || {
        platform::move_file_ex_replace(staged.path(), destination)
    });
    match moved {
        Ok(()) => staged.mark_placed(),
        Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {
            // Another drive: copy into a staged file on that drive first, so the name is still taken over
            // in one atomic step and a crash cannot leave a half-written file under the chosen name.
            let restaged = restage_beside(&staged, destination)?;
            own_created = created_time(restaged.path());
            with_busy_retry(destination, || {
                platform::move_file_ex_replace(restaged.path(), destination)
            })
            .map_err(|error| place_error(error, destination))?;
            restaged.mark_placed();
            drop(staged);
        }
        Err(error) => return Err(place_error(error, destination)),
    }

    if final_os_times.created.is_none() {
        undo_tunnelled_created(destination, own_created, &mut warnings);
    }
    carry_marker_onto_copy(&marker, destination, &mut warnings);
    Ok(finish_outcome(
        destination.to_path_buf(),
        false,
        1,
        final_os_times,
        warnings,
    ))
}

/// Copies a verified staged file into a new journalled staged file in `destination`'s folder and checks
/// the copy byte for byte.
fn restage_beside(
    staged: &VerifiedStagedFile,
    destination: &Path,
) -> Result<VerifiedStagedFile, AppError> {
    let dir = destination.parent().ok_or(AppError::Internal)?;
    let size = std::fs::metadata(staged.path()).map_or(0, |metadata| metadata.len());
    let hint = destination
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut copy = StagedFile::create_in(staged.journal(), dir, &hint, size)?;
    let mut source =
        File::open(staged.path()).map_err(|error| staged_file_error(error, staged.path()))?;
    io::copy(&mut source, copy.writer()?).map_err(|error| map_place_error(error, destination))?;
    drop(source);
    let source_path = staged.path().to_path_buf();
    copy.verify_with(|copied| files_are_identical(&source_path, copied))
}

fn files_are_identical(a: &Path, b: &Path) -> io::Result<()> {
    let mismatch = || io::Error::new(io::ErrorKind::InvalidData, "copy differs from its source");
    let mut left = File::open(a)?;
    let mut right = File::open(b)?;
    if left.metadata()?.len() != right.metadata()?.len() {
        return Err(mismatch());
    }
    let mut left_buf = vec![0u8; 64 * 1024];
    let mut right_buf = vec![0u8; 64 * 1024];
    loop {
        let read = left.read(&mut left_buf)?;
        if read == 0 {
            return Ok(());
        }
        right.read_exact(&mut right_buf[..read])?;
        if left_buf[..read] != right_buf[..read] {
            return Err(mismatch());
        }
    }
}

/// What is recorded about the original before an in-place overwrite, so it can be re-applied if the
/// replacement has to be done without `ReplaceFileW`.
struct CapturedOriginal {
    created: Option<SystemTime>,
    dacl: Option<Vec<u8>>,
    attributes: u32,
    marker: CapturedMarker,
    other_streams: usize,
}

/// Puts the Read-only attribute back on the original when the overwrite does not go through.
///
/// While `ReplaceFileW` may run it works through an open handle, which keeps pointing at the original
/// even if Windows renames it aside or another hard link is the only name it has left. `MoveFileExW`
/// cannot replace a file while any handle to it is open, so the handle is released before the fallback;
/// the attribute is then put back through the path, and only if the path still leads to the same file.
struct ReadOnlyGuard {
    old_file: Option<File>,
    path: PathBuf,
    identity: FileIdentity,
    attributes: u32,
    restore_old: bool,
}

impl ReadOnlyGuard {
    fn release_handle(&mut self) {
        self.old_file = None;
    }
}

impl Drop for ReadOnlyGuard {
    fn drop(&mut self) {
        if !self.restore_old {
            return;
        }
        let file = self.old_file.take().or_else(|| {
            let file = platform::open_for_attribute_update(&self.path).ok()?;
            let same_file =
                platform::read_identity(&file).is_ok_and(|identity| identity == self.identity);
            same_file.then_some(file)
        });
        if let Some(file) = file {
            let _ = platform::write_file_attributes_by_handle(&file, self.attributes);
        }
    }
}

/// The replace primitive, injectable so the failure branches can be exercised deterministically:
/// `(target, replacement)`.
type ReplaceFn<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<()>;

/// The original after a failed attempt that had to touch it: still the same file with the same size and
/// modified time, so only the file system's change time can have moved.
fn vouch_for_original(original: &Path, expected: Snapshot) -> Option<Snapshot> {
    let now = platform::snapshot(original).ok()?;
    (now.identity == expected.identity
        && now.size == expected.size
        && now.modified == expected.modified)
        .then_some(now)
}

/// What an in-place overwrite was allowed and asked to do (`SaveMode::OverwriteInPlace`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct InPlaceOptions {
    allow_readonly: bool,
    remove_other_streams: bool,
}

fn commit_in_place_with(
    replace: ReplaceFn<'_>,
    staged: VerifiedStagedFile,
    original: &Path,
    expected: Snapshot,
    options: InPlaceOptions,
    final_os_times: TargetOsTimestamps,
) -> Result<ReplaceOutcome, SaveError> {
    let mut touched = false;
    let result = overwrite_in_place(
        replace,
        staged,
        original,
        expected,
        options,
        final_os_times,
        &mut touched,
    );
    // Every guard has run by now, so the original is as this attempt leaves it.
    result.map_err(|error| SaveError {
        original_after: if touched {
            vouch_for_original(original, expected)
        } else {
            None
        },
        error,
    })
}

fn overwrite_in_place(
    replace: ReplaceFn<'_>,
    staged: VerifiedStagedFile,
    original: &Path,
    expected: Snapshot,
    options: InPlaceOptions,
    final_os_times: TargetOsTimestamps,
    touched: &mut bool,
) -> Result<ReplaceOutcome, AppError> {
    let mut warnings = Vec::new();

    // Record everything a fallback or a recovery may need, from the very file that was verified, before
    // anything changes. Capturing afterwards would read from the wrong file or from nothing.
    let handle = platform::open_attributes_only(original)?;
    compare_snapshots(expected, platform::snapshot_handle(&handle)?)?;
    let attrs = platform::read_attributes_info(&handle)?;
    if attrs.read_only && !options.allow_readonly {
        return Err(AppError::ReadOnlyFile);
    }
    let captured = CapturedOriginal {
        created: platform::read_basic_times(&handle)
            .ok()
            .and_then(|times| times.created),
        dacl: platform::read_dacl_descriptor(original)
            .ok()
            .filter(|descriptor| !descriptor.is_empty()),
        attributes: attrs.raw_attributes,
        marker: capture_marker(original),
        other_streams: platform::list_alternate_streams(&handle)
            .unwrap_or_default()
            .iter()
            .filter(|stream| !stream.name.eq_ignore_ascii_case(ZONE_IDENTIFIER_STREAM))
            .count(),
    };
    drop(handle);

    // Found out before anything is touched, so a document that is open elsewhere stays exactly as it was.
    if platform::is_in_use(original) {
        return Err(AppError::FileInUse);
    }

    if attrs.hard_link_count > 1 {
        warnings.push(format!(
            "This file has {} hard links. Replacing this name leaves the other link(s) pointing to the old content.",
            attrs.hard_link_count
        ));
    }

    // From here on a failed attempt can leave a trace on the original (an attribute cleared and put back,
    // a move aside and back), which moves its change time. The caller is then handed the new snapshot.
    *touched = true;

    let mut read_only_guard = None;
    if attrs.read_only {
        let old_file = platform::open_for_attribute_update(original)
            .map_err(|error| map_place_error(error, original))?;
        platform::write_file_attributes_by_handle(
            &old_file,
            platform::without_read_only(attrs.raw_attributes),
        )
        .map_err(|error| map_place_error(error, original))?;
        read_only_guard = Some(ReadOnlyGuard {
            old_file: Some(old_file),
            path: original.to_path_buf(),
            identity: expected.identity,
            attributes: attrs.raw_attributes,
            restore_old: true,
        });
    }

    let mut used_fallback = false;
    match with_busy_retry(original, || replace(original, staged.path())) {
        Ok(()) => staged.mark_placed(),
        Err(error) => match platform::classify_replace_error(&error) {
            ReplaceFailure::Unsupported => {
                // Nothing has moved. `MoveFileExW` cannot replace a file that has an open handle, the
                // guard's own included.
                if let Some(guard) = read_only_guard.as_mut() {
                    guard.release_handle();
                }
                with_busy_retry(original, || {
                    platform::move_file_ex_replace(staged.path(), original)
                })
                .map_err(|error| place_error(error, original))?;
                staged.mark_placed();
                used_fallback = true;
                warnings.push(reapply_captured(
                    original,
                    &captured,
                    final_os_times.created.is_none(),
                    FALLBACK_INTRO,
                ));
            }
            ReplaceFailure::PartiallyDone => {
                recover_partial_replace(staged, original, expected, attrs.hard_link_count > 1)?;
                used_fallback = true;
                warnings.push(reapply_captured(
                    original,
                    &captured,
                    final_os_times.created.is_none(),
                    RECOVERY_INTRO,
                ));
            }
            // Nothing was changed: the original is intact and the staged file is deleted on return.
            ReplaceFailure::Busy | ReplaceFailure::Other => {
                let original_gone = std::fs::symlink_metadata(original)
                    .is_err_and(|gone| gone.kind() == io::ErrorKind::NotFound);
                return Err(if original_gone {
                    AppError::FileMissing
                } else {
                    place_error(error, original)
                });
            }
        },
    }

    // The new file now has the name. The old one lives on only if other hard links point at it, and then
    // it gets its Read-only attribute back through the guard's handle.
    if let Some(mut guard) = read_only_guard.take() {
        let old_file_lives_on = attrs.hard_link_count > 1;
        if old_file_lives_on && guard.old_file.is_none() {
            // The fallback had to give the handle up, and the old file's other names are not known.
            guard.restore_old = false;
            warnings.push(
                "The original's other hard link(s) are no longer marked Read-only; on this drive that \
                 could not be put back."
                    .to_owned(),
            );
        } else {
            guard.restore_old = old_file_lives_on;
        }
        drop(guard);
        if platform::write_file_attributes(original, attrs.raw_attributes).is_err() {
            warnings.push(
                "The file was saved, but its Read-only attribute could not be set again."
                    .to_owned(),
            );
        }
    }

    if options.remove_other_streams {
        remove_other_streams(original, &mut warnings);
    }

    Ok(finish_outcome(
        original.to_path_buf(),
        used_fallback,
        attrs.hard_link_count,
        final_os_times,
        warnings,
    ))
}

/// Removes the named data streams the file now at `path` carries besides the download marker (ADR-021),
/// and says which were removed and how many could not be. Runs only after the new file is in place, so
/// nothing here can fail the save; `finish_outcome` then names any stream the file still carries.
fn remove_other_streams(path: &Path, warnings: &mut Vec<String>) {
    let listed = platform::open_attributes_only(path).and_then(|handle| {
        Ok((
            platform::read_identity(&handle)?,
            platform::list_alternate_streams(&handle)?,
        ))
    });
    let Ok((identity, streams)) = listed else {
        warnings.push(
            "The other named data streams of the saved file could not be listed, so none was removed."
                .to_owned(),
        );
        return;
    };
    let mut removed = Vec::new();
    let mut failed = 0usize;
    for stream in streams
        .into_iter()
        .filter(|stream| !stream.name.eq_ignore_ascii_case(ZONE_IDENTIFIER_STREAM))
    {
        match platform::delete_alternate_stream(path, &stream.name, identity) {
            Ok(()) => removed.push(stream.name),
            Err(_) => failed += 1,
        }
    }
    if !removed.is_empty() {
        warnings.push(format!(
            "Removed {} other named data stream(s) carried over from the original ({}).",
            removed.len(),
            removed.join(", ")
        ));
    }
    if failed > 0 {
        warnings.push(format!(
            "{failed} other named data stream(s) carried over from the original could not be removed."
        ));
    }
}

/// The named data streams of the file at `path` other than the download marker, if it is still the file
/// `expected` describes (ADR-021): what an in-place overwrite carries over unless asked to remove them.
pub fn other_streams(path: &Path, expected: Snapshot) -> Result<Vec<AlternateStream>, AppError> {
    let handle = platform::open_attributes_only(path)?;
    compare_snapshots(expected, platform::snapshot_handle(&handle)?)?;
    Ok(platform::list_alternate_streams(&handle)?
        .into_iter()
        .filter(|stream| !stream.name.eq_ignore_ascii_case(ZONE_IDENTIFIER_STREAM))
        .collect())
}

/// Re-applies what was captured from the original onto the file now under its name, and says truthfully
/// what was and was not carried over. Attributes go last: a Read-only file refuses the other changes.
fn reapply_captured(
    target: &Path,
    captured: &CapturedOriginal,
    keep_created: bool,
    intro: &str,
) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut lost: Vec<&str> = Vec::new();
    let mut note = |ok: bool, what: &'static str| {
        if ok {
            kept.push(what);
        } else {
            lost.push(what);
        }
    };
    // FAT and exFAT have neither permissions nor named streams, so there is nothing to report for them.
    let plain_volume = matches!(
        platform::volume_filesystem(target),
        VolumeFs::Fat32 | VolumeFs::ExFat
    );

    if keep_created {
        note(
            captured.created.is_some_and(|created| {
                platform::set_os_timestamps(target, Some(created), None).is_ok()
            }),
            "creation date",
        );
    }
    if !plain_volume {
        note(
            captured
                .dacl
                .as_ref()
                .is_some_and(|dacl| platform::write_dacl_descriptor(target, dacl).is_ok()),
            "permissions",
        );
    }
    match &captured.marker {
        CapturedMarker::Absent => {}
        CapturedMarker::Bytes(bytes) => note(
            platform::write_zone_identifier(target, bytes).is_ok(),
            "download marker",
        ),
        CapturedMarker::Unreadable => note(false, "download marker"),
    }
    if captured.other_streams > 0 {
        note(false, "other named data streams");
    }
    note(
        platform::write_file_attributes(target, captured.attributes).is_ok(),
        "attributes",
    );

    let mut message = intro.to_owned();
    if !kept.is_empty() {
        message.push_str(&format!(
            " Carried over from the original: {}.",
            kept.join(", ")
        ));
    }
    if !lost.is_empty() {
        message.push_str(&format!(" Not carried over: {}.", lost.join(", ")));
    }
    if !plain_volume {
        message.push_str(" Ownership and audit settings are never carried over this way.");
    }
    message
}

/// Whether `path` is the original. Where a file keeps its id for its whole life (NTFS, ReFS) the id
/// decides. Elsewhere it cannot: FAT and exFAT derive the id from the file's place in its folder, and some
/// network and virtual drives report none. There the size and modified time recorded for the original
/// are compared instead.
fn is_original_file(path: &Path, expected: &Snapshot, stable_ids: bool) -> bool {
    let Ok(file) = platform::open_attributes_only(path) else {
        return false;
    };
    if stable_ids {
        return platform::read_identity(&file).is_ok_and(|identity| identity == expected.identity);
    }
    platform::snapshot_handle(&file)
        .is_ok_and(|now| now.size == expected.size && now.modified == expected.modified)
}

/// Finds the original after Windows renamed it aside during a replacement that then failed. `ReplaceFileW`
/// uses a name beginning with the original's own name followed by `~RF`; every such name is looked at.
///
/// With `rf_names_only` nothing else is. That is required when the original has other hard links (each
/// of them is the same file, and none of them is the one Windows moved) and when files cannot be told
/// apart by id. Otherwise the rest of the folder is searched by file id as well, in case Windows used a
/// name that is not the expected one.
fn find_original_aside(
    original: &Path,
    is_original: &dyn Fn(&Path) -> bool,
    rf_names_only: bool,
) -> Option<PathBuf> {
    let parent = original.parent()?;
    let prefix = format!(
        "{}~rf",
        original.file_name()?.to_string_lossy().to_lowercase()
    );
    let mut others = Vec::new();
    for entry in std::fs::read_dir(parent).ok()?.flatten() {
        let path = entry.path();
        if entry
            .file_name()
            .to_string_lossy()
            .to_lowercase()
            .starts_with(&prefix)
        {
            if is_original(&path) {
                return Some(path);
            }
        } else if !rf_names_only
            && others.len() < MAX_RECOVERY_SCAN
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            others.push(path);
        }
    }
    others.into_iter().find(|path| is_original(path))
}

/// Sorts out the state after `ReplaceFileW` reported that it stopped part-way.
///
/// Returns `Ok(())` only when the cleaned file ended up under the original's name. Otherwise the error says
/// exactly where the user's data is. The staged file is deleted only while the original is known to exist.
fn recover_partial_replace(
    staged: VerifiedStagedFile,
    original: &Path,
    expected: Snapshot,
    has_other_links: bool,
) -> Result<(), AppError> {
    let not_completed =
        || AppError::SaveFailed("Windows could not complete the replacement".to_owned());
    let stable_ids = expected.identity.is_known()
        && matches!(
            platform::volume_filesystem(original),
            VolumeFs::Ntfs | VolumeFs::ReFs
        );
    let is_original = |path: &Path| is_original_file(path, &expected, stable_ids);

    // The original is under its own name: nothing moved, or Windows rolled the replacement back by
    // itself (error 1176; its roll-back was observed to put the original back even over a file that
    // another program created under the name in between). The staged file is intact and is deleted.
    if is_original(original) {
        return Err(not_completed());
    }
    // Windows renamed the original aside. Put it back unless the name has been taken meanwhile.
    if let Some(aside) = find_original_aside(original, &is_original, has_other_links || !stable_ids)
    {
        return match platform::move_file_no_replace(&aside, original) {
            Ok(()) => Err(not_completed()),
            Err(_) => Err(AppError::OriginalRenamedAside {
                name: display_file_name(&aside),
            }),
        };
    }

    // The original is not under its name and was not found beside it, so the staged file may be the only
    // copy of the document left. It is moved into place if the name is free and kept otherwise.
    match platform::move_file_no_replace(staged.path(), original) {
        Ok(()) => {
            staged.mark_placed();
            Ok(())
        }
        Err(_) => {
            let kept = staged.keep_in_place();
            Err(AppError::OutputKeptAside {
                name: display_file_name(&kept),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mark_of_the_web_fields() {
        let raw = b"[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://mail.example.invalid/\r\nHostUrl=https://cdn.example.invalid/doc.docx\r\n";
        let motw = MarkOfTheWeb::parse(raw);
        assert_eq!(motw.zone_id, Some(3));
        assert_eq!(
            motw.host_url.as_deref(),
            Some("https://cdn.example.invalid/doc.docx")
        );
        assert_eq!(
            motw.referrer_url.as_deref(),
            Some("https://mail.example.invalid/")
        );
    }

    #[test]
    fn parses_markers_with_padding_and_other_encodings() {
        // Trailing NUL padding, as some download tools leave it.
        let padded =
            b"[ZoneTransfer]\r\nZoneId=3\0\r\nHostUrl=https://example.invalid/a.docx\0\0\r\n\0\0";
        let motw = MarkOfTheWeb::parse(padded);
        assert_eq!(motw.zone_id, Some(3));
        assert_eq!(
            motw.host_url.as_deref(),
            Some("https://example.invalid/a.docx")
        );

        // UTF-16 little-endian with a byte-order mark.
        let mut utf16 = vec![0xFF, 0xFE];
        for unit in "[ZoneTransfer]\r\nZoneId=4\r\n".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(MarkOfTheWeb::parse(&utf16).zone_id, Some(4));

        // Bytes that are not text at all do not panic and yield no fields.
        let garbage = MarkOfTheWeb::parse(&[0xFF, 0xFE, 0x00, 0xD8, 0x41]);
        assert_eq!(garbage.zone_id, None);
        assert_eq!(MarkOfTheWeb::parse(b"").zone_id, None);
    }

    #[test]
    fn validates_copy_suffixes() {
        assert!(validate_suffix("_clean").is_ok());
        assert!(validate_suffix("-scrubbed").is_ok());
        for bad in [
            "",
            "_bad\\name",
            "_bad/name",
            "_bad:name",
            "_bad*name",
            "_bad.",
            "_bad ",
            "_bad\nline",
        ] {
            assert_eq!(
                validate_suffix(bad),
                Err(AppError::InvalidSuffix),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn copy_names_are_built_from_the_original_name() {
        let original = Path::new("folder").join("report.final.docx");
        let name = |attempt| {
            copy_candidate(&original, "_clean", attempt)
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        assert_eq!(name(1), "report.final_clean.docx");
        assert_eq!(name(2), "report.final_clean_2.docx");
        let no_extension = Path::new("folder").join("README");
        assert_eq!(
            copy_candidate(&no_extension, "_clean", 3)
                .unwrap()
                .file_name()
                .unwrap(),
            "README_clean_3"
        );
    }

    #[test]
    fn the_outcome_serializes_a_display_path_and_hides_the_snapshot() {
        let outcome = ReplaceOutcome {
            output_path: PathBuf::from("folder").join("essay_clean.docx"),
            used_fallback: false,
            hard_link_count: 1,
            carried_mark_of_the_web: true,
            carried_streams: vec![ZONE_IDENTIFIER_STREAM.to_owned()],
            placed: None,
            warnings: Vec::new(),
        };
        let json = serde_json::to_value(&outcome).unwrap();
        assert!(
            json["outputPath"]
                .as_str()
                .unwrap()
                .ends_with("essay_clean.docx")
        );
        assert_eq!(json["carriedStreams"][0], "Zone.Identifier");
        assert!(json.get("placed").is_none());
    }

    #[cfg(windows)]
    mod in_place {
        //! The branches of an in-place overwrite that a healthy NTFS volume never takes on its own, driven
        //! through the injected replace primitive: the unsupported-volume fallback and every state
        //! `ReplaceFileW` can leave behind when it stops part-way.

        use super::super::*;
        use crate::safety::staging::StagingJournal;
        use std::cell::Cell;
        use std::fs;
        use std::io::Write;
        use std::sync::Arc;
        use std::time::UNIX_EPOCH;

        const HIDDEN: u32 = 0x2;
        const READ_ONLY: u32 = 0x1;
        const SHARE_READ: u32 = 0x1;
        const SHARE_WRITE: u32 = 0x2;
        const SHARE_EVERYTHING: u32 = 0x7;
        const MARKER: &[u8] =
            b"[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.invalid/f.docx\r\n";
        /// S-1-5-32-546 (BUILTIN\Guests).
        const GUESTS_SID: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 34, 2, 0, 0];

        struct Scene {
            root: PathBuf,
            journal: Arc<StagingJournal>,
            original: PathBuf,
            snapshot: Snapshot,
            created: SystemTime,
        }

        impl Scene {
            /// A document with an old creation date, the Hidden attribute, a download marker and an
            /// explicit permission entry: everything an overwrite is supposed to keep.
            fn new(label: &str) -> Self {
                let mut bytes = [0u8; 8];
                getrandom::fill(&mut bytes).unwrap();
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                let root = std::env::temp_dir().join(format!("metaforge-inplace-{label}-{hex}"));
                let docs = root.join("docs");
                fs::create_dir_all(&docs).unwrap();
                let original = docs.join("doc.docx");
                fs::write(&original, b"ORIGINAL").unwrap();
                platform::write_zone_identifier(&original, MARKER).unwrap();
                let dacl = platform::read_dacl_descriptor(&original).unwrap();
                platform::write_dacl_descriptor(&original, &with_guests_entry(&dacl)).unwrap();
                let attrs = platform::read_file_attributes(&original).unwrap();
                platform::write_file_attributes(&original, attrs | HIDDEN).unwrap();
                let created = UNIX_EPOCH + Duration::from_secs(978_307_200); // 2001-01-01
                platform::set_os_timestamps(&original, Some(created), None).unwrap();
                Self {
                    journal: Arc::new(StagingJournal::open(root.join("journal"))),
                    snapshot: platform::snapshot(&original).unwrap(),
                    root,
                    original,
                    created,
                }
            }

            fn docs(&self) -> &Path {
                self.original.parent().unwrap()
            }

            fn stage(&self) -> VerifiedStagedFile {
                let mut staged =
                    StagedFile::create_in(&self.journal, self.docs(), "doc", 7).unwrap();
                staged.writer().unwrap().write_all(b"CLEANED").unwrap();
                staged.verify_with(|_| Ok::<(), ()>(())).unwrap()
            }

            fn overwrite(&self, replace: ReplaceFn<'_>) -> Result<ReplaceOutcome, AppError> {
                commit_in_place_with(
                    replace,
                    self.stage(),
                    &self.original,
                    self.snapshot,
                    InPlaceOptions {
                        allow_readonly: true,
                        remove_other_streams: false,
                    },
                    TargetOsTimestamps::default(),
                )
                .map_err(|failure| failure.error)
            }

            fn names(&self) -> Vec<String> {
                let mut names: Vec<String> = fs::read_dir(self.docs())
                    .unwrap()
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                names
            }

            fn journal_entries(&self) -> usize {
                fs::read_dir(self.journal.dir()).map_or(0, |entries| entries.count())
            }

            fn has_guests_entry(&self, path: &Path) -> bool {
                platform::read_dacl_descriptor(path)
                    .unwrap()
                    .windows(GUESTS_SID.len())
                    .any(|window| window == GUESTS_SID)
            }
        }

        impl Drop for Scene {
            fn drop(&mut self) {
                if let Ok(entries) = fs::read_dir(self.docs()) {
                    for entry in entries.flatten() {
                        if let Ok(attrs) = platform::read_file_attributes(&entry.path()) {
                            let _ =
                                platform::write_file_attributes(&entry.path(), attrs & !READ_ONLY);
                        }
                    }
                }
                let _ = fs::remove_dir_all(&self.root);
            }
        }

        /// Appends an explicit `BUILTIN\Guests` read entry to a self-relative security descriptor.
        fn with_guests_entry(descriptor: &[u8]) -> Vec<u8> {
            let dacl_at = u32::from_le_bytes(descriptor[16..20].try_into().unwrap()) as usize;
            let acl_size =
                u16::from_le_bytes(descriptor[dacl_at + 2..dacl_at + 4].try_into().unwrap());
            let ace_count =
                u16::from_le_bytes(descriptor[dacl_at + 4..dacl_at + 6].try_into().unwrap());
            let mut ace = [0u8; 24]; // ACCESS_ALLOWED_ACE: header (4) + mask (4) + SID (16)
            ace[2..4].copy_from_slice(&24u16.to_le_bytes());
            ace[4..8].copy_from_slice(&0x0012_0089u32.to_le_bytes()); // FILE_GENERIC_READ
            ace[8..24].copy_from_slice(&GUESTS_SID);
            let mut out = descriptor[..dacl_at + acl_size as usize].to_vec();
            out[dacl_at + 2..dacl_at + 4].copy_from_slice(&(acl_size + 24).to_le_bytes());
            out[dacl_at + 4..dacl_at + 6].copy_from_slice(&(ace_count + 1).to_le_bytes());
            out.extend_from_slice(&ace);
            out
        }

        fn os_error(code: i32) -> io::Error {
            io::Error::from_raw_os_error(code)
        }

        fn aside_name(target: &Path) -> PathBuf {
            let mut name = target.as_os_str().to_os_string();
            name.push("~RF1a2b3c.TMP");
            PathBuf::from(name)
        }

        #[test]
        fn an_unsupported_volume_falls_back_and_carries_over_what_it_says_it_does() {
            let scene = Scene::new("fallback");
            assert!(scene.has_guests_entry(&scene.original));
            let outcome = scene.overwrite(&|_, _| Err(os_error(1))).unwrap();

            assert!(outcome.used_fallback);
            assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
            assert_eq!(
                outcome.warnings,
                vec![format!(
                    "{FALLBACK_INTRO} Carried over from the original: creation date, permissions, \
                     download marker, attributes. Ownership and audit settings are never carried over \
                     this way."
                )]
            );
            assert_eq!(created_time(&scene.original), Some(scene.created));
            assert!(
                scene.has_guests_entry(&scene.original),
                "the explicit permission entry must be on the new file"
            );
            assert_ne!(
                platform::read_file_attributes(&scene.original).unwrap() & HIDDEN,
                0
            );
            assert_eq!(
                platform::read_zone_identifier(&scene.original)
                    .unwrap()
                    .as_deref(),
                Some(MARKER)
            );
            assert!(outcome.carried_mark_of_the_web);
            assert_eq!(scene.names(), ["doc.docx"]);
            assert_eq!(scene.journal_entries(), 0);
        }

        #[test]
        fn the_fallback_never_claims_what_it_could_not_capture_or_carry() {
            let scene = Scene::new("fallback-streams");
            fs::write(format!("{}:notes", scene.original.display()), b"extra").unwrap();
            let snapshot = platform::snapshot(&scene.original).unwrap();
            let outcome = commit_in_place_with(
                &|_, _| Err(os_error(50)),
                scene.stage(),
                &scene.original,
                snapshot,
                InPlaceOptions {
                    allow_readonly: true,
                    remove_other_streams: false,
                },
                TargetOsTimestamps::default(),
            )
            .unwrap();
            assert_eq!(outcome.warnings.len(), 1);
            assert!(
                outcome.warnings[0].contains("Not carried over: other named data streams."),
                "{}",
                outcome.warnings[0]
            );
            assert_eq!(outcome.carried_streams, [ZONE_IDENTIFIER_STREAM]);
        }

        #[test]
        fn a_partial_replace_that_renamed_the_original_aside_is_undone() {
            let scene = Scene::new("aside-free");
            let result = scene.overwrite(&|target, _| {
                fs::rename(target, aside_name(target)).unwrap();
                Err(os_error(1177))
            });
            assert_eq!(
                result,
                Err(AppError::SaveFailed(
                    "Windows could not complete the replacement".to_owned()
                ))
            );
            assert_eq!(fs::read(&scene.original).unwrap(), b"ORIGINAL");
            assert_eq!(identity_at(&scene.original), Some(scene.snapshot.identity));
            assert_eq!(
                scene.names(),
                ["doc.docx"],
                "no temp or renamed file is left"
            );
            assert_eq!(scene.journal_entries(), 0);
        }

        #[test]
        fn if_another_program_took_the_name_the_user_is_told_where_the_original_is() {
            let scene = Scene::new("aside-taken");
            let result = scene.overwrite(&|target, _| {
                fs::rename(target, aside_name(target)).unwrap();
                fs::write(target, b"SOMEONE ELSE").unwrap();
                Err(os_error(1177))
            });
            assert_eq!(
                result,
                Err(AppError::OriginalRenamedAside {
                    name: "doc.docx~RF1a2b3c.TMP".to_owned()
                })
            );
            assert_eq!(fs::read(aside_name(&scene.original)).unwrap(), b"ORIGINAL");
            assert_eq!(fs::read(&scene.original).unwrap(), b"SOMEONE ELSE");
            assert_eq!(
                scene.names(),
                ["doc.docx", "doc.docx~RF1a2b3c.TMP"],
                "the cleaned temp is removed because the original still exists"
            );
            assert_eq!(scene.journal_entries(), 0);
        }

        #[test]
        fn an_original_renamed_to_an_unexpected_name_is_still_found_by_identity() {
            let scene = Scene::new("aside-odd");
            let result = scene.overwrite(&|target, _| {
                fs::rename(target, target.with_file_name("something-else.bak")).unwrap();
                Err(os_error(1177))
            });
            assert!(matches!(result, Err(AppError::SaveFailed(_))));
            assert_eq!(fs::read(&scene.original).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["doc.docx"]);
        }

        #[test]
        fn if_the_original_is_gone_the_cleaned_file_takes_its_name() {
            let scene = Scene::new("gone-free");
            let outcome = scene
                .overwrite(&|target, _| {
                    fs::remove_file(target).unwrap();
                    Err(os_error(1176))
                })
                .unwrap();
            assert!(outcome.used_fallback);
            assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
            assert!(outcome.warnings[0].starts_with(RECOVERY_INTRO));
            assert!(outcome.warnings[0].contains("Carried over from the original:"));
            assert!(scene.has_guests_entry(&scene.original));
            assert_eq!(
                platform::read_zone_identifier(&scene.original)
                    .unwrap()
                    .as_deref(),
                Some(MARKER)
            );
            assert_eq!(scene.names(), ["doc.docx"]);
            assert_eq!(scene.journal_entries(), 0);
        }

        #[test]
        fn the_last_copy_of_a_document_is_never_deleted() {
            let scene = Scene::new("gone-taken");
            let result = scene.overwrite(&|target, _| {
                fs::remove_file(target).unwrap();
                fs::write(target, b"SOMEONE ELSE").unwrap();
                Err(os_error(1176))
            });
            let Err(AppError::OutputKeptAside { name }) = result else {
                panic!("expected the cleaned file to be kept, got {result:?}");
            };
            assert_eq!(fs::read(scene.docs().join(&name)).unwrap(), b"CLEANED");
            assert_eq!(fs::read(&scene.original).unwrap(), b"SOMEONE ELSE");
            // The kept file is no longer journalled, so the next start-up sweep leaves it alone.
            assert_eq!(scene.journal_entries(), 0);
            assert_eq!(scene.journal.sweep().deleted, 0);
            assert!(scene.docs().join(&name).exists());
        }

        #[test]
        fn a_partial_failure_code_with_nothing_moved_is_a_plain_failure() {
            let scene = Scene::new("nothing-moved");
            let result = scene.overwrite(&|_, _| Err(os_error(1176)));
            assert!(matches!(result, Err(AppError::SaveFailed(_))));
            assert_eq!(fs::read(&scene.original).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["doc.docx"]);
            assert_eq!(scene.journal_entries(), 0);
        }

        #[test]
        fn a_briefly_busy_temporary_file_is_retried() {
            let scene = Scene::new("retry");
            let calls = Cell::new(0);
            let outcome = scene
                .overwrite(&|target, replacement| {
                    calls.set(calls.get() + 1);
                    if calls.get() < 3 {
                        return Err(os_error(32));
                    }
                    platform::replace_file_w(target, replacement)
                })
                .unwrap();
            assert_eq!(calls.get(), 3);
            assert!(!outcome.used_fallback);
            assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
            assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
        }

        #[test]
        fn a_temporary_file_that_stays_busy_is_reported_as_such() {
            let scene = Scene::new("busy");
            let calls = Cell::new(0);
            let result = scene.overwrite(&|_, _| {
                calls.set(calls.get() + 1);
                Err(os_error(32))
            });
            assert_eq!(result, Err(AppError::StagedFileBusy));
            assert_eq!(calls.get(), BUSY_RETRIES + 1);
            assert_eq!(fs::read(&scene.original).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["doc.docx"]);
        }

        /// Marks the scene's document Read-only. Returns its attributes and the snapshot to save against.
        fn make_read_only(scene: &Scene) -> (u32, Snapshot) {
            let attrs = platform::read_file_attributes(&scene.original).unwrap() | READ_ONLY;
            platform::write_file_attributes(&scene.original, attrs).unwrap();
            (attrs, platform::snapshot(&scene.original).unwrap())
        }

        /// Opens a file for reading the way another program might, with the given sharing.
        fn open_sharing(path: &Path, share: u32) -> fs::File {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(share)
                .open(path)
                .unwrap()
        }

        fn overwrite_against(
            scene: &Scene,
            snapshot: Snapshot,
            replace: ReplaceFn<'_>,
        ) -> Result<ReplaceOutcome, SaveError> {
            commit_in_place_with(
                replace,
                scene.stage(),
                &scene.original,
                snapshot,
                InPlaceOptions {
                    allow_readonly: true,
                    remove_other_streams: false,
                },
                TargetOsTimestamps::default(),
            )
        }

        #[test]
        fn other_failures_leave_a_read_only_original_as_it_was_and_hand_back_its_new_snapshot() {
            let scene = Scene::new("denied");
            let (attrs, snapshot) = make_read_only(&scene);
            let seen_read_only = Cell::new(true);
            let failure = overwrite_against(&scene, snapshot, &|target, _| {
                let now = platform::read_file_attributes(target).unwrap();
                seen_read_only.set(now & READ_ONLY != 0);
                Err(os_error(5))
            })
            .unwrap_err();
            assert_eq!(failure.error, AppError::AccessDenied);
            assert!(
                !seen_read_only.get(),
                "Read-only is cleared for the replacement"
            );
            assert_eq!(
                platform::read_file_attributes(&scene.original).unwrap(),
                attrs,
                "and restored when the replacement fails"
            );
            assert_eq!(fs::read(&scene.original).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["doc.docx"]);

            // Clearing the attribute and putting it back moved the file's change time, so the snapshot
            // from before the attempt no longer matches. The one handed back does, and saving against it
            // goes through.
            let after = failure
                .original_after
                .expect("the attempt touched the original");
            assert_eq!(after, platform::snapshot(&scene.original).unwrap());
            assert_eq!(
                (after.identity, after.size, after.modified),
                (snapshot.identity, snapshot.size, snapshot.modified)
            );
            overwrite_against(&scene, after, &platform::replace_file_w).unwrap();
            assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
            assert_eq!(
                platform::read_file_attributes(&scene.original).unwrap() & READ_ONLY,
                READ_ONLY
            );
        }

        #[test]
        fn a_read_only_original_is_replaced_through_the_fallback() {
            for code in [1, 50] {
                let scene = Scene::new("fallback-readonly");
                let (_, snapshot) = make_read_only(&scene);
                let outcome = overwrite_against(&scene, snapshot, &|_, _| Err(os_error(code)))
                    .unwrap_or_else(|failure| panic!("code {code}: {failure:?}"));
                assert!(outcome.used_fallback);
                assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
                assert_eq!(
                    platform::read_file_attributes(&scene.original).unwrap() & (READ_ONLY | HIDDEN),
                    READ_ONLY | HIDDEN,
                    "the saved file is Read-only and Hidden like the original"
                );
                assert_eq!(outcome.warnings.len(), 1, "{:?}", outcome.warnings);
                assert!(outcome.warnings[0].starts_with(FALLBACK_INTRO));
                assert_eq!(created_time(&scene.original), Some(scene.created));
                assert_eq!(scene.names(), ["doc.docx"]);
                assert_eq!(scene.journal_entries(), 0);
            }
        }

        #[test]
        fn a_fallback_blocked_by_another_program_is_reported_as_in_use_and_can_be_retried() {
            let scene = Scene::new("fallback-open");
            let (attrs, snapshot) = make_read_only(&scene);
            // A viewer that shares everything: `ReplaceFileW` would not mind it, `MoveFileExW` does.
            let reader = open_sharing(&scene.original, SHARE_EVERYTHING);
            let failure =
                overwrite_against(&scene, snapshot, &|_, _| Err(os_error(1))).unwrap_err();
            assert_eq!(failure.error, AppError::FileInUse);
            assert_eq!(
                platform::read_file_attributes(&scene.original).unwrap(),
                attrs,
                "Read-only is put back even though the handle had to be given up"
            );
            assert_eq!(fs::read(&scene.original).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["doc.docx"]);
            assert_eq!(scene.journal_entries(), 0);
            let after = failure
                .original_after
                .expect("the attempt touched the original");
            assert_eq!(after, platform::snapshot(&scene.original).unwrap());

            drop(reader);
            let outcome = overwrite_against(&scene, after, &|_, _| Err(os_error(1))).unwrap();
            assert!(outcome.used_fallback);
            assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
        }

        #[test]
        fn a_document_held_open_is_refused_before_anything_about_it_changes() {
            let scene = Scene::new("held");
            let (attrs, snapshot) = make_read_only(&scene);
            let holder = open_sharing(&scene.original, SHARE_READ | SHARE_WRITE);
            let calls = Cell::new(0);
            let failure = overwrite_against(&scene, snapshot, &|_, _| {
                calls.set(calls.get() + 1);
                Ok(())
            })
            .unwrap_err();
            assert_eq!(failure.error, AppError::FileInUse);
            assert_eq!(
                failure.original_after, None,
                "the recorded snapshot is still good"
            );
            assert_eq!(calls.get(), 0, "the replacement is never attempted");
            assert_eq!(
                platform::snapshot(&scene.original).unwrap(),
                snapshot,
                "not even the change time moved"
            );
            assert_eq!(
                platform::read_file_attributes(&scene.original).unwrap(),
                attrs
            );
            assert_eq!(scene.names(), ["doc.docx"]);
            drop(holder);
        }

        #[test]
        fn another_hard_link_is_never_mistaken_for_the_original_moved_aside() {
            // Windows took the name away and stopped. The old file lives on through its other link, which
            // must keep its own name; the cleaned file takes the freed one.
            let scene = Scene::new("links-gone");
            let alias = scene.docs().join("alias.docx");
            fs::hard_link(&scene.original, &alias).unwrap();
            let snapshot = platform::snapshot(&scene.original).unwrap();
            let outcome = overwrite_against(&scene, snapshot, &|target, _| {
                fs::remove_file(target).unwrap();
                Err(os_error(1176))
            })
            .unwrap();
            assert!(outcome.used_fallback);
            assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
            assert_eq!(fs::read(&alias).unwrap(), b"ORIGINAL");
            assert_eq!(identity_at(&alias), Some(snapshot.identity));
            assert_eq!(scene.names(), ["alias.docx", "doc.docx"]);

            // Moved aside under the name Windows uses: that one is found and put back.
            let scene = Scene::new("links-aside");
            let alias = scene.docs().join("alias.docx");
            fs::hard_link(&scene.original, &alias).unwrap();
            let snapshot = platform::snapshot(&scene.original).unwrap();
            let failure = overwrite_against(&scene, snapshot, &|target, _| {
                fs::rename(target, aside_name(target)).unwrap();
                Err(os_error(1177))
            })
            .unwrap_err();
            assert!(matches!(failure.error, AppError::SaveFailed(_)));
            assert_eq!(identity_at(&scene.original), Some(snapshot.identity));
            assert_eq!(fs::read(&alias).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["alias.docx", "doc.docx"]);
            assert_eq!(
                failure.original_after,
                Some(platform::snapshot(&scene.original).unwrap())
            );
        }

        #[test]
        fn the_fallback_says_when_another_hard_link_loses_its_read_only_mark() {
            let scene = Scene::new("fallback-links");
            let alias = scene.docs().join("alias.docx");
            fs::hard_link(&scene.original, &alias).unwrap();
            let (_, snapshot) = make_read_only(&scene);
            let outcome = overwrite_against(&scene, snapshot, &|_, _| Err(os_error(50))).unwrap();
            assert!(outcome.used_fallback);
            assert!(
                outcome
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("no longer marked Read-only")),
                "{:?}",
                outcome.warnings
            );
            assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
            assert_eq!(
                platform::read_file_attributes(&scene.original).unwrap() & READ_ONLY,
                READ_ONLY
            );
            assert_eq!(fs::read(&alias).unwrap(), b"ORIGINAL");
            assert_eq!(
                platform::read_file_attributes(&alias).unwrap() & READ_ONLY,
                0
            );
        }

        #[test]
        fn without_file_ids_the_original_is_recognised_by_size_and_date() {
            // What a drive that reports no file id gives MetaForge to go on.
            let unknown = |snapshot: Snapshot| Snapshot {
                identity: FileIdentity {
                    volume: 0,
                    file: [0; 16],
                },
                ..snapshot
            };
            let recover = |scene: &Scene| {
                recover_partial_replace(
                    scene.stage(),
                    &scene.original,
                    unknown(scene.snapshot),
                    false,
                )
            };

            // Nothing moved: the original is still under its name and the temporary file is removed.
            let scene = Scene::new("noid-still");
            assert!(matches!(recover(&scene), Err(AppError::SaveFailed(_))));
            assert_eq!(fs::read(&scene.original).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["doc.docx"]);

            // Moved aside under the name Windows uses: put back.
            let scene = Scene::new("noid-aside");
            fs::rename(&scene.original, aside_name(&scene.original)).unwrap();
            assert!(matches!(recover(&scene), Err(AppError::SaveFailed(_))));
            assert_eq!(fs::read(&scene.original).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["doc.docx"]);

            // Moved aside, and another program's file now has the name.
            let scene = Scene::new("noid-taken");
            fs::rename(&scene.original, aside_name(&scene.original)).unwrap();
            fs::write(&scene.original, b"SOMEONE ELSE").unwrap();
            assert_eq!(
                recover(&scene),
                Err(AppError::OriginalRenamedAside {
                    name: "doc.docx~RF1a2b3c.TMP".to_owned()
                })
            );
            assert_eq!(fs::read(aside_name(&scene.original)).unwrap(), b"ORIGINAL");
            assert_eq!(fs::read(&scene.original).unwrap(), b"SOMEONE ELSE");
            assert_eq!(scene.names(), ["doc.docx", "doc.docx~RF1a2b3c.TMP"]);

            // Size and date are too weak to go looking through the rest of the folder with, so a file
            // elsewhere is left alone and the cleaned file takes the free name. Nothing is lost.
            let scene = Scene::new("noid-elsewhere");
            let elsewhere = scene.docs().join("kept.bak");
            fs::rename(&scene.original, &elsewhere).unwrap();
            assert_eq!(recover(&scene), Ok(()));
            assert_eq!(fs::read(&scene.original).unwrap(), b"CLEANED");
            assert_eq!(fs::read(&elsewhere).unwrap(), b"ORIGINAL");
            assert_eq!(scene.names(), ["doc.docx", "kept.bak"]);
            assert_eq!(scene.journal_entries(), 0);
        }

        #[test]
        fn an_original_that_disappeared_is_reported_as_missing() {
            let scene = Scene::new("vanished");
            let result = scene.overwrite(&|target, _| {
                fs::remove_file(target).unwrap();
                Err(os_error(2))
            });
            assert_eq!(result, Err(AppError::FileMissing));
            assert!(scene.names().is_empty(), "{:?}", scene.names());
            assert_eq!(scene.journal_entries(), 0);
        }
    }
}
