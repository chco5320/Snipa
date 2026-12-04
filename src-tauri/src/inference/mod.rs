//! Inference router (PRD §9, §7.2): one streaming trait, four providers, parallel dispatch with
//! cancellation, the sliding vision window, and recording adaptation. Owner: WS-3.
//!
//! No Tauri here. Secrets come from a [`KeySource`] (production: `storage::vault`), so tests can
//! inject keys and point providers at local mock servers through `Endpoints`.

use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures::Stream;
pub use tokio_util::sync::CancellationToken;

use crate::ipc::{PrivacySettings, ProviderId, ProviderStatus, ProvidersSettings};
use crate::recording::Recording;

pub mod claude;
pub mod cli_bridge;
pub mod gemini;
pub mod openai_compat;

/// Shipped default model ids. They are only defaults: every id is a user-editable string in
/// Settings (PRD §9.2). WS-3 keeps these current.
pub mod defaults {
    pub const GEMINI_FAST: &str = "gemini-flash-lite-latest";
    pub const GEMINI_SMART: &str = "gemini-flash-latest";
    pub const CLAUDE_FAST: &str = "claude-haiku-5-5";
    pub const CLAUDE_SMART: &str = "claude-opus-5-5";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    User,
    Assistant,
}

/// One attachment on a user turn.
#[derive(Debug, Clone, PartialEq)]
pub enum Media {
    Image { mime: String, data: Arc<Vec<u8>> },
    Video { mime: String, data: Arc<Vec<u8>>, duration_ms: u32 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatTurn {
    pub role: ChatRole,
    pub text: String,
    pub media: Vec<Media>,
}

impl ChatTurn {
    pub fn user(text: impl Into<String>, media: Vec<Media>) -> Self {
        Self { role: ChatRole::User, text: text.into(), media }
    }
    pub fn assistant(text: impl Into<String>) -> Self {
        Self { role: ChatRole::Assistant, text: text.into(), media: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct InferenceRequest {
    pub model: String,
    /// The Markdown protocol, sent as the system prompt (cached on Claude).
    pub system: String,
    /// Full transcript, oldest first; the last turn is the user turn to answer.
    pub turns: Vec<ChatTurn>,
    pub max_output_tokens: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamDelta {
    Text(String),
    /// Token accounting, when the provider reports it.
    Usage { input_tokens: u64, output_tokens: u64, cached_input_tokens: u64 },
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProviderError {
    #[error("no API key is stored for this provider")]
    MissingKey,
    #[error("the provider rejected the API key")]
    Auth,
    #[error("rate limited; try again shortly")]
    RateLimited,
    #[error("Local-Only mode blocks this provider")]
    LocalOnly,
    #[error("the request was cancelled")]
    Cancelled,
    #[error("the model declined to answer: {0}")]
    Refused(String),
    #[error("HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("network error: {0}")]
    Network(String),
    #[error("{0}")]
    Other(String),
}

pub type DeltaStream = Pin<Box<dyn Stream<Item = Result<StreamDelta, ProviderError>> + Send>>;

/// PRD §9.1. The stream ends normally when the answer is complete; cancelling `cancel` ends it
/// promptly (and aborts the HTTP request / kills the CLI process) with `ProviderError::Cancelled`
/// or a clean end.
#[async_trait]
pub trait InferenceProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn supports_video(&self) -> bool;
    async fn stream(&self, req: InferenceRequest, cancel: CancellationToken) -> Result<DeltaStream, ProviderError>;
}

/// Where API keys come from. Production: `storage::vault`. Names are `ProviderId::as_str()`.
pub trait KeySource: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
}

/// Base URLs, overridable so tests can target mock servers.
#[derive(Debug, Clone, PartialEq)]
pub struct Endpoints {
    pub gemini: String,
    pub claude: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            gemini: "https://generativelanguage.googleapis.com".into(),
            claude: "https://api.anthropic.com".into(),
        }
    }
}

/// Builds providers from settings and enforces Local-Only mode. Cheap to clone.
#[derive(Clone)]
pub struct Router {
    _inner: Arc<()>,
}

impl Router {
    pub fn new(_keys: Arc<dyn KeySource>, _endpoints: Endpoints) -> Self {
        todo!("WS-3")
    }

    /// The provider for `id`, configured from `settings`. Fails with `LocalOnly` when
    /// `privacy.local_only` is on and the target is not loopback (only an OpenAI-compatible
    /// base URL on localhost / 127.0.0.1 / ::1 passes), and with `MissingKey` when a key is
    /// required but absent (the OpenAI-compatible key is optional for loopback URLs).
    pub fn provider(
        &self,
        _id: ProviderId,
        _settings: &ProvidersSettings,
        _privacy: &PrivacySettings,
    ) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
        todo!("WS-3")
    }

    /// Readiness of all four providers for the Settings UI and the model picker.
    pub fn statuses(&self, _settings: &ProvidersSettings, _privacy: &PrivacySettings) -> Vec<ProviderStatus> {
        todo!("WS-3")
    }

    /// Fire a one-token request to check the key / endpoint. Returns a short human message.
    pub async fn test(
        &self,
        _id: ProviderId,
        _settings: &ProvidersSettings,
        _privacy: &PrivacySettings,
    ) -> Result<String, ProviderError> {
        todo!("WS-3")
    }
}

/// PRD §7.2 Sliding Vision Window. Keeps media on the latest media-bearing user turn plus the
/// `recent_images` media-bearing turns before it; strips media from all older turns, appending
/// `[earlier capture omitted]` to their text so the transcript stays coherent. Text is never
/// dropped. Returns how many turns were stripped.
pub fn apply_sliding_vision_window(_turns: &mut [ChatTurn], _recent_images: u32) -> usize {
    todo!("WS-3")
}

/// PRD §6.3. Video-native providers get the MP4; image-only providers get the keyframe
/// storyboard (at most `max_frames` images). Returns the media plus manifest text to prepend
/// to the user turn (empty for video-native).
pub fn media_for_recording(_recording: &Recording, _supports_video: bool, _max_frames: usize) -> (Vec<Media>, String) {
    todo!("WS-3")
}

/// `true` for `http(s)://localhost`, `127.0.0.0/8` and `[::1]` URLs.
pub fn is_loopback_url(_url: &str) -> bool {
    todo!("WS-3")
}
