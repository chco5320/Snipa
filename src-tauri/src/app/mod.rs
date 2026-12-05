//! Tauri glue: app bootstrap, shared state, webview windows, the session manager that wires
//! capture -> Quick-Context -> inference -> chat, and every `#[tauri::command]`.
//!
//! * `state`     the shared `Core`
//! * `sessions`       AI Windows and the core loop
//! * `folder_actions` per-folder `snipa.md` config and single-file capture output
//! * `classic`        classic snips, editor / pin / Ask AI operations
//! * `webviews`  WebView2 window creation and placement
//! * `lifecycle` settings application, island geometry, minimize / restore / quit, window events
//! * `commands`  the IPC surface
//! * `mcp_host`  the opt-in MCP server's view of the app
//! * `tray`      the tray icon
//! * `e2e`       loopback control endpoint for the end-to-end suite (`SNIPA_E2E=1` only)
//! * `updater`   GitHub release check and in-app update
//! * `winutil`   small Win32 helpers

mod classic;
mod commands;
mod e2e;
pub mod folder_actions;
mod lifecycle;
mod mcp_host;
mod sessions;
mod state;
mod tray;
mod updater;
mod webviews;
mod winutil;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use tauri::http::{header, Request, Response, StatusCode};
use tauri::{AppHandle, Manager};

use crate::inference::{Endpoints, Router};
use crate::ipc::*;
use crate::storage::db::Db;
use crate::storage::paths::Paths;
use crate::storage::protocols::ProtocolStore;
use crate::storage::settings::SettingsStore;
use crate::storage::vault::Vault;
use crate::win32::capture::CaptureEngine;
use crate::win32::hotkeys::HotkeyManager;
use crate::win32::overlay::{OverlayEvent, OverlayManager, OverlayOptions};
use state::{Core, CoreRef};

fn env_on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "1")
}

/// The credential store. `SNIPA_VAULT_PREFIX` keeps test runs away from the user's real keys.
pub(crate) fn vault() -> Vault {
    match std::env::var("SNIPA_VAULT_PREFIX") {
        Ok(prefix) if !prefix.is_empty() => Vault::with_prefix(&prefix),
        _ => Vault::new(),
    }
}

/// Provider base URLs. Only the end-to-end suite may point them at a local mock server.
fn endpoints() -> Endpoints {
    let mut endpoints = Endpoints::default();
    if env_on("SNIPA_E2E") {
        if let Ok(url) = std::env::var("SNIPA_GEMINI_URL") {
            endpoints.gemini = url;
        }
        if let Ok(url) = std::env::var("SNIPA_CLAUDE_URL") {
            endpoints.claude = url;
        }
    }
    endpoints
}

/// Daily log files under `<data>/logs`, a week kept. Captured pixels, typed text and secrets are
/// never logged.
fn init_logging(paths: &Paths) -> Option<tracing_appender::non_blocking::WorkerGuard> {
    let appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("snipa")
        .filename_suffix("log")
        .max_log_files(7)
        .build(paths.logs())
        .ok()?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let level = if env_on("SNIPA_DEBUG") { tracing::Level::DEBUG } else { tracing::Level::INFO };
    let _ = tracing_subscriber::fmt().with_writer(writer).with_ansi(false).with_max_level(level).try_init();
    Some(guard)
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = input.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn mime_of(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// `bytes=a-b`, `bytes=a-` or `bytes=-n` against a body of `len` bytes.
fn parse_range(value: &str, len: u64) -> Option<(u64, u64)> {
    let spec = value.trim().strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    if len == 0 {
        return None;
    }
    let (start, end) = match (start.trim(), end.trim()) {
        ("", suffix) => (len.saturating_sub(suffix.parse::<u64>().ok()?), len - 1),
        (start, "") => (start.parse().ok()?, len - 1),
        (start, end) => (start.parse().ok()?, end.parse::<u64>().ok()?.min(len - 1)),
    };
    (start <= end && start < len).then_some((start, end))
}

/// The `snipamedia` scheme: serves files under `<data>/media` to the webviews and nothing else.
fn media_response(paths: &Paths, request: &Request<Vec<u8>>) -> Response<Vec<u8>> {
    let status = |code: StatusCode| Response::builder().status(code).body(Vec::new()).unwrap_or_default();
    let Some(decoded) = percent_decode(request.uri().path().trim_start_matches('/')) else { return status(StatusCode::BAD_REQUEST) };
    let path = std::path::PathBuf::from(decoded);
    if !paths.is_media_path(&path) {
        return status(StatusCode::FORBIDDEN);
    }
    let Ok(bytes) = std::fs::read(&path) else { return status(StatusCode::NOT_FOUND) };
    let builder = Response::builder()
        .header(header::CONTENT_TYPE, mime_of(&path))
        // Lets the editor draw a snip onto a canvas and read the pixels back.
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-cache");
    let range = request.headers().get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|v| parse_range(v, bytes.len() as u64));
    let response = match range {
        Some((start, end)) => builder
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{}", bytes.len()))
            .body(bytes[start as usize..=end as usize].to_vec()),
        None => builder.status(StatusCode::OK).body(bytes),
    };
    response.unwrap_or_default()
}

fn spawn<F>(future: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    tauri::async_runtime::spawn(future);
}

fn setup(app: AppHandle, paths: Paths) -> anyhow::Result<()> {
    let settings = SettingsStore::load(&paths.settings());
    let db = Db::open(&paths.database())?;
    match db.repair_interrupted() {
        Ok(0) => {}
        Ok(n) => tracing::info!("marked {n} interrupted answers as cancelled"),
        Err(e) => tracing::warn!("repairing interrupted answers: {e}"),
    }
    let protocols = ProtocolStore::open(&paths.protocols())?;
    let vault = vault();
    let router = Router::new(Arc::new(vault.clone()), endpoints());
    let allow_capture = env_on("SNIPA_ALLOW_CAPTURE");

    // The native threads report through channels, so their callbacks never block on the app.
    let (overlay_tx, mut overlay_rx) = tokio::sync::mpsc::unbounded_channel();
    let overlay = OverlayManager::start(
        OverlayOptions { exclude_from_capture: !allow_capture },
        Arc::new(move |event| {
            let _ = overlay_tx.send(event);
        }),
    )?;
    let (hotkey_tx, mut hotkey_rx) = tokio::sync::mpsc::unbounded_channel();
    let hotkeys = HotkeyManager::start(Arc::new(move |action| {
        let _ = hotkey_tx.send(action);
    }))?;

    let core: CoreRef = Arc::new(Core::new(app.clone(), paths, settings, db, protocols, vault, router, CaptureEngine::new(), overlay, hotkeys, allow_capture));
    app.manage(core.clone());

    // PRD §10.2: the first launch picks free bindings; later launches reuse the saved ones.
    let mut current = core.settings.get();
    let statuses = if current.first_run_done {
        core.hotkeys.apply(&current.hotkeys)
    } else {
        let statuses = core.hotkeys.resolve_first_run(&mut current.hotkeys);
        current.first_run_done = true;
        current = core.settings.set(current)?;
        statuses
    };
    for status in statuses.iter().filter(|s| s.state == HotkeyState::Conflict) {
        tracing::warn!(combo = %status.combo, action = ?status.action, "hotkey is taken by another app");
    }
    if let (Some(w), Some(h)) = (current.island.width, current.island.height) {
        core.ui.lock().island_user_size = Some((w, h));
    }

    {
        let core = core.clone();
        spawn(async move {
            while let Some(event) = overlay_rx.recv().await {
                match event {
                    // Ordered and instant: handle in place so a drag's last rectangle wins.
                    OverlayEvent::FrameRectChanged { .. } | OverlayEvent::Proximity { .. } | OverlayEvent::SelectionCancelled { .. } => {
                        sessions::handle_overlay(&core, event).await
                    }
                    // Everything else may wait on a capture or a dialog: never block the pump.
                    other => {
                        let core = core.clone();
                        spawn(async move { sessions::handle_overlay(&core, other).await });
                    }
                }
            }
        });
    }
    {
        let core = core.clone();
        spawn(async move {
            while let Some(action) = hotkey_rx.recv().await {
                let core = core.clone();
                spawn(async move { sessions::handle_hotkey(&core, action).await });
            }
        });
    }
    {
        let weak = Arc::downgrade(&core);
        let watching = core.protocols.watch(Arc::new(move || {
            if let Some(core) = weak.upgrade() {
                core.emit(EVT_PROTOCOLS, core.protocols.list());
            }
        }));
        if let Err(e) = watching {
            tracing::warn!("protocol folder watcher: {e}");
        }
    }
    lifecycle::apply_retention(&core);
    if let Err(e) = tray::build(&app) {
        tracing::warn!("tray icon: {e}");
    }
    webviews::create_island(&core)?;
    lifecycle::sync_island(&core);
    {
        let core = core.clone();
        spawn(async move { mcp_host::sync(&core).await });
    }
    if env_on("SNIPA_E2E") {
        e2e::start(core.clone());
    }
    tracing::info!(version = env!("CARGO_PKG_VERSION"), data = %core.paths.root().display(), "Snipa started");
    Ok(())
}

/// Start the app (called from `main.rs`).
pub fn run() {
    if std::env::args().any(|a| a == "--mcp-stdio") {
        if let Err(e) = mcp_host::run_stdio_bridge() {
            eprintln!("snipa: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    let paths = match Paths::resolve() {
        Ok(paths) => paths,
        Err(e) => {
            eprintln!("snipa: cannot prepare the data folder: {e:#}");
            std::process::exit(1);
        }
    };
    let _log_guard = init_logging(&paths);
    let media_paths = paths.clone();

    let mut builder = tauri::Builder::default();
    if !env_on("SNIPA_E2E") {
        // A second launch brings the running instance back instead of starting another.
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(core) = app.try_state::<CoreRef>().map(|s| s.inner().clone()) {
                spawn(async move { lifecycle::restore(&core) });
            }
        }));
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .register_uri_scheme_protocol("snipamedia", move |_context, request| media_response(&media_paths, &request))
        .invoke_handler(commands::handler())
        .on_window_event(lifecycle::on_window_event)
        .setup(move |app| {
            setup(app.handle().clone(), paths)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Snipa");
    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
            // Closing the last webview (minimize to tray) must not end the process.
            let quitting = app.try_state::<CoreRef>().is_some_and(|core| core.quitting.load(Ordering::SeqCst));
            if code.is_none() && !quitting {
                api.prevent_exit();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding_round_trips_windows_paths() {
        assert_eq!(percent_decode("C%3A%5CUsers%5Cme%5Ca%20b.png").as_deref(), Some("C:\\Users\\me\\a b.png"));
        assert_eq!(percent_decode("caf%C3%A9.png").as_deref(), Some("café.png"));
        assert_eq!(percent_decode("bad%2"), None);
        assert_eq!(percent_decode("bad%zz"), None);
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=0-5000", 1000), Some((0, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
    }

    #[test]
    fn media_scheme_serves_only_the_media_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = Paths::at(tmp.path()).unwrap();
        let inside = paths.snips().join("a b.png");
        std::fs::write(&inside, b"0123456789").unwrap();
        std::fs::write(paths.settings(), b"{}").unwrap();
        let get = |path: &std::path::Path, range: Option<&str>| {
            let encoded: String = path.to_string_lossy().bytes().map(|b| format!("%{b:02X}")).collect();
            let mut request = Request::builder().uri(format!("http://snipamedia.localhost/{encoded}"));
            if let Some(range) = range {
                request = request.header(header::RANGE, range);
            }
            media_response(&paths, &request.body(Vec::new()).unwrap())
        };
        let ok = get(&inside, None);
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(ok.body(), b"0123456789");
        assert_eq!(ok.headers()[header::CONTENT_TYPE], "image/png");
        let part = get(&inside, Some("bytes=2-4"));
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(part.body(), b"234");
        assert_eq!(get(&paths.settings(), None).status(), StatusCode::FORBIDDEN);
        assert_eq!(get(&paths.snips().join("..").join("..").join("settings.json"), None).status(), StatusCode::FORBIDDEN);
        assert_eq!(get(&paths.snips().join("missing.png"), None).status(), StatusCode::FORBIDDEN);
    }
}
