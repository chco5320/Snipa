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

use crate::ipc::{CliTool, ModelTier, PrivacySettings, ProviderId, ProviderStatus, ProvidersSettings};
use crate::recording::{Keyframe, Recording};

pub mod claude;
pub mod cli_bridge;
pub mod gemini;
mod http;
pub mod openai_compat;
mod sse;

/// Shipped default model ids. They are only defaults: every id is a user-editable string in
/// Settings (PRD §9.2). WS-3 keeps these current.
///
/// The Gemini ids are Google's `-latest` aliases, which Google re-points at each new Flash /
/// Flash-Lite release, so they do not rot the way a pinned `gemini-3.x-flash` id does. The
/// Claude ids are the undated aliases for the current Haiku and Opus.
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
    /// Token accounting, when the provider reports it. `input_tokens` is the whole prompt
    /// (cached part included); `cached_input_tokens` is the part of it served from a cache.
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

impl ProviderError {
    /// Worth trying again unchanged: rate limits, transport failures and server-side errors
    /// (5xx, including Anthropic's 529 `overloaded_error`).
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::RateLimited | Self::Network(_) => true,
            Self::Http { status, .. } => *status >= 500 || *status == 408,
            _ => false,
        }
    }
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


/// Status note shown next to the CLI bridge when it is ready (PRD §9.2 cold-start badge).
pub const CLI_COLD_START_NOTE: &str = "Slower start: about 1.5 to 4 s";

/// Appended to the text of turns whose pixels the sliding vision window dropped.
pub const OMITTED_CAPTURE_NOTE: &str = "[earlier capture omitted]";

/// Replaces a video on providers that only accept images (callers normally convert recordings
/// with [`media_for_recording`] first, so this is a safety net, not the usual path).
pub(crate) const VIDEO_UNSUPPORTED_NOTE: &str =
    "[A screen recording was attached, but this model accepts images only.]";

/// How long `Router::test` waits for a provider before giving up.
const TEST_TIMEOUT_API: std::time::Duration = std::time::Duration::from_secs(30);
const TEST_TIMEOUT_CLI: std::time::Duration = std::time::Duration::from_secs(90);

/// Builds providers from settings and enforces Local-Only mode. Cheap to clone.
#[derive(Clone)]
pub struct Router {
    inner: Arc<RouterInner>,
}

struct RouterInner {
    keys: Arc<dyn KeySource>,
    endpoints: Endpoints,
}

/// What `provider` would construct for an id.
enum Plan {
    Gemini { key: String },
    Claude { key: String },
    OpenAi { base_url: String, key: Option<String> },
    Cli { tool: CliTool, model: String },
}

/// Why a provider cannot be used right now. One source of truth for `provider` and `statuses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Blocked {
    LocalOnly,
    MissingKey,
    NoBaseUrl,
    CliDisabled,
    CliMissing(CliTool),
}

impl Blocked {
    fn note(self) -> String {
        match self {
            Self::LocalOnly => "Blocked by Local Only mode".into(),
            Self::MissingKey => "No API key stored".into(),
            Self::NoBaseUrl => "No base URL set".into(),
            Self::CliDisabled => "Turned off in Settings".into(),
            Self::CliMissing(tool) => format!("The {} command was not found on PATH", cli_bridge::command_name(tool)),
        }
    }

    fn into_error(self) -> ProviderError {
        match self {
            Self::LocalOnly => ProviderError::LocalOnly,
            Self::MissingKey => ProviderError::MissingKey,
            Self::NoBaseUrl => ProviderError::Other("Set a base URL for the OpenAI compatible provider".into()),
            Self::CliDisabled => ProviderError::Other("The CLI bridge is turned off in Settings".into()),
            Self::CliMissing(_) => ProviderError::Other(self.note()),
        }
    }
}

fn provider_label(id: ProviderId, settings: &ProvidersSettings) -> String {
    match id {
        ProviderId::Gemini => "Google Gemini".into(),
        ProviderId::Claude => "Anthropic Claude".into(),
        ProviderId::OpenaiCompat => "OpenAI compatible".into(),
        ProviderId::CliBridge => format!("CLI bridge ({})", cli_bridge::command_name(settings.cli_bridge.tool)),
    }
}

impl Router {
    pub fn new(keys: Arc<dyn KeySource>, endpoints: Endpoints) -> Self {
        Self { inner: Arc::new(RouterInner { keys, endpoints }) }
    }

    fn key(&self, id: ProviderId) -> Option<String> {
        self.inner.keys.get(id.as_str()).map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
    }

    fn plan(&self, id: ProviderId, settings: &ProvidersSettings, privacy: &PrivacySettings) -> Result<Plan, Blocked> {
        match id {
            ProviderId::Gemini | ProviderId::Claude => {
                if privacy.local_only {
                    return Err(Blocked::LocalOnly);
                }
                let key = self.key(id).ok_or(Blocked::MissingKey)?;
                Ok(if id == ProviderId::Gemini { Plan::Gemini { key } } else { Plan::Claude { key } })
            }
            ProviderId::OpenaiCompat => {
                let base_url = settings.openai_compat.base_url.trim().to_string();
                if base_url.is_empty() {
                    return Err(Blocked::NoBaseUrl);
                }
                let loopback = is_loopback_url(&base_url);
                if privacy.local_only && !loopback {
                    return Err(Blocked::LocalOnly);
                }
                let key = self.key(id);
                if key.is_none() && !loopback {
                    return Err(Blocked::MissingKey);
                }
                Ok(Plan::OpenAi { base_url, key })
            }
            ProviderId::CliBridge => {
                // The CLI talks to its vendor's cloud, so Local-Only blocks it like any API.
                if privacy.local_only {
                    return Err(Blocked::LocalOnly);
                }
                let bridge = &settings.cli_bridge;
                if !bridge.enabled {
                    return Err(Blocked::CliDisabled);
                }
                if !cli_bridge::available(bridge.tool) {
                    return Err(Blocked::CliMissing(bridge.tool));
                }
                Ok(Plan::Cli { tool: bridge.tool, model: bridge.model.trim().to_string() })
            }
        }
    }

    /// The provider for `id`, configured from `settings`. Fails with `LocalOnly` when
    /// `privacy.local_only` is on and the target is not loopback (only an OpenAI-compatible
    /// base URL on localhost / 127.0.0.1 / ::1 passes), and with `MissingKey` when a key is
    /// required but absent (the OpenAI-compatible key is optional for loopback URLs).
    pub fn provider(
        &self,
        id: ProviderId,
        settings: &ProvidersSettings,
        privacy: &PrivacySettings,
    ) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
        match self.plan(id, settings, privacy).map_err(Blocked::into_error)? {
            Plan::Gemini { key } => gemini::new(key, self.inner.endpoints.gemini.clone()),
            Plan::Claude { key } => claude::new(key, self.inner.endpoints.claude.clone()),
            Plan::OpenAi { base_url, key } => openai_compat::new(base_url, key),
            Plan::Cli { tool, model } => cli_bridge::new(tool, model),
        }
    }

    /// Readiness of all four providers for the Settings UI and the model picker.
    pub fn statuses(&self, settings: &ProvidersSettings, privacy: &PrivacySettings) -> Vec<ProviderStatus> {
        ProviderId::ALL
            .iter()
            .map(|&id| {
                let plan = self.plan(id, settings, privacy);
                let note = match &plan {
                    Err(blocked) => Some(blocked.note()),
                    Ok(Plan::Cli { .. }) => Some(CLI_COLD_START_NOTE.to_string()),
                    Ok(_) => None,
                };
                ProviderStatus {
                    id,
                    label: provider_label(id, settings),
                    has_key: id != ProviderId::CliBridge && self.key(id).is_some(),
                    ready: plan.is_ok(),
                    supports_video: id == ProviderId::Gemini,
                    note,
                }
            })
            .collect()
    }

    /// Fire a one-token request to check the key / endpoint. Returns a short human message.
    pub async fn test(
        &self,
        id: ProviderId,
        settings: &ProvidersSettings,
        privacy: &PrivacySettings,
    ) -> Result<String, ProviderError> {
        let provider = self.provider(id, settings, privacy)?;
        let mut model = settings.model(id, settings.default_tier);
        if model.trim().is_empty() {
            let other = if settings.default_tier == ModelTier::Fast { ModelTier::Smart } else { ModelTier::Fast };
            model = settings.model(id, other);
        }
        let model = model.trim().to_string();
        if model.is_empty() && id != ProviderId::CliBridge {
            return Err(ProviderError::Other("Set a model name for this provider first".into()));
        }
        let request = InferenceRequest {
            model: model.clone(),
            system: "Reply with the single word: ok".into(),
            turns: vec![ChatTurn::user("ping", Vec::new())],
            max_output_tokens: 16,
        };
        let limit = if id == ProviderId::CliBridge { TEST_TIMEOUT_CLI } else { TEST_TIMEOUT_API };
        let cancel = CancellationToken::new();
        // Dropping this future (or timing out) must not leave the request running.
        let _stop = cancel.clone().drop_guard();
        let started = std::time::Instant::now();
        let round_trip = async {
            use futures::StreamExt;
            let mut stream = provider.stream(request, cancel.clone()).await?;
            while let Some(item) = stream.next().await {
                item?;
            }
            Ok::<(), ProviderError>(())
        };
        match tokio::time::timeout(limit, round_trip).await {
            Ok(result) => result?,
            Err(_) => return Err(ProviderError::Network(format!("no answer within {} s", limit.as_secs()))),
        }
        let ms = started.elapsed().as_millis();
        let label = provider_label(id, settings);
        Ok(if model.is_empty() {
            format!("{label} answered in {ms} ms")
        } else {
            format!("{label} answered in {ms} ms ({model})")
        })
    }

    /// Open the connection (TCP, TLS, HTTP/2) to `id`'s endpoint ahead of the first capture, so
    /// the first real request skips the handshake (PRD §11.1 first-token budget). Sends no
    /// key, no prompt and no pixels; does nothing for providers that are not ready, are blocked
    /// by Local-Only mode, or are the CLI bridge. Safe to call often.
    pub async fn prewarm(&self, id: ProviderId, settings: &ProvidersSettings, privacy: &PrivacySettings) {
        let url = match self.plan(id, settings, privacy) {
            Ok(Plan::Gemini { .. }) => self.inner.endpoints.gemini.clone(),
            Ok(Plan::Claude { .. }) => self.inner.endpoints.claude.clone(),
            Ok(Plan::OpenAi { base_url, .. }) => base_url,
            Ok(Plan::Cli { .. }) | Err(_) => return,
        };
        let Ok(client) = http::client_for(&url) else { return };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), client.head(&url).send()).await;
    }

    /// Fetch available model IDs from the configured OpenAI-compatible `/models` endpoint.
    pub async fn list_openai_models(
        &self,
        settings: &ProvidersSettings,
        privacy: &PrivacySettings,
    ) -> Result<Vec<String>, ProviderError> {
        match self.plan(ProviderId::OpenaiCompat, settings, privacy).map_err(Blocked::into_error)? {
            Plan::OpenAi { base_url, key } => {
                match tokio::time::timeout(TEST_TIMEOUT_API, openai_compat::list_models(&base_url, key)).await {
                    Ok(res) => res,
                    Err(_) => Err(ProviderError::Network(format!("no answer within {} s", TEST_TIMEOUT_API.as_secs()))),
                }
            }
            _ => Err(ProviderError::Other("OpenAI-compatible provider is not configured".into())),
        }
    }
}

/// PRD §7.2 Sliding Vision Window. Keeps media on the latest media-bearing user turn plus the
/// `recent_images` media-bearing turns before it; strips media from all older turns, appending
/// `[earlier capture omitted]` to their text so the transcript stays coherent. Text is never
/// dropped. Returns how many turns were stripped.
pub fn apply_sliding_vision_window(turns: &mut [ChatTurn], recent_images: u32) -> usize {
    let keep = (recent_images as usize).saturating_add(1);
    let mut seen = 0usize;
    let mut stripped = 0usize;
    for turn in turns.iter_mut().rev() {
        if turn.media.is_empty() {
            continue;
        }
        seen += 1;
        if seen <= keep {
            continue;
        }
        turn.media.clear();
        if !turn.text.is_empty() {
            turn.text.push('\n');
        }
        turn.text.push_str(OMITTED_CAPTURE_NOTE);
        stripped += 1;
    }
    stripped
}

/// PRD §6.3. Video-native providers get the MP4; image-only providers get the keyframe
/// storyboard (at most `max_frames` images). Returns the media plus manifest text to prepend
/// to the user turn (empty for video-native).
pub fn media_for_recording(recording: &Recording, supports_video: bool, max_frames: usize) -> (Vec<Media>, String) {
    // A recording whose encode produced nothing still has keyframes worth sending.
    if supports_video && !recording.mp4.is_empty() {
        let video = Media::Video {
            mime: "video/mp4".into(),
            data: Arc::new(recording.mp4.clone()),
            duration_ms: recording.duration_ms,
        };
        return (vec![video], String::new());
    }
    let (frames, manifest) = recording.storyboard(max_frames.max(1));
    storyboard_media(&frames, &manifest, recording.duration_ms)
}

/// The image-only half of [`media_for_recording`]: turns a storyboard (keyframes plus the
/// `Frame 1 @ 0.0s, ...` manifest from `Recording::storyboard`) into one multi-image turn's
/// media and the text that tells the model what the images are.
pub fn storyboard_media(keyframes: &[Keyframe], manifest: &str, duration_ms: u32) -> (Vec<Media>, String) {
    let seconds = duration_ms as f64 / 1000.0;
    if keyframes.is_empty() {
        return (Vec::new(), format!("[Screen recording, {seconds:.1} s: no frames could be extracted.]"));
    }
    let media = keyframes
        .iter()
        .map(|frame| Media::Image { mime: frame.image.mime.to_string(), data: Arc::new(frame.image.bytes.clone()) })
        .collect();
    let manifest = if manifest.trim().is_empty() {
        keyframes
            .iter()
            .enumerate()
            .map(|(i, frame)| format!("Frame {} @ {:.1}s", i + 1, frame.t_ms as f64 / 1000.0))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        manifest.trim().to_string()
    };
    let count = keyframes.len();
    let noun = if count == 1 { "keyframe" } else { "keyframes in time order" };
    (media, format!("[Screen recording, {seconds:.1} s, shown as {count} {noun}: {manifest}]"))
}

/// `true` for `http(s)://localhost`, `127.0.0.0/8` and `[::1]` URLs.
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url.trim()) else { return false };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
        Err(_) => host.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
    }
}

/// Transcript clean-up shared by the providers, whose APIs reject empty messages and (Claude)
/// consecutive turns from one role: drops turns with neither text nor media, drops assistant
/// turns before the first user turn, and merges neighbours that share a role. An aborted
/// answer (Plan B) therefore never produces an invalid request.
pub(crate) fn normalized_turns(turns: &[ChatTurn]) -> Vec<ChatTurn> {
    let mut out: Vec<ChatTurn> = Vec::with_capacity(turns.len());
    for turn in turns {
        let has_text = !turn.text.trim().is_empty();
        if !has_text && turn.media.is_empty() {
            continue;
        }
        if out.is_empty() && turn.role == ChatRole::Assistant {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.role == turn.role => {
                if has_text {
                    if !last.text.trim().is_empty() {
                        last.text.push_str("\n\n");
                    }
                    last.text.push_str(&turn.text);
                }
                last.media.extend(turn.media.iter().cloned());
            }
            _ => out.push(turn.clone()),
        }
    }
    out
}

pub(crate) fn base64_encode(data: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(data)
}
