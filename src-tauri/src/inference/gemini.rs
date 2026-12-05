//! Google Gemini REST streaming (`streamGenerateContent?alt=sse`): images and native video
//! (inline base64; Files API for clips too large to inline). Owner: WS-3.
//!
//! Wire shape checked against Google's documentation (December 2026): camelCase fields, the
//! protocol in `systemInstruction`, media as `inlineData` / `fileData` parts placed before the
//! turn's text, thinking steered with `generationConfig.thinkingConfig.thinkingLevel` on
//! Gemini 3 and later, and safety blocks reported through `promptFeedback.blockReason` or a
//! candidate `finishReason`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::{json, Value};

use super::sse::{self, Item, SseParser};
use super::{
    base64_encode, http, normalized_turns, CancellationToken, ChatRole, ChatTurn, DeltaStream, InferenceProvider,
    InferenceRequest, Media, ProviderError, StreamDelta,
};

const KEY_HEADER: &str = "x-goog-api-key";

/// Tunables for the video path. The defaults suit production; tests shrink them.
#[derive(Debug, Clone, PartialEq)]
pub struct GeminiOptions {
    /// Largest request (base64 media plus text) sent inline. Google documents 20 MB as the
    /// limit for inline requests; staying under it with margin avoids a rejected upload.
    /// Above this, videos go through the Files API and are referenced by URI.
    pub inline_limit_bytes: usize,
    /// How often an uploaded file is polled while Google processes it.
    pub file_poll_interval: Duration,
    /// How long to wait for an uploaded file to become `ACTIVE`.
    pub file_ready_timeout: Duration,
}

impl Default for GeminiOptions {
    fn default() -> Self {
        Self {
            inline_limit_bytes: 18 * 1024 * 1024,
            file_poll_interval: Duration::from_millis(500),
            file_ready_timeout: Duration::from_secs(90),
        }
    }
}

struct GeminiProvider {
    api_key: String,
    base: String,
    client: &'static reqwest::Client,
    options: GeminiOptions,
}

/// `base_url` is normally `Endpoints::gemini`.
pub fn new(api_key: String, base_url: String) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    with_options(api_key, base_url, GeminiOptions::default())
}

/// [`new`] with explicit video-path tunables.
pub fn with_options(
    api_key: String,
    base_url: String,
    options: GeminiOptions,
) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    let api_key = api_key.trim().to_string();
    if api_key.is_empty() {
        return Err(ProviderError::MissingKey);
    }
    let base = base_url.trim().trim_end_matches('/');
    let base = base.strip_suffix("/v1beta").unwrap_or(base).to_string();
    Ok(Arc::new(GeminiProvider { api_key, client: http::client_for(&base)?, base, options }))
}

/// `models/<id>` for a plain id; ids that already name a collection (`models/..`,
/// `tunedModels/..`) pass through. Anything that could alter the URL is refused.
pub(crate) fn model_path(model: &str) -> Result<String, ProviderError> {
    let model = model.trim();
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/');
    if model.is_empty() || !model.chars().all(safe) || model.contains("..") || model.starts_with('/') {
        return Err(ProviderError::Other("the Gemini model id is empty or contains invalid characters".into()));
    }
    Ok(if model.contains('/') { model.to_string() } else { format!("models/{model}") })
}

/// `thinkingConfig` to send for `model`, or `None` to keep the model's default.
///
/// Flash models from Gemini 3 on default to `medium` thinking, which delays the first token;
/// `low` is the lowest level every one of them accepts (`minimal` is rejected by 3.8 Flash).
/// Flash-Lite already defaults to minimal thinking, 2.x models take a token budget instead of
/// a level, and flagship models keep their default depth: that is why someone picks them.
pub(crate) fn thinking_config(model: &str) -> Option<Value> {
    let model = model.trim().to_ascii_lowercase();
    let model = model.strip_prefix("models/").unwrap_or(&model);
    if !model.starts_with("gemini-") || !model.contains("flash") || model.contains("flash-lite") {
        return None;
    }
    let legacy = model.starts_with("gemini-1.") || model.starts_with("gemini-2.");
    let not_chat = ["image", "tts", "live", "audio"].iter().any(|kind| model.contains(kind));
    (!legacy && !not_chat).then(|| json!({ "thinkingLevel": "low" }))
}

fn videos(turns: &[ChatTurn]) -> impl Iterator<Item = (&str, &Arc<Vec<u8>>)> {
    turns.iter().filter(|turn| turn.role == ChatRole::User).flat_map(|turn| &turn.media).filter_map(|media| match media {
        Media::Video { mime, data, .. } => Some((mime.as_str(), data)),
        Media::Image { .. } => None,
    })
}

/// Size of the request if every attachment were sent inline (base64 inflates by 4/3).
pub(crate) fn inline_request_bytes(system: &str, turns: &[ChatTurn]) -> usize {
    let media = |m: &Media| match m {
        Media::Image { data, .. } | Media::Video { data, .. } => data.len().div_ceil(3) * 4 + 96,
    };
    system.len() + 512 + turns.iter().map(|t| t.text.len() + 64 + t.media.iter().map(media).sum::<usize>()).sum::<usize>()
}

/// The request body for already-normalized `turns`. With `video_uris`, the n-th video becomes
/// a `fileData` reference to the n-th URI (Files API); without, videos are inlined.
pub(crate) fn build_body(req: &InferenceRequest, turns: &[ChatTurn], video_uris: Option<&[String]>) -> Value {
    let mut next_video = 0usize;
    let mut contents = Vec::with_capacity(turns.len());
    for turn in turns {
        let mut parts = Vec::new();
        if turn.role == ChatRole::User {
            for media in &turn.media {
                match media {
                    Media::Image { mime, data } => {
                        parts.push(json!({ "inlineData": { "mimeType": mime, "data": base64_encode(data) } }));
                    }
                    Media::Video { mime, data, .. } => {
                        let uri = video_uris.and_then(|uris| uris.get(next_video));
                        next_video += 1;
                        parts.push(match uri {
                            Some(uri) => json!({ "fileData": { "mimeType": mime, "fileUri": uri } }),
                            None => json!({ "inlineData": { "mimeType": mime, "data": base64_encode(data) } }),
                        });
                    }
                }
            }
        }
        if !turn.text.trim().is_empty() {
            parts.push(json!({ "text": turn.text }));
        }
        if parts.is_empty() {
            continue;
        }
        let role = if turn.role == ChatRole::User { "user" } else { "model" };
        contents.push(json!({ "role": role, "parts": parts }));
    }
    let mut generation = json!({ "maxOutputTokens": req.max_output_tokens.max(1) });
    if let Some(thinking) = thinking_config(&req.model) {
        generation["thinkingConfig"] = thinking;
    }
    let mut body = json!({ "contents": contents, "generationConfig": generation });
    if !req.system.trim().is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": req.system }] });
    }
    body
}

/// Gemini reports a bad key as `400 INVALID_ARGUMENT` with reason `API_KEY_INVALID`.
fn is_invalid_key(error: &Value) -> bool {
    let reason = |d: &Value| d["reason"] == "API_KEY_INVALID";
    error["details"].as_array().is_some_and(|details| details.iter().any(reason))
        || error["message"].as_str().is_some_and(|m| m.contains("API key not valid"))
}

fn unwrap_array(value: &Value) -> &Value {
    match value {
        Value::Array(items) => items.first().unwrap_or(value),
        other => other,
    }
}

/// HTTP failure to `ProviderError`, with Gemini's invalid-key special case.
fn status_error(status: u16, body: &str) -> ProviderError {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        if is_invalid_key(&unwrap_array(&value)["error"]) {
            return ProviderError::Auth;
        }
    }
    http::status_error(status, body)
}

/// An `error` object delivered inside the stream.
fn embedded_error(error: &Value) -> ProviderError {
    if is_invalid_key(error) {
        return ProviderError::Auth;
    }
    let body = json!({ "error": error }).to_string();
    match error["code"].as_u64().filter(|c| (400..600).contains(c)) {
        Some(code) => http::status_error(code as u16, &body),
        None => ProviderError::Other(
            http::extract_error_message(&body).unwrap_or_else(|| "the provider reported an error".into()),
        ),
    }
}

/// Finish reasons that mean the answer was withheld rather than completed.
const BLOCKED_FINISH_REASONS: [&str; 7] =
    ["SAFETY", "RECITATION", "BLOCKLIST", "PROHIBITED_CONTENT", "SPII", "IMAGE_SAFETY", "IMAGE_PROHIBITED_CONTENT"];

/// Maps `GenerateContentResponse` chunks to deltas. Thought-summary parts are skipped.
/// Gemini repeats `usageMetadata` on every chunk, so one `Usage` is emitted at the end.
#[derive(Clone, Default)]
pub(crate) struct Parser {
    usage: Option<StreamDelta>,
}

impl SseParser for Parser {
    fn on_event(&mut self, _event: &str, data: &str, out: &mut Vec<Item>) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(data) else { return false };
        let chunk = unwrap_array(&value);
        if let Some(error) = chunk.get("error").filter(|e| !e.is_null()) {
            out.push(Err(embedded_error(error)));
            return false;
        }
        if let Some(reason) = chunk["promptFeedback"]["blockReason"].as_str() {
            let detail = chunk["promptFeedback"]["blockReasonMessage"].as_str().map(str::trim).filter(|m| !m.is_empty());
            out.push(Err(ProviderError::Refused(match detail {
                Some(detail) => format!("the prompt was blocked ({reason}): {detail}"),
                None => format!("the prompt was blocked ({reason})"),
            })));
            return false;
        }
        let usage = &chunk["usageMetadata"];
        if usage.is_object() {
            let count = |name: &str| usage[name].as_u64().unwrap_or(0);
            self.usage = Some(StreamDelta::Usage {
                input_tokens: count("promptTokenCount"),
                // Thinking tokens are billed as output.
                output_tokens: count("candidatesTokenCount") + count("thoughtsTokenCount"),
                cached_input_tokens: count("cachedContentTokenCount"),
            });
        }
        let candidate = &chunk["candidates"][0];
        if let Some(parts) = candidate["content"]["parts"].as_array() {
            for part in parts {
                if part["thought"] == true {
                    continue;
                }
                if let Some(text) = part["text"].as_str().filter(|t| !t.is_empty()) {
                    out.push(Ok(StreamDelta::Text(text.to_string())));
                }
            }
        }
        if let Some(reason) = candidate["finishReason"].as_str() {
            if BLOCKED_FINISH_REASONS.contains(&reason) {
                out.push(Err(ProviderError::Refused(format!("the answer was stopped ({reason})"))));
            }
        }
        false
    }

    fn on_end(&mut self, out: &mut Vec<Item>) {
        if let Some(usage) = self.usage.take() {
            out.push(Ok(usage));
        }
    }
}

/// Files uploaded for one request. Dropping it (the stream ended, failed or was cancelled)
/// deletes them in the background; anything that escapes expires on Google's side in 48 h.
struct UploadedFiles {
    client: &'static reqwest::Client,
    base: String,
    api_key: String,
    names: Vec<String>,
}

impl Drop for UploadedFiles {
    fn drop(&mut self) {
        let names = std::mem::take(&mut self.names);
        if names.is_empty() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let (client, base, key) = (self.client, std::mem::take(&mut self.base), std::mem::take(&mut self.api_key));
        runtime.spawn(async move {
            for name in names {
                let _ = client.delete(format!("{base}/v1beta/{name}")).header(KEY_HEADER, &key).send().await;
            }
        });
    }
}

impl GeminiProvider {
    /// Resumable upload of one clip, then wait until it is `ACTIVE`. Returns its `fileUri`.
    async fn upload(
        &self,
        mime: &str,
        data: &Arc<Vec<u8>>,
        cancel: &CancellationToken,
        uploaded: &mut UploadedFiles,
    ) -> Result<String, ProviderError> {
        let start = http::send(
            || {
                self.client
                    .post(format!("{}/upload/v1beta/files", self.base))
                    .header(KEY_HEADER, &self.api_key)
                    .header("X-Goog-Upload-Protocol", "resumable")
                    .header("X-Goog-Upload-Command", "start")
                    .header("X-Goog-Upload-Header-Content-Length", data.len().to_string())
                    .header("X-Goog-Upload-Header-Content-Type", mime)
                    .header(CONTENT_TYPE, "application/json")
                    .body(r#"{"file":{"display_name":"snipa-recording"}}"#)
            },
            cancel,
            status_error,
        )
        .await?;
        let upload_url = start
            .headers()
            .get("x-goog-upload-url")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| ProviderError::Other("Gemini did not return an upload URL for the recording".into()))?;

        let bytes = bytes::Bytes::copy_from_slice(data);
        let finished = http::send(
            || {
                self.client
                    .post(&upload_url)
                    .header("X-Goog-Upload-Offset", "0")
                    .header("X-Goog-Upload-Command", "upload, finalize")
                    .body(bytes.clone())
            },
            cancel,
            status_error,
        )
        .await?;
        let mut file = self.file_json(finished, cancel).await?;
        let name = file["name"].as_str().unwrap_or_default().to_string();
        let valid_name = name.strip_prefix("files/").is_some_and(|id| {
            !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        });
        if !valid_name {
            return Err(ProviderError::Other("Gemini returned an unexpected file name for the recording".into()));
        }
        uploaded.names.push(name.clone());

        let deadline = Instant::now() + self.options.file_ready_timeout;
        loop {
            match file["state"].as_str().unwrap_or("ACTIVE") {
                "PROCESSING" | "STATE_UNSPECIFIED" => {}
                "FAILED" => return Err(ProviderError::Other("Gemini could not process the recording".into())),
                _ => break,
            }
            if Instant::now() >= deadline {
                return Err(ProviderError::Other("Gemini took too long to process the recording".into()));
            }
            http::sleep_or_cancel(self.options.file_poll_interval, cancel).await?;
            let polled = http::send(
                || self.client.get(format!("{}/v1beta/{name}", self.base)).header(KEY_HEADER, &self.api_key),
                cancel,
                status_error,
            )
            .await?;
            file = self.file_json(polled, cancel).await?;
        }
        file["uri"]
            .as_str()
            .filter(|uri| !uri.is_empty())
            .map(str::to_string)
            .ok_or_else(|| ProviderError::Other("Gemini returned no URI for the uploaded recording".into()))
    }

    /// The `File` resource from a response (bare, or wrapped as `{"file": ..}` by the upload).
    async fn file_json(&self, response: reqwest::Response, cancel: &CancellationToken) -> Result<Value, ProviderError> {
        let body = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            body = response.bytes() => body.map_err(http::network_error)?,
        };
        let mut value: Value = serde_json::from_slice(&body)
            .map_err(|_| ProviderError::Other("Gemini returned an unreadable file description".into()))?;
        Ok(if value["file"].is_object() { value["file"].take() } else { value })
    }
}

#[async_trait]
impl InferenceProvider for GeminiProvider {
    fn id(&self) -> &'static str {
        "gemini"
    }

    fn supports_video(&self) -> bool {
        true
    }

    async fn stream(&self, req: InferenceRequest, cancel: CancellationToken) -> Result<DeltaStream, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let url = format!("{}/v1beta/{}:streamGenerateContent?alt=sse", self.base, model_path(&req.model)?);
        let turns = normalized_turns(&req.turns);
        if turns.is_empty() {
            return Err(ProviderError::Other("the request has no user message".into()));
        }

        let mut uploaded =
            UploadedFiles { client: self.client, base: self.base.clone(), api_key: self.api_key.clone(), names: Vec::new() };
        let too_big = inline_request_bytes(&req.system, &turns) > self.options.inline_limit_bytes;
        let video_uris = if too_big && videos(&turns).next().is_some() {
            // The same clip can sit on several turns of a thread: upload each buffer once.
            let mut done: Vec<(usize, String)> = Vec::new();
            let mut uris = Vec::new();
            for (mime, data) in videos(&turns) {
                let key = Arc::as_ptr(data) as usize;
                let uri = match done.iter().find(|(seen, _)| *seen == key) {
                    Some((_, uri)) => uri.clone(),
                    None => {
                        let uri = self.upload(mime, data, &cancel, &mut uploaded).await?;
                        done.push((key, uri.clone()));
                        uri
                    }
                };
                uris.push(uri);
            }
            Some(uris)
        } else {
            None
        };

        let body = build_body(&req, &turns, video_uris.as_deref());
        let body = bytes::Bytes::from(serde_json::to_vec(&body).map_err(|e| ProviderError::Other(e.to_string()))?);
        let response = http::send(
            || {
                self.client
                    .post(&url)
                    .header(KEY_HEADER, &self.api_key)
                    .header(CONTENT_TYPE, "application/json")
                    .header(ACCEPT, "text/event-stream")
                    .body(body.clone())
            },
            &cancel,
            status_error,
        )
        .await?;
        Ok(sse::response_stream(response, Parser::default(), cancel, Some(Box::new(uploaded))))
    }
}
