//! The session file registry (ADR-009).
//!
//! Paths enter only from Rust (native drag-drop or a Rust-owned dialog). Each file gets a random 128-bit
//! [`FileId`]; the frontend only ever sees and sends that id. Before any use, the file is re-checked against
//! the identity, size, modified time and change time recorded when it was added. That catches edits
//! (including a same-size rewrite that restores the modified time), replacement and deletion.
//!
//! Limits: a change made between `verify()` and the moment an engine opens the file is not caught here, so
//! engines must re-check the identity on the handle they open (M2+). On FAT/exFAT the file id can be reused
//! by a recreated file (see [`platform::FileIdentity`]).

use std::collections::HashMap;
use std::fmt;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;

use crate::error::AppError;
use crate::platform::{self, Snapshot};
use crate::time_fmt::format_utc;

/// Upper bound on files held in one session, so a huge drop cannot exhaust memory.
pub const MAX_SESSION_FILES: usize = 5_000;

/// Opaque handle for a registered file: 128 random bits, shown to JavaScript as 32 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId([u8; 16]);

impl FileId {
    fn random() -> Result<Self, AppError> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| AppError::Internal)?;
        Ok(Self(bytes))
    }

    /// Parses the exact form produced by `Display`. Anything else is an unknown file.
    pub fn parse(text: &str) -> Result<Self, AppError> {
        let raw = text.as_bytes();
        if raw.len() != 32 {
            return Err(AppError::UnknownFile);
        }
        let mut bytes = [0u8; 16];
        let (pairs, _) = raw.as_chunks::<2>();
        for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
            *byte = (hex_value(*high).ok_or(AppError::UnknownFile)? << 4)
                | hex_value(*low).ok_or(AppError::UnknownFile)?;
        }
        Ok(Self(bytes))
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

impl fmt::Display for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for FileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FileId({self})")
    }
}

/// Display data for one file. Paths go Rust -> JavaScript only, for display; they are never accepted back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSummary {
    pub id: String,
    pub name: String,
    pub location: String,
    pub size_bytes: u64,
    pub modified_utc: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileCheckStatus {
    Unchanged,
    Changed,
    Replaced,
    Missing,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Registration {
    Added(FileSummary),
    /// The same file, unchanged and at the same path.
    AlreadyPresent(FileSummary),
    /// The same file, but edited or moved since it was added: the entry now records the file as it is.
    /// Re-adding is how the user accepts the current version after a "changed" warning.
    Refreshed(FileSummary),
}

struct Entry {
    path: PathBuf,
    snapshot: Snapshot,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<FileId, Entry>,
    order: Vec<FileId>,
}

/// An already-open read handle whose identity, size, modified time and change time matched the registry
/// snapshot on that exact handle (closing the path-level TOCTOU window).
pub struct VerifiedFile {
    pub path: PathBuf,
    pub snapshot: Snapshot,
    pub file: File,
    /// Whether Windows agreed not to update the last-access time for reads through `file`. When `false`
    /// (a restricted share, write-protected media), reading may update it and the UI must not claim otherwise.
    pub access_time_protected: bool,
}

/// Compares a live snapshot against the recorded snapshot from when the file was added.
pub fn compare_snapshots(recorded: Snapshot, current: Snapshot) -> Result<(), AppError> {
    if current.identity != recorded.identity {
        return Err(AppError::FileReplaced);
    }
    if current.size != recorded.size
        || current.modified != recorded.modified
        || current.changed != recorded.changed
    {
        return Err(AppError::FileChanged);
    }
    Ok(())
}

#[derive(Default)]
pub struct FileRegistry {
    inner: Mutex<Inner>,
}

impl FileRegistry {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock cannot leave the maps half-updated (each update is a single insert or
        // remove), so recovering from poisoning is safe.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Adds a file. If the same file is already registered (by identity, or by path when the file system
    /// reports no file id), keeps its id and updates the entry to the file as it is now.
    pub fn register(&self, path: &Path) -> Result<Registration, AppError> {
        let path = std::path::absolute(path)?;
        let snapshot = platform::snapshot(&path)?;
        let mut inner = self.lock();
        if let Some((id, entry)) = inner
            .entries
            .iter_mut()
            .find(|(_, entry)| is_same_file(entry, &path, &snapshot))
        {
            if entry.path == path && entry.snapshot == snapshot {
                return Ok(Registration::AlreadyPresent(summarize(*id, entry)));
            }
            entry.path = path;
            entry.snapshot = snapshot;
            return Ok(Registration::Refreshed(summarize(*id, entry)));
        }
        if inner.entries.len() >= MAX_SESSION_FILES {
            return Err(AppError::SessionFull(MAX_SESSION_FILES));
        }
        let mut id = FileId::random()?;
        while inner.entries.contains_key(&id) {
            id = FileId::random()?;
        }
        let entry = Entry { path, snapshot };
        let summary = summarize(id, &entry);
        inner.entries.insert(id, entry);
        inner.order.push(id);
        Ok(Registration::Added(summary))
    }

    pub fn list(&self) -> Vec<FileSummary> {
        let inner = self.lock();
        inner
            .order
            .iter()
            .filter_map(|id| inner.entries.get(id).map(|entry| summarize(*id, entry)))
            .collect()
    }

    pub fn forget(&self, id: FileId) -> Result<(), AppError> {
        let mut inner = self.lock();
        inner.entries.remove(&id).ok_or(AppError::UnknownFile)?;
        inner.order.retain(|known| *known != id);
        Ok(())
    }

    /// Returns the recorded path and snapshot without touching the disk.
    pub fn lookup(&self, id: FileId) -> Result<(PathBuf, Snapshot), AppError> {
        let inner = self.lock();
        let entry = inner.entries.get(&id).ok_or(AppError::UnknownFile)?;
        Ok((entry.path.clone(), entry.snapshot))
    }

    /// Re-checks the file on disk and returns its path only if it is still exactly the file that was added.
    /// Every engine must call this (or [`Self::open_verified`]) immediately before reading or writing (ADR-009).
    pub fn verify(&self, id: FileId) -> Result<PathBuf, AppError> {
        let (path, recorded) = self.lookup(id)?;
        let current = platform::snapshot(&path)?;
        compare_snapshots(recorded, current)?;
        Ok(path)
    }

    /// The checks [`Self::open_verified`] makes before it reads anything, for a caller that asks the user
    /// something first (such as where to save): the file is still the one that was added and, unless
    /// `allow_cloud_recall`, it is not online-only. Returns its attributes. Only attributes are read, so an
    /// online-only file is not downloaded. The caller must still open the file with `open_verified`.
    pub fn check_before_open(&self, id: FileId, allow_cloud_recall: bool) -> Result<u32, AppError> {
        let (path, recorded) = self.lookup(id)?;
        let attributes = platform::read_file_attributes(&path)?;
        if !allow_cloud_recall && platform::attributes_indicate_online_only(attributes) {
            return Err(AppError::CloudPlaceholder);
        }
        compare_snapshots(recorded, platform::snapshot(&path)?)?;
        Ok(attributes)
    }

    /// Opens the registered file without updating last-access time and verifies identity, size, modified time
    /// and change time on the opened handle itself (closing the TOCTOU gap between check and open).
    ///
    /// If `allow_cloud_recall` is false and the file is marked online-only (as OneDrive Files On-Demand
    /// marks a placeholder), refuses before opening data so inspection cannot silently trigger a multi-GB
    /// download (T5).
    pub fn open_verified(
        &self,
        id: FileId,
        allow_cloud_recall: bool,
    ) -> Result<VerifiedFile, AppError> {
        let (path, recorded) = self.lookup(id)?;
        if !allow_cloud_recall {
            // Asked by name, before any handle to the file exists: opening an online-only file can
            // itself make the sync provider start fetching it.
            let attributes = platform::read_file_attributes(&path)?;
            if platform::attributes_indicate_online_only(attributes) {
                return Err(AppError::CloudPlaceholder);
            }
        }
        let (file, access_time_protected) = platform::open_read_no_atime(&path)?;
        let current = platform::snapshot_handle(&file)?;
        compare_snapshots(recorded, current)?;
        // The same question again on the handle itself, in case the file was freed up in between. Nothing
        // has been read through the handle yet, so refusing here still avoids the download.
        if !allow_cloud_recall && platform::read_attributes_info(&file)?.cloud_placeholder {
            return Err(AppError::CloudPlaceholder);
        }
        Ok(VerifiedFile {
            path,
            snapshot: current,
            file,
            access_time_protected,
        })
    }

    /// Accepts the state a save by MetaForge itself left the file in: `placed` is the file as a save in
    /// place left it (`ReplaceOutcome::placed`), or the untouched original as a failed attempt left it
    /// (`SaveError::original_after`, where only the file system's change time has moved).
    ///
    /// The entry is updated only if the file on disk is still exactly that. If another program changed or
    /// replaced it in the meantime, the entry is left alone and the change is reported, so an outside edit
    /// is never silently accepted as the registered file.
    pub fn refresh_after_save(
        &self,
        id: FileId,
        placed: Snapshot,
    ) -> Result<FileSummary, AppError> {
        let mut inner = self.lock();
        let entry = inner.entries.get_mut(&id).ok_or(AppError::UnknownFile)?;
        let current = platform::snapshot(&entry.path)?;
        compare_snapshots(placed, current)?;
        entry.snapshot = current;
        Ok(summarize(id, entry))
    }

    pub fn check(&self, id: FileId) -> Result<FileCheckStatus, AppError> {
        match self.verify(id) {
            Ok(_) => Ok(FileCheckStatus::Unchanged),
            Err(AppError::FileChanged) => Ok(FileCheckStatus::Changed),
            Err(AppError::FileReplaced | AppError::IsDirectory | AppError::NotARegularFile) => {
                Ok(FileCheckStatus::Replaced)
            }
            Err(AppError::FileMissing) => Ok(FileCheckStatus::Missing),
            Err(other) => Err(other),
        }
    }
}

fn is_same_file(entry: &Entry, path: &Path, snapshot: &Snapshot) -> bool {
    if snapshot.identity.is_known() {
        entry.snapshot.identity == snapshot.identity
    } else {
        entry.path == path
    }
}

pub fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || dunce::simplified(path).display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

fn summarize(id: FileId, entry: &Entry) -> FileSummary {
    FileSummary {
        id: id.to_string(),
        name: display_name(&entry.path),
        location: entry
            .path
            .parent()
            .map(|parent| dunce::simplified(parent).display().to_string())
            .unwrap_or_default(),
        size_bytes: entry.snapshot.size,
        modified_utc: format_utc(entry.snapshot.modified),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    /// A fresh directory per test, so no test recreates a same-named file in a shared folder
    /// (file-system tunnelling would carry the old creation time over, see PLAN_REVIEW N8).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = FileId::random().unwrap();
            let path = std::env::temp_dir().join(format!("metaforge-test-{label}-{id}"));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn added(registration: Registration) -> FileSummary {
        match registration {
            Registration::Added(summary) => summary,
            other => panic!("expected a new registration, got {other:?}"),
        }
    }

    #[test]
    fn file_ids_round_trip_and_reject_other_forms() {
        let id = FileId::random().unwrap();
        let text = id.to_string();
        assert_eq!(text.len(), 32);
        assert_eq!(FileId::parse(&text).unwrap(), id);
        for bad in [
            "",
            "abc",
            &text.to_uppercase(),
            &format!("{text}0"),
            "zz000000000000000000000000000000",
            "../../etc/passwd",
        ] {
            assert_eq!(
                FileId::parse(bad),
                Err(AppError::UnknownFile),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn file_ids_are_random() {
        assert_ne!(FileId::random().unwrap(), FileId::random().unwrap());
    }

    #[test]
    fn registers_lists_and_forgets_files() {
        let dir = TempDir::new("register");
        let registry = FileRegistry::default();
        let summary = added(
            registry
                .register(&dir.file("report.docx", "hello"))
                .unwrap(),
        );
        assert_eq!(summary.name, "report.docx");
        assert_eq!(summary.size_bytes, 5);
        assert!(summary.modified_utc.ends_with('Z'));
        assert_eq!(registry.list(), vec![summary.clone()]);

        let id = FileId::parse(&summary.id).unwrap();
        registry.forget(id).unwrap();
        assert!(registry.list().is_empty());
        assert_eq!(registry.forget(id), Err(AppError::UnknownFile));
        assert_eq!(registry.check(id), Err(AppError::UnknownFile));
    }

    #[test]
    fn the_same_file_is_registered_once() {
        let dir = TempDir::new("dedupe");
        let registry = FileRegistry::default();
        let path = dir.file("a.pdf", "x");
        let first = added(registry.register(&path).unwrap());
        assert_eq!(
            registry.register(&path).unwrap(),
            Registration::AlreadyPresent(first)
        );
        assert_eq!(registry.list().len(), 1);
    }

    #[test]
    fn rejects_folders_and_missing_files() {
        let dir = TempDir::new("reject");
        let registry = FileRegistry::default();
        assert_eq!(registry.register(&dir.0), Err(AppError::IsDirectory));
        assert_eq!(
            registry.register(&dir.0.join("nope.jpg")),
            Err(AppError::FileMissing)
        );
    }

    #[test]
    fn verify_detects_changes_replacement_and_deletion() {
        let dir = TempDir::new("verify");
        let registry = FileRegistry::default();
        let path = dir.file("photo.jpg", "original");
        let id = FileId::parse(&added(registry.register(&path).unwrap()).id).unwrap();
        assert_eq!(
            registry.verify(id).unwrap(),
            std::path::absolute(&path).unwrap()
        );
        assert_eq!(registry.check(id), Ok(FileCheckStatus::Unchanged));

        // Same size, different modified time.
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        drop(file);
        assert_eq!(registry.verify(id), Err(AppError::FileChanged));
        assert_eq!(registry.check(id), Ok(FileCheckStatus::Changed));

        // A different file moved into place under the same name.
        let other = dir.file("other.jpg", "original");
        fs::rename(&other, &path).unwrap();
        assert_eq!(registry.verify(id), Err(AppError::FileReplaced));
        assert_eq!(registry.check(id), Ok(FileCheckStatus::Replaced));

        fs::remove_file(&path).unwrap();
        assert_eq!(registry.verify(id), Err(AppError::FileMissing));
        assert_eq!(registry.check(id), Ok(FileCheckStatus::Missing));
    }

    /// The checks before a save asks where to save refuse what opening the file would refuse, and report
    /// the attributes a save in place needs (here: whether the original is read-only).
    #[cfg(windows)]
    #[test]
    fn checks_before_opening_refuse_what_opening_would() {
        const READ_ONLY: u32 = 0x1; // FILE_ATTRIBUTE_READONLY
        let dir = TempDir::new("before-open");
        let registry = FileRegistry::default();
        let path = dir.file("report.pdf", "original");
        let locked = dir.file("locked.pdf", "original");
        let attributes = platform::read_file_attributes(&locked).unwrap();
        platform::write_file_attributes(&locked, attributes | READ_ONLY).unwrap();
        let register =
            |path: &Path| FileId::parse(&added(registry.register(path).unwrap()).id).unwrap();
        let (id, locked_id) = (register(&path), register(&locked));
        for allow_cloud_recall in [false, true] {
            let writable = registry.check_before_open(id, allow_cloud_recall).unwrap();
            assert!(!platform::attributes_indicate_read_only(writable));
            let read_only = registry
                .check_before_open(locked_id, allow_cloud_recall)
                .unwrap();
            assert!(platform::attributes_indicate_read_only(read_only));
        }
        // So that the folder can be removed afterwards.
        platform::write_file_attributes(&locked, platform::without_read_only(attributes)).unwrap();

        fs::write(&path, "changed").unwrap();
        assert_eq!(
            registry.check_before_open(id, false),
            Err(AppError::FileChanged)
        );
        fs::remove_file(&path).unwrap();
        assert_eq!(
            registry.check_before_open(id, false),
            Err(AppError::FileMissing)
        );
        let unknown = FileId::random().unwrap();
        assert_eq!(
            registry.check_before_open(unknown, false),
            Err(AppError::UnknownFile)
        );
    }

    #[test]
    fn checking_a_file_does_not_change_its_access_time() {
        let dir = TempDir::new("atime");
        let path = dir.file("notes.txt", "contents");
        let past = SystemTime::now() - Duration::from_secs(10 * 24 * 3600);
        let times = fs::FileTimes::new().set_accessed(past);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(times)
            .unwrap();
        let before = fs::metadata(&path).unwrap().accessed().unwrap();

        let registry = FileRegistry::default();
        let id = FileId::parse(&added(registry.register(&path).unwrap()).id).unwrap();
        registry.verify(id).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().accessed().unwrap(), before);
    }

    #[test]
    fn a_same_size_rewrite_that_restores_the_modified_time_is_detected() {
        let dir = TempDir::new("rewrite");
        let path = dir.file("contract.docx", "version-1");
        let registry = FileRegistry::default();
        let id = FileId::parse(&added(registry.register(&path).unwrap()).id).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();

        std::thread::sleep(Duration::from_millis(20));
        fs::write(&path, "version-2").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 9);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        assert_eq!(registry.verify(id), Err(AppError::FileChanged));
    }

    #[test]
    fn re_adding_a_changed_or_moved_file_refreshes_its_entry() {
        let dir = TempDir::new("refresh");
        let registry = FileRegistry::default();
        let path = dir.file("draft.docx", "one");
        let first = added(registry.register(&path).unwrap());
        let id = FileId::parse(&first.id).unwrap();

        fs::write(&path, "one more").unwrap();
        assert_eq!(registry.check(id), Ok(FileCheckStatus::Changed));
        let Registration::Refreshed(refreshed) = registry.register(&path).unwrap() else {
            panic!("expected a refreshed entry");
        };
        assert_eq!(refreshed.id, first.id, "the file keeps its id");
        assert_eq!(refreshed.size_bytes, 8);
        assert_eq!(registry.check(id), Ok(FileCheckStatus::Unchanged));

        let moved = dir.0.join("final.docx");
        fs::rename(&path, &moved).unwrap();
        assert_eq!(registry.check(id), Ok(FileCheckStatus::Missing));
        let Registration::Refreshed(at_new_place) = registry.register(&moved).unwrap() else {
            panic!("expected a refreshed entry");
        };
        assert_eq!(at_new_place.name, "final.docx");
        assert_eq!(registry.check(id), Ok(FileCheckStatus::Unchanged));
        assert_eq!(registry.list().len(), 1);
    }
}
