//! Test-only control endpoint, started only when `SNIPA_E2E=1`. It lets the end-to-end suite
//! drive the real app (create Windows, capture, answer dialogs) and read back its state
//! (window styles, capture exclusion, latency metrics) over loopback HTTP. It is never
//! compiled out, but without the environment variable no socket is opened.

use std::net::SocketAddr;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tauri::Manager;
use windows::Win32::Foundation::HWND;

use super::state::CoreRef;
use super::{classic, lifecycle, mcp_host, sessions, webviews, winutil};
use crate::ipc::*;

pub const DEFAULT_PORT: u16 = 47901;

pub fn start(core: CoreRef) {
    let port = std::env::var("SNIPA_E2E_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(DEFAULT_PORT);
    tauri::async_runtime::spawn(async move {
        let app = Router::new().route("/state", get(state)).route("/do", post(run)).with_state(core);
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                tracing::warn!(port, "E2E control endpoint is on (SNIPA_E2E=1)");
                let _ = axum::serve(listener, app).await;
            }
            Err(e) => tracing::error!("E2E endpoint could not bind {addr}: {e}"),
        }
    });
}

fn hwnd_json(hwnd: HWND) -> Value {
    let rect = winutil::window_rect(hwnd);
    json!({
        "hwnd": hwnd.0 as isize,
        "exStyle": winutil::ex_style(hwnd),
        "affinity": winutil::display_affinity(hwnd),
        "visible": winutil::is_visible(hwnd),
        "rect": rect,
    })
}

async fn state(State(core): State<CoreRef>) -> Json<Value> {
    let mut webview_list = Vec::new();
    for (label, window) in core.app.webview_windows() {
        let mut entry = json!({ "label": label, "tauriVisible": window.is_visible().unwrap_or(false), "focused": window.is_focused().unwrap_or(false) });
        if let Some(hwnd) = webviews::hwnd_of(&window) {
            entry["native"] = hwnd_json(hwnd);
        }
        if let (Ok(inner), Ok(outer), Ok(scale)) = (window.inner_size(), window.outer_size(), window.scale_factor()) {
            entry["inner"] = json!([inner.width, inner.height]);
            entry["outer"] = json!([outer.width, outer.height]);
            entry["scale"] = json!(scale);
        }
        webview_list.push(entry);
    }
    webview_list.sort_by_key(|e| e["label"].as_str().unwrap_or_default().to_string());
    let frames: Vec<Value> = core
        .overlay
        .frames()
        .into_iter()
        .map(|(id, rect)| {
            let hwnds: Vec<Value> = core.overlay.frame_hwnds(id).into_iter().map(|h| hwnd_json(HWND(h as *mut _))).collect();
            // Where the chrome sits on screen, so a test can click the real buttons.
            let layout = core.overlay.frame_layout(id).map(|l| {
                let abs = |outer: PhysRect, part: PhysRect| PhysRect::new(outer.x + part.x, outer.y + part.y, part.w, part.h);
                json!({
                    "close": l.close,
                    "pill": l.pill,
                    "camera": abs(l.pill, l.pill_parts.camera),
                    "record": abs(l.pill, l.pill_parts.record),
                    "hint": l.pill_parts.hint_lines,
                    "spinner": l.spinner,
                    "alert": l.alert,
                    "rec": l.rec,
                    "stop": abs(l.rec, l.rec_parts.stop),
                    "handles": l.handles.iter().map(|(_, r)| *r).collect::<Vec<_>>(),
                    "border": l.border.outer,
                })
            });
            json!({ "id": id, "rect": rect, "hwnds": hwnds, "layout": layout })
        })
        .collect();
    let quick_context: Vec<Value> = {
        let windows = core.windows.lock();
        windows.values().filter_map(|w| w.qc.as_ref().map(|q| json!({ "windowId": w.id, "engaged": q.engaged, "elapsedMs": q.started.elapsed().as_millis() as u64 }))).collect()
    };
    let near: Vec<u8> = core.windows.lock().values().filter(|w| w.near).map(|w| w.id).collect();
    let panels: Vec<PanelState> = core.ui.lock().panels.values().cloned().collect();
    let foreground = winutil::foreground();
    let dialog = core.dialog.lock().as_ref().map(|d| d.request.clone());
    let toast = core.toast.lock().clone();
    let generations = core.gens.lock().len();
    let pending_selections = core.selections.lock().len();
    let metrics = core.metrics.lock().clone();
    let island_metrics = core.ui.lock().island_metrics;
    Json(json!({
        "pid": std::process::id(),
        "windows": core.window_infos(),
        "frames": frames,
        "webviews": webview_list,
        "quickContext": quick_context,
        "near": near,
        "panels": panels,
        "dialog": dialog,
        "toast": toast,
        "generations": generations,
        "pendingSelections": pending_selections,
        "metrics": metrics,
        "hotkeys": core.hotkeys.statuses(),
        "settings": core.settings.get(),
        "foreground": foreground,
        "foregroundIsSnipa": winutil::owned_by_this_process(foreground),
        "minimized": core.minimized.load(std::sync::atomic::Ordering::SeqCst),
        "mcp": mcp_host::info(&core).await,
        "dataDir": core.paths.root().to_string_lossy(),
        "islandMetrics": island_metrics,
    }))
}

fn merge(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                merge(target.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
        (target, patch) => *target = patch.clone(),
    }
}

fn arg<T: serde::de::DeserializeOwned>(body: &Value, key: &str) -> IpcResult<T> {
    serde_json::from_value(body.get(key).cloned().unwrap_or(Value::Null)).map_err(|e| IpcError::new("invalid", format!("argument `{key}`: {e}")))
}

fn done<T: serde::Serialize>(value: T) -> IpcResult<Value> {
    serde_json::to_value(value).map_err(IpcError::internal)
}

async fn dispatch(core: &CoreRef, body: &Value) -> IpcResult<Value> {
    let op = body.get("op").and_then(Value::as_str).unwrap_or_default();
    match op {
        "create_window" => {
            let rect = PhysRect::new(arg(body, "x")?, arg(body, "y")?, arg(body, "w")?, arg(body, "h")?);
            done(sessions::create_window(core, rect, WindowKind::Region)?)
        }
        "new_window" => done(sessions::start_new_window(core).await?),
        "classic" => done(classic::start(core, arg(body, "mode")?, arg(body, "delay")?).await?),
        "cancel_selection" => {
            core.overlay.cancel_selection();
            Ok(Value::Null)
        }
        "capture" => done(sessions::capture_window(core, arg(body, "id")?).await?),
        "capture_all" => done(sessions::capture_all(core).await?),
        "close" => done(sessions::close_window(core, arg(body, "id")?)?),
        "patch" => done(sessions::patch_window(core, arg(body, "id")?, arg(body, "patch")?)?),
        "fullscreen" => done(sessions::toggle_fullscreen(core).await?),
        "dialog" => {
            sessions::dialog_respond(core, None, arg(body, "confirmed")?);
            Ok(Value::Null)
        }
        "qc_engage" => {
            sessions::qc_engage(core, arg(body, "id")?);
            Ok(Value::Null)
        }
        "qc_hotkey" => {
            sessions::qc_focus_hotkey(core);
            Ok(Value::Null)
        }
        "qc_submit" => done(sessions::qc_submit(core, arg(body, "id")?, &arg::<String>(body, "text")?)?),
        "qc_dismiss" => {
            sessions::qc_close(core, arg(body, "id")?);
            Ok(Value::Null)
        }
        "hotkey" => {
            sessions::handle_hotkey(core, arg(body, "action")?).await;
            Ok(Value::Null)
        }
        "followup" => done(sessions::send_followup(
            core,
            arg(body, "threadId")?,
            &arg::<String>(body, "text")?,
            arg(body, "model")?,
            body.get("parentTurnId").and_then(|v| v.as_i64()),
            None,
        )?),
        "retry" => done(sessions::retry_turn(core, arg(body, "turnId")?)?),
        "stop" => {
            sessions::stop_generation(core, arg(body, "threadId")?);
            Ok(Value::Null)
        }
        "new_thread" => done(sessions::new_thread(core, arg(body, "id")?)?),
        "thread" => {
            let id: i64 = arg(body, "threadId")?;
            let mut thread = core.db.get_thread(id)?.ok_or_else(|| IpcError::not_found("thread"))?;
            thread.window_id = core.window_for_thread(id);
            done(thread)
        }
        "record" => done(sessions::record_window(core, arg(body, "id")?, arg(body, "seconds")?).await?),
        "stop_recording" => {
            sessions::stop_recording(core, arg(body, "id")?);
            Ok(Value::Null)
        }
        "hardware" => done(sessions::hardware_check(core, arg(body, "allow")?).await?),
        "send_to" => done(sessions::send_turn_to(core, arg(body, "turnId")?, arg(body, "target")?).await?),
        "open_panel" => done(sessions::open_panel(core, arg(body, "id")?)?),
        "open_thread" => done(sessions::open_thread(core, arg(body, "threadId")?)?),
        "close_panel" => {
            sessions::close_panel(core, &arg::<String>(body, "label")?);
            Ok(Value::Null)
        }
        "panel_size" => {
            webviews::set_panel_size(core, &arg::<String>(body, "label")?, arg(body, "size")?);
            Ok(Value::Null)
        }
        "panel_collapsed" => {
            webviews::set_panel_collapsed(core, &arg::<String>(body, "label")?, arg(body, "collapsed")?);
            Ok(Value::Null)
        }
        "settings" => {
            let mut value = serde_json::to_value(core.settings.get()).map_err(IpcError::internal)?;
            merge(&mut value, body.get("patch").unwrap_or(&Value::Null));
            let settings: Settings = serde_json::from_value(value).map_err(|e| IpcError::new("invalid", e.to_string()))?;
            done(lifecycle::apply_settings(core, settings).await?)
        }
        "collapse" => {
            let collapsed: bool = arg(body, "collapsed")?;
            let settings = core.settings.update(|s| s.island.collapsed = collapsed)?;
            lifecycle::sync_island(core);
            core.emit(EVT_SETTINGS, settings);
            Ok(Value::Null)
        }
        "close_webview" => {
            webviews::close_label(core, &arg::<String>(body, "label")?);
            Ok(Value::Null)
        }
        "ocr_file" => {
            // Read an image file with local OCR and report the text and how much personal data it holds.
            let path: String = arg(body, "path")?;
            let result = tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<Value> {
                let frame = crate::imaging::load(std::path::Path::new(&path))?;
                let ocr = crate::win32::ocr::recognize(&frame)?;
                let pii = crate::win32::ocr::find_pii(&ocr);
                Ok(json!({ "text": ocr.text, "pii": pii.len(), "width": frame.width, "height": frame.height }))
            })
            .await
            .map_err(IpcError::internal)?
            .map_err(|e| IpcError::new("io", format!("{e:#}")))?;
            Ok(result)
        }
        "export_thread" => {
            let thread = core.db.get_thread(arg(body, "threadId")?)?.ok_or_else(|| IpcError::not_found("thread"))?;
            let configured = core.settings.get().send_to_config.file_dir;
            let dir: std::path::PathBuf = if configured.trim().is_empty() { crate::storage::paths::Paths::default_export_dir() } else { configured.trim().into() };
            let path = tauri::async_runtime::spawn_blocking(move || crate::mcp::export::thread_to_markdown(&thread, &dir))
                .await
                .map_err(IpcError::internal)?
                .map_err(|e| IpcError::new("io", format!("{e:#}")))?;
            Ok(json!(path.to_string_lossy()))
        }
        "secret" => {
            core.vault.set(&arg::<String>(body, "name")?, &arg::<String>(body, "value")?)?;
            Ok(Value::Null)
        }
        "delete_secret" => {
            core.vault.delete(&arg::<String>(body, "name")?)?;
            Ok(Value::Null)
        }
        "history" => done(core.db.list_history(&arg::<Option<HistoryQuery>>(body, "query")?.unwrap_or(HistoryQuery { text: String::new(), kind: None, limit: 200, offset: 0 }))?),
        "last_snip" => done(core.db.last_snip()?),
        "ask_ai" => done(classic::ask_ai(core, arg(body, "snipId")?).await?),
        "ocr" => done(classic::ocr_snip(core, arg(body, "snipId")?).await?),
        "detect_pii" => done(classic::detect_pii(core, arg(body, "snipId")?).await?),
        "open_editor" => done(webviews::open_editor(core, arg(body, "snipId")?)?),
        "pin" => done(classic::pin_snip(core, arg(body, "snipId")?)?),
        "open_settings" => done(webviews::open_settings(core, arg(body, "tab")?, arg::<Option<String>>(body, "folder").ok().flatten())?),
        "minimize" => {
            lifecycle::minimize(core);
            Ok(Value::Null)
        }
        "restore" => {
            lifecycle::restore(core);
            Ok(Value::Null)
        }
        "quit" => {
            let core = core.clone();
            tauri::async_runtime::spawn(async move { lifecycle::quit(&core).await });
            Ok(Value::Null)
        }
        // Real input and raw captures, so the suite can prove click-through, proximity chrome
        // and capture exclusion on the live desktop.
        "mouse" => {
            let (x, y): (i32, i32) = (arg(body, "x")?, arg(body, "y")?);
            let action: String = arg::<Option<String>>(body, "action")?.unwrap_or_else(|| "move".into());
            winutil::send_mouse(x, y, &action).map_err(|e| IpcError::new("invalid", e.to_string()))?;
            Ok(Value::Null)
        }
        "key" => {
            winutil::send_key(arg(body, "vk")?, arg::<Option<Vec<u16>>>(body, "modifiers")?.unwrap_or_default());
            Ok(Value::Null)
        }
        "window_at" => {
            let hwnd = winutil::window_at(arg(body, "x")?, arg(body, "y")?);
            Ok(json!({ "hwnd": hwnd, "isSnipa": winutil::owned_by_this_process(hwnd), "foreground": winutil::foreground() }))
        }
        "screenshot" => {
            use crate::win32::capture::CaptureBackend;
            let rect = PhysRect::new(arg(body, "x")?, arg(body, "y")?, arg(body, "w")?, arg(body, "h")?);
            let backend = match arg::<Option<String>>(body, "backend")?.as_deref() {
                Some("gdi") => Some(CaptureBackend::Gdi),
                Some("dxgi") => Some(CaptureBackend::Dxgi),
                _ => None,
            };
            let path: String = arg(body, "path")?;
            let engine = core.capture.clone();
            let used = tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<String> {
                let (frame, used) = match backend {
                    Some(backend) => (engine.capture_rect_with(rect, backend)?, backend),
                    None => engine.capture_rect(rect)?,
                };
                crate::imaging::save(&frame, std::path::Path::new(&path))?;
                Ok(format!("{used:?}"))
            })
            .await
            .map_err(IpcError::internal)??;
            done(used)
        }
        // Mean absolute pixel difference of two saved images (0 = identical, 255 = unrelated).
        "diff" => {
            let (a, b): (String, String) = (arg(body, "a")?, arg(body, "b")?);
            let score = tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<f32> {
                Ok(crate::imaging::load(std::path::Path::new(&a))?.diff_score(&crate::imaging::load(std::path::Path::new(&b))?))
            })
            .await
            .map_err(IpcError::internal)??;
            done(score)
        }
        other => Err(IpcError::new("invalid", format!("unknown op `{other}`"))),
    }
}

async fn run(State(core): State<CoreRef>, Json(body): Json<Value>) -> Json<Value> {
    match dispatch(&core, &body).await {
        Ok(value) => Json(json!({ "ok": true, "value": value })),
        Err(e) => Json(json!({ "ok": false, "error": e })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_patches_nested_settings_only_where_given() {
        let mut settings = serde_json::to_value(Settings::default()).unwrap();
        merge(&mut settings, &json!({ "quickContext": { "seconds": 3.0 }, "delivery": "alert_badge" }));
        let settings: Settings = serde_json::from_value(settings).unwrap();
        assert_eq!(settings.quick_context.seconds, 3.0);
        assert!(settings.quick_context.enabled);
        assert_eq!(settings.delivery, DeliveryMode::AlertBadge);
        assert_eq!(settings.fill_opacity, 0.08);
    }
}
