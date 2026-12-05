//! WebView2 windows: creation, placement and the no-focus-stealing rules (PRD §2.3.5).
//!
//! Every window here is undecorated and transparent (the React view paints one island), is
//! excluded from capture, and is positioned in physical pixels. Windows that must not disturb
//! the app the user is working in are created with `WS_EX_NOACTIVATE`; they take keyboard focus
//! only when the user clicks into a text input (see [`FOCUS_GUARD`] and `take_focus`).

use std::time::Instant;

use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use windows::Win32::Foundation::HWND;

use super::state::{Core, PanelGeometry};
use super::winutil;
use crate::ipc::*;
use crate::win32::capture::{self, MonitorInfo};

pub const ISLAND: &str = "island";
pub const TOAST: &str = "toast";
pub const DIALOG: &str = "dialog";
pub const SETTINGS: &str = "settings";
pub const HARNESS: &str = "harness";

/// Orb diameter, CSS px.
pub const ORB_SIZE: f64 = 48.0;
/// Quick-Context box, CSS px.
const QC_SIZE: (f64, f64) = (300.0, 44.0);
const TOAST_SIZE: (f64, f64) = (372.0, 124.0);
const DIALOG_SIZE: (f64, f64) = (440.0, 232.0);
const SETTINGS_SIZE: (f64, f64) = (1000.0, 700.0);
const EDITOR_SIZE: (f64, f64) = (1120.0, 780.0);
const TINY_SIZE: (f64, f64) = (380.0, 56.0);
const COLLAPSED_SIZE: (f64, f64) = (320.0, 44.0);
/// Gap between a docked panel and the monitor edge, CSS px.
const DOCK_MARGIN: f64 = 12.0;
const CASCADE_STEP: f64 = 28.0;

pub fn qc_label(id: u8) -> String {
    format!("qc-{id}")
}
pub fn chat_label(id: u8) -> String {
    format!("chat-{id}")
}
pub fn chat_thread_label(thread_id: i64) -> String {
    format!("chat-t{thread_id}")
}
pub fn editor_label(snip_id: i64) -> String {
    format!("editor-{snip_id}")
}
pub fn pin_label(snip_id: i64) -> String {
    format!("pin-{snip_id}")
}

/// Window id encoded in a live chat label (`chat-3` -> 3).
pub fn chat_window_id(label: &str) -> Option<u8> {
    label.strip_prefix("chat-").and_then(|s| s.parse().ok())
}

/// Injected into no-activate windows: a pointer press on a text input asks the backend for
/// keyboard focus. Everything else (buttons, scrolling, selection) works without activating.
const FOCUS_GUARD: &str = r#"
document.addEventListener('pointerdown', function (e) {
  var t = e.target && e.target.closest && e.target.closest('input:not([type=range]):not([type=checkbox]),textarea,select,[contenteditable=""],[contenteditable="true"]');
  if (t && window.__TAURI_INTERNALS__) window.__TAURI_INTERNALS__.invoke('take_focus');
}, true);
"#;

/// Let a no-activate window take the keyboard: the user clicked into its text input, or pressed
/// the hotkey that asks for it. Runs on the UI thread, which owns the window.
pub fn give_keyboard(window: &WebviewWindow) {
    let target = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Some(hwnd) = hwnd_of(&target) {
            winutil::set_noactivate(hwnd, false, false);
            winutil::set_foreground(hwnd.0 as isize);
        }
        // Moves the focus from the frame into the page.
        let _ = target.set_focus();
    });
}

pub struct Spec<'a> {
    pub label: &'a str,
    /// Query string after `index.html?`.
    pub query: String,
    pub title: &'a str,
    /// Logical (CSS px) size.
    pub size: (f64, f64),
    pub min_size: Option<(f64, f64)>,
    pub always_on_top: bool,
    pub skip_taskbar: bool,
    pub resizable: bool,
    /// Never take focus on show or click (until a text input is clicked).
    pub noactivate: bool,
}

pub fn hwnd_of(window: &WebviewWindow) -> Option<HWND> {
    window.hwnd().ok()
}

/// Get the window with this label, building it (hidden) when it does not exist yet.
pub fn ensure(core: &Core, spec: Spec<'_>) -> anyhow::Result<WebviewWindow> {
    if let Some(existing) = core.app.get_webview_window(spec.label) {
        return Ok(existing);
    }
    let url = WebviewUrl::App(format!("index.html?{}", spec.query).into());
    let mut builder = WebviewWindowBuilder::new(&core.app, spec.label, url)
        .title(spec.title)
        .inner_size(spec.size.0, spec.size.1)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .visible(false)
        .focused(!spec.noactivate)
        .always_on_top(spec.always_on_top)
        .skip_taskbar(spec.skip_taskbar)
        .resizable(spec.resizable);
    if let Some((w, h)) = spec.min_size {
        builder = builder.min_inner_size(w, h);
    }
    if spec.noactivate {
        builder = builder.initialization_script(FOCUS_GUARD);
    }
    let window = builder.build()?;
    if let Some(hwnd) = hwnd_of(&window) {
        if !core.allow_capture {
            winutil::exclude_from_capture(hwnd);
        }
        if spec.noactivate {
            winutil::set_noactivate(hwnd, true, !spec.skip_taskbar);
            // The subclass must be installed on the thread that owns the window.
            let (raw, island) = (hwnd.0 as isize, spec.label == ISLAND);
            let _ = window.run_on_main_thread(move || winutil::install_subclass(HWND(raw as *mut _), island));
        }
    }
    Ok(window)
}

/// Show a window: without activating when it is a no-activate window, normally otherwise.
pub fn show(window: &WebviewWindow, activate: bool) {
    if activate {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    } else if let Some(hwnd) = hwnd_of(window) {
        winutil::show_noactivate(hwnd, window.is_always_on_top().unwrap_or(false));
    }
}

/// Hide a window. Ours are shown natively (so they never activate), which the windowing
/// library does not know about: its own `hide` would be a no-op, so the native call does the work.
pub fn hide(window: &WebviewWindow) {
    if let Some(hwnd) = hwnd_of(window) {
        winutil::hide(hwnd);
    }
    let _ = window.hide();
}

pub fn hide_label(core: &Core, label: &str) {
    if let Some(w) = core.app.get_webview_window(label) {
        hide(&w);
    }
}

pub fn close_label(core: &Core, label: &str) {
    if let Some(w) = core.app.get_webview_window(label) {
        let _ = w.destroy();
    }
}

fn px(logical: f64, scale: f64) -> i32 {
    (logical * scale).round() as i32
}

fn place(window: &WebviewWindow, x: i32, y: i32, w: i32, h: i32) {
    let _ = window.set_size(PhysicalSize::new(w.max(1) as u32, h.max(1) as u32));
    let _ = window.set_position(PhysicalPosition::new(x, y));
}

/// Keep a `w x h` box inside `area`, preferring the given top-left.
fn clamp_into(area: PhysRect, x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let max_x = (area.right() - w).max(area.x);
    let max_y = (area.bottom() - h).max(area.y);
    (x.clamp(area.x, max_x), y.clamp(area.y, max_y))
}

fn centered(area: PhysRect, w: i32, h: i32) -> (i32, i32) {
    (area.x + (area.w - w) / 2, area.y + (area.h - h) / 2)
}

fn island_monitor(core: &Core) -> MonitorInfo {
    core.app
        .get_webview_window(ISLAND)
        .and_then(|w| w.outer_position().ok())
        .map(|p| capture::monitor_from_point(p.x + 8, p.y + 8))
        .unwrap_or_else(|| {
            let (x, y) = capture::cursor_pos();
            capture::monitor_from_point(x, y)
        })
}

// ── Island ──────────────────────────────────────────────────────────────────────────────────

/// Fallback bar size before the frontend reports its grid.
const ISLAND_DEFAULT: (f64, f64) = (460.0, 52.0);

/// Logical size the expanded bar should have right now: the user's chosen grid (or the single
/// row) plus whatever sits below the icons, so opening and closing the options row grows and
/// shrinks the window by exactly its height.
pub fn island_expanded_size(core: &Core) -> (f64, f64) {
    let ui = core.ui.lock();
    match (ui.island_metrics, ui.island_user_size) {
        (Some(m), user) => {
            let grid = IslandMetrics { extra_height: 0.0, ..m };
            let (w, h) = match user {
                Some((w, h)) => grid.clamp(w, h),
                None => grid.natural_size(),
            };
            (w, h + m.extra_height)
        }
        (None, Some(size)) => size,
        (None, None) => ISLAND_DEFAULT,
    }
}

pub fn create_island(core: &Core) -> anyhow::Result<WebviewWindow> {
    let settings = core.settings.get();
    let size = if settings.island.collapsed { (ORB_SIZE, ORB_SIZE) } else { island_expanded_size(core) };
    let window = ensure(
        core,
        Spec {
            label: ISLAND,
            query: "view=island".into(),
            title: "Snipa",
            size,
            min_size: None,
            always_on_top: true,
            skip_taskbar: false,
            resizable: true,
            noactivate: true,
        },
    )?;
    let primary = capture::monitors().into_iter().find(|m| m.primary).unwrap_or_else(|| capture::monitor_from_point(0, 0));
    let (w, h) = (px(size.0, primary.scale()), px(size.1, primary.scale()));
    let default_pos = (primary.work.x + (primary.work.w - w) / 2, primary.work.bottom() - h - px(48.0, primary.scale()));
    let (x, y) = match (settings.island.x, settings.island.y) {
        (Some(x), Some(y)) => {
            // A saved position on a monitor that is no longer attached falls back to the default.
            let m = capture::monitor_from_point(x, y);
            if m.rect.contains(x, y) { clamp_into(m.rect, x, y, w, h) } else { default_pos }
        }
        _ => default_pos,
    };
    place(&window, x, y, w, h);
    show(&window, false);
    Ok(window)
}

/// Resize the island for collapse / expand / new metrics, keeping its top-left on screen.
pub fn apply_island_size(core: &Core) {
    let Some(window) = core.app.get_webview_window(ISLAND) else { return };
    let collapsed = core.settings.get().island.collapsed;
    let size = if collapsed { (ORB_SIZE, ORB_SIZE) } else { island_expanded_size(core) };
    let Ok(pos) = window.outer_position() else { return };
    let monitor = capture::monitor_from_point(pos.x + 8, pos.y + 8);
    let (w, h) = (px(size.0, monitor.scale()), px(size.1, monitor.scale()));
    let (x, y) = clamp_into(monitor.rect, pos.x, pos.y, w, h);
    place(&window, x, y, w, h);
}

// ── Quick-Context ───────────────────────────────────────────────────────────────────────────

/// Create the (hidden) Quick-Context window for a Window so it is ready the instant a capture fires.
pub fn ensure_quick_context(core: &Core, id: u8) -> anyhow::Result<WebviewWindow> {
    ensure(
        core,
        Spec {
            label: &qc_label(id),
            query: format!("view=quick-context&id={id}&label={}", qc_label(id)),
            title: "Snipa quick context",
            size: QC_SIZE,
            min_size: None,
            always_on_top: true,
            skip_taskbar: true,
            resizable: false,
            noactivate: true,
        },
    )
}

/// Anchor the Quick-Context box to the top-left corner of the Window (PRD §5.4) and show it
/// without activating.
pub fn show_quick_context(core: &Core, id: u8, rect: PhysRect) {
    let Ok(window) = ensure_quick_context(core, id) else { return };
    let monitor = capture::monitor_from_rect(rect);
    let scale = monitor.scale();
    let (w, h) = (px(QC_SIZE.0, scale), px(QC_SIZE.1, scale));
    let inset = px(10.0, scale);
    let (x, y) = clamp_into(monitor.rect, rect.x + inset, rect.y + inset, w, h);
    if let Some(hwnd) = hwnd_of(&window) {
        winutil::set_noactivate(hwnd, true, false);
        winutil::place(hwnd, x, y, w, h);
    }
    show(&window, false);
}

// ── Agent Chat Panels ───────────────────────────────────────────────────────────────────────

/// Where a panel of `size` goes on `monitor`; `index` cascades multiple panels (PRD §7.1).
pub fn panel_geometry(monitor: &MonitorInfo, size: PanelSize, index: usize) -> PanelGeometry {
    let scale = monitor.scale();
    let work = monitor.work;
    let margin = px(DOCK_MARGIN, scale);
    let step = px(CASCADE_STEP, scale) * index as i32;
    match size {
        PanelSize::Full => PanelGeometry { x: work.x, y: work.y, w: work.w, h: work.h },
        PanelSize::Tiny => {
            let (w, h) = (px(TINY_SIZE.0, scale), px(TINY_SIZE.1, scale));
            let (x, y) = clamp_into(work, work.right() - w - margin - step, work.bottom() - h - margin - step, w, h);
            PanelGeometry { x, y, w, h }
        }
        PanelSize::Mid | PanelSize::Free => {
            let w = (work.w / 3).max(px(360.0, scale)).min(work.w - 2 * margin);
            let h = (work.h - 2 * margin).max(px(320.0, scale)).min(work.h);
            let (x, y) = clamp_into(work, work.right() - w - margin - step, work.y + margin + step, w, h);
            PanelGeometry { x, y, w, h: (h - step).max(px(320.0, scale)) }
        }
    }
}

fn collapsed_geometry(monitor: &MonitorInfo, from: PanelGeometry) -> PanelGeometry {
    let scale = monitor.scale();
    let (w, h) = (px(COLLAPSED_SIZE.0, scale), px(COLLAPSED_SIZE.1, scale));
    // A slim tab hugging the right edge at the panel's old top.
    let (x, y) = clamp_into(monitor.work, monitor.work.right() - w, from.y, w, h);
    PanelGeometry { x, y, w, h }
}

fn current_geometry(window: &WebviewWindow) -> Option<PanelGeometry> {
    let pos = window.outer_position().ok()?;
    let size = window.outer_size().ok()?;
    Some(PanelGeometry { x: pos.x, y: pos.y, w: size.width as i32, h: size.height as i32 })
}

fn apply_geometry(core: &Core, window: &WebviewWindow, g: PanelGeometry) {
    core.ui.lock().programmatic_resize.insert(window.label().to_string(), Instant::now());
    if let Some(hwnd) = hwnd_of(window) {
        winutil::place(hwnd, g.x, g.y, g.w, g.h);
    }
}

/// Create (if needed) and show the centralized tabbed Harness workspace. Never activates.
pub fn open_harness(core: &Core, focus_window_id: Option<u8>, anchor: Option<PhysRect>) -> anyhow::Result<()> {
    let existed = core.app.get_webview_window(HARNESS).is_some();
    let window = ensure(
        core,
        Spec {
            label: HARNESS,
            query: format!("view=harness&label={HARNESS}"),
            title: "Snipa workspace",
            size: (520.0, 680.0),
            min_size: Some((COLLAPSED_SIZE.0, COLLAPSED_SIZE.1)),
            always_on_top: true,
            skip_taskbar: false,
            resizable: true,
            noactivate: true,
        },
    )?;
    if !existed {
        let default_size = core.settings.get().chat.default_size;
        let monitor = match anchor {
            Some(rect) => capture::monitor_from_rect(rect),
            None => island_monitor(core),
        };
        let remembered = core.ui.lock().panel_free.get(HARNESS).copied();
        let (size, geometry) = match remembered {
            Some(g) if on_some_monitor(g) => (PanelSize::Free, g),
            _ => (default_size, panel_geometry(&monitor, default_size, 0)),
        };
        core.ui.lock().panels.insert(HARNESS.to_string(), PanelState { label: HARNESS.to_string(), size, collapsed: false });
        apply_geometry(core, &window, geometry);
    }
    show(&window, false);
    if let Some(id) = focus_window_id {
        core.emit(EVT_HARNESS_TAB, id);
    }
    Ok(())
}

/// Create (if needed) and show the chat panel with this label. Never activates.
pub fn open_chat_panel(core: &Core, label: &str, query: String, anchor: Option<PhysRect>) -> anyhow::Result<()> {
    let existed = core.app.get_webview_window(label).is_some();
    let window = ensure(
        core,
        Spec {
            label,
            query,
            title: "Snipa chat",
            size: (420.0, 640.0),
            min_size: Some((COLLAPSED_SIZE.0, COLLAPSED_SIZE.1)),
            always_on_top: true,
            skip_taskbar: true,
            resizable: true,
            noactivate: true,
        },
    )?;
    if !existed {
        let default_size = core.settings.get().chat.default_size;
        let monitor = match anchor {
            Some(rect) => capture::monitor_from_rect(rect),
            None => island_monitor(core),
        };
        let open_panels = core.app.webview_windows().keys().filter(|l| l.starts_with("chat-") && l.as_str() != label).count();
        let remembered = core.ui.lock().panel_free.get(label).copied();
        let (size, geometry) = match remembered {
            Some(g) if on_some_monitor(g) => (PanelSize::Free, g),
            _ => (default_size, panel_geometry(&monitor, default_size, open_panels)),
        };
        core.ui.lock().panels.insert(label.to_string(), PanelState { label: label.to_string(), size, collapsed: false });
        apply_geometry(core, &window, geometry);
    }
    show(&window, false);
    Ok(())
}

fn on_some_monitor(g: PanelGeometry) -> bool {
    capture::monitors().iter().any(|m| m.rect.intersect(&PhysRect::new(g.x, g.y, g.w, g.h)).is_some_and(|i| i.w >= 80 && i.h >= 40))
}

pub fn panel_state(core: &Core, label: &str) -> PanelState {
    core.ui
        .lock()
        .panels
        .get(label)
        .cloned()
        .unwrap_or(PanelState { label: label.to_string(), size: core.settings.get().chat.default_size, collapsed: false })
}

/// Snap a panel to a preset, or record that the user dragged it to a free size.
pub fn set_panel_size(core: &Core, label: &str, size: PanelSize) {
    let Some(window) = core.app.get_webview_window(label) else { return };
    let mut state = panel_state(core, label);
    state.size = size;
    state.collapsed = false;
    if size == PanelSize::Free {
        if let Some(g) = current_geometry(&window) {
            core.ui.lock().panel_free.insert(label.to_string(), g);
        }
    } else if let Some(now) = current_geometry(&window) {
        let monitor = capture::monitor_from_rect(PhysRect::new(now.x, now.y, now.w, now.h));
        apply_geometry(core, &window, panel_geometry(&monitor, size, 0));
    }
    core.ui.lock().panels.insert(label.to_string(), state.clone());
    core.emit(EVT_PANEL, state);
}

/// Collapse to the slim edge tab, or restore the previous geometry.
pub fn set_panel_collapsed(core: &Core, label: &str, collapsed: bool) {
    let Some(window) = core.app.get_webview_window(label) else { return };
    let mut state = panel_state(core, label);
    if state.collapsed == collapsed {
        return;
    }
    if let Some(now) = current_geometry(&window) {
        let monitor = capture::monitor_from_rect(PhysRect::new(now.x, now.y, now.w, now.h));
        if collapsed {
            core.ui.lock().panel_restore.insert(label.to_string(), now);
            apply_geometry(core, &window, collapsed_geometry(&monitor, now));
        } else {
            let restore = core.ui.lock().panel_restore.remove(label).unwrap_or_else(|| panel_geometry(&monitor, state.size, 0));
            apply_geometry(core, &window, restore);
        }
    }
    state.collapsed = collapsed;
    core.ui.lock().panels.insert(label.to_string(), state.clone());
    core.emit(EVT_PANEL, state);
}

/// A panel moved or resized. When the user did it (not the glue), remember the geometry.
pub fn note_panel_moved(core: &Core, window: &WebviewWindow) {
    let label = window.label().to_string();
    let geometry = current_geometry(window);
    let mut ui = core.ui.lock();
    if ui.programmatic_resize.get(&label).is_some_and(|t| t.elapsed().as_millis() < 400) {
        return;
    }
    let state = ui.panels.get(&label).cloned();
    if let (Some(state), Some(g)) = (state, geometry) {
        if !state.collapsed && state.size != PanelSize::Full {
            ui.panel_free.insert(label, g);
        }
    }
}

// ── Toast, dialog, settings, editor, pins ───────────────────────────────────────────────────

pub fn show_toast(core: &Core) {
    let Ok(window) = ensure(
        core,
        Spec {
            label: TOAST,
            query: "view=toast".into(),
            title: "Snipa",
            size: TOAST_SIZE,
            min_size: None,
            always_on_top: true,
            skip_taskbar: true,
            resizable: false,
            noactivate: true,
        },
    ) else {
        return;
    };
    let primary = capture::monitors().into_iter().find(|m| m.primary).unwrap_or_else(|| capture::monitor_from_point(0, 0));
    let scale = primary.scale();
    let (w, h) = (px(TOAST_SIZE.0, scale), px(TOAST_SIZE.1, scale));
    let margin = px(16.0, scale);
    if let Some(hwnd) = hwnd_of(&window) {
        winutil::place(hwnd, primary.work.right() - w - margin, primary.work.bottom() - h - margin, w, h);
    }
    show(&window, false);
}

pub fn show_dialog(core: &Core) {
    let Ok(window) = ensure(
        core,
        Spec {
            label: DIALOG,
            query: "view=dialog".into(),
            title: "Snipa",
            size: DIALOG_SIZE,
            min_size: None,
            always_on_top: true,
            skip_taskbar: true,
            resizable: false,
            noactivate: false,
        },
    ) else {
        return;
    };
    let monitor = island_monitor(core);
    let (w, h) = (px(DIALOG_SIZE.0, monitor.scale()), px(DIALOG_SIZE.1, monitor.scale()));
    let (x, y) = centered(monitor.work, w, h);
    place(&window, x, y, w, h);
    show(&window, true);
}

fn open_app_window(core: &Core, label: &str, query: String, title: &str, size: (f64, f64), min: (f64, f64)) -> anyhow::Result<()> {
    let existed = core.app.get_webview_window(label).is_some();
    let window = ensure(
        core,
        Spec { label, query, title, size, min_size: Some(min), always_on_top: false, skip_taskbar: false, resizable: true, noactivate: false },
    )?;
    if !existed {
        let (cx, cy) = capture::cursor_pos();
        let monitor = capture::monitor_from_point(cx, cy);
        let scale = monitor.scale();
        let w = px(size.0, scale).min(monitor.work.w);
        let h = px(size.1, scale).min(monitor.work.h);
        let (x, y) = centered(monitor.work, w, h);
        place(&window, x, y, w, h);
    }
    show(&window, true);
    Ok(())
}

fn percent_encode(input: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub fn open_settings(core: &Core, tab: Option<String>, folder: Option<String>) -> anyhow::Result<()> {
    let tab = tab.unwrap_or_default().replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_', "");
    let folder = folder.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
    let mut query = format!("view=settings&tab={tab}");
    if let Some(ref folder) = folder {
        query.push_str("&folder=");
        query.push_str(&percent_encode(folder));
    }
    if let Some(existing) = core.app.get_webview_window(SETTINGS) {
        // Already open: bring it forward and switch tab/folder by reloading its route.
        if !tab.is_empty() || folder.is_some() {
            let target = serde_json::to_string(&format!("?{query}"))?;
            let _ = existing.eval(format!("if(location.search!=={target}){{location.search={target}}}"));
        }
        show(&existing, true);
        return Ok(());
    }
    open_app_window(core, SETTINGS, query, "Snipa settings", SETTINGS_SIZE, (720.0, 480.0))
}

pub fn open_editor(core: &Core, snip_id: i64) -> anyhow::Result<()> {
    let label = editor_label(snip_id);
    open_app_window(core, &label, format!("view=editor&id={snip_id}&label={label}"), "Snipa editor", EDITOR_SIZE, (640.0, 420.0))
}

/// Pin a snip as a borderless always-on-top reference image sized to the image (capped to 60%
/// of the monitor).
pub fn open_pin(core: &Core, snip_id: i64, width: u32, height: u32) -> anyhow::Result<()> {
    let label = pin_label(snip_id);
    if let Some(existing) = core.app.get_webview_window(&label) {
        show(&existing, false);
        return Ok(());
    }
    let (cx, cy) = capture::cursor_pos();
    let monitor = capture::monitor_from_point(cx, cy);
    let fit = (monitor.work.w as f64 * 0.6 / width.max(1) as f64).min(monitor.work.h as f64 * 0.6 / height.max(1) as f64).min(1.0);
    let (w, h) = ((width as f64 * fit).round().max(48.0) as i32, (height as f64 * fit).round().max(48.0) as i32);
    let scale = monitor.scale();
    let window = ensure(
        core,
        Spec {
            label: &label,
            query: format!("view=pin&id={snip_id}&label={label}"),
            title: "Snipa pin",
            size: (w as f64 / scale, h as f64 / scale),
            min_size: Some((48.0, 48.0)),
            always_on_top: true,
            skip_taskbar: true,
            resizable: true,
            noactivate: true,
        },
    )?;
    let (x, y) = centered(monitor.work, w, h);
    if let Some(hwnd) = hwnd_of(&window) {
        winutil::place(hwnd, x, y, w, h);
    }
    show(&window, false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(scale_dpi: u32) -> MonitorInfo {
        MonitorInfo {
            handle: 1,
            rect: PhysRect::new(0, 0, 1920, 1200),
            work: PhysRect::new(0, 0, 1920, 1152),
            dpi: scale_dpi,
            primary: true,
            name: "test".into(),
        }
    }

    #[test]
    fn labels_round_trip() {
        assert_eq!(chat_window_id(&chat_label(3)), Some(3));
        assert_eq!(chat_window_id(&chat_thread_label(42)), None);
        assert_eq!(qc_label(5), "qc-5");
    }

    #[test]
    fn mid_panel_is_a_third_of_the_monitor_docked_right() {
        let m = monitor(96);
        let g = panel_geometry(&m, PanelSize::Mid, 0);
        assert_eq!(g.w, 640);
        assert_eq!(g.x + g.w, 1920 - 12);
        assert!(g.y >= 0 && g.y + g.h <= 1152);
    }

    #[test]
    fn panels_cascade_and_stay_on_screen() {
        let m = monitor(144);
        let work = m.work;
        let mut last_x = i32::MAX;
        for index in 0..5 {
            let g = panel_geometry(&m, PanelSize::Mid, index);
            assert!(g.x < last_x, "each panel steps left of the previous one");
            last_x = g.x;
            assert!(g.x >= work.x && g.y >= work.y && g.x + g.w <= work.right() && g.y + g.h <= work.bottom());
        }
    }

    #[test]
    fn full_fills_the_work_area_and_tiny_sits_bottom_right() {
        let m = monitor(96);
        let full = panel_geometry(&m, PanelSize::Full, 0);
        assert_eq!((full.x, full.y, full.w, full.h), (0, 0, 1920, 1152));
        let tiny = panel_geometry(&m, PanelSize::Tiny, 0);
        assert_eq!((tiny.w, tiny.h), (380, 56));
        assert_eq!(tiny.x + tiny.w, 1920 - 12);
        assert_eq!(tiny.y + tiny.h, 1152 - 12);
    }

    #[test]
    fn clamp_keeps_boxes_on_screen() {
        let area = PhysRect::new(-1920, 0, 1920, 1080);
        assert_eq!(clamp_into(area, -100, 1000, 300, 200), (-300, 880));
        assert_eq!(clamp_into(area, -5000, -50, 300, 200), (-1920, 0));
    }
}
