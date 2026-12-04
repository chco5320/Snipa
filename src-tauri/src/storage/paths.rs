//! Where Snipa keeps its files. Everything lives under one data root:
//! `%APPDATA%\Snipa` in production, or `SNIPA_DATA_DIR` when set (tests, E2E runs).

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    root: PathBuf,
}

impl Paths {
    /// Resolve the data root and create the folder tree.
    pub fn resolve() -> anyhow::Result<Self> {
        let root = match std::env::var_os("SNIPA_DATA_DIR") {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => dirs::config_dir()
                .ok_or_else(|| anyhow::anyhow!("no %APPDATA% folder"))?
                .join("Snipa"),
        };
        Self::at(&root)
    }

    pub fn at(root: &Path) -> anyhow::Result<Self> {
        let paths = Self { root: root.to_path_buf() };
        for dir in [paths.root.clone(), paths.protocols(), paths.snips(), paths.captures(), paths.clips(), paths.logs()] {
            std::fs::create_dir_all(&dir)?;
        }
        Ok(paths)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    /// Non-secret settings JSON.
    pub fn settings(&self) -> PathBuf {
        self.root.join("settings.json")
    }
    pub fn database(&self) -> PathBuf {
        self.root.join("snipa.db")
    }
    /// Human-editable Markdown protocols (PRD §9.4).
    pub fn protocols(&self) -> PathBuf {
        self.root.join("protocols")
    }
    /// Root of every image / clip the app stores. The `snipamedia` URI scheme serves only this folder.
    pub fn media(&self) -> PathBuf {
        self.root.join("media")
    }
    pub fn snips(&self) -> PathBuf {
        self.media().join("snips")
    }
    pub fn captures(&self) -> PathBuf {
        self.media().join("captures")
    }
    pub fn clips(&self) -> PathBuf {
        self.media().join("clips")
    }
    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Default classic auto-save folder: `Pictures\Screenshots`.
    pub fn default_screenshots_dir() -> PathBuf {
        dirs::picture_dir().unwrap_or_else(|| PathBuf::from(".")).join("Screenshots")
    }

    /// Default Send-To file folder: `Documents\Snipa`.
    pub fn default_export_dir() -> PathBuf {
        dirs::document_dir().unwrap_or_else(|| PathBuf::from(".")).join("Snipa")
    }

    /// A fresh unique file path such as `<dir>/20261203-141502-123-<suffix>.<ext>`.
    pub fn unique_file(dir: &Path, suffix: &str, ext: &str) -> PathBuf {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
        let id = &uuid::Uuid::new_v4().simple().to_string()[..6];
        dir.join(format!("{stamp}-{suffix}-{id}.{ext}"))
    }

    /// Is `path` inside the media folder? (Guards the media URI scheme and file deletion.)
    pub fn is_media_path(&self, path: &Path) -> bool {
        match (path.canonicalize(), self.media().canonicalize()) {
            (Ok(p), Ok(m)) => p.starts_with(m),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_tree_and_guards_media() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path()).unwrap();
        assert!(paths.protocols().is_dir() && paths.snips().is_dir() && paths.clips().is_dir());
        let inside = Paths::unique_file(&paths.snips(), "snip", "png");
        std::fs::write(&inside, b"x").unwrap();
        assert!(paths.is_media_path(&inside));
        let outside = tmp.path().join("settings.json");
        std::fs::write(&outside, b"{}").unwrap();
        assert!(!paths.is_media_path(&outside));
        assert!(!paths.is_media_path(&paths.snips().join("..").join("..").join("settings.json")));
    }
}
