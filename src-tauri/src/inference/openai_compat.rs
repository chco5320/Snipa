//! OpenAI-compatible `/chat/completions` streaming: Hermes Agent gateways, OpenRouter, OpenAI,
//! Ollama, LM Studio. The API key is optional (local servers). Owner: WS-3.
//!
//! These servers agree on the request shape and disagree on the details of the stream, so the
//! parser is deliberately forgiving: `usage` may be missing or null, `delta.content` may be
//! null or absent, reasoning deltas are skipped, `[DONE]` is optional, and an error object may
//! arrive inside a 200 stream.

use std::sync::Arc;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};

use super::sse::{self, Item, SseParser};
use super::{
    base64_encode, http, normalized_turns, CancellationToken, ChatRole, DeltaStream, InferenceProvider,
    InferenceRequest, Media, ProviderError, StreamDelta, VIDEO_UNSUPPORTED_NOTE,
};

struct OpenAiCompatProvider {
    url: String,
    api_key: Option<String>,
    /// OpenAI's own endpoint rejects `max_tokens` on current models; everyone else expects it.
    completion_tokens_field: &'static str,
    client: &'static reqwest::Client,
}

pub fn new(base_url: String, api_key: Option<String>) -> Result<Arc<dyn InferenceProvider>, ProviderError> {
    let url = chat_completions_url(&base_url)
        .ok_or_else(|| ProviderError::Other("the OpenAI compatible base URL is not a valid http(s) URL".into()))?;
    let api_key = api_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let completion_tokens_field = completion_tokens_field(&url);
    Ok(Arc::new(OpenAiCompatProvider { client: http::client_for(&url)?, url, api_key, completion_tokens_field }))
}

/// The chat-completions endpoint for a base URL typed by a user: with or without a trailing
/// slash, with or without `/v1`, or already the full endpoint. A bare host gets `/v1`; any
/// other path is kept as given (OpenRouter's `/api/v1`, Gemini's `/v1beta/openai`).
pub(crate) fn chat_completions_url(base_url: &str) -> Option<String> {
    let trimmed = base_url.trim();
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return None;
    }
    let base = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim_end_matches('/');
    Some(if base.ends_with("/chat/completions") {
        base.to_string()
    } else if parsed.path().trim_matches('/').is_empty() {
        format!("{base}/v1/chat/completions")
    } else {
        format!("{base}/chat/completions")
    })
}

/// The `/models` discovery endpoint corresponding to a user-entered base URL.
pub(crate) fn models_url(base_url: &str) -> Option<String> {
    let completions = chat_completions_url(base_url)?;
    completions.strip_suffix("/chat/completions").map(|prefix| format!("{prefix}/models"))
}

pub(crate) fn parse_models_response(value: &Value) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    if let Some(data) = value.get("data").and_then(Value::as_array) {
        for item in data {
            if let Some(id) = item.get("id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                ids.push(id.to_string());
            }
        }
    } else if let Some(models) = value.get("models").and_then(Value::as_array) {
        for item in models {
            if let Some(id) = item.get("name").or_else(|| item.get("id")).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                ids.push(id.to_string());
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// Query `GET <base>/models` on an OpenAI-compatible endpoint so the user can pick exact model IDs.
pub async fn list_models(base_url: &str, api_key: Option<String>) -> Result<Vec<String>, ProviderError> {
    let url = models_url(base_url)
        .ok_or_else(|| ProviderError::Other("The OpenAI-compatible base URL must start with http:// or https://".into()))?;
    let client = http::client_for(&url)?;
    let api_key = api_key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    let cancel = CancellationToken::new();
    let response = http::send(
        || {
            let mut req = client.get(&url).header(ACCEPT, "application/json");
            if let Some(key) = &api_key {
                req = req.header(AUTHORIZATION, format!("Bearer {key}"));
            }
            req
        },
        &cancel,
        http::status_error,
    )
    .await?;
    let bytes = response.bytes().await.map_err(http::network_error)?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ProviderError::Other("The server did not return a JSON model list at /models".into()))?;
    Ok(parse_models_response(&value))
}

fn completion_tokens_field(url: &str) -> &'static str {
    let host = reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase));
    if host.as_deref() == Some("api.openai.com") {
        "max_completion_tokens"
    } else {
        "max_tokens"
    }
}

fn messages(req: &InferenceRequest) -> Vec<Value> {
    let mut messages = Vec::new();
    if !req.system.trim().is_empty() {
        messages.push(json!({ "role": "system", "content": req.system }));
    }
    for turn in normalized_turns(&req.turns) {
        if turn.role == ChatRole::Assistant {
            if !turn.text.trim().is_empty() {
                messages.push(json!({ "role": "assistant", "content": turn.text }));
            }
            continue;
        }
        let mut text = turn.text;
        let mut images = Vec::new();
        for media in &turn.media {
            match media {
                Media::Image { mime, data } => images.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{mime};base64,{}", base64_encode(data)) },
                })),
                Media::Video { .. } => {
                    if !text.trim().is_empty() {
                        text.push('\n');
                    }
                    text.push_str(VIDEO_UNSUPPORTED_NOTE);
                }
            }
        }
        if images.is_empty() {
            // Plain string content keeps text-only local models (no vision template) working.
            messages.push(json!({ "role": "user", "content": text }));
        } else {
            let mut content = Vec::with_capacity(images.len() + 1);
            if !text.trim().is_empty() {
                content.push(json!({ "type": "text", "text": text }));
            }
            content.extend(images);
            messages.push(json!({ "role": "user", "content": content }));
        }
    }
    messages
}

/// The request body. `stream_options.include_usage` asks for the token counts chunk; servers
/// that do not know the option ignore it.
pub(crate) fn build_body(req: &InferenceRequest, completion_tokens_field: &str) -> Value {
    let mut body = json!({
        "model": req.model,
        "stream": true,
        "stream_options": { "include_usage": true },
        "messages": messages(req),
    });
    body[completion_tokens_field] = json!(req.max_output_tokens.max(1));
    body
}

/// An `error` value found in a stream chunk or a 200 JSON body. `code` is an HTTP status on
/// OpenRouter and a string such as `rate_limit_exceeded` on OpenAI.
fn embedded_error(error: &Value) -> ProviderError {
    let message = http::error_message_from_value(&json!({ "error": error }))
        .unwrap_or_else(|| "the provider reported an error".to_string());
    let code = &error["code"];
    let status = code.as_u64().or_else(|| code.as_str().and_then(|c| c.parse().ok())).filter(|c| (400..600).contains(c));
    let label = format!(
        "{} {}",
        code.as_str().unwrap_or_default(),
        error.get("type").and_then(Value::as_str).unwrap_or_default()
    )
    .to_ascii_lowercase();
    match status {
        Some(401 | 403) => ProviderError::Auth,
        Some(429) => ProviderError::RateLimited,
        Some(status) => ProviderError::Http { status: status as u16, message },
        None if label.contains("rate_limit") => ProviderError::RateLimited,
        None if label.contains("invalid_api_key") || label.contains("authentication") => ProviderError::Auth,
        None => ProviderError::Other(message),
    }
}

fn usage_delta(usage: &Value) -> Option<StreamDelta> {
    let input = usage.get("prompt_tokens").and_then(Value::as_u64);
    let output = usage.get("completion_tokens").and_then(Value::as_u64);
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(StreamDelta::Usage {
        input_tokens: input.unwrap_or(0),
        output_tokens: output.unwrap_or(0),
        cached_input_tokens: usage["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0),
    })
}

/// Maps chat-completion chunks to deltas. Forwards `delta.content` only; `reasoning`,
/// `reasoning_content`, tool calls and role-only chunks are skipped.
#[derive(Clone, Default)]
pub(crate) struct Parser {
    refusal: String,
}

impl Parser {
    fn on_chunk(&mut self, chunk: &Value, out: &mut Vec<Item>) {
        if let Some(error) = chunk.get("error").filter(|e| !e.is_null()) {
            out.push(Err(embedded_error(error)));
            return;
        }
        if let Some(choice) = chunk["choices"].get(0) {
            // Streaming chunks carry `delta`; a non-streamed body carries `message`.
            let delta = if choice["delta"].is_object() { &choice["delta"] } else { &choice["message"] };
            if let Some(text) = delta["content"].as_str().filter(|t| !t.is_empty()) {
                out.push(Ok(StreamDelta::Text(text.to_string())));
            }
            if let Some(refusal) = delta["refusal"].as_str() {
                self.refusal.push_str(refusal);
            }
            if choice["finish_reason"] == "content_filter" {
                let reason = if self.refusal.trim().is_empty() {
                    "blocked by the provider's content filter".to_string()
                } else {
                    std::mem::take(&mut self.refusal)
                };
                out.push(Err(ProviderError::Refused(reason)));
                return;
            }
        }
        if let Some(usage) = usage_delta(&chunk["usage"]) {
            out.push(Ok(usage));
        }
    }

    fn finish(&mut self, out: &mut Vec<Item>) {
        let refusal = std::mem::take(&mut self.refusal);
        if !refusal.trim().is_empty() {
            out.push(Err(ProviderError::Refused(refusal.trim().to_string())));
        }
    }
}

impl SseParser for Parser {
    fn on_event(&mut self, _event: &str, data: &str, out: &mut Vec<Item>) -> bool {
        let data = data.trim();
        if data == "[DONE]" {
            self.finish(out);
            return true;
        }
        if let Ok(chunk) = serde_json::from_str::<Value>(data) {
            self.on_chunk(&chunk, out);
        }
        false
    }

    fn on_end(&mut self, out: &mut Vec<Item>) {
        self.finish(out);
    }
}

/// Some gateways answer a streaming request with one plain JSON document (often an error
/// object under a 200). Treat it as a one-chunk stream.
async fn json_body_stream(response: reqwest::Response, cancel: CancellationToken) -> Result<DeltaStream, ProviderError> {
    let body = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
        body = response.bytes() => body.map_err(http::network_error)?,
    };
    let value: Value = serde_json::from_slice(&body)
        .map_err(|_| ProviderError::Other("the server answered with something that is not a chat completion".into()))?;
    let mut parser = Parser::default();
    let mut items = Vec::new();
    parser.on_chunk(&value, &mut items);
    parser.finish(&mut items);
    if let Some(position) = items.iter().position(Result::is_err) {
        items.truncate(position + 1);
    }
    Ok(Box::pin(futures::stream::iter(items)))
}

#[async_trait]
impl InferenceProvider for OpenAiCompatProvider {
    fn id(&self) -> &'static str {
        "openai_compat"
    }

    fn supports_video(&self) -> bool {
        false
    }

    async fn stream(&self, req: InferenceRequest, cancel: CancellationToken) -> Result<DeltaStream, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        if req.model.trim().is_empty() {
            return Err(ProviderError::Other("Set a model name for the OpenAI compatible provider".into()));
        }
        let body = build_body(&req, self.completion_tokens_field);
        if !body["messages"].as_array().is_some_and(|m| m.iter().any(|m| m["role"] == "user")) {
            return Err(ProviderError::Other("the request has no user message".into()));
        }
        let body = bytes::Bytes::from(serde_json::to_vec(&body).map_err(|e| ProviderError::Other(e.to_string()))?);
        let response = http::send(
            || {
                let mut request = self
                    .client
                    .post(&self.url)
                    .header(CONTENT_TYPE, "application/json")
                    .header(ACCEPT, "text/event-stream")
                    .body(body.clone());
                if let Some(key) = &self.api_key {
                    request = request.header(AUTHORIZATION, format!("Bearer {key}"));
                }
                request
            },
            &cancel,
            http::status_error,
        )
        .await?;
        let is_json = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim_start().to_ascii_lowercase().starts_with("application/json"));
        if is_json {
            return json_body_stream(response, cancel).await;
        }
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

    #[test]
    fn base_urls_normalize_to_the_chat_completions_endpoint() {
        let cases = [
            ("https://api.openai.com/v1", "https://api.openai.com/v1/chat/completions"),
            ("https://api.openai.com/v1/", "https://api.openai.com/v1/chat/completions"),
            ("https://api.openai.com", "https://api.openai.com/v1/chat/completions"),
            ("https://api.openai.com/", "https://api.openai.com/v1/chat/completions"),
            ("http://localhost:11434/v1", "http://localhost:11434/v1/chat/completions"),
            ("http://localhost:11434", "http://localhost:11434/v1/chat/completions"),
            ("  http://127.0.0.1:1234/v1//  ", "http://127.0.0.1:1234/v1/chat/completions"),
            ("https://openrouter.ai/api/v1", "https://openrouter.ai/api/v1/chat/completions"),
            (
                "https://generativelanguage.googleapis.com/v1beta/openai/",
                "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
            ),
            ("http://[::1]:8080/v1/chat/completions", "http://[::1]:8080/v1/chat/completions"),
        ];
        for (input, expected) in cases {
            assert_eq!(chat_completions_url(input).as_deref(), Some(expected), "{input}");
        }
        for bad in ["", "localhost:11434", "ftp://host/v1", "not a url"] {
            assert_eq!(chat_completions_url(bad), None, "{bad}");
            assert_eq!(models_url(bad), None, "{bad}");
        }
        assert_eq!(models_url("https://api.openai.com/v1").as_deref(), Some("https://api.openai.com/v1/models"));
        assert_eq!(models_url("https://api.openai.com").as_deref(), Some("https://api.openai.com/v1/models"));
        assert_eq!(models_url("https://api.openai.com/v1/chat/completions").as_deref(), Some("https://api.openai.com/v1/models"));
        assert_eq!(models_url("https://openrouter.ai/api/v1").as_deref(), Some("https://openrouter.ai/api/v1/models"));
        assert_eq!(
            parse_models_response(&json!({ "data": [{ "id": "gpt-4o" }, { "id": "gpt-4o-mini" }, { "id": "gpt-4o" }] })),
            vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()]
        );
        assert_eq!(
            parse_models_response(&json!({ "models": [{ "name": "qwen2.5vl" }] })),
            vec!["qwen2.5vl".to_string()]
        );
        assert!(matches!(new("nonsense".into(), None), Err(ProviderError::Other(_))));
    }

    #[test]
    fn body_for_a_two_turn_image_conversation_is_exact() {
        let req = InferenceRequest {
            model: "qwen2.5vl".into(),
            system: "Answer in 1 to 3 lines.".into(),
            turns: vec![
                ChatTurn::user("What does this error mean?", vec![image("image/png", b"\x89PNG-one")]),
                ChatTurn::assistant("A null pointer dereference."),
                ChatTurn::user("And this one?", vec![image("image/webp", b"RIFF-two")]),
            ],
            max_output_tokens: 512,
        };
        let body = build_body(&req, "max_tokens");
        assert_eq!(
            body,
            json!({
                "model": "qwen2.5vl",
                "stream": true,
                "stream_options": { "include_usage": true },
                "max_tokens": 512,
                "messages": [
                    { "role": "system", "content": "Answer in 1 to 3 lines." },
                    { "role": "user", "content": [
                        { "type": "text", "text": "What does this error mean?" },
                        { "type": "image_url", "image_url": { "url": format!("data:image/png;base64,{}", base64_encode(b"\x89PNG-one")) } },
                    ]},
                    { "role": "assistant", "content": "A null pointer dereference." },
                    { "role": "user", "content": [
                        { "type": "text", "text": "And this one?" },
                        { "type": "image_url", "image_url": { "url": format!("data:image/webp;base64,{}", base64_encode(b"RIFF-two")) } },
                    ]},
                ],
            })
        );
        for banned in ["temperature", "top_p", "top_k"] {
            assert!(body.get(banned).is_none());
        }
    }

    #[test]
    fn body_details_follow_the_endpoint_and_the_turn() {
        assert_eq!(completion_tokens_field("https://api.openai.com/v1/chat/completions"), "max_completion_tokens");
        assert_eq!(completion_tokens_field("https://openrouter.ai/api/v1/chat/completions"), "max_tokens");
        assert_eq!(completion_tokens_field("http://localhost:11434/v1/chat/completions"), "max_tokens");
        let req = InferenceRequest {
            model: "gpt-x".into(),
            system: String::new(),
            turns: vec![
                ChatTurn::user("", vec![image("image/png", b"only-image")]),
                ChatTurn::assistant("ok"),
                ChatTurn::user(
                    "text only",
                    vec![Media::Video { mime: "video/mp4".into(), data: Arc::new(vec![9]), duration_ms: 1 }],
                ),
            ],
            max_output_tokens: 64,
        };
        let body = build_body(&req, "max_completion_tokens");
        assert_eq!(body["max_completion_tokens"], 64);
        assert!(body.get("max_tokens").is_none());
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3, "no system message when the protocol is empty");
        assert_eq!(messages[0]["content"].as_array().unwrap().len(), 1, "no empty text part");
        assert_eq!(messages[2]["content"], format!("text only\n{VIDEO_UNSUPPORTED_NOTE}"));
    }

    const OPENAI_STREAM: &str = concat!(
        "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\",\"refusal\":null},\"finish_reason\":null}],\"usage\":null}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"The square \"},\"finish_reason\":null}],\"usage\":null}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"is bl\u{e5}.\"},\"finish_reason\":null}],\"usage\":null}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":null}\n\n",
        "data: {\"id\":\"chatcmpl-1\",\"choices\":[],\"usage\":{\"prompt_tokens\":1105,\"completion_tokens\":7,\"total_tokens\":1112,\"prompt_tokens_details\":{\"cached_tokens\":1024}}}\n\n",
        "data: [DONE]\n\n",
    );

    #[tokio::test]
    async fn parses_an_openai_stream_however_it_is_chunked() {
        let items = run_all_splits(Parser::default(), OPENAI_STREAM).await;
        assert_eq!(
            items,
            vec![
                Ok(StreamDelta::Text("The square ".into())),
                Ok(StreamDelta::Text("is bl\u{e5}.".into())),
                Ok(StreamDelta::Usage { input_tokens: 1105, output_tokens: 7, cached_input_tokens: 1024 }),
            ]
        );
    }

    #[tokio::test]
    async fn tolerates_gateway_and_local_server_quirks() {
        // OpenRouter: processing comments, reasoning deltas, `content: null`, CRLF.
        let openrouter = concat!(
            ": OPENROUTER PROCESSING\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":null,\"reasoning\":\"thinking about it\"}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"more thinking\"}}]}\r\n\r\n",
            ": OPENROUTER PROCESSING\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Blue\"},\"finish_reason\":null}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":1}}\r\n\r\n",
            "data: [DONE]\r\n\r\n",
        );
        let items = run_all_splits(Parser::default(), openrouter).await;
        assert_eq!(
            items,
            vec![
                Ok(StreamDelta::Text("Blue".into())),
                Ok(StreamDelta::Usage { input_tokens: 10, output_tokens: 1, cached_input_tokens: 0 }),
            ]
        );

        // A local server that never sends usage or `[DONE]`, plus a line that is not JSON.
        let local = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Gr\"}}]}\n\n",
            "data: not json at all\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"een\"},\"finish_reason\":\"stop\"}]}\n\n",
        );
        let items = run_all_splits(Parser::default(), local).await;
        assert_eq!(items, vec![Ok(StreamDelta::Text("Gr".into())), Ok(StreamDelta::Text("een".into()))]);
    }

    #[tokio::test]
    async fn error_objects_inside_a_200_stream_are_mapped() {
        let fixture = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Par\"}}]}\n\n",
            "data: {\"error\":{\"message\":\"Provider returned error\",\"code\":502}}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"tial\"}}]}\n\n",
        );
        let items = run_all_splits(Parser::default(), fixture).await;
        assert_eq!(text(&items), "Par");
        assert_eq!(items.last(), Some(&Err(ProviderError::Http { status: 502, message: "Provider returned error".into() })));

        assert_eq!(embedded_error(&json!({ "message": "slow down", "code": 429 })), ProviderError::RateLimited);
        assert_eq!(embedded_error(&json!({ "message": "bad key", "code": 401 })), ProviderError::Auth);
        assert_eq!(embedded_error(&json!({ "message": "x", "code": "rate_limit_exceeded" })), ProviderError::RateLimited);
        assert_eq!(embedded_error(&json!({ "message": "x", "code": "invalid_api_key" })), ProviderError::Auth);
        assert_eq!(embedded_error(&json!({ "message": "x", "type": "authentication_error" })), ProviderError::Auth);
        assert_eq!(embedded_error(&json!("model not found")), ProviderError::Other("model not found".into()));
        assert_eq!(embedded_error(&json!({ "message": "odd", "code": "weird" })), ProviderError::Other("odd".into()));
    }

    #[tokio::test]
    async fn content_filter_and_refusals_become_refused() {
        let filtered = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\ndata: [DONE]\n\n";
        let items = run(Parser::default(), filtered, 11).await;
        assert_eq!(items, vec![Err(ProviderError::Refused("blocked by the provider's content filter".into()))]);

        let refusal = concat!(
            "data: {\"choices\":[{\"delta\":{\"refusal\":\"I can't \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"refusal\":\"help with that.\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        let items = run_all_splits(Parser::default(), refusal).await;
        assert_eq!(items, vec![Err(ProviderError::Refused("I can't help with that.".into()))]);
    }

    #[test]
    fn a_non_streamed_completion_body_parses_like_one_chunk() {
        let body = json!({
            "choices": [{ "index": 0, "message": { "role": "assistant", "content": "Red" }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 1 },
        });
        let mut parser = Parser::default();
        let mut items = Vec::new();
        parser.on_chunk(&body, &mut items);
        assert_eq!(
            items,
            vec![
                Ok(StreamDelta::Text("Red".into())),
                Ok(StreamDelta::Usage { input_tokens: 5, output_tokens: 1, cached_input_tokens: 0 }),
            ]
        );
    }
}
