//! WS-3: the three API providers against a local mock server that speaks each provider's
//! streaming format and records what it received. Nothing here leaves the machine.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::Method;
use axum::response::Response;
use base64::Engine as _;
use futures::StreamExt;
use parking_lot::Mutex;
use serde_json::{json, Value};
use snipa_lib::inference::gemini::{self, GeminiOptions};
use snipa_lib::inference::{
    CancellationToken, ChatTurn, Endpoints, InferenceProvider, InferenceRequest, KeySource, Media, ProviderError,
    Router, StreamDelta,
};
use snipa_lib::ipc::{PrivacySettings, ProviderId, ProvidersSettings};
use tokio_stream::wrappers::ReceiverStream;

const PROTOCOL: &str = "# Fast answer\nAnswer in 1 to 3 lines.";
const WORDS: &[&str] = &["The ", "build ", "failed ", "on ", "line 12."];
const FILE_NAME: &str = "files/clip1";
const FILE_URI: &str = "https://mock.invalid/v1beta/files/clip1";
/// Every mock answer reports the same token counts, in its provider's own wire shape.
const USAGE: StreamDelta = StreamDelta::Usage { input_tokens: 312, output_tokens: 7, cached_input_tokens: 300 };

/// One runtime for the whole file, as in the app: the providers share a pooled HTTP client,
/// and a pool must not outlive the runtime its connections were opened on.
fn rt() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("tokio runtime")
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Claude,
    Gemini,
    OpenAi,
}

const KINDS: [Kind; 3] = [Kind::Claude, Kind::Gemini, Kind::OpenAi];

impl Kind {
    fn id(self) -> ProviderId {
        match self {
            Kind::Claude => ProviderId::Claude,
            Kind::Gemini => ProviderId::Gemini,
            Kind::OpenAi => ProviderId::OpenaiCompat,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Kind::Claude => "sk-ant-test-key",
            Kind::Gemini => "AIza-test-key",
            Kind::OpenAi => "sk-openai-test-key",
        }
    }

    fn model(self) -> &'static str {
        match self {
            Kind::Claude => "claude-haiku-5-5",
            Kind::Gemini => "gemini-flash-latest",
            Kind::OpenAi => "local-vision-model",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Kind::Claude => "/v1/messages",
            Kind::Gemini => "/v1beta/models/gemini-flash-latest:streamGenerateContent",
            Kind::OpenAi => "/v1/chat/completions",
        }
    }

    fn of_path(path: &str) -> Option<Kind> {
        if path == "/v1/messages" {
            Some(Kind::Claude)
        } else if path.ends_with(":streamGenerateContent") {
            Some(Kind::Gemini)
        } else if path.ends_with("/chat/completions") {
            Some(Kind::OpenAi)
        } else {
            None
        }
    }

    /// The answer as the provider would stream it, one network write per element. The last
    /// element is what tells the client the answer is complete.
    fn frames(self, words: &[&str]) -> Vec<String> {
        let mut frames = Vec::new();
        match self {
            Kind::Claude => {
                frames.push(format!(
                    "event: message_start\ndata: {}\n\nevent: content_block_start\ndata: {}\n\nevent: ping\ndata: {}\n\n",
                    json!({"type": "message_start", "message": {
                        "id": "msg_01", "type": "message", "role": "assistant", "model": "claude-haiku-5-5",
                        "content": [], "stop_reason": null,
                        "usage": {"input_tokens": 12, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 300, "output_tokens": 1},
                    }}),
                    json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                    json!({"type": "ping"}),
                ));
                for word in words {
                    frames.push(format!(
                        "event: content_block_delta\ndata: {}\n\n",
                        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": word}}),
                    ));
                }
                frames.push(format!(
                    "event: content_block_stop\ndata: {}\n\nevent: message_delta\ndata: {}\n\nevent: message_stop\ndata: {}\n\n",
                    json!({"type": "content_block_stop", "index": 0}),
                    json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 7}}),
                    json!({"type": "message_stop"}),
                ));
            }
            Kind::Gemini => {
                // Gemini's SSE uses CRLF line endings.
                frames.push(format!(
                    "data: {}\r\n\r\n",
                    json!({"candidates": [{"content": {"role": "model", "parts": [{"text": "Reading the capture.", "thought": true}]}, "index": 0}]}),
                ));
                for (index, word) in words.iter().enumerate() {
                    let mut chunk = json!({
                        "candidates": [{"content": {"role": "model", "parts": [{"text": word}]}, "index": 0}],
                        "usageMetadata": {"promptTokenCount": 312, "candidatesTokenCount": index + 1, "totalTokenCount": 313 + index},
                        "modelVersion": "gemini-3.8-flash",
                    });
                    if index + 1 == words.len() {
                        chunk["candidates"][0]["finishReason"] = json!("STOP");
                        chunk["usageMetadata"] = json!({
                            "promptTokenCount": 312, "candidatesTokenCount": 5, "thoughtsTokenCount": 2,
                            "cachedContentTokenCount": 300, "totalTokenCount": 319,
                        });
                    }
                    frames.push(format!("data: {chunk}\r\n\r\n"));
                }
            }
            Kind::OpenAi => {
                frames.push(format!(
                    ": keep-alive\n\ndata: {}\n\n",
                    json!({"id": "c1", "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": null}]}),
                ));
                for word in words {
                    frames.push(format!(
                        "data: {}\n\n",
                        json!({"id": "c1", "object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"content": word}, "finish_reason": null}]}),
                    ));
                }
                frames.push(format!(
                    "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                    json!({"id": "c1", "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
                    json!({"id": "c1", "choices": [], "usage": {"prompt_tokens": 312, "completion_tokens": 7, "total_tokens": 319, "prompt_tokens_details": {"cached_tokens": 300}}}),
                ));
            }
        }
        frames
    }

    fn error_body(self, status: u16, message: &str) -> String {
        match self {
            Kind::Claude => json!({"type": "error", "error": {"type": "api_error", "message": message}, "request_id": "req_011"}),
            Kind::Gemini => json!({"error": {"code": status, "message": message, "status": "INTERNAL"}}),
            Kind::OpenAi => json!({"error": {"message": message, "type": "server_error", "param": null, "code": null}}),
        }
        .to_string()
    }
}

#[derive(Clone)]
enum Reply {
    /// Stream the whole answer, pausing `gap` between network writes.
    Answer { words: &'static [&'static str], gap: Duration },
    /// Stream everything but the final frame, then hold the connection open.
    Stall { words: &'static [&'static str], gap: Duration },
    /// Stream everything but the final frame, then cut the connection.
    Abort { words: &'static [&'static str], gap: Duration },
    /// Accept the request and never answer.
    Silent,
    Fail { status: u16, content_type: &'static str, body: String },
}

#[derive(Clone, Debug)]
struct Recorded {
    method: Method,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Recorded {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("the request body is JSON")
    }
}

struct Mock {
    addr: SocketAddr,
    reply: Reply,
    /// The uploaded file reports `ACTIVE` from this poll on.
    file_ready_after_polls: usize,
    file_polls: AtomicUsize,
    requests: Mutex<Vec<Recorded>>,
    /// (first write, last write) of every answer streamed to its end.
    spans: Mutex<Vec<(Instant, Instant)>>,
    /// When the server saw a client go away before its answer was complete.
    hangups: Mutex<Vec<Instant>>,
}

impl Mock {
    async fn start(reply: Reply) -> Arc<Mock> {
        Mock::start_with_files(reply, 2).await
    }

    async fn start_with_files(reply: Reply, file_ready_after_polls: usize) -> Arc<Mock> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind a loopback port");
        let mock = Arc::new(Mock {
            addr: listener.local_addr().expect("local address"),
            reply,
            file_ready_after_polls,
            file_polls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            spans: Mutex::new(Vec::new()),
            hangups: Mutex::new(Vec::new()),
        });
        let app = axum::Router::new().fallback(handle).with_state(mock.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        mock
    }

    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().clone()
    }

    fn requests_to(&self, method: Method, path: &str) -> Vec<Recorded> {
        self.requests().into_iter().filter(|r| r.method == method && r.path == path).collect()
    }

    fn hangup(&self) -> Option<Instant> {
        self.hangups.lock().first().copied()
    }
}

/// Records a hang-up if the handler is dropped before it answered (the client went away).
struct Unanswered(Arc<Mock>);

impl Drop for Unanswered {
    fn drop(&mut self) {
        self.0.hangups.lock().push(Instant::now());
    }
}

fn json_response(status: u16, body: Value) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("response")
}

fn file_resource(state: &str) -> Value {
    json!({"name": FILE_NAME, "uri": FILE_URI, "mimeType": "video/mp4", "state": state})
}

async fn handle(State(mock): State<Arc<Mock>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap_or_default();
    let path = parts.uri.path().to_string();
    mock.requests.lock().push(Recorded {
        method: parts.method.clone(),
        path: path.clone(),
        query: parts.uri.query().unwrap_or_default().to_string(),
        headers: parts
            .headers
            .iter()
            .map(|(name, value)| (name.as_str().to_string(), value.to_str().unwrap_or_default().to_string()))
            .collect(),
        body: body.to_vec(),
    });

    match (&parts.method, path.as_str()) {
        (&Method::HEAD, _) => return Response::new(Body::empty()),
        (&Method::POST, "/upload/v1beta/files") => {
            return Response::builder()
                .header("x-goog-upload-url", format!("{}/upload-session/s1", mock.base()))
                .header("x-goog-upload-status", "active")
                .body(Body::empty())
                .expect("response");
        }
        (&Method::POST, "/upload-session/s1") => return json_response(200, json!({"file": file_resource("PROCESSING")})),
        (&Method::GET, "/v1beta/files/clip1") => {
            let poll = mock.file_polls.fetch_add(1, Ordering::SeqCst) + 1;
            let state = if poll >= mock.file_ready_after_polls { "ACTIVE" } else { "PROCESSING" };
            return json_response(200, file_resource(state));
        }
        (&Method::DELETE, "/v1beta/files/clip1") => return json_response(200, json!({})),
        _ => {}
    }
    let Some(kind) = Kind::of_path(&path) else {
        return json_response(404, json!({"error": {"message": "no such route on the mock"}}));
    };

    let (words, gap, complete, cut) = match mock.reply.clone() {
        Reply::Fail { status, content_type, body } => {
            return Response::builder()
                .status(status)
                .header("content-type", content_type)
                .body(Body::from(body))
                .expect("response");
        }
        Reply::Silent => {
            let _unanswered = Unanswered(mock.clone());
            tokio::time::sleep(Duration::from_secs(30)).await;
            return Response::new(Body::empty());
        }
        Reply::Answer { words, gap } => (words, gap, true, false),
        Reply::Stall { words, gap } => (words, gap, false, false),
        Reply::Abort { words, gap } => (words, gap, false, true),
    };
    let mut frames = kind.frames(words);
    if !complete {
        frames.pop();
    }
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(1);
    tokio::spawn(async move {
        let started = Instant::now();
        for (index, frame) in frames.into_iter().enumerate() {
            if index > 0 {
                tokio::time::sleep(gap).await;
            }
            if tx.send(Ok(Bytes::from(frame))).await.is_err() {
                mock.hangups.lock().push(Instant::now());
                return;
            }
        }
        if complete {
            mock.spans.lock().push((started, Instant::now()));
        } else if cut {
            tokio::time::sleep(gap).await;
            let _ = tx.send(Err(std::io::Error::other("mock cut the connection"))).await;
        } else {
            // The body is dropped when the connection closes.
            tx.closed().await;
            mock.hangups.lock().push(Instant::now());
        }
    });
    Response::builder()
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .body(Body::from_stream(ReceiverStream::new(rx)))
        .expect("response")
}

struct Keys(HashMap<String, String>);

impl KeySource for Keys {
    fn get(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

fn settings_for(mock: &Mock) -> ProvidersSettings {
    let mut settings = ProvidersSettings::default();
    settings.openai_compat.base_url = format!("{}/v1", mock.base());
    settings.openai_compat.fast = Kind::OpenAi.model().into();
    settings
}

fn router_for(mock: &Mock, with_keys: &[Kind]) -> Router {
    let keys = with_keys.iter().map(|kind| (kind.id().as_str().to_string(), kind.key().to_string())).collect();
    Router::new(Arc::new(Keys(keys)), Endpoints { gemini: mock.base(), claude: mock.base() })
}

/// The provider as the app builds it: through the router, from settings and stored keys.
fn provider(kind: Kind, mock: &Mock) -> Arc<dyn InferenceProvider> {
    router_for(mock, &KINDS)
        .provider(kind.id(), &settings_for(mock), &PrivacySettings::default())
        .expect("the provider is ready")
}

fn pixels(seed: usize, len: usize) -> Arc<Vec<u8>> {
    Arc::new((0..len).map(|i| ((i * 31 + seed * 7 + i / 251) % 256) as u8).collect())
}

fn text_request(kind: Kind) -> InferenceRequest {
    InferenceRequest {
        model: kind.model().into(),
        system: PROTOCOL.into(),
        turns: vec![ChatTurn::user("Why did it fail?", Vec::new())],
        max_output_tokens: 512,
    }
}

fn image_request(kind: Kind, first: &Arc<Vec<u8>>, second: &Arc<Vec<u8>>) -> InferenceRequest {
    InferenceRequest {
        model: kind.model().into(),
        system: PROTOCOL.into(),
        turns: vec![
            ChatTurn::user("What is on screen?", vec![Media::Image { mime: "image/png".into(), data: first.clone() }]),
            ChatTurn::assistant("A stack trace."),
            ChatTurn::user("And now?", vec![Media::Image { mime: "image/jpeg".into(), data: second.clone() }]),
        ],
        max_output_tokens: 512,
    }
}

fn video_request(clip: &Arc<Vec<u8>>) -> InferenceRequest {
    InferenceRequest {
        model: Kind::Gemini.model().into(),
        system: PROTOCOL.into(),
        turns: vec![ChatTurn::user(
            "What happens in this recording?",
            vec![Media::Video { mime: "video/mp4".into(), data: clip.clone(), duration_ms: 4000 }],
        )],
        max_output_tokens: 512,
    }
}

type Timed = Vec<(Instant, Result<StreamDelta, ProviderError>)>;

/// Run one request to the end of its stream, noting when each item arrived.
async fn collect(provider: &Arc<dyn InferenceProvider>, request: InferenceRequest) -> Result<Timed, ProviderError> {
    let mut stream = provider.stream(request, CancellationToken::new()).await?;
    let mut items = Vec::new();
    while let Some(item) = stream.next().await {
        items.push((Instant::now(), item));
    }
    Ok(items)
}

fn deltas(items: &Timed) -> Vec<Result<StreamDelta, ProviderError>> {
    items.iter().map(|(_, item)| item.clone()).collect()
}

fn full_answer(words: &[&str]) -> Vec<Result<StreamDelta, ProviderError>> {
    words.iter().map(|word| Ok(StreamDelta::Text(word.to_string()))).chain([Ok(USAGE)]).collect()
}

/// Every base64 attachment in a request body, decoded, in document order.
fn attachments(value: &Value, out: &mut Vec<Vec<u8>>) {
    let decode = |text: &str| base64::engine::general_purpose::STANDARD.decode(text).expect("valid base64");
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                match (key.as_str(), inner) {
                    ("data", Value::String(text)) => out.push(decode(text)),
                    ("url", Value::String(text)) if text.starts_with("data:") => {
                        out.push(decode(text.split_once("base64,").expect("a base64 data URL").1));
                    }
                    _ => attachments(inner, out),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| attachments(item, out)),
        _ => {}
    }
}

async fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[test]
fn deltas_arrive_in_order_while_the_server_is_still_writing() {
    rt().block_on(async {
        let gap = Duration::from_millis(60);
        for kind in KINDS {
            let mock = Mock::start(Reply::Answer { words: WORDS, gap }).await;
            let items = collect(&provider(kind, &mock), text_request(kind)).await.expect("the stream opens");
            assert_eq!(deltas(&items), full_answer(WORDS), "{kind:?}");

            let (_, server_done) = mock.spans.lock()[0];
            let first = items[0].0;
            let last_text = items[WORDS.len() - 1].0;
            assert!(
                first + gap * 2 < server_done,
                "{kind:?}: the first delta must arrive long before the server finishes writing"
            );
            let spread = last_text - first;
            assert!(
                spread >= gap * (WORDS.len() as u32 - 1) * 6 / 10,
                "{kind:?}: deltas arrived in a burst ({spread:?}), not as they were written"
            );
            println!(
                "{kind:?}: first delta {:?} before the server finished; {} deltas spread over {spread:?}",
                server_done - first,
                WORDS.len()
            );
        }
    });
}

#[test]
fn requests_carry_the_right_auth_the_protocol_and_intact_images() {
    rt().block_on(async {
        let first = pixels(1, 48_001);
        let second = pixels(2, 20_000);
        for kind in KINDS {
            let mock = Mock::start(Reply::Answer { words: WORDS, gap: Duration::ZERO }).await;
            let items = collect(&provider(kind, &mock), image_request(kind, &first, &second)).await.expect("stream");
            assert_eq!(deltas(&items), full_answer(WORDS), "{kind:?}");

            let requests = mock.requests();
            assert_eq!(requests.len(), 1, "{kind:?}: exactly one request");
            let request = &requests[0];
            assert_eq!(request.method, Method::POST);
            assert_eq!(request.path, kind.path(), "{kind:?}");
            assert_eq!(request.header("content-type"), Some("application/json"));
            assert!(request.header("user-agent").is_some_and(|agent| agent.starts_with("Snipa/")));
            let body = request.json();

            match kind {
                Kind::Claude => {
                    assert_eq!(request.header("x-api-key"), Some(kind.key()));
                    assert_eq!(request.header("anthropic-version"), Some("2026-10-21"));
                    assert_eq!(request.header("authorization"), None);
                    assert_eq!(request.query, "");
                    assert_eq!(body["stream"], true);
                    assert_eq!(
                        body["system"],
                        json!([{"type": "text", "text": PROTOCOL, "cache_control": {"type": "ephemeral"}}])
                    );
                    assert_eq!(body["messages"].as_array().map(Vec::len), Some(3));
                }
                Kind::Gemini => {
                    assert_eq!(request.header("x-goog-api-key"), Some(kind.key()));
                    assert_eq!(request.header("authorization"), None);
                    assert_eq!(request.query, "alt=sse", "the key travels in a header, never in the URL");
                    assert_eq!(body["systemInstruction"], json!({"parts": [{"text": PROTOCOL}]}));
                    assert_eq!(body["contents"].as_array().map(Vec::len), Some(3));
                }
                Kind::OpenAi => {
                    assert_eq!(request.header("authorization"), Some("Bearer sk-openai-test-key"));
                    assert_eq!(request.query, "");
                    assert_eq!(body["stream"], true);
                    assert_eq!(body["messages"][0], json!({"role": "system", "content": PROTOCOL}));
                    assert_eq!(body["messages"].as_array().map(Vec::len), Some(4));
                }
            }
            let text = body.to_string();
            for forbidden in ["temperature", "top_p", "top_k", "topP", "topK", "budget_tokens", "thinkingBudget"] {
                assert!(!text.contains(forbidden), "{kind:?} sent {forbidden}");
            }
            for secret in KINDS.map(Kind::key) {
                assert!(!text.contains(secret), "{kind:?}: a key leaked into the body");
            }

            let mut received = Vec::new();
            attachments(&body, &mut received);
            assert_eq!(received.len(), 2, "{kind:?}: both captures were sent");
            assert!(received[0] == *first && received[1] == *second, "{kind:?}: image bytes changed in transit");
        }
    });
}

#[test]
fn http_failures_map_to_precise_errors() {
    async fn failure(kind: Kind, status: u16, content_type: &'static str, body: String) -> (ProviderError, usize) {
        let mock = Mock::start(Reply::Fail { status, content_type, body }).await;
        let error = match collect(&provider(kind, &mock), text_request(kind)).await {
            Err(error) => error,
            Ok(items) => panic!("{kind:?} {status}: expected an error, got {:?}", deltas(&items)),
        };
        (error, mock.requests().len())
    }

    rt().block_on(async {
        const JSON: &str = "application/json";
        for kind in KINDS {
            for status in [401, 403] {
                let (error, sent) = failure(kind, status, JSON, kind.error_body(status, "bad credentials")).await;
                assert_eq!((error, sent), (ProviderError::Auth, 1), "{kind:?} {status}");
            }

            let (error, sent) = failure(kind, 429, JSON, kind.error_body(429, "slow down")).await;
            assert_eq!((error.clone(), sent), (ProviderError::RateLimited, 1), "{kind:?} 429");
            assert!(error.is_retryable());

            let (error, sent) = failure(kind, 400, JSON, kind.error_body(400, "max_tokens is too large")).await;
            assert_eq!(
                (error.clone(), sent),
                (ProviderError::Http { status: 400, message: "max_tokens is too large".into() }, 1),
                "{kind:?} 400"
            );
            assert!(!error.is_retryable());

            // A proxy's HTML error page must never reach the user as the message.
            let (error, _) = failure(kind, 404, "text/html", "<html><body>nginx says no</body></html>".into()).await;
            assert_eq!(error, ProviderError::Http { status: 404, message: "Not Found".into() }, "{kind:?} 404");

            let started = Instant::now();
            let (error, sent) = failure(kind, 500, JSON, kind.error_body(500, "Internal server error")).await;
            assert_eq!(
                error,
                ProviderError::Http { status: 500, message: "Internal server error".into() },
                "{kind:?} 500"
            );
            assert!(error.is_retryable());
            assert_eq!(sent, 3, "{kind:?}: a 5xx is retried twice before it is reported");
            println!("{kind:?}: 500 reported after {sent} attempts in {:?}", started.elapsed());
        }

        let invalid_key = json!({"error": {
            "code": 400, "message": "API key not valid. Please pass a valid API key.", "status": "INVALID_ARGUMENT",
            "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "API_KEY_INVALID"}],
        }});
        let (error, sent) = failure(Kind::Gemini, 400, JSON, invalid_key.to_string()).await;
        assert_eq!((error, sent), (ProviderError::Auth, 1), "Gemini reports a bad key as a 400");

        let overloaded = json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}});
        let (error, sent) = failure(Kind::Claude, 529, JSON, overloaded.to_string()).await;
        assert_eq!(error, ProviderError::Http { status: 529, message: "Overloaded".into() });
        assert!(error.is_retryable());
        assert_eq!(sent, 3);
    });
}

#[test]
fn a_connection_cut_mid_answer_is_a_network_error() {
    rt().block_on(async {
        for kind in KINDS {
            let mock = Mock::start(Reply::Abort { words: WORDS, gap: Duration::from_millis(10) }).await;
            let items = deltas(&collect(&provider(kind, &mock), text_request(kind)).await.expect("the stream opens"));
            let (last, before) = items.split_last().expect("at least the error");
            assert!(matches!(last, Err(ProviderError::Network(_))), "{kind:?}: got {last:?}");
            assert!(!before.is_empty(), "{kind:?}: the text sent before the cut is still delivered");
            assert!(before.iter().all(|item| matches!(item, Ok(StreamDelta::Text(_)))), "{kind:?}: {before:?}");
        }
    });
}

#[test]
fn an_unreachable_endpoint_is_a_network_error() {
    rt().block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        drop(listener);
        let provider = snipa_lib::inference::claude::new("sk-ant-test-key".into(), base).expect("provider");
        let started = Instant::now();
        let error = collect(&provider, text_request(Kind::Claude)).await.expect_err("nothing is listening");
        assert!(matches!(error, ProviderError::Network(_)), "got {error:?}");
        assert!(error.is_retryable());
        assert!(!error.to_string().contains("127.0.0.1"), "the URL stays out of the message: {error}");
        println!("unreachable endpoint reported after {:?}: {error}", started.elapsed());
    });
}

#[test]
fn cancel_mid_stream_ends_within_200_ms_and_closes_the_connection() {
    rt().block_on(async {
        for kind in KINDS {
            let mock = Mock::start(Reply::Stall { words: WORDS, gap: Duration::from_millis(20) }).await;
            let cancel = CancellationToken::new();
            let mut stream =
                provider(kind, &mock).stream(text_request(kind), cancel.clone()).await.expect("the stream opens");
            for word in &WORDS[..2] {
                assert_eq!(stream.next().await, Some(Ok(StreamDelta::Text(word.to_string()))), "{kind:?}");
            }
            // Let the server run out of frames: the stream is now waiting on a silent socket.
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(mock.hangup().is_none(), "{kind:?}: the connection is still open before the cancel");

            let cancelled_at = Instant::now();
            cancel.cancel();
            let mut tail = Vec::new();
            while let Some(item) = stream.next().await {
                tail.push(item);
            }
            let ended_after = cancelled_at.elapsed();
            assert_eq!(tail.last(), Some(&Err(ProviderError::Cancelled)), "{kind:?}: {tail:?}");
            assert!(ended_after < Duration::from_millis(200), "{kind:?}: the stream took {ended_after:?} to end");

            assert!(
                wait_until(Duration::from_secs(2), || mock.hangup().is_some()).await,
                "{kind:?}: the server never saw the connection close"
            );
            let closed_after = mock.hangup().expect("hang-up").saturating_duration_since(cancelled_at);
            assert!(closed_after < Duration::from_millis(500), "{kind:?}: connection closed after {closed_after:?}");
            println!("{kind:?}: stream ended {ended_after:?} after cancel; server saw the close after {closed_after:?}");
        }
    });
}

#[test]
fn cancel_before_the_first_byte_aborts_the_request() {
    rt().block_on(async {
        for kind in KINDS {
            let mock = Mock::start(Reply::Silent).await;
            let cancel = CancellationToken::new();
            let provider = provider(kind, &mock);
            let call = tokio::spawn({
                let cancel = cancel.clone();
                async move { provider.stream(text_request(kind), cancel).await.map(|_| ()) }
            });
            assert!(wait_until(Duration::from_secs(5), || !mock.requests().is_empty()).await, "{kind:?}: no request");
            let cancelled_at = Instant::now();
            cancel.cancel();
            let result = call.await.expect("the task did not panic");
            let ended_after = cancelled_at.elapsed();
            assert_eq!(result, Err(ProviderError::Cancelled), "{kind:?}");
            assert!(ended_after < Duration::from_millis(200), "{kind:?}: took {ended_after:?}");
            assert!(
                wait_until(Duration::from_secs(2), || mock.hangup().is_some()).await,
                "{kind:?}: the server never saw the request being abandoned"
            );
            println!("{kind:?}: pending request abandoned {ended_after:?} after cancel");
        }
    });
}

#[test]
fn dropping_a_stream_closes_the_connection() {
    rt().block_on(async {
        let mock = Mock::start(Reply::Stall { words: WORDS, gap: Duration::from_millis(20) }).await;
        let mut stream = provider(Kind::Claude, &mock)
            .stream(text_request(Kind::Claude), CancellationToken::new())
            .await
            .expect("the stream opens");
        assert_eq!(stream.next().await, Some(Ok(StreamDelta::Text(WORDS[0].to_string()))));
        drop(stream);
        assert!(
            wait_until(Duration::from_secs(2), || mock.hangup().is_some()).await,
            "an abandoned stream must not keep its request running"
        );
    });
}

#[test]
fn five_streams_run_in_parallel() {
    rt().block_on(async {
        let gap = Duration::from_millis(80);
        let mock = Mock::start(Reply::Answer { words: WORDS, gap }).await;
        let kinds = [Kind::Claude, Kind::Gemini, Kind::OpenAi, Kind::Claude, Kind::Gemini];
        let started = Instant::now();
        let runs = futures::future::join_all(kinds.map(|kind| {
            let provider = provider(kind, &mock);
            async move { collect(&provider, text_request(kind)).await }
        }))
        .await;
        let wall = started.elapsed();

        for (kind, run) in kinds.iter().zip(&runs) {
            let items = run.as_ref().unwrap_or_else(|error| panic!("{kind:?} failed: {error}"));
            assert_eq!(deltas(items), full_answer(WORDS), "{kind:?}");
        }
        let spans = mock.spans.lock().clone();
        assert_eq!(spans.len(), 5);
        let latest_start = spans.iter().map(|span| span.0).max().expect("spans");
        let earliest_end = spans.iter().map(|span| span.1).min().expect("spans");
        assert!(latest_start < earliest_end, "all five answers must be in flight at the same moment");
        let one_answer = spans.iter().map(|span| span.1 - span.0).max().expect("spans");
        assert!(wall < one_answer * 2, "five answers took {wall:?}; one takes {one_answer:?}");
        println!(
            "five streams finished in {wall:?} (one answer: {one_answer:?}); all in flight together for {:?}",
            earliest_end - latest_start
        );
    });
}

#[test]
fn gemini_sends_a_small_clip_inline() {
    rt().block_on(async {
        let mock = Mock::start(Reply::Answer { words: WORDS, gap: Duration::ZERO }).await;
        let clip = pixels(3, 30_000);
        let provider = provider(Kind::Gemini, &mock);
        assert!(provider.supports_video());
        let items = collect(&provider, video_request(&clip)).await.expect("the stream opens");
        assert_eq!(deltas(&items), full_answer(WORDS));

        let requests = mock.requests();
        assert_eq!(requests.len(), 1, "no upload for a small clip: {:?}", requests.iter().map(|r| &r.path).collect::<Vec<_>>());
        let body = requests[0].json();
        let parts = &body["contents"][0]["parts"];
        assert_eq!(parts[0]["inlineData"]["mimeType"], "video/mp4");
        assert_eq!(parts[1], json!({"text": "What happens in this recording?"}));
        let mut received = Vec::new();
        attachments(&body, &mut received);
        assert!(received.len() == 1 && received[0] == *clip, "the clip bytes changed in transit");
    });
}

fn small_inline_limit() -> GeminiOptions {
    GeminiOptions {
        inline_limit_bytes: 64 * 1024,
        file_poll_interval: Duration::from_millis(20),
        file_ready_timeout: Duration::from_secs(5),
    }
}

#[test]
fn gemini_uploads_a_large_clip_through_the_files_api() {
    rt().block_on(async {
        let mock = Mock::start_with_files(Reply::Answer { words: WORDS, gap: Duration::ZERO }, 2).await;
        let clip = pixels(4, 200_000);
        let provider =
            gemini::with_options(Kind::Gemini.key().into(), mock.base(), small_inline_limit()).expect("provider");
        let items = collect(&provider, video_request(&clip)).await.expect("the stream opens");
        assert_eq!(deltas(&items), full_answer(WORDS));

        let start = mock.requests_to(Method::POST, "/upload/v1beta/files");
        assert_eq!(start.len(), 1);
        assert_eq!(start[0].header("x-goog-api-key"), Some(Kind::Gemini.key()));
        assert_eq!(start[0].header("x-goog-upload-protocol"), Some("resumable"));
        assert_eq!(start[0].header("x-goog-upload-command"), Some("start"));
        assert_eq!(start[0].header("x-goog-upload-header-content-length"), Some("200000"));
        assert_eq!(start[0].header("x-goog-upload-header-content-type"), Some("video/mp4"));

        let upload = mock.requests_to(Method::POST, "/upload-session/s1");
        assert_eq!(upload.len(), 1);
        assert_eq!(upload[0].header("x-goog-upload-command"), Some("upload, finalize"));
        assert_eq!(upload[0].header("x-goog-upload-offset"), Some("0"));
        assert!(upload[0].body == *clip, "the uploaded bytes are the clip");

        let polls = mock.requests_to(Method::GET, "/v1beta/files/clip1");
        assert_eq!(polls.len(), 2, "polled until the file was ACTIVE, then stopped");
        assert!(polls.iter().all(|poll| poll.header("x-goog-api-key") == Some(Kind::Gemini.key())));

        let generate = mock.requests_to(Method::POST, Kind::Gemini.path());
        assert_eq!(generate.len(), 1);
        assert!(generate[0].body.len() < 4096, "the clip is referenced, not inlined");
        assert_eq!(
            generate[0].json()["contents"][0]["parts"],
            json!([
                {"fileData": {"mimeType": "video/mp4", "fileUri": FILE_URI}},
                {"text": "What happens in this recording?"},
            ])
        );

        // Once the answer is over the upload is removed from Google's side.
        let deleted = || !mock.requests_to(Method::DELETE, "/v1beta/files/clip1").is_empty();
        assert!(wait_until(Duration::from_secs(2), deleted).await, "the uploaded clip was never deleted");

        // The order on the wire: start, bytes, polls, the question, and only then the delete.
        let order: Vec<String> = mock.requests().iter().map(|r| format!("{} {}", r.method, r.path)).collect();
        assert_eq!(
            order,
            [
                "POST /upload/v1beta/files",
                "POST /upload-session/s1",
                "GET /v1beta/files/clip1",
                "GET /v1beta/files/clip1",
                "POST /v1beta/models/gemini-flash-latest:streamGenerateContent",
                "DELETE /v1beta/files/clip1",
            ]
        );
    });
}

#[test]
fn cancelling_while_gemini_processes_an_upload_stops_and_cleans_up() {
    rt().block_on(async {
        let mock = Mock::start_with_files(Reply::Answer { words: WORDS, gap: Duration::ZERO }, usize::MAX).await;
        let clip = pixels(5, 200_000);
        let provider =
            gemini::with_options(Kind::Gemini.key().into(), mock.base(), small_inline_limit()).expect("provider");
        let cancel = CancellationToken::new();
        let call = tokio::spawn({
            let cancel = cancel.clone();
            async move { provider.stream(video_request(&clip), cancel).await.map(|_| ()) }
        });
        let polling = || mock.requests_to(Method::GET, "/v1beta/files/clip1").len() >= 2;
        assert!(wait_until(Duration::from_secs(5), polling).await, "the provider never polled the file");
        let cancelled_at = Instant::now();
        cancel.cancel();
        assert_eq!(call.await.expect("no panic"), Err(ProviderError::Cancelled));
        assert!(cancelled_at.elapsed() < Duration::from_millis(200));
        assert!(mock.requests_to(Method::POST, Kind::Gemini.path()).is_empty(), "no question after a cancel");
        let deleted = || !mock.requests_to(Method::DELETE, "/v1beta/files/clip1").is_empty();
        assert!(wait_until(Duration::from_secs(2), deleted).await, "the abandoned upload was never deleted");
    });
}

#[test]
fn router_test_and_prewarm_reach_the_endpoint_and_respect_local_only() {
    rt().block_on(async {
        let online = PrivacySettings::default();
        let local_only = PrivacySettings { local_only: true, ..PrivacySettings::default() };

        let mock = Mock::start(Reply::Answer { words: &["ok"], gap: Duration::ZERO }).await;
        let settings = settings_for(&mock);
        let router = router_for(&mock, &KINDS);
        for kind in KINDS {
            let model = settings.model(kind.id(), settings.default_tier);
            let message = router.test(kind.id(), &settings, &online).await.expect("the mock answers");
            assert!(message.contains(" answered in ") && message.ends_with(&format!("({model})")), "{message}");
            let request = mock.requests().pop().expect("a request");
            assert_eq!(request.json()["model"].as_str().unwrap_or(model.as_str()), model, "{kind:?}");
        }
        assert_eq!(mock.requests().len(), 3);

        let rejecting = Mock::start(Reply::Fail {
            status: 401,
            content_type: "application/json",
            body: Kind::Claude.error_body(401, "invalid x-api-key"),
        })
        .await;
        let result = router_for(&rejecting, &KINDS).test(ProviderId::Claude, &settings_for(&rejecting), &online).await;
        assert_eq!(result, Err(ProviderError::Auth));

        // Local-Only: a loopback OpenAI-compatible server works, with no key at all; the cloud
        // providers send nothing, not even a pre-warm.
        let local = Mock::start(Reply::Answer { words: &["ok"], gap: Duration::ZERO }).await;
        let settings = settings_for(&local);
        let router = router_for(&local, &[Kind::Claude, Kind::Gemini]);
        router.test(ProviderId::OpenaiCompat, &settings, &local_only).await.expect("loopback is allowed");
        for id in [ProviderId::Gemini, ProviderId::Claude] {
            assert_eq!(router.test(id, &settings, &local_only).await, Err(ProviderError::LocalOnly));
            router.prewarm(id, &settings, &local_only).await;
        }
        let requests = local.requests();
        assert_eq!(requests.len(), 1, "only the loopback request was sent: {:?}", requests.iter().map(|r| &r.path).collect::<Vec<_>>());
        assert_eq!(requests[0].path, "/v1/chat/completions");
        assert_eq!(requests[0].header("authorization"), None, "no key stored, so no Authorization header");

        router.prewarm(ProviderId::Claude, &settings, &online).await;
        let warm = local.requests().pop().expect("the pre-warm request");
        assert_eq!(warm.method, Method::HEAD);
        assert!(warm.header("x-api-key").is_none() && warm.body.is_empty(), "a pre-warm carries no key and no data");
    });
}
