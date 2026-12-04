//! Helpers shared by the WS-1 desktop tests: a plain top-most popup window with a known colour.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Once;
use std::thread::JoinHandle;
use std::time::Duration;

use snipa_lib::imaging::Frame;
use snipa_lib::ipc::PhysRect;
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, COLORREF, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, UpdateWindow, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject, INFINITE};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, SendMessageW, SetWindowDisplayAffinity, ShowWindow, TranslateMessage, MSG,
    SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_PAINT,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

/// Blue, green, red.
pub type Bgr = [u8; 3];

/// Exclusive use of the physical desktop across every Snipa test process, held for a whole test.
///
/// This takes the same named mutex (`Local\SnipaDesktopTestLock`) as `tests/common/mod.rs`, so
/// it excludes other workstreams' desktop tests exactly like `common::desktop_lock()` does.
pub struct DesktopLock(HANDLE);

pub fn desktop_lock() -> DesktopLock {
    unsafe {
        let handle = CreateMutexW(None, false, w!(r"Local\SnipaDesktopTestLock")).expect("create desktop test mutex");
        // WAIT_ABANDONED also grants ownership; either way the mutex is held now.
        WaitForSingleObject(handle, INFINITE);
        DesktopLock(handle)
    }
}

impl Drop for DesktopLock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

const NO_BAND: u32 = u32::MAX;
const WM_REPAINT: u32 = WM_APP + 1;
const WM_SET_AFFINITY: u32 = WM_APP + 2;

// Desktop tests hold the cross-process desktop lock, so only one test window exists at a time and
// its colours can live in statics that the window procedure reads.
static BODY: AtomicU32 = AtomicU32::new(0);
static BAND: AtomicU32 = AtomicU32::new(NO_BAND);

/// Test binaries have no manifest: opt in to physical pixels once, as the app's manifest does.
pub fn init_dpi() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        // Fails with "access denied" when awareness was already set, which is fine.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

/// Time for the compositor to put a repaint on screen (several refresh intervals).
pub fn settle() {
    std::thread::sleep(Duration::from_millis(300));
}

fn colorref(bgr: Bgr) -> u32 {
    (bgr[0] as u32) << 16 | (bgr[1] as u32) << 8 | bgr[2] as u32
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let body = CreateSolidBrush(COLORREF(BODY.load(Ordering::SeqCst)));
                FillRect(dc, &client, body);
                let _ = DeleteObject(body.into());
                let band = BAND.load(Ordering::SeqCst);
                if band != NO_BAND {
                    let top = RECT { bottom: client.bottom / 4, ..client };
                    let brush = CreateSolidBrush(COLORREF(band));
                    FillRect(dc, &top, brush);
                    let _ = DeleteObject(brush.into());
                }
                let _ = EndPaint(hwnd, &paint);
                LRESULT(0)
            }
            WM_REPAINT => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                let _ = UpdateWindow(hwnd);
                LRESULT(0)
            }
            WM_SET_AFFINITY => {
                let affinity = if wparam.0 != 0 { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
                LRESULT(SetWindowDisplayAffinity(hwnd, affinity).is_ok() as isize)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// A border-less, top-most, never-activated popup painted in one colour, optionally with a
/// second colour across its top quarter. Destroyed on drop, even when the test panics.
pub struct TestWindow {
    hwnd: isize,
    pub rect: PhysRect,
    thread: Option<JoinHandle<()>>,
}

impl TestWindow {
    pub fn open(rect: PhysRect, body: Bgr) -> Self {
        init_dpi();
        BODY.store(colorref(body), Ordering::SeqCst);
        BAND.store(NO_BAND, Ordering::SeqCst);
        let (ready_tx, ready_rx) = mpsc::channel::<isize>();
        let thread = std::thread::spawn(move || unsafe {
            let instance = GetModuleHandleW(None).expect("module handle");
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance.into(),
                lpszClassName: w!("SnipaWs1TestWindow"),
                ..Default::default()
            };
            // Registering twice in one process fails harmlessly; the class is reused.
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("SnipaWs1TestWindow"),
                w!("Snipa WS-1 test"),
                WS_POPUP,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .expect("create test window");
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(hwnd);
            ready_tx.send(hwnd.0 as isize).expect("report window handle");
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        let hwnd = ready_rx.recv_timeout(Duration::from_secs(10)).expect("test window did not open");
        let window = Self { hwnd, rect, thread: Some(thread) };
        settle();
        window
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut core::ffi::c_void)
    }

    /// Repaint with new colours and wait until they are on screen.
    pub fn paint(&self, body: Bgr, band: Option<Bgr>) {
        self.paint_now(body, band);
        settle();
    }

    /// Repaint with new colours without waiting for the compositor.
    pub fn paint_now(&self, body: Bgr, band: Option<Bgr>) {
        BODY.store(colorref(body), Ordering::SeqCst);
        BAND.store(band.map_or(NO_BAND, colorref), Ordering::SeqCst);
        unsafe { SendMessageW(self.hwnd(), WM_REPAINT, None, None) };
    }

    /// Toggle `WDA_EXCLUDEFROMCAPTURE`; returns whether Windows accepted it.
    pub fn set_excluded_from_capture(&self, excluded: bool) -> bool {
        let accepted = unsafe { SendMessageW(self.hwnd(), WM_SET_AFFINITY, Some(WPARAM(excluded as usize)), None) };
        settle();
        accepted.0 != 0
    }
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn close_to(pixel: [u8; 4], bgr: Bgr, tolerance: u8) -> bool {
    (0..3).all(|c| pixel[c].abs_diff(bgr[c]) <= tolerance)
}

/// Share of the pixels in `area` (frame coordinates) that match `bgr` within `tolerance`.
pub fn fraction_matching(frame: &Frame, area: PhysRect, bgr: Bgr, tolerance: u8) -> f64 {
    let mut matching = 0u64;
    let mut total = 0u64;
    for y in area.y.max(0)..area.bottom().min(frame.height as i32) {
        for x in area.x.max(0)..area.right().min(frame.width as i32) {
            total += 1;
            matching += close_to(frame.pixel(x as u32, y as u32), bgr, tolerance) as u64;
        }
    }
    if total == 0 {
        0.0
    } else {
        matching as f64 / total as f64
    }
}

pub fn assert_opaque(frame: &Frame) {
    assert!(frame.bgra.chunks_exact(4).all(|px| px[3] == 255), "every captured pixel must have alpha 255");
}
