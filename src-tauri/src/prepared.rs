//! Two-phase saves (PLAN M6, F3): a change is written and checked in MetaForge's private folder, shown to
//! the user as a list of the values it changes, and only then saved where the user chooses, through the
//! safe-replace pipeline (ADR-004, ADR-009).
//!
//! An engine's preparation returns a [`CheckedChange`]: the checked output in the private folder (never
//! beside the original, where a sync program could upload it while the user looks at the list), what the
//! checks found, the list of changed values, and the original as it was read. [`PreparedSaves`] holds one
//! such change at a time under a random token; [`commit_checked`] saves it.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;

use crate::error::AppError;
use crate::platform::Snapshot;
use crate::registry::{FileId, FileRegistry};
use crate::safety::replace::{
    ReplaceOutcome, SaveError, SaveMode, TargetOsTimestamps, commit_staged_file,
};
use crate::safety::staging::{
    PrivateTempFile, StagedFile, StagingJournal, map_place_error, same_contents,
};

/// Most rows a diff lists; the others are counted in [`SaveDiff::omitted`].
pub const MAX_DIFF_ROWS: usize = 500;
/// Most characters of a value a diff row shows; a longer value is cut and ends with `...`.
pub const MAX_DIFF_VALUE_CHARS: usize = 2_000;

/// One value a change alters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffRow {
    /// Where the value is kept ("Document information", "EXIF (IFD0)", "Core properties"...).
    pub section: String,
    pub name: String,
    /// `None`: the value was not there before (added).
    pub before: Option<String>,
    /// `None`: the change removes it.
    pub after: Option<String>,
}

/// What a prepared change alters, for the user to look at before saving.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveDiff {
    pub rows: Vec<DiffRow>,
    /// Changed values beyond the [`MAX_DIFF_ROWS`] listed.
    pub omitted: usize,
    /// Values the change keeps as they were (not listed).
    pub unchanged: usize,
}

/// One value a file holds, for comparing it before and after a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffValue {
    pub section: String,
    pub name: String,
    pub value: String,
}

impl DiffValue {
    pub fn new(
        section: impl Into<String>,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            section: section.into(),
            name: name.into(),
            value: value.into(),
        }
    }
}

impl SaveDiff {
    /// Compares the values a file holds before and after a change. Values are matched by section and
    /// name, the first of several with the same section and name with the first, and so on. Rows come in
    /// the order of `before`, then the values only `after` has.
    pub fn compare(before: &[DiffValue], after: &[DiffValue]) -> Self {
        let before = keyed(before);
        let after = keyed(after);
        let before_index = index(&before);
        let after_index = index(&after);

        let mut diff = Self::default();
        let mut push = |section: &str, name: &str, old: Option<&str>, new: Option<&str>| {
            if diff.rows.len() >= MAX_DIFF_ROWS {
                diff.omitted += 1;
                return;
            }
            diff.rows.push(DiffRow {
                section: section.to_owned(),
                name: name.to_owned(),
                before: old.map(shown),
                after: new.map(shown),
            });
        };
        let mut unchanged = 0;
        for (key, occurrence, old) in &before {
            match after_index.get(&(*key, *occurrence)).copied() {
                Some(new) if new == *old => unchanged += 1,
                new => push(key.0, key.1, Some(old), new),
            }
        }
        for (key, occurrence, new) in &after {
            if !before_index.contains_key(&(*key, *occurrence)) {
                push(key.0, key.1, None, Some(new));
            }
        }
        diff.unchanged = unchanged;
        diff
    }
}

/// A value's section and name.
type Key<'a> = (&'a str, &'a str);
/// Values by key, each with how many values of the same key came before it.
type Keyed<'a> = Vec<(Key<'a>, usize, &'a str)>;

/// Counted and looked up through hash maps, so a file with many values of one name (a crafted XMP packet
/// can hold 100,000 authors) is compared in linear time.
fn keyed(values: &[DiffValue]) -> Keyed<'_> {
    let mut seen: HashMap<Key, usize> = HashMap::new();
    values
        .iter()
        .map(|value| {
            let key = (value.section.as_str(), value.name.as_str());
            let count = seen.entry(key).or_insert(0);
            let occurrence = *count;
            *count += 1;
            (key, occurrence, value.value.as_str())
        })
        .collect()
}

/// Each value by its key and how many values of the same key came before it.
fn index<'a>(list: &Keyed<'a>) -> HashMap<(Key<'a>, usize), &'a str> {
    list.iter()
        .map(|(key, occurrence, value)| ((*key, *occurrence), *value))
        .collect()
}

/// `value` as a diff shows it: at most [`MAX_DIFF_VALUE_CHARS`] characters.
fn shown(value: &str) -> String {
    match value.char_indices().nth(MAX_DIFF_VALUE_CHARS) {
        Some((end, _)) => format!("{}...", &value[..end]),
        None => value.to_owned(),
    }
}

/// A change an engine wrote and checked in the private folder, with what saving it needs.
pub struct CheckedChange {
    /// The file the change was made from.
    pub id: FileId,
    /// The original as it was read for the change: the commit refuses if it no longer matches.
    pub original: PathBuf,
    pub snapshot: Snapshot,
    /// The changed file, checked.
    pub output: PrivateTempFile,
    /// What the checks found, as sentences for the user.
    pub notes: Vec<String>,
    /// The values the change alters.
    pub diff: SaveDiff,
}

/// Saves a checked change: its output is copied into a staged file in the folder the save goes to (beside
/// the original, or the Save As destination's folder, so a save from a write-protected card or share to
/// somewhere else needs nothing of the original's folder), compared byte for byte and committed by the
/// safe-replace pipeline, which checks the original again first. The outcome's warnings end with the
/// change's notes. After a save in place, or a failed save that touched the original, the registry takes
/// the file as the save left it. `cancel` stops the copy, up to the commit itself; the output stays in the
/// private folder either way.
pub fn commit_checked(
    change: &CheckedChange,
    journal: &Arc<StagingJournal>,
    registry: &FileRegistry,
    mode: SaveMode,
    final_os_times: TargetOsTimestamps,
    cancel: &AtomicBool,
) -> Result<ReplaceOutcome, SaveError> {
    let named = match &mode {
        SaveMode::CopyToPath(destination) => destination.as_path(),
        SaveMode::Copy { .. } | SaveMode::OverwriteInPlace { .. } => change.original.as_path(),
    };
    let folder = named.parent().ok_or(AppError::Internal)?.to_path_buf();
    let hint = named
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("file")
        .to_owned();
    let output_len = fs::metadata(change.output.path())
        .map_err(AppError::private)?
        .len();
    let mut staged = StagedFile::create_in(journal, &folder, &hint, output_len)?;
    {
        let staged_path = staged.path().to_path_buf();
        let writer = staged.writer()?;
        let mut source = File::open(change.output.path()).map_err(AppError::private)?;
        copy_unless_cancelled(&mut source, writer, cancel, AppError::private, |error| {
            staged_write_error(error, &staged_path)
        })?;
    }
    let reference = change.output.path().to_path_buf();
    let verified_staged =
        staged.verify_with(|staged_path| match same_contents(staged_path, &reference) {
            Ok(true) => Ok(()),
            _ => Err(()),
        })?;

    // The last moment a cancel can stop the save: from here on it is committed or rolled back.
    stop_if_cancelled(cancel)?;
    let is_in_place = matches!(mode, SaveMode::OverwriteInPlace { .. });
    match commit_staged_file(
        verified_staged,
        &change.original,
        change.snapshot,
        mode,
        final_os_times,
    ) {
        Ok(mut outcome) => {
            if is_in_place && let Some(placed) = outcome.placed {
                let _ = registry.refresh_after_save(change.id, placed);
            }
            outcome.warnings.extend(change.notes.iter().cloned());
            Ok(outcome)
        }
        Err(failure) => {
            if let Some(original_after) = failure.original_after {
                let _ = registry.refresh_after_save(change.id, original_after);
            }
            Err(failure)
        }
    }
}

/// [`AppError::SaveCancelled`] once `cancel` is set.
pub(crate) fn stop_if_cancelled(cancel: &AtomicBool) -> Result<(), AppError> {
    if cancel.load(Ordering::Relaxed) {
        Err(AppError::SaveCancelled)
    } else {
        Ok(())
    }
}

/// Copies what `reader` yields into `writer`, as `io::copy` does, and returns how many bytes that was.
/// Stopped with [`AppError::SaveCancelled`] as soon as `cancel` is set; a failure to read or to write is
/// told by `read_error` or `write_error`, as the file it happened on calls for.
pub(crate) fn copy_unless_cancelled(
    reader: &mut impl Read,
    writer: &mut impl Write,
    cancel: &AtomicBool,
    read_error: impl Fn(io::Error) -> AppError,
    write_error: impl Fn(io::Error) -> AppError,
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
        writer.write_all(&buffer[..read]).map_err(&write_error)?;
        copied += read as u64;
    }
}

/// A failure to write the staged copy of a checked change: a save-side error (a full drive says so), never
/// one about reading the user's file.
fn staged_write_error(error: io::Error, staged: &Path) -> AppError {
    map_place_error(error, staged)
}

/// MetaForge's private folder (`sidecar/tmp` in its data folder), where the Office engine prepares its
/// changes (the PDF and media engines know it through their services).
pub struct PrivateFolder(pub PathBuf);

/// Which engine prepared a change, for the Save As dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Pdf,
    Media,
    Office,
}

/// What a preparation returns to the frontend.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedSave {
    /// Names the prepared change for `commit_prepared` and `discard_prepared`.
    pub token: String,
    pub diff: SaveDiff,
    /// What the checks found, as sentences for the user.
    pub notes: Vec<String>,
    pub original_bytes: u64,
    pub prepared_bytes: u64,
}

/// The one prepared change waiting for the user. A newer preparation replaces it, and a replaced,
/// discarded or saved change's file is deleted at once.
#[derive(Default)]
pub struct PreparedSaves {
    held: Mutex<Option<Held>>,
}

/// A prepared change and the token that names it.
pub struct Held {
    pub token: String,
    pub kind: ChangeKind,
    pub change: CheckedChange,
}

impl PreparedSaves {
    fn lock(&self) -> MutexGuard<'_, Option<Held>> {
        // Each update replaces the whole slot, so a panic cannot leave it half-updated.
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Holds `change` under a new token, in place of any change held before.
    pub fn hold(&self, kind: ChangeKind, change: CheckedChange) -> Result<PreparedSave, AppError> {
        let prepared_bytes = fs::metadata(change.output.path())
            .map_err(AppError::private)?
            .len();
        let token = new_token()?;
        let save = PreparedSave {
            token: token.clone(),
            diff: change.diff.clone(),
            notes: change.notes.clone(),
            original_bytes: change.snapshot.size,
            prepared_bytes,
        };
        let previous = self.lock().replace(Held {
            token,
            kind,
            change,
        });
        drop(previous);
        Ok(save)
    }

    /// Takes out the change `token` names, for saving it. [`AppError::PreparedChangeGone`] when no held
    /// change has that token.
    pub fn take(&self, token: &str) -> Result<Held, AppError> {
        let mut held = self.lock();
        if held.as_ref().is_some_and(|held| held.token == token) {
            held.take().ok_or(AppError::PreparedChangeGone)
        } else {
            Err(AppError::PreparedChangeGone)
        }
    }

    /// Holds again a change whose save did not happen and may be tried again, unless another change was
    /// prepared in the meantime (the older one is then deleted).
    pub fn restore(&self, held: Held) {
        let mut slot = self.lock();
        if slot.is_none() {
            *slot = Some(held);
        }
    }

    /// Deletes the change `token` names, if it is still held.
    pub fn discard(&self, token: &str) {
        let mut held = self.lock();
        if held.as_ref().is_some_and(|held| held.token == token) {
            *held = None;
        }
    }

    /// Whether a change is held (for tests).
    #[cfg(test)]
    pub fn is_holding(&self) -> bool {
        self.lock().is_some()
    }
}

/// 32 random lowercase hex digits.
fn new_token() -> Result<String, AppError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| AppError::Internal)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform;
    use crate::registry::Registration;
    use crate::safety::replace::SaveMode;

    fn value(section: &str, name: &str, value: &str) -> DiffValue {
        DiffValue::new(section, name, value)
    }

    fn row(section: &str, name: &str, before: Option<&str>, after: Option<&str>) -> DiffRow {
        DiffRow {
            section: section.to_owned(),
            name: name.to_owned(),
            before: before.map(str::to_owned),
            after: after.map(str::to_owned),
        }
    }

    #[test]
    fn a_diff_lists_what_changed_and_counts_what_did_not() {
        let before = [
            value("Document information", "Title", "Report"),
            value("Document information", "Author", "Alex Mercer"),
            value("Document information", "Producer", "Writer 1.0"),
            value("XMP", "dc:creator", "Alex Mercer"),
        ];
        let after = [
            value("Document information", "Title", "Report"),
            value("Document information", "Producer", "Writer 2.0"),
            value("Document information", "Subject", "Lakes"),
        ];
        let diff = SaveDiff::compare(&before, &after);
        assert_eq!(
            diff.rows,
            vec![
                row("Document information", "Author", Some("Alex Mercer"), None),
                row(
                    "Document information",
                    "Producer",
                    Some("Writer 1.0"),
                    Some("Writer 2.0")
                ),
                row("XMP", "dc:creator", Some("Alex Mercer"), None),
                row("Document information", "Subject", None, Some("Lakes")),
            ]
        );
        assert_eq!(diff.unchanged, 1);
        assert_eq!(diff.omitted, 0);
    }

    #[test]
    fn values_with_one_name_are_matched_in_order() {
        let before = [
            value("IPTC", "Keywords", "lake"),
            value("IPTC", "Keywords", "holiday"),
            value("IPTC", "Keywords", "Alex"),
        ];
        let after = [
            value("IPTC", "Keywords", "lake"),
            value("IPTC", "Keywords", "summer"),
        ];
        let diff = SaveDiff::compare(&before, &after);
        assert_eq!(
            diff.rows,
            vec![
                row("IPTC", "Keywords", Some("holiday"), Some("summer")),
                row("IPTC", "Keywords", Some("Alex"), None),
            ]
        );
        assert_eq!(diff.unchanged, 1);
    }

    #[test]
    fn long_diffs_and_long_values_are_cut() {
        let before: Vec<DiffValue> = (0..MAX_DIFF_ROWS + 7)
            .map(|n| value("XMP", &format!("p{n}"), "x"))
            .collect();
        let diff = SaveDiff::compare(&before, &[]);
        assert_eq!(diff.rows.len(), MAX_DIFF_ROWS);
        assert_eq!(diff.omitted, 7);

        let long = "\u{e9}".repeat(MAX_DIFF_VALUE_CHARS + 1);
        let diff = SaveDiff::compare(&[value("XMP", "dc:title", &long)], &[]);
        let shown = diff.rows[0].before.as_deref().unwrap();
        assert_eq!(shown.chars().count(), MAX_DIFF_VALUE_CHARS + 3);
        assert!(shown.ends_with("..."));
        let exact = "a".repeat(MAX_DIFF_VALUE_CHARS);
        let diff = SaveDiff::compare(&[value("XMP", "dc:title", &exact)], &[]);
        assert_eq!(diff.rows[0].before.as_deref(), Some(exact.as_str()));
    }

    /// A scratch folder with a registered original, a journal and a private folder.
    struct Scratch {
        root: PathBuf,
        registry: FileRegistry,
        journal: Arc<StagingJournal>,
        id: FileId,
        original: PathBuf,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("metaforge-prepared-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("docs")).unwrap();
            fs::create_dir_all(root.join("private")).unwrap();
            let original = root.join("docs").join("notes.txt");
            fs::write(&original, b"the original").unwrap();
            let registry = FileRegistry::default();
            let Registration::Added(summary) = registry.register(&original).unwrap() else {
                panic!("expected a new registration");
            };
            let id = FileId::parse(&summary.id).unwrap();
            let journal = Arc::new(StagingJournal::open(root.join("journal")));
            Self {
                root,
                registry,
                journal,
                id,
                original,
            }
        }

        fn change(&self, bytes: &[u8]) -> CheckedChange {
            let (output, mut file) =
                PrivateTempFile::create(&self.root.join("private"), "change").unwrap();
            file.write_all(bytes).unwrap();
            drop(file);
            let (original, snapshot) = self.registry.lookup(self.id).unwrap();
            CheckedChange {
                id: self.id,
                original,
                snapshot,
                output,
                notes: vec!["A note.".to_owned()],
                diff: SaveDiff::compare(&[value("Text", "Line", "old")], &[]),
            }
        }

        fn private_files(&self) -> usize {
            fs::read_dir(self.root.join("private")).unwrap().count()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn a_prepared_change_is_held_until_it_is_saved_discarded_or_replaced() {
        let scratch = Scratch::new("held");
        let saves = PreparedSaves::default();
        let first = saves
            .hold(ChangeKind::Pdf, scratch.change(b"first"))
            .unwrap();
        assert_eq!(first.token.len(), 32);
        assert!(
            first
                .token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(first.notes, vec!["A note.".to_owned()]);
        assert_eq!(first.original_bytes, 12);
        assert_eq!(first.prepared_bytes, 5);
        assert_eq!(first.diff.rows.len(), 1);
        assert_eq!(scratch.private_files(), 1);

        // A newer preparation replaces the first, whose file is deleted.
        let second = saves
            .hold(ChangeKind::Media, scratch.change(b"second"))
            .unwrap();
        assert_ne!(first.token, second.token);
        assert_eq!(scratch.private_files(), 1);
        assert_eq!(
            saves.take(&first.token).err(),
            Some(AppError::PreparedChangeGone)
        );
        saves.discard(&first.token);
        assert!(saves.is_holding());

        // Taken out for a save and put back, it can be taken again; once taken it is gone.
        let held = saves.take(&second.token).unwrap();
        assert_eq!(held.kind, ChangeKind::Media);
        assert!(!saves.is_holding());
        assert_eq!(
            saves.take(&second.token).err(),
            Some(AppError::PreparedChangeGone)
        );
        saves.restore(held);
        let held = saves.take(&second.token).unwrap();
        // A change prepared while another was being saved is not replaced by the older one.
        let third = saves
            .hold(ChangeKind::Office, scratch.change(b"third"))
            .unwrap();
        saves.restore(held);
        assert_eq!(scratch.private_files(), 1);
        assert_eq!(saves.take(&third.token).unwrap().kind, ChangeKind::Office);
        assert_eq!(scratch.private_files(), 0);

        let fourth = saves
            .hold(ChangeKind::Pdf, scratch.change(b"fourth"))
            .unwrap();
        saves.discard(&fourth.token);
        assert!(!saves.is_holding());
        assert_eq!(scratch.private_files(), 0);
    }

    #[test]
    fn a_checked_change_is_saved_as_it_was_prepared() {
        let scratch = Scratch::new("commit");
        let change = scratch.change(b"the changed file");
        let never = AtomicBool::new(false);
        let outcome = commit_checked(
            &change,
            &scratch.journal,
            &scratch.registry,
            SaveMode::Copy {
                suffix: "_clean".to_owned(),
            },
            TargetOsTimestamps::default(),
            &never,
        )
        .unwrap();
        assert_eq!(fs::read(&outcome.output_path).unwrap(), b"the changed file");
        assert_eq!(outcome.output_path.file_name().unwrap(), "notes_clean.txt");
        assert_eq!(outcome.warnings.last().map(String::as_str), Some("A note."));
        assert_eq!(fs::read(&scratch.original).unwrap(), b"the original");
        // The prepared file stays until the change is let go.
        assert!(change.output.path().is_file());

        // In place: the registry takes the saved file.
        let outcome = commit_checked(
            &change,
            &scratch.journal,
            &scratch.registry,
            SaveMode::OverwriteInPlace {
                confirmed_irreversible: true,
                allow_readonly: false,
                remove_other_streams: false,
            },
            TargetOsTimestamps::default(),
            &never,
        )
        .unwrap();
        assert_eq!(outcome.output_path, scratch.original);
        assert_eq!(fs::read(&scratch.original).unwrap(), b"the changed file");
        assert!(scratch.registry.verify(scratch.id).is_ok());
        let docs = fs::read_dir(scratch.root.join("docs")).unwrap().count();
        assert_eq!(docs, 2, "the original and the first copy, nothing staged");
    }

    #[test]
    fn a_change_is_not_saved_over_an_original_that_changed_or_when_cancelled() {
        let scratch = Scratch::new("stale");
        let change = scratch.change(b"the changed file");
        let copy = || SaveMode::Copy {
            suffix: "_clean".to_owned(),
        };
        let cancelled = commit_checked(
            &change,
            &scratch.journal,
            &scratch.registry,
            copy(),
            TargetOsTimestamps::default(),
            &AtomicBool::new(true),
        );
        assert_eq!(
            cancelled.err().map(|e| e.error),
            Some(AppError::SaveCancelled)
        );

        fs::write(&scratch.original, b"edited elsewhere").unwrap();
        let changed = commit_checked(
            &change,
            &scratch.journal,
            &scratch.registry,
            copy(),
            TargetOsTimestamps::default(),
            &AtomicBool::new(false),
        );
        assert_eq!(changed.err().map(|e| e.error), Some(AppError::FileChanged));
        let names: Vec<String> = fs::read_dir(scratch.root.join("docs"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["notes.txt".to_owned()]);
        assert!(platform::snapshot(&scratch.original).is_ok());
    }

    #[test]
    fn many_values_with_one_name_are_compared_in_linear_time() {
        // A crafted XMP packet can hold 100,000 authors; compared pair by pair, these took minutes.
        let many: Vec<DiffValue> = (0..100_000)
            .map(|n| value("XMP (document)", "Author", &format!("Name {n}")))
            .collect();
        let started = std::time::Instant::now();
        let removed = SaveDiff::compare(&many, &[]);
        let unchanged = SaveDiff::compare(&many, &many);
        let elapsed = started.elapsed();
        assert_eq!(removed.rows.len(), MAX_DIFF_ROWS);
        assert_eq!(removed.omitted, 100_000 - MAX_DIFF_ROWS);
        assert_eq!(removed.rows[1].before.as_deref(), Some("Name 1"));
        assert!(unchanged.rows.is_empty());
        assert_eq!(unchanged.unchanged, 100_000);
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "took {elapsed:?}"
        );
    }

    #[test]
    fn a_full_drive_while_staging_is_told_as_a_full_drive() {
        struct FullDrive;
        impl Write for FullDrive {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from(io::ErrorKind::StorageFull))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let staged = Path::new("staged.tmp");
        let error = copy_unless_cancelled(
            &mut &b"the changed file"[..],
            &mut FullDrive,
            &AtomicBool::new(false),
            AppError::private,
            |error| staged_write_error(error, staged),
        )
        .unwrap_err();
        assert_eq!(error, AppError::InsufficientDiskSpace);
    }

    /// Denies everyone the right to add files to a folder until dropped.
    #[cfg(windows)]
    struct NoNewFiles(PathBuf);

    #[cfg(windows)]
    impl NoNewFiles {
        fn on(folder: &Path) -> Self {
            let denied = std::process::Command::new("icacls")
                .arg(folder)
                .args(["/deny", "*S-1-1-0:(WD)"])
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(denied.success());
            Self(folder.to_path_buf())
        }
    }

    #[cfg(windows)]
    impl Drop for NoNewFiles {
        fn drop(&mut self) {
            let _ = std::process::Command::new("icacls")
                .arg(&self.0)
                .args(["/remove:d", "*S-1-1-0"])
                .stdout(std::process::Stdio::null())
                .status();
        }
    }

    #[cfg(windows)]
    #[test]
    fn save_as_needs_nothing_of_the_originals_folder() {
        let scratch = Scratch::new("save-as-elsewhere");
        let elsewhere = scratch.root.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let destination = elsewhere.join("saved.txt");
        let docs = scratch.root.join("docs");
        let locked = NoNewFiles::on(&docs);
        assert!(
            fs::write(docs.join("probe.txt"), b"x").is_err(),
            "the original's folder takes no new files"
        );
        // The folder's new permissions are written into the file's own security record too, which moves
        // its change time: the file is added again as it now is.
        let registry = FileRegistry::default();
        let Registration::Added(summary) = registry.register(&scratch.original).unwrap() else {
            panic!("expected a new registration");
        };
        let id = FileId::parse(&summary.id).unwrap();
        let (original, snapshot) = registry.lookup(id).unwrap();
        let (output, mut file) =
            PrivateTempFile::create(&scratch.root.join("private"), "change").unwrap();
        file.write_all(b"the changed file").unwrap();
        drop(file);
        let change = CheckedChange {
            id,
            original,
            snapshot,
            output,
            notes: Vec::new(),
            diff: SaveDiff::default(),
        };

        let outcome = commit_checked(
            &change,
            &scratch.journal,
            &registry,
            SaveMode::CopyToPath(destination.clone()),
            TargetOsTimestamps::default(),
            &AtomicBool::new(false),
        );
        drop(locked);
        assert_eq!(outcome.unwrap().output_path, destination);
        assert_eq!(fs::read(&destination).unwrap(), b"the changed file");
        let names = |folder: &Path| -> Vec<String> {
            fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(names(&elsewhere), vec!["saved.txt".to_owned()]);
        assert_eq!(names(&docs), vec!["notes.txt".to_owned()]);
    }
}
