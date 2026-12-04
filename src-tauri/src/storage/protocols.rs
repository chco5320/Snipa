//! Markdown protocols (PRD §9.4): human-editable `.md` files in `<data>/protocols` with live
//! file watching and five built-in presets. Owner: WS-4.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ipc::ProtocolInfo;

/// Built-in preset file stems, default first.
pub const BUILTIN: [&str; 5] = ["fast-answer", "explain", "extract-table", "fix-error", "translate"];

/// Cheap to clone.
#[derive(Clone)]
pub struct ProtocolStore {
    _inner: Arc<()>,
}

impl ProtocolStore {
    /// Open `dir` (creating it) and write any missing built-in preset. Existing files are never
    /// overwritten, so user edits to presets survive upgrades.
    pub fn open(_dir: &Path) -> anyhow::Result<Self> {
        todo!("WS-4")
    }

    pub fn dir(&self) -> PathBuf {
        todo!("WS-4")
    }

    /// All `.md` files, built-ins first (in `BUILTIN` order) then the rest alphabetically.
    pub fn list(&self) -> Vec<ProtocolInfo> {
        todo!("WS-4")
    }

    /// Protocol text by file stem. Unknown names fall back to `fast-answer`; if even that file
    /// is gone the embedded default text is returned, so a capture can always be dispatched.
    pub fn read(&self, _name: &str) -> String {
        todo!("WS-4")
    }

    /// Create or overwrite `<name>.md`. Names are restricted to `[A-Za-z0-9 _-]{1,64}`.
    pub fn write(&self, _name: &str, _content: &str) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Delete a protocol. Deleting a built-in restores its shipped text instead.
    pub fn delete(&self, _name: &str) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Restore one built-in preset to its shipped text.
    pub fn reset_builtin(&self, _name: &str) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Watch the folder; `on_change` fires (debounced ~200 ms) after any create / edit / delete,
    /// including edits made in an external editor. The watcher lives as long as the store.
    pub fn watch(&self, _on_change: Arc<dyn Fn() + Send + Sync>) -> anyhow::Result<()> {
        todo!("WS-4")
    }
}

/// Shipped text of a built-in preset.
pub fn builtin_text(_name: &str) -> Option<&'static str> {
    todo!("WS-4")
}
