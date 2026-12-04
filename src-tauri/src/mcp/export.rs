//! Send-To targets and thread export (PRD §10.1): clipboard is handled by the app; this module
//! covers Local File, Markdown / Obsidian vault, custom webhook and Session Markdown export.
//! Owner: WS-4.

use std::path::{Path, PathBuf};

use crate::ipc::Thread;

/// One answer and the capture it belongs to.
#[derive(Debug, Clone)]
pub struct ExportPayload {
    pub title: String,
    pub question: String,
    pub answer: String,
    /// PNG of the capture, if any.
    pub image_path: Option<PathBuf>,
    pub model: String,
    /// Unix ms.
    pub created_at: i64,
}

/// Write `<dir>/<timestamp>-<slug>.md` and copy the image next to it. Returns the note path.
pub fn to_file(_payload: &ExportPayload, _dir: &Path) -> anyhow::Result<PathBuf> {
    todo!("WS-4")
}

/// Append a dated section (embedded image + answer) to the Markdown note at `note`, creating it
/// if needed. The image is copied into an `attachments` folder beside the note and embedded
/// with a relative link so it renders in Obsidian.
pub fn to_obsidian(_payload: &ExportPayload, _note: &Path) -> anyhow::Result<()> {
    todo!("WS-4")
}

/// HTTP POST to a webhook. Discord and Slack URLs get their native JSON shape (`content` /
/// `text`); anything else gets `{title, question, answer, model, created_at}`. The image is
/// attached as multipart for Discord, omitted otherwise. Refused in Local-Only mode unless the
/// URL is loopback.
pub async fn to_webhook(_payload: &ExportPayload, _url: &str, _local_only: bool) -> anyhow::Result<()> {
    todo!("WS-4")
}

/// Session Markdown Export: the full thread with embedded images, written to
/// `<dir>/<title-slug>/thread.md` (+ image files). Returns the Markdown path.
pub fn thread_to_markdown(_thread: &Thread, _dir: &Path) -> anyhow::Result<PathBuf> {
    todo!("WS-4")
}
