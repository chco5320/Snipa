//! Small Win32 helpers for the WebView2 windows the glue manages: capture exclusion, showing
//! and focusing without stealing focus, shell integration, theme detection.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, SetProcessWorkingSetSize};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, ShellExecuteExW, ShellExecuteW, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetAncestor, GetForegroundWindow, GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SetCursorPos, SetForegroundWindow, WindowFromPoint, GA_ROOT,
    SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, HWND_TOPMOST, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE, SW_SHOWNORMAL,
    WDA_EXCLUDEFROMCAPTURE, WMSZ_BOTTOM, WMSZ_BOTTOMLEFT, WMSZ_LEFT, WMSZ_RIGHT, WMSZ_TOP, WMSZ_TOPLEFT, WMSZ_TOPRIGHT,
    WM_MOVING, WM_NCDESTROY, WM_SIZING, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
};

use crate::ipc::{IslandMetrics, PhysRect};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// PRD §2.3.1: the window never appears in any capture (DXGI, GDI, other apps).
pub fn exclude_from_capture(hwnd: HWND) {
    unsafe {
        if let Err(err) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            tracing::warn!("SetWindowDisplayAffinity failed for webview window: {err}");
        }
    }
}

/// Wait for Desktop Window Manager composition to settle after hiding/showing windows.
pub fn dwm_flush() {
    unsafe {
        let _ = windows::Win32::Graphics::Dwm::DwmFlush();
    }
}

/// Toggle `WS_EX_NOACTIVATE`. With it on, clicks reach the webview but never move keyboard
/// focus away from the app the user is working in. `taskbar` keeps a taskbar button
/// (`WS_EX_APPWINDOW`), which no-activate windows otherwise lose.
pub fn set_noactivate(hwnd: HWND, on: bool, taskbar: bool) {
    unsafe {
        let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let before = ex;
        if on {
            ex |= WS_EX_NOACTIVATE.0;
        } else {
            ex &= !WS_EX_NOACTIVATE.0;
        }
        if taskbar {
            ex |= WS_EX_APPWINDOW.0;
        }
        if ex != before {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex as isize);
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        }
    }
}

pub fn is_noactivate(hwnd: HWND) -> bool {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE.0 != 0 }
}

/// PRD §2.3.5: show without activating.
pub fn show_noactivate(hwnd: HWND, topmost: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        if topmost {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// Show `hwnd`, raise it (above topmost windows when `topmost` is true), and give it foreground focus.
pub fn show_foreground(hwnd: HWND, topmost: bool) {
    unsafe {
        let cmd = if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW };
        let _ = ShowWindow(hwnd, cmd);
        if topmost {
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        }
        let _ = set_foreground(hwnd.0 as isize);
    }
}

pub fn hide(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Move / resize in physical pixels without activating.
pub fn place(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, w.max(1), h.max(1), SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// The current foreground window as an integer handle (0 when none).
pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

/// Give `hwnd` the foreground.
///
/// A plain `SetForegroundWindow` is refused unless this process received the last input event,
/// and a click inside a WebView lands in the WebView2 process, not ours. Joining the input queue
/// of the thread that currently owns the foreground lifts that restriction for the call. When
/// the foreground belongs to an elevated app the join is refused and the plain call is all
/// that is left.
pub fn set_foreground(hwnd: isize) -> bool {
    unsafe {
        let hwnd = HWND(hwnd as *mut _);
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        let foreground = GetForegroundWindow();
        if foreground == hwnd {
            return true;
        }
        let me = GetCurrentThreadId();
        let owner = if foreground.0.is_null() { 0 } else { GetWindowThreadProcessId(foreground, None) };
        let joined = owner != 0 && owner != me && AttachThreadInput(me, owner, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let ok = SetForegroundWindow(hwnd).as_bool();
        if joined {
            let _ = AttachThreadInput(me, owner, false);
        }
        ok || GetForegroundWindow() == hwnd
    }
}

/// Open an http(s) URL in the default browser. Anything else is refused.
pub fn open_url(url: &str) -> anyhow::Result<()> {
    let lower = url.trim().to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        anyhow::bail!("only http and https links can be opened");
    }
    shell_open(&wide(url.trim()))
}

/// Open a file or folder with its default handler.
pub fn open_path(path: &Path) -> anyhow::Result<()> {
    shell_open(&wide_path(path))
}

/// Open Windows File Explorer with `path` selected/highlighted.
pub fn reveal_in_explorer(path: &Path) -> anyhow::Result<()> {
    use std::os::windows::process::CommandExt;
    let normalized = path.to_string_lossy().replace('/', "\\");
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{normalized}\""))
        .spawn()
        .map_err(|e| anyhow::anyhow!("Could not open File Explorer: {e}"))?;
    Ok(())
}

fn shell_open(target: &[u16]) -> anyhow::Result<()> {
    let result = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(target.as_ptr()), None, None, SW_SHOWNORMAL) };
    // ShellExecute returns a value greater than 32 on success.
    if result.0 as usize > 32 {
        Ok(())
    } else {
        anyhow::bail!("Windows could not open it (code {})", result.0 as usize)
    }
}

/// The Windows "Open with" picker for a file.
pub fn open_with(path: &Path) -> anyhow::Result<()> {
    let file = wide_path(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpVerb: w!("openas"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| anyhow::anyhow!("Open with failed: {e}"))
}

/// `true` when Windows apps are set to dark mode (the default when the value is missing).
pub fn system_dark() -> bool {
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    !(status.is_ok() && value == 1)
}

// ── Subclass for no-activate windows ────────────────────────────────────────────────────────

/// What the island's resize clamp needs (PRD §4.2). Written by the glue, read on the UI thread.
#[derive(Debug, Clone, Copy, Default)]
pub struct IslandClamp {
    pub metrics: Option<IslandMetrics>,
    pub collapsed: bool,
    /// Orb diameter, CSS px.
    pub orb: f64,
}

static ISLAND_CLAMP: parking_lot::Mutex<IslandClamp> = parking_lot::Mutex::new(IslandClamp { metrics: None, collapsed: false, orb: 48.0 });

pub fn set_island_clamp(clamp: IslandClamp) {
    *ISLAND_CLAMP.lock() = clamp;
}

/// Tight physical size the island snaps to during a resize drag: every icon stays whole,
/// and dragging from a compact grid back to horizontal or into vertical slims the other axis
/// instead of leaving voided space.
pub fn clamp_island_size_for_edge(clamp: &IslandClamp, scale: f64, width: i32, height: i32, edge: Option<u32>) -> (i32, i32) {
    let to_px = |v: f64| (v * scale - 1e-6).ceil() as i32;
    if clamp.collapsed {
        return (to_px(clamp.orb), to_px(clamp.orb));
    }
    let horizontal = match edge {
        Some(WMSZ_LEFT | WMSZ_RIGHT) => Some(true),
        Some(WMSZ_TOP | WMSZ_BOTTOM) => Some(false),
        _ => None,
    };
    match clamp.metrics {
        Some(metrics) => {
            let (w, h) = metrics.snap_for_resize(width as f64 / scale, height as f64 / scale, horizontal);
            (to_px(w), to_px(h))
        }
        None => (width, height),
    }
}

const SUBCLASS_ID: usize = 0x534e_4950; // "SNIP"
const KIND_ISLAND: usize = 1;

unsafe extern "system" fn subclass_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, kind: usize) -> LRESULT {
    match msg {
        // A no-activate window is not repainted at its new place during the system move /
        // size loop; applying each proposed rectangle ourselves makes the drag follow the cursor.
        WM_MOVING | WM_SIZING => {
            let result = DefSubclassProc(hwnd, msg, wparam, lparam);
            let rect = &mut *(lparam.0 as *mut RECT);
            if msg == WM_SIZING && kind == KIND_ISLAND {
                let scale = GetDpiForWindow(hwnd).max(96) as f64 / 96.0;
                let clamp = *ISLAND_CLAMP.lock();
                let edge = wparam.0 as u32;
                let (w, h) = clamp_island_size_for_edge(&clamp, scale, rect.right - rect.left, rect.bottom - rect.top, Some(edge));
                if matches!(edge, WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT) {
                    rect.left = rect.right - w;
                } else {
                    rect.right = rect.left + w;
                }
                if matches!(edge, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT) {
                    rect.top = rect.bottom - h;
                } else {
                    rect.bottom = rect.top + h;
                }
            }
            if is_noactivate(hwnd) {
                let _ = SetWindowPos(hwnd, None, rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            if msg == WM_SIZING {
                return LRESULT(1);
            }
            result
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID);
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
        _ => DefSubclassProc(hwnd, msg, wparam, lparam),
    }
}

/// Install the move / size helper. Must run on the thread that owns `hwnd`.
pub fn install_subclass(hwnd: HWND, island: bool) {
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, if island { KIND_ISLAND } else { 0 });
    }
}

/// `WDA_*` value currently set on a window (diagnostics and the E2E checks).
pub fn display_affinity(hwnd: HWND) -> u32 {
    let mut affinity = 0u32;
    unsafe {
        let _ = GetWindowDisplayAffinity(hwnd, &mut affinity);
    }
    affinity
}

pub fn window_rect(hwnd: HWND) -> PhysRect {
    let mut rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rect);
    }
    PhysRect::from_ltrb(rect.left, rect.top, rect.right, rect.bottom)
}

pub fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

/// Does the window (an integer handle) belong to this process?
pub fn owned_by_this_process(hwnd: isize) -> bool {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
    }
    pid != 0 && pid == std::process::id()
}

/// The window a click at this screen point would land on (integer handle of its root).
pub fn window_at(x: i32, y: i32) -> isize {
    unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        let root = GetAncestor(hit, GA_ROOT);
        (if root.0.is_null() { hit } else { root }).0 as isize
    }
}

/// Synthesize real mouse input at a screen point (end-to-end suite only).
pub fn send_mouse(x: i32, y: i32, action: &str) -> anyhow::Result<()> {
    let flags: &[MOUSE_EVENT_FLAGS] = match action {
        "move" => &[MOUSEEVENTF_MOVE],
        "down" => &[MOUSEEVENTF_LEFTDOWN],
        "up" => &[MOUSEEVENTF_LEFTUP],
        "click" => &[MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP],
        "right_click" => &[MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP],
        other => anyhow::bail!("unknown mouse action `{other}`"),
    };
    unsafe {
        let _ = SetCursorPos(x, y);
        for flag in flags {
            let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: *flag, ..Default::default() } } };
            SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
    }
    Ok(())
}

/// Synthesize a key press with modifiers held (virtual-key codes; end-to-end suite only).
pub fn send_key(vk: u16, modifiers: Vec<u16>) {
    let key = |vk: u16, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    };
    let mut inputs: Vec<INPUT> = modifiers.iter().map(|m| key(*m, false)).collect();
    inputs.push(key(vk, false));
    inputs.push(key(vk, true));
    inputs.extend(modifiers.iter().rev().map(|m| key(*m, true)));
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn ex_style(hwnd: HWND) -> u32 {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 }
}

/// Hand unused pages back to Windows once the app settles into the tray.
pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Parse `#rrggbb` (or `rrggbb`) into RGB. Falls back to powder blue.
pub fn parse_hex(color: &str) -> [u8; 3] {
    let hex = color.trim().trim_start_matches('#');
    if hex.len() == 6 {
        if let Ok(v) = u32::from_str_radix(hex, 16) {
            return [(v >> 16) as u8, (v >> 8) as u8, v as u8];
        }
    }
    [0x9c, 0xcb, 0xf2]
}
