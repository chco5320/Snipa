//! Non-secret settings as JSON (`<data>/settings.json`). Secrets are never written here: API
//! keys and webhook URLs go to `storage::vault`.

use std::path::{Path, PathBuf};

use parking_lot::RwLock;

use crate::ipc::Settings;

pub struct SettingsStore {
    path: PathBuf,
    current: RwLock<Settings>,
}

impl SettingsStore {
    /// Load (tolerating missing files, missing fields and corrupt JSON, which fall back to defaults).
    pub fn load(path: &Path) -> Self {
        let mut settings = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
            .unwrap_or_default();
        settings.sanitize();
        Self { path: path.to_path_buf(), current: RwLock::new(settings) }
    }

    pub fn get(&self) -> Settings {
        self.current.read().clone()
    }

    /// Replace, sanitize and persist atomically (write to a temp file, then rename). Returns the
    /// sanitized settings that are now current.
    pub fn set(&self, mut settings: Settings) -> anyhow::Result<Settings> {
        settings.sanitize();
        let json = serde_json::to_string_pretty(&settings)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &self.path)?;
        *self.current.write() = settings.clone();
        Ok(settings)
    }

    /// Read-modify-write helper.
    pub fn update(&self, f: impl FnOnce(&mut Settings)) -> anyhow::Result<Settings> {
        let mut settings = self.get();
        f(&mut settings);
        self.set(settings)
    }
}
