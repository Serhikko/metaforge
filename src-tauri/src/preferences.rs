//! Settings MetaForge keeps between launches (PLAN M6). The webview runs in incognito mode and forgets its
//! own storage on every launch, so the theme is kept here, in a small file in MetaForge's data folder.

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::error::AppError;

/// Largest preferences file read; the real one is a few dozen bytes.
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// Dark is the default (ADR-006).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// What the frontend reads with `get_preferences`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Preferences {
    pub theme: Theme,
}

/// The preferences file. A missing, unreadable or damaged file gives the defaults; a change is written
/// to a temporary file beside it first and then moved over it, so a crash never leaves half a file.
pub struct PreferencesStore {
    path: PathBuf,
    writing: Mutex<()>,
}

impl PreferencesStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            writing: Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.writing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn get(&self) -> Preferences {
        let _writing = self.lock();
        self.read()
    }

    fn read(&self) -> Preferences {
        let Ok(file) = fs::File::open(&self.path) else {
            return Preferences::default();
        };
        let mut text = String::new();
        if file
            .take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .is_err()
            || text.len() as u64 > MAX_FILE_BYTES
        {
            return Preferences::default();
        }
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn set_theme(&self, theme: Theme) -> Result<(), AppError> {
        let _writing = self.lock();
        let mut preferences = self.read();
        preferences.theme = theme;
        self.write(&preferences)
    }

    fn write(&self, preferences: &Preferences) -> Result<(), AppError> {
        let failed = |_| AppError::SaveFailed("the setting could not be kept".to_owned());
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder).map_err(failed)?;
        }
        let text = serde_json::to_string(preferences).map_err(|_| AppError::Internal)?;
        let temporary = self.path.with_extension("json.tmp");
        let written = fs::File::create(&temporary)
            .and_then(|mut file| {
                file.write_all(text.as_bytes())?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&temporary, &self.path));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written.map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_theme_is_kept_and_a_damaged_file_gives_the_default() {
        let dir =
            std::env::temp_dir().join(format!("metaforge-preferences-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = PreferencesStore::new(dir.join("preferences.json"));
        assert_eq!(store.get(), Preferences::default());
        assert_eq!(store.get().theme, Theme::Dark);

        store.set_theme(Theme::Light).unwrap();
        assert_eq!(store.get().theme, Theme::Light);
        let again = PreferencesStore::new(dir.join("preferences.json"));
        assert_eq!(again.get().theme, Theme::Light);
        assert_eq!(
            fs::read_to_string(dir.join("preferences.json")).unwrap(),
            r#"{"theme":"light"}"#
        );
        assert!(!dir.join("preferences.json.tmp").exists());

        fs::write(dir.join("preferences.json"), b"{\"theme\":\"purple\"}").unwrap();
        assert_eq!(store.get(), Preferences::default());
        fs::write(dir.join("preferences.json"), vec![b' '; 70 * 1024]).unwrap();
        assert_eq!(store.get(), Preferences::default());
        // A field it does not know is ignored, not a reason to forget the theme.
        fs::write(
            dir.join("preferences.json"),
            br#"{"theme":"light","other":1}"#,
        )
        .unwrap();
        assert_eq!(store.get().theme, Theme::Light);
        let _ = fs::remove_dir_all(&dir);
    }
}
