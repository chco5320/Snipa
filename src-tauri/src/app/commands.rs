//! Every `#[tauri::command]` the UI may call. Names and argument shapes mirror `src/lib/ipc.ts`.
//! Commands are thin: the behaviour lives in `sessions`, `classic`, `webviews` and `lifecycle`.

use tauri::{State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use super::state::CoreRef;
use super::{classic, folder_actions, lifecycle, mcp_host, sessions, updater, webviews, winutil};
use crate::ipc::*;
use crate::win32::hotkeys;

type Core<'a> = State<'a, CoreRef>;

const SECRET_NAMES: [&str; 4] = ["gemini", "claude", "openai_compat", "webhook"];

fn secret_name(name: &str) -> IpcResult<&str> {
    SECRET_NAMES.iter().copied().find(|n| *n == name).ok_or_else(|| IpcError::new("invalid", "unknown secret name"))
}

async fn blocking<T, F>(f: F) -> IpcResult<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f).await.map_err(IpcError::internal)
}

// ── Bootstrap & settings ────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_bootstrap(core: Core<'_>) -> IpcResult<Bootstrap> {
    let settings = core.settings.get();
    Ok(Bootstrap {
        version: env!("CARGO_PKG_VERSION").to_string(),
        windows: core.window_infos(),
        hotkeys: core.hotkeys.statuses(),
        providers: core.router.statuses(&settings.providers, &settings.privacy),
        protocols: core.protocols.list(),
        system_dark: winutil::system_dark(),
        mcp_running: core.mcp.lock().await.is_some(),
        settings,
    })
}

#[tauri::command]
pub async fn get_settings(core: Core<'_>) -> IpcResult<Settings> {
    Ok(core.settings.get())
}

#[tauri::command]
pub async fn set_settings(core: Core<'_>, settings: Settings) -> IpcResult<Settings> {
    lifecycle::apply_settings(&core, settings).await
}

#[tauri::command]
pub async fn set_secret(core: Core<'_>, name: String, value: String) -> IpcResult<()> {
    let name = secret_name(&name)?;
    let value = value.trim();
    if value.is_empty() {
        return Err(IpcError::new("invalid", "The value is empty"));
    }
    core.vault.set(name, value)?;
    Ok(())
}

#[tauri::command]
pub async fn delete_secret(core: Core<'_>, name: String) -> IpcResult<()> {
    core.vault.delete(secret_name(&name)?)?;
    Ok(())
}

#[tauri::command]
pub async fn has_secret(core: Core<'_>, name: String) -> IpcResult<bool> {
    Ok(core.vault.has(secret_name(&name)?))
}

#[tauri::command]
pub async fn provider_statuses(core: Core<'_>) -> IpcResult<Vec<ProviderStatus>> {
    let settings = core.settings.get();
    Ok(core.router.statuses(&settings.providers, &settings.privacy))
}

#[tauri::command]
pub async fn test_provider(core: Core<'_>, id: ProviderId) -> IpcResult<String> {
    let settings = core.settings.get();
    core.router.test(id, &settings.providers, &settings.privacy).await.map_err(|e| {
        let code = match e {
            crate::inference::ProviderError::MissingKey => "no_api_key",
            crate::inference::ProviderError::LocalOnly => "local_only",
            _ => "provider",
        };
        IpcError::new(code, e.to_string())
    })
}

#[tauri::command]
pub async fn list_openai_models(core: Core<'_>) -> IpcResult<Vec<String>> {
    let settings = core.settings.get();
    core.router.list_openai_models(&settings.providers, &settings.privacy).await.map_err(|e| {
        let code = match e {
            crate::inference::ProviderError::MissingKey => "no_api_key",
            crate::inference::ProviderError::LocalOnly => "local_only",
            _ => "provider",
        };
        IpcError::new(code, e.to_string())
    })
}

// ── Hotkeys ─────────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn hotkey_statuses(core: Core<'_>) -> IpcResult<Vec<HotkeyStatus>> {
    Ok(core.hotkeys.statuses())
}

#[tauri::command]
pub async fn probe_hotkey(core: Core<'_>, combo: String) -> IpcResult<ProbeResult> {
    let state = core.hotkeys.probe(&combo);
    Ok(ProbeResult { combo, state })
}

#[tauri::command]
pub async fn rebind_hotkey(core: Core<'_>, action: HotkeyAction, combo: String) -> IpcResult<Vec<HotkeyStatus>> {
    let combo = combo.trim().to_string();
    let mut map = core.settings.get().hotkeys;
    if !combo.is_empty() {
        let parsed = hotkeys::parse_combo(&combo).map_err(|e| IpcError::new("invalid", e.to_string()))?;
        let canonical = hotkeys::format_combo(&parsed);
        let taken_by = hotkeys::actions_of(&map)
            .into_iter()
            .find(|(other, existing)| *other != action && hotkeys::parse_combo(existing).is_ok_and(|c| c == parsed));
        if taken_by.is_some() {
            return Err(IpcError::new("conflict", format!("{canonical} is already used by another Snipa action")));
        }
        let own = hotkeys::actions_of(&map).into_iter().any(|(a, existing)| a == action && hotkeys::parse_combo(&existing).is_ok_and(|c| c == parsed));
        if !own && core.hotkeys.probe(&canonical) == HotkeyState::Conflict {
            return Err(IpcError::new("conflict", format!("{canonical} is taken by Windows or another app")));
        }
        hotkeys::set_action(&mut map, action, &canonical);
    } else {
        hotkeys::set_action(&mut map, action, "");
    }
    let mut settings = core.settings.get();
    settings.hotkeys = map;
    lifecycle::apply_settings(&core, settings).await?;
    Ok(core.hotkeys.statuses())
}

// ── Island ──────────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn start_new_window(core: Core<'_>) -> IpcResult<()> {
    sessions::start_new_window(&core).await
}

#[tauri::command]
pub async fn start_classic_snip(core: Core<'_>, mode: Option<ClassicMode>, delay_s: Option<u32>) -> IpcResult<()> {
    // The delay runs in the background so the button returns at once.
    let core = core.inner().clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = classic::start(&core, mode, delay_s).await {
            sessions::report(&core, "Snip failed", e.message);
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn capture_all(core: Core<'_>) -> IpcResult<u32> {
    sessions::capture_all(&core).await
}

#[tauri::command]
pub async fn toggle_fullscreen(core: Core<'_>) -> IpcResult<FullscreenOutcome> {
    sessions::toggle_fullscreen(&core).await
}

#[tauri::command]
pub async fn set_island_collapsed(core: Core<'_>, collapsed: bool) -> IpcResult<()> {
    core.overlay.hide_tooltip();
    let settings = core.settings.update(|s| s.island.collapsed = collapsed)?;
    lifecycle::sync_island(&core);
    core.emit(EVT_SETTINGS, settings);
    Ok(())
}

#[tauri::command]
pub async fn set_island_metrics(core: Core<'_>, metrics: IslandMetrics) -> IpcResult<()> {
    if !(metrics.cell > 0.0 && metrics.count > 0 && metrics.count < 64) {
        return Err(IpcError::new("invalid", "bad island metrics"));
    }
    core.ui.lock().island_metrics = Some(metrics);
    lifecycle::sync_island(&core);
    Ok(())
}

#[tauri::command]
pub async fn minimize_app(core: Core<'_>) -> IpcResult<()> {
    lifecycle::minimize(&core);
    Ok(())
}

#[tauri::command]
pub async fn quit_app(core: Core<'_>) -> IpcResult<()> {
    lifecycle::quit(&core).await;
    Ok(())
}

#[tauri::command]
pub async fn open_settings(core: Core<'_>, tab: Option<String>, folder: Option<String>) -> IpcResult<()> {
    if let Some(dir) = folder.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let updated = core.settings.update(|s| s.touch_folder(dir, now_ms))?;
        core.emit(EVT_SETTINGS, updated);
    }
    webviews::open_settings(&core, tab, folder)?;
    Ok(())
}

// ── AI Windows ──────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn list_windows(core: Core<'_>) -> IpcResult<Vec<AiWindowInfo>> {
    Ok(core.window_infos())
}

#[tauri::command]
pub async fn capture_window(core: Core<'_>, id: u8) -> IpcResult<()> {
    sessions::capture_window(&core, id).await
}

#[tauri::command]
pub async fn close_window(core: Core<'_>, id: u8, force: Option<bool>) -> IpcResult<()> {
    if force.unwrap_or(false) {
        sessions::close_window(&core, id)
    } else {
        let _ = sessions::request_close_window(&core, id).await?;
        Ok(())
    }
}

#[tauri::command]
pub async fn patch_window(core: Core<'_>, id: u8, patch: WindowPatch) -> IpcResult<AiWindowInfo> {
    sessions::patch_window(&core, id, patch)
}

#[tauri::command]
pub async fn record_window(core: Core<'_>, id: u8, duration_s: Option<u32>) -> IpcResult<()> {
    sessions::record_window(&core, id, duration_s).await
}

#[tauri::command]
pub async fn stop_recording(core: Core<'_>, id: u8) -> IpcResult<()> {
    sessions::stop_recording(&core, id);
    Ok(())
}

// ── Quick-Context ───────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_quick_context(core: Core<'_>, window_id: u8) -> IpcResult<Option<QuickContextEvent>> {
    Ok(sessions::qc_current(&core, window_id))
}

#[tauri::command]
pub async fn qc_engage(core: Core<'_>, window_id: u8) -> IpcResult<()> {
    sessions::qc_engage(&core, window_id);
    Ok(())
}

#[tauri::command]
pub async fn qc_submit(core: Core<'_>, window_id: u8, text: String) -> IpcResult<()> {
    sessions::qc_submit(&core, window_id, &text)
}

#[tauri::command]
pub async fn qc_dismiss(core: Core<'_>, window_id: u8) -> IpcResult<()> {
    sessions::qc_close(&core, window_id);
    Ok(())
}

// ── Agent Chat Panel ────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_thread(core: Core<'_>, thread_id: i64) -> IpcResult<Thread> {
    let mut thread = core.db.get_thread(thread_id)?.ok_or_else(|| IpcError::not_found("thread"))?;
    thread.window_id = core.window_for_thread(thread_id);
    Ok(thread)
}

#[tauri::command]
pub async fn send_followup(
    core: Core<'_>,
    thread_id: i64,
    text: String,
    model: Option<ModelChoice>,
    parent_turn_id: Option<i64>,
    attachments: Option<Vec<String>>,
) -> IpcResult<()> {
    sessions::send_followup(&core, thread_id, &text, model, parent_turn_id, attachments)
}

#[tauri::command]
pub async fn stop_generation(core: Core<'_>, thread_id: i64) -> IpcResult<()> {
    sessions::stop_generation(&core, thread_id);
    Ok(())
}

#[tauri::command]
pub async fn stop_turn(core: Core<'_>, turn_id: i64) -> IpcResult<()> {
    sessions::stop_turn(&core, turn_id);
    Ok(())
}

#[tauri::command]
pub async fn delete_turn(core: Core<'_>, turn_id: i64) -> IpcResult<()> {
    let core = core.inner().clone();
    blocking(move || sessions::delete_turn(&core, turn_id)).await?
}

#[tauri::command]
pub async fn retry_turn(core: Core<'_>, turn_id: i64) -> IpcResult<()> {
    sessions::retry_turn(&core, turn_id)
}

#[tauri::command]
pub async fn new_thread(core: Core<'_>, window_id: u8) -> IpcResult<i64> {
    sessions::new_thread(&core, window_id)
}

#[tauri::command]
pub async fn rename_thread(core: Core<'_>, thread_id: i64, title: String) -> IpcResult<String> {
    sessions::rename_thread(&core, thread_id, &title)
}

#[tauri::command]
pub async fn open_panel(core: Core<'_>, window_id: u8) -> IpcResult<()> {
    sessions::open_panel(&core, window_id)
}

#[tauri::command]
pub async fn open_harness(core: Core<'_>, focus_window_id: Option<u8>) -> IpcResult<()> {
    sessions::open_harness(&core, focus_window_id)
}

#[tauri::command]
pub async fn open_thread(core: Core<'_>, thread_id: i64) -> IpcResult<()> {
    sessions::open_thread(&core, thread_id)
}

#[tauri::command]
pub async fn set_panel_size(core: Core<'_>, label: String, size: PanelSize) -> IpcResult<()> {
    webviews::set_panel_size(&core, &label, size);
    Ok(())
}

#[tauri::command]
pub async fn set_panel_collapsed(core: Core<'_>, label: String, collapsed: bool) -> IpcResult<()> {
    webviews::set_panel_collapsed(&core, &label, collapsed);
    Ok(())
}

#[tauri::command]
pub async fn get_panel_state(core: Core<'_>, label: String) -> IpcResult<PanelState> {
    Ok(webviews::panel_state(&core, &label))
}

#[tauri::command]
pub async fn close_panel(core: Core<'_>, label: String) -> IpcResult<()> {
    if !label.starts_with("chat-") && label != webviews::HARNESS {
        return Err(IpcError::new("invalid", "not a chat panel"));
    }
    sessions::close_panel(&core, &label);
    Ok(())
}

#[tauri::command]
pub async fn mark_read(core: Core<'_>, window_id: u8) -> IpcResult<()> {
    sessions::mark_read(&core, window_id);
    Ok(())
}

#[tauri::command]
pub async fn send_to(core: Core<'_>, turn_id: i64, target: SendTo) -> IpcResult<String> {
    sessions::send_turn_to(&core, turn_id, target).await
}

#[tauri::command]
pub async fn export_thread(core: Core<'_>, thread_id: i64) -> IpcResult<String> {
    let thread = core.db.get_thread(thread_id)?.ok_or_else(|| IpcError::not_found("thread"))?;
    let window_dir = core.windows.lock().values().find(|w| w.thread_id == thread_id).and_then(|w| w.save_dir.clone());
    let configured = core.settings.get().send_to_config.file_dir;
    let dir = window_dir
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            if configured.trim().is_empty() {
                crate::storage::paths::Paths::default_export_dir()
            } else {
                configured.trim().into()
            }
        });
    let path = blocking(move || crate::mcp::export::thread_to_markdown(&thread, &dir)).await?.map_err(|e| IpcError::new("io", format!("{e:#}")))?;
    Ok(path.to_string_lossy().into_owned())
}

#[tauri::command]
pub async fn copy_text(text: String) -> IpcResult<()> {
    blocking(move || sessions::copy_text(&text)).await?
}

#[tauri::command]
pub async fn open_url(url: String) -> IpcResult<()> {
    winutil::open_url(&url).map_err(|e| IpcError::new("invalid", e.to_string()))
}

/// Ask GitHub for the newest Snipa release and compare it with the running version.
#[tauri::command]
pub async fn check_for_update(core: Core<'_>) -> IpcResult<UpdateInfo> {
    updater::check(&core).await
}

/// Download the newest installer, verify it, run it, and quit so it can replace the app.
#[tauri::command]
pub async fn install_update(core: Core<'_>) -> IpcResult<()> {
    updater::install(&core).await
}

/// A text input in a no-activate window was clicked: let that window take the keyboard.
#[tauri::command]
pub async fn take_focus(window: WebviewWindow) -> IpcResult<()> {
    webviews::give_keyboard(&window);
    Ok(())
}

/// Show a native topmost tooltip anchored to a CSS-pixel rect inside `window` so hover labels
/// protrude past narrow island borders without clipping to the WebView viewport.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn show_tooltip(
    core: Core<'_>,
    window: WebviewWindow,
    anchor_x: f64,
    anchor_y: f64,
    anchor_w: f64,
    anchor_h: f64,
    text: String,
    shortcut: Option<String>,
    side: String,
) -> IpcResult<()> {
    if text.trim().is_empty()
        || !anchor_x.is_finite()
        || !anchor_y.is_finite()
        || !anchor_w.is_finite()
        || !anchor_h.is_finite()
    {
        core.overlay.hide_tooltip();
        return Ok(());
    }
    let origin = window
        .inner_position()
        .or_else(|_| window.outer_position())
        .map_err(crate::ipc::IpcError::internal)?;
    let scale = window.scale_factor().unwrap_or(1.0);
    let anchor = crate::ipc::PhysRect::new(
        origin.x + (anchor_x * scale).round() as i32,
        origin.y + (anchor_y * scale).round() as i32,
        (anchor_w * scale).round().max(1.0) as i32,
        (anchor_h * scale).round().max(1.0) as i32,
    );
    let dark = match core.settings.get().theme {
        crate::ipc::Theme::Dark => true,
        crate::ipc::Theme::Light => false,
        crate::ipc::Theme::System => winutil::system_dark(),
    };
    core.overlay.show_tooltip(
        anchor,
        text,
        shortcut,
        crate::win32::overlay::TooltipSide::parse(&side),
        dark,
    );
    Ok(())
}

/// Hide the native topmost tooltip if one is visible.
#[tauri::command]
pub async fn hide_tooltip(core: Core<'_>) -> IpcResult<()> {
    core.overlay.hide_tooltip();
    Ok(())
}

// ── Classic snips, editor, toast, pins ──────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_snip(core: Core<'_>, snip_id: i64) -> IpcResult<Snip> {
    classic::get_snip(&core, snip_id)
}

#[tauri::command]
pub async fn get_toast(core: Core<'_>) -> IpcResult<Option<ToastPayload>> {
    Ok(core.toast.lock().clone())
}

#[tauri::command]
pub async fn dismiss_toast(core: Core<'_>) -> IpcResult<()> {
    classic::dismiss_toast(&core);
    Ok(())
}

#[tauri::command]
pub async fn open_editor(core: Core<'_>, snip_id: i64) -> IpcResult<()> {
    classic::get_snip(&core, snip_id)?;
    webviews::open_editor(&core, snip_id)?;
    Ok(())
}

#[tauri::command]
pub async fn ocr_snip(core: Core<'_>, snip_id: i64) -> IpcResult<OcrResult> {
    classic::ocr_snip(&core, snip_id).await
}

#[tauri::command]
pub async fn detect_pii(core: Core<'_>, snip_id: i64) -> IpcResult<Vec<Redaction>> {
    classic::detect_pii(&core, snip_id).await
}

#[tauri::command]
pub async fn save_snip_edit(core: Core<'_>, snip_id: i64, png_base64: String) -> IpcResult<Snip> {
    classic::save_edit(&core, snip_id, png_base64).await
}

#[tauri::command]
pub async fn export_snip(core: Core<'_>, window: WebviewWindow, snip_id: i64, format: ImageFormat, png_base64: Option<String>) -> IpcResult<Option<String>> {
    classic::export_snip(&core, Some(window), snip_id, format, png_base64).await
}

#[tauri::command]
pub async fn copy_snip(core: Core<'_>, snip_id: i64, png_base64: Option<String>) -> IpcResult<()> {
    classic::copy_snip(&core, snip_id, png_base64).await
}

#[tauri::command]
pub async fn pin_snip(core: Core<'_>, snip_id: i64) -> IpcResult<()> {
    classic::pin_snip(&core, snip_id)
}

#[tauri::command]
pub async fn close_pin(core: Core<'_>, label: String) -> IpcResult<()> {
    if !label.starts_with("pin-") {
        return Err(IpcError::new("invalid", "not a pin"));
    }
    webviews::close_label(&core, &label);
    Ok(())
}

#[tauri::command]
pub async fn ask_ai_snip(core: Core<'_>, snip_id: i64) -> IpcResult<()> {
    classic::ask_ai(&core, snip_id).await
}

#[tauri::command]
pub async fn open_with(core: Core<'_>, snip_id: i64) -> IpcResult<()> {
    let snip = classic::get_snip(&core, snip_id)?;
    // Prefer the copy in the user's Screenshots folder: that is the file they think of as theirs.
    let path = snip.saved_path.filter(|p| std::path::Path::new(p).exists()).unwrap_or(snip.path);
    winutil::open_with(std::path::Path::new(&path)).map_err(|e| IpcError::new("io", e.to_string()))
}

// ── Protocols ───────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn list_protocols(core: Core<'_>) -> IpcResult<Vec<ProtocolInfo>> {
    Ok(core.protocols.list())
}

#[tauri::command]
pub async fn read_protocol(core: Core<'_>, name: String) -> IpcResult<String> {
    if !core.protocols.list().iter().any(|p| p.name == name) {
        return Err(IpcError::not_found(format!("protocol {name}")));
    }
    Ok(core.protocols.read(&name))
}

#[tauri::command]
pub async fn write_protocol(core: Core<'_>, name: String, content: String) -> IpcResult<()> {
    core.protocols.write(&name, &content).map_err(|e| IpcError::new("invalid", e.to_string()))?;
    core.emit(EVT_PROTOCOLS, core.protocols.list());
    Ok(())
}

#[tauri::command]
pub async fn delete_protocol(core: Core<'_>, name: String) -> IpcResult<()> {
    core.protocols.delete(&name).map_err(|e| IpcError::new("invalid", e.to_string()))?;
    core.emit(EVT_PROTOCOLS, core.protocols.list());
    Ok(())
}

#[tauri::command]
pub async fn reset_protocol(core: Core<'_>, name: String) -> IpcResult<()> {
    core.protocols.reset_builtin(&name).map_err(|e| IpcError::new("invalid", e.to_string()))?;
    core.emit(EVT_PROTOCOLS, core.protocols.list());
    Ok(())
}

#[tauri::command]
pub async fn open_protocols_folder(core: Core<'_>) -> IpcResult<()> {
    winutil::open_path(&core.protocols.dir()).map_err(|e| IpcError::new("io", e.to_string()))
}

// ── Folder Actions ──────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn list_folders(core: Core<'_>) -> IpcResult<Vec<FolderEntry>> {
    let known = core.settings.get().folders;
    blocking(move || {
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
}

#[tauri::command]
pub async fn read_folder_config(path: String) -> IpcResult<FolderConfigDoc> {
    let trimmed = path.trim().to_string();
    if trimmed.is_empty() {
        return Err(IpcError::new("invalid", "Folder path is empty"));
    }
    blocking(move || folder_actions::read_doc(std::path::Path::new(&trimmed))).await
}

#[tauri::command]
pub async fn save_folder_config(core: Core<'_>, path: String, config: FolderConfig, body: String) -> IpcResult<FolderConfigDoc> {
    let trimmed = path.trim().to_string();
    if trimmed.is_empty() {
        return Err(IpcError::new("invalid", "Folder path is empty"));
    }
    let char_count = body.chars().count();
    if char_count > folder_actions::MAX_BODY_CHARS {
        return Err(IpcError::new(
            "invalid",
            format!("Folder context exceeds {} characters ({char_count}).", folder_actions::MAX_BODY_CHARS),
        ));
    }
    let dir = trimmed.clone();
    let doc = blocking(move || folder_actions::save(std::path::Path::new(&dir), config, &body))
        .await?
        .map_err(|e| IpcError::new("io", format!("{e:#}")))?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let updated = core.settings.update(|s| s.touch_folder(&trimmed, now_ms))?;
    core.emit(EVT_SETTINGS, updated);
    Ok(doc)
}

#[tauri::command]
pub async fn create_folder_config(core: Core<'_>, path: String) -> IpcResult<FolderConfigDoc> {
    let trimmed = path.trim().to_string();
    if trimmed.is_empty() {
        return Err(IpcError::new("invalid", "Folder path is empty"));
    }
    let dir = trimmed.clone();
    let doc = blocking(move || folder_actions::create(std::path::Path::new(&dir)))
        .await?
        .map_err(|e| IpcError::new("io", format!("{e:#}")))?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let updated = core.settings.update(|s| s.touch_folder(&trimmed, now_ms))?;
    core.emit(EVT_SETTINGS, updated);
    Ok(doc)
}

#[tauri::command]
pub async fn forget_folder(core: Core<'_>, path: String) -> IpcResult<()> {
    let updated = core.settings.update(|s| s.forget_folder(&path))?;
    core.emit(EVT_SETTINGS, updated);
    Ok(())
}

// ── History ─────────────────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn list_history(core: Core<'_>, mut query: HistoryQuery) -> IpcResult<Vec<HistoryItem>> {
    if query.limit == 0 {
        query.limit = 60;
    }
    query.limit = query.limit.min(500);
    Ok(core.db.list_history(&query)?)
}

#[tauri::command]
pub async fn delete_history_item(core: Core<'_>, kind: HistoryKind, id: i64) -> IpcResult<()> {
    let files = match kind {
        HistoryKind::Thread => {
            // A thread that a live Window is using is replaced by a fresh one first.
            if let Some(window) = core.window_for_thread(id) {
                sessions::new_thread(&core, window)?;
            }
            sessions::stop_generation(&core, id);
            core.gens.lock().retain(|_, g| g.thread_id != id);
            webviews::close_label(&core, &webviews::chat_thread_label(id));
            core.db.delete_thread(id)?
        }
        HistoryKind::Snip => {
            webviews::close_label(&core, &webviews::editor_label(id));
            webviews::close_label(&core, &webviews::pin_label(id));
            core.db.delete_snip(id)?
        }
    };
    core.remove_media(&files);
    core.emit(EVT_HISTORY, ());
    Ok(())
}

#[tauri::command]
pub async fn purge_history(core: Core<'_>) -> IpcResult<u32> {
    let everything = HistoryQuery { text: String::new(), kind: None, limit: 1_000_000, offset: 0 };
    let before = core.db.list_history(&everything)?.len();
    let files = core.db.purge(&core.live_threads())?;
    core.remove_media(&files);
    *core.toast.lock() = None;
    let after = core.db.list_history(&everything)?.len();
    core.emit(EVT_HISTORY, ());
    Ok(before.saturating_sub(after) as u32)
}

#[tauri::command]
pub async fn prune_now(core: Core<'_>) -> IpcResult<u32> {
    let core = core.inner().clone();
    blocking(move || lifecycle::apply_pruning(&core)).await
}

// ── Recording cap, dialogs, MCP, pickers ────────────────────────────────────────────────────

#[tauri::command]
pub async fn hardware_check(core: Core<'_>, allow: bool) -> IpcResult<RecordingCap> {
    sessions::hardware_check(&core, allow).await
}

#[tauri::command]
pub async fn get_dialog(core: Core<'_>) -> IpcResult<Option<DialogRequest>> {
    Ok(core.dialog.lock().as_ref().map(|d| d.request.clone()))
}

#[tauri::command]
pub async fn dialog_respond(core: Core<'_>, id: String, confirmed: bool) -> IpcResult<()> {
    sessions::dialog_respond(&core, Some(&id), confirmed);
    Ok(())
}

#[tauri::command]
pub async fn mcp_info(core: Core<'_>) -> IpcResult<McpInfo> {
    Ok(mcp_host::info(&core).await)
}

#[tauri::command]
pub async fn pick_folder(core: Core<'_>, window: WebviewWindow, title: String) -> IpcResult<Option<String>> {
    let app = core.app.clone();
    blocking(move || {
        app.dialog().file().set_title(title).set_parent(&window).blocking_pick_folder().and_then(|f| f.into_path().ok()).map(|p| p.to_string_lossy().into_owned())
    })
    .await
}

#[tauri::command]
pub async fn pick_files(core: Core<'_>, window: WebviewWindow, title: String) -> IpcResult<Vec<String>> {
    let app = core.app.clone();
    blocking(move || {
        app.dialog()
            .file()
            .set_title(title)
            .set_parent(&window)
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|f| f.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    })
    .await
}

#[tauri::command]
pub async fn open_folder(path: String) -> IpcResult<()> {
    let p = std::path::PathBuf::from(path.trim());
    if !p.exists() {
        return Err(IpcError::not_found("folder"));
    }
    winutil::open_path(&p).map_err(|e| IpcError::new("io", e.to_string()))
}

#[tauri::command]
pub async fn reveal_file(path: String) -> IpcResult<()> {
    let p = std::path::PathBuf::from(path.trim());
    if p.exists() {
        winutil::reveal_in_explorer(&p).map_err(|e| IpcError::new("io", e.to_string()))
    } else if let Some(parent) = p.parent().filter(|parent| parent.exists()) {
        winutil::open_path(parent).map_err(|e| IpcError::new("io", e.to_string()))
    } else {
        Err(IpcError::not_found("file"))
    }
}

#[tauri::command]
pub async fn pick_markdown_file(core: Core<'_>, window: WebviewWindow, title: String) -> IpcResult<Option<String>> {
    let app = core.app.clone();
    blocking(move || {
        // A save dialog, so the user can either pick an existing note or name a new one.
        app.dialog()
            .file()
            .set_title(title)
            .set_parent(&window)
            .add_filter("Markdown", &["md"])
            .set_file_name("Snipa.md")
            .blocking_save_file()
            .and_then(|f| f.into_path().ok())
            .map(|mut p| {
                if p.extension().is_none() {
                    p.set_extension("md");
                }
                p.to_string_lossy().into_owned()
            })
    })
    .await
}

/// Used by `app::run` so the list of commands lives beside their definitions.
pub fn handler() -> impl Fn(tauri::ipc::Invoke) -> bool + Send + Sync + 'static {
    tauri::generate_handler![
        get_bootstrap,
        get_settings,
        set_settings,
        set_secret,
        delete_secret,
        has_secret,
        provider_statuses,
        test_provider,
        list_openai_models,
        hotkey_statuses,
        probe_hotkey,
        rebind_hotkey,
        start_new_window,
        start_classic_snip,
        capture_all,
        toggle_fullscreen,
        set_island_collapsed,
        set_island_metrics,
        minimize_app,
        quit_app,
        open_settings,
        list_windows,
        capture_window,
        close_window,
        patch_window,
        record_window,
        stop_recording,
        get_quick_context,
        qc_engage,
        qc_submit,
        qc_dismiss,
        get_thread,
        send_followup,
        stop_generation,
        stop_turn,
        delete_turn,
        retry_turn,
        new_thread,
        rename_thread,
        open_panel,
        open_harness,
        open_thread,
        set_panel_size,
        set_panel_collapsed,
        get_panel_state,
        close_panel,
        mark_read,
        send_to,
        export_thread,
        copy_text,
        open_url,
        check_for_update,
        install_update,
        take_focus,
        show_tooltip,
        hide_tooltip,
        get_snip,
        get_toast,
        dismiss_toast,
        open_editor,
        ocr_snip,
        detect_pii,
        save_snip_edit,
        export_snip,
        copy_snip,
        pin_snip,
        close_pin,
        ask_ai_snip,
        open_with,
        list_protocols,
        read_protocol,
        write_protocol,
        delete_protocol,
        reset_protocol,
        open_protocols_folder,
        list_folders,
        read_folder_config,
        save_folder_config,
        create_folder_config,
        forget_folder,
        list_history,
        delete_history_item,
        purge_history,
        prune_now,
        hardware_check,
        get_dialog,
        dialog_respond,
        mcp_info,
        pick_folder,
        pick_files,
        open_folder,
        reveal_file,
        pick_markdown_file,
    ]
}
