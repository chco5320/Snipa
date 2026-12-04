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

#[cfg(test)]
mod tests {
    use super::super::sse::testing::{run, run_all_splits, text};
    use super::super::ChatTurn;
    use super::*;

    fn image(mime: &str, bytes: &[u8]) -> Media {
        Media::Image { mime: mime.into(), data: Arc::new(bytes.to_vec()) }
    }

    fn two_turn_request(model: &str) -> InferenceRequest {
        InferenceRequest {
            model: model.into(),
            system: "# Fast answer\nAnswer in 1 to 3 lines.".into(),
            turns: vec![
                ChatTurn::user("What does this error mean?", vec![image("image/png", b"\x89PNG-one")]),
                ChatTurn::assistant("A null pointer dereference."),
                ChatTurn::user("And this one?", vec![image("image/jpeg", b"\xff\xd8-two")]),
            ],
            max_output_tokens: 1024,
        }
    }

    #[test]
    fn body_for_a_two_turn_image_conversation_is_exact() {
        let body = build_body(&two_turn_request("claude-haiku-5-5"));
        assert_eq!(
            body,
            json!({
                "model": "claude-haiku-5-5",
                "max_tokens": 1024,
                "stream": true,
                "system": [{
                    "type": "text",
                    "text": "# Fast answer\nAnswer in 1 to 3 lines.",
                    "cache_control": { "type": "ephemeral" },
                }],
                "output_config": { "effort": "low" },
                "messages": [
                    { "role": "user", "content": [
                        { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": base64_encode(b"\x89PNG-one") } },
                        { "type": "text", "text": "What does this error mean?" },
                    ]},
                    { "role": "assistant", "content": [{ "type": "text", "text": "A null pointer dereference." }] },
                    { "role": "user", "content": [
                        { "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": base64_encode(b"\xff\xd8-two") } },
                        { "type": "text", "text": "And this one?" },
                    ]},
                ],
            })
        );
    }

    #[test]
    fn never_sends_sampling_or_budget_parameters() {
        for model in ["claude-haiku-5-5", "claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-4-5"] {
            let body = build_body(&two_turn_request(model));
            let keys: Vec<&str> = body.as_object().unwrap().keys().map(String::as_str).collect();
            for banned in ["temperature", "top_p", "top_k", "thinking", "budget_tokens"] {
                assert!(!keys.contains(&banned), "{model} sent {banned}");
            }
            assert!(!body.to_string().contains("budget_tokens"));
        }
    }

    #[test]
    fn effort_is_low_on_current_haiku_only() {
        assert_eq!(effort_for("claude-haiku-5-5"), Some("low"));
        assert_eq!(effort_for("Claude-Haiku-5-5"), Some("low"));
        assert_eq!(effort_for("claude-opus-5-5"), None);
        assert_eq!(effort_for("claude-sonnet-5-5"), None);
        assert_eq!(effort_for("claude-fable-5-2"), None);
        // These reject the parameter.
        assert_eq!(effort_for("claude-haiku-4-5"), None);
        assert_eq!(effort_for("claude-haiku-4-5-20251001"), None);
        assert_eq!(effort_for("claude-3-5-haiku-20241022"), None);
        assert!(build_body(&two_turn_request("claude-opus-5-5")).get("output_config").is_none());
    }

    #[test]
    fn empty_system_is_omitted_and_awkward_transcripts_are_repaired() {
        let req = InferenceRequest {
            model: "claude-haiku-5-5".into(),
            system: "  ".into(),
            turns: vec![
                ChatTurn::assistant("orphan answer"),
                ChatTurn::user("", vec![image("image/png", b"a")]),
                // An aborted answer (Plan B) leaves an empty assistant turn behind.
                ChatTurn::assistant(""),
                ChatTurn::user("with context", vec![image("image/png", b"a")]),
                ChatTurn::user(
                    "clip",
                    vec![Media::Video { mime: "video/mp4".into(), data: Arc::new(vec![1, 2, 3]), duration_ms: 900 }],
                ),
            ],
            max_output_tokens: 0,
        };
        let body = build_body(&req);
        assert!(body.get("system").is_none());
        assert_eq!(body["max_tokens"], 1);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "same-role turns merge into one user message");
        let content = messages[0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[2]["text"], format!("with context\n\nclip\n{VIDEO_UNSUPPORTED_NOTE}"));
        assert!(!body.to_string().contains("video/mp4"));
    }

    const STREAM: &str = concat!(
        "event: message_start\r\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-haiku-5-5\",\"stop_reason\":null,\"usage\":{\"input_tokens\":12,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":600,\"output_tokens\":1}}}\r\n\r\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hidden reasoning\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"EqQB\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: ping\ndata: {\"type\":\"ping\"}\n\n",
        ": keep-alive comment\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Caf\u{e9} \"}}\n\n",
        "event: some_future_event\ndata: {\"type\":\"some_future_event\",\"x\":1}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"is **red**.\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null,\"stop_details\":null},\"usage\":{\"output_tokens\":42}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );

    #[tokio::test]
    async fn parses_a_recorded_stream_however_it_is_chunked() {
        let items = run_all_splits(Parser::default(), STREAM).await;
        assert_eq!(
            items,
            vec![
                Ok(StreamDelta::Text("Caf\u{e9} ".into())),
                Ok(StreamDelta::Text("is **red**.".into())),
                Ok(StreamDelta::Usage { input_tokens: 612, output_tokens: 42, cached_input_tokens: 600 }),
            ]
        );
    }

    #[tokio::test]
    async fn refusal_is_reported_with_its_explanation() {
        let fixture = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":9,\"output_tokens\":0}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Partial\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\",\"stop_details\":{\"type\":\"refusal\",\"category\":\"cyber\",\"explanation\":\"This request was declined.\"}},\"usage\":{\"output_tokens\":3}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let items = run_all_splits(Parser::default(), fixture).await;
        assert_eq!(
            items,
            vec![
                Ok(StreamDelta::Text("Partial".into())),
                Err(ProviderError::Refused("This request was declined.".into())),
            ]
        );
        // `stop_details` is optional, and so is its explanation.
        assert_eq!(refusal_text(&Value::Null), "no explanation was given");
        assert_eq!(refusal_text(&json!({ "category": "bio" })), "blocked by the provider's safety system (bio)");
    }

    #[tokio::test]
    async fn error_events_mid_stream_map_to_precise_errors() {
        let overloaded = concat!(
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
        );
        let items = run_all_splits(Parser::default(), overloaded).await;
        assert_eq!(text(&items), "Hel");
        let error = items.last().unwrap().clone().unwrap_err();
        assert_eq!(error, ProviderError::Http { status: 529, message: "Overloaded".into() });
        assert!(error.is_retryable());

        let case = |kind: &str| stream_error(&json!({ "type": kind, "message": "m" }));
        assert_eq!(case("authentication_error"), ProviderError::Auth);
        assert_eq!(case("permission_error"), ProviderError::Auth);
        assert_eq!(case("rate_limit_error"), ProviderError::RateLimited);
        assert_eq!(case("api_error"), ProviderError::Http { status: 500, message: "m".into() });
        assert_eq!(case("invalid_request_error"), ProviderError::Http { status: 400, message: "m".into() });
        assert_eq!(case("brand_new_error"), ProviderError::Other("m".into()));
    }

    #[tokio::test]
    async fn a_stream_cut_before_message_stop_still_reports_usage() {
        let cut = STREAM.split("event: message_delta").next().unwrap();
        let items = run(Parser::default(), cut, 9).await;
        assert_eq!(text(&items), "Caf\u{e9} is **red**.");
        assert_eq!(items.last(), Some(&Ok(StreamDelta::Usage { input_tokens: 612, output_tokens: 1, cached_input_tokens: 600 })));
    }

    #[test]
    fn construction_checks_the_key_and_tolerates_base_url_variants() {
        assert!(matches!(new("  ".into(), "https://api.anthropic.com".into()), Err(ProviderError::MissingKey)));
        let provider = new("sk-ant-test".into(), "https://api.anthropic.com/v1/".into()).unwrap();
        assert_eq!(provider.id(), "claude");
        assert!(!provider.supports_video());
    }
}
