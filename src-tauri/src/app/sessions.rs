//! The session manager: AI Window lifecycle and the core loop
//! capture -> Quick-Context -> inference -> delivery (PRD §1, §5, §6, §7).

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use tauri::Manager;

use super::state::{AiWindow, CaptureCtx, CoreRef, FreshRecording, Generation, PendingDialog, PendingSelection, QcState, RecordingRun, SelectionPurpose};
use super::{classic, folder_actions, webviews, winutil};
use crate::imaging::{self, EncodedImage};
use crate::inference::{self, CancellationToken, ChatTurn, InferenceRequest, Media, ProviderError, StreamDelta};
use crate::ipc::*;
use crate::recording::{self, Recording, RecordingRequest};
use crate::storage::db::{NewThread, NewTurn};
use crate::storage::paths::Paths;
use crate::win32::capture;
use crate::win32::ocr;
use crate::win32::overlay::{FrameIndicators, FrameSpec, OverlayEvent, SelectionMode, SelectionRequest};

/// Smallest Window the drag-select may create (physical px).
const MIN_WINDOW: i32 = 48;
/// Storyboard length for image-only providers (PRD §6.3: 6 to 8 frames).
const STORYBOARD_FRAMES: usize = 8;
const MAX_OUTPUT_TOKENS: u32 = 8192;
/// Sent with a capture that has no typed context: the protocol (system prompt) says what to do.
const CAPTURE_PROMPT: &str = "Here is my screen capture.";
const RECORDING_PROMPT: &str = "Here is my screen recording.";

fn invalid(message: impl Into<String>) -> IpcError {
    IpcError::new("invalid", message)
}

fn spawn<F>(future: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    tauri::async_runtime::spawn(future);
}

async fn blocking<T, F>(f: F) -> IpcResult<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f).await.map_err(IpcError::internal)
}

// ── Dialogs ─────────────────────────────────────────────────────────────────────────────────

/// Show a Stone Island modal and wait for the answer. A dialog already showing is cancelled.
pub async fn ask(core: &CoreRef, kind: DialogKind, title: &str, body: &str, confirm: &str, cancel: &str) -> bool {
    let (reply, answer) = tokio::sync::oneshot::channel();
    let request = DialogRequest {
        id: format!("dlg-{}", core.next_id()),
        kind,
        title: title.into(),
        body: body.into(),
        confirm_label: confirm.into(),
        cancel_label: cancel.into(),
    };
    // The dialog takes the keyboard; remember whose it was so it can go back afterwards.
    let foreground = winutil::foreground();
    let mut previous_foreground = if winutil::owned_by_this_process(foreground) { 0 } else { foreground };
    if let Some(previous) = core.dialog.lock().replace(PendingDialog { request: request.clone(), reply, previous_foreground }) {
        let _ = previous.reply.send(false);
        previous_foreground = previous.previous_foreground;
        if let Some(current) = core.dialog.lock().as_mut() {
            current.previous_foreground = previous_foreground;
        }
    }
    let req_id = request.id.clone();
    if let Err(err) = webviews::show_dialog(core) {
        tracing::error!("show_dialog failed: {err}");
        let mut slot = core.dialog.lock();
        if slot.as_ref().is_some_and(|p| p.request.id == req_id) {
            slot.take();
        }
        return false;
    }
    core.emit(EVT_DIALOG, request);
    answer.await.unwrap_or(false)
}

/// Resolve the pending dialog (button, Enter / Esc, or the window closing).
pub fn dialog_respond(core: &CoreRef, id: Option<&str>, confirmed: bool) {
    let pending = {
        let mut slot = core.dialog.lock();
        match (&*slot, id) {
            (Some(p), Some(id)) if p.request.id != id => None,
            _ => slot.take(),
        }
    };
    if let Some(pending) = pending {
        let _ = pending.reply.send(confirmed);
        webviews::hide_label(core, webviews::DIALOG);
        if pending.previous_foreground != 0 {
            winutil::set_foreground(pending.previous_foreground);
        }
    }
}

/// Tell the user something went wrong without blocking the caller.
pub fn report(core: &CoreRef, title: &str, message: impl std::fmt::Display) {
    tracing::warn!("{title}: {message}");
    let (core, title, message) = (core.clone(), title.to_string(), message.to_string());
    spawn(async move {
        ask(&core, DialogKind::Info, &title, &message, "OK", "Close").await;
    });
}

// ── Frames ──────────────────────────────────────────────────────────────────────────────────

fn frame_spec(settings: &Settings, w: &AiWindow, hotkey_live: bool) -> FrameSpec {
    FrameSpec {
        rect: w.rect,
        kind: w.kind,
        color: winutil::parse_hex(&w.color),
        fill_opacity: settings.fill_opacity,
        border_opacity: settings.border_opacity,
        hotkey_hint: if hotkey_live { settings.hotkeys.capture_window.get(w.id as usize - 1).cloned().unwrap_or_default() } else { String::new() },
    }
}

fn capture_hotkey_live(core: &CoreRef, id: u8) -> bool {
    core.hotkeys.statuses().iter().any(|s| s.action == HotkeyAction::CaptureWindow(id) && s.state == HotkeyState::Registered)
}

/// Push colour / opacity / hint of every live frame to the overlay (after a settings change).
pub fn refresh_frames(core: &CoreRef) {
    let settings = core.settings.get();
    let specs: Vec<(u8, FrameSpec)> = {
        let windows = core.windows.lock();
        windows.values().map(|w| (w.id, w)).map(|(id, w)| (id, frame_spec(&settings, w, true))).collect()
    };
    for (id, mut spec) in specs {
        if !capture_hotkey_live(core, id) {
            spec.hotkey_hint.clear();
        }
        core.overlay.update_frame(id, spec);
    }
}

/// Bring a Window's on-frame indicators in line with its state and tell the webviews.
pub fn sync_window(core: &CoreRef, id: u8) {
    let indicators = {
        let windows = core.windows.lock();
        windows.get(&id).map(|w| FrameIndicators {
            spinner: core.gens.lock().values().any(|g| g.window_id == Some(id)),
            alert: w.unread,
            recording: w.recording.as_ref().map(|r| (r.remaining_ms, r.total_ms)),
        })
    };
    if let Some(indicators) = indicators {
        core.overlay.set_indicators(id, indicators);
    }
    core.emit_windows();
}

// ── Window lifecycle ────────────────────────────────────────────────────────────────────────

fn fullscreen_active(core: &CoreRef) -> bool {
    core.windows.lock().values().any(|w| w.kind == WindowKind::Fullscreen)
}

/// `+` button / hotkey: freeze the screen and let the user drag out a new Window.
pub async fn start_new_window(core: &CoreRef) -> IpcResult<()> {
    if fullscreen_active(core) {
        return Err(invalid("Leave Full Screen before adding a Window"));
    }
    if core.windows.lock().len() >= MAX_WINDOWS {
        return Err(IpcError::new("max_windows", "Five Windows are open"));
    }
    begin_selection(core, SelectionPurpose::NewWindow, SelectionMode::Rect, Instant::now()).await
}

/// Freeze the virtual desktop and open the native selection overlay.
pub async fn begin_selection(core: &CoreRef, purpose: SelectionPurpose, mode: SelectionMode, trigger: Instant) -> IpcResult<()> {
    let origin = capture::virtual_screen();
    let core_cap = core.clone();
    let (frame, _) = blocking(move || capture_clean_rect(&core_cap, origin, false)).await?.map_err(|e| IpcError::new("io", e.to_string()))?;
    let token = core.next_id();
    let frozen = Arc::new(frame);
    {
        let mut selections = core.selections.lock();
        selections.clear();
        selections.insert(token, PendingSelection { purpose, frozen: frozen.clone(), origin: (origin.x, origin.y) });
    }
    let accent = winutil::parse_hex(&core.settings.get().accent);
    // The frozen picture has no Snipa frames in it; live ones floating above the dimmed overlay
    // would still react to the pointer, so they step aside until the selection ends.
    core.overlay.set_all_visible(false);
    core.overlay.begin_selection(SelectionRequest { token, mode, frozen, origin: (origin.x, origin.y), accent });
    let ms = trigger.elapsed().as_secs_f64() * 1000.0;
    core.metrics.lock().overlay_ms = Some(ms);
    tracing::info!(overlay_ms = ms, "selection overlay requested");
    Ok(())
}

fn free_slot(core: &CoreRef) -> Option<u8> {
    let windows = core.windows.lock();
    (1..=MAX_WINDOWS as u8).find(|id| !windows.contains_key(id))
}

/// Turn a rectangle into a live Window with its own thread (PRD §5.1).
pub fn create_window(core: &CoreRef, rect: PhysRect, kind: WindowKind) -> IpcResult<u8> {
    let id = free_slot(core).ok_or_else(|| IpcError::new("max_windows", "Five Windows are open"))?;
    let settings = core.settings.get();
    let preset = settings.window_presets.get(id as usize - 1).cloned().unwrap_or_default();
    let (provider, model) = settings.model_for_slot(id);
    let protocol = preset.protocol.clone().filter(|p| !p.is_empty()).unwrap_or_else(|| settings.default_protocol.clone());
    let rect = if kind == WindowKind::Region {
        PhysRect::new(rect.x, rect.y, rect.w.max(MIN_WINDOW), rect.h.max(MIN_WINDOW))
    } else {
        rect
    };
    let thread_id = core.db.create_thread(NewThread {
        title: format!("Window {id}"),
        color: preset.color.clone(),
        protocol: protocol.clone(),
        provider,
        model: model.clone(),
    })?;
    let window = AiWindow {
        id,
        kind,
        rect,
        color: preset.color.clone(),
        thread_id,
        thread_title: None,
        protocol,
        provider,
        model,
        send_to: preset.send_to.unwrap_or(settings.send_to),
        save_dir: preset.save_dir.clone().filter(|s| !s.trim().is_empty()),
        unread: false,
        panel_open: false,
        near: false,
        recording: None,
        qc: None,
        queued_context: None,
        last_active: Instant::now(),
        last_click_capture: None,
    };
    let spec = frame_spec(&settings, &window, capture_hotkey_live(core, id));
    core.windows.lock().insert(id, window);
    core.overlay.create_frame(id, spec);
    core.overlay.set_click_to_capture(settings.click_to_capture);
    if settings.quick_context.enabled {
        // Warm the Quick-Context webview now so it can appear the instant a capture fires.
        if let Err(e) = webviews::ensure_quick_context(core, id) {
            tracing::warn!("quick-context window for Window {id}: {e}");
        }
    }
    prewarm(core, provider);
    // Open the duplication sessions now so the first capture is inside the latency budget. They
    // are released again when the last Window closes.
    let engine = core.capture.clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine.warm_up();
    });
    core.emit_windows();
    if settings.chat.open_on_window_create {
        let _ = open_panel(core, id);
    }
    tracing::info!(id, ?rect, ?kind, "window created");
    Ok(id)
}

/// Open the connection to a provider ahead of the first capture (PRD §11.1 first-token budget).
/// Sends no key, prompt or pixels.
pub fn prewarm(core: &CoreRef, provider: ProviderId) {
    let core = core.clone();
    tauri::async_runtime::spawn(async move {
        let settings = core.settings.get();
        core.router.prewarm(provider, &settings.providers, &settings.privacy).await;
    });
}

fn cancel_window_generations(core: &CoreRef, id: u8) {
    for generation in core.gens.lock().values().filter(|g| g.window_id == Some(id)) {
        generation.cancel.cancel();
    }
}

fn delete_thread_if_empty(core: &CoreRef, thread_id: i64) {
    if let Ok(Some(thread)) = core.db.get_thread(thread_id) {
        if thread.turns.is_empty() {
            if let Ok(files) = core.db.delete_thread(thread_id) {
                core.remove_media(&files);
            }
        }
    }
}

/// Ask for confirmation before closing a Window if its chat panel is currently open;
/// otherwise close immediately as usual.
pub async fn request_close_window(core: &CoreRef, id: u8) -> IpcResult<bool> {
    if !core.windows.lock().contains_key(&id) {
        return Err(IpcError::not_found(format!("Window {id}")));
    }
    if panel_visible(core, id) {
        let confirmed = ask(
            core,
            DialogKind::CloseWindowConfirm,
            &format!("Close Window {id}?"),
            "This Window's chat panel is open. Closing the Window will dismiss its chat (your conversation remains in History).",
            "Close Window",
            "Keep open",
        )
        .await;
        if !confirmed {
            return Ok(false);
        }
    }
    close_window(core, id)?;
    Ok(true)
}

/// Close a Window: abort its requests, tear down its frame and panels, keep its history.
pub fn close_window(core: &CoreRef, id: u8) -> IpcResult<()> {
    if core.dialog.lock().as_ref().is_some_and(|d| d.request.kind == DialogKind::CloseWindowConfirm) {
        dialog_respond(core, None, false);
    }
    cancel_window_generations(core, id);
    let Some(window) = core.windows.lock().remove(&id) else {
        return Err(IpcError::not_found(format!("Window {id}")));
    };
    if let Some(run) = &window.recording {
        run.stop.notify_one();
    }
    core.overlay.destroy_frame(id);
    webviews::close_label(core, &webviews::qc_label(id));
    webviews::close_label(core, &webviews::chat_label(id));
    {
        let mut ui = core.ui.lock();
        ui.panels.remove(&webviews::chat_label(id));
        ui.panel_restore.remove(&webviews::chat_label(id));
    }
    refresh_qc_hotkey(core);
    delete_thread_if_empty(core, window.thread_id);
    if core.windows.lock().is_empty() {
        // Hold no capture resources while idle (PRD §11.2: nothing watches the screen).
        core.capture.release_sessions();
    }
    core.emit_windows();
    core.emit(EVT_THREAD, ThreadChanged { thread_id: window.thread_id, window_id: None });
    core.emit(EVT_HISTORY, ());
    tracing::info!(id, "window closed");
    Ok(())
}

pub fn close_all_windows(core: &CoreRef) {
    let ids: Vec<u8> = core.windows.lock().keys().copied().collect();
    for id in ids {
        let _ = close_window(core, id);
    }
}

pub fn patch_window(core: &CoreRef, id: u8, patch: WindowPatch) -> IpcResult<AiWindowInfo> {
    let settings = core.settings.get();
    let mut new_save_dir: Option<String> = None;
    let (info, spec, thread) = {
        let mut windows = core.windows.lock();
        let w = windows.get_mut(&id).ok_or_else(|| IpcError::not_found(format!("Window {id}")))?;
        if let Some(color) = patch.color {
            w.color = color;
        }
        if let Some(protocol) = patch.protocol.filter(|p| !p.is_empty()) {
            w.protocol = protocol;
        }
        if let Some(provider) = patch.provider {
            if provider != w.provider && patch.model.as_deref().unwrap_or("").is_empty() {
                w.model = settings.providers.model(provider, settings.providers.default_tier);
            }
            if provider != w.provider {
                prewarm(core, provider);
            }
            w.provider = provider;
        }
        if let Some(model) = patch.model.filter(|m| !m.is_empty()) {
            w.model = model;
        }
        if let Some(send_to) = patch.send_to {
            w.send_to = send_to;
        }
        if let Some(save_dir) = patch.save_dir {
            let trimmed = save_dir.trim();
            if trimmed.is_empty() {
                w.save_dir = None;
            } else {
                w.save_dir = Some(trimmed.to_string());
                new_save_dir = Some(trimmed.to_string());
            }
        }
        w.last_active = Instant::now();
        (core.window_info(w), frame_spec(&settings, w, true), (w.thread_id, w.provider, w.model.clone(), w.protocol.clone()))
    };
    let mut spec = spec;
    if !capture_hotkey_live(core, id) {
        spec.hotkey_hint.clear();
    }
    core.overlay.update_frame(id, spec);
    core.db.set_thread_model(thread.0, thread.1, &thread.2, &thread.3)?;
    if let Some(dir) = new_save_dir {
        let now_ms = chrono::Utc::now().timestamp_millis();
        if let Ok(updated) = core.settings.update(|s| s.touch_folder(&dir, now_ms)) {
            core.emit(EVT_SETTINGS, updated);
        }
    }
    core.emit_windows();
    Ok(info)
}

/// The Full-Screen button (PRD §4.1).
pub async fn toggle_fullscreen(core: &CoreRef) -> IpcResult<FullscreenOutcome> {
    if fullscreen_active(core) {
        close_all_windows(core);
        return Ok(FullscreenOutcome::Exited);
    }
    if core.windows.lock().is_empty() {
        enter_fullscreen(core)?;
        return Ok(FullscreenOutcome::Entered);
    }
    let core = core.clone();
    spawn(async move {
        let go = ask(
            &core,
            DialogKind::FullscreenConfirm,
            "Enter Full Screen",
            "Are you sure you want to enter Full Screen? Your current windows will not be saved.",
            "Continue",
            "No",
        )
        .await;
        if go {
            close_all_windows(&core);
            if let Err(e) = enter_fullscreen(&core) {
                report(&core, "Full Screen", e);
            }
        }
    });
    Ok(FullscreenOutcome::NeedsConfirm)
}

/// Highlight the whole active monitor as Window 1.
pub fn enter_fullscreen(core: &CoreRef) -> IpcResult<u8> {
    let (x, y) = capture::cursor_pos();
    let monitor = capture::monitor_from_point(x, y);
    create_window(core, monitor.rect, WindowKind::Fullscreen)
}

// ── Capture ─────────────────────────────────────────────────────────────────────────────────

struct WindowSnapshot {
    rect: PhysRect,
    thread_id: i64,
    provider: ProviderId,
    model: String,
    protocol: String,
    save_dir: Option<String>,
}

fn snapshot(core: &CoreRef, id: u8) -> IpcResult<WindowSnapshot> {
    let mut windows = core.windows.lock();
    let w = windows.get_mut(&id).ok_or_else(|| IpcError::not_found(format!("Window {id}")))?;
    if w.recording.is_some() {
        return Err(invalid(format!("Window {id} is recording")));
    }
    w.last_active = Instant::now();
    Ok(WindowSnapshot {
        rect: w.rect,
        thread_id: w.thread_id,
        provider: w.provider,
        model: w.model.clone(),
        protocol: w.protocol.clone(),
        save_dir: w.save_dir.clone(),
    })
}

/// Capture `rect` while hiding any overlapping WebView2 windows for the brief pixel grab so
/// Windows 10 DXGI Desktop Duplication never turns excluded WebView2 surfaces into black boxes.
pub(crate) fn capture_clean_rect(core: &CoreRef, rect: PhysRect, already_hid: bool) -> Result<(crate::imaging::Frame, capture::CaptureBackend), capture::CaptureError> {
    let _guard = core.capture_guard.lock();
    let mut hidden = webviews::hide_overlapping(core, rect);
    let result = if hidden.hid_any || already_hid {
        winutil::dwm_flush();
        core.capture.capture_rect_fresh(rect, 60)
    } else {
        core.capture.capture_rect(rect)
    };
    hidden.restore_now();
    result
}

/// Grab the pixels of `rect`, redact when the user asked for it, and encode for upload.
fn grab(core: &CoreRef, rect: PhysRect, settings: &Settings) -> anyhow::Result<(EncodedImage, capture::CaptureBackend)> {
    let (mut frame, backend) = capture_clean_rect(core, rect, false)?;
    if settings.privacy.pre_send_redaction {
        // Privacy first: if OCR cannot run, nothing is sent.
        ocr::redact_frame(&mut frame).map_err(|e| anyhow::anyhow!("Pre-send redaction is on, but local OCR failed: {e}"))?;
    }
    Ok((imaging::optimize_for_upload(&frame, &settings.vision)?, backend))
}

struct GrabbedCapture {
    image: EncodedImage,
    backend: capture::CaptureBackend,
    folder: Option<(folder_actions::LoadedFolderConfig, Option<String>)>,
}

fn grab_for_window(core: &CoreRef, rect: PhysRect, settings: &Settings, save_dir: Option<&str>, already_hid: bool) -> anyhow::Result<GrabbedCapture> {
    let folder_cfg = save_dir
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .and_then(|d| folder_actions::load(std::path::Path::new(d)))
        .filter(|loaded| loaded.config.is_active());
    let (mut frame, backend) = capture_clean_rect(core, rect, already_hid)?;
    let Some(loaded) = folder_cfg else {
        if settings.privacy.pre_send_redaction {
            // Privacy first: if OCR cannot run, nothing is sent.
            ocr::redact_frame(&mut frame).map_err(|e| anyhow::anyhow!("Pre-send redaction is on, but local OCR failed: {e}"))?;
        }
        return Ok(GrabbedCapture { image: imaging::optimize_for_upload(&frame, &settings.vision)?, backend, folder: None });
    };

    let cfg = loaded.config;
    let redact_image = cfg.actions.redact || (cfg.ai && settings.privacy.pre_send_redaction);
    let needs_ocr = cfg.actions.text || redact_image;
    let ocr_text = if needs_ocr {
        let recognized = ocr::recognize(&frame).map_err(|e| {
            if redact_image {
                anyhow::anyhow!("Redaction is on, but local OCR failed: {e}")
            } else {
                anyhow::anyhow!("Folder text extraction failed, because local OCR failed: {e}")
            }
        })?;
        if redact_image {
            ocr::redact_frame_with_ocr(&mut frame, &recognized);
        }
        cfg.actions.text.then(|| {
            if cfg.actions.redact {
                ocr::redact_text(&recognized.text)
            } else {
                recognized.text
            }
        })
    } else {
        None
    };
    let image = imaging::optimize_for_upload(&frame, &settings.vision)?;
    Ok(GrabbedCapture { image, backend, folder: Some((loaded, ocr_text)) })
}

/// Pixels only, no AI request (the MCP `capture_window` tool).
pub async fn grab_window(core: &CoreRef, id: u8) -> IpcResult<EncodedImage> {
    let rect = core.windows.lock().get(&id).map(|w| w.rect).ok_or_else(|| IpcError::not_found(format!("Window {id}")))?;
    let settings = core.settings.get();
    let core2 = core.clone();
    let (image, _) = blocking(move || grab(&core2, rect, &settings)).await?.map_err(|e| IpcError::new("io", format!("{e:#}")))?;
    Ok(image)
}

fn media_ref(path: &std::path::Path, image: &EncodedImage, t_ms: Option<u32>) -> MediaRef {
    MediaRef { path: path.to_string_lossy().into_owned(), mime: image.mime.to_string(), width: image.width, height: image.height, t_ms }
}

fn answer_turn(model: &str, parent_turn_id: Option<i64>) -> NewTurn {
    NewTurn {
        role: Role::Assistant,
        kind: TurnKind::Answer,
        text: String::new(),
        media: Vec::new(),
        clip_path: None,
        saved_path: None,
        status: TurnStatus::Pending,
        model: Some(model.to_string()),
        parent_turn_id,
    }
}

/// The core loop: capture one Window and dispatch its AI request immediately (PRD §5.3).
pub async fn capture_window(core: &CoreRef, id: u8) -> IpcResult<()> {
    let trigger = Instant::now();
    let snap = snapshot(core, id)?;
    let had_qc = core.windows.lock().get(&id).is_some_and(|w| w.qc.is_some());
    if had_qc {
        qc_close_with(core, id, false);
    }
    let settings = core.settings.get();
    let grabbed = {
        let (core2, settings2, rect, save_dir) = (core.clone(), settings.clone(), snap.rect, snap.save_dir.clone());
        blocking(move || grab_for_window(&core2, rect, &settings2, save_dir.as_deref(), had_qc)).await?.map_err(|e| IpcError::new("io", format!("{e:#}")))?
    };
    let encode_ms = trigger.elapsed().as_secs_f64() * 1000.0;

    // The Window may have been closed or reset while the pixels were being grabbed.
    if core.windows.lock().get(&id).map(|w| w.thread_id) != Some(snap.thread_id) {
        return Ok(());
    }

    let path = Paths::unique_file(&core.paths.captures(), &format!("w{id}"), "png");
    let media = media_ref(&path, &grabbed.image, None);
    let bytes = Arc::new(grabbed.image.bytes);
    let size = bytes.len();
    core.cache_media(media.path.clone(), bytes.clone());

    let (folder_output, folder_ai_context, run_ai, saved_path) = if let Some((loaded, ocr_text)) = grabbed.folder {
        let save_dir = snap.save_dir.clone().unwrap_or_default();
        let bytes_for_folder = bytes.clone();
        let config = loaded.config;
        let model_for_md = config.ai.then(|| snap.model.clone());
        let written = blocking(move || {
            folder_actions::write_capture(
                std::path::Path::new(&save_dir),
                config,
                &bytes_for_folder,
                ocr_text.as_deref(),
                id,
                model_for_md.as_deref(),
            )
        })
        .await?
        .map_err(|e| IpcError::new("io", format!("{e:#}")))?;

        let internal_path = path.clone();
        let bytes_for_disk = bytes.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(e) = std::fs::write(&internal_path, &*bytes_for_disk) {
                tracing::error!("saving capture failed: {e}");
            }
        });
        let saved_str = written.path.to_string_lossy().into_owned();
        let ai_ctx = config.ai.then_some(loaded.body);
        let out_path = config.ai.then_some(written.path);
        (out_path, ai_ctx, config.ai, Some(saved_str))
    } else {
        // The request is served from the cache; the disk write happens beside it.
        // Precompute the folder copy path synchronously (pure string formatting, zero I/O)
        // so the turn records the static filename without adding any latency to inference.
        let copy_target = snap.save_dir.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(|dir| {
            let dir_path = std::path::PathBuf::from(dir);
            let copy_path = Paths::unique_file(&dir_path, &format!("Window-{id}"), "png");
            (dir_path, copy_path)
        });
        let saved_str = copy_target.as_ref().map(|(_, p)| p.to_string_lossy().into_owned());
        let internal_path = path.clone();
        let bytes_for_disk = bytes.clone();
        tauri::async_runtime::spawn_blocking(move || {
            if let Err(e) = std::fs::write(&internal_path, &*bytes_for_disk) {
                tracing::error!("saving capture failed: {e}");
            }
            if let Some((dir_path, copy_path)) = copy_target {
                if let Err(e) = std::fs::create_dir_all(&dir_path) {
                    tracing::warn!("creating Window {id} capture folder failed: {e}");
                } else if let Err(e) = std::fs::write(&copy_path, &*bytes_for_disk) {
                    tracing::warn!("saving Window {id} capture copy failed: {e}");
                }
            }
        });
        (None, None, true, saved_str)
    };

    let user_turn_id = core.db.add_turn(
        snap.thread_id,
        NewTurn { role: Role::User, kind: TurnKind::Capture, text: String::new(), media: vec![media], clip_path: None, saved_path, status: TurnStatus::Done, model: None, parent_turn_id: None },
    )?;
    if settings.pruning.is_enabled() {
        super::lifecycle::spawn_pruning(core);
    }
    {
        let mut metrics = core.metrics.lock();
        metrics.capture_encode_ms = Some(encode_ms);
        metrics.captures += 1;
        metrics.last_backend = Some(format!("{:?}", grabbed.backend));
    }
    tracing::info!(id, encode_ms, backend = ?grabbed.backend, bytes = size, "captured");
    if !run_ai {
        core.emit(EVT_THREAD, ThreadChanged { thread_id: snap.thread_id, window_id: Some(id) });
        core.emit(EVT_HISTORY, ());
        return Ok(());
    }
    let answer_turn_id = core.db.add_turn(snap.thread_id, answer_turn(&snap.model, None))?;
    start_generation(
        core,
        GenRequest {
            thread_id: snap.thread_id,
            window_id: Some(id),
            answer_turn_id,
            provider: snap.provider,
            model: snap.model,
            protocol: snap.protocol,
            deliver: true,
            trigger: Some(trigger),
            folder_context: folder_ai_context.clone(),
            folder_output: folder_output.clone(),
        },
    );
    core.emit(EVT_THREAD, ThreadChanged { thread_id: snap.thread_id, window_id: Some(id) });
    qc_start(
        core,
        id,
        CaptureCtx {
            thread_id: snap.thread_id,
            user_turn_id,
            answer_turn_id,
            folder_context: folder_ai_context,
            folder_output,
        },
    );
    Ok(())
}

/// Capture every open Window at once; each dispatches its own request (PRD §5.3).
pub async fn capture_all(core: &CoreRef) -> IpcResult<u32> {
    let ids: Vec<u8> = core.windows.lock().values().filter(|w| w.recording.is_none()).map(|w| w.id).collect();
    let results = futures::future::join_all(ids.iter().map(|id| capture_window(core, *id))).await;
    let mut dispatched = 0;
    for (id, result) in ids.iter().zip(results) {
        match result {
            Ok(()) => dispatched += 1,
            Err(e) => tracing::warn!("capture all: Window {id}: {}", e.message),
        }
    }
    Ok(dispatched)
}

// ── Quick-Context (PRD §5.4) ────────────────────────────────────────────────────────────────

fn qc_window_focus(core: &CoreRef, id: u8) {
    if let Some(window) = core.app.get_webview_window(&webviews::qc_label(id)) {
        webviews::give_keyboard(&window);
    }
}

/// Keep the focus hotkey registered only while a countdown is waiting for it.
fn refresh_qc_hotkey(core: &CoreRef) {
    let waiting = core.windows.lock().values().any(|w| w.qc.as_ref().is_some_and(|q| !q.engaged));
    let combo = core.settings.get().hotkeys.quick_context_focus;
    if !combo.is_empty() {
        core.hotkeys.set_quick_context_active(&combo, waiting);
    }
}

/// A capture fired: show the box and start the countdown.
pub fn qc_start(core: &CoreRef, id: u8, capture: CaptureCtx) {
    let settings = core.settings.get();
    if !settings.quick_context.enabled {
        return;
    }
    let combo = settings.hotkeys.quick_context_focus.clone();
    let hint = if !combo.is_empty() && core.hotkeys.set_quick_context_active(&combo, true) == HotkeyState::Registered { combo } else { String::new() };
    let generation = core.next_id();
    let seconds = settings.quick_context.seconds;
    let (rect, event) = {
        let mut windows = core.windows.lock();
        let Some(w) = windows.get_mut(&id) else { return };
        let event = QuickContextEvent::Show { window_id: id, color: w.color.clone(), seconds, hint };
        // A box that is already engaged keeps the foreground window it will hand focus back to.
        let previous_foreground = w.qc.as_ref().filter(|q| q.engaged).map(|q| q.previous_foreground).unwrap_or_else(winutil::foreground);
        w.qc = Some(QcState { capture, event: event.clone(), started: Instant::now(), engaged: false, previous_foreground, generation });
        (w.rect, event)
    };
    webviews::show_quick_context(core, id, rect);
    core.emit(EVT_QUICK_CONTEXT, event);
    let core = core.clone();
    spawn(async move {
        // The webview fades the box out itself at zero; this is the backstop.
        tokio::time::sleep(Duration::from_secs_f32(seconds) + Duration::from_millis(700)).await;
        let expired = core.windows.lock().get(&id).and_then(|w| w.qc.as_ref()).is_some_and(|q| q.generation == generation && !q.engaged);
        if expired {
            qc_close(&core, id);
        }
    });
}

/// Hide the box. Focus goes back to where it was when the user had engaged it.
pub fn qc_close(core: &CoreRef, id: u8) {
    qc_close_with(core, id, true);
}

/// `restore_focus` is false when the user already moved on to another window themselves.
pub fn qc_close_with(core: &CoreRef, id: u8, restore_focus: bool) {
    let taken = core.windows.lock().get_mut(&id).and_then(|w| w.qc.take());
    let Some(qc) = taken else { return };
    if let Some(window) = core.app.get_webview_window(&webviews::qc_label(id)) {
        if let Some(hwnd) = webviews::hwnd_of(&window) {
            winutil::hide(hwnd);
            winutil::set_noactivate(hwnd, true, false);
        }
    }
    core.emit(EVT_QUICK_CONTEXT, QuickContextEvent::Hide { window_id: id });
    if qc.engaged && restore_focus {
        winutil::set_foreground(qc.previous_foreground);
    }
    refresh_qc_hotkey(core);
}

/// Is the box of Window `id` open and holding the keyboard?
pub fn qc_engaged(core: &CoreRef, id: u8) -> bool {
    core.windows.lock().get(&id).and_then(|w| w.qc.as_ref()).is_some_and(|q| q.engaged)
}

pub fn qc_current(core: &CoreRef, id: u8) -> Option<QuickContextEvent> {
    let windows = core.windows.lock();
    let qc = windows.get(&id)?.qc.as_ref()?;
    match &qc.event {
        QuickContextEvent::Show { window_id, color, seconds, hint } if !qc.engaged => {
            let remaining = seconds - qc.started.elapsed().as_secs_f32();
            (remaining > 0.0).then(|| QuickContextEvent::Show { window_id: *window_id, color: color.clone(), seconds: *seconds, hint: hint.clone() })
        }
        _ => Some(QuickContextEvent::Focus { window_id: id }),
    }
}

/// The user clicked into the box: stop the countdown and give it the keyboard.
pub fn qc_engage(core: &CoreRef, id: u8) {
    let engaged = {
        let mut windows = core.windows.lock();
        match windows.get_mut(&id).and_then(|w| w.qc.as_mut()) {
            Some(qc) => {
                qc.engaged = true;
                true
            }
            None => false,
        }
    };
    if engaged {
        core.touch(id);
        qc_window_focus(core, id);
        refresh_qc_hotkey(core);
    }
}

/// The focus hotkey: engage the newest box that is still counting down.
pub fn qc_focus_hotkey(core: &CoreRef) {
    let target = core.windows.lock().values().filter_map(|w| w.qc.as_ref().filter(|q| !q.engaged).map(|q| (q.started, w.id))).max().map(|(_, id)| id);
    if let Some(id) = target {
        qc_engage(core, id);
        core.emit(EVT_QUICK_CONTEXT, QuickContextEvent::Focus { window_id: id });
    }
}

/// Enter in the box: send the typed context by the configured plan.
pub fn qc_submit(core: &CoreRef, id: u8, text: &str) -> IpcResult<()> {
    let ctx = core.windows.lock().get(&id).and_then(|w| w.qc.as_ref().map(|q| q.capture.clone()));
    qc_close(core, id);
    let text = text.trim();
    let Some(ctx) = ctx else { return Ok(()) };
    if text.is_empty() {
        return Ok(());
    }
    match core.settings.get().quick_context.plan {
        ContextPlan::AbortResend => resend_with_context(core, id, ctx, text),
        ContextPlan::Append => {
            if core.gens.lock().contains_key(&ctx.answer_turn_id) {
                if let Some(w) = core.windows.lock().get_mut(&id) {
                    w.queued_context = Some((ctx.answer_turn_id, text.to_string()));
                }
                Ok(())
            } else {
                send_followup(core, ctx.thread_id, text, None, None, None)
            }
        }
    }
}

/// Plan B: cancel the first request and send the exact same capture again with the context.
fn resend_with_context(core: &CoreRef, id: u8, ctx: CaptureCtx, text: &str) -> IpcResult<()> {
    let snap = {
        let windows = core.windows.lock();
        let w = windows.get(&id).ok_or_else(|| IpcError::not_found(format!("Window {id}")))?;
        WindowSnapshot { rect: w.rect, thread_id: w.thread_id, provider: w.provider, model: w.model.clone(), protocol: w.protocol.clone(), save_dir: w.save_dir.clone() }
    };
    let thread = core.db.get_thread(ctx.thread_id)?.ok_or_else(|| IpcError::not_found("thread"))?;
    let tail: Vec<i64> = thread.turns.iter().rev().take(2).map(|t| t.id).collect();
    if snap.thread_id != ctx.thread_id || tail != [ctx.answer_turn_id, ctx.user_turn_id] {
        // Something else was added to the thread meanwhile: the context becomes a follow-up.
        return send_followup(core, ctx.thread_id, text, None, None, None);
    }
    // Take the turn away from the running task before cancelling, so it exits without a trace.
    if let Some(old) = core.gens.lock().remove(&ctx.answer_turn_id) {
        old.cancel.cancel();
    }
    core.emit(EVT_STREAM, StreamEvent::End { thread_id: ctx.thread_id, turn_id: ctx.answer_turn_id, status: TurnStatus::Cancelled, error: None });
    core.db.delete_turn(ctx.answer_turn_id)?;
    core.db.set_turn_text(ctx.user_turn_id, text)?;
    let answer_turn_id = core.db.add_turn(ctx.thread_id, answer_turn(&snap.model, None))?;
    start_generation(
        core,
        GenRequest {
            thread_id: ctx.thread_id,
            window_id: Some(id),
            answer_turn_id,
            provider: snap.provider,
            model: snap.model,
            protocol: snap.protocol,
            deliver: true,
            trigger: None,
            folder_context: ctx.folder_context,
            folder_output: ctx.folder_output,
        },
    );
    core.emit(EVT_THREAD, ThreadChanged { thread_id: ctx.thread_id, window_id: Some(id) });
    Ok(())
}

// ── Inference ───────────────────────────────────────────────────────────────────────────────

pub struct GenRequest {
    pub thread_id: i64,
    pub window_id: Option<u8>,
    pub answer_turn_id: i64,
    pub provider: ProviderId,
    pub model: String,
    pub protocol: String,
    /// Capture and recording answers are delivered (popup or badge) and auto-sent to the
    /// Window's Send-To target; typed follow-ups are not.
    pub deliver: bool,
    /// When the user triggered the capture, for the latency budget.
    pub trigger: Option<Instant>,
    /// Folder context block (from `<folder>/snipa.md`) appended to the system prompt for this capture.
    pub folder_context: Option<String>,
    /// Capture `.md` file path to receive `## Answer` when this capture finishes or fails.
    pub folder_output: Option<std::path::PathBuf>,
}

/// Register the request (the Window's spinner lights up at once) and run it in the background.
pub fn start_generation(core: &CoreRef, request: GenRequest) {
    let cancel = CancellationToken::new();
    let run = core.next_id();
    core.gens.lock().insert(request.answer_turn_id, Generation { thread_id: request.thread_id, window_id: request.window_id, cancel: cancel.clone(), run });
    if let Some(id) = request.window_id {
        sync_window(core, id);
    }
    core.emit(EVT_STREAM, StreamEvent::Start { thread_id: request.thread_id, turn_id: request.answer_turn_id, window_id: request.window_id });
    let core = core.clone();
    spawn(async move { run_generation(core, request, cancel, run).await });
}

fn provider_label(id: ProviderId) -> &'static str {
    match id {
        ProviderId::Gemini => "Gemini",
        ProviderId::Claude => "Claude",
        ProviderId::OpenaiCompat => "the OpenAI compatible provider",
        ProviderId::CliBridge => "the CLI bridge",
    }
}

fn friendly(error: &ProviderError, provider: ProviderId) -> String {
    match error {
        ProviderError::MissingKey => format!("No API key is stored for {}. Add one in Settings under AI providers.", provider_label(provider)),
        ProviderError::Auth => format!("{} rejected the API key. Check it in Settings under AI providers.", provider_label(provider)),
        ProviderError::LocalOnly => "Local only mode is on, so this provider is blocked. Use a local model or turn it off in Settings under Privacy.".to_string(),
        other => other.to_string(),
    }
}

type Outcome = (String, TurnStatus, Option<String>);

async fn generate(core: &CoreRef, request: &GenRequest, cancel: &CancellationToken) -> Outcome {
    let settings = core.settings.get();
    let fail = |message: String| (String::new(), TurnStatus::Error, Some(message));
    let provider = match core.router.provider(request.provider, &settings.providers, &settings.privacy) {
        Ok(provider) => provider,
        Err(e) => return fail(friendly(&e, request.provider)),
    };
    let supports_video = provider.supports_video();
    let built = {
        let (core, thread_id, turn_id) = (core.clone(), request.thread_id, request.answer_turn_id);
        let (model, protocol, recent, folder_context) = (request.model.clone(), request.protocol.clone(), settings.vision.recent_images, request.folder_context.clone());
        blocking(move || build_request(&core, thread_id, turn_id, &model, &protocol, supports_video, recent, folder_context.as_deref())).await
    };
    let inference_request = match built {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return fail(format!("{e:#}")),
        Err(e) => return fail(e.message),
    };
    if let Some(trigger) = request.trigger {
        // The request is built and encoded; from here it is in the HTTP client's hands. (The
        // provider call below returns only once the server has answered with its headers.)
        let ms = trigger.elapsed().as_secs_f64() * 1000.0;
        core.metrics.lock().capture_dispatch_ms = Some(ms);
        tracing::info!(dispatch_ms = ms, provider = request.provider.as_str(), "capture dispatched");
    }
    let mut stream = tokio::select! {
        _ = cancel.cancelled() => return (String::new(), TurnStatus::Cancelled, None),
        opened = provider.stream(inference_request, cancel.clone()) => match opened {
            Ok(stream) => stream,
            Err(ProviderError::Cancelled) => return (String::new(), TurnStatus::Cancelled, None),
            Err(e) => return fail(friendly(&e, request.provider)),
        },
    };

    let mut text = String::new();
    let mut saved = Instant::now();
    loop {
        let item = tokio::select! {
            _ = cancel.cancelled() => return (text, TurnStatus::Cancelled, None),
            item = stream.next() => item,
        };
        match item {
            None => break,
            Some(Ok(StreamDelta::Text(delta))) => {
                if delta.is_empty() {
                    continue;
                }
                if text.is_empty() {
                    first_token(core, request);
                }
                text.push_str(&delta);
                core.emit(EVT_STREAM, StreamEvent::Delta { thread_id: request.thread_id, turn_id: request.answer_turn_id, text: delta });
                if saved.elapsed() > Duration::from_millis(1200) {
                    // Checkpoint, so a crash mid-stream still leaves the partial answer in history.
                    if core.gens.lock().contains_key(&request.answer_turn_id) {
                        let _ = core.db.update_turn(request.answer_turn_id, &text, TurnStatus::Streaming, None);
                    }
                    saved = Instant::now();
                }
            }
            Some(Ok(StreamDelta::Usage { input_tokens, output_tokens, cached_input_tokens })) => {
                tracing::info!(input_tokens, output_tokens, cached_input_tokens, "usage");
            }
            Some(Err(ProviderError::Cancelled)) => return (text, TurnStatus::Cancelled, None),
            Some(Err(e)) => return (text, TurnStatus::Error, Some(friendly(&e, request.provider))),
        }
    }
    if text.trim().is_empty() {
        return fail("The model returned an empty answer.".to_string());
    }
    (text, TurnStatus::Done, None)
}

/// PRD §5.5 Mode 1: the panel opens as soon as the first token streams back, without focus.
fn first_token(core: &CoreRef, request: &GenRequest) {
    if let Some(trigger) = request.trigger {
        let ms = trigger.elapsed().as_secs_f64() * 1000.0;
        core.metrics.lock().first_token_ms = Some(ms);
        tracing::info!(first_token_ms = ms, "first token");
    }
    if let (true, Some(id)) = (request.deliver, request.window_id) {
        if core.settings.get().delivery == DeliveryMode::AutoPopup {
            let _ = open_panel(core, id);
        }
    }
}

fn title_from_answer(answer: &str) -> Option<String> {
    let line = answer.lines().map(|l| l.trim_matches(|c: char| c.is_whitespace() || "#*_`>|-".contains(c))).find(|l| !l.is_empty())?;
    let mut title: String = line.chars().take(64).collect();
    if line.chars().count() > 64 {
        title.push('…');
    }
    Some(title)
}

async fn run_generation(core: CoreRef, request: GenRequest, cancel: CancellationToken, run: u64) {
    let (text, status, error) = generate(&core, &request, &cancel).await;
    let turn_id = request.answer_turn_id;
    // A superseded run (Plan B re-send, deleted thread) no longer owns the turn: leave no trace.
    let mine = {
        let mut gens = core.gens.lock();
        if gens.get(&turn_id).is_some_and(|g| g.run == run) {
            gens.remove(&turn_id);
            true
        } else {
            false
        }
    };
    if !mine {
        return;
    }
    if let Err(e) = core.db.update_turn(turn_id, &text, status, error.as_deref()) {
        tracing::error!("saving answer failed: {e}");
    }
    if let Some(output_path) = request.folder_output.clone() {
        let model = request.model.clone();
        let append_body = match status {
            TurnStatus::Done => Some(text.clone()),
            TurnStatus::Error => Some(format!("Error: {}", error.as_deref().unwrap_or("Unknown error"))),
            TurnStatus::Cancelled | TurnStatus::Pending | TurnStatus::Streaming => None,
        };
        if let Some(answer_text) = append_body {
            if let Err(e) = blocking(move || folder_actions::append_answer(&output_path, &model, &answer_text)).await.and_then(|r| r.map_err(IpcError::from)) {
                tracing::warn!("appending AI answer to folder file failed: {e}");
            }
        }
    }
    if status == TurnStatus::Done {
        if let Ok(Some(thread)) = core.db.get_thread(request.thread_id) {
            let first_answer = thread.turns.iter().filter(|t| t.role == Role::Assistant && t.status == TurnStatus::Done).count() == 1;
            let user_renamed = core.windows.lock().values().any(|w| w.thread_id == request.thread_id && w.thread_title.is_some());
            if first_answer && !user_renamed && is_default_thread_title(&thread.title) {
                if let Some(title) = title_from_answer(&text) {
                    let _ = core.db.set_thread_title(request.thread_id, &title);
                }
            }
        }
    }
    core.emit(EVT_STREAM, StreamEvent::End { thread_id: request.thread_id, turn_id, status, error: error.clone() });
    let window_id = request.window_id.filter(|id| core.windows.lock().get(id).is_some_and(|w| w.thread_id == request.thread_id));
    core.emit(EVT_THREAD, ThreadChanged { thread_id: request.thread_id, window_id });
    core.emit(EVT_HISTORY, ());

    let Some(id) = window_id else { return };
    let settings = core.settings.get();
    let mut queued = None;
    let mut send_to = SendTo::None;
    // Window getters go through the UI thread: never call them while holding a lock.
    let visible = panel_visible(&core, id);
    {
        let mut windows = core.windows.lock();
        if let Some(w) = windows.get_mut(&id) {
            if request.deliver && status != TurnStatus::Cancelled && !visible {
                match settings.delivery {
                    DeliveryMode::AlertBadge => w.unread = true,
                    DeliveryMode::AutoPopup => {}
                }
            }
            if w.queued_context.as_ref().is_some_and(|(turn, _)| *turn == turn_id) {
                queued = w.queued_context.take().map(|(_, text)| text);
            }
            send_to = w.send_to;
        }
    }
    if request.deliver && status != TurnStatus::Cancelled && settings.delivery == DeliveryMode::AutoPopup {
        // Covers answers that failed before any token arrived: the error is still shown.
        let _ = open_panel(&core, id);
    }
    sync_window(&core, id);
    if request.deliver && status == TurnStatus::Done && send_to != SendTo::None {
        match send_turn_to(&core, turn_id, send_to).await {
            Ok(message) => tracing::info!("send to: {message}"),
            Err(e) => tracing::warn!("send to failed: {}", e.message),
        }
    }
    // Plan A: context typed while this answer was streaming goes out as the next message.
    if let Some(text) = queued {
        if status != TurnStatus::Cancelled {
            if let Err(e) = send_followup(&core, request.thread_id, &text, None, None, None) {
                tracing::warn!("queued context: {}", e.message);
            }
        }
    }
}

fn load_media(core: &CoreRef, path: &str) -> anyhow::Result<Arc<Vec<u8>>> {
    if let Some(bytes) = core.cached_media(path) {
        return Ok(bytes);
    }
    if !core.paths.is_media_path(std::path::Path::new(path)) {
        anyhow::bail!("capture file is missing: {path}");
    }
    Ok(Arc::new(std::fs::read(path)?))
}

fn storyboard_manifest(media: &[MediaRef]) -> String {
    let frames: Vec<String> = media.iter().enumerate().map(|(i, m)| format!("Frame {} @ {:.1}s", i + 1, m.t_ms.unwrap_or(0) as f32 / 1000.0)).collect();
    format!("Keyframes from a screen recording, in order: {}.", frames.join(", "))
}

pub(crate) fn compose_system_prompt(protocol_text: String, folder_context: Option<&str>) -> String {
    match folder_context.filter(|ctx| !ctx.trim().is_empty()) {
        Some(ctx) => format!("{}\n\nFolder context (from snipa.md):\n{}", protocol_text.trim_end(), ctx),
        None => protocol_text,
    }
}

/// The transcript for the answer turn `answer_turn_id`: every completed exchange before it plus
/// the user turn it answers, with pixels only inside the sliding vision window (PRD §7.2).
fn build_request(
    core: &CoreRef,
    thread_id: i64,
    answer_turn_id: i64,
    model: &str,
    protocol: &str,
    supports_video: bool,
    recent_images: u32,
    folder_context: Option<&str>,
) -> anyhow::Result<InferenceRequest> {
    let thread = core.db.get_thread(thread_id)?.ok_or_else(|| anyhow::anyhow!("the thread no longer exists"))?;

    // Keep user turns whose answer completed, drop the ones whose answer was cancelled, failed
    // or is still streaming (another request owns those), and end on the turn being answered.
    let mut kept: Vec<&Turn> = Vec::new();
    let mut pending: Vec<&Turn> = Vec::new();
    let mut reached = false;
    for turn in &thread.turns {
        if turn.id == answer_turn_id {
            reached = true;
            break;
        }
        match turn.role {
            Role::User => pending.push(turn),
            Role::Assistant => {
                if turn.status == TurnStatus::Done && !turn.text.trim().is_empty() && !pending.is_empty() {
                    kept.append(&mut pending);
                    kept.push(turn);
                } else {
                    pending.clear();
                }
            }
        }
    }
    if !reached || pending.is_empty() {
        anyhow::bail!("there is nothing to answer in this thread");
    }
    kept.append(&mut pending);

    // If the turn being answered is linked to a specific capture, keep that capture's pixels
    // loaded even if it fell outside the sliding vision window, and label the link for the model.
    let linked_parent = kept.last().and_then(|t| t.parent_turn_id);
    let mut capture_numbers: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    let mut cap_idx = 0usize;
    for t in &kept {
        if t.role == Role::User && matches!(t.kind, TurnKind::Capture | TurnKind::Recording) {
            cap_idx += 1;
            capture_numbers.insert(t.id, cap_idx);
        }
    }

    // Only turns inside the vision window (plus any explicitly linked parent capture) have their
    // files read; older ones get a placeholder that `apply_sliding_vision_window` strips below.
    let media_turns = kept.iter().filter(|t| t.role == Role::User && !t.media.is_empty()).count();
    let first_loaded = media_turns.saturating_sub(recent_images as usize + 1);
    let mut seen_media = 0usize;
    let mut turns: Vec<ChatTurn> = Vec::new();
    let mut linked_turn_idx: Option<usize> = None;
    for turn in kept {
        if turn.role == Role::Assistant {
            turns.push(ChatTurn::assistant(turn.text.clone()));
            continue;
        }
        let mut text = turn.text.clone();
        if let Some(pid) = turn.parent_turn_id {
            if let Some(n) = capture_numbers.get(&pid) {
                text = format!("[Referring specifically to Capture #{n}]\n{text}");
            }
        }
        let mut media: Vec<Media> = Vec::new();
        if !turn.media.is_empty() {
            let is_linked_parent = linked_parent == Some(turn.id);
            let load = seen_media >= first_loaded || is_linked_parent;
            seen_media += 1;
            if !load {
                media.push(Media::Image { mime: "image/png".into(), data: Arc::new(Vec::new()) });
            } else if turn.kind == TurnKind::Recording {
                let fresh = core.fresh_recordings.lock().get(&turn.id).filter(|f| f.as_video == supports_video || !f.as_video).cloned();
                let clip = turn.clip_path.as_deref().filter(|_| supports_video);
                let manifest = if let Some(fresh) = fresh {
                    media = fresh.media;
                    fresh.manifest
                } else if let Some(clip) = clip {
                    let duration_ms = turn.media.last().and_then(|m| m.t_ms).unwrap_or(0);
                    media.push(Media::Video { mime: "video/mp4".into(), data: load_media(core, clip)?, duration_ms });
                    String::new()
                } else {
                    for m in turn.media.iter().take(STORYBOARD_FRAMES) {
                        media.push(Media::Image { mime: m.mime.clone(), data: load_media(core, &m.path)? });
                    }
                    storyboard_manifest(&turn.media[..turn.media.len().min(STORYBOARD_FRAMES)])
                };
                let ask = if text.trim().is_empty() { RECORDING_PROMPT.to_string() } else { text };
                text = if manifest.is_empty() { ask } else { format!("{manifest}\n\n{ask}") };
            } else {
                for m in &turn.media {
                    media.push(Media::Image { mime: m.mime.clone(), data: load_media(core, &m.path)? });
                }
                if text.trim().is_empty() {
                    text = CAPTURE_PROMPT.to_string();
                }
            }
            if let Some(n) = capture_numbers.get(&turn.id) {
                if linked_parent.is_some() {
                    text = format!("[Capture #{n}]\n{text}");
                }
            }
            if is_linked_parent {
                linked_turn_idx = Some(turns.len());
            }
        }
        // Providers want alternating roles: fold consecutive user turns into one.
        match turns.last_mut() {
            Some(last) if last.role == inference::ChatRole::User => {
                if !last.text.is_empty() && !text.is_empty() {
                    last.text.push_str("\n\n");
                }
                last.text.push_str(&text);
                last.media.extend(media);
            }
            _ => turns.push(ChatTurn::user(text, media)),
        }
    }
    let saved_linked_media = linked_turn_idx.and_then(|i| turns.get(i).map(|t| t.media.clone()));
    inference::apply_sliding_vision_window(&mut turns, recent_images);
    if let (Some(i), Some(media)) = (linked_turn_idx, saved_linked_media) {
        if let Some(t) = turns.get_mut(i) {
            if t.media.is_empty() && !media.is_empty() {
                t.media = media;
            }
        }
    }
    for turn in &mut turns {
        turn.media.retain(|m| match m {
            Media::Image { data, .. } | Media::Video { data, .. } => !data.is_empty(),
        });
    }
    Ok(InferenceRequest { model: model.to_string(), system: compose_system_prompt(core.protocols.read(protocol), folder_context), turns, max_output_tokens: MAX_OUTPUT_TOKENS })
}

// ── Follow-ups, retry, stop, new thread ─────────────────────────────────────────────────────

fn thread_target(core: &CoreRef, thread: &Thread) -> (Option<u8>, ProviderId, String, String) {
    let windows = core.windows.lock();
    match windows.values().find(|w| w.thread_id == thread.id) {
        Some(w) => (Some(w.id), w.provider, w.model.clone(), w.protocol.clone()),
        None => (None, thread.provider, thread.model.clone(), thread.protocol.clone()),
    }
}

fn attach_paths(core: &CoreRef, paths: &[String], text: &mut String, media: &mut Vec<MediaRef>) {
    const MAX_TEXT_BYTES: usize = 64 * 1024;
    const MAX_DIR_ENTRIES: usize = 60;
    for raw in paths {
        let p = std::path::Path::new(raw.trim());
        if !p.exists() {
            continue;
        }
        if p.is_dir() {
            let mut names: Vec<String> = std::fs::read_dir(p)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if e.path().is_dir() { format!("{name}/") } else { name }
                })
                .collect();
            names.sort();
            let total = names.len();
            names.truncate(MAX_DIR_ENTRIES);
            let mut block = format!("\n\n[Attached folder: {}]\n", p.display());
            if names.is_empty() {
                block.push_str("(empty folder)");
            } else {
                for n in &names {
                    block.push_str("- ");
                    block.push_str(n);
                    block.push('\n');
                }
                if total > MAX_DIR_ENTRIES {
                    block.push_str(&format!("... and {} more items\n", total - MAX_DIR_ENTRIES));
                }
            }
            text.push_str(block.trim_end());
            continue;
        }
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let img_mime = match ext.as_str() {
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "webp" => Some("image/webp"),
            "gif" => Some("image/gif"),
            _ => None,
        };
        if let Some(mime) = img_mime {
            if let Ok(bytes) = std::fs::read(p) {
                let (w, h) = image::load_from_memory(&bytes).map(|im| (im.width(), im.height())).unwrap_or((0, 0));
                let dest = Paths::unique_file(&core.paths.captures(), "attach", &ext);
                if std::fs::write(&dest, &bytes).is_ok() {
                    let dest_str = dest.to_string_lossy().into_owned();
                    core.cache_media(dest_str.clone(), Arc::new(bytes));
                    media.push(MediaRef { path: dest_str, mime: mime.to_string(), width: w, height: h, t_ms: None });
                }
            }
            continue;
        }
        if let Ok(bytes) = std::fs::read(p) {
            let slice = &bytes[..bytes.len().min(MAX_TEXT_BYTES)];
            if let Ok(content) = std::str::from_utf8(slice) {
                let label = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw.clone());
                let truncated = if bytes.len() > MAX_TEXT_BYTES { "\n... (truncated)" } else { "" };
                text.push_str(&format!("\n\n[Attached file: {label}]\n```\n{content}{truncated}\n```"));
            }
        }
    }
}

/// A typed follow-up in a thread (optionally switching models mid-thread, linking to a specific
/// capture turn, or attaching files/folders).
pub fn send_followup(
    core: &CoreRef,
    thread_id: i64,
    text: &str,
    choice: Option<ModelChoice>,
    parent_turn_id: Option<i64>,
    attachments: Option<Vec<String>>,
) -> IpcResult<()> {
    let mut full_text = text.trim().to_string();
    let mut media: Vec<MediaRef> = Vec::new();
    if let Some(paths) = attachments {
        attach_paths(core, &paths, &mut full_text, &mut media);
    }
    if full_text.is_empty() && media.is_empty() {
        return Err(invalid("Type a message or attach a file first"));
    }
    let thread = core.db.get_thread(thread_id)?.ok_or_else(|| IpcError::not_found("thread"))?;
    let parent_turn_id = parent_turn_id.filter(|pid| thread.turns.iter().any(|t| t.id == *pid));
    let (window_id, mut provider, mut model, protocol) = thread_target(core, &thread);
    if let Some(choice) = choice.filter(|c| !c.model.is_empty()) {
        provider = choice.provider;
        model = choice.model;
        core.db.set_thread_model(thread_id, provider, &model, &protocol)?;
    }
    core.db.add_turn(
        thread_id,
        NewTurn {
            role: Role::User,
            kind: TurnKind::Text,
            text: full_text,
            media,
            clip_path: None,
            saved_path: None,
            status: TurnStatus::Done,
            model: None,
            parent_turn_id,
        },
    )?;
    let answer_turn_id = core.db.add_turn(thread_id, answer_turn(&model, parent_turn_id))?;
    if let Some(id) = window_id {
        core.touch(id);
    }
    start_generation(core, GenRequest { thread_id, window_id, answer_turn_id, provider, model, protocol, deliver: false, trigger: None, folder_context: None, folder_output: None });
    core.emit(EVT_THREAD, ThreadChanged { thread_id, window_id });
    Ok(())
}

/// Re-run a failed or cancelled answer with the same input.
pub fn retry_turn(core: &CoreRef, turn_id: i64) -> IpcResult<()> {
    let turn = core.db.get_turn(turn_id)?.ok_or_else(|| IpcError::not_found("turn"))?;
    if turn.role != Role::Assistant {
        return Err(invalid("Only an answer can be retried"));
    }
    if core.gens.lock().contains_key(&turn_id) {
        return Ok(());
    }
    let thread = core.db.get_thread(turn.thread_id)?.ok_or_else(|| IpcError::not_found("thread"))?;
    let (window_id, provider, model, protocol) = thread_target(core, &thread);
    core.db.update_turn(turn_id, "", TurnStatus::Pending, None)?;
    start_generation(core, GenRequest { thread_id: thread.id, window_id, answer_turn_id: turn_id, provider, model, protocol, deliver: false, trigger: None, folder_context: None, folder_output: None });
    core.emit(EVT_THREAD, ThreadChanged { thread_id: thread.id, window_id });
    Ok(())
}

pub fn stop_generation(core: &CoreRef, thread_id: i64) {
    for generation in core.gens.lock().values().filter(|g| g.thread_id == thread_id) {
        generation.cancel.cancel();
    }
}

/// Cancel a single in-flight assistant turn without affecting other generations in the thread.
pub fn stop_turn(core: &CoreRef, turn_id: i64) {
    if let Some(generation) = core.gens.lock().get(&turn_id) {
        generation.cancel.cancel();
    }
}

/// Delete a snip/card (its user turn, its answers, and any linked follow-ups), cancelling any
/// in-flight generation for those turns and removing both internal media and its folder file.
pub fn delete_turn(core: &CoreRef, turn_id: i64) -> IpcResult<()> {
    let target = core.db.get_turn(turn_id)?.ok_or_else(|| IpcError::not_found("turn"))?;
    let thread = core.db.get_thread(target.thread_id)?.ok_or_else(|| IpcError::not_found("thread"))?;
    let mut ids = Vec::new();
    if target.role == Role::User {
        let mut collecting_answers = false;
        for t in &thread.turns {
            if t.id == turn_id {
                ids.push(t.id);
                collecting_answers = true;
                continue;
            }
            if t.parent_turn_id == Some(turn_id) {
                ids.push(t.id);
                continue;
            }
            if collecting_answers {
                if t.role == Role::Assistant && t.parent_turn_id.is_none() {
                    ids.push(t.id);
                } else if t.parent_turn_id.is_none() {
                    collecting_answers = false;
                }
            }
        }
    } else {
        ids.push(turn_id);
    }

    // Cancel and detach any in-flight generations belonging to the deleted turns first, so their
    // background tasks exit quietly without trying to update deleted rows.
    let mut cancelled_ids = Vec::new();
    {
        let mut gens = core.gens.lock();
        for &id in &ids {
            if let Some(old) = gens.remove(&id) {
                old.cancel.cancel();
                cancelled_ids.push(id);
            }
        }
    }
    for id in cancelled_ids {
        core.emit(EVT_STREAM, StreamEvent::End { thread_id: thread.id, turn_id: id, status: TurnStatus::Cancelled, error: None });
    }

    // If Quick-Context is currently open for this user turn, dismiss it.
    let qc_window = core
        .windows
        .lock()
        .values()
        .find(|w| w.qc.as_ref().is_some_and(|q| q.capture.user_turn_id == turn_id))
        .map(|w| w.id);
    if let Some(wid) = qc_window {
        qc_close(core, wid);
    }

    let (media_paths, saved_paths) = core.db.delete_turns(&ids)?;
    core.remove_media(&media_paths);
    for saved in saved_paths {
        let p = std::path::Path::new(&saved);
        if p.is_file() {
            if let Err(e) = std::fs::remove_file(p) {
                tracing::warn!(path = %p.display(), "deleting saved snip file failed: {e}");
            }
        }
    }

    let window_id = core.window_for_thread(thread.id);
    if let Some(wid) = window_id {
        sync_window(core, wid);
    }
    core.emit(EVT_THREAD, ThreadChanged { thread_id: thread.id, window_id });
    core.emit(EVT_HISTORY, ());
    Ok(())
}

pub(crate) fn is_default_thread_title(title: &str) -> bool {
    let t = title.trim();
    if t.is_empty() || t == "Classic snip" {
        return true;
    }
    t.strip_prefix("Window ")
        .and_then(|rest| rest.parse::<u8>().ok())
        .is_some_and(|n| (1..=MAX_WINDOWS as u8).contains(&n))
}

/// Rename a thread in History and/or a live Window workspace, preserving the name against auto-titling.
pub fn rename_thread(core: &CoreRef, thread_id: i64, title: &str) -> IpcResult<String> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(invalid("Thread name cannot be empty"));
    }
    let clean: String = trimmed.chars().take(160).collect();
    core.db.set_thread_title(thread_id, &clean).map_err(|_| IpcError::not_found("thread"))?;
    let window_id = {
        let mut windows = core.windows.lock();
        match windows.values_mut().find(|w| w.thread_id == thread_id) {
            Some(w) => {
                w.thread_title = Some(clean.clone());
                Some(w.id)
            }
            None => None,
        }
    };
    if window_id.is_some() {
        core.emit_windows();
    }
    core.emit(EVT_THREAD, ThreadChanged { thread_id, window_id });
    core.emit(EVT_HISTORY, ());
    Ok(clean)
}

/// New Thread / Clear Context for a live Window.
pub fn new_thread(core: &CoreRef, id: u8) -> IpcResult<i64> {
    let (old, color, protocol, provider, model) = {
        let windows = core.windows.lock();
        let w = windows.get(&id).ok_or_else(|| IpcError::not_found(format!("Window {id}")))?;
        (w.thread_id, w.color.clone(), w.protocol.clone(), w.provider, w.model.clone())
    };
    stop_generation(core, old);
    qc_close(core, id);
    let thread_id = core.db.create_thread(NewThread { title: format!("Window {id}"), color, protocol, provider, model })?;
    if let Some(w) = core.windows.lock().get_mut(&id) {
        w.thread_id = thread_id;
        w.thread_title = None;
        w.unread = false;
        w.queued_context = None;
    }
    delete_thread_if_empty(core, old);
    sync_window(core, id);
    core.emit(EVT_THREAD, ThreadChanged { thread_id, window_id: Some(id) });
    core.emit(EVT_HISTORY, ());
    Ok(thread_id)
}

// ── Chat panels & delivery ──────────────────────────────────────────────────────────────────

fn harness_visible(core: &CoreRef) -> bool {
    core.app.get_webview_window(webviews::HARNESS).is_some_and(|w| w.is_visible().unwrap_or(false))
}

fn panel_visible(core: &CoreRef, id: u8) -> bool {
    if core.app.get_webview_window(&webviews::chat_label(id)).is_some_and(|w| w.is_visible().unwrap_or(false)) {
        return true;
    }
    harness_visible(core) && core.windows.lock().get(&id).is_some_and(|w| w.panel_open)
}

/// Open (or focus) the centralized tabbed Harness workspace. Never activates.
pub fn open_harness(core: &CoreRef, focus_window_id: Option<u8>) -> IpcResult<()> {
    let anchor = focus_window_id.and_then(|id| core.windows.lock().get(&id).map(|w| w.rect));
    webviews::open_harness(core, focus_window_id, anchor)?;
    if let Some(id) = focus_window_id {
        let changed = {
            let mut windows = core.windows.lock();
            windows.get_mut(&id).is_some_and(|w| {
                let changed = !w.panel_open || w.unread;
                w.panel_open = true;
                w.unread = false;
                changed
            })
        };
        if changed {
            sync_window(core, id);
        }
    }
    Ok(())
}

/// Open (or re-show) a Window's Agent Chat Panel (or switch to its tab in the Harness) without taking focus.
pub fn open_panel(core: &CoreRef, id: u8) -> IpcResult<()> {
    let rect = core.windows.lock().get(&id).map(|w| w.rect).ok_or_else(|| IpcError::not_found(format!("Window {id}")))?;
    if core.settings.get().chat.use_harness {
        return open_harness(core, Some(id));
    }
    let label = webviews::chat_label(id);
    webviews::open_chat_panel(core, &label, format!("view=chat&id={id}&label={label}"), Some(rect))?;
    let changed = {
        let mut windows = core.windows.lock();
        windows.get_mut(&id).is_some_and(|w| {
            let changed = !w.panel_open || w.unread;
            w.panel_open = true;
            w.unread = false;
            changed
        })
    };
    if changed {
        sync_window(core, id);
    }
    Ok(())
}

/// Open a saved thread from History (or the live Window's panel when it is still open).
pub fn open_thread(core: &CoreRef, thread_id: i64) -> IpcResult<()> {
    if let Some(id) = core.window_for_thread(thread_id) {
        return open_panel(core, id);
    }
    core.db.get_thread(thread_id)?.ok_or_else(|| IpcError::not_found("thread"))?;
    let label = webviews::chat_thread_label(thread_id);
    webviews::open_chat_panel(core, &label, format!("view=chat&thread={thread_id}&label={label}"), None)?;
    Ok(())
}

/// The panel was hidden or closed.
pub fn panel_closed(core: &CoreRef, label: &str) {
    if label == webviews::HARNESS {
        let mut changed = false;
        for w in core.windows.lock().values_mut() {
            if std::mem::replace(&mut w.panel_open, false) {
                changed = true;
            }
        }
        if changed {
            core.emit_windows();
        }
        return;
    }
    if let Some(id) = webviews::chat_window_id(label) {
        let changed = core.windows.lock().get_mut(&id).is_some_and(|w| std::mem::replace(&mut w.panel_open, false));
        if changed {
            core.emit_windows();
        }
    }
}

pub fn close_panel(core: &CoreRef, label: &str) {
    if label == webviews::HARNESS || webviews::chat_window_id(label).is_some() {
        // A live Window's panel (or the Harness) is only hidden, so reopening is instant.
        webviews::hide_label(core, label);
    } else {
        webviews::close_label(core, label);
        core.ui.lock().panels.remove(label);
    }
    panel_closed(core, label);
}

pub fn mark_read(core: &CoreRef, id: u8) {
    // A hidden panel's webview keeps running and still believes it is on screen, so the badge
    // clears only when the panel really is visible.
    if !panel_visible(core, id) {
        return;
    }
    let changed = core.windows.lock().get_mut(&id).is_some_and(|w| std::mem::replace(&mut w.unread, false));
    if changed {
        sync_window(core, id);
    }
}

/// Hotkey: collapse / expand the most recently used Window's panel (or the Harness).
pub fn toggle_panel(core: &CoreRef) {
    let Some(id) = core.most_recent_window() else { return };
    let label = if core.settings.get().chat.use_harness { webviews::HARNESS.to_string() } else { webviews::chat_label(id) };
    if !panel_visible(core, id) {
        let _ = open_panel(core, id);
        webviews::set_panel_collapsed(core, &label, false);
    } else {
        let collapsed = webviews::panel_state(core, &label).collapsed;
        webviews::set_panel_collapsed(core, &label, !collapsed);
    }
}

// ── Send-To (PRD §10.1) ─────────────────────────────────────────────────────────────────────

pub fn copy_text(text: &str) -> IpcResult<()> {
    let mut clipboard = arboard::Clipboard::new().map_err(|e| IpcError::new("io", e.to_string()))?;
    clipboard.set_text(text.to_string()).map_err(|e| IpcError::new("io", e.to_string()))
}

/// Send one answer (with the capture it belongs to) to a target. Returns a short confirmation.
pub async fn send_turn_to(core: &CoreRef, turn_id: i64, target: SendTo) -> IpcResult<String> {
    use crate::mcp::export::{self, ExportPayload};
    let turn = core.db.get_turn(turn_id)?.ok_or_else(|| IpcError::not_found("turn"))?;
    if turn.role != Role::Assistant || turn.text.trim().is_empty() {
        return Err(invalid("There is no answer to send yet"));
    }
    let thread = core.db.get_thread(turn.thread_id)?.ok_or_else(|| IpcError::not_found("thread"))?;
    let question = thread.turns.iter().take_while(|t| t.id != turn_id).filter(|t| t.role == Role::User).last();
    let payload = ExportPayload {
        title: thread.title.clone(),
        question: question.map(|q| q.text.clone()).unwrap_or_default(),
        answer: turn.text.clone(),
        image_path: question.and_then(|q| q.media.first()).map(|m| std::path::PathBuf::from(&m.path)),
        model: turn.model.clone().unwrap_or_else(|| thread.model.clone()),
        created_at: turn.created_at,
    };
    let settings = core.settings.get();
    match target {
        SendTo::None => Err(invalid("Choose a target first")),
        SendTo::Clipboard => {
            let text = turn.text.clone();
            blocking(move || copy_text(&text)).await??;
            Ok("Copied to the clipboard".into())
        }
        SendTo::File => {
            let window_dir = core.windows.lock().values().find(|w| w.thread_id == thread.id).and_then(|w| w.save_dir.clone());
            let dir = window_dir
                .filter(|s| !s.trim().is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    if settings.send_to_config.file_dir.trim().is_empty() {
                        Paths::default_export_dir()
                    } else {
                        settings.send_to_config.file_dir.trim().into()
                    }
                });
            let path = blocking(move || export::to_file(&payload, &dir)).await?.map_err(|e| IpcError::new("io", format!("{e:#}")))?;
            Ok(format!("Saved to {}", path.display()))
        }
        SendTo::Obsidian => {
            let note = settings.send_to_config.obsidian_note.trim().to_string();
            if note.is_empty() {
                return Err(invalid("Choose a note in Settings under Connections first"));
            }
            let display = note.clone();
            blocking(move || export::to_obsidian(&payload, std::path::Path::new(&note))).await?.map_err(|e| IpcError::new("io", format!("{e:#}")))?;
            Ok(format!("Added to {display}"))
        }
        SendTo::Webhook => {
            let url = core.vault.get_secret("webhook").ok_or_else(|| invalid("Add a webhook address in Settings under Connections first"))?;
            export::to_webhook(&payload, &url, settings.privacy.local_only).await.map_err(|e| IpcError::new("io", format!("{e:#}")))?;
            Ok("Sent to the webhook".into())
        }
    }
}

// ── Recording (PRD §6) ──────────────────────────────────────────────────────────────────────

/// Store the answer to the hardware question and the cap that follows from it.
pub async fn hardware_check(core: &CoreRef, allow: bool) -> IpcResult<RecordingCap> {
    let cap = if allow { blocking(recording::compute_hardware_cap).await? } else { RecordingCap::laptop_safe() };
    let settings = core.settings.update(|s| {
        s.recording.permission = if allow { HardwarePermission::Allowed } else { HardwarePermission::Declined };
        s.recording.cap = cap.clone();
    })?;
    core.emit(EVT_SETTINGS, settings.clone());
    Ok(settings.recording.cap)
}

fn recording_tick(core: &CoreRef, id: u8, remaining_ms: u32) {
    let known = {
        let mut windows = core.windows.lock();
        match windows.get_mut(&id).and_then(|w| w.recording.as_mut()) {
            Some(run) => {
                run.remaining_ms = remaining_ms;
                true
            }
            None => false,
        }
    };
    if known {
        sync_window(core, id);
    }
}

/// Start a timed recording of a Window. Asks the hardware question the first time (PRD §6.2).
pub async fn record_window(core: &CoreRef, id: u8, duration_s: Option<u32>) -> IpcResult<()> {
    if core.windows.lock().get(&id).is_none() {
        return Err(IpcError::not_found(format!("Window {id}")));
    }
    if core.settings.get().recording.permission == HardwarePermission::Unasked {
        let allow = ask(
            core,
            DialogKind::HardwarePermission,
            "Recording length",
            "Allow Snipa to check your CPU, RAM, and GPU encoder specs to calculate the maximum safe recording length for this PC?",
            "Allow Hardware Check",
            "Use Standard Laptop Defaults",
        )
        .await;
        hardware_check(core, allow).await?;
    }
    let snap = snapshot(core, id)?;
    let settings = core.settings.get();
    let cap = settings.recording.cap.clone();
    let seconds = duration_s.unwrap_or(settings.recording.duration_s).clamp(1, cap.max_seconds.max(1));
    let total_ms = seconds * 1000;
    let tick_core = core.clone();
    let on_tick: Arc<dyn Fn(u32) + Send + Sync> = Arc::new(move |remaining| recording_tick(&tick_core, id, remaining));
    let handle = recording::start(
        core.capture.clone(),
        RecordingRequest { rect: snap.rect, duration: Duration::from_secs(seconds as u64), cap },
        settings.vision.clone(),
        on_tick,
    )
    .map_err(|e| IpcError::new("io", format!("{e:#}")))?;
    let stop = Arc::new(tokio::sync::Notify::new());
    if let Some(w) = core.windows.lock().get_mut(&id) {
        w.recording = Some(RecordingRun { stop: stop.clone(), remaining_ms: total_ms, total_ms });
    }
    sync_window(core, id);
    tracing::info!(id, seconds, "recording started");

    let core = core.clone();
    spawn(async move {
        tokio::select! {
            _ = stop.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(total_ms as u64 + 250)) => {}
        }
        handle.stop();
        let result = handle.finish().await;
        let still_open = {
            let mut windows = core.windows.lock();
            match windows.get_mut(&id) {
                Some(w) if w.thread_id == snap.thread_id => {
                    w.recording = None;
                    true
                }
                Some(w) => {
                    w.recording = None;
                    false
                }
                None => false,
            }
        };
        if core.windows.lock().contains_key(&id) {
            sync_window(&core, id);
        }
        if !still_open {
            return;
        }
        let outcome = match result {
            Ok(clip) => dispatch_recording(&core, id, snap, clip).await,
            Err(e) => Err(IpcError::new("io", format!("{e:#}"))),
        };
        if let Err(e) = outcome {
            report(&core, "Recording failed", e.message);
        }
    });
    Ok(())
}

pub fn stop_recording(core: &CoreRef, id: u8) {
    if let Some(run) = core.windows.lock().get(&id).and_then(|w| w.recording.as_ref()) {
        run.stop.notify_one();
    }
}

/// Save the clip and its storyboard, then send it to the Window's model (PRD §6.1 step 4).
async fn dispatch_recording(core: &CoreRef, id: u8, snap: WindowSnapshot, clip: Recording) -> IpcResult<()> {
    let settings = core.settings.get();
    let redact = settings.privacy.pre_send_redaction;
    // Redaction works on still frames, so a redacted recording always goes out as a storyboard.
    let supports_video = !redact && core.router.provider(snap.provider, &settings.providers, &settings.privacy).map(|p| p.supports_video()).unwrap_or(false);
    let captures_dir = core.paths.captures();
    let clips_dir = core.paths.clips();
    type Prepared = (Vec<MediaRef>, Option<String>, FreshRecording);
    let prepared: Prepared = blocking(move || -> anyhow::Result<Prepared> {
        let (mut frames, storyboard_manifest) = clip.storyboard(STORYBOARD_FRAMES);
        let (mut media, mut manifest) = inference::media_for_recording(&clip, supports_video, STORYBOARD_FRAMES);
        if redact {
            for frame in &mut frames {
                let mut pixels = imaging::decode(&frame.image.bytes)?;
                ocr::redact_frame(&mut pixels).map_err(|e| anyhow::anyhow!("Pre-send redaction is on, but local OCR failed: {e}"))?;
                frame.image = imaging::encode(&pixels, ImageFormat::Png)?;
            }
            media = frames.iter().map(|f| Media::Image { mime: f.image.mime.to_string(), data: Arc::new(f.image.bytes.clone()) }).collect();
            manifest = storyboard_manifest;
        }
        let mut refs = Vec::new();
        for frame in &frames {
            let path = Paths::unique_file(&captures_dir, &format!("w{id}-rec"), "png");
            std::fs::write(&path, &frame.image.bytes)?;
            refs.push(media_ref(&path, &frame.image, Some(frame.t_ms)));
        }
        // With redaction on the raw clip is not kept: it would hold the unmasked pixels.
        let clip_path = if redact {
            None
        } else {
            let path = Paths::unique_file(&clips_dir, &format!("w{id}"), "mp4");
            std::fs::write(&path, &clip.mp4)?;
            Some(path.to_string_lossy().into_owned())
        };
        Ok((refs, clip_path, FreshRecording { media, manifest, as_video: supports_video }))
    })
    .await?
    .map_err(|e| IpcError::new("io", format!("{e:#}")))?;
    let (refs, clip_path, fresh) = prepared;

    if core.windows.lock().get(&id).map(|w| w.thread_id) != Some(snap.thread_id) {
        return Ok(());
    }
    let user_turn_id = core.db.add_turn(
        snap.thread_id,
        NewTurn { role: Role::User, kind: TurnKind::Recording, text: String::new(), media: refs, clip_path, saved_path: None, status: TurnStatus::Done, model: None, parent_turn_id: None },
    )?;
    {
        let mut cache = core.fresh_recordings.lock();
        cache.clear();
        cache.insert(user_turn_id, fresh);
    }
    let answer_turn_id = core.db.add_turn(snap.thread_id, answer_turn(&snap.model, None))?;
    start_generation(
        core,
        GenRequest {
            thread_id: snap.thread_id,
            window_id: Some(id),
            answer_turn_id,
            provider: snap.provider,
            model: snap.model,
            protocol: snap.protocol,
            deliver: true,
            trigger: None,
            folder_context: None,
            folder_output: None,
        },
    );
    core.emit(EVT_THREAD, ThreadChanged { thread_id: snap.thread_id, window_id: Some(id) });
    qc_start(core, id, CaptureCtx { thread_id: snap.thread_id, user_turn_id, answer_turn_id, folder_context: None, folder_output: None });
    Ok(())
}

// ── Native events ───────────────────────────────────────────────────────────────────────────

fn log_err<T>(what: &str, result: IpcResult<T>) {
    if let Err(e) = result {
        tracing::warn!("{what}: {}", e.message);
    }
}

/// Bring the AI Window frames back after a selection (unless Snipa went to the tray meanwhile).
fn frames_back(core: &CoreRef) {
    if !core.minimized.load(std::sync::atomic::Ordering::SeqCst) {
        core.overlay.set_all_visible(true);
    }
}

pub async fn handle_overlay(core: &CoreRef, event: OverlayEvent) {
    match event {
        OverlayEvent::SelectionDone { token, rect, shape } => {
            let Some(selection) = core.selections.lock().remove(&token) else { return };
            frames_back(core);
            match selection.purpose {
                SelectionPurpose::NewWindow => {
                    if let Err(e) = create_window(core, rect, WindowKind::Region) {
                        report(core, "New Window", e.message);
                    }
                }
                SelectionPurpose::Classic(mode) => {
                    if let Err(e) = classic::finish_selection(core, selection, rect, shape, mode).await {
                        report(core, "Snip failed", e.message);
                    }
                }
            }
        }
        OverlayEvent::SelectionCancelled { token } => {
            core.selections.lock().remove(&token);
            if core.selections.lock().is_empty() {
                frames_back(core);
            }
        }
        OverlayEvent::FrameRectChanged { id, rect, done } => {
            let has_qc = {
                let mut windows = core.windows.lock();
                match windows.get_mut(&id) {
                    Some(w) => {
                        w.rect = rect;
                        w.last_active = Instant::now();
                        w.qc.is_some()
                    }
                    None => return,
                }
            };
            if has_qc {
                webviews::show_quick_context(core, id, rect);
            }
            if done {
                core.emit_windows();
            }
        }
        OverlayEvent::CloseClicked { id } => {
            let core = core.clone();
            spawn(async move { log_err("close", request_close_window(&core, id).await); });
        }
        OverlayEvent::CameraClicked { id } => {
            if let Err(e) = capture_window(core, id).await {
                report(core, "Capture failed", e.message);
            }
        }
        OverlayEvent::InteriorClicked { id } => {
            let cooldown_s = core.settings.get().click_to_capture_cooldown_s;
            let allowed = {
                let mut windows = core.windows.lock();
                match windows.get_mut(&id) {
                    Some(w) => {
                        if cooldown_s > 0.0 && w.last_click_capture.is_some_and(|t| t.elapsed().as_secs_f32() < cooldown_s) {
                            tracing::debug!(id, cooldown_s, "click-to-capture ignored during cooldown");
                            false
                        } else {
                            w.last_click_capture = Some(Instant::now());
                            true
                        }
                    }
                    None => false,
                }
            };
            if allowed {
                if let Err(e) = capture_window(core, id).await {
                    report(core, "Capture failed", e.message);
                }
            }
        }
        OverlayEvent::RecordClicked { id } => {
            if let Err(e) = record_window(core, id, None).await {
                report(core, "Recording failed", e.message);
            }
        }
        OverlayEvent::StopRecordingClicked { id } => stop_recording(core, id),
        OverlayEvent::AlertClicked { id } => log_err("open panel", open_panel(core, id)),
        OverlayEvent::Proximity { id, near } => {
            if let Some(w) = core.windows.lock().get_mut(&id) {
                w.near = near;
                if near {
                    w.last_active = Instant::now();
                }
            }
        }
    }
}

pub async fn handle_hotkey(core: &CoreRef, action: HotkeyAction) {
    tracing::debug!(?action, "hotkey");
    match action {
        HotkeyAction::ClassicSnip => log_err("classic snip", classic::start(core, None, None).await),
        HotkeyAction::NewWindow => {
            if let Err(e) = start_new_window(core).await {
                if e.code != "max_windows" {
                    report(core, "New Window", e.message);
                }
            }
        }
        HotkeyAction::CaptureAll => log_err("capture all", capture_all(core).await),
        HotkeyAction::CaptureWindow(id) => {
            if core.windows.lock().contains_key(&id) {
                if let Err(e) = capture_window(core, id).await {
                    report(core, "Capture failed", e.message);
                }
            }
        }
        HotkeyAction::RecordWindow(id) => {
            let recording = core.windows.lock().get(&id).map(|w| w.recording.is_some());
            match recording {
                Some(true) => stop_recording(core, id),
                Some(false) => {
                    if let Err(e) = record_window(core, id, None).await {
                        report(core, "Recording failed", e.message);
                    }
                }
                None => {}
            }
        }
        HotkeyAction::QuickContextFocus => qc_focus_hotkey(core),
        HotkeyAction::TogglePanel => toggle_panel(core),
        HotkeyAction::CloseWindow => {
            // The global close hotkey closes the most recently active Window (confirming if chat is open).
            if let Some(id) = core.most_recent_window() {
                let core = core.clone();
                spawn(async move { log_err("close", request_close_window(&core, id).await); });
            }
        }
    }
}
