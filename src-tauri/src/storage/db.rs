//! SQLite store (`rusqlite`, bundled) for threads, turns and classic snips (PRD §2.1, §8.2).
//! Owner: WS-4.
//!
//! The database holds metadata and text; pixels live as files under `<data>/media` and rows
//! reference them by absolute path. Deleting rows returns the file paths to remove so the
//! caller (or `Db` itself, see each method) can clean the disk.

use std::path::Path;

use crate::ipc::{ClassicMode, HistoryItem, HistoryQuery, MediaRef, ProviderId, Role, Snip, Thread, Turn, TurnKind, TurnStatus};

#[derive(Debug, Clone)]
pub struct NewThread {
    pub title: String,
    pub color: String,
    pub protocol: String,
    pub provider: ProviderId,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct NewTurn {
    pub role: Role,
    pub kind: TurnKind,
    pub text: String,
    pub media: Vec<MediaRef>,
    pub clip_path: Option<String>,
    pub status: TurnStatus,
    pub model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewSnip {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub mode: ClassicMode,
    pub saved_path: Option<String>,
}

/// Thread-safe handle (`Arc<Mutex<Connection>>` inside). Cheap to clone. All methods block
/// briefly; call from `spawn_blocking` on hot async paths.
#[derive(Clone)]
pub struct Db {
    _inner: std::sync::Arc<()>,
}

impl Db {
    /// Open (creating and migrating as needed) the database file.
    pub fn open(_path: &Path) -> anyhow::Result<Self> {
        todo!("WS-4")
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        todo!("WS-4")
    }

    pub fn create_thread(&self, _thread: NewThread) -> anyhow::Result<i64> {
        todo!("WS-4")
    }

    /// Thread with all turns, oldest first. `Thread::window_id` is always `None` here (the app
    /// layer fills it in for live Windows).
    pub fn get_thread(&self, _thread_id: i64) -> anyhow::Result<Option<Thread>> {
        todo!("WS-4")
    }

    pub fn set_thread_title(&self, _thread_id: i64, _title: &str) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Record a provider / model / protocol switch mid-thread.
    pub fn set_thread_model(&self, _thread_id: i64, _provider: ProviderId, _model: &str, _protocol: &str) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Append a turn and bump the thread's `updated_at`. Returns the turn id.
    pub fn add_turn(&self, _thread_id: i64, _turn: NewTurn) -> anyhow::Result<i64> {
        todo!("WS-4")
    }

    pub fn get_turn(&self, _turn_id: i64) -> anyhow::Result<Option<Turn>> {
        todo!("WS-4")
    }

    /// Overwrite an assistant turn's text / status (called as streaming progresses and ends).
    pub fn update_turn(&self, _turn_id: i64, _text: &str, _status: TurnStatus, _error: Option<&str>) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Edit a user turn's text (Quick-Context Plan B adds the typed context to the capture turn).
    pub fn set_turn_text(&self, _turn_id: i64, _text: &str) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Delete one turn; returns media file paths it referenced.
    pub fn delete_turn(&self, _turn_id: i64) -> anyhow::Result<Vec<String>> {
        todo!("WS-4")
    }

    /// Any turn left `Pending` / `Streaming` by a crash becomes `Cancelled`. Call once at startup.
    pub fn repair_interrupted(&self) -> anyhow::Result<usize> {
        todo!("WS-4")
    }

    pub fn add_snip(&self, _snip: NewSnip) -> anyhow::Result<Snip> {
        todo!("WS-4")
    }

    pub fn get_snip(&self, _snip_id: i64) -> anyhow::Result<Option<Snip>> {
        todo!("WS-4")
    }

    pub fn last_snip(&self) -> anyhow::Result<Option<Snip>> {
        todo!("WS-4")
    }

    pub fn set_snip_ocr(&self, _snip_id: i64, _text: &str) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Record new dimensions after the editor overwrote the snip's PNG.
    pub fn set_snip_size(&self, _snip_id: i64, _width: u32, _height: u32) -> anyhow::Result<()> {
        todo!("WS-4")
    }

    /// Searchable history of threads and snips, newest first. Threads with zero turns are hidden.
    pub fn list_history(&self, _query: &HistoryQuery) -> anyhow::Result<Vec<HistoryItem>> {
        todo!("WS-4")
    }

    /// Delete a thread and its turns; returns media file paths to remove.
    pub fn delete_thread(&self, _thread_id: i64) -> anyhow::Result<Vec<String>> {
        todo!("WS-4")
    }

    /// Delete a snip row; returns its media path (the auto-saved copy in Pictures is never touched).
    pub fn delete_snip(&self, _snip_id: i64) -> anyhow::Result<Vec<String>> {
        todo!("WS-4")
    }

    /// One-click purge: delete everything except threads in `keep_threads` (live Windows).
    /// Returns media file paths to remove.
    pub fn purge(&self, _keep_threads: &[i64]) -> anyhow::Result<Vec<String>> {
        todo!("WS-4")
    }

    /// Delete history older than `days` (0 = keep forever), except `keep_threads`.
    /// Returns media file paths to remove.
    pub fn apply_retention(&self, _days: u32, _keep_threads: &[i64]) -> anyhow::Result<Vec<String>> {
        todo!("WS-4")
    }
}
