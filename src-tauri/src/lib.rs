//! Snipa: AI-native Windows 11 snipping tool. See `docs/ARCHITECTURE.md` for the module map.
//!
//! Module ownership (PRD §12): `win32::capture` + `imaging` + `recording` (WS-1),
//! `win32::overlay` + `win32::hotkeys` (WS-2), `inference` + `storage::vault` (WS-3),
//! `storage::{db,protocols}` + `win32::ocr` + `mcp` (WS-4). `app` is the Tauri glue that wires
//! them to the React UI in `src/` (WS-5, WS-6). Nothing outside `app` depends on Tauri.

pub mod app;
pub mod imaging;
pub mod inference;
pub mod ipc;
pub mod mcp;
pub mod recording;
pub mod storage;
pub mod win32;

pub use app::run;
