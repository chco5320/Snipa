//! Anthropic Messages API streaming with prompt caching on the protocol (system prompt).
//! Image-only: recordings arrive as a keyframe storyboard. Owner: WS-3.
//!
//! Raw HTTP (`POST {base}/v1/messages`, `stream: true`) on API version `2026-10-21`, which
//! rejects `temperature` / `top_p` / `top_k` on every model, so none is ever sent. Current
//! models think adaptively by default and reject thinking budgets; depth is steered with
//! `output_config.effort` only.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::{json, Value};

use super::sse::{self, Item, SseParser};
use super::{
    base64_encode, http, normalized_turns, CancellationToken, ChatRole, DeltaStream, InferenceProvider,
    InferenceRequest, Media, ProviderError, StreamDelta, VIDEO_UNSUPPORTED_NOTE,
};

const API_VERSION: &str = "2026-10-21";

struct ClaudeProvider {
    api_key: String,
    url: String,
    client: &'static reqwest::Client,
}

/// `base_url` is normally `Endpoints::claude`.
pub fn new(api_key: String, base_url: String) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    let api_key = api_key.trim().to_string();
    if api_key.is_empty() {
        return Err(ProviderError::MissingKey);
    }
    let base = base_url.trim().trim_end_matches('/');
    let base = base.strip_suffix("/v1").unwrap_or(base);
    Ok(Arc::new(ClaudeProvider { api_key, url: format!("{base}/v1/messages"), client: http::client_for(base)? }))
}

/// `output_config.effort` to send for `model`, or `None` to keep the model's own default.
///
/// Haiku is Snipa's fast capture path: `low` keeps thinking short so the first token arrives
/// quickly (PRD §11.1). Other models keep their default (`medium` on Opus 5.5), which is what
/// a user picking the smart tier is asking for. Haiku 4.5 and the 3.x Haikus predate `effort`
/// and reject it.
pub(crate) fn effort_for(model: &str) -> Option<&'static str> {
    let model = model.to_ascii_lowercase();
    let legacy = ["haiku-4", "3-haiku", "3-5-haiku"].iter().any(|old| model.contains(old));
    (model.contains("haiku") && !legacy).then_some("low")
}

/// The `messages` array: images before the text of their turn, same-role neighbours merged.
fn messages(req: &InferenceRequest) -> Vec<Value> {
    let mut messages = Vec::new();
    for turn in normalized_turns(&req.turns) {
        let mut content = Vec::new();
        let mut text = turn.text;
        if turn.role == ChatRole::User {
            for media in &turn.media {
                match media {
                    Media::Image { mime, data } => content.push(json!({
                        "type": "image",
                        "source": { "type": "base64", "media_type": mime, "data": base64_encode(data) },
                    })),
                    Media::Video { .. } => {
                        if !text.trim().is_empty() {
                            text.push('\n');
                        }
                        text.push_str(VIDEO_UNSUPPORTED_NOTE);
                    }
                }
            }
        }
        if !text.trim().is_empty() {
            content.push(json!({ "type": "text", "text": text }));
        }
        if content.is_empty() {
            continue;
        }
        let role = if turn.role == ChatRole::User { "user" } else { "assistant" };
        messages.push(json!({ "role": role, "content": content }));
    }
    messages
}

/// The request body. The protocol goes in a `system` text block with an ephemeral cache
/// breakpoint, so repeat captures re-read it from the cache (PRD §9.2). No breakpoint is put
/// on the conversation: the sliding vision window rewrites an older turn on every capture,
/// which would turn each such write into a cache miss.
pub(crate) fn build_body(req: &InferenceRequest) -> Value {
    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_output_tokens.max(1),
        "stream": true,
        "messages": messages(req),
    });
    if !req.system.trim().is_empty() {
        body["system"] = json!([{ "type": "text", "text": req.system, "cache_control": { "type": "ephemeral" } }]);
    }
    if let Some(effort) = effort_for(&req.model) {
        body["output_config"] = json!({ "effort": effort });
    }
    body
}

/// An `error` event inside a 200 stream. It carries no HTTP status, so the documented status
/// of its error type stands in for one.
fn stream_error(error: &Value) -> ProviderError {
    let kind = error.get("type").and_then(Value::as_str).unwrap_or("");
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .filter(|m| !m.trim().is_empty())
        .unwrap_or(if kind.is_empty() { "the provider reported an error" } else { kind })
        .to_string();
    let status = match kind {
        "authentication_error" | "permission_error" => return ProviderError::Auth,
        "rate_limit_error" => return ProviderError::RateLimited,
        "invalid_request_error" => 400,
        "billing_error" => 402,
        "not_found_error" => 404,
        "request_too_large" => 413,
        "api_error" => 500,
        "timeout_error" => 504,
        "overloaded_error" => 529,
        _ => return ProviderError::Other(message),
    };
    ProviderError::Http { status, message }
}

fn refusal_text(stop_details: &Value) -> String {
    let field = |name: &str| stop_details.get(name).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    match (field("explanation"), field("category")) {
        (Some(explanation), _) => explanation.to_string(),
        (None, Some(category)) => format!("blocked by the provider's safety system ({category})"),
        (None, None) => "no explanation was given".to_string(),
    }
}

/// Maps Messages API stream events to deltas. Only `text_delta` is forwarded: thinking,
/// signature and tool deltas, pings and unknown event types are ignored.
#[derive(Clone, Default)]
pub(crate) struct Parser {
    input: u64,
    cache_write: u64,
    cache_read: u64,
    output: u64,
    saw_usage: bool,
}

impl Parser {
    fn read_usage(&mut self, usage: &Value) {
        let mut read = |name: &str, slot: &mut u64| {
            if let Some(n) = usage.get(name).and_then(Value::as_u64) {
                *slot = n;
                self.saw_usage = true;
            }
        };
        read("input_tokens", &mut self.input);
        read("cache_creation_input_tokens", &mut self.cache_write);
        read("cache_read_input_tokens", &mut self.cache_read);
        read("output_tokens", &mut self.output);
    }

    fn push_usage(&mut self, out: &mut Vec<Item>) {
        if std::mem::take(&mut self.saw_usage) {
            out.push(Ok(StreamDelta::Usage {
                // `input_tokens` on the wire is only the uncached remainder.
                input_tokens: self.input + self.cache_write + self.cache_read,
                output_tokens: self.output,
                cached_input_tokens: self.cache_read,
            }));
        }
    }
}

impl SseParser for Parser {
    fn on_event(&mut self, _event: &str, data: &str, out: &mut Vec<Item>) -> bool {
        let Ok(event) = serde_json::from_str::<Value>(data) else { return false };
        match event.get("type").and_then(Value::as_str) {
            Some("message_start") => self.read_usage(&event["message"]["usage"]),
            Some("content_block_delta") => {
                let delta = &event["delta"];
                if delta["type"] == "text_delta" {
                    if let Some(text) = delta["text"].as_str().filter(|t| !t.is_empty()) {
                        out.push(Ok(StreamDelta::Text(text.to_string())));
                    }
                }
            }
            Some("message_delta") => {
                self.read_usage(&event["usage"]);
                // A refusal is an HTTP 200 with this stop reason; text streamed before it is
                // not a complete answer.
                if event["delta"]["stop_reason"] == "refusal" {
                    out.push(Err(ProviderError::Refused(refusal_text(&event["delta"]["stop_details"]))));
                }
            }
            Some("message_stop") => {
                self.push_usage(out);
                return true;
            }
            Some("error") => out.push(Err(stream_error(&event["error"]))),
            _ => {}
        }
        false
    }

    fn on_end(&mut self, out: &mut Vec<Item>) {
        self.push_usage(out);
    }
}

#[async_trait]
impl InferenceProvider for ClaudeProvider {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn supports_video(&self) -> bool {
        false
    }

    async fn stream(&self, req: InferenceRequest, cancel: CancellationToken) -> Result<DeltaStream, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let body = build_body(&req);
        if body["messages"].as_array().is_none_or(Vec::is_empty) {
            return Err(ProviderError::Other("the request has no user message".into()));
        }
        let body = bytes::Bytes::from(serde_json::to_vec(&body).map_err(|e| ProviderError::Other(e.to_string()))?);
        let response = http::send(
            || {
                self.client
                    .post(&self.url)
                    .header("x-api-key", &self.api_key)
                    .header("anthropic-version", API_VERSION)
                    .header(CONTENT_TYPE, "application/json")
                    .header(ACCEPT, "text/event-stream")
                    .body(body.clone())
            },
            &cancel,
            http::status_error,
        )
        .await?;
        Ok(sse::response_stream(response, Parser::default(), cancel, None))
    }
}
