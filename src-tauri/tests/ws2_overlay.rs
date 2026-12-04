//! Desktop tests for the native overlay: real windows, real cursor, real synthetic input.
//! Every test holds the cross-process desktop lock, works near the top-left of the primary
//! monitor over its own "target" window, and restores cursor and foreground window on exit.

mod common;

use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::{sleep, JoinHandle};
use std::time::{Duration, Instant};

use snipa_lib::imaging::Frame;
use snipa_lib::ipc::{PhysRect, WindowKind};
use snipa_lib::win32::overlay::{
    scale_px, ChromeLayout, FrameIndicators, FramePart, FrameSpec, Handle, OverlayEvent, OverlayManager,
    OverlayOptions, SelectionMode, SelectionRequest, SelectionShape, BORDER_PX, FRAME_CLASS_NAME, MIN_FRAME_PX,
    SELECTION_CLASS_NAME,
};
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetProcessTimes};
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEINPUT, MOUSE_EVENT_FLAGS, VK_ESCAPE, VK_LBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EnumWindows, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowDisplayAffinity, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, PostMessageW, PostQuitMessage, RegisterClassExW,
    SetCursorPos, SetForegroundWindow, ShowWindow, GWL_EXSTYLE, MA_NOACTIVATE, MSG, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_CLOSE,
    WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

const TARGET: PhysRect = PhysRect::new(40, 40, 760, 560);
const FRAME: PhysRect = PhysRect::new(140, 140, 300, 200);
const PASTEL: [u8; 3] = [0x9c, 0xcb, 0xf2];
const WAIT: Duration = Duration::from_secs(3);

fn hwnd(raw: isize) -> HWND {
    HWND(raw as *mut _)
}

/// Physical pixels for cursor positions and screen grabs on this thread.
fn dpi_aware() {
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).expect("GetCursorPos") };
    (p.x, p.y)
}

fn move_to(x: i32, y: i32) {
    unsafe { SetCursorPos(x, y).expect("SetCursorPos") };
    sleep(Duration::from_millis(25));
}

fn mouse(flags: MOUSE_EVENT_FLAGS) {
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    };
    let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    assert_eq!(sent, 1, "SendInput was blocked");
    sleep(Duration::from_millis(25));
}

fn click_at(x: i32, y: i32) {
    move_to(x, y);
    mouse(MOUSEEVENTF_LEFTDOWN);
    mouse(MOUSEEVENTF_LEFTUP);
}

/// Press at `from`, travel to `to` in a few steps, release.
fn drag(from: (i32, i32), to: (i32, i32)) {
    move_to(from.0, from.1);
    mouse(MOUSEEVENTF_LEFTDOWN);
    let steps = 5;
    for i in 1..=steps {
        move_to(from.0 + (to.0 - from.0) * i / steps, from.1 + (to.1 - from.1) * i / steps);
    }
    mouse(MOUSEEVENTF_LEFTUP);
}

fn center(r: PhysRect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

fn visible(raw: isize) -> bool {
    unsafe { IsWindowVisible(hwnd(raw)).as_bool() }
}

fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !cond() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(Duration::from_millis(10));
    }
}

/// Restores the cursor and the foreground window, and never leaves a mouse button held.
struct DesktopState {
    cursor: (i32, i32),
    foreground: HWND,
}

impl DesktopState {
    fn save() -> Self {
        dpi_aware();
        Self { cursor: cursor(), foreground: unsafe { GetForegroundWindow() } }
    }
}

impl Drop for DesktopState {
    fn drop(&mut self) {
        unsafe {
            if GetAsyncKeyState(i32::from(VK_LBUTTON.0)) as u16 & 0x8000 != 0 {
                mouse(MOUSEEVENTF_LEFTUP);
            }
            let _ = SetCursorPos(self.cursor.0, self.cursor.1);
            if GetForegroundWindow() != self.foreground && IsWindow(Some(self.foreground)).as_bool() {
                let _ = SetForegroundWindow(self.foreground);
            }
        }
    }
}

static TARGET_CLICKS: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn target_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_LBUTTONDOWN => {
            TARGET_CLICKS.fetch_add(1, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE => {
            let _ = DestroyWindow(window);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(window, msg, wparam, lparam),
    }
}

/// A plain dark window that sits under the frames and counts the left clicks it receives. It is
/// top-most and non-activating so nothing else on the desktop can cover it or lose focus to it.
struct Target {
    hwnd: isize,
    thread: Option<JoinHandle<()>>,
}

impl Target {
    fn open() -> Self {
        TARGET_CLICKS.store(0, Ordering::SeqCst);
        let (tx, rx) = channel::<isize>();
        let thread = std::thread::spawn(move || unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let instance = GetModuleHandleW(None).unwrap();
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(target_proc),
                hInstance: instance.into(),
                hbrBackground: CreateSolidBrush(COLORREF(0x0028_2828)),
                lpszClassName: w!("SnipaWs2Target"),
                ..Default::default()
            });
            let window = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("SnipaWs2Target"),
                w!("ws2 target"),
                WS_POPUP,
                TARGET.x,
                TARGET.y,
                TARGET.w,
                TARGET.h,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
            tx.send(window.0 as isize).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
        });
        let hwnd = rx.recv().expect("target window");
        sleep(Duration::from_millis(80));
        Self { hwnd, thread: Some(thread) }
    }

    fn clicks(&self) -> usize {
        TARGET_CLICKS.load(Ordering::SeqCst)
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(hwnd(self.hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// An overlay manager with its event log; shut down on drop so no window outlives a test.
struct Overlay {
    manager: OverlayManager,
    events: Arc<Mutex<Vec<OverlayEvent>>>,
}

impl Overlay {
    fn start(exclude_from_capture: bool) -> Self {
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = events.clone();
        let manager = OverlayManager::start(
            OverlayOptions { exclude_from_capture },
            Arc::new(move |event| log.lock().unwrap().push(event)),
        )
        .expect("start overlay");
        Self { manager, events }
    }

    fn events(&self) -> Vec<OverlayEvent> {
        self.events.lock().unwrap().clone()
    }

    fn clear_events(&self) {
        self.events.lock().unwrap().clear();
    }

    fn has(&self, pred: impl Fn(&OverlayEvent) -> bool) -> bool {
        self.events.lock().unwrap().iter().any(pred)
    }

    fn wait_for(&self, what: &str, pred: impl Fn(&OverlayEvent) -> bool) -> OverlayEvent {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(event) = self.events.lock().unwrap().iter().find(|e| pred(e)).cloned() {
                return event;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}; got {:?}", self.events());
            sleep(Duration::from_millis(10));
        }
    }

    /// Create a frame and wait until its windows exist.
    fn frame(&self, id: u8, spec: FrameSpec) -> ChromeLayout {
        self.manager.create_frame(id, spec);
        let hwnds = self.manager.frame_hwnds(id);
        assert_eq!(hwnds.len(), 16, "tint, border, band, 8 handles, X, pill, spinner, alert, recording pill");
        self.manager.frame_layout(id).expect("layout of a live frame")
    }

    fn part(&self, id: u8, part: FramePart) -> isize {
        self.manager.frame_part_hwnd(id, part).expect("frame part")
    }

    /// Put the cursor inside the frame and wait for the proximity chrome.
    fn raise_chrome(&self, id: u8) -> ChromeLayout {
        let layout = self.manager.frame_layout(id).unwrap();
        let inside = center(layout.tint);
        move_to(inside.0, inside.1);
        self.wait_for("proximity", |e| *e == OverlayEvent::Proximity { id, near: true });
        let close = self.part(id, FramePart::Close);
        wait_until("chrome visible", || visible(close));
        self.manager.frame_layout(id).unwrap()
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.manager.shutdown();
    }
}

fn spec(rect: PhysRect) -> FrameSpec {
    FrameSpec {
        rect,
        kind: WindowKind::Region,
        color: PASTEL,
        fill_opacity: 0.08,
        border_opacity: 0.85,
        hotkey_hint: "Ctrl+Alt+1".into(),
    }
}

/// Top-level windows of this process with the given class.
fn own_windows_of_class(class: &str) -> Vec<isize> {
    struct Search {
        class: String,
        found: Vec<isize>,
    }
    unsafe extern "system" fn visit(window: HWND, lparam: LPARAM) -> BOOL {
        let search = &mut *(lparam.0 as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        let mut name = [0u16; 64];
        let len = GetClassNameW(window, &mut name) as usize;
        if pid == GetCurrentProcessId() && String::from_utf16_lossy(&name[..len]) == search.class {
            search.found.push(window.0 as isize);
        }
        BOOL(1)
    }
    let mut search = Search { class: class.to_string(), found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut search as *mut _ as isize));
    }
    search.found
}

/// A tiny local GDI screen grab (BGRA, top-down) of a screen rectangle.
fn grab(rect: PhysRect) -> Frame {
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, rect.w, rect.h);
        let old = SelectObject(mem, bitmap.into());
        BitBlt(mem, 0, 0, rect.w, rect.h, Some(screen), rect.x, rect.y, SRCCOPY | CAPTUREBLT).expect("BitBlt");
        SelectObject(mem, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rect.w,
                biHeight: -rect.h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (rect.w * rect.h * 4) as usize];
        let lines = GetDIBits(mem, bitmap, 0, rect.h as u32, Some(bgra.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        assert_eq!(lines, rect.h, "GetDIBits");
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        Frame { width: rect.w as u32, height: rect.h as u32, bgra }
    }
}

fn count_color(frame: &Frame, rgb: [u8; 3]) -> usize {
    frame.bgra.chunks_exact(4).filter(|p| p[0] == rgb[2] && p[1] == rgb[1] && p[2] == rgb[0]).count()
}

fn virtual_desktop() -> PhysRect {
    unsafe {
        PhysRect::new(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

fn selection_request(token: u64, mode: SelectionMode, frozen: &Arc<Frame>, origin: (i32, i32)) -> SelectionRequest {
    SelectionRequest { token, mode, frozen: frozen.clone(), origin, accent: PASTEL }
}

/// Wait for the selection overlay to be up and painted; returns its HWND.
fn selection_ready(overlay: &Overlay) -> isize {
    wait_until("selection overlay painted", || {
        overlay.manager.selection_hwnd().is_some() && overlay.manager.selection_first_paint().is_some()
    });
    sleep(Duration::from_millis(60));
    overlay.manager.selection_hwnd().unwrap()
}

// ---------------------------------------------------------------------------------------------
// 1. Click-through (acceptance)
// ---------------------------------------------------------------------------------------------
#[test]
fn t1_interior_clicks_reach_the_window_underneath() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let target = Target::open();
    let overlay = Overlay::start(true);
    let layout = overlay.frame(1, spec(FRAME));

    // Resting state first, then with the chrome up: the interior passes clicks either way.
    move_to(TARGET.right() - 30, TARGET.bottom() - 30);
    sleep(Duration::from_millis(120));
    let before = target.clicks();
    let inside = center(layout.tint);
    click_at(inside.0, inside.1);
    wait_until("click to reach the target", || target.clicks() == before + 1);

    overlay.raise_chrome(1);
    click_at(inside.0 + 40, inside.1 + 30);
    wait_until("second click to reach the target", || target.clicks() == before + 2);

    // Close to the border but past the grab band is still the application's.
    click_at(FRAME.x + scale_px(12, layout.dpi), inside.1);
    wait_until("click near the border to reach the target", || target.clicks() == before + 3);
    assert!(!overlay.has(|e| matches!(e, OverlayEvent::InteriorClicked { .. })), "{:?}", overlay.events());
}

// ---------------------------------------------------------------------------------------------
// 2. No focus stealing
// ---------------------------------------------------------------------------------------------
#[test]
fn t2_frames_and_chrome_never_take_the_foreground() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let _target = Target::open();
    let foreground = unsafe { GetForegroundWindow() }.0 as isize;
    let fg = || unsafe { GetForegroundWindow() }.0 as isize;

    let overlay = Overlay::start(true);
    overlay.frame(1, spec(FRAME));
    sleep(Duration::from_millis(150));
    assert_eq!(fg(), foreground, "creating a frame changed the foreground window");
    assert!(!overlay.manager.frame_hwnds(1).contains(&foreground));

    let layout = overlay.raise_chrome(1);
    sleep(Duration::from_millis(100));
    assert_eq!(fg(), foreground, "showing chrome changed the foreground window");

    // Hover gives feedback without a click, then the click fires on release.
    let x = center(layout.close);
    move_to(x.0, x.1);
    sleep(Duration::from_millis(80));
    assert!(!overlay.has(|e| matches!(e, OverlayEvent::CloseClicked { .. })));
    click_at(x.0, x.1);
    overlay.wait_for("CloseClicked", |e| *e == OverlayEvent::CloseClicked { id: 1 });
    assert_eq!(fg(), foreground, "clicking X changed the foreground window");

    // The other buttons, same rule.
    let pill = layout.pill;
    let camera = center(layout.pill_parts.camera);
    click_at(pill.x + camera.0, pill.y + camera.1);
    overlay.wait_for("CameraClicked", |e| *e == OverlayEvent::CameraClicked { id: 1 });
    let record = center(layout.pill_parts.record);
    click_at(pill.x + record.0, pill.y + record.1);
    overlay.wait_for("RecordClicked", |e| *e == OverlayEvent::RecordClicked { id: 1 });
    // The hint text between them is not a button.
    let hint = center(layout.pill_parts.hint);
    overlay.clear_events();
    click_at(pill.x + hint.0, pill.y + hint.1);
    sleep(Duration::from_millis(150));
    assert!(!overlay.has(|e| !matches!(e, OverlayEvent::Proximity { .. })), "{:?}", overlay.events());
    assert_eq!(fg(), foreground, "clicking the pill changed the foreground window");

    // Pressing a button and releasing somewhere else cancels the click.
    move_to(x.0, x.1);
    mouse(MOUSEEVENTF_LEFTDOWN);
    move_to(x.0 - 80, x.1 + 60);
    mouse(MOUSEEVENTF_LEFTUP);
    sleep(Duration::from_millis(150));
    assert!(!overlay.has(|e| matches!(e, OverlayEvent::CloseClicked { .. })), "{:?}", overlay.events());
}

// ---------------------------------------------------------------------------------------------
// 3. Window styles and capture exclusion
// ---------------------------------------------------------------------------------------------
#[test]
fn t3_every_window_has_required_styles_and_is_excluded_from_capture() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let _target = Target::open();
    // A colour that appears nowhere else on screen, fully opaque so the grab sees it exactly.
    let magenta = [255u8, 0, 255];
    let loud = FrameSpec { color: magenta, fill_opacity: 0.0, border_opacity: 1.0, ..spec(FRAME) };
    let border_area = FRAME.inflate(8);
    move_to(TARGET.right() - 30, TARGET.bottom() - 30);

    {
        let overlay = Overlay::start(true);
        overlay.frame(1, loud.clone());
        overlay.manager.set_indicators(1, FrameIndicators { spinner: true, alert: true, recording: Some((9000, 15000)) });
        overlay.raise_chrome(1);
        let required = (WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW).0 as isize;
        for raw in overlay.manager.frame_hwnds(1) {
            let ex = unsafe { GetWindowLongPtrW(hwnd(raw), GWL_EXSTYLE) };
            assert_eq!(ex & required, required, "ex-style of {raw:#x} is {ex:#x}");
            let mut affinity = 0u32;
            unsafe { GetWindowDisplayAffinity(hwnd(raw), &mut affinity).expect("GetWindowDisplayAffinity") };
            assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0, "display affinity of {raw:#x}");
        }
        move_to(TARGET.right() - 30, TARGET.bottom() - 30);
        sleep(Duration::from_millis(250));
        assert!(visible(overlay.part(1, FramePart::Border)));
        let shot = grab(border_area);
        assert_eq!(count_color(&shot, magenta), 0, "the border must not appear in a capture");
    }

    // Same frame with exclusion off (the SNIPA_ALLOW_CAPTURE debugging switch): now it shows.
    let overlay = Overlay::start(false);
    let layout = overlay.frame(1, loud);
    sleep(Duration::from_millis(250));
    let shot = grab(border_area);
    let bw = scale_px(BORDER_PX, layout.dpi);
    let expected = ((FRAME.w + 2 * bw) * (FRAME.h + 2 * bw) - FRAME.w * FRAME.h) as usize;
    let seen = count_color(&shot, magenta);
    println!("border pixels seen with exclusion off: {seen} (a {bw} px border is {expected})");
    assert_eq!(seen, expected, "the 2 px border is exactly where the layout says");
    for raw in overlay.manager.frame_hwnds(1) {
        let mut affinity = 0u32;
        unsafe { GetWindowDisplayAffinity(hwnd(raw), &mut affinity).unwrap() };
        assert_eq!(affinity, 0);
    }
}

// ---------------------------------------------------------------------------------------------
// 4. Proximity
// ---------------------------------------------------------------------------------------------
#[test]
fn t4_chrome_appears_within_24_px_and_rests_when_the_cursor_leaves() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let _target = Target::open();
    let overlay = Overlay::start(true);
    move_to(TARGET.right() - 20, TARGET.bottom() - 20);
    let layout = overlay.frame(1, spec(FRAME));
    let s = |v: i32| scale_px(v, layout.dpi);
    sleep(Duration::from_millis(200));

    let chrome: Vec<isize> = [FramePart::Band, FramePart::Close, FramePart::Pill]
        .into_iter()
        .chain(Handle::ALL.into_iter().map(FramePart::Handle))
        .map(|p| overlay.part(1, p))
        .collect();
    let extras = [FramePart::Spinner, FramePart::Alert, FramePart::Recording].map(|p| overlay.part(1, p));

    // Resting: only tint and border.
    assert!(visible(overlay.part(1, FramePart::Tint)) && visible(overlay.part(1, FramePart::Border)));
    assert!(chrome.iter().chain(&extras).all(|h| !visible(*h)), "resting state shows chrome");
    assert!(!overlay.has(|e| matches!(e, OverlayEvent::Proximity { .. })), "{:?}", overlay.events());

    // 30 px outside the border: still resting.
    let y = FRAME.y + FRAME.h / 2;
    move_to(FRAME.x - s(BORDER_PX) - s(30), y);
    sleep(Duration::from_millis(150));
    assert!(chrome.iter().all(|h| !visible(*h)));

    // 20 px outside the border: chrome ignites.
    move_to(FRAME.x - s(BORDER_PX) - s(20), y);
    overlay.wait_for("Proximity near", |e| *e == OverlayEvent::Proximity { id: 1, near: true });
    wait_until("handles visible", || chrome.iter().all(|h| visible(*h)));
    assert!(extras.iter().all(|h| !visible(*h)), "indicators are independent of proximity");

    // Walking across the gap onto the pill (outside the 24 px zone) keeps the chrome up.
    let pill = center(layout.pill);
    move_to(FRAME.right() + s(10), FRAME.y + 10);
    move_to(pill.0, pill.1);
    sleep(Duration::from_millis(150));
    assert!(pill.0 > FRAME.right() - 1 + s(24), "the pill centre lies beyond the proximity zone");
    assert!(chrome.iter().all(|h| visible(*h)), "chrome dropped while the cursor was on the pill");
    assert!(!overlay.has(|e| *e == OverlayEvent::Proximity { id: 1, near: false }));

    // Away again: back to resting.
    move_to(TARGET.right() - 20, TARGET.bottom() - 20);
    overlay.wait_for("Proximity away", |e| *e == OverlayEvent::Proximity { id: 1, near: false });
    wait_until("chrome hidden", || chrome.iter().all(|h| !visible(*h)));

    // Indicators show without proximity and go away when cleared.
    overlay.manager.set_indicators(1, FrameIndicators { spinner: true, alert: true, recording: Some((7000, 15000)) });
    wait_until("indicators visible", || extras.iter().all(|h| visible(*h)));
    assert!(chrome.iter().all(|h| !visible(*h)));
    let stop = center(layout.rec_parts.stop);
    click_at(layout.rec.x + stop.0, layout.rec.y + stop.1);
    overlay.wait_for("StopRecordingClicked", |e| *e == OverlayEvent::StopRecordingClicked { id: 1 });
    let alert = center(layout.alert);
    click_at(alert.0, alert.1);
    overlay.wait_for("AlertClicked", |e| *e == OverlayEvent::AlertClicked { id: 1 });
    overlay.manager.set_indicators(1, FrameIndicators::default());
    wait_until("indicators hidden", || extras.iter().all(|h| !visible(*h)));
}

// ---------------------------------------------------------------------------------------------
// 5. Resize and move
// ---------------------------------------------------------------------------------------------
#[test]
fn t5_dragging_a_handle_resizes_and_dragging_the_border_moves() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let _target = Target::open();
    let foreground = unsafe { GetForegroundWindow() };
    let overlay = Overlay::start(true);
    overlay.frame(1, spec(FRAME));
    let layout = overlay.raise_chrome(1);
    overlay.clear_events();

    // Bottom-right handle: +50, +40.
    let grip = (FRAME.right(), FRAME.bottom());
    drag(grip, (grip.0 + 50, grip.1 + 40));
    let resized = PhysRect::new(FRAME.x, FRAME.y, FRAME.w + 50, FRAME.h + 40);
    overlay.wait_for("resize done", |e| *e == OverlayEvent::FrameRectChanged { id: 1, rect: resized, done: true });
    assert!(overlay.has(|e| matches!(e, OverlayEvent::FrameRectChanged { id: 1, done: false, .. })), "live updates");
    assert_eq!(overlay.manager.frames(), vec![(1, resized)]);
    let after = overlay.manager.frame_layout(1).unwrap();
    assert_eq!(after.tint, resized);
    assert_eq!(after.pill.x - layout.pill.x, 50, "the pill followed the right edge");

    // Top-left handle inwards past the minimum: clamps at 48 logical px.
    overlay.clear_events();
    drag((resized.x, resized.y), (resized.x + 900, resized.y + 900));
    let min = scale_px(MIN_FRAME_PX, layout.dpi);
    let tiny = PhysRect::new(resized.right() - min, resized.bottom() - min, min, min);
    overlay.wait_for("clamped resize", |e| *e == OverlayEvent::FrameRectChanged { id: 1, rect: tiny, done: true });

    // Back to a comfortable size, then move by the top border (clear of the handles).
    overlay.manager.update_frame(1, spec(resized));
    wait_until("frame restored", || overlay.manager.frames() == vec![(1, resized)]);
    overlay.raise_chrome(1);
    overlay.clear_events();
    let band = (resized.x + resized.w / 4, resized.y - 1);
    drag(band, (band.0 - 60, band.1 + 45));
    let moved = PhysRect::new(resized.x - 60, resized.y + 45, resized.w, resized.h);
    overlay.wait_for("move done", |e| *e == OverlayEvent::FrameRectChanged { id: 1, rect: moved, done: true });
    assert_eq!(overlay.manager.frames(), vec![(1, moved)]);

    // A plain click on a handle is not a resize.
    overlay.clear_events();
    click_at(moved.right(), moved.bottom());
    sleep(Duration::from_millis(150));
    assert!(!overlay.has(|e| matches!(e, OverlayEvent::FrameRectChanged { .. })), "{:?}", overlay.events());
    assert_eq!(unsafe { GetForegroundWindow() }, foreground, "dragging chrome changed the foreground window");
}

// ---------------------------------------------------------------------------------------------
// 6. Click-to-capture
// ---------------------------------------------------------------------------------------------
#[test]
fn t6_click_to_capture_catches_interior_clicks_only_while_on() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let target = Target::open();
    let overlay = Overlay::start(true);
    // Fill opacity 0: the tint must still catch clicks while the mode is on.
    let layout = overlay.frame(1, FrameSpec { fill_opacity: 0.0, ..spec(FRAME) });
    let inside = center(layout.tint);
    let base = target.clicks();

    overlay.manager.set_click_to_capture(true);
    wait_until("tint shown for click capture", || visible(overlay.part(1, FramePart::Tint)));
    click_at(inside.0, inside.1);
    overlay.wait_for("InteriorClicked", |e| *e == OverlayEvent::InteriorClicked { id: 1 });
    sleep(Duration::from_millis(150));
    assert_eq!(target.clicks(), base, "the click must not reach the application while capture is on");

    overlay.manager.set_click_to_capture(false);
    wait_until("tint hidden again", || !visible(overlay.part(1, FramePart::Tint)));
    overlay.clear_events();
    click_at(inside.0, inside.1);
    wait_until("click to pass through again", || target.clicks() == base + 1);
    assert!(!overlay.has(|e| matches!(e, OverlayEvent::InteriorClicked { .. })));
}

// ---------------------------------------------------------------------------------------------
// 7. Five frames, hide / show, clean teardown, idle poll
// ---------------------------------------------------------------------------------------------
#[test]
fn t7_five_frames_hide_show_and_leave_nothing_behind() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let _target = Target::open();
    let overlay = Overlay::start(true);
    assert!(!overlay.manager.poll_active(), "no frames: the overlay thread idles in GetMessage");
    assert!(own_windows_of_class(FRAME_CLASS_NAME).is_empty());

    let palette = [[0x9c, 0xcb, 0xf2], [0x7f, 0xc8, 0xa0], [0xc5, 0xb3, 0xf0], [0xf2, 0xc1, 0x9c], [0xf0, 0xa3, 0xb8]];
    let rect = |i: i32| PhysRect::new(70 + i * 130, 90, 100, 90);
    for i in 0..5 {
        let frame = FrameSpec { color: palette[i as usize], hotkey_hint: format!("Ctrl+Alt+{}", i + 1), ..spec(rect(i)) };
        overlay.frame(i as u8 + 1, frame);
    }
    // Ids outside 1..=5 are refused.
    overlay.manager.create_frame(6, spec(rect(0)));
    overlay.manager.create_frame(0, spec(rect(0)));
    let frames = overlay.manager.frames();
    assert_eq!(frames, (0..5).map(|i| (i as u8 + 1, rect(i))).collect::<Vec<_>>());
    assert_eq!(own_windows_of_class(FRAME_CLASS_NAME).len(), 5 * 16);
    assert!(overlay.manager.poll_active());
    for id in 1..=5 {
        assert!(visible(overlay.part(id, FramePart::Border)));
    }

    // Only the frame under the cursor lights up.
    overlay.raise_chrome(3);
    sleep(Duration::from_millis(100));
    assert!(!visible(overlay.part(1, FramePart::Close)) && !visible(overlay.part(5, FramePart::Close)));

    // Minimize: every window of every frame hides and the poll stops.
    overlay.manager.set_all_visible(false);
    wait_until("all frame windows hidden", || own_windows_of_class(FRAME_CLASS_NAME).iter().all(|h| !visible(*h)));
    assert!(!overlay.manager.poll_active());
    overlay.wait_for("proximity dropped on hide", |e| *e == OverlayEvent::Proximity { id: 3, near: false });
    overlay.manager.set_all_visible(true);
    wait_until("frames back", || (1..=5).all(|id| visible(overlay.part(id, FramePart::Border))));
    assert!(overlay.manager.poll_active());

    // Replacing a frame does not leak its old windows.
    overlay.frame(2, spec(rect(1)));
    assert_eq!(own_windows_of_class(FRAME_CLASS_NAME).len(), 5 * 16);

    overlay.manager.destroy_frame(4);
    assert_eq!(overlay.manager.frames().len(), 4);
    assert!(overlay.manager.frame_hwnds(4).is_empty());
    overlay.manager.destroy_all_frames();
    assert!(overlay.manager.frames().is_empty());
    assert!(own_windows_of_class(FRAME_CLASS_NAME).is_empty(), "frame windows left alive");
    assert!(!overlay.manager.poll_active(), "poll timer must be off with zero frames");

    // Shutdown with live frames also cleans up.
    overlay.frame(1, spec(rect(0)));
    overlay.manager.shutdown();
    assert!(own_windows_of_class(FRAME_CLASS_NAME).is_empty());
    assert!(overlay.manager.frames().is_empty(), "calls after shutdown return instead of hanging");
}

// ---------------------------------------------------------------------------------------------
// 8. Selection overlay
// ---------------------------------------------------------------------------------------------
#[test]
fn t8_selection_rect_drag_escape_and_first_paint_time() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let desktop = virtual_desktop();
    let frozen = Arc::new(grab(desktop));
    let origin = (desktop.x, desktop.y);
    let foreground = unsafe { GetForegroundWindow() };
    let overlay = Overlay::start(true);

    // Drag a rectangle.
    move_to(desktop.x + 300, desktop.y + 260);
    overlay.manager.begin_selection(selection_request(7, SelectionMode::Rect, &frozen, origin));
    let window = selection_ready(&overlay);
    let first_paint = overlay.manager.selection_first_paint().unwrap();
    println!(
        "selection overlay: begin_selection -> first WM_PAINT done in {:.2} ms ({}x{} desktop)",
        first_paint.as_secs_f64() * 1000.0,
        desktop.w,
        desktop.h
    );
    assert!(first_paint < Duration::from_millis(50), "first paint took {first_paint:?}");
    assert_eq!(own_windows_of_class(SELECTION_CLASS_NAME), vec![window]);
    let mut affinity = 0u32;
    unsafe { GetWindowDisplayAffinity(hwnd(window), &mut affinity).unwrap() };
    assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0, "the selection overlay is excluded from capture");
    let took_foreground = unsafe { GetForegroundWindow() } == hwnd(window);
    println!("selection overlay took the foreground: {took_foreground}");

    let (from, to) = ((desktop.x + 200, desktop.y + 180), (desktop.x + 460, desktop.y + 330));
    drag(from, to);
    let expected = PhysRect::new(from.0, from.1, 260, 150);
    let done = overlay.wait_for("SelectionDone", |e| matches!(e, OverlayEvent::SelectionDone { token: 7, .. }));
    assert_eq!(done, OverlayEvent::SelectionDone { token: 7, rect: expected, shape: SelectionShape::Rect });
    wait_until("overlay closed", || own_windows_of_class(SELECTION_CLASS_NAME).is_empty());
    assert_eq!(overlay.manager.selection_hwnd(), None);
    if took_foreground {
        wait_until("foreground restored", || unsafe { GetForegroundWindow() } == foreground);
    }

    // Dragging up and to the left gives the same normalised rect.
    overlay.manager.begin_selection(selection_request(8, SelectionMode::Rect, &frozen, origin));
    selection_ready(&overlay);
    drag(to, from);
    let done = overlay.wait_for("SelectionDone", |e| matches!(e, OverlayEvent::SelectionDone { token: 8, .. }));
    assert_eq!(done, OverlayEvent::SelectionDone { token: 8, rect: expected, shape: SelectionShape::Rect });

    // Esc cancels. The key goes through real input when the overlay owns the keyboard.
    overlay.manager.begin_selection(selection_request(9, SelectionMode::Rect, &frozen, origin));
    let window = selection_ready(&overlay);
    if unsafe { GetForegroundWindow() } == hwnd(window) {
        let key = |flags: KEYBD_EVENT_FLAGS| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_ESCAPE, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        };
        let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
        unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    } else {
        println!("overlay is not foreground here: delivering Esc to it directly");
        unsafe {
            let _ = PostMessageW(Some(hwnd(window)), WM_KEYDOWN, WPARAM(usize::from(VK_ESCAPE.0)), LPARAM(0));
        }
    }
    overlay.wait_for("Esc cancel", |e| *e == OverlayEvent::SelectionCancelled { token: 9 });
    wait_until("overlay closed", || own_windows_of_class(SELECTION_CLASS_NAME).is_empty());

    // Right click cancels.
    overlay.manager.begin_selection(selection_request(10, SelectionMode::Rect, &frozen, origin));
    selection_ready(&overlay);
    move_to(desktop.x + 300, desktop.y + 300);
    mouse(MOUSEEVENTF_RIGHTDOWN);
    mouse(MOUSEEVENTF_RIGHTUP);
    overlay.wait_for("right-click cancel", |e| *e == OverlayEvent::SelectionCancelled { token: 10 });

    // A drag shorter than 3 px cancels.
    overlay.manager.begin_selection(selection_request(11, SelectionMode::Rect, &frozen, origin));
    selection_ready(&overlay);
    drag((desktop.x + 300, desktop.y + 300), (desktop.x + 302, desktop.y + 340));
    overlay.wait_for("tiny drag cancel", |e| *e == OverlayEvent::SelectionCancelled { token: 11 });

    // A second request replaces the first; cancel_selection dismisses the second.
    overlay.manager.begin_selection(selection_request(12, SelectionMode::Rect, &frozen, origin));
    overlay.manager.begin_selection(selection_request(13, SelectionMode::Rect, &frozen, origin));
    overlay.wait_for("first request cancelled", |e| *e == OverlayEvent::SelectionCancelled { token: 12 });
    selection_ready(&overlay);
    assert_eq!(own_windows_of_class(SELECTION_CLASS_NAME).len(), 1);
    overlay.manager.cancel_selection();
    overlay.wait_for("cancel_selection", |e| *e == OverlayEvent::SelectionCancelled { token: 13 });
    wait_until("overlay closed", || own_windows_of_class(SELECTION_CLASS_NAME).is_empty());
    assert!(!overlay.has(|e| matches!(e, OverlayEvent::SelectionDone { token: 9.., .. })), "{:?}", overlay.events());
}

#[test]
fn t8b_selection_freeform_and_window_modes() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let target = Target::open();
    let desktop = virtual_desktop();
    let frozen = Arc::new(grab(desktop));
    let origin = (desktop.x, desktop.y);
    let overlay = Overlay::start(true);

    // Freeform: an L-shaped stroke.
    overlay.manager.begin_selection(selection_request(21, SelectionMode::Freeform, &frozen, origin));
    selection_ready(&overlay);
    let (a, b, c) = ((220, 200), (220, 320), (380, 320));
    move_to(a.0, a.1);
    mouse(MOUSEEVENTF_LEFTDOWN);
    for p in [(220, 240), (220, 280), b, (270, 320), (330, 320), c] {
        move_to(p.0, p.1);
    }
    mouse(MOUSEEVENTF_LEFTUP);
    let done = overlay.wait_for("freeform done", |e| matches!(e, OverlayEvent::SelectionDone { token: 21, .. }));
    let OverlayEvent::SelectionDone { rect, shape: SelectionShape::Freeform(points), .. } = done else {
        panic!("expected a freeform result, got {done:?}");
    };
    assert_eq!(rect, PhysRect::new(a.0, a.1, c.0 - a.0 + 1, b.1 - a.1 + 1), "bounding rect of the path");
    assert_eq!(points.first(), Some(&a));
    assert_eq!(points.last(), Some(&c));
    assert!(points.len() >= 4 && points.contains(&b), "{points:?}");
    assert!(points.iter().all(|p| rect.contains(p.0, p.1)));

    // Window: hovering our target window and clicking picks it with its frame bounds.
    move_to(TARGET.x + 80, TARGET.y + 70);
    overlay.manager.begin_selection(selection_request(22, SelectionMode::Window, &frozen, origin));
    selection_ready(&overlay);
    click_at(TARGET.x + 120, TARGET.y + 110);
    let done = overlay.wait_for("window pick", |e| matches!(e, OverlayEvent::SelectionDone { token: 22, .. }));
    assert_eq!(
        done,
        OverlayEvent::SelectionDone { token: 22, rect: TARGET, shape: SelectionShape::Window(target.hwnd) }
    );
    assert_eq!(target.clicks(), 0, "the click went to the overlay, not the window being picked");

    // An unusable frozen frame cancels instead of showing a broken overlay.
    let broken = Arc::new(Frame { width: 100, height: 100, bgra: vec![0; 16] });
    overlay.manager.begin_selection(selection_request(23, SelectionMode::Rect, &broken, origin));
    overlay.wait_for("broken frame cancel", |e| *e == OverlayEvent::SelectionCancelled { token: 23 });
    assert_eq!(overlay.manager.selection_hwnd(), None);
}

// ---------------------------------------------------------------------------------------------
// Extras: live updates, fullscreen, re-entrant sink
// ---------------------------------------------------------------------------------------------
#[test]
fn t9_update_frame_fullscreen_and_sink_reentrancy() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let _target = Target::open();

    // The sink runs on the overlay thread and calls straight back into the manager.
    let slot: Arc<Mutex<Option<OverlayManager>>> = Arc::new(Mutex::new(None));
    let seen_frames = Arc::new(AtomicIsize::new(-1));
    let (inside, seen) = (slot.clone(), seen_frames.clone());
    let manager = OverlayManager::start(
        OverlayOptions::default(),
        Arc::new(move |event| {
            if let OverlayEvent::CloseClicked { id } = event {
                let manager = inside.lock().unwrap().clone();
                if let Some(manager) = manager {
                    seen.store(manager.frames().len() as isize, Ordering::SeqCst);
                    manager.destroy_frame(id);
                }
            }
        }),
    )
    .unwrap();
    *slot.lock().unwrap() = Some(manager.clone());
    struct Stop(OverlayManager, Arc<Mutex<Option<OverlayManager>>>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.1.lock().unwrap().take();
            self.0.shutdown();
        }
    }
    let _stop = Stop(manager.clone(), slot.clone());

    manager.create_frame(1, spec(FRAME));
    let layout = manager.frame_layout(1).unwrap();

    // Slider ticks: many updates are cheap and the last one wins.
    let started = Instant::now();
    for i in 0..200 {
        let mut s = spec(FRAME);
        s.fill_opacity = 0.30 * (i as f32 / 199.0);
        s.border_opacity = 0.40 + 0.60 * (i as f32 / 199.0);
        manager.update_frame(1, s);
    }
    assert_eq!(manager.frames(), vec![(1, FRAME)]);
    let per_update = started.elapsed() / 200;
    println!("update_frame: {:.3} ms per call (200 opacity ticks, applied)", per_update.as_secs_f64() * 1000.0);
    assert!(per_update < Duration::from_millis(4), "update_frame is too slow for a slider: {per_update:?}");

    // Changing the hint grows the pill; moving the rect moves the windows.
    let moved = PhysRect::new(FRAME.x + 40, FRAME.y + 30, FRAME.w, FRAME.h);
    manager.update_frame(1, FrameSpec { hotkey_hint: "Ctrl+Alt+Shift+1".into(), ..spec(moved) });
    let updated = manager.frame_layout(1).unwrap();
    assert_eq!(updated.tint, moved);
    assert!(updated.pill.h > layout.pill.h);

    // Clicking X from the sink destroys the frame without deadlocking.
    let inside_pt = center(updated.tint);
    move_to(inside_pt.0, inside_pt.1);
    let close = manager.frame_part_hwnd(1, FramePart::Close).unwrap();
    wait_until("chrome visible", || visible(close));
    let x = center(updated.close);
    click_at(x.0, x.1);
    wait_until("frame destroyed from the sink", || manager.frames().is_empty());
    assert_eq!(seen_frames.load(Ordering::SeqCst), 1, "the sink could query the manager inline");
    assert!(own_windows_of_class(FRAME_CLASS_NAME).is_empty());

    // Fullscreen: covers the monitor, X and pill inside, no handles, not movable.
    let monitor = PhysRect::new(0, 0, unsafe { GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN) }, unsafe {
        GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN)
    });
    manager.create_frame(2, FrameSpec { kind: WindowKind::Fullscreen, ..spec(monitor) });
    let full = manager.frame_layout(2).unwrap();
    assert!(full.pill_inside && full.handles.is_empty() && full.band.is_none());
    let close = manager.frame_part_hwnd(2, FramePart::Close).unwrap();
    wait_until("fullscreen chrome visible", || visible(close));
    assert!(visible(manager.frame_part_hwnd(2, FramePart::Pill).unwrap()));
    assert!(!visible(manager.frame_part_hwnd(2, FramePart::Band).unwrap()));
    assert!(Handle::ALL.iter().all(|h| !visible(manager.frame_part_hwnd(2, FramePart::Handle(*h)).unwrap())));
    assert_eq!(monitor.intersect(&full.pill), Some(full.pill));
    manager.destroy_all_frames();
    assert!(manager.frames().is_empty());
}

// ---------------------------------------------------------------------------------------------
// Performance (run with: cargo test --release --test ws2_overlay -- --ignored perf_ --nocapture)
// ---------------------------------------------------------------------------------------------
fn process_cpu() -> Duration {
    use windows::Win32::Foundation::FILETIME;
    let (mut created, mut exited, mut kernel, mut user) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user).unwrap() };
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
}

fn cpu_percent_over(window: Duration) -> f64 {
    let before = process_cpu();
    sleep(window);
    (process_cpu() - before).as_secs_f64() / window.as_secs_f64() * 100.0
}

#[test]
#[ignore]
fn perf_idle_cpu_and_poll_cost() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let overlay = Overlay::start(true);
    sleep(Duration::from_millis(300));

    let idle = cpu_percent_over(Duration::from_secs(3));
    println!("perf: overlay thread with 0 frames: {idle:.3}% of one core over 3 s");
    assert!(idle < 0.5, "idle CPU with zero frames must stay under 0.5%: {idle:.3}%");

    let _target = Target::open();
    move_to(TARGET.right() - 20, TARGET.bottom() - 20);
    for i in 0..5 {
        overlay.frame(i as u8 + 1, spec(PhysRect::new(70 + i * 130, 90, 100, 90)));
    }
    sleep(Duration::from_millis(300));
    let resting = cpu_percent_over(Duration::from_secs(3));
    println!("perf: 5 resting frames, 60 Hz cursor poll: {resting:.3}% of one core over 3 s");
    assert!(resting < 1.5, "the cursor poll must stay cheap: {resting:.3}%");

    for id in 1..=5 {
        overlay.manager.set_indicators(id, FrameIndicators { spinner: true, alert: true, recording: Some((60_000, 60_000)) });
    }
    let animated = cpu_percent_over(Duration::from_secs(3));
    println!("perf: 5 frames each animating spinner + alert + recording: {animated:.3}% of one core over 3 s");
}

#[test]
#[ignore]
fn perf_selection_first_paint() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let desktop = virtual_desktop();
    let frozen = Arc::new(grab(desktop));
    let overlay = Overlay::start(true);
    let mut samples = Vec::new();
    for token in 0..8 {
        overlay.manager.begin_selection(selection_request(token, SelectionMode::Rect, &frozen, (desktop.x, desktop.y)));
        selection_ready(&overlay);
        samples.push(overlay.manager.selection_first_paint().unwrap());
        overlay.manager.cancel_selection();
        overlay.wait_for("cancel", |e| *e == OverlayEvent::SelectionCancelled { token });
    }
    let ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    let worst = ms.iter().cloned().fold(0.0, f64::max);
    let mean = ms.iter().sum::<f64>() / ms.len() as f64;
    println!("perf: begin_selection -> first paint on {}x{}: mean {mean:.2} ms, worst {worst:.2} ms, all {ms:.2?}", desktop.w, desktop.h);
    assert!(worst < 50.0, "first paint must stay well inside the 80 ms budget: {worst:.2} ms");
}

#[test]
#[ignore]
fn perf_live_resize() {
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let _target = Target::open();
    let overlay = Overlay::start(true);
    overlay.frame(1, spec(FRAME));
    // A rect change is the most expensive update: every window moves and two regions change.
    let started = Instant::now();
    let rounds = 300;
    for i in 0..rounds {
        let grow = (i % 60) * 4;
        overlay.manager.update_frame(1, spec(PhysRect::new(FRAME.x, FRAME.y, FRAME.w + grow, FRAME.h + grow)));
    }
    let _ = overlay.manager.frames();
    let per = started.elapsed().as_secs_f64() * 1000.0 / f64::from(rounds);
    println!("perf: resize step (16 windows, 2 regions): {per:.3} ms each over {rounds} steps");
    assert!(per < 4.0, "a resize step must fit well inside a 16 ms frame: {per:.3} ms");
}

// ---------------------------------------------------------------------------------------------
// Visual check (run with WS2_SNAPSHOT_DIR=<folder> and `-- --ignored visual_`): saves PNGs of
// the real windows, with capture exclusion off, for a human to look at.
// ---------------------------------------------------------------------------------------------
fn save_png(frame: &Frame, path: &std::path::Path) {
    let mut rgba = frame.bgra.clone();
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    image::RgbaImage::from_raw(frame.width, frame.height, rgba).expect("image buffer").save(path).expect("save png");
    println!("saved {}", path.display());
}

#[test]
#[ignore]
fn visual_snapshots() {
    let Some(dir) = std::env::var_os("WS2_SNAPSHOT_DIR").map(std::path::PathBuf::from) else {
        println!("WS2_SNAPSHOT_DIR is not set: nothing to do");
        return;
    };
    let _desktop = common::desktop_lock();
    let _restore = DesktopState::save();
    let _target = Target::open();
    let overlay = Overlay::start(false);
    let shot_area = PhysRect::new(TARGET.x, TARGET.y, TARGET.w, TARGET.h);

    // Resting.
    move_to(TARGET.right() - 20, TARGET.bottom() - 20);
    overlay.frame(1, spec(FRAME));
    overlay.frame(2, FrameSpec { color: [0xf2, 0xc1, 0x9c], hotkey_hint: "Ctrl+Alt+Shift+2".into(), ..spec(PhysRect::new(540, 380, 180, 150)) });
    sleep(Duration::from_millis(300));
    save_png(&grab(shot_area), &dir.join("1_resting.png"));

    // Proximity chrome with every indicator on, hovering the camera button.
    overlay.manager.set_indicators(1, FrameIndicators { spinner: true, alert: true, recording: Some((7000, 15000)) });
    let layout = overlay.raise_chrome(1);
    let camera = center(layout.pill_parts.camera);
    move_to(layout.pill.x + camera.0, layout.pill.y + camera.1);
    sleep(Duration::from_millis(300));
    save_png(&grab(shot_area), &dir.join("2_chrome_indicators_hover_camera.png"));

    // Second frame's chrome (four-line hint), hovering X.
    let layout2 = overlay.raise_chrome(2);
    let x = center(layout2.close);
    move_to(x.0, x.1);
    sleep(Duration::from_millis(300));
    save_png(&grab(shot_area), &dir.join("3_second_frame_hover_close.png"));
    overlay.manager.destroy_all_frames();
    sleep(Duration::from_millis(200));

    // Selection overlay mid-drag.
    let desktop = virtual_desktop();
    let frozen = Arc::new(grab(desktop));
    overlay.manager.begin_selection(selection_request(1, SelectionMode::Rect, &frozen, (desktop.x, desktop.y)));
    selection_ready(&overlay);
    move_to(200, 180);
    mouse(MOUSEEVENTF_LEFTDOWN);
    move_to(330, 260);
    move_to(520, 400);
    sleep(Duration::from_millis(300));
    save_png(&grab(shot_area), &dir.join("4_selection_mid_drag.png"));
    mouse(MOUSEEVENTF_LEFTUP);
    overlay.wait_for("SelectionDone", |e| matches!(e, OverlayEvent::SelectionDone { .. }));
}
