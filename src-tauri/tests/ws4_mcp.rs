//! The opt-in MCP server over real loopback HTTP, with a fake host standing in for the app.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use parking_lot::Mutex;
use reqwest::StatusCode;
use serde_json::{json, Value};
use snipa_lib::imaging::EncodedImage;
use snipa_lib::ipc::{
    AiWindowInfo, ClassicMode, FolderActions, FolderConfig, FolderConfigDoc, FolderEntry, PhysRect, ProviderId, SendTo, Snip, WindowKind, WindowStatus,
};
use snipa_lib::mcp::server::{bridge, generate_token, McpHost, McpServer, LATEST_PROTOCOL_VERSION, LEGACY_VERSIONS};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const WINDOW_PNG: &[u8] = b"\x89PNG-window-two-pixels";
const SNIP_PNG: &[u8] = b"\x89PNG-last-snip-pixels";
const STEP: Duration = Duration::from_secs(10);

struct FakeHost {
    windows: Vec<AiWindowInfo>,
    snip: Mutex<Option<(Snip, EncodedImage)>>,
    approve: AtomicBool,
    /// Make `approve` wait for ever, like a dialog nobody answers.
    hang: AtomicBool,
    approval_started: tokio::sync::Notify,
    abandoned_approvals: AtomicUsize,
    approvals: Mutex<Vec<(String, String)>>,
    captures: AtomicUsize,
    snip_reads: AtomicUsize,
    capture_error: Mutex<Option<String>>,
    folders: Mutex<Vec<FolderEntry>>,
    folder_docs: Mutex<std::collections::HashMap<String, FolderConfigDoc>>,
}

fn window(id: u8, rect: PhysRect) -> AiWindowInfo {
    AiWindowInfo {
        id,
        kind: WindowKind::Region,
        rect,
        color: "#9ccbf2".into(),
        hotkey: format!("Ctrl+Alt+{id}"),
        status: WindowStatus::Idle,
        unread: false,
        thread_id: 40 + i64::from(id),
        protocol: "fast-answer".into(),
        provider: ProviderId::Gemini,
        model: "gemini-test".into(),
        send_to: SendTo::Clipboard,
        save_dir: None,
        recording_remaining_ms: None,
        recording_total_ms: None,
        panel_open: false,
    }
}

impl FakeHost {
    fn new() -> Arc<Self> {
        let snip = Snip {
            id: 9,
            path: "C:\\data\\media\\snips\\last.png".into(),
            width: 320,
            height: 200,
            mode: ClassicMode::Rect,
            saved_path: None,
            ocr_text: Some("Invoice total 42".into()),
            created_at: 1_796_393_702_000,
        };
        let cfg = FolderConfig { actions: FolderActions { snip: true, text: true, redact: false }, ai: true };
        let folders = vec![
            FolderEntry { path: "C:\\Notes".into(), last_used: 200, has_config: true, config: Some(cfg), error: None },
            FolderEntry { path: "C:\\Raw".into(), last_used: 100, has_config: false, config: None, error: None },
        ];
        let mut docs = std::collections::HashMap::new();
        docs.insert(
            "C:\\Notes".to_string(),
            FolderConfigDoc {
                path: "C:\\Notes".into(),
                exists: true,
                config: cfg,
                body: "<!-- Snipa folder settings -->\nKeep markdown concise.\n".into(),
                error: None,
                modified_at: 1234,
            },
        );
        docs.insert(
            "C:\\Raw".to_string(),
            FolderConfigDoc { path: "C:\\Raw".into(), exists: false, config: FolderConfig::default(), body: String::new(), error: None, modified_at: 0 },
        );
        docs.insert(
            "C:\\Broken".to_string(),
            FolderConfigDoc {
                path: "C:\\Broken".into(),
                exists: true,
                config: FolderConfig::default(),
                body: "---\nbad".into(),
                error: Some("line 1: expected 'key: value'".into()),
                modified_at: 500,
            },
        );
        Arc::new(Self {
            windows: vec![window(1, PhysRect::new(100, 100, 800, 600)), window(2, PhysRect::new(-1920, 40, 640, 480))],
            snip: Mutex::new(Some((snip, EncodedImage { mime: "image/png", bytes: SNIP_PNG.to_vec(), width: 320, height: 200 }))),
            approve: AtomicBool::new(true),
            hang: AtomicBool::new(false),
            approval_started: tokio::sync::Notify::new(),
            abandoned_approvals: AtomicUsize::new(0),
            approvals: Mutex::new(Vec::new()),
            captures: AtomicUsize::new(0),
            snip_reads: AtomicUsize::new(0),
            capture_error: Mutex::new(None),
            folders: Mutex::new(folders),
            folder_docs: Mutex::new(docs),
        })
    }
    fn approvals(&self) -> Vec<(String, String)> {
        self.approvals.lock().clone()
    }
}

#[async_trait]
impl McpHost for FakeHost {
    async fn list_windows(&self) -> Vec<AiWindowInfo> {
        self.windows.clone()
    }
    async fn capture_window(&self, id: u8) -> Result<EncodedImage, String> {
        self.captures.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.capture_error.lock().clone() {
            return Err(error);
        }
        assert_eq!(id, 2, "the test only captures window 2");
        Ok(EncodedImage { mime: "image/png", bytes: WINDOW_PNG.to_vec(), width: 640, height: 480 })
    }
    async fn get_last_snip(&self) -> Option<(Snip, EncodedImage)> {
        self.snip_reads.fetch_add(1, Ordering::SeqCst);
        self.snip.lock().clone()
    }
    async fn list_folders(&self) -> Vec<FolderEntry> {
        self.folders.lock().clone()
    }
    async fn get_folder_context(&self, path: &str) -> Result<FolderConfigDoc, String> {
        self.folder_docs.lock().get(path).cloned().ok_or_else(|| format!("Folder does not exist: {path}"))
    }
    async fn approve(&self, tool: &str, detail: &str) -> bool {
        /// Counts approvals whose request went away before the user answered.
        struct Abandoned<'a>(&'a AtomicUsize, bool);
        impl Drop for Abandoned<'_> {
            fn drop(&mut self) {
                if !self.1 {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        self.approvals.lock().push((tool.to_string(), detail.to_string()));
        let mut guard = Abandoned(&self.abandoned_approvals, false);
        if self.hang.load(Ordering::SeqCst) {
            self.approval_started.notify_one();
            std::future::pending::<()>().await;
        }
        guard.1 = true;
        self.approve.load(Ordering::SeqCst)
    }
}

struct Session {
    server: Option<McpServer>,
    host: Arc<FakeHost>,
    port: u16,
    token: String,
    client: reqwest::Client,
}

impl Session {
    async fn start() -> Self {
        let host = FakeHost::new();
        let token = generate_token();
        let server = McpServer::start(0, token.clone(), host.clone()).await.unwrap();
        let port = server.port();
        assert_ne!(port, 0, "port 0 resolves to the real port");
        Self { server: Some(server), host, port, token, client: reqwest::Client::builder().no_proxy().timeout(STEP).build().unwrap() }
    }
    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client.post(self.url(path)).bearer_auth(&self.token)
    }

    /// A request in the current, stateless revision: metadata in `_meta`, mirrored in headers.
    async fn modern(&self, id: u64, method: &str, mut params: Value) -> (StatusCode, Value) {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": LATEST_PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientInfo": { "name": "ws4-test", "version": "1.0.0" },
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let mut request = self
            .post("/mcp")
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", LATEST_PROTOCOL_VERSION)
            .header("Mcp-Method", method);
        if let Some(name) = params.get("name").and_then(Value::as_str) {
            request = request.header("Mcp-Name", name);
        }
        let response = request.json(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).send().await.unwrap();
        let status = response.status();
        assert_eq!(response.headers()["content-type"], "application/json");
        (status, response.json().await.unwrap())
    }

    /// A request in the handshake-era style (no per-request metadata).
    async fn legacy(&self, message: Value) -> (StatusCode, Value) {
        let response = self.post("/mcp").header("Accept", "application/json, text/event-stream").json(&message).send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        (status, if text.is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap() })
    }

    async fn call(&self, id: u64, name: &str, arguments: Value) -> Value {
        let (status, body) = self.modern(id, "tools/call", json!({ "name": name, "arguments": arguments })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["id"], id);
        body["result"].clone()
    }
}

fn image_bytes(content: &Value) -> Vec<u8> {
    assert_eq!(content["type"], "image");
    base64::engine::general_purpose::STANDARD.decode(content["data"].as_str().unwrap()).unwrap()
}

fn text_of(result: &Value) -> &str {
    assert_eq!(result["content"][0]["type"], "text");
    result["content"][0]["text"].as_str().unwrap()
}

#[tokio::test]
async fn modern_session_discover_list_and_every_tool() {
    let s = Session::start().await;

    let (status, body) = s.modern(1, "server/discover", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!((&body["jsonrpc"], &body["id"]), (&json!("2.0"), &json!(1)));
    let discover = &body["result"];
    assert_eq!(discover["resultType"], "complete");
    assert_eq!(discover["supportedVersions"][0], LATEST_PROTOCOL_VERSION);
    assert!(discover["supportedVersions"].as_array().unwrap().contains(&json!("2025-11-25")));
    assert_eq!(discover["capabilities"], json!({ "tools": {} }));
    assert_eq!(discover["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "snipa");
    assert!(discover["instructions"].as_str().unwrap().contains("list_windows"));
    assert!(discover["ttlMs"].is_u64() && discover["cacheScope"] == "private");

    let (status, body) = s.modern(2, "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let tools = body["result"]["tools"].as_array().unwrap();
    assert_eq!(
        tools.iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>(),
        ["list_windows", "capture_window", "get_last_snip", "list_folders", "get_folder_context"]
    );
    assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object" && t["description"].is_string()));
    assert_eq!(tools[1]["inputSchema"]["properties"]["id"]["type"], "integer");
    assert_eq!(body["result"]["resultType"], "complete");
    assert!(body["result"]["ttlMs"].is_u64() && body["result"]["cacheScope"].is_string());

    // list_windows: metadata only, and it never asks the user.
    let listed = s.call(3, "list_windows", json!({})).await;
    assert_eq!(listed["isError"], false);
    assert_eq!(listed["resultType"], "complete");
    assert_eq!(listed["content"].as_array().unwrap().len(), 1, "no image content");
    let from_text: Value = serde_json::from_str(text_of(&listed)).unwrap();
    assert_eq!(from_text, listed["structuredContent"]);
    let windows = from_text["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[1]["id"], 2);
    assert_eq!(windows[1]["rect"], json!({ "x": -1920, "y": 40, "w": 640, "h": 480 }));
    assert_eq!((&windows[1]["status"], &windows[1]["model"]), (&json!("idle"), &json!("gemini-test")));
    assert!(s.host.approvals().is_empty());
    assert_eq!(s.host.captures.load(Ordering::SeqCst), 0);

    let captured = s.call(4, "capture_window", json!({ "id": 2 })).await;
    assert_eq!(captured["isError"], false);
    assert!(text_of(&captured).contains("Window 2") && text_of(&captured).contains("640 × 480"));
    assert_eq!(captured["content"][1]["mimeType"], "image/png");
    assert_eq!(image_bytes(&captured["content"][1]), WINDOW_PNG);
    assert_eq!(s.host.approvals(), [("capture_window".to_string(), "Window 2 (640 × 480 px)".to_string())]);
    assert_eq!(s.host.captures.load(Ordering::SeqCst), 1);

    let snip = s.call(5, "get_last_snip", json!({})).await;
    assert_eq!(snip["isError"], false);
    assert!(text_of(&snip).contains("Snip 9") && text_of(&snip).contains("Invoice total 42"), "{}", text_of(&snip));
    assert_eq!(image_bytes(&snip["content"][1]), SNIP_PNG);
    assert_eq!(s.host.approvals()[1].0, "get_last_snip");
    assert_eq!(s.host.snip_reads.load(Ordering::SeqCst), 1);

    // list_folders and get_folder_context are read-only and never ask for approval.
    let approvals_before = s.host.approvals().len();
    let folders = s.call(6, "list_folders", json!({})).await;
    assert_eq!(folders["isError"], false);
    assert_eq!(folders["structuredContent"]["folders"].as_array().unwrap().len(), 2);
    assert_eq!(folders["structuredContent"]["folders"][0]["path"], "C:\\Notes");
    assert_eq!(folders["structuredContent"]["folders"][0]["hasConfig"], true);
    assert_eq!(folders["structuredContent"]["folders"][0]["ai"], true);
    assert_eq!(folders["structuredContent"]["folders"][1]["hasConfig"], false);

    let ctx = s.call(7, "get_folder_context", json!({ "path": "C:\\Notes" })).await;
    assert_eq!(ctx["isError"], false);
    assert_eq!(ctx["structuredContent"]["config"]["actions"]["snip"], true);
    assert_eq!(ctx["structuredContent"]["config"]["ai"], true);
    assert!(ctx["structuredContent"]["body"].as_str().unwrap().contains("Keep markdown concise."));
    assert_eq!(s.host.approvals().len(), approvals_before);
}

#[tokio::test]
async fn legacy_session_handshake_ping_list_and_every_tool() {
    let s = Session::start().await;
    let init = |version: &str| {
        json!({ "jsonrpc": "2.0", "id": "init", "method": "initialize", "params": {
            "protocolVersion": version, "capabilities": {}, "clientInfo": { "name": "old-client", "version": "0.1" } } })
    };

    for version in LEGACY_VERSIONS {
        let (status, body) = s.legacy(init(version)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["id"], "init");
        assert_eq!(body["result"]["protocolVersion"], version, "a supported revision is echoed back");
        assert_eq!(body["result"]["capabilities"]["tools"]["listChanged"], false);
        assert_eq!(body["result"]["serverInfo"]["name"], "snipa");
        assert!(body["result"]["serverInfo"]["version"].is_string());
    }
    // An unknown revision gets the newest handshake revision the server speaks.
    let (_, body) = s.legacy(init("1999-01-01")).await;
    assert_eq!(body["result"]["protocolVersion"], LEGACY_VERSIONS[0]);

    // Notifications are accepted with no body.
    let (status, body) = s.legacy(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
    assert_eq!((status, body), (StatusCode::ACCEPTED, Value::Null));

    let (status, body) = s.legacy(json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" })).await;
    assert_eq!((status, body), (StatusCode::OK, json!({ "jsonrpc": "2.0", "id": 2, "result": {} })));

    // Later requests carry the negotiated revision as a header.
    let with_version = |message: Value| {
        let request = s.post("/mcp").header("MCP-Protocol-Version", "2025-06-18").json(&message);
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };
    let body = with_version(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {} })).await;
    assert_eq!(body["result"]["tools"].as_array().unwrap().len(), 5);
    assert!(body["result"].get("resultType").is_none(), "handshake-era results are left in their own shape");

    let call = |id: u64, name: &str, arguments: Value| {
        with_version(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": arguments } }))
    };
    let listed = call(4, "list_windows", json!({})).await;
    assert_eq!(listed["result"]["structuredContent"]["windows"].as_array().unwrap().len(), 2);
    let captured = call(5, "capture_window", json!({ "id": 2 })).await;
    assert_eq!(image_bytes(&captured["result"]["content"][1]), WINDOW_PNG);
    let snip = call(6, "get_last_snip", Value::Null).await;
    assert_eq!(image_bytes(&snip["result"]["content"][1]), SNIP_PNG);
    assert_eq!(s.host.approvals().len(), 2);
}

#[tokio::test]
async fn every_request_needs_the_bearer_token() {
    let s = Session::start().await;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    let wrong = format!("{}x", &s.token[..s.token.len() - 1]);
    let attempts: Vec<(&str, reqwest::RequestBuilder)> = vec![
        ("no header", s.client.post(s.url("/mcp")).json(&ping)),
        ("wrong token", s.client.post(s.url("/mcp")).bearer_auth(&wrong).json(&ping)),
        ("token prefix", s.client.post(s.url("/mcp")).bearer_auth(&s.token[..20]).json(&ping)),
        ("empty token", s.client.post(s.url("/mcp")).header("Authorization", "Bearer ").json(&ping)),
        ("basic scheme", s.client.post(s.url("/mcp")).basic_auth("snipa", Some(&s.token)).json(&ping)),
        ("token in query", s.client.post(format!("{}?token={}", s.url("/mcp"), s.token)).json(&ping)),
        ("sse stream", s.client.get(s.url("/sse"))),
        ("sse message", s.client.post(s.url("/message?sessionId=x")).json(&ping)),
        ("unknown path", s.client.get(s.url("/"))),
    ];
    for (what, request) in attempts {
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{what}");
        assert!(response.headers()["www-authenticate"].to_str().unwrap().starts_with("Bearer"), "{what}");
        let body: Value = response.json().await.unwrap();
        assert!(body["error"]["message"].as_str().unwrap().contains("Unauthorized"), "{what}");
        assert!(!body.to_string().contains(&s.token), "{what}: the token is never echoed");
    }
    assert!(s.host.approvals().is_empty());

    // The scheme name is case-insensitive; the token is not.
    let ok = s.client.post(s.url("/mcp")).header("Authorization", format!("bearer {}", s.token)).json(&ping).send().await.unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let upper = s.client.post(s.url("/mcp")).bearer_auth(s.token.to_uppercase()).json(&ping).send().await.unwrap();
    assert_eq!(upper.status(), StatusCode::UNAUTHORIZED);
    // With the token, an unknown path is an ordinary 404.
    assert_eq!(s.client.get(s.url("/nope")).bearer_auth(&s.token).send().await.unwrap().status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn non_loopback_origins_and_hosts_are_forbidden() {
    let s = Session::start().await;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    for origin in ["https://evil.example", "http://localhost.evil.example", "http://192.168.1.20", "null"] {
        // Even with the right token: a web page must not be able to drive the server.
        let response = s.post("/mcp").header("Origin", origin).json(&ping).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin}");
        let body: Value = response.json().await.unwrap();
        assert!(body["error"].is_object() && body.get("id").is_none(), "{body}");
        let response = s.client.get(s.url("/sse")).bearer_auth(&s.token).header("Origin", origin).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{origin} on /sse");
    }
    // DNS rebinding: the attacker's name resolves to 127.0.0.1 and shows up in Host.
    let rebound = s.post("/mcp").header("Host", "rebind.attacker.test").json(&ping).send().await.unwrap();
    assert_eq!(rebound.status(), StatusCode::FORBIDDEN);

    for origin in ["http://localhost:5173", "http://127.0.0.1:8080", "http://[::1]"] {
        let response = s.post("/mcp").header("Origin", origin).json(&ping).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{origin}");
    }
    let by_name = s.client.post(format!("http://localhost:{}/mcp", s.port)).bearer_auth(&s.token).json(&ping).send().await;
    // `localhost` may resolve to ::1 first, where nothing listens; when it connects it is allowed.
    if let Ok(response) = by_name {
        assert_eq!(response.status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn declined_approval_is_a_tool_error_and_nothing_is_captured() {
    let s = Session::start().await;
    s.host.approve.store(false, Ordering::SeqCst);

    let declined = s.call(1, "capture_window", json!({ "id": 2 })).await;
    assert_eq!(declined["isError"], true);
    assert!(text_of(&declined).contains("declined"));
    assert_eq!(declined["content"].as_array().unwrap().len(), 1, "no image");
    assert_eq!(s.host.captures.load(Ordering::SeqCst), 0, "the host's capture was not called");

    let declined = s.call(2, "get_last_snip", json!({})).await;
    assert_eq!(declined["isError"], true);
    assert!(text_of(&declined).contains("declined"));
    assert_eq!(s.host.snip_reads.load(Ordering::SeqCst), 0, "the snip was not read");
    assert_eq!(s.host.approvals().iter().map(|(tool, _)| tool.as_str()).collect::<Vec<_>>(), ["capture_window", "get_last_snip"]);

    // list_windows, list_folders, and get_folder_context are still available and never ask.
    assert_eq!(s.call(3, "list_windows", json!({})).await["isError"], false);
    assert_eq!(s.call(4, "list_folders", json!({})).await["isError"], false);
    assert_eq!(s.call(5, "get_folder_context", json!({ "path": "C:\\Notes" })).await["isError"], false);
    assert_eq!(s.host.approvals().len(), 2);
}

#[tokio::test]
async fn tool_problems_the_model_can_fix_are_tool_errors() {
    let s = Session::start().await;
    for bad in [json!({}), json!({ "id": 0 }), json!({ "id": 6 }), json!({ "id": "2" }), json!({ "id": 1.5 }), json!({ "id": -1 })] {
        let result = s.call(1, "capture_window", bad.clone()).await;
        assert_eq!(result["isError"], true, "{bad}");
        assert!(text_of(&result).contains("integer from 1 to 5"), "{bad}");
    }
    let closed = s.call(2, "capture_window", json!({ "id": 4 })).await;
    assert_eq!(closed["isError"], true);
    assert_eq!(text_of(&closed), "Window 4 is not open. Open windows: 1, 2.");
    assert!(s.host.approvals().is_empty(), "the user is not asked about invalid requests");

    *s.host.capture_error.lock() = Some("the display was disconnected".into());
    let failed = s.call(3, "capture_window", json!({ "id": 2 })).await;
    assert_eq!(failed["isError"], true);
    assert!(text_of(&failed).contains("the display was disconnected"));

    *s.host.snip.lock() = None;
    let none = s.call(4, "get_last_snip", json!({})).await;
    assert_eq!(none["isError"], true);
    assert_eq!(text_of(&none), "No snips have been taken yet.");

    let missing_path = s.call(5, "get_folder_context", json!({})).await;
    assert_eq!(missing_path["isError"], true);
    let no_cfg = s.call(6, "get_folder_context", json!({ "path": "C:\\Raw" })).await;
    assert_eq!(no_cfg["isError"], true);
    assert!(text_of(&no_cfg).contains("No snipa.md found"));
    let broken_cfg = s.call(7, "get_folder_context", json!({ "path": "C:\\Broken" })).await;
    assert_eq!(broken_cfg["isError"], true);
    assert!(text_of(&broken_cfg).contains("Malformed snipa.md"));
}

#[tokio::test]
async fn protocol_errors() {
    let s = Session::start().await;
    let error = |body: &Value| (body["error"]["code"].as_i64().unwrap(), body["error"]["message"].as_str().unwrap().to_string());

    // Unknown tool and malformed calls: JSON-RPC invalid params, in both eras.
    let (status, body) = s.modern(1, "tools/call", json!({ "name": "delete_everything", "arguments": {} })).await;
    assert_eq!((status, error(&body)), (StatusCode::OK, (-32602, "Unknown tool: delete_everything".to_string())));
    assert_eq!(body["id"], 1);
    let (_, body) = s.legacy(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "nope" } })).await;
    assert_eq!(error(&body).0, -32602);
    let (_, body) = s.legacy(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "arguments": {} } })).await;
    assert_eq!(error(&body).0, -32602);
    let (_, body) = s.legacy(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "list_windows", "arguments": [1] } })).await;
    assert_eq!(error(&body).0, -32602);
    let (_, body) = s.legacy(json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/list", "params": [1, 2] })).await;
    assert_eq!(error(&body).0, -32602);
    let (_, body) = s.legacy(json!({ "jsonrpc": "2.0", "id": 6, "method": "initialize", "params": {} })).await;
    assert_eq!(error(&body).0, -32602);

    // Unknown method: -32601; the current revision also maps it to HTTP 404.
    let (status, body) = s.legacy(json!({ "jsonrpc": "2.0", "id": 7, "method": "resources/list" })).await;
    assert_eq!((status, error(&body)), (StatusCode::OK, (-32601, "Method not found: resources/list".to_string())));
    let (status, body) = s.modern(8, "prompts/list", json!({})).await;
    assert_eq!((status, error(&body).0, &body["id"]), (StatusCode::NOT_FOUND, -32601, &json!(8)));
    // `initialize` does not exist in the current revision.
    let (status, body) = s.modern(9, "initialize", json!({})).await;
    assert_eq!((status, error(&body).0), (StatusCode::NOT_FOUND, -32601));

    // Malformed JSON-RPC.
    let raw = |body: &'static str| {
        let request = s.post("/mcp").header("Content-Type", "application/json").body(body);
        async move {
            let response = request.send().await.unwrap();
            (response.status(), response.json::<Value>().await.unwrap())
        }
    };
    let (status, body) = raw("{not json").await;
    assert_eq!((status, error(&body).0), (StatusCode::BAD_REQUEST, -32700));
    assert!(body.get("id").is_none());
    let (status, body) = raw(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#).await;
    assert_eq!((status, error(&body).0), (StatusCode::BAD_REQUEST, -32600));
    let (status, body) = raw(r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#).await;
    assert_eq!((status, error(&body).0), (StatusCode::BAD_REQUEST, -32600));
    let (status, body) = raw(r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#).await;
    assert_eq!((status, error(&body).0), (StatusCode::BAD_REQUEST, -32600));
    let (status, body) = raw(r#"{"jsonrpc":"2.0","id":1}"#).await;
    assert_eq!((status, error(&body).0), (StatusCode::BAD_REQUEST, -32600));
    // A stray response from the client is accepted and ignored.
    let stray = s.post("/mcp").json(&json!({ "jsonrpc": "2.0", "id": 1, "result": {} })).send().await.unwrap();
    assert_eq!(stray.status(), StatusCode::ACCEPTED);

    // The endpoint is POST only: no GET stream, no sessions to delete.
    for request in [s.client.get(s.url("/mcp")), s.client.delete(s.url("/mcp"))] {
        let response = request.bearer_auth(&s.token).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()["allow"], "POST");
    }
    assert!(s.host.approvals().is_empty());
}

#[tokio::test]
async fn modern_requests_are_validated_against_their_headers() {
    let s = Session::start().await;
    let meta = |version: &str| {
        json!({ "io.modelcontextprotocol/protocolVersion": version, "io.modelcontextprotocol/clientCapabilities": {} })
    };
    let send = |headers: Vec<(&'static str, &'static str)>, message: Value| {
        let mut request = s.post("/mcp").json(&message);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        async move {
            let response = request.send().await.unwrap();
            let status = response.status();
            let body: Value = response.json().await.unwrap();
            (status, body["error"]["code"].as_i64().unwrap_or(0), body)
        }
    };
    let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "list_windows", "arguments": {}, "_meta": meta(LATEST_PROTOCOL_VERSION) } });
    let version = ("MCP-Protocol-Version", LATEST_PROTOCOL_VERSION);

    let (status, code, body) = send(vec![version, ("Mcp-Method", "tools/call"), ("Mcp-Name", "list_windows")], call.clone()).await;
    assert_eq!((status, code), (StatusCode::OK, 0), "{body}");
    // The name may arrive in the Base64 form used for values that are not plain ASCII.
    let (status, _, _) = send(vec![version, ("Mcp-Method", "tools/call"), ("Mcp-Name", "=?base64?bGlzdF93aW5kb3dz?=")], call.clone()).await;
    assert_eq!(status, StatusCode::OK);

    let mismatches: Vec<(&str, Vec<(&'static str, &'static str)>)> = vec![
        ("no version header", vec![("Mcp-Method", "tools/call"), ("Mcp-Name", "list_windows")]),
        ("version differs", vec![("MCP-Protocol-Version", "2025-11-25"), ("Mcp-Method", "tools/call"), ("Mcp-Name", "list_windows")]),
        ("no method header", vec![version, ("Mcp-Name", "list_windows")]),
        ("method differs", vec![version, ("Mcp-Method", "tools/list"), ("Mcp-Name", "list_windows")]),
        ("no name header", vec![version, ("Mcp-Method", "tools/call")]),
        ("name differs", vec![version, ("Mcp-Method", "tools/call"), ("Mcp-Name", "capture_window")]),
        ("name is bad base64", vec![version, ("Mcp-Method", "tools/call"), ("Mcp-Name", "=?base64?!!!?=")]),
    ];
    for (what, headers) in mismatches {
        let (status, code, body) = send(headers, call.clone()).await;
        assert_eq!((status, code), (StatusCode::BAD_REQUEST, -32020), "{what}: {body}");
        assert!(body["error"]["message"].as_str().unwrap().starts_with("Header mismatch"), "{what}");
        assert_eq!(body["id"], 1);
    }

    // A revision this server does not speak: the error lists the ones it does.
    let future = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": { "_meta": meta("2030-01-01") } });
    let (status, code, body) = send(vec![("MCP-Protocol-Version", "2030-01-01"), ("Mcp-Method", "tools/list")], future).await;
    assert_eq!((status, code), (StatusCode::BAD_REQUEST, -32022), "{body}");
    assert_eq!(body["error"]["data"]["requested"], "2030-01-01");
    assert_eq!(body["error"]["data"]["supported"][0], LATEST_PROTOCOL_VERSION);
    assert_eq!(body["error"]["data"]["supported"].as_array().unwrap().len(), 1 + LEGACY_VERSIONS.len());

    // Required metadata missing from the body.
    let no_meta = json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {} });
    let (status, code, _) = send(vec![version, ("Mcp-Method", "tools/list")], no_meta).await;
    assert_eq!((status, code), (StatusCode::BAD_REQUEST, -32602));
    let no_capabilities = json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/list",
        "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": LATEST_PROTOCOL_VERSION } } });
    let (status, code, _) = send(vec![version, ("Mcp-Method", "tools/list")], no_capabilities).await;
    assert_eq!((status, code), (StatusCode::BAD_REQUEST, -32602));

    // A handshake-era client announcing a revision nobody defined.
    let (status, code, _) = send(vec![("MCP-Protocol-Version", "banana")], json!({ "jsonrpc": "2.0", "id": 5, "method": "ping" })).await;
    assert_eq!((status, code), (StatusCode::BAD_REQUEST, -32600));
    assert!(s.host.approvals().is_empty());
}

/// Read server-sent events until `count` have arrived.
async fn read_events(response: &mut reqwest::Response, buffer: &mut String, count: usize) -> Vec<(String, String)> {
    let mut events = Vec::new();
    while events.len() < count {
        while let Some((raw, rest)) = buffer.split_once("\n\n").map(|(a, b)| (a.to_string(), b.to_string())) {
            *buffer = rest;
            let field = |name: &str| raw.lines().find_map(|l| l.strip_prefix(name)).map(|v| v.trim().to_string());
            // Keep-alive comments carry no event.
            if let (Some(event), Some(data)) = (field("event:"), field("data:")) {
                events.push((event, data));
            }
        }
        if events.len() < count {
            let chunk = tokio::time::timeout(STEP, response.chunk()).await.expect("SSE event in time").unwrap().expect("SSE stream open");
            buffer.push_str(&String::from_utf8_lossy(&chunk).replace("\r\n", "\n"));
        }
    }
    events
}

#[tokio::test]
async fn http_sse_transport_for_older_clients() {
    let s = Session::start().await;
    let stream_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut stream = stream_client.get(s.url("/sse")).bearer_auth(&s.token).send().await.unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    assert!(stream.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
    let mut buffer = String::new();

    let first = read_events(&mut stream, &mut buffer, 1).await;
    assert_eq!(first[0].0, "endpoint");
    let endpoint = first[0].1.clone();
    assert!(endpoint.starts_with("/message?sessionId="), "{endpoint}");

    let post = |message: Value| {
        let request = s.post(&endpoint).json(&message);
        async move { request.send().await.unwrap().status() }
    };
    let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": { "name": "sse", "version": "1" } } });
    assert_eq!(post(init).await, StatusCode::ACCEPTED);
    assert_eq!(post(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await, StatusCode::ACCEPTED);
    let events = read_events(&mut stream, &mut buffer, 1).await;
    assert_eq!(events[0].0, "message");
    let reply: Value = serde_json::from_str(&events[0].1).unwrap();
    assert_eq!((&reply["id"], &reply["result"]["protocolVersion"]), (&json!(1), &json!("2024-11-05")));

    assert_eq!(post(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "capture_window", "arguments": { "id": 2 } } })).await, StatusCode::ACCEPTED);
    let events = read_events(&mut stream, &mut buffer, 1).await;
    let reply: Value = serde_json::from_str(&events[0].1).unwrap();
    assert_eq!(reply["id"], 2);
    assert_eq!(image_bytes(&reply["result"]["content"][1]), WINDOW_PNG);

    // Errors travel on the stream too.
    assert_eq!(post(json!({ "jsonrpc": "2.0", "id": 3, "method": "nope" })).await, StatusCode::ACCEPTED);
    let events = read_events(&mut stream, &mut buffer, 1).await;
    assert_eq!(serde_json::from_str::<Value>(&events[0].1).unwrap()["error"]["code"], -32601);

    assert_eq!(s.post("/message?sessionId=not-a-session").json(&json!({})).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(s.post("/message").json(&json!({})).send().await.unwrap().status(), StatusCode::NOT_FOUND);

    // Hanging up closes the session.
    drop(stream);
    let mut closed = false;
    for _ in 0..50 {
        if s.post(&endpoint).json(&json!({ "jsonrpc": "2.0", "id": 4, "method": "ping" })).send().await.unwrap().status() == StatusCode::NOT_FOUND {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(closed, "the session is forgotten once its stream is gone");
}

async fn assert_not_listening(port: u16) {
    let connect = tokio::time::timeout(Duration::from_secs(10), tokio::net::TcpStream::connect(("127.0.0.1", port))).await;
    assert!(matches!(connect, Ok(Err(_))), "nothing may accept connections on port {port} any more");
}

#[tokio::test]
async fn stop_closes_the_listener_and_releases_waiting_requests() {
    let mut s = Session::start().await;
    s.host.hang.store(true, Ordering::SeqCst);

    // A capture stuck on an approval prompt nobody answers, and an open SSE stream.
    let waiting = tokio::spawn({
        let request = s
            .post("/mcp")
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "capture_window", "arguments": { "id": 2 } } }));
        async move { request.send().await.map(|r| r.status()) }
    });
    tokio::time::timeout(STEP, s.host.approval_started.notified()).await.expect("the approval prompt opened");
    let mut stream = reqwest::Client::builder().no_proxy().build().unwrap().get(s.url("/sse")).bearer_auth(&s.token).send().await.unwrap();
    let mut buffer = String::new();
    read_events(&mut stream, &mut buffer, 1).await;

    let started = std::time::Instant::now();
    tokio::time::timeout(STEP, s.server.take().unwrap().stop()).await.expect("stop returns promptly");
    assert!(started.elapsed() < Duration::from_secs(5), "stop took {:?}", started.elapsed());

    // The stuck request was answered (or cut), not left hanging; nothing was captured.
    let outcome = tokio::time::timeout(STEP, waiting).await.expect("the waiting request ended").unwrap();
    if let Ok(status) = outcome {
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
    assert_eq!(s.host.captures.load(Ordering::SeqCst), 0);
    assert_eq!(s.host.abandoned_approvals.load(Ordering::SeqCst), 1, "the pending approval was dropped");
    // The SSE stream ends.
    let end = tokio::time::timeout(STEP, async { while let Ok(Some(_)) = stream.chunk().await {} }).await;
    assert!(end.is_ok(), "the SSE stream closes on stop");

    assert_not_listening(s.port).await;
    // The port is free again for the next start (toggling the setting off and on).
    let again = McpServer::start(s.port, s.token.clone(), s.host.clone()).await.expect("the port can be bound again");
    assert_eq!(again.port(), s.port);
    // Dropping a server shuts it down as well.
    drop(again);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_not_listening(s.port).await;
}

#[tokio::test]
async fn start_refuses_an_empty_token_and_a_taken_port() {
    let host = FakeHost::new();
    assert!(McpServer::start(0, String::new(), host.clone()).await.is_err());
    assert!(McpServer::start(0, "   ".into(), host.clone()).await.is_err());
    let first = McpServer::start(0, generate_token(), host.clone()).await.unwrap();
    let clash = McpServer::start(first.port(), generate_token(), host).await;
    assert!(clash.is_err(), "a second server cannot take the same port");
    first.stop().await;
}

struct Bridge {
    to_bridge: Option<tokio::io::DuplexStream>,
    from_bridge: tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Bridge {
    fn start(port: u16, token: &str) -> Self {
        let (to_bridge, stdin) = tokio::io::duplex(64 * 1024);
        let (stdout, from_bridge) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(bridge(BufReader::new(stdin), stdout, port, token.to_string()));
        Self { to_bridge: Some(to_bridge), from_bridge: BufReader::new(from_bridge).lines(), task }
    }
    async fn send(&mut self, line: &str) {
        let pipe = self.to_bridge.as_mut().unwrap();
        pipe.write_all(line.as_bytes()).await.unwrap();
        pipe.write_all(b"\n").await.unwrap();
    }
    /// The next stdout line, which must be exactly one JSON-RPC message.
    async fn receive(&mut self) -> Value {
        let line = tokio::time::timeout(STEP, self.from_bridge.next_line()).await.expect("a response in time").unwrap().expect("stdout open");
        assert!(!line.contains('\r'), "one message per line");
        let message: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout carried a non-JSON line {line:?}: {e}"));
        assert_eq!(message["jsonrpc"], "2.0");
        message
    }
    /// Close stdin; the bridge must finish and stdout must hold nothing more.
    async fn finish(mut self) {
        drop(self.to_bridge.take());
        tokio::time::timeout(STEP, self.task).await.expect("the bridge returns when stdin closes").unwrap().unwrap();
        let rest = tokio::time::timeout(STEP, self.from_bridge.next_line()).await.unwrap().unwrap();
        assert_eq!(rest, None, "nothing but protocol messages on stdout");
    }
}

#[tokio::test]
async fn stdio_bridge_proxies_both_eras_and_cancels() {
    let s = Session::start().await;
    let mut b = Bridge::start(s.port, &s.token);
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": LATEST_PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientCapabilities": {},
    });

    // Current revision: the bridge adds the HTTP headers the server validates.
    b.send(&json!({ "jsonrpc": "2.0", "id": "discover-1", "method": "server/discover", "params": { "_meta": meta } }).to_string()).await;
    let discover = b.receive().await;
    assert_eq!(discover["id"], "discover-1");
    assert_eq!(discover["result"]["supportedVersions"][0], LATEST_PROTOCOL_VERSION);

    b.send(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "capture_window", "arguments": { "id": 2 }, "_meta": meta } }).to_string()).await;
    let captured = b.receive().await;
    assert_eq!(captured["id"], 2);
    assert_eq!(image_bytes(&captured["result"]["content"][1]), WINDOW_PNG);

    // A tool name that cannot travel as a plain header is still delivered (and rejected by name).
    b.send(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "キャプチャ", "_meta": meta } }).to_string()).await;
    let unknown = b.receive().await;
    assert_eq!((&unknown["id"], &unknown["error"]["code"]), (&json!(3), &json!(-32602)));
    assert_eq!(unknown["error"]["message"], "Unknown tool: キャプチャ");

    // Handshake era, with notifications in between: those produce no output at all.
    b.send(r#"{"jsonrpc":"2.0","id":10,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"stdio","version":"1"}}}"#).await;
    assert_eq!(b.receive().await["result"]["protocolVersion"], "2025-06-18");
    b.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;
    b.send("").await;
    b.send("   ").await;
    b.send(r#"{"jsonrpc":"2.0","id":11,"method":"tools/list"}"#).await;
    let listed = b.receive().await;
    assert_eq!(listed["id"], 11, "the notification and blank lines produced nothing");
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 5);

    // Garbage in: a parse error out, and the bridge keeps going.
    b.send("this is not json").await;
    let parse = b.receive().await;
    assert_eq!(parse["error"]["code"], -32700);
    b.send(r#"{"jsonrpc":"2.0","id":12,"method":"no/such/method"}"#).await;
    assert_eq!(b.receive().await["error"]["code"], -32601);

    // Cancellation: a capture waits on the approval prompt, the client gives up.
    s.host.hang.store(true, Ordering::SeqCst);
    b.send(r#"{"jsonrpc":"2.0","id":"slow","method":"tools/call","params":{"name":"capture_window","arguments":{"id":2}}}"#).await;
    tokio::time::timeout(STEP, s.host.approval_started.notified()).await.expect("the approval prompt opened");
    b.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"slow","reason":"user gave up"}}"#).await;
    for _ in 0..100 {
        if s.host.abandoned_approvals.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(s.host.abandoned_approvals.load(Ordering::SeqCst), 1, "the server saw the request go away");
    s.host.hang.store(false, Ordering::SeqCst);
    b.send(r#"{"jsonrpc":"2.0","id":13,"method":"ping"}"#).await;
    assert_eq!(b.receive().await, json!({ "jsonrpc": "2.0", "id": 13, "result": {} }), "no reply was written for the cancelled request");
    assert_eq!(s.host.captures.load(Ordering::SeqCst), 1, "only the first capture ran");

    // A request sent just before stdin closes is still answered.
    b.send(r#"{"jsonrpc":"2.0","id":14,"method":"ping"}"#).await;
    drop(b.to_bridge.take());
    assert_eq!(b.receive().await["id"], 14);
    b.to_bridge = None;
    tokio::time::timeout(STEP, &mut b.task).await.expect("the bridge returns").unwrap().unwrap();
    assert_eq!(b.from_bridge.next_line().await.unwrap(), None);
}

#[tokio::test]
async fn stdio_bridge_reports_transport_failures_as_json_rpc_errors() {
    // Wrong token: the server's refusal comes back tied to the request id.
    let s = Session::start().await;
    let mut b = Bridge::start(s.port, "not-the-token");
    b.send(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#).await;
    let refused = b.receive().await;
    assert_eq!(refused["id"], 7);
    assert!(refused["error"]["message"].as_str().unwrap().contains("Unauthorized"), "{refused}");
    b.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;
    b.finish().await;

    // Nothing listening (Snipa closed, or the MCP server turned off).
    let free_port = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let mut b = Bridge::start(free_port, &s.token);
    b.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await;
    b.send(r#"{"jsonrpc":"2.0","id":"probe","method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}"#).await;
    let down = b.receive().await;
    assert_eq!((&down["id"], &down["error"]["code"]), (&json!("probe"), &json!(-32603)));
    let message = down["error"]["message"].as_str().unwrap();
    assert!(message.contains(&free_port.to_string()) && message.contains("Start Snipa"), "{message}");
    assert!(!message.contains(&s.token), "the token never appears in output");
    b.finish().await;
}
