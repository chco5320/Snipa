//! App-level behaviour: applying settings, the island's geometry, minimize / restore, quit, and
//! the reactions to webview window events.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tauri::{Manager, WebviewWindow, WindowEvent};
use windows::Win32::Foundation::HWND;

use super::state::CoreRef;
use super::{classic, mcp_host, sessions, webviews, winutil};
use crate::ipc::*;

fn spawn<F>(future: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    tauri::async_runtime::spawn(future);
}

// ── Settings ────────────────────────────────────────────────────────────────────────────────

/// Replace the settings (from the UI) and bring every subsystem in line with them.
pub async fn apply_settings(core: &CoreRef, mut new: Settings) -> IpcResult<Settings> {
    let old = core.settings.get();
    // Fields the backend owns: a webview holding a stale copy must not roll them back.
    new.island = old.island.clone();
    new.recording.cap = old.recording.cap.clone();
    new.recording.permission = old.recording.permission;
    new.first_run_done = old.first_run_done;
    new.folders = old.folders.clone();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let touched_dirs: Vec<String> = new
        .window_presets
        .iter()
        .enumerate()
        .filter_map(|(index, preset)| {
            let dir = preset.save_dir.as_deref().map(str::trim).filter(|s| !s.is_empty())?;
            let prev = old.window_presets.get(index).and_then(|p| p.save_dir.as_deref()).map(str::trim);
            (prev != Some(dir)).then(|| dir.to_string())
        })
        .collect();
    for dir in touched_dirs {
        new.touch_folder(&dir, now_ms);
    }
    let saved = core.settings.set(new)?;

    if saved.hotkeys != old.hotkeys {
        let statuses = core.hotkeys.apply(&saved.hotkeys);
        core.emit(EVT_HOTKEYS, statuses);
    }
    // A colour picked in Settings recolours the live Window in that slot.
    let mut recoloured = false;
    {
        let mut windows = core.windows.lock();
        for (index, preset) in saved.window_presets.iter().enumerate() {
            if old.window_presets.get(index).map(|p| &p.color) != Some(&preset.color) {
                if let Some(w) = windows.get_mut(&(index as u8 + 1)) {
                    w.color = preset.color.clone();
                    recoloured = true;
                }
            }
        }
    }
    sessions::refresh_frames(core);
    core.overlay.set_click_to_capture(saved.click_to_capture);
    if !saved.quick_context.enabled && old.quick_context.enabled {
        let ids: Vec<u8> = core.windows.lock().keys().copied().collect();
        for id in ids {
            sessions::qc_close(core, id);
        }
    }
    if saved.mcp != old.mcp {
        mcp_host::sync(core).await;
    }
    if saved.history.retention_days != old.history.retention_days {
        apply_retention(core);
    }
    if saved.pruning != old.pruning && saved.pruning.is_enabled() {
        spawn_pruning(core);
    }
    core.emit(EVT_SETTINGS, saved.clone());
    if recoloured || saved.hotkeys != old.hotkeys {
        core.emit_windows();
    }
    Ok(saved)
}

/// Drop history older than the retention period (live Windows keep their threads).
pub fn apply_retention(core: &CoreRef) {
    let days = core.settings.get().history.retention_days;
    match core.db.apply_retention(days, &core.live_threads()) {
        Ok(files) if !files.is_empty() => {
            core.remove_media(&files);
            core.emit(EVT_HISTORY, ());
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("retention: {e}"),
    }
}

/// Run configured snip / temp / folder pruning in the background (no-op if all limits are 0).
pub fn spawn_pruning(core: &CoreRef) {
    if !core.settings.get().pruning.is_enabled() {
        return;
    }
    let core = core.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let removed = apply_pruning(&core);
        if removed > 0 {
            tracing::info!(removed, "pruned snips/files");
        }
    });
}

/// True only for files that Snipa itself generated in a capture or screenshots folder.
/// Never matches `snipa.md` or arbitrary user files.
pub(crate) fn is_prunable_folder_file(file_name: &str) -> bool {
    if file_name.eq_ignore_ascii_case("snipa.md") {
        return false;
    }
    // Folder Actions captures: `snip-0001.png` / `snip-0001.md`
    if let Some(rest) = file_name.strip_prefix("snip-") {
        if let Some((digits, ext)) = rest.split_once('.') {
            if !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && (ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("md"))
            {
                return true;
            }
        }
    }
    // Plain Window folder copies: `20261205-141502-123-Window-1-a1b2c3.png`
    if file_name.len() > 20
        && file_name[..8].bytes().all(|b| b.is_ascii_digit())
        && file_name.contains("-Window-")
        && file_name.to_ascii_lowercase().ends_with(".png")
    {
        return true;
    }
    // Classic auto-saved screenshots: `Screenshot 2026-12-05 141502.png`
    if file_name.starts_with("Screenshot ") && file_name.to_ascii_lowercase().ends_with(".png") {
        return true;
    }
    false
}

/// Prune Snipa-created files inside `dir` by age (`max_age_days`, 0 = off) and/or count (`max_files`, 0 = off).
/// Returns how many files were deleted.
pub(crate) fn prune_folder_dir(dir: &std::path::Path, now: std::time::SystemTime, max_age_days: u32, max_files: u32) -> u32 {
    if max_age_days == 0 && max_files == 0 {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut files: Vec<(std::path::PathBuf, std::time::SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if !is_prunable_folder_file(name) {
            continue;
        }
        let mtime = entry.metadata().ok().and_then(|m| m.modified().ok()).unwrap_or(std::time::UNIX_EPOCH);
        files.push((path, mtime));
    }
    // Newest first so keeping the first `max_files` preserves the most recent captures.
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));

    let cutoff = if max_age_days > 0 {
        now.checked_sub(Duration::from_secs(u64::from(max_age_days) * 86_400))
    } else {
        None
    };

    let mut removed = 0u32;
    let mut kept = 0u32;
    for (path, mtime) in files {
        let too_old = cutoff.is_some_and(|c| mtime < c);
        let over_limit = max_files > 0 && kept >= max_files;
        if too_old || over_limit {
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        } else {
            kept += 1;
        }
    }
    removed
}

/// Apply all configured pruning rules (snips, temp/orphaned media files, and attached capture folders).
/// Returns total number of items/files removed.
pub fn apply_pruning(core: &CoreRef) -> u32 {
    let settings = core.settings.get();
    let p = &settings.pruning;
    if !p.is_enabled() {
        return 0;
    }
    let mut total = 0u32;
    let mut history_changed = false;

    // 1. Classic / random snips in DB + internal media (+ optional saved screenshots copy)
    if p.snips_max_age_days > 0 || p.snips_max_count > 0 {
        match core.db.prune_snips(p.snips_max_age_days, p.snips_max_count) {
            Ok((internal_paths, saved_paths, count)) if count > 0 => {
                core.remove_media(&internal_paths);
                if p.prune_saved_snip_copies {
                    for saved in saved_paths {
                        let path = std::path::Path::new(&saved);
                        if path.is_file() {
                            let _ = std::fs::remove_file(path);
                        }
                    }
                }
                total += count as u32;
                history_changed = true;
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("prune snips: {e}"),
        }
    }

    // 2. Orphaned / temp files under `<data>/media/{captures,clips,snips}`
    if p.temp_max_age_days > 0 {
        if let Ok(referenced) = core.db.referenced_media_keys() {
            let now = std::time::SystemTime::now();
            let cutoff = now.checked_sub(Duration::from_secs(u64::from(p.temp_max_age_days) * 86_400));
            for dir in [core.paths.captures(), core.paths.clips(), core.paths.snips()] {
                let Ok(entries) = std::fs::read_dir(&dir) else { continue };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if !path.is_file() {
                        continue;
                    }
                    let key = path.to_string_lossy().replace('/', "\\").to_lowercase();
                    if referenced.contains(&key) {
                        continue;
                    }
                    let mtime = entry.metadata().ok().and_then(|m| m.modified().ok()).unwrap_or(std::time::UNIX_EPOCH);
                    if cutoff.is_some_and(|c| mtime < c) && std::fs::remove_file(&path).is_ok() {
                        total += 1;
                    }
                }
            }
        }
    }

    // 3. Snipa-created files in attached/known capture folders
    if p.folder_max_age_days > 0 || p.folder_max_files > 0 {
        let mut dirs: std::collections::HashMap<String, std::path::PathBuf> = std::collections::HashMap::new();
        let mut add_dir = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            let key = normalize_folder_key(trimmed);
            dirs.entry(key).or_insert_with(|| std::path::PathBuf::from(trimmed));
        };
        for kf in &settings.folders {
            add_dir(&kf.path);
        }
        for preset in &settings.window_presets {
            if let Some(d) = &preset.save_dir {
                add_dir(d);
            }
        }
        for w in core.windows.lock().values() {
            if let Some(d) = &w.save_dir {
                add_dir(d);
            }
        }
        let now = std::time::SystemTime::now();
        for dir in dirs.values() {
            total += prune_folder_dir(dir, now, p.folder_max_age_days, p.folder_max_files);
        }
    }

    if history_changed {
        core.emit(EVT_HISTORY, ());
    }
    total
}

// ── Island geometry ─────────────────────────────────────────────────────────────────────────

/// Resize the island for its current state (orb or bar) and arm the resize clamp.
pub fn sync_island(core: &CoreRef) {
    let collapsed = core.settings.get().island.collapsed;
    let metrics = core.ui.lock().island_metrics;
    winutil::set_island_clamp(winutil::IslandClamp { metrics, collapsed, orb: webviews::ORB_SIZE });
    core.ui.lock().programmatic_resize.insert(webviews::ISLAND.to_string(), Instant::now());
    webviews::apply_island_size(core);
}

fn island_event_is_ours(core: &CoreRef) -> bool {
    core.ui.lock().programmatic_resize.get(webviews::ISLAND).is_some_and(|t| t.elapsed() < Duration::from_millis(600))
}

/// The island moved or was resized: remember it (debounced, so a drag writes once).
fn island_changed(core: &CoreRef, window: &tauri::Window, resized: bool) {
    core.overlay.hide_tooltip();
    if resized && !island_event_is_ours(core) && !core.settings.get().island.collapsed {
        if let (Ok(size), Ok(scale)) = (window.inner_size(), window.scale_factor()) {
            if size.width > 0 && size.height > 0 {
                // The remembered size is the icon grid alone, without the options row below it.
                let mut ui = core.ui.lock();
                let extra = ui.island_metrics.map(|m| m.extra_height).unwrap_or(0.0);
                ui.island_user_size = Some((size.width as f64 / scale, (size.height as f64 / scale - extra).max(1.0)));
            }
        }
    }
    let epoch = {
        let mut ui = core.ui.lock();
        ui.island_epoch += 1;
        ui.island_epoch
    };
    let core = core.clone();
    spawn(async move {
        tokio::time::sleep(Duration::from_millis(450)).await;
        if core.ui.lock().island_epoch == epoch {
            persist_island(&core);
        }
    });
}

/// Write the island's position and chosen size into the settings file.
pub fn persist_island(core: &CoreRef) {
    let Some(window) = core.app.get_webview_window(webviews::ISLAND) else { return };
    if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
        return;
    }
    let Ok(position) = window.outer_position() else { return };
    let user_size = core.ui.lock().island_user_size;
    let before = core.settings.get().island;
    let mut after = before.clone();
    after.x = Some(position.x);
    after.y = Some(position.y);
    if let Some((w, h)) = user_size {
        after.width = Some(w);
        after.height = Some(h);
    }
    if after != before {
        if let Err(e) = core.settings.update(|s| s.island = IslandState { collapsed: s.island.collapsed, ..after }) {
            tracing::warn!("saving island position: {e}");
        }
    }
}

// ── Minimize / restore / quit ───────────────────────────────────────────────────────────────

fn is_app_window(label: &str) -> bool {
    label == webviews::SETTINGS || label.starts_with("editor-")
}

/// Minimize to the tray: every overlay disappears and the desktop behaves normally (PRD §4.1).
pub fn minimize(core: &CoreRef) {
    if core.minimized.swap(true, Ordering::SeqCst) {
        return;
    }
    persist_island(core);
    core.overlay.hide_tooltip();
    core.overlay.cancel_selection();
    core.overlay.set_all_visible(false);
    let ids: Vec<u8> = core.windows.lock().keys().copied().collect();
    for id in &ids {
        sessions::qc_close(core, *id);
    }
    classic::dismiss_toast(core);
    sessions::dialog_respond(core, None, false);

    let webviews_now = core.app.webview_windows();
    let keep_alive = !ids.is_empty() || webviews_now.keys().any(|l| is_app_window(l) || l.starts_with("pin-") || l.starts_with("chat-t"));
    let mut hidden = Vec::new();
    for (label, window) in webviews_now {
        if is_app_window(&label) {
            let _ = window.minimize();
        } else if keep_alive {
            if window.is_visible().unwrap_or(false) {
                hidden.push(label);
                webviews::hide(&window);
            }
        } else {
            // Nothing is open: drop every webview so only the small native process stays in the
            // tray (PRD §11.1 idle budget). Hotkeys, capture and the overlay need no webview.
            let _ = window.destroy();
        }
    }
    core.ui.lock().hidden_on_minimize = hidden;
    core.capture.release_sessions();
    let core = core.clone();
    spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if core.minimized.load(Ordering::SeqCst) {
            winutil::trim_working_set();
        }
    });
    tracing::info!(keep_alive, "minimized to tray");
}

/// Bring Snipa back (tray click, a second launch, or a hotkey that needs the UI).
pub fn restore(core: &CoreRef) {
    core.minimized.store(false, Ordering::SeqCst);
    core.overlay.set_all_visible(true);
    match core.app.get_webview_window(webviews::ISLAND) {
        Some(island) => webviews::show(&island, false),
        None => {
            if let Err(e) = webviews::create_island(core) {
                tracing::error!("recreating the island failed: {e}");
            }
            sync_island(core);
        }
    }
    let hidden = std::mem::take(&mut core.ui.lock().hidden_on_minimize);
    for label in hidden {
        if label == webviews::ISLAND {
            continue;
        }
        if let Some(window) = core.app.get_webview_window(&label) {
            webviews::show(&window, false);
        }
    }
    tracing::info!("restored");
}

/// Close (`X`): abort requests, keep threads in history, exit cleanly (PRD §4.1).
pub async fn quit(core: &CoreRef) {
    if core.quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    tracing::info!("quitting");
    persist_island(core);
    core.overlay.hide_tooltip();
    core.overlay.cancel_selection();
    for generation in core.gens.lock().values() {
        generation.cancel.cancel();
    }
    // Give the cancelled requests a moment to write their partial answers.
    for _ in 0..40 {
        if core.gens.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    sessions::close_all_windows(core);
    if let Some(server) = core.mcp.lock().await.take() {
        server.stop().await;
    }
    core.hotkeys.shutdown();
    core.overlay.shutdown();
    core.app.exit(0);
}

// ── Webview window events ───────────────────────────────────────────────────────────────────

fn webview_of(core: &CoreRef, label: &str) -> Option<WebviewWindow> {
    core.app.get_webview_window(label)
}

pub fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    let Some(core) = window.app_handle().try_state::<CoreRef>().map(|s| s.inner().clone()) else { return };
    let label = window.label().to_string();
    let is_chat = label.starts_with("chat-") || label == webviews::HARNESS;
    let qc_id = label.strip_prefix("qc-").and_then(|s| s.parse::<u8>().ok());
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            if core.quitting.load(Ordering::SeqCst) {
                return;
            }
            if label == webviews::ISLAND {
                // Alt+F4 or "Close window" on the taskbar button: same as the island's X.
                api.prevent_close();
                spawn(async move { quit(&core).await });
            } else if label == webviews::DIALOG {
                api.prevent_close();
                sessions::dialog_respond(&core, None, false);
            } else if label == webviews::TOAST {
                api.prevent_close();
                classic::dismiss_toast(&core);
            } else if webviews::chat_window_id(&label).is_some() || label == webviews::HARNESS {
                api.prevent_close();
                sessions::close_panel(&core, &label);
            } else if qc_id.is_some() {
                api.prevent_close();
                sessions::qc_close(&core, qc_id.unwrap_or_default());
            }
        }
        WindowEvent::Moved(_) => {
            if label == webviews::ISLAND {
                island_changed(&core, window, false);
            } else if is_chat {
                if let Some(webview) = webview_of(&core, &label) {
                    webviews::note_panel_moved(&core, &webview);
                }
            }
        }
        WindowEvent::Resized(_) => {
            if label == webviews::ISLAND {
                island_changed(&core, window, true);
            } else if is_chat {
                if let Some(webview) = webview_of(&core, &label) {
                    webviews::note_panel_moved(&core, &webview);
                }
            }
        }
        WindowEvent::Focused(false) => {
            let noactivate_kind = qc_id.is_some() || is_chat || label == webviews::TOAST || label.starts_with("pin-");
            if !noactivate_kind {
                return;
            }
            let Ok(hwnd) = window.hwnd() else { return };
            let hwnd = hwnd.0 as isize;
            // Focus moving from the frame into the page (or back) reports a blur for an instant.
            // Wait, then act only if the keyboard really went to another window.
            spawn(async move {
                tokio::time::sleep(Duration::from_millis(140)).await;
                if winutil::foreground() == hwnd {
                    return;
                }
                if let Some(id) = qc_id {
                    // Clicking away from an engaged box cancels it; focus stays where the user put it.
                    if sessions::qc_engaged(&core, id) {
                        sessions::qc_close_with(&core, id, false);
                    }
                }
                winutil::set_noactivate(HWND(hwnd as *mut _), true, false);
            });
        }
        WindowEvent::Destroyed if is_chat => {
            sessions::panel_closed(&core, &label);
            let mut ui = core.ui.lock();
            ui.panels.remove(&label);
            ui.panel_restore.remove(&label);
        }
        _ => {}
    }
}
