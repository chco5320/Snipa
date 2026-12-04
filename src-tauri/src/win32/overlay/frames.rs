//! AI Window frames: the native windows of each frame, how they follow the layout, the 60 Hz
//! proximity / animation tick and mouse interaction (resize, move, button clicks).
//!
//! One frame is sixteen small top-level windows of one class:
//!
//! | Piece | Painting | Input |
//! |---|---|---|
//! | tint | solid colour, uniform alpha | `WS_EX_TRANSPARENT` (dropped in click-to-capture) |
//! | border | solid colour, uniform alpha, hollow region | `WS_EX_TRANSPARENT` |
//! | grab band | alpha 1, hollow region | drag to move |
//! | 8 handles, `X`, pill, spinner, alert, recording pill | per-pixel alpha sprites | interactive |
//!
//! Small sprites keep resizing and animation cheap (a full-frame per-pixel bitmap would be
//! megabytes per repaint) and leave the interior truly click-through for other processes.

use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, UpdateWindow,
    PAINTSTRUCT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, CreateWindowExW, DefWindowProcW, DeferWindowPos, DestroyWindow, EndDeferWindowPos,
    GetClientRect, GetWindowLongPtrW, LoadCursorW, SetCursor, SetLayeredWindowAttributes, SetWindowDisplayAffinity,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, IDC_ARROW, IDC_HAND, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, LWA_ALPHA, MA_NOACTIVATE, SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE,
    WINDOW_LONG_PTR_INDEX, WM_CAPTURECHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::ipc::{PhysRect, WindowKind};

use super::layout::{
    border_alpha, chrome_layout, countdown_text, fill_alpha, is_near, min_frame_size, mix_rgb, move_rect,
    part_visibility, resize_rect, ChromeLayout, Handle, Ring, Zone,
};
use super::{render, win, with_state, FrameIndicators, FramePart, FrameSpec, OverlayEvent, State, MAX_FRAMES};

/// Per-window data: slot 0 holds the packed frame id + role, slot 1 the paint colour.
pub const PART_EXTRA_BYTES: i32 = 2 * std::mem::size_of::<isize>() as i32;
const SLOT_TAG: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(0);
const SLOT_COLOR: WINDOW_LONG_PTR_INDEX = WINDOW_LONG_PTR_INDEX(std::mem::size_of::<isize>() as i32);

/// Frame rects follow the mouse at most this often; faster mouse reports are coalesced.
const DRAG_APPLY_INTERVAL: Duration = Duration::from_millis(8);
/// `FrameRectChanged { done: false }` is throttled to about 60 Hz.
const DRAG_EVENT_INTERVAL: Duration = Duration::from_millis(16);

/// Role of one window, stored (with the frame id) in the window's extra bytes so the window
/// procedure can paint and pick a cursor without touching the overlay state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Tint,
    Border,
    Band,
    Handle(Handle),
    Close,
    Pill,
    Spinner,
    Alert,
    Rec,
}

impl Role {
    fn code(self) -> isize {
        match self {
            Role::Tint => 0,
            Role::Border => 1,
            Role::Band => 2,
            Role::Handle(h) => 3 + h.index() as isize,
            Role::Close => 11,
            Role::Pill => 12,
            Role::Spinner => 13,
            Role::Alert => 14,
            Role::Rec => 15,
        }
    }

    fn from_code(code: isize) -> Option<Self> {
        Some(match code {
            0 => Role::Tint,
            1 => Role::Border,
            2 => Role::Band,
            3..=10 => Role::Handle(Handle::ALL[(code - 3) as usize]),
            11 => Role::Close,
            12 => Role::Pill,
            13 => Role::Spinner,
            14 => Role::Alert,
            15 => Role::Rec,
            _ => return None,
        })
    }

    /// Painted by `WM_PAINT` with one colour (uniform-alpha layered windows).
    fn is_solid(self) -> bool {
        matches!(self, Role::Tint | Role::Border | Role::Band)
    }
}

fn pack_tag(id: u8, role: Role) -> isize {
    (isize::from(id) << 8) | role.code()
}

fn unpack_tag(tag: isize) -> Option<(u8, Role)> {
    Some(((tag >> 8) as u8, Role::from_code(tag & 0xff)?))
}

/// One native window of a frame and what was last applied to it.
struct Part {
    hwnd: HWND,
    rect: Option<PhysRect>,
    shown: bool,
    /// Signature of the sprite bitmap currently in the window (0 = never rendered).
    sig: u64,
    /// Region currently applied (window coordinates), for the hollow windows.
    region: Option<Ring>,
}

impl Part {
    fn create(state_options_exclude: bool, id: u8, role: Role) -> Option<Self> {
        let mut ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        if matches!(role, Role::Tint | Role::Border) {
            ex |= WS_EX_TRANSPARENT;
        }
        unsafe {
            let hwnd = CreateWindowExW(
                ex,
                win::FRAME_CLASS,
                windows::core::w!(""),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(win::instance()),
                None,
            )
            .ok()?;
            SetWindowLongPtrW(hwnd, SLOT_TAG, pack_tag(id, role));
            if role == Role::Band {
                // Alpha 1: invisible to the eye, but still a hit target (alpha 0 would not be).
                SetWindowLongPtrW(hwnd, SLOT_COLOR, win::colorref([255, 255, 255]).0 as isize);
                let _ = SetLayeredWindowAttributes(hwnd, win::colorref([0, 0, 0]), 1, LWA_ALPHA);
            }
            if state_options_exclude {
                if let Err(err) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                    tracing::warn!("SetWindowDisplayAffinity failed for a frame window: {err}");
                }
            }
            Some(Self { hwnd, rect: None, shown: false, sig: 0, region: None })
        }
    }
}

/// Uniform-alpha look last applied to a solid window.
#[derive(Default)]
struct SolidLook {
    alpha: Option<u8>,
    color: Option<[u8; 3]>,
}

impl SolidLook {
    fn apply(&mut self, hwnd: HWND, alpha: u8, color: [u8; 3]) {
        unsafe {
            if self.alpha != Some(alpha) {
                let _ = SetLayeredWindowAttributes(hwnd, win::colorref([0, 0, 0]), alpha, LWA_ALPHA);
                self.alpha = Some(alpha);
            }
            if self.color != Some(color) {
                SetWindowLongPtrW(hwnd, SLOT_COLOR, win::colorref(color).0 as isize);
                let _ = InvalidateRect(Some(hwnd), None, false);
                self.color = Some(color);
            }
        }
    }
}

pub struct FrameWin {
    pub spec: FrameSpec,
    indicators: FrameIndicators,
    /// When `indicators.recording` was last supplied; the countdown runs locally from there.
    recording_synced: Instant,
    pub layout: ChromeLayout,
    /// Proximity state: chrome (handles, band, `X`, pill) is up.
    chrome: bool,
    tint: Part,
    border: Part,
    band: Part,
    handles: Vec<Part>,
    close: Part,
    pill: Part,
    spinner: Part,
    alert: Part,
    rec: Part,
    tint_look: SolidLook,
    border_look: SolidLook,
    tint_click_through: bool,
}

impl FrameWin {
    fn parts(&self) -> impl Iterator<Item = &Part> {
        [&self.tint, &self.border, &self.band]
            .into_iter()
            .chain(self.handles.iter())
            .chain([&self.close, &self.pill, &self.spinner, &self.alert, &self.rec])
    }

    pub fn hwnds(&self) -> Vec<isize> {
        self.parts().map(|p| p.hwnd.0 as isize).collect()
    }

    pub fn part_hwnd(&self, part: FramePart) -> isize {
        let p = match part {
            FramePart::Tint => &self.tint,
            FramePart::Border => &self.border,
            FramePart::Band => &self.band,
            FramePart::Handle(h) => &self.handles[h.index()],
            FramePart::Close => &self.close,
            FramePart::Pill => &self.pill,
            FramePart::Spinner => &self.spinner,
            FramePart::Alert => &self.alert,
            FramePart::Recording => &self.rec,
        };
        p.hwnd.0 as isize
    }

    fn remaining_ms(&self, now: Instant) -> u32 {
        let Some((remaining, _)) = self.indicators.recording else { return 0 };
        let elapsed = now.saturating_duration_since(self.recording_synced).as_millis().min(u128::from(u32::MAX));
        remaining.saturating_sub(elapsed as u32)
    }

    /// Screen rectangle of a button zone.
    fn zone_rect(&self, zone: Zone) -> PhysRect {
        let offset = |origin: PhysRect, local: PhysRect| PhysRect::new(origin.x + local.x, origin.y + local.y, local.w, local.h);
        match zone {
            Zone::Close => self.layout.close,
            Zone::Alert => self.layout.alert,
            Zone::Camera => offset(self.layout.pill, self.layout.pill_parts.camera),
            Zone::Record => offset(self.layout.pill, self.layout.pill_parts.record),
            Zone::Stop => offset(self.layout.rec, self.layout.rec_parts.stop),
        }
    }

    /// The button zone of `role` under a screen point.
    fn zone_at(&self, role: Role, point: (i32, i32)) -> Option<Zone> {
        let (x, y) = point;
        match role {
            Role::Close => self.layout.close.contains(x, y).then_some(Zone::Close),
            Role::Alert => self.layout.alert.contains(x, y).then_some(Zone::Alert),
            Role::Pill => self.layout.pill_parts.zone_at(x - self.layout.pill.x, y - self.layout.pill.y),
            Role::Rec => self.layout.rec_parts.zone_at(x - self.layout.rec.x, y - self.layout.rec.y),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragKind {
    Move,
    Resize(Handle),
}

/// A move / resize in progress (mouse captured by `hwnd`).
pub struct Drag {
    id: u8,
    hwnd: HWND,
    kind: DragKind,
    start_cursor: (i32, i32),
    start_rect: PhysRect,
    /// Latest target not yet applied because the previous apply was too recent.
    pending: Option<PhysRect>,
    last_apply: Instant,
    last_event: Option<Instant>,
    moved: bool,
}

/// A button held down (mouse captured by `hwnd`); it fires on release over the same zone.
#[derive(Clone, Copy)]
pub struct Pressed {
    id: u8,
    hwnd: HWND,
    zone: Zone,
}

fn signature(parts: impl Hash) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish() | 1
}

struct Placement {
    hwnd: HWND,
    rect: PhysRect,
    flags: SET_WINDOW_POS_FLAGS,
}

/// Move a batch of windows in one transaction so the pieces of a frame travel together.
fn apply_placements(placements: &[Placement]) {
    if placements.is_empty() {
        return;
    }
    unsafe {
        let deferred = BeginDeferWindowPos(placements.len() as i32).ok().and_then(|mut batch| {
            for p in placements {
                batch = DeferWindowPos(batch, p.hwnd, None, p.rect.x, p.rect.y, p.rect.w, p.rect.h, p.flags).ok()?;
            }
            EndDeferWindowPos(batch).ok()
        });
        if deferred.is_none() {
            for p in placements {
                let _ = SetWindowPos(p.hwnd, None, p.rect.x, p.rect.y, p.rect.w, p.rect.h, p.flags);
            }
        }
    }
}

impl State {
    pub(super) fn create_frame(&mut self, id: u8, spec: FrameSpec) {
        if !(1..=MAX_FRAMES).contains(&id) {
            tracing::warn!("create_frame: id {id} is outside 1..={MAX_FRAMES}");
            return;
        }
        self.destroy_frame(id);
        let exclude = self.options.exclude_from_capture;
        let make = |role: Role| Part::create(exclude, id, role);
        let built = (|| {
            Some(FrameWin {
                // Creation order is z-order: later windows sit above earlier ones.
                tint: make(Role::Tint)?,
                border: make(Role::Border)?,
                band: make(Role::Band)?,
                handles: Handle::ALL.iter().map(|h| make(Role::Handle(*h))).collect::<Option<Vec<_>>>()?,
                spinner: make(Role::Spinner)?,
                alert: make(Role::Alert)?,
                rec: make(Role::Rec)?,
                close: make(Role::Close)?,
                pill: make(Role::Pill)?,
                layout: {
                    let (monitor, dpi) = win::monitor_of(spec.rect);
                    chrome_layout(spec.rect, monitor, dpi, spec.kind, &spec.hotkey_hint)
                },
                spec,
                indicators: FrameIndicators::default(),
                recording_synced: Instant::now(),
                chrome: false,
                tint_look: SolidLook::default(),
                border_look: SolidLook::default(),
                tint_click_through: true,
            })
        })();
        match built {
            Some(frame) => {
                self.frames.insert(id, frame);
                self.reconcile(id);
                self.update_poll();
            }
            // Windows made before the failure are top-level windows of this thread without an
            // owner record; sweep them by class so nothing is leaked on screen.
            None => {
                tracing::error!("create_frame: could not create the windows of frame {id}");
                self.destroy_orphans(id);
            }
        }
    }

    /// Destroy windows tagged with `id` that are not part of a live frame.
    fn destroy_orphans(&mut self, id: u8) {
        use windows::core::BOOL;
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{EnumThreadWindows, GetClassNameW};
        unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let list = &mut *(lparam.0 as *mut Vec<HWND>);
            list.push(hwnd);
            BOOL(1)
        }
        let mut windows: Vec<HWND> = Vec::new();
        unsafe {
            let _ = EnumThreadWindows(GetCurrentThreadId(), Some(collect), LPARAM(&mut windows as *mut _ as isize));
            let known: Vec<isize> = self.frames.values().flat_map(|f| f.hwnds()).collect();
            for hwnd in windows {
                let mut name = [0u16; 64];
                let len = GetClassNameW(hwnd, &mut name) as usize;
                let is_part = String::from_utf16_lossy(&name[..len]) == super::FRAME_CLASS_NAME;
                let tagged = unpack_tag(GetWindowLongPtrW(hwnd, SLOT_TAG)).is_some_and(|(owner, _)| owner == id);
                if is_part && tagged && !known.contains(&(hwnd.0 as isize)) {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }

    pub(super) fn update_frame(&mut self, id: u8, mut spec: FrameSpec) {
        let dragging = self.drag.as_ref().is_some_and(|d| d.id == id);
        let Some(frame) = self.frames.get_mut(&id) else { return };
        if dragging {
            // The user's hand wins: an echoed rect must not fight the drag in progress.
            spec.rect = frame.spec.rect;
        }
        if frame.spec != spec {
            frame.spec = spec;
            self.reconcile(id);
        }
    }

    pub(super) fn set_indicators(&mut self, id: u8, indicators: FrameIndicators) {
        let Some(frame) = self.frames.get_mut(&id) else { return };
        frame.indicators = indicators;
        frame.recording_synced = Instant::now();
        self.reconcile(id);
    }

    pub(super) fn destroy_frame(&mut self, id: u8) {
        if self.drag.as_ref().is_some_and(|d| d.id == id) {
            self.drag = None;
        }
        if self.pressed.is_some_and(|p| p.id == id) {
            self.pressed = None;
        }
        if self.hover.is_some_and(|(owner, _)| owner == id) {
            self.hover = None;
        }
        if let Some(frame) = self.frames.remove(&id) {
            for part in frame.parts() {
                // Destroying a window that holds the mouse capture releases it.
                unsafe {
                    let _ = DestroyWindow(part.hwnd);
                }
            }
        }
        self.update_poll();
    }

    pub(super) fn destroy_all_frames(&mut self) {
        let ids: Vec<u8> = self.frames.keys().copied().collect();
        for id in ids {
            self.destroy_frame(id);
        }
    }

    pub(super) fn set_all_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        let ids: Vec<u8> = self.frames.keys().copied().collect();
        if !visible {
            self.cancel_interaction();
            self.hover = None;
            for id in &ids {
                if let Some(frame) = self.frames.get_mut(id) {
                    if std::mem::take(&mut frame.chrome) {
                        self.events.push(OverlayEvent::Proximity { id: *id, near: false });
                    }
                }
            }
        }
        for id in ids {
            self.reconcile(id);
        }
        self.update_poll();
    }

    pub(super) fn set_click_to_capture(&mut self, on: bool) {
        if self.click_capture != on {
            self.click_capture = on;
            let ids: Vec<u8> = self.frames.keys().copied().collect();
            for id in ids {
                self.reconcile(id);
            }
        }
    }

    /// Drop a drag or button press in progress, reporting a finished drag.
    fn cancel_interaction(&mut self) {
        if let Some(drag) = self.drag.take() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.finish_drag(drag);
        }
        if let Some(pressed) = self.pressed.take() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.reconcile(pressed.id);
        }
    }

    fn finish_drag(&mut self, drag: Drag) {
        if let Some(rect) = drag.pending {
            self.set_rect(drag.id, rect);
        }
        if drag.moved {
            if let Some(frame) = self.frames.get(&drag.id) {
                let rect = frame.spec.rect;
                self.emit(OverlayEvent::FrameRectChanged { id: drag.id, rect, done: true });
            }
        }
    }

    fn set_rect(&mut self, id: u8, rect: PhysRect) {
        if let Some(frame) = self.frames.get_mut(&id) {
            if frame.spec.rect != rect {
                frame.spec.rect = rect;
                self.reconcile(id);
            }
        }
    }

    /// Bring every window of frame `id` in line with its spec, indicators, proximity state and
    /// the hover / pressed feedback. Cheap when nothing changed: each window remembers what
    /// was last applied, so this is safe to call on every tick and every slider step.
    pub(super) fn reconcile(&mut self, id: u8) {
        let now = Instant::now();
        let State { frames, fonts, hover, pressed, visible, click_capture, epoch, .. } = self;
        let Some(frame) = frames.get_mut(&id) else { return };
        let animation_ms = now.saturating_duration_since(*epoch).as_millis() as u64;

        let (monitor, dpi) = win::monitor_of(frame.spec.rect);
        frame.layout = chrome_layout(frame.spec.rect, monitor, dpi, frame.spec.kind, &frame.spec.hotkey_hint);
        let layout = frame.layout.clone();

        let fill = fill_alpha(frame.spec.fill_opacity);
        let vis = part_visibility(frame.spec.kind, *visible, frame.chrome, frame.indicators, fill > 0 || *click_capture);
        let hover_zone = hover.filter(|(owner, _)| *owner == id).map(|(_, zone)| zone);
        let pressed_zone = pressed.filter(|p| p.id == id).map(|p| p.zone);

        // Solid windows: colour, alpha and whether the tint lets clicks through.
        let click_through = !*click_capture;
        if frame.tint_click_through != click_through {
            unsafe {
                let ex = GetWindowLongPtrW(frame.tint.hwnd, GWL_EXSTYLE);
                let flag = WS_EX_TRANSPARENT.0 as isize;
                let ex = if click_through { ex | flag } else { ex & !flag };
                SetWindowLongPtrW(frame.tint.hwnd, GWL_EXSTYLE, ex);
            }
            frame.tint_click_through = click_through;
        }
        // A fully transparent layered window is skipped by hit-testing, so keep one step of
        // alpha when the tint has to catch clicks.
        let tint_alpha = if *click_capture { fill.max(1) } else { fill };
        frame.tint_look.apply(frame.tint.hwnd, tint_alpha, frame.spec.color);
        let border_color = match frame.indicators.recording {
            // Recording: breathe towards --warn about once a second.
            Some(_) => {
                let step = (animation_ms / 50) % 24;
                let swing = 1.0 - (step as f32 / 12.0 - 1.0).abs();
                mix_rgb(frame.spec.color, render::WARN, swing)
            }
            None => frame.spec.color,
        };
        frame.border_look.apply(frame.border.hwnd, border_alpha(frame.spec.border_opacity), border_color);

        let mut placements: Vec<Placement> = Vec::new();
        let mut to_show: Vec<HWND> = Vec::new();
        let mut to_hide: Vec<HWND> = Vec::new();
        let mut repaint: Vec<HWND> = Vec::new();

        // Position (only what moved) and visibility (only what changed) for one window.
        let mut place = |part: &mut Part, rect: PhysRect, show: bool, positioned: bool| {
            if show && !positioned && part.rect != Some(rect) {
                let mut flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;
                if let Some(old) = part.rect {
                    if (old.x, old.y) == (rect.x, rect.y) {
                        flags |= SWP_NOMOVE;
                    }
                    if (old.w, old.h) == (rect.w, rect.h) {
                        flags |= SWP_NOSIZE;
                    }
                }
                placements.push(Placement { hwnd: part.hwnd, rect, flags });
                part.rect = Some(rect);
            }
            if show != part.shown {
                if show {
                    to_show.push(part.hwnd);
                } else {
                    to_hide.push(part.hwnd);
                }
                part.shown = show;
            }
        };

        if vis.tint && frame.tint.rect.is_some_and(|r| (r.w, r.h) != (layout.tint.w, layout.tint.h)) {
            repaint.push(frame.tint.hwnd);
        }

        // Hollow windows: the region is in window coordinates, so it only changes on resize.
        let mut hollow = |part: &mut Part, ring: Ring, show: bool| {
            if !show {
                return;
            }
            let local = Ring {
                outer: PhysRect::new(0, 0, ring.outer.w, ring.outer.h),
                inner: PhysRect::new(
                    ring.inner.x - ring.outer.x,
                    ring.inner.y - ring.outer.y,
                    ring.inner.w.max(0),
                    ring.inner.h.max(0),
                ),
            };
            if part.region != Some(local) {
                win::set_ring_region(part.hwnd, local);
                part.region = Some(local);
                repaint.push(part.hwnd);
            }
        };

        place(&mut frame.tint, layout.tint, vis.tint && !layout.tint.is_empty(), false);
        place(&mut frame.border, layout.border.outer, vis.border, false);
        hollow(&mut frame.border, layout.border, vis.border);
        if let Some(band) = layout.band {
            place(&mut frame.band, band.outer, vis.band, false);
            hollow(&mut frame.band, band, vis.band);
        } else {
            place(&mut frame.band, PhysRect::default(), false, false);
        }

        // Sprites: re-render only when what they show changed, then position.
        let mut sprite = |part: &mut Part, rect: PhysRect, show: bool, sig: u64, draw: &dyn Fn() -> tiny_skia::Pixmap| {
            let mut positioned = false;
            if show && part.sig != sig && win::present(part.hwnd, &draw(), rect.x, rect.y) {
                part.sig = sig;
                part.rect = Some(rect);
                positioned = true;
            }
            place(part, rect, show, positioned);
        };

        for handle in Handle::ALL {
            let slot = layout.handles.iter().find(|(h, _)| *h == handle).map(|(_, r)| *r);
            let part = &mut frame.handles[handle.index()];
            match slot {
                Some(rect) => {
                    let sig = signature((dpi, rect.w, rect.h));
                    sprite(part, rect, vis.handles, sig, &|| render::handle_sprite(handle, rect.w, rect.h, dpi));
                }
                None => sprite(part, PhysRect::default(), false, 0, &|| render::handle_sprite(handle, 1, 1, dpi)),
            }
        }

        let close_hover = hover_zone == Some(Zone::Close);
        let close_pressed = pressed_zone == Some(Zone::Close);
        sprite(
            &mut frame.close,
            layout.close,
            vis.close,
            signature((dpi, layout.close.w, close_hover, close_pressed)),
            &|| render::close_sprite(layout.close.w, dpi, close_hover, close_pressed),
        );

        let pill_hover = hover_zone.filter(|z| matches!(z, Zone::Camera | Zone::Record));
        let pill_pressed = pressed_zone.filter(|z| matches!(z, Zone::Camera | Zone::Record));
        sprite(
            &mut frame.pill,
            layout.pill,
            vis.pill,
            signature((dpi, &layout.pill_parts.hint_lines, layout.pill_parts.size, pill_hover, pill_pressed)),
            &|| render::pill_sprite(&layout.pill_parts, dpi, pill_hover, pill_pressed, fonts),
        );

        // One spinner revolution per second in 30 steps.
        let spin_step = (animation_ms / 33) % 30;
        sprite(
            &mut frame.spinner,
            layout.spinner,
            vis.spinner,
            signature((dpi, layout.spinner.w, spin_step)),
            &|| render::spinner_sprite(layout.spinner.w, dpi, spin_step as f32 / 30.0),
        );

        // One badge breath every 1.6 s in 32 steps.
        let alert_step = (animation_ms / 50) % 32;
        let alert_hover = hover_zone == Some(Zone::Alert);
        let alert_pressed = pressed_zone == Some(Zone::Alert);
        sprite(
            &mut frame.alert,
            layout.alert,
            vis.alert,
            signature((dpi, layout.alert.w, alert_step, alert_hover, alert_pressed)),
            &|| render::alert_sprite(layout.alert.w, dpi, alert_step as f32 / 32.0, alert_hover, alert_pressed),
        );

        let countdown = countdown_text(frame.remaining_ms(now));
        let rec_step = (animation_ms / 100) % 12;
        let stop_hover = hover_zone == Some(Zone::Stop);
        let stop_pressed = pressed_zone == Some(Zone::Stop);
        sprite(
            &mut frame.rec,
            layout.rec,
            vis.rec,
            signature((dpi, &countdown, layout.rec_parts.size, rec_step, stop_hover, stop_pressed)),
            &|| {
                render::rec_sprite(
                    &layout.rec_parts,
                    dpi,
                    &countdown,
                    rec_step as f32 / 12.0,
                    stop_hover,
                    stop_pressed,
                    fonts,
                )
            },
        );

        apply_placements(&placements);
        unsafe {
            for hwnd in to_hide {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            for hwnd in to_show {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            // Paint resized solid windows now rather than when the queue idles, so tint and
            // border keep up with a live resize. Their paint handler never touches the state.
            for hwnd in repaint {
                let _ = UpdateWindow(hwnd);
            }
        }
    }

    /// 60 Hz while frames are visible: proximity, hover expiry, coalesced drags, animation.
    pub(super) fn tick(&mut self) {
        let now = Instant::now();
        if let Some(rect) = self.drag.as_mut().and_then(|d| d.pending.take()) {
            self.apply_drag(rect, now);
        }
        let Some(cursor) = win::cursor_pos() else { return };

        if let Some((id, zone)) = self.hover {
            let still_over = self.frames.get(&id).is_some_and(|f| f.zone_rect(zone).contains(cursor.0, cursor.1));
            if !still_over && self.pressed.is_none() {
                self.hover = None;
                self.reconcile(id);
            }
        }

        let ids: Vec<u8> = self.frames.keys().copied().collect();
        for id in ids {
            let busy = self.drag.as_ref().is_some_and(|d| d.id == id) || self.pressed.is_some_and(|p| p.id == id);
            let Some(frame) = self.frames.get_mut(&id) else { continue };
            let near = match frame.spec.kind {
                WindowKind::Region => is_near(frame.spec.rect, cursor, frame.layout.dpi),
                WindowKind::Fullscreen => frame.spec.rect.contains(cursor.0, cursor.1),
            };
            // The pill hangs outside the proximity zone: being on it must keep it up.
            let on_chrome = frame.chrome
                && (frame.layout.keep_alive().contains(cursor.0, cursor.1)
                    || frame.layout.handles.iter().any(|(_, r)| r.contains(cursor.0, cursor.1)));
            let want = near || on_chrome || busy;
            let changed = want != frame.chrome;
            let animated = frame.indicators != FrameIndicators::default();
            if changed {
                frame.chrome = want;
                self.events.push(OverlayEvent::Proximity { id, near: want });
            }
            if changed || animated {
                self.reconcile(id);
            }
        }
    }

    fn apply_drag(&mut self, rect: PhysRect, now: Instant) {
        let Some(drag) = self.drag.as_mut() else { return };
        let id = drag.id;
        drag.last_apply = now;
        drag.moved = true;
        let report = drag.last_event.is_none_or(|t| now.saturating_duration_since(t) >= DRAG_EVENT_INTERVAL);
        if report {
            drag.last_event = Some(now);
        }
        self.set_rect(id, rect);
        if report {
            self.emit(OverlayEvent::FrameRectChanged { id, rect, done: false });
        }
    }

    fn drag_target(&self, drag: &Drag, cursor: (i32, i32)) -> PhysRect {
        let (dx, dy) = (cursor.0 - drag.start_cursor.0, cursor.1 - drag.start_cursor.1);
        let bounds = win::virtual_desktop();
        match drag.kind {
            DragKind::Move => move_rect(drag.start_rect, dx, dy, bounds),
            DragKind::Resize(handle) => {
                let dpi = self.frames.get(&drag.id).map_or(96, |f| f.layout.dpi);
                resize_rect(drag.start_rect, handle, dx, dy, min_frame_size(dpi), bounds)
            }
        }
    }

    fn on_button_down(&mut self, hwnd: HWND, id: u8, role: Role, cursor: (i32, i32)) {
        let Some(frame) = self.frames.get(&id) else { return };
        let drag_kind = match role {
            Role::Tint => {
                if self.click_capture {
                    self.emit(OverlayEvent::InteriorClicked { id });
                }
                return;
            }
            Role::Handle(handle) => Some(DragKind::Resize(handle)),
            Role::Band => Some(DragKind::Move),
            _ => None,
        };
        if let Some(kind) = drag_kind {
            if frame.spec.kind != WindowKind::Region {
                return;
            }
            self.drag = Some(Drag {
                id,
                hwnd,
                kind,
                start_cursor: cursor,
                start_rect: frame.spec.rect,
                pending: None,
                last_apply: Instant::now(),
                last_event: None,
                moved: false,
            });
            unsafe { SetCapture(hwnd) };
        } else if let Some(zone) = frame.zone_at(role, cursor) {
            self.pressed = Some(Pressed { id, hwnd, zone });
            self.hover = Some((id, zone));
            unsafe { SetCapture(hwnd) };
            self.reconcile(id);
        }
    }

    fn on_mouse_move(&mut self, hwnd: HWND, id: u8, role: Role, cursor: (i32, i32)) {
        if let Some(drag) = self.drag.as_ref().filter(|d| d.hwnd == hwnd) {
            let target = self.drag_target(drag, cursor);
            let current = self.frames.get(&id).map(|f| f.spec.rect);
            let now = Instant::now();
            let due = now.saturating_duration_since(drag.last_apply) >= DRAG_APPLY_INTERVAL;
            if current == Some(target) {
                if let Some(drag) = self.drag.as_mut() {
                    drag.pending = None;
                }
            } else if due {
                if let Some(drag) = self.drag.as_mut() {
                    drag.pending = None;
                }
                self.apply_drag(target, now);
            } else if let Some(drag) = self.drag.as_mut() {
                drag.pending = Some(target);
            }
            return;
        }
        if self.pressed.is_some() {
            return;
        }
        let zone = self.frames.get(&id).and_then(|f| f.zone_at(role, cursor));
        let hover = zone.map(|z| (id, z));
        if hover != self.hover {
            let previous = std::mem::replace(&mut self.hover, hover);
            if let Some((old, _)) = previous.filter(|(old, _)| *old != id) {
                self.reconcile(old);
            }
            self.reconcile(id);
        }
    }

    fn on_button_up(&mut self, hwnd: HWND, id: u8, role: Role, cursor: (i32, i32)) {
        if self.drag.as_ref().is_some_and(|d| d.hwnd == hwnd) {
            if let Some(mut drag) = self.drag.take() {
                let target = self.drag_target(&drag, cursor);
                if self.frames.get(&id).is_some_and(|f| f.spec.rect != target) {
                    drag.moved = true;
                }
                drag.pending = Some(target);
                unsafe {
                    let _ = ReleaseCapture();
                }
                self.finish_drag(drag);
            }
            return;
        }
        if let Some(pressed) = self.pressed.filter(|p| p.hwnd == hwnd) {
            self.pressed = None;
            unsafe {
                let _ = ReleaseCapture();
            }
            let released_on = self.frames.get(&id).and_then(|f| f.zone_at(role, cursor));
            if released_on == Some(pressed.zone) {
                self.emit(match pressed.zone {
                    Zone::Close => OverlayEvent::CloseClicked { id },
                    Zone::Camera => OverlayEvent::CameraClicked { id },
                    Zone::Record => OverlayEvent::RecordClicked { id },
                    Zone::Stop => OverlayEvent::StopRecordingClicked { id },
                    Zone::Alert => OverlayEvent::AlertClicked { id },
                });
            } else {
                self.hover = None;
            }
            self.reconcile(id);
        }
    }

    /// Capture was taken away (another window grabbed it, the session locked ...).
    fn on_capture_lost(&mut self, hwnd: HWND) {
        if self.drag.as_ref().is_some_and(|d| d.hwnd == hwnd) {
            if let Some(drag) = self.drag.take() {
                self.finish_drag(drag);
            }
        }
        if let Some(pressed) = self.pressed.filter(|p| p.hwnd == hwnd) {
            self.pressed = None;
            self.hover = None;
            self.reconcile(pressed.id);
        }
    }

    fn on_part_mouse(&mut self, hwnd: HWND, msg: u32) {
        let Some((id, role)) = unpack_tag(unsafe { GetWindowLongPtrW(hwnd, SLOT_TAG) }) else { return };
        let cursor = win::message_pos();
        match msg {
            WM_LBUTTONDOWN => self.on_button_down(hwnd, id, role, cursor),
            WM_MOUSEMOVE => self.on_mouse_move(hwnd, id, role, cursor),
            WM_LBUTTONUP => self.on_button_up(hwnd, id, role, cursor),
            WM_CAPTURECHANGED => self.on_capture_lost(hwnd),
            _ => {}
        }
    }
}

fn paint_solid(hwnd: HWND, hdc: windows::Win32::Graphics::Gdi::HDC, rect: &RECT) {
    unsafe {
        let color = windows::Win32::Foundation::COLORREF(GetWindowLongPtrW(hwnd, SLOT_COLOR) as u32);
        let brush = CreateSolidBrush(color);
        FillRect(hdc, rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// Window procedure of every frame piece. Painting and cursor choice read only the window's
/// own extra bytes, so they are safe when Windows calls in while the overlay state is borrowed.
pub unsafe extern "system" fn part_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let role = unpack_tag(GetWindowLongPtrW(hwnd, SLOT_TAG)).map(|(_, role)| role);
    match msg {
        // Clicking chrome must never activate Snipa or move keyboard focus.
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => {
            if role.is_some_and(Role::is_solid) {
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                paint_solid(hwnd, hdc, &client);
            }
            LRESULT(1)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if role.is_some_and(Role::is_solid) {
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);
                paint_solid(hwnd, hdc, &client);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let on_button = || super::peek_state(|s| s.hover.is_some()).unwrap_or(false);
            let shape = match role {
                Some(Role::Band) => IDC_SIZEALL,
                Some(Role::Handle(Handle::TopLeft | Handle::BottomRight)) => IDC_SIZENWSE,
                Some(Role::Handle(Handle::TopRight | Handle::BottomLeft)) => IDC_SIZENESW,
                Some(Role::Handle(Handle::Top | Handle::Bottom)) => IDC_SIZENS,
                Some(Role::Handle(Handle::Left | Handle::Right)) => IDC_SIZEWE,
                Some(Role::Close | Role::Alert) => IDC_HAND,
                Some(Role::Pill | Role::Rec) if on_button() => IDC_HAND,
                _ => IDC_ARROW,
            };
            if let Ok(cursor) = LoadCursorW(None, shape) {
                SetCursor(Some(cursor));
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEMOVE | WM_CAPTURECHANGED => {
            with_state(|state| state.on_part_mouse(hwnd, msg));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_round_trip_for_every_role() {
        let mut roles = vec![Role::Tint, Role::Border, Role::Band, Role::Close, Role::Pill];
        roles.extend([Role::Spinner, Role::Alert, Role::Rec]);
        roles.extend(Handle::ALL.iter().map(|h| Role::Handle(*h)));
        let mut codes = std::collections::HashSet::new();
        for role in roles {
            assert!(codes.insert(role.code()), "{role:?} has its own code");
            for id in 1..=MAX_FRAMES {
                assert_eq!(unpack_tag(pack_tag(id, role)), Some((id, role)));
            }
        }
        assert_eq!(codes.len(), 16);
        assert_eq!(unpack_tag(0x1ff), None);
        // A window whose tag was never set reads as frame 0 / tint and is ignored by id.
        assert_eq!(unpack_tag(0), Some((0, Role::Tint)));
    }

    #[test]
    fn only_uniform_alpha_windows_paint_themselves() {
        assert!(Role::Tint.is_solid() && Role::Border.is_solid() && Role::Band.is_solid());
        assert!(!Role::Close.is_solid() && !Role::Handle(Handle::Top).is_solid() && !Role::Pill.is_solid());
    }

    #[test]
    fn signatures_differ_and_are_never_zero() {
        assert_ne!(signature((96u32, 16, 16)), signature((144u32, 24, 24)));
        assert_eq!(signature((96u32, "a")), signature((96u32, "a")));
        assert_ne!(signature(0u8), 0);
    }
}
