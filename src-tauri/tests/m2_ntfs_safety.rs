//! M2 integration tests on a real NTFS volume: in-place replacement (F1), Save-as-Copy and Save As,
//! refusals that must happen before anything changes, the crash journal and its sweep (F2, F4, E5),
//! 100 ns timestamp round trips (N6, N7), reads that leave last-access alone (N5), tunnelling (N8),
//! handle-level registry verification (ADR-009) and the timestamp explanation rules (N1-N4).
//!
//! Windows-only: everything here exercises Windows file-system behaviour. The platform-independent logic
//! (rule engine, time parsing, name handling, recovery decisions) is covered by the library's unit tests.
//!
//! Every test works in its own fresh folder, so NTFS tunnelling never carries a deleted file's creation
//! time from one test into another (N8). The crash journal of each test lives beside that folder, not in it.
#![cfg(windows)]

use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use metaforge_lib::engines::timestamps::precision::TimestampProducer;
use metaforge_lib::engines::timestamps::rules::{
    ArchiveTimestampSummary, CloudEvidence, CloudSyncInfo, FindingSeverity, InternalTimestampEntry,
    OsTimestampReport, TimestampKind, analyze_timestamps,
};
use metaforge_lib::engines::timestamps::typed_time::TypedTime;
use metaforge_lib::engines::timestamps::{
    apply_os_timestamps, build_timestamp_report, read_os_timestamps,
};
use metaforge_lib::error::AppError;
use metaforge_lib::platform::{self, Snapshot, VolumeFs};
use metaforge_lib::registry::{FileCheckStatus, FileId, FileRegistry, Registration};
use metaforge_lib::safety::replace::{
    DEFAULT_COPY_SUFFIX, MarkOfTheWeb, ReplaceOutcome, SaveMode, TargetOsTimestamps,
    commit_staged_file, derive_copy_path, other_streams,
};
use metaforge_lib::safety::staging::{
    StagedFile, StagingJournal, SweepReport, VerifiedStagedFile, sweep_private_dirs,
};

const READ_ONLY: u32 = 0x1; // FILE_ATTRIBUTE_READONLY
const HIDDEN: u32 = 0x2; // FILE_ATTRIBUTE_HIDDEN
const OFFLINE: u32 = 0x1000; // FILE_ATTRIBUTE_OFFLINE
const SHARE_READ_ONLY: u32 = 0x1; // FILE_SHARE_READ: other programs may read, not write, rename or delete
const SHARE_READ_WRITE: u32 = 0x3; // other programs may read and write, not rename or delete
const SHARE_EVERYTHING: u32 = 0x7; // read, write and delete: as generous as a program can be

const MARKER: &str =
    "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.invalid/thesis.docx\r\n";

/// A fresh folder per test, with the test's own crash journal kept beside it.
struct IsolatedDir {
    root: PathBuf,
    files: PathBuf,
    journal: Arc<StagingJournal>,
}

impl IsolatedDir {
    fn new(label: &str) -> Self {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("random test id");
        let mut hex = String::with_capacity(16);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        let root = std::env::temp_dir().join(format!("metaforge-m2-{label}-{hex}"));
        let files = root.join("files");
        fs::create_dir_all(&files).expect("create isolated test folder");
        let journal = Arc::new(StagingJournal::open(root.join("journal")));
        Self {
            root,
            files,
            journal,
        }
    }

    /// The folder that stands in for the user's own folder.
    fn path(&self) -> &Path {
        &self.files
    }

    fn journal(&self) -> &Arc<StagingJournal> {
        &self.journal
    }

    fn write_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.files.join(name);
        fs::write(&path, bytes).expect("write fixture file");
        path
    }

    /// Names of everything in the user's folder, sorted.
    fn names(&self) -> Vec<String> {
        names_in(&self.files)
    }

    /// Journal entries on disk. Zero whenever no save is in progress.
    fn journal_entry_count(&self) -> usize {
        fs::read_dir(self.journal.dir()).map_or(0, |entries| entries.flatten().count())
    }

    /// Stages `data` in the user's folder and passes it through a verifier that accepts it.
    fn stage(&self, hint: &str, data: &[u8]) -> VerifiedStagedFile {
        self.stage_in(&self.files, hint, data)
    }

    fn stage_in(&self, folder: &Path, hint: &str, data: &[u8]) -> VerifiedStagedFile {
        let mut staged = StagedFile::create_in(&self.journal, folder, hint, data.len() as u64)
            .unwrap_or_else(|error| panic!("create staged file: {error:?}"));
        staged
            .writer()
            .expect("staged writer")
            .write_all(data)
            .expect("write staged bytes");
        staged
            .verify_with(|_| Ok::<(), ()>(()))
            .unwrap_or_else(|error| panic!("verify staged file: {error:?}"))
    }
}

impl Drop for IsolatedDir {
    fn drop(&mut self) {
        clear_read_only(&self.root);
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn clear_read_only(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            clear_read_only(&path);
        } else if let Ok(attrs) = platform::read_file_attributes(&path)
            && attrs & READ_ONLY != 0
        {
            let _ = platform::write_file_attributes(&path, attrs & !READ_ONLY);
        }
    }
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("list folder")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn registered(registry: &FileRegistry, path: &Path) -> (FileId, Snapshot) {
    let summary = match registry.register(path).expect("register file") {
        Registration::Added(s) | Registration::AlreadyPresent(s) | Registration::Refreshed(s) => s,
    };
    let id = FileId::parse(&summary.id).expect("valid file id");
    let (_, snapshot) = registry.lookup(id).expect("lookup");
    (id, snapshot)
}

fn in_place(allow_readonly: bool) -> SaveMode {
    SaveMode::OverwriteInPlace {
        confirmed_irreversible: true,
        allow_readonly,
        remove_other_streams: false,
    }
}

fn as_copy() -> SaveMode {
    SaveMode::Copy {
        suffix: DEFAULT_COPY_SUFFIX.to_owned(),
    }
}

fn save(
    staged: VerifiedStagedFile,
    original: &Path,
    snapshot: Snapshot,
    mode: SaveMode,
) -> Result<ReplaceOutcome, AppError> {
    commit_staged_file(
        staged,
        original,
        snapshot,
        mode,
        TargetOsTimestamps::default(),
    )
    .map_err(|failure| failure.error)
}

fn typed(iso: &str) -> TypedTime {
    TypedTime::parse_iso(iso).expect("parse test time")
}

fn utc(iso: &str) -> SystemTime {
    typed(iso).to_system_time().expect("system time")
}

fn created_of(path: &Path) -> Option<TypedTime> {
    read_os_timestamps(path).expect("read times").created
}

fn accessed_of(path: &Path) -> Option<TypedTime> {
    read_os_timestamps(path).expect("read times").accessed
}

fn set_accessed(path: &Path, when: SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .expect("open to set last-access")
        .set_times(FileTimes::new().set_accessed(when))
        .expect("set last-access");
}

fn attributes(path: &Path) -> u32 {
    platform::read_file_attributes(path).expect("read attributes")
}

fn add_attributes(path: &Path, extra: u32) {
    platform::write_file_attributes(path, attributes(path) | extra).expect("set attributes");
}

/// `file.docx:name`, the path of a named data stream of `file`.
fn stream_path(file: &Path, name: &str) -> PathBuf {
    let mut text = file.as_os_str().to_os_string();
    text.push(":");
    text.push(name);
    PathBuf::from(text)
}

/// Writes a journal entry by hand, as a crashed run would have left it: no lock, the staged path inside.
fn leave_journal_entry(journal: &StagingJournal, entry_name: &str, staged_path: &Path) {
    fs::create_dir_all(journal.dir()).expect("create journal folder");
    let mut bytes = b"MFJ1".to_vec();
    bytes.extend_from_slice(&platform::encode_path(staged_path));
    fs::write(journal.dir().join(format!("{entry_name}.entry")), bytes)
        .expect("write journal entry");
}

const GUESTS_SID: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 34, 2, 0, 0]; // S-1-5-32-546 (BUILTIN\Guests)

/// Appends an explicit `BUILTIN\Guests` read entry to a self-relative security descriptor returned by
/// `read_dacl_descriptor` (the same change `scripts/labs/ntfs-lab.ps1` makes, without a shell).
fn append_explicit_guests_ace(base_sd: &[u8]) -> Vec<u8> {
    assert!(base_sd.len() >= 28, "expected self-relative SD with DACL");
    let dacl_off =
        u32::from_le_bytes([base_sd[16], base_sd[17], base_sd[18], base_sd[19]]) as usize;
    assert!(dacl_off >= 20 && base_sd.len() >= dacl_off + 8);
    let old_acl_size = u16::from_le_bytes([base_sd[dacl_off + 2], base_sd[dacl_off + 3]]) as usize;
    let old_ace_count = u16::from_le_bytes([base_sd[dacl_off + 4], base_sd[dacl_off + 5]]);

    // ACCESS_ALLOWED_ACE: type(1) + flags(1) + size(2) + mask(4) + SID(16) = 24 bytes.
    let mut ace = [0u8; 24];
    ace[2..4].copy_from_slice(&24u16.to_le_bytes());
    ace[4..8].copy_from_slice(&0x0012_0089u32.to_le_bytes()); // FILE_GENERIC_READ
    ace[8..24].copy_from_slice(&GUESTS_SID);

    let new_acl_size = (old_acl_size + ace.len()) as u16;
    let new_ace_count = old_ace_count + 1;

    let mut out = base_sd[..dacl_off + old_acl_size].to_vec();
    out[dacl_off + 2..dacl_off + 4].copy_from_slice(&new_acl_size.to_le_bytes());
    out[dacl_off + 4..dacl_off + 6].copy_from_slice(&new_ace_count.to_le_bytes());
    out.extend_from_slice(&ace);
    out
}

fn has_guests_entry(path: &Path) -> bool {
    platform::read_dacl_descriptor(path)
        .expect("read permissions")
        .windows(GUESTS_SID.len())
        .any(|window| window == GUESTS_SID)
}

fn add_guests_entry(path: &Path) {
    let descriptor =
        append_explicit_guests_ace(&platform::read_dacl_descriptor(path).expect("read DACL"));
    platform::write_dacl_descriptor(path, &descriptor).expect("write explicit Guests entry");
    assert!(
        has_guests_entry(path),
        "baseline must carry the explicit Guests entry"
    );
}

// ---------------------------------------------------------------------------------------------------
// In-place overwrite
// ---------------------------------------------------------------------------------------------------

#[test]
fn replace_file_w_preserves_created_dacl_motw_and_hidden_while_movefileex_loses_them() {
    let old_created = utc("2001-01-01T00:00:00Z");
    let old_modified = utc("2002-02-02T00:00:00Z");

    // 1. The real save path: `commit_staged_file` with in-place overwrite.
    let dir = IsolatedDir::new("replace-preserve");
    let target = dir.write_file("thesis.docx", b"ORIGINAL");
    platform::write_zone_identifier(&target, MARKER.as_bytes()).expect("write Zone.Identifier");
    add_guests_entry(&target);
    add_attributes(&target, HIDDEN);
    platform::set_os_timestamps(&target, Some(old_created), Some(old_modified)).expect("set times");

    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &target);
    let outcome = save(
        dir.stage("thesis", b"CLEANED_CONTENT"),
        &target,
        snapshot,
        in_place(false),
    )
    .expect("in-place save");

    assert!(
        !outcome.used_fallback,
        "NTFS must use ReplaceFileW directly"
    );
    assert_eq!(outcome.output_path, target);
    assert_eq!(fs::read(&target).expect("read"), b"CLEANED_CONTENT");
    assert_eq!(
        created_of(&target),
        Some(TypedTime::from_system_time(old_created)),
        "ReplaceFileW must preserve the Created time"
    );
    let marker = MarkOfTheWeb::read(&target)
        .expect("read marker")
        .expect("Zone.Identifier must survive ReplaceFileW");
    assert_eq!(marker.zone_id, Some(3));
    assert_eq!(
        marker.host_url.as_deref(),
        Some("https://example.invalid/thesis.docx")
    );
    assert!(outcome.carried_mark_of_the_web);
    assert_eq!(outcome.carried_streams, ["Zone.Identifier"]);
    assert_ne!(attributes(&target) & HIDDEN, 0, "Hidden must survive");
    assert!(
        has_guests_entry(&target),
        "explicit permissions must survive"
    );
    assert!(
        outcome.warnings.is_empty(),
        "nothing to warn about: {:?}",
        outcome.warnings
    );
    assert!(outcome.placed.is_some(), "the saved file is read back");
    assert_eq!(
        dir.names(),
        ["thesis.docx"],
        "no temporary or backup file may stay behind"
    );
    assert_eq!(dir.journal_entry_count(), 0);

    // 2. Contrast: a plain MoveFileExW loses Created, explicit permissions, the marker and Hidden.
    let contrast = IsolatedDir::new("movefileex-contrast");
    let moved_onto = contrast.write_file("contrast.docx", b"ORIGINAL");
    platform::write_zone_identifier(&moved_onto, MARKER.as_bytes()).expect("write marker");
    add_guests_entry(&moved_onto);
    add_attributes(&moved_onto, HIDDEN);
    platform::set_os_timestamps(&moved_onto, Some(old_created), Some(old_modified)).expect("times");
    let replacement = contrast.write_file("contrast.tmp", b"REPLACEMENT");
    platform::move_file_ex_replace(&replacement, &moved_onto).expect("MoveFileExW");

    assert_ne!(
        created_of(&moved_onto),
        Some(TypedTime::from_system_time(old_created)),
        "MoveFileExW replaces Created with the temporary file's time"
    );
    assert!(!has_guests_entry(&moved_onto), "explicit entries are lost");
    assert!(
        MarkOfTheWeb::read(&moved_onto).expect("marker").is_none(),
        "the marker is lost"
    );
    assert_eq!(attributes(&moved_onto) & HIDDEN, 0, "Hidden is lost");
}

#[test]
fn in_place_overwrite_reports_the_named_streams_it_carries_over() {
    let dir = IsolatedDir::new("carried-streams");
    let target = dir.write_file("report.docx", b"ORIGINAL");
    fs::write(
        stream_path(&target, "author-notes"),
        b"left by another tool",
    )
    .expect("write named stream");
    platform::write_zone_identifier(&target, MARKER.as_bytes()).expect("write marker");

    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &target);
    let outcome = save(
        dir.stage("report", b"CLEANED"),
        &target,
        snapshot,
        in_place(false),
    )
    .expect("in-place save");

    let mut streams = outcome.carried_streams.clone();
    streams.sort();
    assert_eq!(streams, ["Zone.Identifier", "author-notes"]);
    assert!(outcome.carried_mark_of_the_web);
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("author-notes") && w.contains("does not examine")),
        "the stream MetaForge did not clean must be named: {:?}",
        outcome.warnings
    );
    assert_eq!(
        fs::read(stream_path(&target, "author-notes")).expect("read stream"),
        b"left by another tool"
    );
}

/// A named stream is deleted only from the file it was listed on, and only a named stream is.
#[test]
fn deleting_a_named_stream_checks_the_file_it_belongs_to() {
    let dir = IsolatedDir::new("delete-stream");
    let first = dir.write_file("first.pdf", b"FIRST");
    let second = dir.write_file("second.pdf", b"SECOND");
    fs::write(stream_path(&first, "notes"), b"a").expect("write named stream");
    let identity_of = |path: &Path| {
        platform::read_identity(&platform::open_attributes_only(path).expect("open"))
            .expect("identity")
    };
    for name in ["", "notes:$DATA", "a\0b"] {
        assert!(
            platform::delete_alternate_stream(&first, name, identity_of(&first)).is_err(),
            "{name:?}"
        );
    }
    // Listed on another file: nothing is deleted.
    assert!(platform::delete_alternate_stream(&first, "notes", identity_of(&second)).is_err());
    assert_eq!(fs::read(stream_path(&first, "notes")).expect("read"), b"a");
    platform::delete_alternate_stream(&first, "notes", identity_of(&first)).expect("delete");
    assert!(fs::metadata(stream_path(&first, "notes")).is_err());
    assert_eq!(fs::read(&first).expect("read"), b"FIRST");
    assert_eq!(dir.names(), ["first.pdf", "second.pdf"]);
}

/// Decided by the project owner on 2026-12-07 (ADR-021): an overwrite can remove the named streams the
/// original carried, other than the download marker, which stays byte for byte.
#[test]
fn in_place_overwrite_can_remove_the_other_named_streams_and_keeps_the_marker() {
    let dir = IsolatedDir::new("remove-streams");
    let target = dir.write_file("report.docx", b"ORIGINAL");
    for (name, bytes) in [
        ("author-notes", b"left by another tool".as_slice()),
        ("Extra.Data", b"x".as_slice()),
    ] {
        fs::write(stream_path(&target, name), bytes).expect("write named stream");
    }
    platform::write_zone_identifier(&target, MARKER.as_bytes()).expect("write marker");

    let registry = FileRegistry::default();
    let (id, snapshot) = registered(&registry, &target);
    // Listed before the save, without the marker.
    let (path, recorded) = registry.lookup(id).expect("lookup");
    let mut listed: Vec<(String, u64)> = other_streams(&path, recorded)
        .expect("list streams")
        .into_iter()
        .map(|stream| (stream.name, stream.size))
        .collect();
    listed.sort();
    assert_eq!(
        listed,
        [
            ("Extra.Data".to_owned(), 1),
            ("author-notes".to_owned(), 20)
        ]
    );

    let outcome = save(
        dir.stage("report", b"CLEANED"),
        &target,
        snapshot,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
            remove_other_streams: true,
        },
    )
    .expect("in-place save");
    assert_eq!(outcome.carried_streams, ["Zone.Identifier"]);
    assert!(outcome.carried_mark_of_the_web);
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.starts_with("Removed 2 other named data stream(s)")
                && w.contains("author-notes")
                && w.contains("Extra.Data")),
        "{:?}",
        outcome.warnings
    );
    assert!(
        !outcome
            .warnings
            .iter()
            .any(|w| w.contains("does not examine")),
        "{:?}",
        outcome.warnings
    );
    assert_eq!(fs::read(&target).expect("read"), b"CLEANED");
    assert_eq!(
        platform::read_zone_identifier(&target).expect("read marker"),
        Some(MARKER.as_bytes().to_vec())
    );
    assert!(fs::metadata(stream_path(&target, "author-notes")).is_err());
    assert_eq!(dir.names(), ["report.docx"]);
    assert_eq!(dir.journal_entry_count(), 0);

    // The saved file, as the registry holds it after the save, carries no other stream; after an outside
    // edit nothing is listed, as it is no longer the file the registry holds.
    registry
        .refresh_after_save(id, outcome.placed.expect("read back"))
        .expect("refresh");
    let (path, recorded) = registry.lookup(id).expect("lookup");
    assert_eq!(other_streams(&path, recorded).expect("list"), []);
    fs::write(&target, b"EDITED ELSEWHERE").expect("edit");
    assert!(matches!(
        other_streams(&path, recorded),
        Err(AppError::FileChanged | AppError::FileReplaced)
    ));
}

#[test]
fn overwrite_requires_confirmation_and_an_abandoned_save_leaves_nothing_behind() {
    let dir = IsolatedDir::new("confirm-guard");
    let target = dir.write_file("doc.docx", b"ORIGINAL");
    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &target);

    let staged = dir.stage("doc", b"MODIFIED");
    let staged_path = staged.path().to_path_buf();
    assert!(staged_path.exists());
    assert_eq!(dir.journal_entry_count(), 1, "a live save is journalled");

    let result = save(
        staged,
        &target,
        snapshot,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: false,
            allow_readonly: false,
            remove_other_streams: false,
        },
    );
    assert_eq!(result, Err(AppError::OverwriteNotConfirmed));
    assert_eq!(fs::read(&target).expect("read"), b"ORIGINAL");
    assert_eq!(platform::snapshot(&target).expect("snapshot"), snapshot);
    assert_eq!(dir.names(), ["doc.docx"], "the temporary file is deleted");
    assert_eq!(dir.journal_entry_count(), 0);
}

#[test]
fn read_only_original_is_refused_first_then_replaced_keeps_the_attribute_and_gets_its_dates() {
    let dir = IsolatedDir::new("readonly-replace");
    let target = dir.write_file("locked.docx", b"ORIGINAL");
    add_attributes(&target, READ_ONLY);
    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &target);

    // Without consent: refused, and the file is exactly as it was, Read-only included.
    let refused = save(
        dir.stage("locked", b"UPDATED"),
        &target,
        snapshot,
        in_place(false),
    );
    assert_eq!(refused, Err(AppError::ReadOnlyFile));
    assert_eq!(fs::read(&target).expect("read"), b"ORIGINAL");
    assert_eq!(platform::snapshot(&target).expect("snapshot"), snapshot);
    assert_eq!(dir.names(), ["locked.docx"]);

    // With consent: replaced, Read-only is back on, and the requested Modified time is stored exactly.
    let wanted_modified = utc("2020-04-05T06:07:08.5000000Z");
    let outcome = commit_staged_file(
        dir.stage("locked", b"UPDATED"),
        &target,
        snapshot,
        in_place(true),
        TargetOsTimestamps {
            created: None,
            modified: Some(wanted_modified),
        },
    )
    .expect("read-only overwrite with consent");

    assert!(!outcome.used_fallback);
    assert_eq!(fs::read(&target).expect("read"), b"UPDATED");
    assert_ne!(
        attributes(&target) & READ_ONLY,
        0,
        "Read-only must be on again after the save"
    );
    assert_eq!(
        read_os_timestamps(&target).expect("times").modified,
        Some(TypedTime::from_system_time(wanted_modified))
    );
    assert!(
        outcome.warnings.is_empty(),
        "unexpected warnings: {:?}",
        outcome.warnings
    );
    assert_eq!(dir.names(), ["locked.docx"]);
    assert_eq!(dir.journal_entry_count(), 0);
}

#[test]
fn hard_link_overwrite_warns_and_the_other_link_keeps_the_old_content() {
    let dir = IsolatedDir::new("hardlink");
    let target = dir.write_file("primary.docx", b"OLD_SECRET");
    let alias = dir.path().join("alias.docx");
    fs::hard_link(&target, &alias).expect("create hard link");

    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &target);
    let outcome = save(
        dir.stage("primary", b"SCRUBBED"),
        &target,
        snapshot,
        in_place(false),
    )
    .expect("replace hard-linked file");

    assert_eq!(outcome.hard_link_count, 2);
    assert!(
        outcome.warnings.iter().any(|w| w.contains("hard links")),
        "expected a hard-link warning, got {:?}",
        outcome.warnings
    );
    assert_eq!(fs::read(&target).expect("read target"), b"SCRUBBED");
    assert_eq!(
        fs::read(&alias).expect("read alias"),
        b"OLD_SECRET",
        "the other hard link still holds the old content (ntfs-lab.ps1 #11)"
    );
}

#[test]
fn read_only_original_with_a_second_hard_link_leaves_both_files_read_only() {
    let dir = IsolatedDir::new("readonly-hardlink");
    let target = dir.write_file("primary.docx", b"OLD");
    let alias = dir.path().join("alias.docx");
    fs::hard_link(&target, &alias).expect("create hard link");
    add_attributes(&target, READ_ONLY); // one file, two names: both names show Read-only

    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &target);
    let outcome = save(
        dir.stage("primary", b"NEW"),
        &target,
        snapshot,
        in_place(true),
    )
    .expect("overwrite a read-only, hard-linked file");

    assert_eq!(outcome.hard_link_count, 2);
    assert_eq!(fs::read(&target).expect("read target"), b"NEW");
    assert_eq!(fs::read(&alias).expect("read alias"), b"OLD");
    assert_ne!(
        attributes(&target) & READ_ONLY,
        0,
        "the saved file is Read-only like the original was"
    );
    assert_ne!(
        attributes(&alias) & READ_ONLY,
        0,
        "the old file, still reachable through its other name, gets Read-only back"
    );
}

#[test]
fn a_document_open_in_another_program_is_reported_as_in_use_and_left_alone() {
    let dir = IsolatedDir::new("in-use");
    let target = dir.write_file("open-in-editor.docx", b"ORIGINAL");
    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &target);

    // An editor that lets others read the file, but not rename, replace or delete it.
    let held = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_ONLY)
        .open(&target)
        .expect("hold the document open");

    let result = save(
        dir.stage("open-in-editor", b"CLEANED"),
        &target,
        snapshot,
        in_place(false),
    );
    assert_eq!(result, Err(AppError::FileInUse));
    assert_eq!(fs::read(&target).expect("read"), b"ORIGINAL");
    assert_eq!(
        platform::snapshot(&target).expect("snapshot"),
        snapshot,
        "found out before anything about the document was touched"
    );
    assert_eq!(dir.names(), ["open-in-editor.docx"]);
    assert_eq!(dir.journal_entry_count(), 0);

    // A copy does not need the original to be free.
    let copy = save(
        dir.stage("open-in-editor", b"CLEANED"),
        &target,
        snapshot,
        as_copy(),
    )
    .expect("save a copy while the original is open elsewhere");
    assert_eq!(fs::read(&copy.output_path).expect("read copy"), b"CLEANED");
    drop(held);
}

#[test]
fn a_document_edited_after_it_was_added_is_not_overwritten() {
    let dir = IsolatedDir::new("stale-snapshot");
    let target = dir.write_file("draft.docx", b"ORIGINAL");
    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &target);

    fs::write(&target, b"EDITED IN ANOTHER PROGRAM").expect("outside edit");
    for mode in [in_place(true), as_copy()] {
        let result = save(
            dir.stage("draft", b"CLEANED"),
            &target,
            snapshot,
            mode.clone(),
        );
        assert_eq!(result, Err(AppError::FileChanged), "{mode:?}");
        assert_eq!(
            fs::read(&target).expect("read"),
            b"EDITED IN ANOTHER PROGRAM"
        );
        assert_eq!(dir.names(), ["draft.docx"], "{mode:?}");
    }
}

// ---------------------------------------------------------------------------------------------------
// Refusals that must come before any change
// ---------------------------------------------------------------------------------------------------

#[test]
fn an_unstorable_date_or_a_bad_suffix_is_refused_before_anything_changes() {
    let dir = IsolatedDir::new("refused-up-front");
    let original = dir.write_file("doc.docx", b"ORIGINAL");
    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &original);
    let unchanged = |what: &str| {
        assert_eq!(dir.names(), ["doc.docx"], "{what}");
        assert_eq!(fs::read(&original).expect("read"), b"ORIGINAL", "{what}");
        assert_eq!(
            platform::snapshot(&original).expect("snapshot"),
            snapshot,
            "{what}"
        );
        assert_eq!(dir.journal_entry_count(), 0, "{what}");
    };

    // 1601-01-01T00:00:00Z is FILETIME zero, which Windows reads as "leave this time alone".
    let unstorable = TargetOsTimestamps {
        created: None,
        modified: Some(utc("1601-01-01T00:00:00Z")),
    };
    for mode in [
        in_place(true),
        as_copy(),
        SaveMode::CopyToPath(dir.path().join("elsewhere.docx")),
    ] {
        let result = commit_staged_file(
            dir.stage("doc", b"CLEANED"),
            &original,
            snapshot,
            mode.clone(),
            unstorable,
        )
        .map_err(|failure| failure.error);
        assert_eq!(result, Err(AppError::InvalidTimestamp), "{mode:?}");
        unchanged(&format!("{mode:?}"));
    }

    for suffix in ["", "_bad:name", "_bad\\name", "_trailing."] {
        let result = save(
            dir.stage("doc", b"CLEANED"),
            &original,
            snapshot,
            SaveMode::Copy {
                suffix: suffix.to_owned(),
            },
        );
        assert_eq!(result, Err(AppError::InvalidSuffix), "{suffix:?}");
        unchanged(suffix);
    }
}

#[test]
fn staging_refuses_when_the_drive_is_too_full_or_the_crash_record_cannot_be_written() {
    let dir = IsolatedDir::new("staging-refusals");

    let too_big = StagedFile::create_in(dir.journal(), dir.path(), "doc", u64::MAX / 2);
    assert_eq!(too_big.err(), Some(AppError::InsufficientDiskSpace));
    assert!(dir.names().is_empty(), "nothing is created");
    assert_eq!(dir.journal_entry_count(), 0);

    // A journal location that cannot be a folder: saving stops rather than write an untracked temp file.
    let blocker = dir.root.join("not-a-folder");
    fs::write(&blocker, b"x").expect("write blocker");
    let broken_journal = Arc::new(StagingJournal::open(blocker));
    let untracked = StagedFile::create_in(&broken_journal, dir.path(), "doc", 16);
    assert!(
        matches!(untracked.err(), Some(AppError::SaveFailed(_))),
        "a save without a crash record must be refused"
    );
    assert!(dir.names().is_empty(), "no untracked temporary file");
}

#[test]
fn verification_failure_deletes_the_staged_file_and_never_touches_the_original() {
    let dir = IsolatedDir::new("verify-fail");
    let original = dir.write_file("doc.docx", b"ORIGINAL");
    let before = platform::snapshot(&original).expect("snapshot");

    let mut staged =
        StagedFile::create_in(dir.journal(), dir.path(), "doc", 7).expect("create staged file");
    staged
        .writer()
        .expect("writer")
        .write_all(b"CORRUPT")
        .expect("write");
    let result = staged.verify_with(|_| Err::<(), &str>("bad header"));

    assert_eq!(result.err(), Some(AppError::VerificationFailed));
    assert_eq!(dir.names(), ["doc.docx"]);
    assert_eq!(fs::read(&original).expect("read"), b"ORIGINAL");
    assert_eq!(platform::snapshot(&original).expect("snapshot"), before);
    assert_eq!(dir.journal_entry_count(), 0);
}

// ---------------------------------------------------------------------------------------------------
// Save-as-Copy and Save As
// ---------------------------------------------------------------------------------------------------

#[test]
fn save_as_copy_auto_increments_carries_the_marker_and_never_touches_the_original() {
    let dir = IsolatedDir::new("save-copy");
    let original = dir.write_file("essay.docx", b"ORIGINAL_BYTES");
    platform::write_zone_identifier(&original, MARKER.as_bytes()).expect("write marker");
    fs::write(stream_path(&original, "author-notes"), b"not for the copy")
        .expect("write named stream");

    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &original);
    assert_eq!(
        derive_copy_path(&original, DEFAULT_COPY_SUFFIX).expect("preview"),
        dir.path().join("essay_clean.docx")
    );

    let first = save(
        dir.stage("essay", b"CLEAN_1"),
        &original,
        snapshot,
        as_copy(),
    )
    .expect("first copy");
    assert_eq!(first.output_path, dir.path().join("essay_clean.docx"));
    assert!(first.carried_mark_of_the_web);
    assert_eq!(
        first.carried_streams,
        ["Zone.Identifier"],
        "a copy is a new file: only the download marker is put on it"
    );
    let carried = MarkOfTheWeb::read(&first.output_path)
        .expect("read marker")
        .expect("the copy must carry the download marker");
    assert_eq!(
        carried.host_url.as_deref(),
        Some("https://example.invalid/thesis.docx")
    );
    assert_eq!(
        platform::read_zone_identifier(&first.output_path).expect("raw marker"),
        Some(MARKER.as_bytes().to_vec()),
        "the marker is carried byte for byte"
    );
    assert!(first.warnings.is_empty(), "{:?}", first.warnings);

    // The second copy takes the next name instead of overwriting the first.
    let second = save(
        dir.stage("essay", b"CLEAN_2"),
        &original,
        snapshot,
        as_copy(),
    )
    .expect("second copy");
    assert_eq!(second.output_path, dir.path().join("essay_clean_2.docx"));

    assert_eq!(fs::read(&original).expect("original"), b"ORIGINAL_BYTES");
    assert_eq!(
        platform::snapshot(&original).expect("snapshot"),
        snapshot,
        "saving copies must not change the original in any way"
    );
    assert_eq!(fs::read(&first.output_path).expect("copy 1"), b"CLEAN_1");
    assert_eq!(fs::read(&second.output_path).expect("copy 2"), b"CLEAN_2");
    assert_eq!(
        dir.names(),
        ["essay.docx", "essay_clean.docx", "essay_clean_2.docx"]
    );
    assert_eq!(dir.journal_entry_count(), 0);
}

#[test]
fn save_as_writes_a_new_file_replaces_the_chosen_file_and_refuses_the_original() {
    let dir = IsolatedDir::new("save-as");
    let original = dir.write_file("essay.docx", b"ORIGINAL");
    platform::write_zone_identifier(&original, MARKER.as_bytes()).expect("write marker");
    let other_name = dir.path().join("same-file-other-name.docx");
    fs::hard_link(&original, &other_name).expect("create hard link");
    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &original);

    // A name that does not exist yet.
    let fresh = dir.path().join("submitted.docx");
    let outcome = save(
        dir.stage("submitted", b"CLEAN_1"),
        &original,
        snapshot,
        SaveMode::CopyToPath(fresh.clone()),
    )
    .expect("save as a new file");
    assert_eq!(outcome.output_path, fresh);
    assert_eq!(fs::read(&fresh).expect("read"), b"CLEAN_1");
    assert!(outcome.carried_mark_of_the_web);

    // A file the user picked in the Save As dialog (which asked about replacing it).
    let existing = dir.write_file("older-draft.docx", b"OLDER DRAFT");
    let outcome = save(
        dir.stage("older-draft", b"CLEAN_2"),
        &original,
        snapshot,
        SaveMode::CopyToPath(existing.clone()),
    )
    .expect("save over the chosen file");
    assert_eq!(fs::read(&existing).expect("read"), b"CLEAN_2");
    assert!(outcome.carried_mark_of_the_web);

    // The original itself, however it is named: replacing it takes the in-place mode and its confirmation.
    let shouted = dir.path().join("ESSAY.DOCX");
    let roundabout = dir.path().join(".").join("essay.docx");
    for destination in [original.clone(), shouted, roundabout, other_name.clone()] {
        let result = save(
            dir.stage("essay", b"CLEAN_3"),
            &original,
            snapshot,
            SaveMode::CopyToPath(destination.clone()),
        );
        assert_eq!(result, Err(AppError::SaveAsOriginal), "{destination:?}");
    }
    assert_eq!(fs::read(&original).expect("read"), b"ORIGINAL");
    assert_eq!(fs::read(&other_name).expect("read"), b"ORIGINAL");
    assert_eq!(platform::snapshot(&original).expect("snapshot"), snapshot);
    assert_eq!(
        dir.names(),
        [
            "essay.docx",
            "older-draft.docx",
            "same-file-other-name.docx",
            "submitted.docx"
        ]
    );
    assert_eq!(dir.journal_entry_count(), 0);
}

#[test]
fn save_as_onto_a_file_open_in_another_program_is_reported_as_in_use() {
    let dir = IsolatedDir::new("save-as-open");
    let original = dir.write_file("essay.docx", b"ORIGINAL");
    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &original);
    let chosen = dir.write_file("older-draft.docx", b"OLDER DRAFT");

    // A viewer that shares everything. Windows still does not replace a file that is open, and calls
    // that "access denied"; the user must not be sent looking for a permission or security setting.
    let viewer = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_EVERYTHING)
        .open(&chosen)
        .expect("open the chosen file in a viewer");
    let result = save(
        dir.stage("older-draft", b"CLEANED"),
        &original,
        snapshot,
        SaveMode::CopyToPath(chosen.clone()),
    );
    assert_eq!(result, Err(AppError::FileInUse));
    assert_eq!(fs::read(&chosen).expect("read"), b"OLDER DRAFT");
    assert_eq!(fs::read(&original).expect("read"), b"ORIGINAL");
    assert_eq!(dir.names(), ["essay.docx", "older-draft.docx"]);
    assert_eq!(dir.journal_entry_count(), 0);

    drop(viewer);
    save(
        dir.stage("older-draft", b"CLEANED"),
        &original,
        snapshot,
        SaveMode::CopyToPath(chosen.clone()),
    )
    .expect("save once the viewer is closed");
    assert_eq!(fs::read(&chosen).expect("read"), b"CLEANED");
}

#[test]
fn a_failed_overwrite_of_a_read_only_file_can_be_retried_without_adding_the_file_again() {
    let dir = IsolatedDir::new("readonly-retry");
    let target = dir.write_file("locked.docx", b"ORIGINAL");
    add_attributes(&target, READ_ONLY);
    let registry = FileRegistry::default();
    let (id, snapshot) = registered(&registry, &target);

    // A scanner pins MetaForge's temporary file: others may read and write it, not rename or delete it.
    let staged = dir.stage("locked", b"UPDATED");
    let pinned = staged.path().to_path_buf();
    let scanner = OpenOptions::new()
        .read(true)
        .share_mode(SHARE_READ_WRITE)
        .open(&pinned)
        .expect("pin the temporary file");

    let failure = commit_staged_file(
        staged,
        &target,
        snapshot,
        in_place(true),
        TargetOsTimestamps::default(),
    )
    .expect_err("the temporary file cannot be moved while it is pinned");
    assert_eq!(failure.error, AppError::StagedFileBusy);
    assert_eq!(fs::read(&target).expect("read"), b"ORIGINAL");
    assert_ne!(attributes(&target) & READ_ONLY, 0, "Read-only is back on");

    // Read-only had to be cleared for the attempt and was put back. Content, size and Modified time are
    // as they were, but the file system's change time moved, so the entry made when the file was added
    // no longer matches it.
    assert_eq!(registry.check(id), Ok(FileCheckStatus::Changed));
    // The failure carries the file as the attempt left it, and the registry accepts exactly that.
    let after = failure
        .original_after
        .expect("the attempt touched the original");
    registry
        .refresh_after_save(id, after)
        .expect("the registry accepts the file as the failed attempt left it");
    assert_eq!(registry.check(id), Ok(FileCheckStatus::Unchanged));

    drop(scanner);
    let (_, current) = registry.lookup(id).expect("lookup");
    save(
        dir.stage("locked", b"UPDATED"),
        &target,
        current,
        in_place(true),
    )
    .expect("the retry goes through");
    assert_eq!(fs::read(&target).expect("read"), b"UPDATED");
    assert_ne!(attributes(&target) & READ_ONLY, 0);

    // The pinned temporary file could not be deleted at the time. It stayed in the crash journal, so
    // the next start-up sweep removes it.
    assert!(pinned.exists());
    assert_eq!(dir.journal().sweep().deleted, 1);
    assert_eq!(dir.names(), ["locked.docx"]);
    assert_eq!(dir.journal_entry_count(), 0);
}

#[test]
fn saving_works_in_a_folder_whose_path_is_longer_than_260_characters() {
    let dir = IsolatedDir::new("long-path");
    let mut deep = dir.path().to_path_buf();
    for letter in ["a", "b", "c"] {
        deep.push(letter.repeat(100));
    }
    fs::create_dir_all(&deep).expect("create deep folder");
    assert!(deep.as_os_str().len() > 300, "the folder path must be long");

    let original = deep.join("dissertation-final.docx");
    fs::write(&original, b"ORIGINAL").expect("write original");
    platform::write_zone_identifier(&original, MARKER.as_bytes()).expect("write marker");
    add_guests_entry(&original);
    add_attributes(&original, READ_ONLY);
    let old_created = created_of(&original);
    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &original);

    // Save-as-Copy.
    let copy = save(
        dir.stage_in(&deep, "dissertation-final", b"COPY"),
        &original,
        snapshot,
        as_copy(),
    )
    .expect("save a copy in a long path");
    assert_eq!(copy.output_path, deep.join("dissertation-final_clean.docx"));
    assert_eq!(fs::read(&copy.output_path).expect("read copy"), b"COPY");
    assert!(copy.carried_mark_of_the_web);
    assert!(copy.warnings.is_empty(), "{:?}", copy.warnings);

    // In place: Read-only is refused first, then handled.
    let refused = save(
        dir.stage_in(&deep, "dissertation-final", b"CLEANED"),
        &original,
        snapshot,
        in_place(false),
    );
    assert_eq!(refused, Err(AppError::ReadOnlyFile));

    let outcome = save(
        dir.stage_in(&deep, "dissertation-final", b"CLEANED"),
        &original,
        snapshot,
        in_place(true),
    )
    .expect("in-place save in a long path");
    assert!(
        !outcome.used_fallback,
        "ReplaceFileW must work beyond 260 characters"
    );
    assert_eq!(fs::read(&original).expect("read"), b"CLEANED");
    assert_eq!(created_of(&original), old_created);
    assert!(outcome.carried_mark_of_the_web);
    assert!(has_guests_entry(&original));
    assert_ne!(attributes(&original) & READ_ONLY, 0);
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
    assert_eq!(
        names_in(&deep),
        ["dissertation-final.docx", "dissertation-final_clean.docx"]
    );
    assert_eq!(dir.journal_entry_count(), 0);
}

#[test]
fn a_saved_copy_keeps_its_own_creation_date_when_windows_would_hand_it_an_older_one() {
    let dir = IsolatedDir::new("tunnelling");
    let old = utc("2001-01-01T00:00:00Z");
    let old_typed = Some(TypedTime::from_system_time(old));

    // Control: does this volume hand a re-used name the creation date of the file that had it before?
    let control = dir.write_file("control.docx", b"A");
    platform::set_os_timestamps(&control, Some(old), None).expect("backdate control");
    fs::remove_file(&control).expect("delete control");
    let newcomer = dir.write_file("control-new.tmp", b"B");
    fs::rename(&newcomer, &control).expect("rename onto the freed name");
    if created_of(&control) != old_typed {
        eprintln!(
            "note: this volume does not tunnel creation dates, so the check below cannot fail here"
        );
    }

    // The real case: a copy name that was used and deleted a moment ago.
    let original = dir.write_file("essay.docx", b"ORIGINAL");
    let earlier_copy = dir.write_file("essay_clean.docx", b"EARLIER COPY");
    platform::set_os_timestamps(&earlier_copy, Some(old), None).expect("backdate earlier copy");
    fs::remove_file(&earlier_copy).expect("delete earlier copy");

    let registry = FileRegistry::default();
    let (_, snapshot) = registered(&registry, &original);
    let staged = dir.stage("essay", b"CLEAN");
    let own_created = created_of(staged.path());
    let outcome = save(staged, &original, snapshot, as_copy()).expect("save a copy");

    assert_eq!(outcome.output_path, earlier_copy);
    assert_ne!(created_of(&outcome.output_path), old_typed);
    assert_eq!(
        created_of(&outcome.output_path),
        own_created,
        "the copy keeps the creation date it was written with"
    );
    assert!(outcome.warnings.is_empty(), "{:?}", outcome.warnings);
}

// ---------------------------------------------------------------------------------------------------
// Races with other programs
// ---------------------------------------------------------------------------------------------------

#[test]
fn save_as_copy_never_overwrites_a_file_another_program_creates_at_the_same_moment() {
    let dir = IsolatedDir::new("copy-race");
    let registry = FileRegistry::default();
    const ROUNDS: u32 = 40;

    // How long an undisturbed save takes here, so the other program's arrival can be spread across it.
    let typical = {
        let folder = dir.path().join("warm-up");
        fs::create_dir(&folder).expect("create warm-up folder");
        let original = folder.join("doc.docx");
        fs::write(&original, b"ORIGINAL").expect("write original");
        let (_, snapshot) = registered(&registry, &original);
        let staged = dir.stage_in(&folder, "doc", b"CLEAN");
        let started = Instant::now();
        save(staged, &original, snapshot, as_copy()).expect("undisturbed save");
        started.elapsed()
    };

    let mut collisions = 0;
    for round in 0..ROUNDS {
        let folder = dir.path().join(format!("round-{round}"));
        fs::create_dir(&folder).expect("create round folder");
        let original = folder.join("doc.docx");
        fs::write(&original, b"ORIGINAL").expect("write original");
        let (_, snapshot) = registered(&registry, &original);
        let staged = dir.stage_in(&folder, "doc", b"CLEAN");
        let contested = folder.join("doc_clean.docx");
        let arrive_after = typical.mul_f64(1.5 * f64::from(round) / f64::from(ROUNDS));
        let start = Barrier::new(2);

        let (intruder_created, result) = thread::scope(|scope| {
            let intruder = scope.spawn(|| {
                start.wait();
                let arrive = Instant::now() + arrive_after;
                while Instant::now() < arrive {
                    std::hint::spin_loop();
                }
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&contested)
                {
                    Ok(mut file) => {
                        file.write_all(b"INTRUDER").expect("intruder write");
                        true
                    }
                    Err(_) => false,
                }
            });
            start.wait();
            let result = save(staged, &original, snapshot, as_copy());
            (intruder.join().expect("intruder thread"), result)
        });

        let outcome = result.unwrap_or_else(|error| panic!("round {round}: {error:?}"));
        assert_eq!(
            fs::read(&outcome.output_path).expect("read output"),
            b"CLEAN",
            "round {round}: the saved copy holds what was saved"
        );
        if intruder_created {
            collisions += 1;
            assert_eq!(
                fs::read(&contested).expect("read contested"),
                b"INTRUDER",
                "round {round}: the other program's file must not be overwritten"
            );
            assert_eq!(outcome.output_path, folder.join("doc_clean_2.docx"));
        } else {
            assert_eq!(outcome.output_path, contested);
        }
        assert_eq!(fs::read(&original).expect("read original"), b"ORIGINAL");
    }
    eprintln!("note: the other program got the name first in {collisions} of {ROUNDS} rounds");
}

/// What the other program does once it has created its own file under the document's name.
#[derive(Clone, Copy, Debug)]
enum Intruder {
    /// Writes and closes at once.
    Quick,
    /// Keeps its new file open for a while, as an editor or a sync program would.
    Holding,
}

#[test]
fn an_in_place_save_racing_another_program_for_the_name_never_loses_the_document() {
    let dir = IsolatedDir::new("in-place-race");
    let registry = FileRegistry::default();

    for (style, rounds) in [(Intruder::Quick, 25), (Intruder::Holding, 15)] {
        let (mut saved, mut rolled_back, mut aside) = (0, 0, 0);
        for round in 0..rounds {
            let folder = dir.path().join(format!("{style:?}-{round}"));
            fs::create_dir(&folder).expect("create round folder");
            let original = folder.join("doc.docx");
            fs::write(&original, b"ORIGINAL").expect("write original");
            let (_, snapshot) = registered(&registry, &original);
            let staged = dir.stage_in(&folder, "doc", b"CLEAN");
            let stop = AtomicBool::new(false);
            let attempts = AtomicU64::new(0);

            // The other program keeps trying to create a file under the document's name. It can only
            // succeed in the instant in which Windows has moved the original aside and not yet moved the
            // new file in.
            let (result, intruder_created) = thread::scope(|scope| {
                let intruder = scope.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        attempts.fetch_add(1, Ordering::Relaxed);
                        let mut options = OpenOptions::new();
                        options.write(true).create_new(true);
                        if matches!(style, Intruder::Holding) {
                            options.share_mode(SHARE_READ_ONLY);
                        }
                        if let Ok(mut file) = options.open(&original) {
                            file.write_all(b"INTRUDER").expect("intruder write");
                            if matches!(style, Intruder::Holding) {
                                thread::sleep(Duration::from_millis(30));
                            }
                            return true;
                        }
                    }
                    false
                });
                // Start saving only once the other program is busy trying.
                while attempts.load(Ordering::Relaxed) < 50 {
                    std::hint::spin_loop();
                }
                let result = save(staged, &original, snapshot, in_place(false));
                stop.store(true, Ordering::Relaxed);
                (result, intruder.join().expect("intruder thread"))
            });

            let at_name = fs::read(&original).expect("something must have the document's name");
            match result {
                Ok(_) => {
                    saved += 1;
                    assert_eq!(at_name, b"CLEAN", "{style:?} {round}");
                    assert_eq!(names_in(&folder), ["doc.docx"], "{style:?} {round}");
                }
                // The other program holds the name, so Windows could not put the original back: it is
                // kept, complete, under the name the message gives.
                Err(AppError::OriginalRenamedAside { name }) => {
                    aside += 1;
                    assert!(intruder_created, "{style:?} {round}");
                    assert_eq!(at_name, b"INTRUDER", "{style:?} {round}");
                    assert_eq!(
                        fs::read(folder.join(&name)).expect("read the original kept aside"),
                        b"ORIGINAL",
                        "{style:?} {round}"
                    );
                    let mut expected = vec!["doc.docx".to_owned(), name];
                    expected.sort();
                    assert_eq!(
                        names_in(&folder),
                        expected,
                        "{style:?} {round}: the temporary file is removed"
                    );
                }
                // The original is gone and the name is taken: the cleaned file is all there is.
                Err(AppError::OutputKeptAside { name }) => {
                    aside += 1;
                    assert_eq!(
                        fs::read(folder.join(&name)).expect("read the output kept aside"),
                        b"CLEAN",
                        "{style:?} {round}"
                    );
                }
                // Windows rolled the replacement back by itself (error 1176). Every other error
                // promises that the original was not modified, and it is back under its name.
                Err(other) => {
                    rolled_back += 1;
                    assert_eq!(at_name, b"ORIGINAL", "{style:?} {round}: {other:?}");
                    assert_eq!(
                        names_in(&folder),
                        ["doc.docx"],
                        "{style:?} {round}: {other:?}"
                    );
                }
            }
        }
        eprintln!(
            "note: in-place race, other program {style:?}: {saved} saved, {rolled_back} rolled back, \
             {aside} kept aside"
        );
    }
}

// ---------------------------------------------------------------------------------------------------
// Crash journal and clean-up
// ---------------------------------------------------------------------------------------------------

#[test]
fn a_save_in_progress_is_never_swept() {
    let dir = IsolatedDir::new("journal-live");
    let mut staged =
        StagedFile::create_in(dir.journal(), dir.path(), "doc", 4).expect("create staged file");
    staged
        .writer()
        .expect("writer")
        .write_all(b"DATA")
        .expect("write");
    let staged_path = staged.path().to_path_buf();
    assert_eq!(dir.journal_entry_count(), 1);

    assert_eq!(dir.journal().sweep(), SweepReport::default());
    assert!(
        staged_path.exists(),
        "a live temporary file must survive a sweep"
    );
    assert_eq!(dir.journal_entry_count(), 1);

    drop(staged);
    assert!(!staged_path.exists());
    assert_eq!(dir.journal_entry_count(), 0);
}

#[test]
fn the_start_up_sweep_deletes_only_what_a_crashed_run_journalled() {
    let dir = IsolatedDir::new("journal-sweep");
    let document = dir.write_file("thesis.docx", b"KEEP");
    // Same shape of name, but MetaForge never journalled it: it is the user's file.
    dir.write_file("thesis.metaforge.tmp.0123456789abcdef", b"NOT OURS");
    let orphan = dir.write_file("thesis.metaforge.tmp.00112233aabbccdd", b"ORPHAN");
    dir.write_file(
        "thesis.metaforge.tmp.00112233aabbccdd_exiftool_tmp",
        b"ORPHAN",
    );
    leave_journal_entry(dir.journal(), "0000000000000001", &orphan);
    // A damaged or forged entry that names a real document deletes nothing.
    leave_journal_entry(dir.journal(), "0000000000000002", &document);

    assert_eq!(
        dir.journal().sweep(),
        SweepReport {
            deleted: 2,
            failed: 0
        }
    );
    assert_eq!(
        dir.names(),
        ["thesis.docx", "thesis.metaforge.tmp.0123456789abcdef"]
    );
    assert_eq!(fs::read(&document).expect("read"), b"KEEP");
    assert_eq!(dir.journal_entry_count(), 0, "handled entries are removed");
}

#[test]
fn the_private_folder_sweep_removes_leftover_temporaries_only() {
    let dir = IsolatedDir::new("private-sweep");
    dir.write_file("settings.json", b"KEEP");
    dir.write_file("photo.metaforge.tmp.0123456789abcdef", b"STRAY");
    dir.write_file("photo.jpg_exiftool_tmp", b"STRAY");
    fs::create_dir(dir.path().join("folder.metaforge.tmp.0123456789abcdef")).expect("mkdir");

    let report = sweep_private_dirs(&[dir.path(), &dir.path().join("does-not-exist")]);
    assert_eq!(
        report,
        SweepReport {
            deleted: 2,
            failed: 0
        }
    );
    assert_eq!(
        dir.names(),
        ["folder.metaforge.tmp.0123456789abcdef", "settings.json"]
    );
}

// ---------------------------------------------------------------------------------------------------
// File-system timestamps
// ---------------------------------------------------------------------------------------------------

#[test]
fn ntfs_100ns_timestamps_round_trip_on_a_read_only_file_and_filetime_zero_is_rejected() {
    let dir = IsolatedDir::new("ts-100ns");
    let path = dir.write_file("sample.txt", b"data");
    let exact_created = typed("2001-01-01T00:00:00.0000001Z");
    let exact_modified = typed("2010-05-06T07:08:09.1234567Z");

    // Dates are set through an attributes-only handle, which a Read-only file allows (N7).
    add_attributes(&path, READ_ONLY);
    let applied = apply_os_timestamps(&path, Some(exact_created), Some(exact_modified))
        .expect("set dates on a read-only file");
    assert_eq!(applied.created, Some(exact_created));
    assert_eq!(applied.modified, Some(exact_modified));
    assert!(applied.notes.is_empty(), "{:?}", applied.notes);

    let report = read_os_timestamps(&path).expect("read back");
    assert_eq!(report.created, Some(exact_created));
    assert_eq!(report.modified, Some(exact_modified));
    assert_ne!(
        report.volume_fs,
        VolumeFs::Unknown,
        "the file system of the local temp drive should be detected"
    );
    assert_ne!(attributes(&path) & READ_ONLY, 0, "Read-only is untouched");

    // NTFS Change time stays near the present even after backdating Created and Modified (N4).
    let changed_secs = report
        .changed
        .expect("NTFS provides a change time")
        .to_utc_instant()
        .expect("instant")
        .0;
    let now_secs = TypedTime::from_system_time(SystemTime::now())
        .to_utc_instant()
        .expect("now")
        .0;
    assert!(
        (now_secs - changed_secs).abs() < 120,
        "the change time should show when the dates were really edited"
    );

    // FILETIME zero (1601-01-01T00:00:00Z) is rejected cleanly and nothing is changed.
    assert_eq!(
        apply_os_timestamps(&path, None, Some(typed("1601-01-01T00:00:00Z"))),
        Err(AppError::InvalidTimestamp)
    );
    assert_eq!(
        read_os_timestamps(&path).expect("read back").modified,
        Some(exact_modified)
    );
}

// ---------------------------------------------------------------------------------------------------
// Registry: verified opens
// ---------------------------------------------------------------------------------------------------

#[test]
fn open_verified_leaves_last_access_alone_and_detects_outside_edits() {
    let dir = IsolatedDir::new("no-atime-read");
    let payload = vec![0xABu8; 200_000];
    let long_ago = SystemTime::now() - Duration::from_secs(10 * 24 * 3600);

    // Control: does an ordinary read move the last-access time on this volume at all?
    let control = dir.write_file("control.bin", &payload);
    set_accessed(&control, long_ago);
    let control_before = accessed_of(&control);
    assert_eq!(fs::read(&control).expect("plain read").len(), payload.len());
    if accessed_of(&control) == control_before {
        eprintln!(
            "note: this volume does not update last-access times on read, so the check below \
             cannot fail here"
        );
    }

    let path = dir.write_file("large.bin", &payload);
    set_accessed(&path, long_ago);
    let before = accessed_of(&path);
    let registry = FileRegistry::default();
    let (id, _) = registered(&registry, &path);

    let mut verified = registry.open_verified(id, false).expect("open_verified");
    assert!(
        verified.access_time_protected,
        "a local NTFS file can be read without touching its last-access time"
    );
    let mut read_back = Vec::new();
    verified
        .file
        .read_to_end(&mut read_back)
        .expect("read through the verified handle");
    drop(verified);
    assert_eq!(read_back.len(), payload.len());
    assert_eq!(
        accessed_of(&path),
        before,
        "reading through open_verified must not move the last-access time (N5)"
    );

    // An outside edit is noticed on the next open.
    fs::write(&path, b"EXTERNAL_EDIT").expect("outside edit");
    assert_eq!(
        registry.open_verified(id, false).err(),
        Some(AppError::FileChanged)
    );
    assert_eq!(registry.check(id), Ok(FileCheckStatus::Changed));
}

#[test]
fn a_different_file_swapped_in_with_the_same_size_and_date_is_detected() {
    let dir = IsolatedDir::new("swap");
    let stamp = utc("2024-03-04T05:06:07Z");
    let path = dir.write_file("grades.xlsx", b"AAAA");
    platform::set_os_timestamps(&path, None, Some(stamp)).expect("set modified");
    let registry = FileRegistry::default();
    let (id, _) = registered(&registry, &path);

    let impostor = dir.write_file("impostor.tmp", b"BBBB");
    platform::set_os_timestamps(&impostor, None, Some(stamp)).expect("set modified");
    fs::rename(&impostor, &path).expect("swap the file");

    assert_eq!(
        registry.open_verified(id, false).err(),
        Some(AppError::FileReplaced)
    );
    assert_eq!(registry.check(id), Ok(FileCheckStatus::Replaced));
}

#[test]
fn the_registry_accepts_its_own_save_and_refuses_an_outside_edit() {
    let dir = IsolatedDir::new("refresh-after-save");
    let target = dir.write_file("doc.docx", b"ORIGINAL");
    let registry = FileRegistry::default();
    let (id, snapshot) = registered(&registry, &target);

    let outcome = save(
        dir.stage("doc", b"CLEANED"),
        &target,
        snapshot,
        in_place(false),
    )
    .expect("in-place save");

    // Until the save is accepted, the entry still describes the file as it was added.
    assert!(matches!(
        registry.open_verified(id, false).err(),
        Some(AppError::FileReplaced | AppError::FileChanged)
    ));
    let placed = outcome.placed.expect("the saved file is read back");
    let summary = registry
        .refresh_after_save(id, placed)
        .expect("the registry accepts the file exactly as the save left it");
    assert_eq!(summary.size_bytes, 7);
    assert!(registry.open_verified(id, false).is_ok());

    // An edit made elsewhere after the save does not get in through the same door.
    fs::write(&target, b"EDITED ELSEWHERE").expect("outside edit");
    assert_eq!(
        registry.refresh_after_save(id, placed),
        Err(AppError::FileChanged)
    );
    assert_eq!(
        registry.open_verified(id, false).err(),
        Some(AppError::FileChanged)
    );
}

#[test]
fn an_online_only_file_is_not_opened_without_consent() {
    let dir = IsolatedDir::new("placeholder");
    let path = dir.write_file("in-the-cloud.docx", b"CONTENT");
    // The attribute sync providers put on a file whose content is not on this computer.
    add_attributes(&path, OFFLINE);
    let registry = FileRegistry::default();
    let (id, _) = registered(&registry, &path);

    assert_eq!(
        registry.open_verified(id, false).err(),
        Some(AppError::CloudPlaceholder)
    );
    let mut opened = registry
        .open_verified(id, true)
        .expect("opens once the user agreed to the download");
    let mut content = Vec::new();
    opened.file.read_to_end(&mut content).expect("read");
    assert_eq!(content, b"CONTENT");

    let report = read_os_timestamps(&path).expect("read times");
    assert!(report.cloud_placeholder);
    let findings = build_timestamp_report(report, Vec::new(), None).findings;
    assert!(
        findings.iter().any(|f| f.id == "cloud_placeholder"),
        "{findings:?}"
    );
}

// ---------------------------------------------------------------------------------------------------
// Timestamp explanation rules
// ---------------------------------------------------------------------------------------------------

#[test]
fn timestamp_explanation_rule_table_cases() {
    let now = typed("2026-12-02T12:00:00Z")
        .to_utc_instant()
        .expect("utc")
        .0;

    struct Case {
        name: &'static str,
        internal: Vec<InternalTimestampEntry>,
        archive: Option<ArchiveTimestampSummary>,
        os: OsTimestampReport,
        expected_ids: &'static [&'static str],
        max_severity: Option<FindingSeverity>,
    }

    let make_os = |created: &str, modified: &str, cloud: Option<CloudEvidence>, placeholder| {
        OsTimestampReport {
            created: Some(typed(created)),
            modified: Some(typed(modified)),
            accessed: None,
            changed: None,
            volume_fs: VolumeFs::Ntfs,
            precision_label: "100 nanoseconds",
            cloud_sync: cloud.map(|evidence| CloudSyncInfo {
                provider: "OneDrive".to_owned(),
                evidence,
            }),
            cloud_placeholder: placeholder,
        }
    };
    let entry = |group: &str, tag: &str, kind, producer, iso: &str| InternalTimestampEntry {
        group: group.to_owned(),
        tag: tag.to_owned(),
        kind,
        producer,
        value: typed(iso),
        writable: true,
    };
    let word = TimestampProducer::Word;
    let pdf = TimestampProducer::Pdf;
    let exif = TimestampProducer::Exif;

    let cases = vec![
        Case {
            name: "clean Word document saved in the same minute, 1980 ZIP dates",
            internal: vec![
                entry(
                    "OOXML",
                    "dcterms:created",
                    TimestampKind::Created,
                    word,
                    "2026-12-01T20:14:00Z",
                ),
                entry(
                    "OOXML",
                    "dcterms:modified",
                    TimestampKind::Modified,
                    word,
                    "2026-12-01T20:14:00Z",
                ),
            ],
            archive: Some(ArchiveTimestampSummary {
                entry_count: 16,
                min: Some(typed("1980-01-01T00:00:00")),
                max: Some(typed("1980-01-01T00:00:00")),
                all_office_1980: true,
            }),
            os: make_os("2026-12-01T20:14:49Z", "2026-12-01T20:14:49Z", None, false),
            expected_ids: &[],
            max_severity: None,
        },
        Case {
            name: "copied document, online-only in a OneDrive sync folder",
            internal: vec![entry(
                "OOXML",
                "dcterms:created",
                TimestampKind::Created,
                word,
                "2025-01-10T10:00:00Z",
            )],
            archive: None,
            os: make_os(
                "2026-12-01T10:00:00Z",
                "2025-01-10T10:00:15Z",
                Some(CloudEvidence::FileAttributes),
                true,
            ),
            expected_ids: &[
                "os_created_after_modified",
                "os_created_newer_than_internal",
                "cloud_synced_folder",
                "cloud_placeholder",
            ],
            max_severity: Some(FindingSeverity::Notable),
        },
        Case {
            name: "re-zipped archive with an internal Created date in the future",
            internal: vec![
                entry(
                    "PDF",
                    "CreationDate",
                    TimestampKind::Created,
                    pdf,
                    "2027-01-01T00:00:00Z",
                ),
                entry(
                    "PDF",
                    "ModDate",
                    TimestampKind::Modified,
                    pdf,
                    "2026-11-01T00:00:00Z",
                ),
            ],
            archive: Some(ArchiveTimestampSummary {
                entry_count: 10,
                min: Some(typed("2026-12-01T09:00:00")),
                max: Some(typed("2026-12-01T09:00:00")),
                all_office_1980: false,
            }),
            os: make_os("2026-11-01T00:00:00Z", "2026-11-01T00:00:00Z", None, false),
            expected_ids: &[
                "internal_created_after_modified",
                "future_timestamp",
                "archive_non_1980_timestamps",
                "internal_created_later_than_os",
            ],
            max_severity: Some(FindingSeverity::Anomaly),
        },
        Case {
            // The camera clock read 10:00 with no zone; the file system says 02:00 UTC. In UTC+8 those are
            // the same moment, so nothing may be flagged; the reader is only told the zone is unknown.
            name: "photo whose camera dates carry no time zone",
            internal: vec![
                entry(
                    "EXIF",
                    "DateTimeOriginal",
                    TimestampKind::Created,
                    exif,
                    "2026-11-20T10:00:00",
                ),
                entry(
                    "EXIF",
                    "ModifyDate",
                    TimestampKind::Modified,
                    exif,
                    "2026-11-20T10:00:00",
                ),
            ],
            archive: None,
            os: make_os("2026-11-20T02:00:00Z", "2026-11-20T02:00:00Z", None, false),
            expected_ids: &["internal_time_zone_unknown"],
            max_severity: Some(FindingSeverity::Info),
        },
        Case {
            // Taken at 20:00 where the camera was, edited later on a computer set to another zone that
            // wrote 15:00. The pair reads the wrong way round, which is worth a look and not an anomaly.
            name: "photo edited in a different time zone from the one it was taken in",
            internal: vec![
                entry(
                    "EXIF",
                    "DateTimeOriginal",
                    TimestampKind::Created,
                    exif,
                    "2026-11-20T20:00:00",
                ),
                entry(
                    "EXIF",
                    "ModifyDate",
                    TimestampKind::Modified,
                    exif,
                    "2026-11-20T15:00:00",
                ),
            ],
            archive: None,
            os: make_os("2026-11-20T12:00:00Z", "2026-11-20T12:00:00Z", None, false),
            expected_ids: &[
                "internal_created_reads_after_modified",
                "internal_time_zone_unknown",
            ],
            max_severity: Some(FindingSeverity::Notable),
        },
        Case {
            // "Zero" dates are reported once as placeholders and take no part in earlier/later findings.
            name: "placeholder dates in the file system and inside the file",
            internal: vec![entry(
                "QuickTime",
                "CreateDate",
                TimestampKind::Created,
                TimestampProducer::QuickTime,
                "1904-01-01T00:00:00Z",
            )],
            archive: None,
            os: make_os("1601-01-01T00:00:00Z", "2026-11-01T00:00:00Z", None, false),
            expected_ids: &["sentinel_timestamp"],
            max_severity: Some(FindingSeverity::Notable),
        },
    ];

    for case in cases {
        let findings = analyze_timestamps(&case.internal, case.archive.as_ref(), &case.os, now);
        let actual_ids: Vec<&str> = findings.iter().map(|f| f.id).collect();
        for expected in case.expected_ids {
            assert!(
                actual_ids.contains(expected),
                "case {:?}: expected finding {expected}, got {actual_ids:?}",
                case.name
            );
        }
        assert_eq!(
            actual_ids.len(),
            case.expected_ids.len(),
            "case {:?}: unexpected extra findings: {actual_ids:?}",
            case.name
        );
        let actual_max = findings.iter().map(|f| f.severity).max();
        assert_eq!(actual_max, case.max_severity, "case {:?}", case.name);
    }

    // The cloud finding claims only what the evidence supports.
    let title_for = |evidence| {
        let os = make_os(
            "2026-11-01T00:00:00Z",
            "2026-11-01T00:00:00Z",
            Some(evidence),
            false,
        );
        analyze_timestamps(&[], None, &os, now)
            .into_iter()
            .find(|f| f.id == "cloud_synced_folder")
            .expect("cloud finding")
            .title
    };
    assert_eq!(
        title_for(CloudEvidence::FileAttributes),
        "Carries a cloud-sync mark"
    );
    assert_eq!(
        title_for(CloudEvidence::SyncRoot),
        "In the folder OneDrive is set up to sync"
    );
    assert_eq!(
        title_for(CloudEvidence::VolumeLabel),
        "On a drive labelled OneDrive"
    );
    assert_eq!(
        title_for(CloudEvidence::FolderName),
        "May be in a folder synced by OneDrive"
    );
}
