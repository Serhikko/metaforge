//! M2 Integration Tests: NTFS replace matrix (F1), staging/verification/sweep (F2, F4),
//! 100 ns timestamp round-trips (N6, N7), no-atime reads (N5), tunnelling isolation (N8),
//! handle-level registry verification (ADR-009), and table-tested timestamp explanation rules (N1–N4).
//!
//! Every test runs inside its own unique temp directory so Windows NTFS file-system tunnelling never
//! carries a deleted file's creation time across tests (N8).

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use metaforge_lib::engines::timestamps::precision::TimestampProducer;
use metaforge_lib::engines::timestamps::rules::{
    ArchiveTimestampSummary, CloudSyncInfo, FindingSeverity, InternalTimestampEntry,
    OsTimestampReport, TimestampKind, analyze_timestamps,
};
use metaforge_lib::engines::timestamps::typed_time::TypedTime;
use metaforge_lib::engines::timestamps::{apply_os_timestamps, read_os_timestamps};
use metaforge_lib::error::AppError;
use metaforge_lib::platform::{self, VolumeFs};
use metaforge_lib::registry::{FileId, FileRegistry, Registration};
use metaforge_lib::safety::replace::{
    DEFAULT_COPY_SUFFIX, MarkOfTheWeb, SaveMode, TargetOsTimestamps, commit_staged_file,
};
use metaforge_lib::safety::staging::{StagedFile, sweep_orphan_temps};

/// Fresh per-test directory (never reuses names across tests, avoiding NTFS tunnelling).
struct IsolatedDir(PathBuf);

impl IsolatedDir {
    fn new(label: &str) -> Self {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("random test id");
        let mut hex = String::with_capacity(16);
        for b in bytes {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        let path = std::env::temp_dir().join(format!("metaforge-m2-{label}-{hex}"));
        fs::create_dir_all(&path).expect("create isolated test dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).expect("write fixture file");
        path
    }
}

impl Drop for IsolatedDir {
    fn drop(&mut self) {
        // Clear any Read-Only attributes set by tests before removing the temp directory.
        #[cfg(windows)]
        if let Ok(entries) = fs::read_dir(&self.0) {
            for entry in entries.flatten() {
                let p = entry.path();
                if let Ok(attrs) = platform::read_file_attributes(&p)
                    && (attrs & 0x1) != 0
                {
                    let _ = platform::write_file_attributes(&p, attrs & !0x1);
                }
            }
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn register_id(registry: &FileRegistry, path: &Path) -> FileId {
    let reg = registry.register(path).expect("register file");
    let summary = match reg {
        Registration::Added(s) | Registration::AlreadyPresent(s) | Registration::Refreshed(s) => s,
    };
    FileId::parse(&summary.id).expect("valid FileId")
}

fn stage_bytes(dir: &Path, hint: &str, data: &[u8]) -> StagedFile {
    let (staged, mut file) =
        StagedFile::create_in(dir, hint, data.len() as u64).expect("create staged file");
    file.write_all(data).expect("write staged bytes");
    file.sync_all().expect("sync staged file");
    drop(file);
    staged
}

#[cfg(windows)]
const GUESTS_SID: [u8; 16] = [1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 34, 2, 0, 0]; // S-1-5-32-546 (BUILTIN\Guests)

/// Appends an explicit `BUILTIN\Guests` Read `ACCESS_ALLOWED_ACE` to a self-relative DACL security
/// descriptor returned by `read_dacl_descriptor` (matching `scripts/labs/ntfs-lab.ps1` without a shell).
#[cfg(windows)]
fn append_explicit_guests_ace(base_sd: &[u8]) -> Vec<u8> {
    assert!(base_sd.len() >= 28, "expected self-relative SD with DACL");
    let dacl_off =
        u32::from_le_bytes([base_sd[16], base_sd[17], base_sd[18], base_sd[19]]) as usize;
    assert!(dacl_off >= 20 && base_sd.len() >= dacl_off + 8);
    let old_acl_size = u16::from_le_bytes([base_sd[dacl_off + 2], base_sd[dacl_off + 3]]) as usize;
    let old_ace_count = u16::from_le_bytes([base_sd[dacl_off + 4], base_sd[dacl_off + 5]]);

    // ACCESS_ALLOWED_ACE: type(1) + flags(1) + size(2) + mask(4) + SID(16) = 24 bytes.
    let mut ace = [0u8; 24];
    ace[0] = 0; // ACCESS_ALLOWED_ACE_TYPE
    ace[1] = 0; // explicit (not INHERITED_ACE)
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

#[cfg(windows)]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(windows)]
#[test]
fn replace_file_w_preserves_created_dacl_motw_and_hidden_while_movefileex_loses_them() {
    let old_created = TypedTime::parse_iso("2001-01-01T00:00:00Z")
        .expect("parse")
        .to_system_time()
        .expect("sys");
    let old_modified = TypedTime::parse_iso("2002-02-02T00:00:00Z")
        .expect("parse")
        .to_system_time()
        .expect("sys");
    let motw_raw = "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://example.invalid/thesis.docx\r\n";

    // 1. ReplaceFileW path via commit_staged_file (OverwriteInPlace).
    let dir_replace = IsolatedDir::new("replace-preserve");
    let target = dir_replace.write_file("thesis.docx", b"ORIGINAL");
    platform::write_zone_identifier(&target, motw_raw).expect("write Zone.Identifier");
    let dacl_with_guests =
        append_explicit_guests_ace(&platform::read_dacl_descriptor(&target).expect("read DACL"));
    platform::write_dacl_descriptor(&target, &dacl_with_guests).expect("write explicit Guests ACE");
    let orig_attrs = platform::read_file_attributes(&target).expect("read attrs");
    // Add Hidden (0x2).
    platform::write_file_attributes(&target, orig_attrs | 0x2).expect("set hidden");
    platform::set_os_timestamps(&target, Some(old_created), Some(old_modified)).expect("set times");
    assert!(
        contains_bytes(
            &platform::read_dacl_descriptor(&target).expect("read DACL"),
            &GUESTS_SID
        ),
        "baseline must carry the explicit Guests ACE"
    );

    let registry = FileRegistry::default();
    let id = register_id(&registry, &target);
    let (_, snap) = registry.lookup(id).expect("lookup");

    let staged = stage_bytes(dir_replace.path(), "thesis", b"CLEANED_CONTENT");
    let outcome = commit_staged_file(
        staged,
        &target,
        snap,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
        },
        TargetOsTimestamps::default(),
    )
    .expect("ReplaceFileW commit");

    assert!(
        !outcome.used_fallback,
        "NTFS should use ReplaceFileW directly"
    );
    assert_eq!(fs::read(&target).expect("read"), b"CLEANED_CONTENT");

    let times_after = read_os_timestamps(&target).expect("read times after");
    assert_eq!(
        times_after.created,
        Some(TypedTime::from_system_time(old_created)),
        "ReplaceFileW must preserve Created time"
    );
    let motw_after = MarkOfTheWeb::read(&target)
        .expect("read motw")
        .expect("Zone.Identifier must survive ReplaceFileW");
    assert_eq!(motw_after.zone_id, Some(3));
    assert_eq!(
        motw_after.host_url.as_deref(),
        Some("https://example.invalid/thesis.docx")
    );
    let attrs_after = platform::read_file_attributes(&target).expect("attrs after");
    assert_ne!(
        attrs_after & 0x2,
        0,
        "Hidden attribute must survive ReplaceFileW"
    );
    let dacl_after = platform::read_dacl_descriptor(&target).expect("read DACL after");
    assert!(
        contains_bytes(&dacl_after, &GUESTS_SID),
        "explicit Guests ACE must survive ReplaceFileW"
    );

    // 2. Contrast: raw MoveFileExW loses Created, explicit ACL, Zone.Identifier and Hidden (ntfs-lab.ps1 F1).
    let dir_move = IsolatedDir::new("movefileex-contrast");
    let m_target = dir_move.write_file("contrast.docx", b"ORIGINAL");
    platform::write_zone_identifier(&m_target, motw_raw).expect("write Zone.Identifier");
    let m_dacl =
        append_explicit_guests_ace(&platform::read_dacl_descriptor(&m_target).expect("read DACL"));
    platform::write_dacl_descriptor(&m_target, &m_dacl).expect("write Guests ACE");
    let m_attrs = platform::read_file_attributes(&m_target).expect("attrs");
    platform::write_file_attributes(&m_target, m_attrs | 0x2).expect("set hidden");
    platform::set_os_timestamps(&m_target, Some(old_created), Some(old_modified)).expect("times");
    let m_tmp = dir_move.write_file("contrast.tmp", b"REPLACEMENT");
    platform::move_file_ex_replace(&m_tmp, &m_target).expect("MoveFileExW");

    assert_ne!(
        read_os_timestamps(&m_target).expect("times").created,
        Some(TypedTime::from_system_time(old_created)),
        "MoveFileExW replaces Created with the temp file's time"
    );
    assert!(
        !contains_bytes(
            &platform::read_dacl_descriptor(&m_target).expect("read DACL after MoveFileExW"),
            &GUESTS_SID
        ),
        "MoveFileExW drops explicit ACL entries"
    );
    assert!(
        MarkOfTheWeb::read(&m_target).expect("motw").is_none(),
        "MoveFileExW drops Zone.Identifier"
    );
    assert_eq!(
        platform::read_file_attributes(&m_target).expect("attrs") & 0x2,
        0,
        "MoveFileExW drops Hidden attribute"
    );
}

#[test]
fn overwrite_requires_confirmation_and_aborted_stage_cleans_up_temp_file() {
    let dir = IsolatedDir::new("confirm-guard");
    let target = dir.write_file("doc.docx", b"ORIGINAL");
    let registry = FileRegistry::default();
    let id = register_id(&registry, &target);
    let (_, snap) = registry.lookup(id).expect("lookup");

    let staged = stage_bytes(dir.path(), "doc", b"MODIFIED");
    let staged_path = staged.path().to_path_buf();
    assert!(staged_path.exists());

    let err = commit_staged_file(
        staged,
        &target,
        snap,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: false,
            allow_readonly: false,
        },
        TargetOsTimestamps::default(),
    )
    .expect_err("must require explicit irreversible confirmation");

    assert_eq!(err, AppError::OverwriteNotConfirmed);
    assert_eq!(fs::read(&target).expect("read"), b"ORIGINAL");
    assert!(
        !staged_path.exists(),
        "staged temp file must be deleted automatically on error"
    );
}

#[cfg(windows)]
#[test]
fn read_only_original_prompts_first_then_replaces_restores_attribute_and_sets_times() {
    let dir = IsolatedDir::new("readonly-replace");
    let target = dir.write_file("locked.docx", b"ORIGINAL");
    let attrs = platform::read_file_attributes(&target).expect("attrs");
    platform::write_file_attributes(&target, attrs | 0x1).expect("set read-only"); // FILE_ATTRIBUTE_READONLY

    let registry = FileRegistry::default();
    let id = register_id(&registry, &target);
    let (_, snap) = registry.lookup(id).expect("lookup");

    // Without allow_readonly: refused with typed ReadOnlyFile error, original untouched.
    let staged1 = stage_bytes(dir.path(), "locked", b"UPDATED");
    let err = commit_staged_file(
        staged1,
        &target,
        snap,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
        },
        TargetOsTimestamps::default(),
    )
    .expect_err("read-only must fail without allow_readonly");
    assert_eq!(err, AppError::ReadOnlyFile);
    assert_eq!(fs::read(&target).expect("read"), b"ORIGINAL");

    // With allow_readonly: replaces, restores Read-Only, and applies requested Modified time via FILE_WRITE_ATTRIBUTES.
    let target_mod = TypedTime::parse_iso("2020-04-05T06:07:08.5000000Z")
        .expect("parse")
        .to_system_time()
        .expect("sys");
    let staged2 = stage_bytes(dir.path(), "locked", b"UPDATED");
    commit_staged_file(
        staged2,
        &target,
        snap,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: true,
        },
        TargetOsTimestamps {
            created: None,
            modified: Some(target_mod),
        },
    )
    .expect("read-only override should succeed");

    assert_eq!(fs::read(&target).expect("read"), b"UPDATED");
    assert_ne!(
        platform::read_file_attributes(&target).expect("attrs") & 0x1,
        0,
        "Read-Only attribute must be restored after replace"
    );
    assert_eq!(
        read_os_timestamps(&target).expect("times").modified,
        TypedTime::from_system_time(target_mod)
    );
}

#[cfg(windows)]
#[test]
fn hard_link_overwrite_emits_warning_and_other_link_retains_old_content() {
    let dir = IsolatedDir::new("hardlink");
    let target = dir.write_file("primary.docx", b"OLD_SECRET");
    let alias = dir.path().join("alias.docx");
    fs::hard_link(&target, &alias).expect("create hard link");

    let registry = FileRegistry::default();
    let id = register_id(&registry, &target);
    let (_, snap) = registry.lookup(id).expect("lookup");

    let staged = stage_bytes(dir.path(), "primary", b"SCRUBBED");
    let outcome = commit_staged_file(
        staged,
        &target,
        snap,
        SaveMode::OverwriteInPlace {
            confirmed_irreversible: true,
            allow_readonly: false,
        },
        TargetOsTimestamps::default(),
    )
    .expect("replace hard-linked file");

    assert_eq!(outcome.hard_link_count, 2);
    assert!(
        outcome.warnings.iter().any(|w| w.contains("hard links")),
        "expected hard-link warning, got {:?}",
        outcome.warnings
    );
    assert_eq!(fs::read(&target).expect("read target"), b"SCRUBBED");
    assert_eq!(
        fs::read(&alias).expect("read alias"),
        b"OLD_SECRET",
        "the other hard link still holds the old content (ntfs-lab.ps1 #11)"
    );
}

#[cfg(windows)]
#[test]
fn save_as_copy_auto_increments_carries_motw_and_never_touches_original() {
    let dir = IsolatedDir::new("save-copy");
    let original = dir.write_file("essay.docx", b"ORIGINAL_BYTES");
    let motw_raw =
        "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://lms.example.invalid/essay.docx\r\n";
    platform::write_zone_identifier(&original, motw_raw).expect("write motw");

    let registry = FileRegistry::default();
    let id = register_id(&registry, &original);
    let (_, snap) = registry.lookup(id).expect("lookup");

    let staged1 = stage_bytes(dir.path(), "essay", b"CLEAN_1");
    let out1 = commit_staged_file(
        staged1,
        &original,
        snap,
        SaveMode::Copy {
            suffix: DEFAULT_COPY_SUFFIX.to_owned(),
        },
        TargetOsTimestamps::default(),
    )
    .expect("first copy");

    assert_eq!(
        out1.output_path.file_name().and_then(|n| n.to_str()),
        Some("essay_clean.docx")
    );
    assert!(out1.carried_mark_of_the_web);
    let carried = MarkOfTheWeb::read(&out1.output_path)
        .expect("read motw")
        .expect("copy must carry Mark-of-the-Web");
    assert_eq!(
        carried.host_url.as_deref(),
        Some("https://lms.example.invalid/essay.docx")
    );

    // Second copy must auto-increment instead of overwriting essay_clean.docx.
    let staged2 = stage_bytes(dir.path(), "essay", b"CLEAN_2");
    let out2 = commit_staged_file(
        staged2,
        &original,
        snap,
        SaveMode::Copy {
            suffix: DEFAULT_COPY_SUFFIX.to_owned(),
        },
        TargetOsTimestamps::default(),
    )
    .expect("second copy");

    assert_eq!(
        out2.output_path.file_name().and_then(|n| n.to_str()),
        Some("essay_clean_2.docx")
    );
    assert_eq!(fs::read(&original).expect("orig"), b"ORIGINAL_BYTES");
    assert_eq!(fs::read(&out1.output_path).expect("copy 1"), b"CLEAN_1");
    assert_eq!(fs::read(&out2.output_path).expect("copy 2"), b"CLEAN_2");
}

#[test]
fn verification_failure_aborts_commit_and_deletes_staged_temp() {
    let dir = IsolatedDir::new("verify-fail");
    let staged = stage_bytes(dir.path(), "doc", b"CORRUPT");
    let staged_path = staged.path().to_path_buf();

    let err = staged
        .verify_with(|_| Err::<(), &str>("bad header"))
        .expect_err("verifier failure must abort");
    assert_eq!(err, AppError::VerificationFailed);
    drop(staged);
    assert!(!staged_path.exists());
}

#[test]
fn orphan_sweep_deletes_only_metaforge_and_exiftool_temps() {
    let dir = IsolatedDir::new("orphan-sweep");
    let real_file = dir.write_file("thesis.docx", b"KEEP");
    let mf_tmp = dir.write_file("thesis.metaforge.tmp.0123456789abcdef", b"STRAY");
    let et_tmp = dir.write_file("photo.jpg_exiftool_tmp", b"STRAY");

    let report = sweep_orphan_temps(&[dir.path()]);
    assert_eq!(report.deleted, 2);
    assert_eq!(report.failed, 0);
    assert!(real_file.exists());
    assert!(!mf_tmp.exists());
    assert!(!et_tmp.exists());
}

#[cfg(windows)]
#[test]
fn ntfs_100ns_timestamp_round_trip_read_only_write_and_zero_filetime_rejection() {
    let dir = IsolatedDir::new("ts-100ns");
    let path = dir.write_file("sample.txt", b"data");

    let exact_created = TypedTime::parse_iso("2001-01-01T00:00:00.0000001Z").expect("parse");
    let exact_modified = TypedTime::parse_iso("2010-05-06T07:08:09.1234567Z").expect("parse");

    // Mark file Read-Only first — apply_os_timestamps must still work through FILE_WRITE_ATTRIBUTES (N7).
    let attrs = platform::read_file_attributes(&path).expect("attrs");
    platform::write_file_attributes(&path, attrs | 0x1).expect("set read-only");

    apply_os_timestamps(&path, Some(exact_created), Some(exact_modified))
        .expect("set_os_timestamps on read-only file");

    let report = read_os_timestamps(&path).expect("read_os_timestamps");
    assert_eq!(report.created, Some(exact_created));
    assert_eq!(report.modified, exact_modified);
    assert_ne!(
        report.volume_fs,
        VolumeFs::Unknown,
        "local temp drive file system should be detected"
    );

    // NTFS ChangeTime must remain near present even after backdating Created/Modified to 2001/2010 (N4).
    let changed_secs = report
        .changed
        .expect("NTFS provides ChangeTime")
        .to_utc_instant()
        .expect("instant")
        .0;
    let now_secs = TypedTime::from_system_time(SystemTime::now())
        .to_utc_instant()
        .expect("now")
        .0;
    assert!(
        (now_secs - changed_secs).abs() < 120,
        "NTFS ChangeTime should reflect the real edit time (N4)"
    );

    // Zero FILETIME (1601-01-01T00:00:00Z) must be rejected cleanly with InvalidTimestamp (N7).
    let zero_ft = TypedTime::parse_iso("1601-01-01T00:00:00Z").expect("parse");
    assert_eq!(
        apply_os_timestamps(&path, None, Some(zero_ft)),
        Err(AppError::InvalidTimestamp)
    );
}

#[cfg(windows)]
#[test]
fn open_verified_preserves_access_time_across_200kb_read_and_detects_external_edits() {
    let dir = IsolatedDir::new("no-atime-read");
    let payload = vec![0xABu8; 200_000];
    let path = dir.write_file("large.bin", &payload);

    // Set last-access time 10 days into the past.
    let past = SystemTime::now() - Duration::from_secs(10 * 24 * 3600);
    let times = fs::FileTimes::new().set_accessed(past);
    fs::File::options()
        .write(true)
        .open(&path)
        .expect("open")
        .set_times(times)
        .expect("set accessed");
    let accessed_before = read_os_timestamps(&path).expect("before").accessed;

    let registry = FileRegistry::default();
    let id = register_id(&registry, &path);

    let mut verified = registry
        .open_verified(id, false)
        .expect("open_verified should succeed");
    let mut read_back = Vec::new();
    verified
        .file
        .read_to_end(&mut read_back)
        .expect("read 200KB through no-atime handle");
    drop(verified);
    assert_eq!(read_back.len(), 200_000);

    let accessed_after = read_os_timestamps(&path).expect("after").accessed;
    assert_eq!(
        accessed_before, accessed_after,
        "reading file data through open_verified must not update NTFS last-access time (N5)"
    );

    // External modification must cause open_verified to fail with FileChanged.
    fs::write(&path, b"EXTERNAL_EDIT").expect("external write");
    assert_eq!(
        registry.open_verified(id, false).err(),
        Some(AppError::FileChanged)
    );

    // refresh_after_save updates the snapshot so subsequent open_verified succeeds again.
    let refreshed = registry.refresh_after_save(id).expect("refresh");
    assert_eq!(refreshed.size_bytes, 13);
    assert!(registry.open_verified(id, false).is_ok());
}

#[cfg(windows)]
#[test]
fn fresh_directories_avoid_ntfs_tunnelling_between_tests() {
    // Demonstrate N8 isolation: creating the same filename in two separate IsolatedDirs never inherits Created.
    let old_created = TypedTime::parse_iso("2001-01-01T00:00:00Z")
        .expect("parse")
        .to_system_time()
        .expect("sys");

    let dir_a = IsolatedDir::new("tunnel-a");
    let file_a = dir_a.write_file("same.docx", b"A");
    platform::set_os_timestamps(&file_a, Some(old_created), None).expect("backdate A");
    fs::remove_file(&file_a).expect("delete A");

    let dir_b = IsolatedDir::new("tunnel-b");
    let file_b = dir_b.write_file("same.docx", b"B");
    assert_ne!(
        read_os_timestamps(&file_b).expect("times B").created,
        Some(TypedTime::from_system_time(old_created)),
        "separate directories must never suffer NTFS tunnelling"
    );
}

#[test]
fn timestamp_explanation_rule_table_cases() {
    let now = TypedTime::parse_iso("2026-12-02T12:00:00Z")
        .expect("now")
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

    let make_os = |c: &str, m: &str, cloud: Option<&str>, placeholder: bool| OsTimestampReport {
        created: Some(TypedTime::parse_iso(c).expect("c")),
        modified: TypedTime::parse_iso(m).expect("m"),
        accessed: None,
        changed: None,
        volume_fs: VolumeFs::Ntfs,
        precision_label: "100 nanoseconds",
        cloud_sync: cloud.map(|p| CloudSyncInfo {
            provider: p.to_owned(),
        }),
        cloud_placeholder: placeholder,
    };

    let cases = vec![
        Case {
            name: "clean word doc in same minute with 1980 zip",
            internal: vec![
                InternalTimestampEntry {
                    group: "OOXML".into(),
                    tag: "dcterms:created".into(),
                    kind: TimestampKind::Created,
                    producer: TimestampProducer::Word,
                    value: TypedTime::parse_iso("2026-12-01T20:14:00Z").expect("t"),
                    writable: true,
                },
                InternalTimestampEntry {
                    group: "OOXML".into(),
                    tag: "dcterms:modified".into(),
                    kind: TimestampKind::Modified,
                    producer: TimestampProducer::Word,
                    value: TypedTime::parse_iso("2026-12-01T20:14:00Z").expect("t"),
                    writable: true,
                },
            ],
            archive: Some(ArchiveTimestampSummary {
                entry_count: 16,
                min: Some(TypedTime::parse_iso("1980-01-01T00:00:00").expect("t")),
                max: Some(TypedTime::parse_iso("1980-01-01T00:00:00").expect("t")),
                all_office_1980: true,
            }),
            os: make_os("2026-12-01T20:14:49Z", "2026-12-01T20:14:49Z", None, false),
            expected_ids: &[],
            max_severity: None,
        },
        Case {
            name: "copied doc in OneDrive placeholder",
            internal: vec![InternalTimestampEntry {
                group: "OOXML".into(),
                tag: "dcterms:created".into(),
                kind: TimestampKind::Created,
                producer: TimestampProducer::Word,
                value: TypedTime::parse_iso("2025-01-10T10:00:00Z").expect("t"),
                writable: true,
            }],
            archive: None,
            os: make_os(
                "2026-12-01T10:00:00Z",
                "2025-01-10T10:00:15Z",
                Some("OneDrive"),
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
            name: "rezipped archive with future internal created",
            internal: vec![
                InternalTimestampEntry {
                    group: "PDF".into(),
                    tag: "CreationDate".into(),
                    kind: TimestampKind::Created,
                    producer: TimestampProducer::Pdf,
                    value: TypedTime::parse_iso("2027-01-01T00:00:00Z").expect("t"),
                    writable: true,
                },
                InternalTimestampEntry {
                    group: "PDF".into(),
                    tag: "ModDate".into(),
                    kind: TimestampKind::Modified,
                    producer: TimestampProducer::Pdf,
                    value: TypedTime::parse_iso("2026-11-01T00:00:00Z").expect("t"),
                    writable: true,
                },
            ],
            archive: Some(ArchiveTimestampSummary {
                entry_count: 10,
                min: Some(TypedTime::parse_iso("2026-12-01T09:00:00").expect("t")),
                max: Some(TypedTime::parse_iso("2026-12-01T09:00:00").expect("t")),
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
}
