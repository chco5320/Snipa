//! Opt-in local MCP server (PRD §10.1). Disabled by default. Owner: WS-4.
//!
//! Transport: Streamable HTTP (JSON-RPC 2.0 over `POST /mcp`, plus `GET /sse` + `POST /message`
//! for SSE clients) bound to 127.0.0.1 only, guarded by a bearer token kept in the vault. A
//! stdio bridge (`snipa.exe --mcp-stdio`) proxies stdin/stdout JSON-RPC to the running app so
//! stdio-only MCP clients work too. Tools: `list_windows`, `capture_window`, `get_last_snip`.
//!
//! The server is "dual-era" in the terms of the MCP specification. Revision 2026-07-28 made the
//! protocol stateless: every request carries its protocol version and client capabilities in
//! `params._meta`, mirrored into HTTP headers, and `server/discover` replaces the handshake.
//! Earlier revisions (2024-11-05 to 2025-11-25) open with `initialize`. A request is served by
//! whichever era it was written in, and nothing is remembered between requests in either.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use axum::body::Bytes;
use axum::extract::{Query, Request, State};
use axum::http::header::{ALLOW, AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::imaging::EncodedImage;
use crate::ipc::{AiWindowInfo, FolderConfigDoc, FolderEntry, Snip, MAX_WINDOWS};
use crate::mcp::export::is_loopback_url;

/// What the server needs from the app. Implemented in `app`; faked in tests.
#[async_trait]
pub trait McpHost: Send + Sync {
    async fn list_windows(&self) -> Vec<AiWindowInfo>;
    /// Capture Window `id` right now (pixels only: no AI request is dispatched).
    async fn capture_window(&self, id: u8) -> Result<EncodedImage, String>;
    /// The most recent classic snip and its PNG.
    async fn get_last_snip(&self) -> Option<(Snip, EncodedImage)>;
    /// Known capture folders and their Folder Actions settings.
    async fn list_folders(&self) -> Vec<FolderEntry>;
    /// Read a folder's `snipa.md` config and Markdown context body.
    async fn get_folder_context(&self, path: &str) -> Result<FolderConfigDoc, String>;
    /// Ask the user to approve `tool` (the explicit approval toggle). Called before
    /// `capture_window` and `get_last_snip` when approval is required; `list_windows`,
    /// `list_folders`, and `get_folder_context` never ask.
    async fn approve(&self, tool: &str, detail: &str) -> bool;
}

/// The current MCP revision (stateless, per-request metadata).
pub const LATEST_PROTOCOL_VERSION: &str = "2026-07-28";
/// Revisions served statelessly from `params._meta`.
pub const MODERN_VERSIONS: [&str; 1] = [LATEST_PROTOCOL_VERSION];
/// Revisions served through the `initialize` handshake, newest first.
pub const LEGACY_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub const TOOL_LIST_WINDOWS: &str = "list_windows";
pub const TOOL_CAPTURE_WINDOW: &str = "capture_window";
pub const TOOL_GET_LAST_SNIP: &str = "get_last_snip";
pub const TOOL_LIST_FOLDERS: &str = "list_folders";
pub const TOOL_GET_FOLDER_CONTEXT: &str = "get_folder_context";

const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";
const HEADER_PROTOCOL_VERSION: &str = "mcp-protocol-version";
const HEADER_METHOD: &str = "mcp-method";
const HEADER_NAME: &str = "mcp-name";

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

/// The tool list only changes with the app version, so clients may cache it for a while.
const TOOLS_TTL_MS: u64 = 3_600_000;
const SSE_KEEP_ALIVE: Duration = Duration::from_secs(15);
const STOP_GRACE: Duration = Duration::from_secs(3);
/// How long the stdio bridge lets in-flight requests finish after stdin closes.
const BRIDGE_DRAIN: Duration = Duration::from_secs(10);

const INSTRUCTIONS: &str = "Snipa is a screen snipping tool running on the user's Windows PC. \
Use list_windows to see the screen regions (AI Windows) the user has marked, capture_window to \
get a fresh screenshot of one of them, get_last_snip for the most recent manual snip, \
list_folders to list known capture folders and their Folder Actions settings, and \
get_folder_context to read a folder's snipa.md configuration and Markdown context. \
Captures can require the user's approval on screen, so a capture call may take a while or be declined.";

struct Shared {
    token: String,
    host: Arc<dyn McpHost>,
    shutdown: CancellationToken,
    /// Open `GET /sse` streams by session id (deprecated HTTP+SSE transport).
    sse_sessions: parking_lot::Mutex<HashMap<String, mpsc::UnboundedSender<String>>>,
}

/// A running server; dropping it (or calling `stop`) shuts the listener down.
pub struct McpServer {
    port: u16,
    shutdown: CancellationToken,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl McpServer {
    /// Bind `127.0.0.1:<port>` (port 0 picks a free one) and serve until stopped.
    pub async fn start(port: u16, token: String, host: Arc<dyn McpHost>) -> anyhow::Result<Self> {
        if token.trim().is_empty() {
            anyhow::bail!("the MCP server needs a bearer token");
        }
        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
            .await
            .with_context(|| format!("bind the MCP server to 127.0.0.1:{port}"))?;
        let port = listener.local_addr()?.port();
        let shutdown = CancellationToken::new();
        let shared = Arc::new(Shared { token, host, shutdown: shutdown.clone(), sse_sessions: Default::default() });

        let app = Router::new()
            .route("/mcp", post(streamable_post).fallback(method_not_allowed))
            .route("/sse", get(sse_open))
            .route("/message", post(sse_message))
            // The guard wraps every route and the 404 fallback: nothing answers without the token.
            .layer(axum::middleware::from_fn_with_state(shared.clone(), guard))
            .with_state(shared);
        let stop = shutdown.clone();
        let task = tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(stop.cancelled_owned()).await {
                tracing::warn!("MCP server stopped with an error: {e}");
            }
        });
        Ok(Self { port, shutdown, task: Some(task) })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub async fn stop(mut self) {
        self.shutdown.cancel();
        if let Some(mut task) = self.task.take() {
            // In-flight requests and SSE streams end on the cancelled token; anything that
            // still lingers (a stalled client) is cut off rather than keeping the port open.
            if tokio::time::timeout(STOP_GRACE, &mut task).await.is_err() {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// A fresh random bearer token (URL-safe, >= 32 chars).
pub fn generate_token() -> String {
    // Two version-4 UUIDs: 244 bits from the operating system's CSPRNG, as 64 hex characters.
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

// ---------------------------------------------------------------------------------------------
// HTTP layer
// ---------------------------------------------------------------------------------------------

/// Origin and Host checks (DNS rebinding) first, then the bearer token, on every request.
async fn guard(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if !origin_allowed(headers) || !host_allowed(headers) {
        return rpc_error_response(StatusCode::FORBIDDEN, Value::Null, INVALID_REQUEST, "Forbidden: requests must come from this computer", None);
    }
    if !authorized(headers, &shared.token) {
        let mut response = rpc_error_response(
            StatusCode::UNAUTHORIZED,
            Value::Null,
            INVALID_REQUEST,
            "Unauthorized: send the Snipa MCP token as \"Authorization: Bearer <token>\"",
            None,
        );
        response.headers_mut().insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer realm=\"snipa-mcp\""));
        return response;
    }
    next.run(request).await
}

/// Browsers attach `Origin` to cross-site requests; native MCP clients send none. A page on
/// another site (or one that rebound its DNS name to 127.0.0.1) is refused.
fn origin_allowed(headers: &HeaderMap) -> bool {
    match headers.get(ORIGIN) {
        None => true,
        Some(origin) => origin
            .to_str()
            .ok()
            .and_then(|o| reqwest::Url::parse(o).ok())
            .is_some_and(|url| matches!(url.scheme(), "http" | "https") && is_loopback_url(&url)),
    }
}

/// A rebinding attack reaches the socket with the attacker's host name in `Host`.
fn host_allowed(headers: &HeaderMap) -> bool {
    match headers.get(HOST) {
        None => true,
        Some(host) => host
            .to_str()
            .ok()
            .and_then(|h| reqwest::Url::parse(&format!("http://{h}/")).ok())
            .is_some_and(|url| is_loopback_url(&url)),
    }
}

fn authorized(headers: &HeaderMap, token: &str) -> bool {
    let Some(value) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some((scheme, presented)) = value.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("bearer") && constant_time_eq(presented.trim().as_bytes(), token.as_bytes())
}

/// Compare without stopping at the first difference, so response timing does not reveal how
/// much of a guessed token was right.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(std::hint::black_box(x ^ y));
    }
    std::hint::black_box(diff) == 0
}

async fn method_not_allowed() -> Response {
    // This server has no standalone GET stream and no sessions to DELETE.
    let mut response =
        rpc_error_response(StatusCode::METHOD_NOT_ALLOWED, Value::Null, INVALID_REQUEST, "Use POST for the MCP endpoint", None);
    response.headers_mut().insert(ALLOW, HeaderValue::from_static("POST"));
    response
}

/// `POST /mcp`: one JSON-RPC message in, one JSON object (or `202 Accepted`) out.
async fn streamable_post(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(_) => return rpc_error_response(StatusCode::BAD_REQUEST, Value::Null, PARSE_ERROR, "Parse error: the body is not valid JSON", None),
    };
    let reply = tokio::select! {
        biased;
        _ = shared.shutdown.cancelled() => Reply::shutting_down(&message),
        reply = handle_message(&shared, &message, Some(&headers)) => reply,
    };
    match reply {
        Reply::Accepted => StatusCode::ACCEPTED.into_response(),
        Reply::Json(status, body) => json_response(status, &body),
    }
}

/// `GET /sse` (HTTP+SSE transport of revision 2024-11-05): the stream opens with an `endpoint`
/// event naming where to POST, then carries every response as a `message` event.
async fn sse_open(State(shared): State<Arc<Shared>>) -> Response {
    struct Stream {
        endpoint: Option<String>,
        rx: mpsc::UnboundedReceiver<String>,
        shutdown: CancellationToken,
        _session: SessionGuard,
    }
    /// Forgets the session when the client disconnects (the stream is dropped).
    struct SessionGuard {
        shared: Arc<Shared>,
        id: String,
    }
    impl Drop for SessionGuard {
        fn drop(&mut self) {
            self.shared.sse_sessions.lock().remove(&self.id);
        }
    }

    let id = uuid::Uuid::new_v4().simple().to_string();
    let (tx, rx) = mpsc::unbounded_channel();
    shared.sse_sessions.lock().insert(id.clone(), tx);
    let state = Stream {
        endpoint: Some(format!("/message?sessionId={id}")),
        rx,
        shutdown: shared.shutdown.clone(),
        _session: SessionGuard { shared: shared.clone(), id },
    };
    let events = futures::stream::unfold(state, |mut state| async move {
        if let Some(endpoint) = state.endpoint.take() {
            return Some((Ok::<_, Infallible>(Event::default().event("endpoint").data(endpoint)), state));
        }
        tokio::select! {
            biased;
            _ = state.shutdown.cancelled() => None,
            message = state.rx.recv() => message.map(|m| (Ok(Event::default().event("message").data(m)), state)),
        }
    });
    Sse::new(events).keep_alive(KeepAlive::new().interval(SSE_KEEP_ALIVE)).into_response()
}

/// `POST /message?sessionId=...`: accepted at once; the response travels on the SSE stream.
async fn sse_message(State(shared): State<Arc<Shared>>, Query(query): Query<HashMap<String, String>>, body: Bytes) -> Response {
    let session = query.get("sessionId").and_then(|id| shared.sse_sessions.lock().get(id).cloned());
    let Some(session) = session else {
        return rpc_error_response(StatusCode::NOT_FOUND, Value::Null, INVALID_REQUEST, "Unknown or closed SSE session", None);
    };
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(_) => return rpc_error_response(StatusCode::BAD_REQUEST, Value::Null, PARSE_ERROR, "Parse error: the body is not valid JSON", None),
    };
    tokio::spawn(async move {
        let reply = tokio::select! {
            biased;
            _ = shared.shutdown.cancelled() => return,
            // The client hung up: nobody is left to read the answer (or to approve for).
            _ = session.closed() => return,
            reply = handle_message(&shared, &message, None) => reply,
        };
        if let Reply::Json(_, body) = reply {
            let _ = session.send(body.to_string());
        }
    });
    (StatusCode::ACCEPTED, "Accepted").into_response()
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (status, [(CONTENT_TYPE, HeaderValue::from_static("application/json"))], body.to_string()).into_response()
}

fn rpc_error_response(status: StatusCode, id: Value, code: i64, message: &str, data: Option<Value>) -> Response {
    json_response(status, &error_body(id, code, message, data))
}

fn error_body(id: Value, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(data) = data {
        error["data"] = data;
    }
    // Errors that cannot be tied to a request carry no id at all (MCP forbids a null one).
    match id {
        Value::Null => json!({ "jsonrpc": "2.0", "error": error }),
        id => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
    }
}

// ---------------------------------------------------------------------------------------------
// Protocol
// ---------------------------------------------------------------------------------------------

enum Reply {
    /// A notification (or a stray client response): nothing to send back.
    Accepted,
    Json(StatusCode, Value),
}

impl Reply {
    fn shutting_down(message: &Value) -> Self {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        Reply::Json(StatusCode::SERVICE_UNAVAILABLE, error_body(id, INTERNAL_ERROR, "Snipa's MCP server is shutting down", None))
    }
}

/// A JSON-RPC error plus the HTTP status the Streamable HTTP transport assigns to it.
struct RpcError {
    status: StatusCode,
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(status: StatusCode, code: i64, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into(), data: None }
    }
    /// A well-formed request that asked for something invalid: the reply itself is the
    /// JSON-RPC error, delivered normally.
    fn rpc(code: i64, message: impl Into<String>) -> Self {
        Self::new(StatusCode::OK, code, message)
    }
    fn bad_request(code: i64, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }
    fn header_mismatch(message: impl Into<String>) -> Self {
        Self::bad_request(HEADER_MISMATCH, format!("Header mismatch: {}", message.into()))
    }
}

/// Serve one JSON-RPC message. `http` holds the request headers on the Streamable HTTP
/// endpoint, where modern requests must mirror their metadata into headers; it is `None` on
/// the HTTP+SSE transport.
async fn handle_message(shared: &Shared, message: &Value, http: Option<&HeaderMap>) -> Reply {
    let fail = |e: RpcError, id: Value| Reply::Json(e.status, error_body(id, e.code, &e.message, e.data));
    let Some(object) = message.as_object() else {
        let what = if message.is_array() { "JSON-RPC batches are not supported: send one message per request" } else { "Invalid request: expected a JSON-RPC object" };
        return fail(RpcError::bad_request(INVALID_REQUEST, what), Value::Null);
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return fail(RpcError::bad_request(INVALID_REQUEST, "Invalid request: \"jsonrpc\" must be \"2.0\""), Value::Null);
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        // Clients answer server-initiated requests with bare responses; this server never
        // sends any, so one arriving here is simply dropped.
        if object.contains_key("result") || object.contains_key("error") {
            return Reply::Accepted;
        }
        return fail(RpcError::bad_request(INVALID_REQUEST, "Invalid request: missing \"method\""), Value::Null);
    };
    let id = match object.get("id") {
        None => return Reply::Accepted,
        Some(id) if id.is_string() || id.is_number() => id.clone(),
        Some(_) => return fail(RpcError::bad_request(INVALID_REQUEST, "Invalid request: \"id\" must be a string or a number"), Value::Null),
    };

    let empty = Map::new();
    let params = match object.get("params") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(params)) => params,
        Some(_) => return fail(RpcError::rpc(INVALID_PARAMS, "Invalid params: \"params\" must be an object"), id),
    };
    let meta = params.get("_meta").and_then(Value::as_object);
    let body_version = meta.and_then(|m| m.get(META_PROTOCOL_VERSION)).and_then(Value::as_str);
    let header_version = http.and_then(|h| header_str(h, HEADER_PROTOCOL_VERSION));
    // The era is whatever the request was written in: per-request metadata means modern, and
    // so does a modern version header whose body forgot the metadata (which is then an error).
    let modern = match body_version {
        Some(version) => !LEGACY_VERSIONS.contains(&version),
        None => header_version.is_some_and(|v| !LEGACY_VERSIONS.contains(&v) && looks_like_revision(v)),
    };

    let outcome = if modern {
        modern_request(shared, method, params, body_version, http).await
    } else {
        legacy_request(shared, method, params, header_version).await
    };
    match outcome {
        Ok(result) => Reply::Json(StatusCode::OK, json!({ "jsonrpc": "2.0", "id": id, "result": result })),
        Err(e) => fail(e, id),
    }
}

/// Revision 2026-07-28: stateless, validated against the mirrored HTTP headers.
async fn modern_request(
    shared: &Shared,
    method: &str,
    params: &Map<String, Value>,
    body_version: Option<&str>,
    http: Option<&HeaderMap>,
) -> Result<Value, RpcError> {
    let Some(version) = body_version else {
        return Err(RpcError::bad_request(INVALID_PARAMS, format!("Invalid params: missing required _meta field \"{META_PROTOCOL_VERSION}\"")));
    };
    if let Some(headers) = http {
        match header_str(headers, HEADER_PROTOCOL_VERSION) {
            None => return Err(RpcError::header_mismatch("required header MCP-Protocol-Version is missing")),
            Some(header) if header != version => {
                return Err(RpcError::header_mismatch(format!(
                    "MCP-Protocol-Version header value '{header}' does not match body value '{version}'"
                )))
            }
            Some(_) => {}
        }
    }
    if !MODERN_VERSIONS.contains(&version) {
        let supported: Vec<&str> = MODERN_VERSIONS.iter().chain(LEGACY_VERSIONS.iter()).copied().collect();
        return Err(RpcError {
            status: StatusCode::BAD_REQUEST,
            code: UNSUPPORTED_PROTOCOL_VERSION,
            message: "Unsupported protocol version".into(),
            data: Some(json!({ "supported": supported, "requested": version })),
        });
    }
    if let Some(headers) = http {
        match header_str(headers, HEADER_METHOD) {
            None => return Err(RpcError::header_mismatch("required header Mcp-Method is missing")),
            Some(header) if header != method => {
                return Err(RpcError::header_mismatch(format!("Mcp-Method header value '{header}' does not match body value '{method}'")))
            }
            Some(_) => {}
        }
    }
    let capabilities = params.get("_meta").and_then(|m| m.get(META_CLIENT_CAPABILITIES));
    if !capabilities.is_some_and(Value::is_object) {
        return Err(RpcError::bad_request(INVALID_PARAMS, format!("Invalid params: missing required _meta field \"{META_CLIENT_CAPABILITIES}\"")));
    }

    let mut result = match method {
        "server/discover" => json!({
            "supportedVersions": MODERN_VERSIONS.iter().chain(LEGACY_VERSIONS.iter()).collect::<Vec<_>>(),
            "capabilities": { "tools": {} },
            "instructions": INSTRUCTIONS,
            "ttlMs": TOOLS_TTL_MS,
            "cacheScope": "private",
        }),
        "tools/list" => json!({ "tools": tool_definitions(), "ttlMs": TOOLS_TTL_MS, "cacheScope": "private" }),
        "tools/call" => {
            if let Some(headers) = http {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                match header_str(headers, HEADER_NAME).map(decode_header_value) {
                    None => return Err(RpcError::header_mismatch("required header Mcp-Name is missing")),
                    Some(None) => return Err(RpcError::header_mismatch("Mcp-Name header value is not valid Base64")),
                    Some(Some(header)) if header != name => {
                        return Err(RpcError::header_mismatch(format!("Mcp-Name header value '{header}' does not match body value '{name}'")))
                    }
                    Some(Some(_)) => {}
                }
            }
            call_tool(shared, params).await?
        }
        other => return Err(RpcError::new(StatusCode::NOT_FOUND, METHOD_NOT_FOUND, format!("Method not found: {other}"))),
    };
    result["resultType"] = json!("complete");
    result["_meta"] = json!({ META_SERVER_INFO: server_info() });
    Ok(result)
}

/// Revisions 2024-11-05 to 2025-11-25: the `initialize` handshake. Nothing depends on the
/// handshake having happened, so the server stays stateless for these clients too.
async fn legacy_request(shared: &Shared, method: &str, params: &Map<String, Value>, header_version: Option<&str>) -> Result<Value, RpcError> {
    if let Some(version) = header_version.filter(|v| !LEGACY_VERSIONS.contains(v)) {
        return Err(RpcError::bad_request(
            INVALID_REQUEST,
            format!("Unsupported MCP-Protocol-Version '{version}'. Supported: {}, {}", MODERN_VERSIONS.join(", "), LEGACY_VERSIONS.join(", ")),
        ));
    }
    match method {
        "initialize" => {
            let Some(requested) = params.get("protocolVersion").and_then(Value::as_str) else {
                return Err(RpcError::rpc(INVALID_PARAMS, "Invalid params: \"protocolVersion\" is required"));
            };
            // Agree to the client's revision when it is a handshake one; otherwise offer the
            // newest handshake revision and let the client decide whether it can speak it.
            let version = if LEGACY_VERSIONS.contains(&requested) { requested } else { LEGACY_VERSIONS[0] };
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": server_info(),
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => call_tool(shared, params).await,
        other => Err(RpcError::rpc(METHOD_NOT_FOUND, format!("Method not found: {other}"))),
    }
}

fn server_info() -> Value {
    json!({ "name": "snipa", "title": "Snipa", "version": env!("CARGO_PKG_VERSION") })
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": TOOL_LIST_WINDOWS,
            "title": "List Snipa windows",
            "description": "List the AI Windows (highlighted live screen regions) the user currently has open in Snipa: \
                number, position and size in physical screen pixels, colour, status, protocol and model. \
                Returns metadata only, never pixels, and needs no approval.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": TOOL_CAPTURE_WINDOW,
            "title": "Capture a Snipa window",
            "description": "Take a screenshot of one open AI Window right now and return it as an image. \
                The user may be asked to approve the capture on screen first; a declined request is returned as an error.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_WINDOWS,
                        "description": "Window number as reported by list_windows.",
                    },
                },
                "required": ["id"],
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": TOOL_GET_LAST_SNIP,
            "title": "Get the last snip",
            "description": "Return the most recent classic snip the user took in Snipa: the image, its size, when it was taken \
                and any text already recognised in it. The user may be asked to approve first.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": TOOL_LIST_FOLDERS,
            "title": "List Snipa capture folders",
            "description": "List known capture folders, whether snipa.md exists in each, and their Folder Actions settings \
                (actions and ai flag). Read-only and needs no approval.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": TOOL_GET_FOLDER_CONTEXT,
            "title": "Get folder context",
            "description": "Read the parsed snipa.md Folder Actions configuration and Markdown context body for a folder path. \
                Read-only and needs no approval.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Folder path as reported by list_folders.",
                    },
                },
                "required": ["path"],
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
    ])
}

/// `tools/call`. Problems with the request itself are JSON-RPC errors; anything the calling
/// model could act on (bad argument values, a closed Window, a declined approval) is a tool
/// result with `isError: true`, as the specification asks.
async fn call_tool(shared: &Shared, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcError::rpc(INVALID_PARAMS, "Invalid params: \"name\" (the tool to call) is required"));
    };
    let empty = Map::new();
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(arguments)) => arguments,
        Some(_) => return Err(RpcError::rpc(INVALID_PARAMS, "Invalid params: \"arguments\" must be an object")),
    };
    let host = &shared.host;
    Ok(match name {
        TOOL_LIST_WINDOWS => {
            let windows = json!({ "windows": host.list_windows().await });
            let text = serde_json::to_string_pretty(&windows).unwrap_or_else(|_| windows.to_string());
            json!({ "content": [text_content(text)], "structuredContent": windows, "isError": false })
        }
        TOOL_CAPTURE_WINDOW => {
            let id = match arguments.get("id").and_then(Value::as_u64) {
                Some(id) if (1..=MAX_WINDOWS as u64).contains(&id) => id as u8,
                _ => return Ok(tool_error(format!("Invalid arguments: \"id\" must be an integer from 1 to {MAX_WINDOWS}."))),
            };
            // Checked before the approval prompt: the user is not asked about a Window that
            // does not exist.
            let windows = host.list_windows().await;
            let Some(window) = windows.iter().find(|w| w.id == id) else {
                let open: Vec<String> = windows.iter().map(|w| w.id.to_string()).collect();
                let hint = if open.is_empty() { "No windows are open.".to_string() } else { format!("Open windows: {}.", open.join(", ")) };
                return Ok(tool_error(format!("Window {id} is not open. {hint}")));
            };
            let detail = format!("Window {id} ({} × {} px)", window.rect.w, window.rect.h);
            if !host.approve(TOOL_CAPTURE_WINDOW, &detail).await {
                return Ok(tool_error("The user declined this capture request."));
            }
            match host.capture_window(id).await {
                Ok(image) => {
                    let summary = format!("Window {id}, captured just now: {} × {} px, {}.", image.width, image.height, image.mime);
                    json!({ "content": [text_content(summary), image_content(&image)], "isError": false })
                }
                Err(reason) => tool_error(format!("Capturing window {id} failed: {reason}")),
            }
        }
        TOOL_GET_LAST_SNIP => {
            if !host.approve(TOOL_GET_LAST_SNIP, "The most recent snip").await {
                return Ok(tool_error("The user declined this request for the last snip."));
            }
            match host.get_last_snip().await {
                Some((snip, image)) => {
                    let taken = chrono::DateTime::from_timestamp_millis(snip.created_at).map(|t| t.to_rfc3339()).unwrap_or_default();
                    let mut summary = format!("Snip {} taken {taken}: {} × {} px, {}.", snip.id, image.width, image.height, image.mime);
                    if let Some(text) = snip.ocr_text.as_deref().filter(|t| !t.trim().is_empty()) {
                        summary.push_str("\n\nText recognised in the snip:\n");
                        summary.push_str(text.trim());
                    }
                    json!({ "content": [text_content(summary), image_content(&image)], "isError": false })
                }
                None => tool_error("No snips have been taken yet."),
            }
        }
        TOOL_LIST_FOLDERS => {
            let entries = host.list_folders().await;
            let folders: Vec<Value> = entries
                .into_iter()
                .map(|e| {
                    let mut item = json!({
                        "path": e.path,
                        "lastUsed": e.last_used,
                        "hasConfig": e.has_config,
                        "actions": e.config.map(|c| json!(c.actions)).unwrap_or(Value::Null),
                        "ai": e.config.map(|c| json!(c.ai)).unwrap_or(Value::Null),
                    });
                    if let Some(err) = e.error {
                        item["error"] = json!(err);
                    }
                    item
                })
                .collect();
            let payload = json!({ "folders": folders });
            let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
            json!({ "content": [text_content(text)], "structuredContent": payload, "isError": false })
        }
        TOOL_GET_FOLDER_CONTEXT => {
            let Some(path) = arguments.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
                return Ok(tool_error("Invalid arguments: \"path\" must be a non-empty folder path."));
            };
            match host.get_folder_context(path).await {
                Ok(doc) => {
                    if !doc.exists {
                        return Ok(tool_error(format!("No snipa.md found in {path}.")));
                    }
                    if let Some(err) = doc.error {
                        return Ok(tool_error(format!("Malformed snipa.md in {path}: {err}")));
                    }
                    let payload = json!({
                        "path": doc.path,
                        "config": doc.config,
                        "body": doc.body,
                    });
                    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
                    json!({ "content": [text_content(text)], "structuredContent": payload, "isError": false })
                }
                Err(reason) => tool_error(reason),
            }
        }
        other => return Err(RpcError::rpc(INVALID_PARAMS, format!("Unknown tool: {other}"))),
    })
}

fn text_content(text: impl Into<String>) -> Value {
    json!({ "type": "text", "text": text.into() })
}

fn image_content(image: &EncodedImage) -> Value {
    json!({ "type": "image", "data": BASE64.encode(&image.bytes), "mimeType": image.mime })
}

fn tool_error(message: impl Into<String>) -> Value {
    json!({ "content": [text_content(message)], "isError": true })
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// `YYYY-MM-DD`, the shape of every MCP revision identifier.
fn looks_like_revision(version: &str) -> bool {
    let bytes = version.as_bytes();
    bytes.len() == 10 && bytes.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() })
}

const BASE64_PREFIX: &str = "=?base64?";
const BASE64_SUFFIX: &str = "?=";

/// Undo the Base64 sentinel encoding that clients apply to header values which are not plain
/// ASCII. `None` when a value claims to be encoded but is not valid Base64 UTF-8.
fn decode_header_value(value: &str) -> Option<String> {
    match value.strip_prefix(BASE64_PREFIX).and_then(|v| v.strip_suffix(BASE64_SUFFIX)) {
        Some(encoded) => String::from_utf8(BASE64.decode(encoded).ok()?).ok(),
        None => Some(value.to_string()),
    }
}

/// A body value as an HTTP header value: as-is when it is safe plain ASCII, otherwise (or when
/// it would be mistaken for an encoded value) wrapped in the Base64 sentinel.
fn encode_header_value(value: &str) -> String {
    let plain = !value.is_empty()
        && value.bytes().all(|b| (0x20..=0x7e).contains(&b) || b == b'\t')
        && value.trim() == value
        && !(value.starts_with(BASE64_PREFIX) && value.ends_with(BASE64_SUFFIX));
    if plain {
        value.to_string()
    } else {
        format!("{BASE64_PREFIX}{}{BASE64_SUFFIX}", BASE64.encode(value))
    }
}

// ---------------------------------------------------------------------------------------------
// stdio bridge
// ---------------------------------------------------------------------------------------------

/// `snipa.exe --mcp-stdio`: read JSON-RPC lines on stdin, forward to the running app's
/// `POST /mcp`, write responses to stdout. Returns when stdin closes.
pub async fn run_stdio_bridge(port: u16, token: String) -> anyhow::Result<()> {
    bridge(tokio::io::BufReader::new(tokio::io::stdin()), tokio::io::stdout(), port, token).await
}

/// The stdio transport over any pair of streams: newline-delimited JSON-RPC in on `reader`,
/// each message forwarded as its own `POST /mcp` to `127.0.0.1:<port>`, each response written
/// to `writer` as one line. Nothing else is ever written. Returns when `reader` reaches end of
/// input and the requests still in flight have been answered.
///
/// Requests run concurrently (a capture waiting for the user's approval does not hold up the
/// next message), and `notifications/cancelled` drops the matching HTTP request, which is how
/// cancellation is signalled on the HTTP side.
pub async fn bridge<R, W>(mut reader: R, writer: W, port: u16, token: String) -> anyhow::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let context = Arc::new(BridgeContext {
        // No proxy for a loopback call, and no overall timeout: an approval prompt may sit
        // on screen for as long as the user likes.
        client: reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(5)).build()?,
        url: format!("http://127.0.0.1:{port}/mcp"),
        port,
        token,
        writer: tokio::sync::Mutex::new(writer),
        legacy_version: parking_lot::Mutex::new(None),
    });
    let mut tasks = tokio::task::JoinSet::new();
    let mut in_flight: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).await.context("read from stdin")? == 0 {
            break;
        }
        while tasks.try_join_next().is_some() {}
        in_flight.retain(|_, task| !task.is_finished());

        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(text) {
            Ok(message) => message,
            Err(_) => {
                context.write(&error_body(Value::Null, PARSE_ERROR, "Parse error: the line is not valid JSON", None)).await?;
                continue;
            }
        };
        if message.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
            if let Some(task) = message.pointer("/params/requestId").and_then(|id| in_flight.remove(&id.to_string())) {
                task.abort();
            }
            continue;
        }
        let key = message.get("id").filter(|id| !id.is_null()).map(Value::to_string);
        let context = context.clone();
        let task = tasks.spawn(async move {
            if let Some(response) = context.forward(&message).await {
                // A broken stdout means the client is gone; there is nobody to tell.
                let _ = context.write(&response).await;
            }
        });
        if let Some(key) = key {
            in_flight.insert(key, task);
        }
    }

    let drain = async { while tasks.join_next().await.is_some() {} };
    if tokio::time::timeout(BRIDGE_DRAIN, drain).await.is_err() {
        tasks.shutdown().await;
    }
    Ok(())
}

struct BridgeContext<W> {
    client: reqwest::Client,
    url: String,
    port: u16,
    token: String,
    writer: tokio::sync::Mutex<W>,
    /// Revision agreed in `initialize`, sent as `MCP-Protocol-Version` on later handshake-era
    /// requests (the header those revisions require over HTTP).
    legacy_version: parking_lot::Mutex<Option<String>>,
}

impl<W: AsyncWrite + Unpin> BridgeContext<W> {
    async fn write(&self, message: &Value) -> std::io::Result<()> {
        // `Value`'s compact form never contains a raw newline, so one message is one line.
        let mut line = message.to_string();
        line.push('\n');
        let mut writer = self.writer.lock().await;
        writer.write_all(line.as_bytes()).await?;
        writer.flush().await
    }

    /// POST one message; the response to write back, if the message was a request.
    async fn forward(&self, message: &Value) -> Option<Value> {
        let id = message.get("id").filter(|id| !id.is_null()).cloned();
        let method = message.get("method").and_then(Value::as_str);
        let mut request = self
            .client
            .post(&self.url)
            .bearer_auth(&self.token)
            .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
            .json(message);

        // stdio carries all metadata in the body; over HTTP the same values must also appear
        // as headers, so the bridge mirrors them the way an HTTP client would.
        let body_version = message.pointer(&format!("/params/_meta/{}", META_PROTOCOL_VERSION.replace('/', "~1"))).and_then(Value::as_str);
        match body_version {
            Some(version) => {
                request = request.header(HEADER_PROTOCOL_VERSION, version);
                if let Some(method) = method {
                    request = request.header(HEADER_METHOD, method);
                }
                let name = match method {
                    Some("tools/call") | Some("prompts/get") => message.pointer("/params/name"),
                    Some("resources/read") => message.pointer("/params/uri"),
                    _ => None,
                };
                if let Some(name) = name.and_then(Value::as_str) {
                    request = request.header(HEADER_NAME, encode_header_value(name));
                }
            }
            None if method != Some("initialize") => {
                if let Some(version) = self.legacy_version.lock().clone() {
                    request = request.header(HEADER_PROTOCOL_VERSION, version);
                }
            }
            None => {}
        }

        let outcome = match request.send().await {
            Ok(response) => {
                let status = response.status();
                match response.bytes().await {
                    Ok(body) => Ok((status, body)),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };
        // Notifications get no reply, whatever happened to them.
        let id = id?;
        let mut response = match outcome {
            Ok((status, body)) => match serde_json::from_slice::<Value>(&body) {
                Ok(response) if response.is_object() => response,
                _ => error_body(id.clone(), INTERNAL_ERROR, &format!("Snipa's MCP server answered with HTTP {status}"), None),
            },
            Err(_) => error_body(
                id.clone(),
                INTERNAL_ERROR,
                &format!(
                    "Cannot reach Snipa's MCP server on 127.0.0.1:{}. Start Snipa and turn on the MCP server in Settings.",
                    self.port
                ),
                None,
            ),
        };
        // Transport-level refusals (a bad token, say) come back without an id; on stdio the
        // client can only match a reply to its request by id.
        if response.get("id").is_none_or(Value::is_null) {
            response["id"] = id;
        }
        if method == Some("initialize") {
            if let Some(version) = response.pointer("/result/protocolVersion").and_then(Value::as_str) {
                *self.legacy_version.lock() = Some(version.to_string());
            }
        }
        Some(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn token_comparison() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"s3cret-token", b"s3cret-token"));
        assert!(!constant_time_eq(b"s3cret-token", b"s3cret-tokeN"));
        assert!(!constant_time_eq(b"s3cret-token", b"s3cret-toke"));
        assert!(!constant_time_eq(b"s3cret-token", b"s3cret-token\0"));
        assert!(!constant_time_eq(b"", b"x"));

        let ok = |value: &str| authorized(&headers(&[("authorization", value)]), "tok-123");
        assert!(ok("Bearer tok-123") && ok("bearer tok-123") && ok("BEARER   tok-123  "));
        assert!(!ok("Bearer tok-124") && !ok("Basic tok-123") && !ok("tok-123") && !ok("Bearer") && !ok("Bearer "));
        assert!(!authorized(&HeaderMap::new(), "tok-123"));
    }

    #[test]
    fn only_loopback_origins_and_hosts_pass() {
        let origin = |value: &str| origin_allowed(&headers(&[("origin", value)]));
        assert!(origin_allowed(&HeaderMap::new()), "native clients send no Origin");
        for good in ["http://localhost", "http://localhost:5173", "http://127.0.0.1:47813", "https://127.0.0.1", "http://[::1]:8080"] {
            assert!(origin(good), "{good}");
        }
        for bad in [
            "https://evil.example",
            "http://localhost.evil.example",
            "http://127.0.0.1.evil.example",
            "http://192.168.1.20:47813",
            "null",
            "",
            "file://",
            "chrome-extension://abcdef",
            "localhost",
        ] {
            assert!(!origin(bad), "{bad}");
        }

        let host = |value: &str| host_allowed(&headers(&[("host", value)]));
        assert!(host_allowed(&HeaderMap::new()));
        assert!(host("127.0.0.1:47813") && host("localhost:47813") && host("[::1]:47813") && host("localhost"));
        assert!(!host("evil.example:47813") && !host("rebind.attacker.test") && !host("192.168.1.20:47813") && !host(""));
    }

    #[test]
    fn header_value_encoding_round_trips() {
        for plain in ["capture_window", "get weather", "file:///projects/app/config.json"] {
            assert_eq!(encode_header_value(plain), plain);
            assert_eq!(decode_header_value(plain).as_deref(), Some(plain));
        }
        for needs_encoding in ["日本語ツール", " padded ", "line\nbreak", "", "=?base64?Zm9v?="] {
            let encoded = encode_header_value(needs_encoding);
            assert!(encoded.starts_with(BASE64_PREFIX) && encoded.ends_with(BASE64_SUFFIX), "{encoded}");
            assert!(HeaderValue::from_str(&encoded).is_ok());
            assert_eq!(decode_header_value(&encoded).as_deref(), Some(needs_encoding));
        }
        assert_eq!(decode_header_value("=?base64?SGVsbG8=?=").as_deref(), Some("Hello"));
        assert_eq!(decode_header_value("=?base64?***?="), None);
        assert_eq!(decode_header_value("=?base64?/w==?="), None, "not UTF-8");
    }

    #[test]
    fn revision_shape() {
        assert!(looks_like_revision("2026-07-28") && looks_like_revision("2099-01-01"));
        assert!(!looks_like_revision("latest") && !looks_like_revision("2026-7-28") && !looks_like_revision("2026-07-28x"));
    }

    #[test]
    fn tokens_are_long_random_and_url_safe() {
        let a = generate_token();
        let b = generate_token();
        assert!(a.len() >= 32 && a != b);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~')));
    }

    #[test]
    fn tool_definitions_have_object_schemas() {
        let tools = tool_definitions();
        let names: Vec<&str> = tools.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, [TOOL_LIST_WINDOWS, TOOL_CAPTURE_WINDOW, TOOL_GET_LAST_SNIP, TOOL_LIST_FOLDERS, TOOL_GET_FOLDER_CONTEXT]);
        for tool in tools.as_array().unwrap() {
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(tool["description"].as_str().unwrap().len() > 40);
        }
        assert_eq!(tools[1]["inputSchema"]["required"], json!(["id"]));
        assert_eq!(tools[1]["inputSchema"]["properties"]["id"]["maximum"], json!(5));
        assert_eq!(tools[4]["inputSchema"]["required"], json!(["path"]));
    }
}
