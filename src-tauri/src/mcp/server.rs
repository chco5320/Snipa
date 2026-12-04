//! Opt-in local MCP server (PRD §10.1). Disabled by default. Owner: WS-4.
//!
//! Transport: Streamable HTTP (JSON-RPC 2.0 over `POST /mcp`, plus `GET /sse` + `POST /message`
//! for SSE clients) bound to 127.0.0.1 only, guarded by a bearer token kept in the vault. A
//! stdio bridge (`snipa.exe --mcp-stdio`) proxies stdin/stdout JSON-RPC to the running app so
//! stdio-only MCP clients work too. Tools: `list_windows`, `capture_window`, `get_last_snip`.

use std::sync::Arc;

use async_trait::async_trait;

use crate::imaging::EncodedImage;
use crate::ipc::{AiWindowInfo, Snip};

/// What the server needs from the app. Implemented in `app`; faked in tests.
#[async_trait]
pub trait McpHost: Send + Sync {
    async fn list_windows(&self) -> Vec<AiWindowInfo>;
    /// Capture Window `id` right now (pixels only: no AI request is dispatched).
    async fn capture_window(&self, id: u8) -> Result<EncodedImage, String>;
    /// The most recent classic snip and its PNG.
    async fn get_last_snip(&self) -> Option<(Snip, EncodedImage)>;
    /// Ask the user to approve `tool` (the explicit approval toggle). Called before
    /// `capture_window` and `get_last_snip` when approval is required; `list_windows` never asks.
    async fn approve(&self, tool: &str, detail: &str) -> bool;
}

/// A running server; dropping it (or calling `stop`) shuts the listener down.
pub struct McpServer {
    _private: (),
}

impl McpServer {
    /// Bind `127.0.0.1:<port>` (port 0 picks a free one) and serve until stopped.
    pub async fn start(_port: u16, _token: String, _host: Arc<dyn McpHost>) -> anyhow::Result<Self> {
        todo!("WS-4")
    }

    pub fn port(&self) -> u16 {
        todo!("WS-4")
    }

    pub async fn stop(self) {
        todo!("WS-4")
    }
}

/// `snipa.exe --mcp-stdio`: read JSON-RPC lines on stdin, forward to the running app's
/// `POST /mcp`, write responses to stdout. Returns when stdin closes.
pub async fn run_stdio_bridge(_port: u16, _token: String) -> anyhow::Result<()> {
    todo!("WS-4")
}

/// A fresh random bearer token (URL-safe, >= 32 chars).
pub fn generate_token() -> String {
    todo!("WS-4")
}
