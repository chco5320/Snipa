//! The drag-select / freeze overlay (PRD §5.1, §8.1): one borderless top-most window over the
//! whole virtual desktop showing the frozen screenshot dimmed, with the selection undimmed.
//!
//! Speed matters here (PRD §11.1: frozen overlay visible in < 80 ms): the screenshot is dimmed
//! once, straight into a DIB section, and painted with a single `BitBlt`. While dragging, only
//! the pixels that changed between the previous and the new selection are touched.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{BeginPaint, BitBlt, EndPaint, InvalidateRect, PAINTSTRUCT, SRCCOPY};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows, GetForegroundWindow,
    GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, KillTimer, SetForegroundWindow, SetTimer, SetWindowDisplayAffinity, ShowWindow, GWL_EXSTYLE,
    SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT,
    WM_RBUTTONDOWN, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::imaging::Frame;
use crate::ipc::PhysRect;

use super::layout::{path_bounds, rect_diff, selection_rect};
use super::win::{self, Canvas};
use super::{
    render, with_state, After, OverlayEvent, SelectionMode, SelectionRequest, SelectionShape, State,
    SELECTION_INTERVAL_MS, TIMER_SELECTION,
};

/// Darken one BGRA pixel (and its neighbour) to 56% brightness: about 45% black over it.
#[inline]
fn dim_pair(p: u64) -> u64 {
    ((p >> 1) & 0x7f7f_7f7f_7f7f_7f7f) + ((p >> 4) & 0x0f0f_0f0f_0f0f_0f0f)
}

fn dim_slice(src: &[u8], dst: &mut [u8]) {
    let mut src_pairs = src.chunks_exact(8);
    let mut dst_pairs = dst.chunks_exact_mut(8);
    for (s, d) in (&mut src_pairs).zip(&mut dst_pairs) {
        let p = u64::from_ne_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
        d.copy_from_slice(&dim_pair(p).to_ne_bytes());
    }
    for (s, d) in src_pairs.remainder().iter().zip(dst_pairs.into_remainder()) {
        *d = (s >> 1) + (s >> 4);
    }
}

/// Dim a whole screenshot into `dst`, split across a few threads for large desktops.
fn dim_all(src: &[u8], dst: &mut [u8]) {
    let len = src.len().min(dst.len());
    let (src, dst) = (&src[..len], &mut dst[..len]);
    let threads = if len >= 4 << 20 { std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) } else { 1 };
    if threads <= 1 {
        dim_slice(src, dst);
        return;
    }
    // Chunks stay multiples of 8 bytes so pixel pairs never straddle a boundary.
    let chunk = (len / threads / 8 + 1) * 8;
    std::thread::scope(|scope| {
        for (s, d) in src.chunks(chunk).zip(dst.chunks_mut(chunk)) {
            scope.spawn(move || dim_slice(s, d));
        }
    });
}

/// First window (top of the z-order first) whose rectangle contains the point.
fn pick_window(windows: &[(isize, PhysRect)], point: (i32, i32)) -> Option<usize> {
    windows.iter().position(|(_, rect)| rect.contains(point.0, point.1))
}

/// Visible, non-cloaked, non-minimised top-level windows in z-order with their visible frame
/// bounds (screen px). Snipa's own capture-excluded windows are skipped: they are not in the
/// frozen screenshot, so highlighting them would show whatever lies beneath.
fn enumerate_windows() -> Vec<(isize, PhysRect)> {
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = &mut *(lparam.0 as *mut Vec<(isize, PhysRect)>);
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut cloaked = 0u32;
        let cloak_ptr = (&mut cloaked as *mut u32).cast();
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, cloak_ptr, 4).is_ok() && cloaked != 0 {
            return BOOL(1);
        }
        if GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & WS_EX_TRANSPARENT.0 as isize != 0 {
            return BOOL(1);
        }
        let mut affinity = 0u32;
        if GetWindowDisplayAffinity(hwnd, &mut affinity).is_ok() && affinity == WDA_EXCLUDEFROMCAPTURE.0 {
            return BOOL(1);
        }
        let mut bounds = RECT::default();
        let size = std::mem::size_of::<RECT>() as u32;
        let bounds_ptr = (&mut bounds as *mut RECT).cast();
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, bounds_ptr, size).is_err()
            && GetWindowRect(hwnd, &mut bounds).is_err()
        {
            return BOOL(1);
        }
        let rect = win::from_rect(bounds);
        if !rect.is_empty() {
            list.push((hwnd.0 as isize, rect));
        }
        BOOL(1)
    }
    let mut list: Vec<(isize, PhysRect)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(visit), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

/// Make `hwnd` the foreground window so it receives Esc. A background process is normally
/// refused; joining the foreground thread's input queue for a moment gets around that.
unsafe fn take_foreground(hwnd: HWND) -> bool {
    let _ = SetForegroundWindow(hwnd);
    let foreground = GetForegroundWindow();
    if foreground == hwnd {
        return true;
    }
    let ours = GetCurrentThreadId();
    let theirs = GetWindowThreadProcessId(foreground, None);
    if theirs != 0 && theirs != ours && AttachThreadInput(ours, theirs, true).as_bool() {
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = AttachThreadInput(ours, theirs, false);
    }
    GetForegroundWindow() == hwnd
}

/// An open selection overlay. All coordinates below are local to the overlay window (pixel
/// (0,0) of the frozen screenshot); `origin` converts them back to virtual-desktop px.
pub struct Selection {
    token: u64,
    mode: SelectionMode,
    frozen: Arc<Frame>,
    origin: (i32, i32),
    accent: [u8; 3],
    hwnd: HWND,
    canvas: Canvas,
    previous_foreground: HWND,
    requested: Instant,
    painted: bool,
    /// Where the left button went down.
    anchor: Option<(i32, i32)>,
    /// The undimmed rectangle currently drawn on the canvas.
    highlight: Option<PhysRect>,
    /// The size label currently drawn on the canvas.
    label: Option<PhysRect>,
    path: Vec<(i32, i32)>,
    /// Pickable windows in z-order (Window mode), local coordinates.
    windows: Vec<(isize, PhysRect)>,
    hovered: Option<usize>,
}

impl Selection {
    fn bounds(&self) -> PhysRect {
        PhysRect::new(0, 0, self.canvas.width, self.canvas.height)
    }

    fn row_range(&self, rect: PhysRect, y: i32) -> std::ops::Range<usize> {
        let start = (y as usize * self.canvas.width as usize + rect.x as usize) * 4;
        start..start + rect.w as usize * 4
    }

    /// Put the dimmed screenshot back in `rect`.
    fn restore_dim(&mut self, rect: PhysRect) {
        let Some(rect) = rect.intersect(&self.bounds()) else { return };
        let frozen = self.frozen.clone();
        for y in rect.y..rect.bottom() {
            let range = self.row_range(rect, y);
            dim_slice(&frozen.bgra[range.clone()], &mut self.canvas.pixels()[range]);
        }
    }

    /// Show the original screenshot pixels in `rect`.
    fn copy_bright(&mut self, rect: PhysRect) {
        let Some(rect) = rect.intersect(&self.bounds()) else { return };
        let frozen = self.frozen.clone();
        for y in rect.y..rect.bottom() {
            let range = self.row_range(rect, y);
            self.canvas.pixels()[range.clone()].copy_from_slice(&frozen.bgra[range]);
        }
    }

    fn fill(&mut self, rect: PhysRect, rgb: [u8; 3]) {
        let Some(rect) = rect.intersect(&self.bounds()) else { return };
        let pixel = [rgb[2], rgb[1], rgb[0], 255];
        for y in rect.y..rect.bottom() {
            let range = self.row_range(rect, y);
            for px in self.canvas.pixels()[range].chunks_exact_mut(4) {
                px.copy_from_slice(&pixel);
            }
        }
    }

    /// 1 px accent outline just outside `rect`, so every selected pixel stays visible.
    fn outline(&mut self, rect: PhysRect) {
        let o = rect.inflate(1);
        let accent = self.accent;
        self.fill(PhysRect::new(o.x, o.y, o.w, 1), accent);
        self.fill(PhysRect::new(o.x, o.bottom() - 1, o.w, 1), accent);
        self.fill(PhysRect::new(o.x, o.y, 1, o.h), accent);
        self.fill(PhysRect::new(o.right() - 1, o.y, 1, o.h), accent);
    }

    /// Source-over a premultiplied RGBA pixmap at `(x, y)`.
    fn blend(&mut self, pixmap: &tiny_skia::Pixmap, x: i32, y: i32) {
        let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
        let bounds = self.bounds();
        let width = self.canvas.width;
        let src = pixmap.data();
        let dst = self.canvas.pixels();
        for row in 0..ph {
            let ty = y + row;
            if ty < bounds.y || ty >= bounds.bottom() {
                continue;
            }
            for col in 0..pw {
                let tx = x + col;
                if tx < bounds.x || tx >= bounds.right() {
                    continue;
                }
                let s = &src[((row * pw + col) * 4) as usize..][..4];
                let a = u32::from(s[3]);
                if a == 0 {
                    continue;
                }
                let d = &mut dst[((ty * width + tx) * 4) as usize..][..4];
                // Pixmap is RGBA, the canvas BGRA.
                d[0] = (u32::from(s[2]) + u32::from(d[0]) * (255 - a) / 255) as u8;
                d[1] = (u32::from(s[1]) + u32::from(d[1]) * (255 - a) / 255) as u8;
                d[2] = (u32::from(s[0]) + u32::from(d[2]) * (255 - a) / 255) as u8;
            }
        }
    }

    fn invalidate(&self, rect: PhysRect) {
        if let Some(rect) = rect.intersect(&self.bounds()) {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), Some(&win::to_rect(rect)), false);
            }
        }
    }

    /// Change the undimmed rectangle, repainting only the difference to the previous one, and
    /// draw the `W x H` label next to it.
    fn set_highlight(&mut self, new: Option<PhysRect>, fonts: &render::Fonts) {
        let new = new.and_then(|r| r.intersect(&self.bounds()));
        let old = self.highlight;
        if new == old {
            return;
        }
        let old_painted = old.map(|r| r.inflate(1)).unwrap_or_default();
        let bright = new.unwrap_or_default();

        // 1. Dim what is no longer selected (including the old outline).
        for piece in rect_diff(old_painted, bright) {
            self.restore_dim(piece);
            self.invalidate(piece);
        }
        // 2. Undim what is newly selected.
        for piece in rect_diff(bright, old.unwrap_or_default()) {
            self.copy_bright(piece);
            self.invalidate(piece);
        }
        // 3. Erase the old label back to whatever belongs under it.
        if let Some(label) = self.label.take() {
            self.restore_dim(label);
            if let Some(overlap) = label.intersect(&bright) {
                self.copy_bright(overlap);
            }
            self.invalidate(label);
        }
        self.highlight = new;
        let Some(rect) = new else { return };

        // 4. Outline, then the label on top.
        self.outline(rect);
        self.invalidate(rect.inflate(1));
        if fonts.has_text() {
            let centre = (self.origin.0 + rect.x + rect.w / 2, self.origin.1 + rect.y + rect.h / 2);
            let (_, dpi) = win::monitor_at(centre);
            let pixmap = render::size_label(&format!("{} × {}", rect.w, rect.h), dpi, fonts);
            let (lw, lh) = (pixmap.width() as i32, pixmap.height() as i32);
            let gap = super::layout::scale_px(6, dpi);
            // Above the top-left corner when there is room, otherwise just inside it.
            let y = if rect.y - gap - lh >= 0 { rect.y - gap - lh } else { rect.y + gap };
            let x = rect.x.min(self.canvas.width - lw).max(0);
            self.blend(&pixmap, x, y);
            let label = PhysRect::new(x, y, lw, lh);
            self.invalidate(label);
            self.label = Some(label);
        }
    }

    /// Draw one segment of the freeform path, 2 px wide.
    fn draw_segment(&mut self, from: (i32, i32), to: (i32, i32)) {
        let accent = self.accent;
        let (mut x, mut y) = from;
        let (dx, dy) = ((to.0 - x).abs(), -(to.1 - y).abs());
        let (sx, sy) = (if x < to.0 { 1 } else { -1 }, if y < to.1 { 1 } else { -1 });
        let mut err = dx + dy;
        loop {
            self.fill(PhysRect::new(x, y, 2, 2), accent);
            if (x, y) == to {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
        self.invalidate(PhysRect::from_ltrb(from.0, from.1, to.0, to.1).inflate(3));
    }

    /// Destroy the overlay window and hand the keyboard back to whoever had it, unless the
    /// user (or a newer selection overlay) already moved on to something else.
    pub(super) fn close(self) {
        unsafe {
            let was_foreground = GetForegroundWindow() == self.hwnd;
            let _ = DestroyWindow(self.hwnd);
            let previous = self.previous_foreground;
            if was_foreground && !previous.is_invalid() && IsWindow(Some(previous)).as_bool() {
                let _ = SetForegroundWindow(previous);
            }
        }
    }

    fn to_screen(&self, rect: PhysRect) -> PhysRect {
        PhysRect::new(rect.x + self.origin.0, rect.y + self.origin.1, rect.w, rect.h)
    }
}

impl State {
    pub(super) fn begin_selection(&mut self, request: SelectionRequest, requested: Instant) {
        // A second request replaces the first, which reports as cancelled. The window that had
        // the keyboard before the first overlay is still the one to give it back to.
        let inherited = self.selection.as_ref().map(|s| s.previous_foreground);
        self.end_selection(None);

        let frozen = request.frozen.clone();
        let (width, height) = (frozen.width as i32, frozen.height as i32);
        let expected = frozen.width as usize * frozen.height as usize * 4;
        let canvas = if width > 0 && height > 0 && frozen.bgra.len() == expected { Canvas::new(width, height) } else { None };
        let Some(mut canvas) = canvas else {
            tracing::error!("begin_selection: unusable frozen frame {frozen:?}");
            self.emit(OverlayEvent::SelectionCancelled { token: request.token });
            return;
        };
        dim_all(&frozen.bgra, canvas.pixels());

        // The z-order has to be read before our own window joins it.
        let windows: Vec<(isize, PhysRect)> = if request.mode == SelectionMode::Window {
            let bounds = PhysRect::new(0, 0, width, height);
            enumerate_windows()
                .into_iter()
                .filter_map(|(hwnd, rect)| {
                    let local = PhysRect::new(rect.x - request.origin.0, rect.y - request.origin.1, rect.w, rect.h);
                    local.intersect(&bounds).map(|clipped| (hwnd, clipped))
                })
                .collect()
        } else {
            Vec::new()
        };

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                win::SELECTION_CLASS,
                windows::core::w!("Snipa selection"),
                WS_POPUP,
                request.origin.0,
                request.origin.1,
                width,
                height,
                None,
                None,
                Some(win::instance()),
                None,
            )
        };
        let hwnd = match hwnd {
            Ok(hwnd) => hwnd,
            Err(err) => {
                tracing::error!("begin_selection: could not create the overlay window: {err}");
                self.emit(OverlayEvent::SelectionCancelled { token: request.token });
                return;
            }
        };

        let mut selection = Selection {
            token: request.token,
            mode: request.mode,
            frozen,
            origin: request.origin,
            accent: request.accent,
            hwnd,
            canvas,
            previous_foreground: inherited.unwrap_or_else(|| unsafe { GetForegroundWindow() }),
            requested,
            painted: false,
            anchor: None,
            highlight: None,
            label: None,
            path: Vec::new(),
            windows,
            hovered: None,
        };
        if selection.mode == SelectionMode::Window {
            // Highlight the window already under the cursor in the very first frame.
            if let Some((x, y)) = win::cursor_pos() {
                let local = (x - selection.origin.0, y - selection.origin.1);
                selection.hovered = pick_window(&selection.windows, local);
                let rect = selection.hovered.map(|i| selection.windows[i].1);
                selection.set_highlight(rect, &self.fonts);
            }
        }

        unsafe {
            if self.options.exclude_from_capture {
                if let Err(err) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                    tracing::warn!("SetWindowDisplayAffinity failed for the selection overlay: {err}");
                }
            }
            // Picture first, keyboard second: taking the foreground can stall on whatever
            // application owns it, and the frozen screen must not wait for that.
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // Safety net for Esc when the foreground is refused. Reading the key state does not
            // intercept it: other applications still receive the key.
            SetTimer(Some(self.control), TIMER_SELECTION, SELECTION_INTERVAL_MS, None);
        }
        self.shared.selection_hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
        self.selection = Some(selection);
        // Paint right away instead of waiting for the queue to go idle, then ask for the keyboard.
        self.after.push(After::Paint(hwnd));
        self.after.push(After::Activate(hwnd));
    }

    /// Give the open selection overlay the keyboard so Esc reaches it.
    pub(super) fn activate_selection(&mut self, hwnd: HWND) {
        if self.selection.as_ref().is_some_and(|s| s.hwnd == hwnd) && !unsafe { take_foreground(hwnd) } {
            tracing::debug!("selection overlay could not take the foreground; Esc is polled instead");
        }
    }

    /// Close the overlay. `Some` reports `SelectionDone`, `None` reports `SelectionCancelled`.
    pub(super) fn end_selection(&mut self, result: Option<(PhysRect, SelectionShape)>) {
        let Some(selection) = self.selection.take() else { return };
        self.shared.selection_hwnd.store(0, Ordering::SeqCst);
        unsafe {
            let _ = KillTimer(Some(self.control), TIMER_SELECTION);
        }
        let token = selection.token;
        self.emit(match result {
            Some((rect, shape)) => OverlayEvent::SelectionDone { token, rect, shape },
            None => OverlayEvent::SelectionCancelled { token },
        });
        // Destroying the window and handing the keyboard back can take tens of milliseconds
        // when the machine is busy; the result must not wait for that, so it happens after
        // the event is delivered.
        self.after.push(After::CloseSelection(Box::new(selection)));
    }

    pub(super) fn selection_tick(&mut self) {
        if self.selection.is_none() {
            unsafe {
                let _ = KillTimer(Some(self.control), TIMER_SELECTION);
            }
            return;
        }
        if unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) } as u16 & 0x8000 != 0 {
            self.end_selection(None);
        }
    }

    fn paint_selection(&mut self, hwnd: HWND) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(selection) = self.selection.as_mut().filter(|s| s.hwnd == hwnd) {
                let r = ps.rcPaint;
                let _ = BitBlt(hdc, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(selection.canvas.dc), r.left, r.top, SRCCOPY);
                if !selection.painted {
                    selection.painted = true;
                    let micros = selection.requested.elapsed().as_micros().min(u128::from(u64::MAX - 1)) as u64;
                    self.shared.first_paint_micros.store(micros + 1, Ordering::SeqCst);
                }
            }
            let _ = EndPaint(hwnd, &ps);
        }
    }

    fn on_selection_mouse(&mut self, hwnd: HWND, msg: u32, point: (i32, i32)) {
        let State { selection, fonts, .. } = self;
        let Some(sel) = selection.as_mut().filter(|s| s.hwnd == hwnd) else { return };
        let bounds = sel.bounds();
        let point = (point.0.clamp(0, bounds.w - 1), point.1.clamp(0, bounds.h - 1));
        match msg {
            WM_LBUTTONDOWN => {
                sel.anchor = Some(point);
                unsafe { SetCapture(hwnd) };
                if sel.mode == SelectionMode::Freeform {
                    sel.path = vec![point];
                }
            }
            WM_MOUSEMOVE => match sel.mode {
                SelectionMode::Rect => {
                    if let Some(anchor) = sel.anchor {
                        let rect = PhysRect::from_ltrb(anchor.0, anchor.1, point.0, point.1);
                        sel.set_highlight((!rect.is_empty()).then_some(rect), fonts);
                    }
                }
                SelectionMode::Freeform => {
                    if sel.anchor.is_some() {
                        if let Some(&last) = sel.path.last() {
                            if (last.0 - point.0).abs() + (last.1 - point.1).abs() >= 2 {
                                sel.draw_segment(last, point);
                                sel.path.push(point);
                            }
                        }
                    }
                }
                SelectionMode::Window => {
                    let hovered = pick_window(&sel.windows, point);
                    if hovered != sel.hovered {
                        sel.hovered = hovered;
                        let rect = hovered.map(|i| sel.windows[i].1);
                        sel.set_highlight(rect, fonts);
                    }
                }
            },
            WM_LBUTTONUP => {
                let Some(anchor) = sel.anchor.take() else { return };
                unsafe {
                    let _ = ReleaseCapture();
                }
                let result = match sel.mode {
                    SelectionMode::Rect => {
                        selection_rect(anchor, point, bounds).map(|r| (sel.to_screen(r), SelectionShape::Rect))
                    }
                    SelectionMode::Freeform => path_bounds(&sel.path, bounds).map(|r| {
                        let origin = sel.origin;
                        let points = sel.path.iter().map(|p| (p.0 + origin.0, p.1 + origin.1)).collect();
                        (sel.to_screen(r), SelectionShape::Freeform(points))
                    }),
                    SelectionMode::Window => pick_window(&sel.windows, point).map(|i| {
                        let (window, rect) = sel.windows[i];
                        (sel.to_screen(rect), SelectionShape::Window(window))
                    }),
                };
                self.end_selection(result);
            }
            WM_RBUTTONDOWN => self.end_selection(None),
            _ => {}
        }
    }
}

/// Window procedure of the selection overlay.
pub unsafe extern "system" fn selection_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // The whole client area is repainted from the canvas; erasing would only flicker.
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => match with_state(|state| state.paint_selection(hwnd)) {
            Some(()) => LRESULT(0),
            // State busy: let the default handler validate the window.
            None => DefWindowProcW(hwnd, msg, wparam, lparam),
        },
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE | WM_RBUTTONDOWN => {
            let point = (i32::from(lparam.0 as u16 as i16), i32::from((lparam.0 >> 16) as u16 as i16));
            with_state(|state| state.on_selection_mouse(hwnd, msg, point));
            LRESULT(0)
        }
        WM_KEYDOWN if wparam.0 == usize::from(VK_ESCAPE.0) => {
            with_state(|state| state.end_selection(None));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimming_is_about_45_percent_black() {
        let white = dim_pair(u64::MAX).to_ne_bytes();
        assert!(white.iter().all(|b| *b == 142), "{white:?}");
        assert_eq!(dim_pair(0), 0);
        for v in [1u8, 16, 100, 200, 255] {
            let out = dim_pair(u64::from_ne_bytes([v; 8])).to_ne_bytes()[0];
            let ideal = f32::from(v) * 0.55;
            assert!((f32::from(out) - ideal).abs() <= 4.0, "{v} -> {out}");
        }
    }

    #[test]
    fn dim_slice_handles_odd_pixel_counts_and_channel_isolation() {
        // Three pixels: one pair plus a remainder pixel.
        let src = [255u8, 0, 255, 0, 0, 255, 0, 255, 80, 160, 240, 255];
        let mut dst = [9u8; 12];
        dim_slice(&src, &mut dst);
        assert_eq!(dst, [142, 0, 142, 0, 0, 142, 0, 142, 45, 90, 135, 142]);
    }

    #[test]
    fn dim_all_matches_single_threaded_dimming() {
        // Large enough to take the threaded path, with a length that is not a multiple of 8.
        let len = (4 << 20) + 4;
        let src: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
        let mut threaded = vec![0u8; len];
        let mut single = vec![0u8; len];
        dim_all(&src, &mut threaded);
        dim_slice(&src, &mut single);
        assert!(threaded == single);
    }

    #[test]
    fn window_picking_follows_z_order() {
        let windows =
            vec![(11, PhysRect::new(100, 100, 200, 200)), (22, PhysRect::new(0, 0, 500, 500)), (33, PhysRect::new(0, 0, 1920, 1200))];
        assert_eq!(pick_window(&windows, (150, 150)), Some(0), "topmost window wins");
        assert_eq!(pick_window(&windows, (50, 50)), Some(1));
        assert_eq!(pick_window(&windows, (1000, 900)), Some(2));
        assert_eq!(pick_window(&windows, (5000, 5000)), None);
        assert_eq!(pick_window(&[], (1, 1)), None);
    }
}
