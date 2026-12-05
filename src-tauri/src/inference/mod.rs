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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::imaging::EncodedImage;
    use crate::ipc::{CliBridgeSettings, OpenAiCompatSettings};

    struct Keys(HashMap<&'static str, &'static str>);

    impl KeySource for Keys {
        fn get(&self, name: &str) -> Option<String> {
            self.0.get(name).map(|key| key.to_string())
        }
    }

    fn router(keys: &[(&'static str, &'static str)]) -> Router {
        Router::new(Arc::new(Keys(keys.iter().copied().collect())), Endpoints::default())
    }

    fn settings(base_url: &str, cli_enabled: bool, tool: CliTool) -> ProvidersSettings {
        ProvidersSettings {
            openai_compat: OpenAiCompatSettings { base_url: base_url.into(), fast: "llava".into(), smart: String::new() },
            cli_bridge: CliBridgeSettings { enabled: cli_enabled, tool, model: String::new() },
            ..ProvidersSettings::default()
        }
    }

    fn privacy(local_only: bool) -> PrivacySettings {
        PrivacySettings { pre_send_redaction: false, local_only }
    }

    fn image() -> Media {
        Media::Image { mime: "image/png".into(), data: Arc::new(vec![1, 2, 3]) }
    }

    fn outcome(result: Result<Arc<dyn InferenceProvider>, ProviderError>) -> Result<&'static str, ProviderError> {
        result.map(|provider| provider.id())
    }

    #[test]
    fn shipped_default_model_ids_are_current() {
        // Aliases, not dated or numbered snapshots, so they follow each provider's releases.
        assert_eq!(defaults::GEMINI_FAST, "gemini-flash-lite-latest");
        assert_eq!(defaults::GEMINI_SMART, "gemini-flash-latest");
        assert_eq!(defaults::CLAUDE_FAST, "claude-haiku-5-5");
        assert_eq!(defaults::CLAUDE_SMART, "claude-opus-5-5");
    }

    #[test]
    fn sliding_window_keeps_the_latest_capture_plus_n_across_a_15_capture_session() {
        let mut turns = Vec::new();
        for capture in 1..=14 {
            turns.push(ChatTurn::user(format!("question {capture}"), vec![image()]));
            turns.push(ChatTurn::assistant(format!("answer {capture}")));
            // Text follow-ups between captures must not count as captures.
            turns.push(ChatTurn::user(format!("follow-up {capture}"), Vec::new()));
            turns.push(ChatTurn::assistant(format!("reply {capture}")));
        }
        turns.push(ChatTurn::user("question 15", vec![image()]));
        let before = turns.clone();
        assert_eq!(before.iter().filter(|t| !t.media.is_empty()).count(), 15);

        let stripped = apply_sliding_vision_window(&mut turns, 2);
        assert_eq!(stripped, 12);
        assert_eq!(turns.len(), before.len(), "no turn is dropped");
        let with_pixels: Vec<&str> = turns.iter().filter(|t| !t.media.is_empty()).map(|t| t.text.as_str()).collect();
        assert_eq!(with_pixels, ["question 13", "question 14", "question 15"]);
        for (after, original) in turns.iter().zip(&before) {
            assert_eq!(after.role, original.role);
            assert!(after.text.starts_with(&original.text), "text survives: {:?}", after.text);
            if after.media.is_empty() && !original.media.is_empty() {
                assert_eq!(after.text, format!("{}\n{OMITTED_CAPTURE_NOTE}", original.text));
            } else {
                assert_eq!(after, original);
            }
        }
        // A second pass has nothing left to strip and does not stack notes.
        let once = turns.clone();
        assert_eq!(apply_sliding_vision_window(&mut turns, 2), 0);
        assert_eq!(turns, once);
    }

    #[test]
    fn sliding_window_edge_cases() {
        let video = Media::Video { mime: "video/mp4".into(), data: Arc::new(vec![9]), duration_ms: 1000 };
        let mut turns = vec![
            ChatTurn::user("", vec![image(), image()]),
            ChatTurn::user("clip", vec![video.clone()]),
            ChatTurn::user("latest", vec![image()]),
        ];
        // N = 0 keeps only the latest; a video counts as media; empty text gets just the note.
        assert_eq!(apply_sliding_vision_window(&mut turns, 0), 2);
        assert_eq!(turns[0], ChatTurn::user(OMITTED_CAPTURE_NOTE, Vec::new()));
        assert_eq!(turns[1], ChatTurn::user(format!("clip\n{OMITTED_CAPTURE_NOTE}"), Vec::new()));
        assert_eq!(turns[2].media.len(), 1);

        let mut few = vec![ChatTurn::user("a", vec![image()]), ChatTurn::user("b", vec![video])];
        assert_eq!(apply_sliding_vision_window(&mut few, 2), 0);
        assert_eq!(few[0].media.len() + few[1].media.len(), 2);
        assert_eq!(apply_sliding_vision_window(&mut [], 2), 0);
        let mut text_only = vec![ChatTurn::user("hi", Vec::new()), ChatTurn::assistant("hello")];
        assert_eq!(apply_sliding_vision_window(&mut text_only, 0), 0);
        assert_eq!(apply_sliding_vision_window(&mut few, u32::MAX), 0, "no overflow at the upper bound");
    }

    #[test]
    fn loopback_detection() {
        for url in [
            "http://localhost",
            "http://localhost:11434/v1",
            "https://LOCALHOST:8443/",
            "http://localhost./v1",
            "http://127.0.0.1:1234/v1",
            "http://127.8.9.10/",
            "http://[::1]:11434/v1",
            "http://[::ffff:127.0.0.1]:80/",
            "  http://127.0.0.1:8080  ",
        ] {
            assert!(is_loopback_url(url), "{url}");
        }
        for url in [
            "",
            "localhost:11434",
            "ftp://localhost/",
            "file:///C:/Windows",
            "https://api.openai.com/v1",
            "http://192.168.1.10:11434",
            "http://10.0.0.1/",
            "http://0.0.0.0:11434",
            "http://[::]:11434",
            "http://[fe80::1]:11434",
            // Hosts dressed up to look local.
            "http://localhost.evil.com/v1",
            "http://127.0.0.1.evil.com/v1",
            "http://localhost@evil.com/v1",
            "http://127.0.0.1:80@evil.com/",
            "http://evil.com/?http://localhost",
            "http://evil.com#@localhost",
            "http://notlocalhost/",
        ] {
            assert!(!is_loopback_url(url), "{url}");
        }
    }

    #[test]
    fn local_only_matrix() {
        let keyed = router(&[("gemini", "g-key"), ("claude", "c-key"), ("openai_compat", "o-key")]);
        let cloud = settings("https://openrouter.ai/api/v1", true, CliTool::Claude);
        let local = settings("http://localhost:11434/v1", true, CliTool::Claude);
        let v6 = settings("http://[::1]:1234", true, CliTool::Claude);

        // Local-Only on: only an OpenAI-compatible loopback URL passes, CLI bridge included.
        let on = privacy(true);
        for id in [ProviderId::Gemini, ProviderId::Claude, ProviderId::CliBridge] {
            for config in [&cloud, &local] {
                assert_eq!(outcome(keyed.provider(id, config, &on)), Err(ProviderError::LocalOnly), "{id:?}");
            }
        }
        assert_eq!(outcome(keyed.provider(ProviderId::OpenaiCompat, &cloud, &on)), Err(ProviderError::LocalOnly));
        assert_eq!(outcome(keyed.provider(ProviderId::OpenaiCompat, &local, &on)), Ok("openai_compat"));
        assert_eq!(outcome(keyed.provider(ProviderId::OpenaiCompat, &v6, &on)), Ok("openai_compat"));
        // Local-Only wins over a missing key: the block is what the user needs to hear about.
        assert_eq!(outcome(router(&[]).provider(ProviderId::Gemini, &cloud, &on)), Err(ProviderError::LocalOnly));

        // Local-Only off: everything with a key works.
        let off = privacy(false);
        assert_eq!(outcome(keyed.provider(ProviderId::Gemini, &cloud, &off)), Ok("gemini"));
        assert_eq!(outcome(keyed.provider(ProviderId::Claude, &cloud, &off)), Ok("claude"));
        assert_eq!(outcome(keyed.provider(ProviderId::OpenaiCompat, &cloud, &off)), Ok("openai_compat"));
    }

    #[test]
    fn missing_keys_and_cli_requirements() {
        let off = privacy(false);
        let empty = router(&[("claude", "   ")]);
        let cloud = settings("https://api.openai.com/v1", false, CliTool::Claude);
        let local = settings("http://127.0.0.1:1234/v1", false, CliTool::Claude);
        assert_eq!(outcome(empty.provider(ProviderId::Gemini, &cloud, &off)), Err(ProviderError::MissingKey));
        assert_eq!(outcome(empty.provider(ProviderId::Claude, &cloud, &off)), Err(ProviderError::MissingKey), "blank key");
        assert_eq!(outcome(empty.provider(ProviderId::OpenaiCompat, &cloud, &off)), Err(ProviderError::MissingKey));
        // A local server needs no key.
        assert_eq!(outcome(empty.provider(ProviderId::OpenaiCompat, &local, &off)), Ok("openai_compat"));
        let no_url = settings("  ", false, CliTool::Claude);
        assert!(matches!(empty.provider(ProviderId::OpenaiCompat, &no_url, &off), Err(ProviderError::Other(_))));

        // The CLI bridge is opt-in and needs its executable.
        assert!(matches!(empty.provider(ProviderId::CliBridge, &cloud, &off), Err(ProviderError::Other(m)) if m.contains("turned off")));
        for tool in [CliTool::Claude, CliTool::Gemini] {
            let enabled = settings("http://localhost:11434/v1", true, tool);
            let result = outcome(empty.provider(ProviderId::CliBridge, &enabled, &off));
            if cli_bridge::available(tool) {
                assert_eq!(result, Ok("cli_bridge"));
            } else {
                assert!(matches!(result, Err(ProviderError::Other(m)) if m.contains("not found on PATH")));
            }
        }
    }

    #[test]
    fn statuses_describe_every_provider() {
        let keyed = router(&[("gemini", "g-key")]);
        let config = settings("http://localhost:11434/v1", false, CliTool::Gemini);
        let statuses = keyed.statuses(&config, &privacy(false));
        assert_eq!(statuses.iter().map(|s| s.id).collect::<Vec<_>>(), ProviderId::ALL);
        let by = |id: ProviderId| statuses.iter().find(|s| s.id == id).unwrap().clone();

        let gemini = by(ProviderId::Gemini);
        assert_eq!((gemini.label.as_str(), gemini.has_key, gemini.ready, gemini.supports_video), ("Google Gemini", true, true, true));
        assert_eq!(gemini.note, None);

        let claude = by(ProviderId::Claude);
        assert_eq!((claude.label.as_str(), claude.has_key, claude.ready, claude.supports_video), ("Anthropic Claude", false, false, false));
        assert_eq!(claude.note.as_deref(), Some("No API key stored"));

        let local = by(ProviderId::OpenaiCompat);
        assert_eq!((local.label.as_str(), local.has_key, local.ready, local.supports_video), ("OpenAI compatible", false, true, false));
        assert_eq!(local.note, None);

        let cli = by(ProviderId::CliBridge);
        assert_eq!((cli.label.as_str(), cli.has_key, cli.ready, cli.supports_video), ("CLI bridge (gemini)", false, false, false));
        assert_eq!(cli.note.as_deref(), Some("Turned off in Settings"));

        // Local-Only: everything but the loopback server is blocked, and says so.
        let blocked = keyed.statuses(&config, &privacy(true));
        for status in &blocked {
            if status.id == ProviderId::OpenaiCompat {
                assert!(status.ready);
            } else {
                assert!(!status.ready);
                assert_eq!(status.note.as_deref(), Some("Blocked by Local Only mode"), "{:?}", status.id);
            }
        }
        assert!(blocked[0].has_key, "a stored key is still reported while blocked");

        // The CLI bridge: missing executable, or the cold-start badge when it is ready.
        for tool in [CliTool::Claude, CliTool::Gemini] {
            let enabled = settings("https://api.openai.com/v1", true, tool);
            let statuses = keyed.statuses(&enabled, &privacy(false));
            let cli = statuses.iter().find(|s| s.id == ProviderId::CliBridge).unwrap();
            assert!(!cli.has_key);
            let name = cli_bridge::command_name(tool);
            if cli_bridge::available(tool) {
                assert!(cli.ready);
                assert_eq!(cli.note.as_deref(), Some("Slower start: about 1.5 to 4 s"));
            } else {
                assert!(!cli.ready);
                assert_eq!(cli.note, Some(format!("The {name} command was not found on PATH")));
            }
            let openai = statuses.iter().find(|s| s.id == ProviderId::OpenaiCompat).unwrap();
            assert_eq!((openai.ready, openai.note.as_deref()), (false, Some("No API key stored")));
        }
    }

    #[tokio::test]
    async fn test_and_prewarm_respect_the_same_gates() {
        let keyed = router(&[("gemini", "g-key")]);
        let config = settings("https://openrouter.ai/api/v1", false, CliTool::Claude);
        let on = privacy(true);
        assert_eq!(keyed.test(ProviderId::Gemini, &config, &on).await, Err(ProviderError::LocalOnly));
        assert_eq!(keyed.test(ProviderId::Claude, &config, &privacy(false)).await, Err(ProviderError::MissingKey));
        // Blocked or unconfigured providers make no connection attempt: these return at once.
        let started = std::time::Instant::now();
        for id in ProviderId::ALL {
            keyed.prewarm(id, &config, &on).await;
        }
        assert!(started.elapsed() < std::time::Duration::from_millis(500));

        // A provider with no model configured is reported before anything is sent.
        let local = settings("http://127.0.0.1:9/v1", false, CliTool::Claude);
        let mut no_model = local.clone();
        no_model.openai_compat.fast.clear();
        let error = keyed.test(ProviderId::OpenaiCompat, &no_model, &on).await.unwrap_err();
        assert!(matches!(error, ProviderError::Other(m) if m.contains("model name")));
    }

    #[test]
    fn normalization_repairs_transcripts_the_apis_would_reject() {
        let turns = vec![
            ChatTurn::assistant("stray"),
            ChatTurn::user("", Vec::new()),
            ChatTurn::user("first", vec![image()]),
            ChatTurn::assistant("   "),
            ChatTurn::user("", vec![image()]),
            ChatTurn::user("second", Vec::new()),
            ChatTurn::assistant("answer"),
            ChatTurn::assistant("more"),
        ];
        let normalized = normalized_turns(&turns);
        assert_eq!(
            normalized,
            vec![
                ChatTurn::user("first\n\nsecond", vec![image(), image()]),
                ChatTurn::assistant("answer\n\nmore"),
            ]
        );
        assert!(normalized_turns(&[ChatTurn::assistant("only")]).is_empty());
        let clean = vec![ChatTurn::user("q", vec![image()]), ChatTurn::assistant("a"), ChatTurn::user("q2", Vec::new())];
        assert_eq!(normalized_turns(&clean), clean);
    }

    fn keyframe(t_ms: u32, mime: &'static str, byte: u8) -> Keyframe {
        Keyframe { t_ms, image: EncodedImage { mime, bytes: vec![byte; 4], width: 8, height: 8 } }
    }

    #[test]
    fn storyboard_becomes_one_multi_image_turn_with_a_manifest() {
        let frames = [keyframe(0, "image/png", 1), keyframe(2400, "image/jpeg", 2), keyframe(5100, "image/png", 3)];
        let manifest = "Frame 1 @ 0.0s, Frame 2 @ 2.4s, Frame 3 @ 5.1s";
        let (media, text) = storyboard_media(&frames, manifest, 6000);
        assert_eq!(
            media,
            vec![
                Media::Image { mime: "image/png".into(), data: Arc::new(vec![1; 4]) },
                Media::Image { mime: "image/jpeg".into(), data: Arc::new(vec![2; 4]) },
                Media::Image { mime: "image/png".into(), data: Arc::new(vec![3; 4]) },
            ]
        );
        assert_eq!(text, format!("[Screen recording, 6.0 s, shown as 3 keyframes in time order: {manifest}]"));

        // Without a manifest the timestamps are written from the keyframes themselves.
        let (_, text) = storyboard_media(&frames, "  ", 6000);
        assert_eq!(text, format!("[Screen recording, 6.0 s, shown as 3 keyframes in time order: {manifest}]"));
        let (media, text) = storyboard_media(&frames[..1], "", 450);
        assert_eq!(media.len(), 1);
        assert_eq!(text, "[Screen recording, 0.5 s, shown as 1 keyframe: Frame 1 @ 0.0s]");
        let (media, text) = storyboard_media(&[], "", 1500);
        assert!(media.is_empty());
        assert_eq!(text, "[Screen recording, 1.5 s: no frames could be extracted.]");
    }

    #[test]
    fn video_native_providers_get_the_clip_itself() {
        let recording = Recording {
            mp4: vec![0, 0, 0, 24, b'f', b't', b'y', b'p'],
            duration_ms: 4200,
            width: 640,
            height: 360,
            fps: 10,
            keyframes: vec![keyframe(0, "image/png", 1)],
        };
        let (media, text) = media_for_recording(&recording, true, 8);
        assert_eq!(
            media,
            vec![Media::Video { mime: "video/mp4".into(), data: Arc::new(recording.mp4.clone()), duration_ms: 4200 }]
        );
        assert_eq!(text, "");
    }

    #[test]
    fn retryable_errors() {
        assert!(ProviderError::RateLimited.is_retryable());
        assert!(ProviderError::Network("reset".into()).is_retryable());
        assert!(ProviderError::Http { status: 529, message: "Overloaded".into() }.is_retryable());
        assert!(ProviderError::Http { status: 503, message: String::new() }.is_retryable());
        for fatal in [
            ProviderError::Auth,
            ProviderError::MissingKey,
            ProviderError::LocalOnly,
            ProviderError::Cancelled,
            ProviderError::Refused("no".into()),
            ProviderError::Http { status: 400, message: "bad".into() },
            ProviderError::Other("x".into()),
        ] {
            assert!(!fatal.is_retryable(), "{fatal:?}");
        }
    }
}
