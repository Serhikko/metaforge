//! Temporary output files: staging beside the target, the crash journal that lets the next start find and
//! delete leftovers, disk-space pre-checks, the verification gate and error mapping (T5, F2, F4, E5, W9).
//!
//! A staged file lives in the same folder as the document so the final move is atomic. That folder is the
//! user's, so MetaForge may never delete "anything that looks like a temp file" there. Instead every staged
//! file is first written down in a journal inside the app's own data folder; the start-up sweep deletes
//! exactly the journalled files, and only if they still carry the staging name MetaForge generates.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::error::AppError;
use crate::platform::{self, FolderProtection, ReplaceFailure};

/// Extra free-space headroom required beyond the estimated output file size when staging (1 MiB).
pub const DISK_HEADROOM_BYTES: u64 = 1024 * 1024;

/// Marker embedded in every MetaForge staging file name: `<hint>.metaforge.tmp.<16 hex digits>`.
pub const STAGING_MARKER: &str = ".metaforge.tmp.";

/// Suffix ExifTool appends to its own temporary file, left behind if a write is killed mid-flight (E5).
pub const EXIFTOOL_TMP_SUFFIX: &str = "_exiftool_tmp";

const JOURNAL_MAGIC: &[u8; 4] = b"MFJ1";
const JOURNAL_ENTRY_EXTENSION: &str = "entry";
/// Longest entry worth reading: the magic plus the longest path Windows allows, in UTF-16.
const MAX_JOURNAL_ENTRY_BYTES: u64 = 4 + 2 * 32_768;
/// An entry that cannot be read may be one another running copy is still writing; only old ones are discarded.
const UNREADABLE_ENTRY_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// An entry whose folder is unreachable (an unplugged drive) is kept this long for a later start to retry.
const UNREACHABLE_ENTRY_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);

/// Summary of stray temporary files deleted during a sweep.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub deleted: usize,
    pub failed: usize,
}

/// The crash journal: one small file per staged temporary file, holding that file's path.
///
/// The entry is written and flushed before the temporary file is created and removed once the file has
/// been placed or deleted, so in normal use the journal folder is empty. While a save is in progress the
/// entry is locked, which is how a second running copy of the app knows to leave it alone.
#[derive(Debug)]
pub struct StagingJournal {
    dir: PathBuf,
}

struct JournalEntry {
    path: PathBuf,
    lock: Option<File>,
}

impl JournalEntry {
    /// Makes the entry harmless and removes it: its temporary file no longer needs cleaning up.
    ///
    /// The entry is emptied while it is still locked. If deleting it then fails, or another running copy
    /// of the app looks at it in between, there is no path left in it for a sweep to act on.
    fn clear(&mut self) {
        if let Some(file) = self.lock.take() {
            let _ = file.set_len(0).and_then(|()| file.sync_all());
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl StagingJournal {
    /// Uses `dir` (created on first use) for journal entries. It must be a folder only MetaForge writes to.
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn record(&self, staged_path: &Path) -> Result<JournalEntry, AppError> {
        std::fs::create_dir_all(&self.dir).map_err(|_| journal_unavailable())?;
        for _ in 0..16 {
            let entry_path = self
                .dir
                .join(format!("{}.{JOURNAL_ENTRY_EXTENSION}", random_hex_16()?));
            let mut file = match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&entry_path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(journal_unavailable()),
            };
            // Lock before writing, so a complete entry that is not locked always belongs to a dead process.
            let written = file
                .lock()
                .and_then(|()| file.write_all(JOURNAL_MAGIC))
                .and_then(|()| file.write_all(&platform::encode_path(staged_path)))
                .and_then(|()| file.sync_all());
            if written.is_err() {
                drop(file);
                let _ = std::fs::remove_file(&entry_path);
                return Err(journal_unavailable());
            }
            return Ok(JournalEntry {
                path: entry_path,
                lock: Some(file),
            });
        }
        Err(AppError::Internal)
    }

    /// Deletes the temporary files that earlier runs journalled and never cleaned up (a crash, a power cut).
    ///
    /// Entries locked by another running copy of the app are skipped. A journalled path is deleted only if it
    /// is absolute, still has the exact staging name MetaForge generates and is a regular file; the journal
    /// can therefore never be used to delete a user's document, a folder or a link.
    pub fn sweep(&self) -> SweepReport {
        let mut report = SweepReport::default();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return report;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            let is_entry_file = entry_path.extension() == Some(OsStr::new(JOURNAL_ENTRY_EXTENSION))
                && entry.file_type().is_ok_and(|kind| kind.is_file());
            if !is_entry_file {
                continue;
            }
            let Ok(mut file) = OpenOptions::new().read(true).write(true).open(&entry_path) else {
                continue;
            };
            if file.try_lock().is_err() {
                continue; // a save is in progress in another running copy
            }
            let age = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .unwrap_or_default();
            let finished = match read_journal_entry(&mut file) {
                Some(staged_path) => {
                    remove_journalled_temp(&staged_path, &mut report)
                        || age > UNREACHABLE_ENTRY_MAX_AGE
                }
                None => age > UNREADABLE_ENTRY_MAX_AGE,
            };
            drop(file);
            if finished {
                let _ = std::fs::remove_file(&entry_path);
            }
        }
        report
    }
}

fn journal_unavailable() -> AppError {
    AppError::SaveFailed("MetaForge could not write its crash clean-up record".to_owned())
}

fn read_journal_entry(file: &mut File) -> Option<PathBuf> {
    let mut bytes = Vec::new();
    file.take(MAX_JOURNAL_ENTRY_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_JOURNAL_ENTRY_BYTES {
        return None;
    }
    let encoded = bytes.strip_prefix(JOURNAL_MAGIC.as_slice())?;
    if encoded.is_empty() {
        return None;
    }
    platform::decode_path(encoded)
}

/// Deletes one journalled temporary file and ExifTool's sibling temp. Returns `true` when nothing is left
/// to retry, so the journal entry can go.
fn remove_journalled_temp(staged: &Path, report: &mut SweepReport) -> bool {
    let has_staging_name = staged
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(is_staging_name);
    if !staged.is_absolute() || !has_staging_name {
        return true; // not something MetaForge would have written: delete nothing, drop the entry
    }
    let Some(parent) = staged.parent() else {
        return true;
    };
    if std::fs::metadata(parent).is_err() {
        return false; // the folder or its drive is not there right now
    }
    let mut finished = true;
    let mut sibling = staged.as_os_str().to_os_string();
    sibling.push(EXIFTOOL_TMP_SUFFIX);
    for candidate in [staged.to_path_buf(), PathBuf::from(sibling)] {
        match std::fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.file_type().is_file() => {
                match std::fs::remove_file(&candidate) {
                    Ok(()) => report.deleted += 1,
                    Err(_) => {
                        report.failed += 1;
                        finished = false;
                    }
                }
            }
            // A folder or link now has that name: it is not the file that was journalled.
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                report.failed += 1;
                finished = false;
            }
        }
    }
    finished
}

/// True only for the exact name pattern [`StagedFile::create_in`] generates:
/// 1 to 32 ASCII letters, digits, `-` or `_`, then the marker, then exactly 16 lowercase hex digits.
pub fn is_staging_name(name: &str) -> bool {
    let Some((hint, token)) = name.split_once(STAGING_MARKER) else {
        return false;
    };
    let hint_ok = (1..=32).contains(&hint.len())
        && hint
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    let token_ok = token.len() == 16
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    hint_ok && token_ok
}

/// Deletes leftover staging files and ExifTool temporaries in folders that belong to MetaForge alone
/// (its private working folders under the app data directory). Never recurses and never follows links.
/// Must not be pointed at a folder that holds user files: there, only [`StagingJournal::sweep`] may delete.
pub fn sweep_private_dirs(dirs: &[&Path]) -> SweepReport {
    let mut report = SweepReport::default();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !(is_private_temp_name(name) || name.ends_with(EXIFTOOL_TMP_SUFFIX)) {
                continue;
            }
            match std::fs::remove_file(entry.path()) {
                Ok(()) => report.deleted += 1,
                Err(_) => report.failed += 1,
            }
        }
    }
    report
}

/// Keeps MetaForge's private working folders out of the start-up sweep of every copy of the app started
/// while it lives (see [`claim_private_dirs`]). Hold it until the app exits.
#[derive(Debug)]
pub struct PrivateDirsClaim {
    _lock: Option<File>,
}

/// How long a starting copy waits for another that is sweeping, before it goes on without a claim.
const CLAIM_WAIT: Duration = Duration::from_secs(1);

/// Sweeps `dirs` with [`sweep_private_dirs`] only when no other running copy of the app holds `lock_path`,
/// then holds it too, shared, until the claim is dropped. Every running copy holds it, so a copy started
/// later never sweeps files a running one may be working on. Nothing is swept when the lock file cannot be
/// opened, because then nothing can tell whether another copy is running.
pub fn claim_private_dirs(lock_path: &Path, dirs: &[&Path]) -> (PrivateDirsClaim, SweepReport) {
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let opened = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path);
    let Ok(file) = opened else {
        return (PrivateDirsClaim { _lock: None }, SweepReport::default());
    };
    let mut report = SweepReport::default();
    if file.try_lock().is_ok() {
        // No other copy is running, so whatever is in these folders was left behind.
        report = sweep_private_dirs(dirs);
        let _ = file.unlock();
    }
    let held = lock_shared_within(&file, CLAIM_WAIT);
    let claim = PrivateDirsClaim {
        _lock: held.then_some(file),
    };
    (claim, report)
}

/// Takes a shared lock on `file`, waiting up to `wait` while another copy holds it alone (it is sweeping).
fn lock_shared_within(file: &File, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        match file.try_lock_shared() {
            Ok(()) => return true,
            Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return false,
        }
    }
}

/// A temporary file in one of MetaForge's private folders (never a user's folder), such as the copy of a
/// document that a bundled tool reads, or the output it writes.
///
/// Its name follows the staging pattern, so [`sweep_private_dirs`] removes it at the next start if MetaForge
/// stops before dropping it. Dropping it deletes the file.
pub struct PrivateTempFile {
    path: PathBuf,
    name: String,
}

impl PrivateTempFile {
    /// Creates a new, empty file in `dir` with `create_new` (never opening an existing file) and returns
    /// it with a handle open for writing.
    pub fn create(dir: &Path, name_hint: &str) -> Result<(Self, File), AppError> {
        Self::create_with_extension(dir, name_hint, None)
    }

    /// Like [`Self::create`], with the name ending in `.extension` when that is a plain extension (1 to 8
    /// ASCII letters and digits; anything else is left out), so a tool that reads the extension as a hint
    /// to the file's type sees the document's own.
    pub fn create_with_extension(
        dir: &Path,
        name_hint: &str,
        extension: Option<&str>,
    ) -> Result<(Self, File), AppError> {
        let stem = sanitize_hint(name_hint);
        let suffix = extension
            .filter(|extension| is_plain_extension(extension))
            .map(|extension| format!(".{}", extension.to_ascii_lowercase()))
            .unwrap_or_default();
        for _ in 0..16 {
            let name = format!("{stem}{STAGING_MARKER}{}{suffix}", random_hex_16()?);
            let path = dir.join(&name);
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((Self { path, name }, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(map_place_error(error, &path)),
            }
        }
        Err(AppError::Internal)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file name alone: plain ASCII, so it can be passed to a tool whose working folder is `dir`
    /// without the folder (which contains the Windows user name) ever appearing in its arguments or messages.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for PrivateTempFile {
    fn drop(&mut self) {
        // A file still held open elsewhere stays until the next start-up sweep.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A temporary output file staged in the target's folder and recorded in the crash journal.
///
/// It owns the handle the output is written through. Dropping it deletes the file, so a failed or
/// cancelled operation leaves nothing behind; the only way to keep the bytes is to pass verification and
/// commit the resulting [`VerifiedStagedFile`].
pub struct StagedFile {
    path: PathBuf,
    writer: Option<File>,
    entry: JournalEntry,
    journal: Arc<StagingJournal>,
    armed: bool,
}

impl StagedFile {
    /// Checks free space on `dir`'s volume, journals the new name, then creates the file with `create_new`
    /// (never overwriting or following an existing file).
    pub fn create_in(
        journal: &Arc<StagingJournal>,
        dir: &Path,
        name_hint: &str,
        estimated_bytes: u64,
    ) -> Result<Self, AppError> {
        check_free_space(dir, estimated_bytes)?;
        let stem = sanitize_hint(name_hint);
        for _ in 0..16 {
            let candidate = dir.join(format!("{stem}{STAGING_MARKER}{}", random_hex_16()?));
            // Journal first: if the app dies between the two steps, the entry points at a file that was
            // never created, which the sweep handles; the other order could leave an unknown temp file.
            let mut entry = journal.record(&candidate)?;
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    return Ok(Self {
                        path: candidate,
                        writer: Some(file),
                        entry,
                        journal: Arc::clone(journal),
                        armed: true,
                    });
                }
                Err(error) => {
                    entry.clear();
                    if error.kind() == io::ErrorKind::AlreadyExists {
                        continue;
                    }
                    return Err(map_place_error(error, &candidate));
                }
            }
        }
        Err(AppError::Internal)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The handle to write the output through. An error after [`Self::close_writer`].
    pub fn writer(&mut self) -> Result<&mut File, AppError> {
        self.writer.as_mut().ok_or(AppError::Internal)
    }

    /// Flushes the output to disk and closes the handle. An external tool that needs to open the staged
    /// file itself (ExifTool) is started after this.
    pub fn close_writer(&mut self) -> Result<(), AppError> {
        if let Some(file) = self.writer.take() {
            file.sync_all()
                .map_err(|error| map_place_error(error, &self.path))?;
        }
        Ok(())
    }

    /// Closes the output and runs the engine's integrity check on it (F2). Only a file that passes becomes
    /// a [`VerifiedStagedFile`], the sole type the commit step accepts; a file that fails is deleted here.
    pub fn verify_with<F, E>(mut self, verifier: F) -> Result<VerifiedStagedFile, AppError>
    where
        F: FnOnce(&Path) -> Result<(), E>,
    {
        self.close_writer()?;
        verifier(&self.path).map_err(|_| AppError::VerificationFailed)?;
        Ok(VerifiedStagedFile(self))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.writer = None; // close our own handle before deleting
        match std::fs::remove_file(&self.path) {
            Ok(()) => self.entry.clear(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.entry.clear(),
            // Still on disk (a scanner may hold it): the journal entry stays, so the next start removes it.
            Err(_) => {}
        }
    }
}

/// A staged file whose content passed the engine's verification. Dropping it deletes the file.
pub struct VerifiedStagedFile(StagedFile);

impl VerifiedStagedFile {
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    pub(crate) fn journal(&self) -> &Arc<StagingJournal> {
        &self.0.journal
    }

    /// Forces the staged bytes to disk before the file is moved into place. The writer already did this
    /// for bytes written through it; an external tool that rewrote the file did not.
    pub(crate) fn flush_to_disk(&self) -> io::Result<()> {
        OpenOptions::new()
            .write(true)
            .open(&self.0.path)?
            .sync_all()
    }

    /// The file has been moved to its final name: stop tracking it.
    pub(crate) fn mark_placed(mut self) {
        self.0.armed = false;
        self.0.entry.clear();
    }

    /// Leaves the file where it is under its staging name, on purpose, because it is the only remaining
    /// copy of the document. Returns its path. Its journal entry is emptied before it is deleted, so the
    /// start-up sweep cannot be led to this file even if the entry itself could not be removed.
    pub(crate) fn keep_in_place(mut self) -> PathBuf {
        self.0.armed = false;
        self.0.entry.clear();
        self.0.path.clone()
    }
}

/// Ensures the volume containing `dir` has enough free space for `estimated_bytes` plus headroom (T5).
pub fn check_free_space(dir: &Path, estimated_bytes: u64) -> Result<(), AppError> {
    let required = estimated_bytes.saturating_add(DISK_HEADROOM_BYTES);
    match platform::available_disk_space(dir) {
        Ok(available) if available < required => Err(AppError::InsufficientDiskSpace),
        Ok(_) => Ok(()),
        // Some virtual and network volumes cannot answer; the write itself then reports a full disk.
        Err(_) => Ok(()),
    }
}

/// Whether two files hold the same bytes.
pub fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    if a.metadata()?.len() != b.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (vec![0u8; 1024 * 1024], vec![0u8; 1024 * 1024]);
    loop {
        let read = a.read(&mut left)?;
        if read == 0 {
            return Ok(b.read(&mut right[..1])? == 0);
        }
        b.read_exact(&mut right[..read])?;
        if left[..read] != right[..read] {
            return Ok(false);
        }
    }
}

/// Short, path-free description of an I/O failure for a user-facing message.
pub fn describe_io_error(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("system error {code}"),
        None => error.kind().to_string(),
    }
}

/// Turns a failure to create, move or replace a file at `target` into a user-facing error.
///
/// Windows reports several different causes as plain "access denied", so that case looks at the evidence:
/// another program holding the file open, or a folder that Controlled Folder Access protects while that
/// feature is not known to be off. Anything else stays a plain access error instead of a guess (W9).
pub fn map_place_error(error: io::Error, target: &Path) -> AppError {
    if platform::classify_replace_error(&error) == ReplaceFailure::Busy {
        return AppError::FileInUse;
    }
    match error.kind() {
        // Windows refuses to replace a file that any other program has open, and reports that as
        // "access denied" rather than as a sharing problem; both ways of being open are looked for.
        io::ErrorKind::PermissionDenied => decide_denied(
            platform::is_in_use(target) || platform::is_open_elsewhere(target),
            platform::is_protected_user_folder(target),
            platform::controlled_folder_access(),
        ),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            AppError::InsufficientDiskSpace
        }
        io::ErrorKind::NotFound => AppError::SaveFailed(
            if folder_is_there(target) {
                "a file needed for the save is no longer there"
            } else {
                "the folder is no longer available"
            }
            .to_owned(),
        ),
        _ => AppError::SaveFailed(describe_io_error(&error)),
    }
}

/// Whether the folder a save targets still exists; `target` is a file in that folder.
fn folder_is_there(target: &Path) -> bool {
    target.parent().is_some_and(Path::is_dir)
}

/// The decision table behind an "access denied" while saving.
pub(crate) fn decide_denied(
    in_use: bool,
    in_protected_folder: bool,
    protection: FolderProtection,
) -> AppError {
    if in_use {
        AppError::FileInUse
    } else if in_protected_folder && protection != FolderProtection::Off {
        AppError::ProtectedFolderDenied
    } else {
        AppError::AccessDenied
    }
}

/// A name [`PrivateTempFile`] generates: a staging name, which may end in a document's extension
/// ([`PrivateTempFile::create_with_extension`]). Only for MetaForge's private folders: beside a user's
/// documents only the exact staging name counts ([`is_staging_name`]).
pub fn is_private_temp_name(name: &str) -> bool {
    is_staging_name(name)
        || name
            .rsplit_once('.')
            .is_some_and(|(stem, extension)| is_plain_extension(extension) && is_staging_name(stem))
}

/// 1 to 8 ASCII letters and digits.
fn is_plain_extension(extension: &str) -> bool {
    (1..=8).contains(&extension.len()) && extension.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn sanitize_hint(hint: &str) -> String {
    let cleaned: String = hint
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "file".to_owned()
    } else {
        cleaned
    }
}

fn random_hex_16() -> Result<String, AppError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|_| AppError::Internal)?;
    let mut out = String::with_capacity(16);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "metaforge-staging-{label}-{}",
                random_hex_16().unwrap()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn journal(&self) -> Arc<StagingJournal> {
            Arc::new(StagingJournal::open(self.0.join("journal")))
        }

        fn docs(&self) -> PathBuf {
            let docs = self.0.join("docs");
            fs::create_dir_all(&docs).unwrap();
            docs
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entry_count(journal: &StagingJournal) -> usize {
        fs::read_dir(journal.dir()).map_or(0, |entries| entries.count())
    }

    /// Writes a journal entry the way a process that then died would have left it: complete and unlocked.
    fn orphan_entry(journal: &StagingJournal, staged: &Path) {
        let mut entry = journal.record(staged).unwrap();
        entry.lock = None;
    }

    #[test]
    fn only_the_exact_generated_name_counts_as_a_staging_file() {
        assert!(is_staging_name("report.metaforge.tmp.0123456789abcdef"));
        assert!(is_staging_name("a-b_c.metaforge.tmp.ffffffffffffffff"));
        for not_ours in [
            "report.docx",
            "metaforge.tmp",
            "photo.jpg_exiftool_tmp",
            "report.metaforge.tmp.0123456789abcde", // 15 digits
            "report.metaforge.tmp.0123456789abcdef0", // 17 digits
            "report.metaforge.tmp.0123456789ABCDEF", // upper case
            "report.metaforge.tmp.0123456789abcdeg", // not hex
            ".metaforge.tmp.0123456789abcdef",      // empty hint
            "my report.metaforge.tmp.0123456789abcdef", // a space is never generated
            "thesis.metaforge.tmp.0123456789abcdef.docx",
            "notes about .metaforge.tmp. files.txt",
        ] {
            assert!(!is_staging_name(not_ours), "{not_ours}");
        }
    }

    #[test]
    fn private_temp_names_may_end_in_an_extension() {
        for ours in [
            "report.metaforge.tmp.0123456789abcdef",
            "media-input.metaforge.tmp.0123456789abcdef.jpg",
            "media-input.metaforge.tmp.0123456789abcdef.jpeg2000",
        ] {
            assert!(is_private_temp_name(ours), "{ours}");
        }
        for not_ours in [
            "media-input.metaforge.tmp.0123456789abcdef.",
            "media-input.metaforge.tmp.0123456789abcdef.jpeg20000",
            "media-input.metaforge.tmp.0123456789abcdef.j-g",
            "media-input.metaforge.tmp.0123456789abcdef.tar.gz",
            "media-input.metaforge.tmp.0123456789abcde.jpg",
            "photo.jpg",
        ] {
            assert!(!is_private_temp_name(not_ours), "{not_ours}");
        }
        let dir =
            std::env::temp_dir().join(format!("metaforge-private-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (file, _) =
            PrivateTempFile::create_with_extension(&dir, "media-input", Some("JPG")).unwrap();
        assert!(file.name().ends_with(".jpg"), "{}", file.name());
        assert!(is_private_temp_name(file.name()));
        let (plain, _) =
            PrivateTempFile::create_with_extension(&dir, "x", Some("../evil")).unwrap();
        assert!(is_staging_name(plain.name()), "{}", plain.name());
        std::mem::forget(file);
        std::mem::forget(plain);
        assert_eq!(sweep_private_dirs(&[dir.as_path()]).deleted, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitizes_staging_hint() {
        assert_eq!(sanitize_hint("my report (final).docx"), "myreportfinaldocx");
        assert_eq!(sanitize_hint("..."), "file");
        assert_eq!(sanitize_hint(&"x".repeat(80)).len(), 32);
    }

    #[test]
    fn access_denied_is_explained_only_as_far_as_the_evidence_goes() {
        use FolderProtection::{Off, On, Unknown};
        let table = [
            // (in use, protected folder, protection) -> expected
            (true, true, On, AppError::FileInUse),
            (true, false, Off, AppError::FileInUse),
            (false, true, On, AppError::ProtectedFolderDenied),
            (false, true, Unknown, AppError::ProtectedFolderDenied),
            (false, true, Off, AppError::AccessDenied),
            (false, false, On, AppError::AccessDenied),
            (false, false, Unknown, AppError::AccessDenied),
            (false, false, Off, AppError::AccessDenied),
        ];
        for (in_use, protected, protection, expected) in table {
            assert_eq!(
                decide_denied(in_use, protected, protection),
                expected,
                "in_use={in_use} protected={protected} protection={protection:?}"
            );
        }
    }

    #[test]
    fn place_errors_map_to_save_side_messages() {
        let somewhere = Path::new("nowhere-in-particular");
        #[cfg(windows)]
        {
            assert_eq!(
                map_place_error(io::Error::from_raw_os_error(32), somewhere),
                AppError::FileInUse
            );
            assert_eq!(
                map_place_error(io::Error::from_raw_os_error(112), somewhere),
                AppError::InsufficientDiskSpace
            );
            assert_eq!(
                map_place_error(io::Error::from_raw_os_error(1177), somewhere),
                AppError::SaveFailed("system error 1177".to_owned())
            );
        }
        let message = map_place_error(io::Error::other("C:\\secret\\path"), somewhere).to_string();
        assert!(
            message.starts_with("The file could not be saved"),
            "{message}"
        );
        assert!(!message.contains("secret"));
        assert!(!message.contains("could not be read"));
    }

    #[test]
    fn a_staged_file_is_journalled_while_it_exists_and_forgotten_when_dropped() {
        let dir = TestDir::new("lifecycle");
        let journal = dir.journal();
        let mut staged = StagedFile::create_in(&journal, &dir.docs(), "essay", 3).unwrap();
        let path = staged.path().to_path_buf();
        assert!(is_staging_name(path.file_name().unwrap().to_str().unwrap()));
        assert_eq!(entry_count(&journal), 1);
        staged.writer().unwrap().write_all(b"NEW").unwrap();

        // A sweep while the save is in progress must leave the file alone: its entry is locked.
        assert_eq!(journal.sweep(), SweepReport::default());
        assert!(path.exists());

        drop(staged);
        assert!(!path.exists());
        assert_eq!(entry_count(&journal), 0);
    }

    #[test]
    fn failed_verification_deletes_the_staged_file_and_its_journal_entry() {
        let dir = TestDir::new("verify");
        let journal = dir.journal();
        let mut staged = StagedFile::create_in(&journal, &dir.docs(), "essay", 3).unwrap();
        staged.writer().unwrap().write_all(b"BAD").unwrap();
        let path = staged.path().to_path_buf();
        let result = staged.verify_with(|_| Err::<(), &str>("corrupt"));
        assert!(matches!(result, Err(AppError::VerificationFailed)));
        assert!(!path.exists());
        assert_eq!(entry_count(&journal), 0);
    }

    #[test]
    fn the_sweep_deletes_journalled_orphans_and_nothing_else() {
        let dir = TestDir::new("sweep");
        let journal = dir.journal();
        let docs = dir.docs();

        // An orphan left by a crashed run, with ExifTool's own temp beside it.
        let orphan = docs.join("essay.metaforge.tmp.0123456789abcdef");
        let exiftool_temp = docs.join("essay.metaforge.tmp.0123456789abcdef_exiftool_tmp");
        fs::write(&orphan, b"half-written").unwrap();
        fs::write(&exiftool_temp, b"half-written").unwrap();
        orphan_entry(&journal, &orphan);

        // The user's own files, including ones whose names merely resemble temp files.
        let lookalike = docs.join("notes about .metaforge.tmp. files.txt");
        let unjournalled = docs.join("other.metaforge.tmp.fedcba9876543210");
        let camera_file = docs.join("photo.jpg_exiftool_tmp");
        let document = docs.join("thesis.docx");
        for path in [&lookalike, &unjournalled, &camera_file, &document] {
            fs::write(path, b"user data").unwrap();
        }
        // A forged or damaged entry naming a user's document must never get it deleted.
        orphan_entry(&journal, &document);
        orphan_entry(&journal, &lookalike);
        // A folder that took a journalled name is not the journalled file.
        let folder = docs.join("album.metaforge.tmp.00000000000000aa");
        fs::create_dir(&folder).unwrap();
        orphan_entry(&journal, &folder);

        let report = journal.sweep();
        assert_eq!(
            report,
            SweepReport {
                deleted: 2,
                failed: 0
            }
        );
        assert!(!orphan.exists());
        assert!(!exiftool_temp.exists());
        for kept in [&lookalike, &unjournalled, &camera_file, &document, &folder] {
            assert!(kept.exists(), "{} must survive the sweep", kept.display());
        }
        assert_eq!(entry_count(&journal), 0, "handled entries are removed");
        assert_eq!(journal.sweep(), SweepReport::default());
    }

    #[test]
    fn half_written_entries_and_unreachable_folders_are_left_for_later() {
        let dir = TestDir::new("later");
        let journal = dir.journal();
        fs::create_dir_all(journal.dir()).unwrap();

        // Another running copy has created its entry but not written it yet.
        fs::write(journal.dir().join("0000000000000001.entry"), b"").unwrap();
        // The drive that holds this orphan is not connected right now.
        let unplugged = dir
            .0
            .join("unplugged-drive")
            .join("clip.metaforge.tmp.0123456789abcdef");
        orphan_entry(&journal, &unplugged);
        // Files that are not journal entries at all are ignored.
        fs::write(journal.dir().join("readme.txt"), b"not an entry").unwrap();

        assert_eq!(journal.sweep(), SweepReport::default());
        assert_eq!(entry_count(&journal), 3);
    }

    #[test]
    fn private_folder_sweep_matches_only_temp_names() {
        let dir = TestDir::new("private");
        let docs = dir.docs();
        let ours = docs.join("out.metaforge.tmp.0123456789abcdef");
        let exiftool = docs.join("photo.jpg_exiftool_tmp");
        let other = docs.join("config.json");
        for path in [&ours, &exiftool, &other] {
            fs::write(path, b"x").unwrap();
        }
        let report = sweep_private_dirs(&[docs.as_path()]);
        assert_eq!(
            report,
            SweepReport {
                deleted: 2,
                failed: 0
            }
        );
        assert!(other.exists());
    }

    /// Each claim stands for one running copy of the app. A copy sweeps the private folder only when no
    /// other is running, so it never deletes the working files of a job another copy is running.
    #[test]
    fn a_running_copy_keeps_its_private_folder_from_the_next_ones_sweep() {
        let dir = TestDir::new("claim");
        let tmp = dir.docs();
        let lock = dir.0.join("tmp.lock");
        let mut serial = 0_u64;
        let mut working_file = || {
            serial += 1;
            let path = tmp.join(format!("pdf-input{STAGING_MARKER}{serial:016x}"));
            fs::write(&path, b"copy of a document").unwrap();
            path
        };
        let claim = || claim_private_dirs(&lock, &[tmp.as_path()]);
        let swept = |deleted| SweepReport { deleted, failed: 0 };

        // The first copy to start finds no other running, so what is in the folder was left behind.
        let left_behind = working_file();
        let (first, report) = claim();
        assert_eq!(report, swept(1));
        assert!(!left_behind.exists());

        // While it runs, a copy started later sweeps nothing...
        let in_use = working_file();
        let (second, report) = claim();
        assert_eq!(report, swept(0));
        // ...nor does a third once the first has ended, because the second is still running.
        drop(first);
        let (third, report) = claim();
        assert_eq!(report, swept(0));
        assert!(in_use.exists());

        // Once none is running, the next start sweeps.
        drop((second, third));
        let (fourth, report) = claim();
        assert_eq!(report, swept(1));
        assert!(!in_use.exists());
        drop(fourth);
    }

    #[test]
    fn a_missing_file_is_not_reported_as_a_missing_folder() {
        let dir = TestDir::new("notfound");
        let not_found = || io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(
            map_place_error(not_found(), &dir.docs().join("gone.docx")),
            AppError::SaveFailed("a file needed for the save is no longer there".to_owned())
        );
        assert_eq!(
            map_place_error(not_found(), &dir.0.join("no-such-folder").join("doc.docx")),
            AppError::SaveFailed("the folder is no longer available".to_owned())
        );

        // Staging in a folder that has gone while its parent is still there: it is the folder that is
        // missing, and nothing is left in the journal for a save that never started.
        let journal = dir.journal();
        let gone = dir.docs().join("project");
        let result = StagedFile::create_in(&journal, &gone, "doc", 10);
        assert_eq!(
            result.err(),
            Some(AppError::SaveFailed(
                "the folder is no longer available".to_owned()
            ))
        );
        assert_eq!(entry_count(&journal), 0);
    }

    #[cfg(windows)]
    #[test]
    fn access_denied_on_a_file_another_program_has_open_is_reported_as_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = TestDir::new("open-elsewhere");
        let target = dir.docs().join("report.docx");
        fs::write(&target, b"content").unwrap();
        let denied = || io::Error::from_raw_os_error(5);

        // A viewer that shares everything still stops Windows from replacing the file.
        let viewer = OpenOptions::new()
            .read(true)
            .share_mode(0x7)
            .open(&target)
            .unwrap();
        assert!(!platform::is_in_use(&target));
        assert!(platform::is_open_elsewhere(&target));
        assert_eq!(map_place_error(denied(), &target), AppError::FileInUse);

        drop(viewer);
        assert!(!platform::is_open_elsewhere(&target));
        assert_eq!(map_place_error(denied(), &target), AppError::AccessDenied);
        assert_eq!(fs::read(&target).unwrap(), b"content");
    }

    #[cfg(windows)]
    #[test]
    fn a_kept_file_is_safe_from_the_sweep_even_if_its_entry_could_not_be_deleted() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = TestDir::new("kept");
        let journal = dir.journal();
        let mut staged = StagedFile::create_in(&journal, &dir.docs(), "doc", 7).unwrap();
        staged.writer().unwrap().write_all(b"CLEANED").unwrap();
        let verified = staged.verify_with(|_| Ok::<(), ()>(())).unwrap();
        let entry_path = fs::read_dir(journal.dir())
            .unwrap()
            .flatten()
            .next()
            .unwrap()
            .path();

        // Something (a scanner, a backup tool) has the entry open and does not allow it to be deleted.
        let holder = OpenOptions::new()
            .read(true)
            .share_mode(0x3)
            .open(&entry_path)
            .unwrap();
        let kept = verified.keep_in_place();
        drop(holder);

        assert!(entry_path.exists(), "the entry could not be deleted");
        assert_eq!(
            fs::metadata(&entry_path).unwrap().len(),
            0,
            "but it no longer names the kept file"
        );
        assert_eq!(journal.sweep(), SweepReport::default());
        assert_eq!(fs::read(&kept).unwrap(), b"CLEANED");
    }
}
