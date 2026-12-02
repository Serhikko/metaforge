//! Turns paths that arrived from native sources (drag-drop, Rust-owned dialog) into registry entries.

use std::path::PathBuf;

use serde::Serialize;

use crate::error::AppError;
use crate::registry::{FileRegistry, FileSummary, Registration, display_name};

/// Files accepted from a single drop or dialog selection; the rest are reported, not silently dropped.
pub const MAX_FILES_PER_BATCH: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedFile {
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddFilesResult {
    pub added: Vec<FileSummary>,
    pub already_present: Vec<FileSummary>,
    /// Files that were already listed but had been edited or moved; their entries now match the disk.
    pub refreshed: Vec<FileSummary>,
    pub rejected: Vec<RejectedFile>,
}

impl AddFilesResult {
    /// The whole batch failed (for example a panic inside registration).
    pub fn failed(error: &AppError) -> Self {
        Self {
            rejected: vec![RejectedFile {
                name: "Added files".into(),
                reason: error.to_string(),
            }],
            ..Self::default()
        }
    }
}

pub fn ingest_paths(registry: &FileRegistry, paths: &[PathBuf]) -> AddFilesResult {
    let mut result = AddFilesResult::default();
    for path in paths.iter().take(MAX_FILES_PER_BATCH) {
        match registry.register(path) {
            Ok(Registration::Added(summary)) => result.added.push(summary),
            Ok(Registration::AlreadyPresent(summary)) => result.already_present.push(summary),
            Ok(Registration::Refreshed(summary)) => result.refreshed.push(summary),
            Err(error) => result.rejected.push(RejectedFile {
                name: display_name(path),
                reason: error.to_string(),
            }),
        }
    }
    if paths.len() > MAX_FILES_PER_BATCH {
        result.rejected.push(RejectedFile {
            name: format!("{} more files", paths.len() - MAX_FILES_PER_BATCH),
            reason: format!("At most {MAX_FILES_PER_BATCH} files can be added at once. Add the rest in another batch."),
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_rejections_by_name_without_paths() {
        let dir = std::env::temp_dir().join("metaforge-ingest-missing-dir-that-does-not-exist");
        let registry = FileRegistry::default();
        let result = ingest_paths(&registry, &[dir.join("secret-folder").join("missing.docx")]);
        assert!(result.added.is_empty());
        assert_eq!(result.rejected.len(), 1);
        assert_eq!(result.rejected[0].name, "missing.docx");
        assert!(!result.rejected[0].reason.contains("secret-folder"));
    }

    #[test]
    fn caps_the_batch_size_and_says_so() {
        let registry = FileRegistry::default();
        let paths: Vec<PathBuf> = (0..MAX_FILES_PER_BATCH + 3)
            .map(|i| PathBuf::from(format!("Z:\\missing\\{i}.txt")))
            .collect();
        let result = ingest_paths(&registry, &paths);
        assert_eq!(result.rejected.len(), MAX_FILES_PER_BATCH + 1);
        assert_eq!(
            result.rejected.last().map(|r| r.name.as_str()),
            Some("3 more files")
        );
    }
}
