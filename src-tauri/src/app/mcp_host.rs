//! The app side of the opt-in MCP server (PRD §10.1): what external agents may see and do, the
//! approval prompt, and starting / stopping the server as the setting changes.

use std::sync::{Arc, Weak};

use async_trait::async_trait;

use super::state::{Core, CoreRef};
use super::{folder_actions, sessions};
use crate::imaging::EncodedImage;
use crate::ipc::*;
use crate::mcp::server::{self, McpHost, McpServer};

const TOKEN_NAME: &str = "mcp_token";

/// Holds the app weakly: the server lives inside `Core`, so a strong handle would be a cycle.
struct Host(Weak<Core>);

#[async_trait]
impl McpHost for Host {
    async fn list_windows(&self) -> Vec<AiWindowInfo> {
        self.0.upgrade().map(|core| core.window_infos()).unwrap_or_default()
    }

    async fn capture_window(&self, id: u8) -> Result<EncodedImage, String> {
        let core = self.0.upgrade().ok_or("Snipa is shutting down")?;
        sessions::grab_window(&core, id).await.map_err(|e| e.message)
    }

    async fn get_last_snip(&self) -> Option<(Snip, EncodedImage)> {
        let core = self.0.upgrade()?;
        let snip = core.db.last_snip().ok()??;
        let path = snip.path.clone();
        let bytes = tauri::async_runtime::spawn_blocking(move || std::fs::read(path)).await.ok()?.ok()?;
        let image = EncodedImage { mime: "image/png", bytes, width: snip.width, height: snip.height };
        Some((snip, image))
    }

    async fn list_folders(&self) -> Vec<FolderEntry> {
        let Some(core) = self.0.upgrade() else { return Vec::new() };
        let known = core.settings.get().folders;
        tauri::async_runtime::spawn_blocking(move || {
            known
                .into_iter()
                .map(|k| {
                    let doc = folder_actions::read_doc(std::path::Path::new(&k.path));
                    FolderEntry {
                        path: k.path,
                        last_used: k.last_used,
                        has_config: doc.exists,
                        config: (doc.exists && doc.error.is_none()).then_some(doc.config),
                        error: doc.error,
                    }
                })
                .collect()
        })
        .await
        .unwrap_or_default()
    }

    async fn get_folder_context(&self, path: &str) -> Result<FolderConfigDoc, String> {
        let Some(_core) = self.0.upgrade() else {
            return Err("Snipa is shutting down".into());
        };
        let trimmed = path.trim().to_string();
        if trimmed.is_empty() {
            return Err("Folder path cannot be empty.".into());
        }
        let dir = std::path::PathBuf::from(&trimmed);
        if dir.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            return Err("Folder path must not contain '..'.".into());
        }
        tauri::async_runtime::spawn_blocking(move || {
            if !dir.is_dir() {
                return Err(format!("Folder does not exist: {}", dir.display()));
            }
            Ok(folder_actions::read_doc(&dir))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    async fn approve(&self, tool: &str, detail: &str) -> bool {
        let Some(core) = self.0.upgrade() else { return false };
        if !core.settings.get().mcp.require_approval {
            return true;
        }
        let body = if detail.is_empty() {
            format!("An agent connected to Snipa wants to use {tool}. Allow it this once?")
        } else {
            format!("An agent connected to Snipa wants to use {tool} ({detail}). Allow it this once?")
        };
        sessions::ask(&core, DialogKind::McpApproval, "Agent request", &body, "Allow", "Deny").await
    }
}

fn token(core: &CoreRef) -> anyhow::Result<String> {
    if let Some(existing) = core.vault.get_secret(TOKEN_NAME) {
        return Ok(existing);
    }
    let fresh = server::generate_token();
    core.vault.set(TOKEN_NAME, &fresh)?;
    Ok(fresh)
}

/// Start, stop or restart the server so it matches `settings.mcp`. Off by default.
pub async fn sync(core: &CoreRef) {
    let wanted = core.settings.get().mcp;
    let mut slot = core.mcp.lock().await;
    if let Some(running) = slot.as_ref() {
        if wanted.enabled && (wanted.port == 0 || running.port() == wanted.port) {
            return;
        }
    }
    if let Some(running) = slot.take() {
        running.stop().await;
        tracing::info!("MCP server stopped");
    }
    if !wanted.enabled {
        return;
    }
    let started = match token(core) {
        Ok(token) => McpServer::start(wanted.port, token, Arc::new(Host(Arc::downgrade(core)))).await,
        Err(e) => Err(e),
    };
    match started {
        Ok(running) => {
            tracing::info!(port = running.port(), "MCP server listening on loopback");
            *slot = Some(running);
        }
        Err(e) => {
            drop(slot);
            sessions::report(core, "MCP server", format!("The MCP server could not start: {e:#}"));
        }
    }
}

pub async fn info(core: &CoreRef) -> McpInfo {
    let settings = core.settings.get().mcp;
    let running_port = core.mcp.lock().await.as_ref().map(|s| s.port());
    let port = running_port.unwrap_or(settings.port);
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "snipa.exe".into());
    McpInfo {
        running: running_port.is_some(),
        port,
        url: format!("http://127.0.0.1:{port}/mcp"),
        token: if running_port.is_some() { core.vault.get_secret(TOKEN_NAME) } else { None },
        stdio_command: format!("\"{exe}\" --mcp-stdio"),
    }
}

/// `snipa.exe --mcp-stdio`: bridge a stdio MCP client to the running app. Never opens a window.
pub fn run_stdio_bridge() -> anyhow::Result<()> {
    let paths = crate::storage::paths::Paths::resolve()?;
    let settings = crate::storage::settings::SettingsStore::load(&paths.settings()).get();
    let token = super::vault().get_secret(TOKEN_NAME).ok_or_else(|| anyhow::anyhow!("the MCP server has never been enabled in Snipa's settings"))?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    runtime.block_on(server::run_stdio_bridge(settings.mcp.port, token))
}
