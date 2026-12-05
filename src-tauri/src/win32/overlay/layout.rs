//! Pure geometry for AI Window frames and the selection overlay: where every piece of chrome
//! sits, which pieces are visible in which state, proximity, resize / move math and hit zones.
//! No Win32 calls, so mixed-DPI and screen-edge behaviour is unit-tested here.

use crate::ipc::{PhysRect, WindowKind};

use super::FrameIndicators;

/// Chrome appears when the cursor is inside a frame or within this many logical px of it.
pub const PROXIMITY_PX: i32 = 24;
/// Smallest frame the user can drag to, in logical px per side.
pub const MIN_FRAME_PX: i32 = 48;
/// Pastel border thickness in logical px.
pub const BORDER_PX: i32 = 2;
/// A drag shorter than this (physical px) on the selection overlay counts as a cancel.
pub const MIN_SELECTION_PX: i32 = 3;

const BAND_OUTSIDE_PX: i32 = 3;
const BAND_INSIDE_PX: i32 = 3;
const HANDLE_HIT_PX: i32 = 16;
const GRIP_LONG_PX: i32 = 24;
const GRIP_MIN_EDGE_PX: i32 = 72;
const CLOSE_PX: i32 = 24;
const PILL_W_PX: i32 = 36;
const BUTTON_PX: i32 = 28;
const PILL_PAD_PX: i32 = 4;
const HINT_LINE_PX: i32 = 11;
const GAP_PX: i32 = 8;
const COLUMN_GAP_PX: i32 = 6;
const SCREEN_MARGIN_PX: i32 = 4;
const INDICATOR_PX: i32 = 22;
const REC_W_PX: i32 = 92;
const REC_H_PX: i32 = 28;

/// Scale a logical length to physical px for a monitor DPI (96 = 1x), rounding to nearest.
pub fn scale_px(logical: i32, dpi: u32) -> i32 {
    let dpi = i64::from(dpi.max(48));
    ((i64::from(logical) * dpi + 48).div_euclid(96)) as i32
}

/// DPI as a scale factor (96 = 1.0).
pub fn dpi_scale(dpi: u32) -> f32 {
    dpi.max(48) as f32 / 96.0
}

/// PRD §5.2: the cursor is inside `rect` or within `PROXIMITY_PX` (scaled by DPI) outside it.
pub fn is_near(rect: PhysRect, cursor: (i32, i32), dpi: u32) -> bool {
    let reach = scale_px(PROXIMITY_PX, dpi);
    let (x, y) = cursor;
    x >= rect.x - reach && x <= rect.right() - 1 + reach && y >= rect.y - reach && y <= rect.bottom() - 1 + reach
}

/// A resize handle: four corners and four edge midpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Handle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl Handle {
    pub const ALL: [Handle; 8] = [
        Handle::TopLeft,
        Handle::Top,
        Handle::TopRight,
        Handle::Right,
        Handle::BottomRight,
        Handle::Bottom,
        Handle::BottomLeft,
        Handle::Left,
    ];

    /// Which edges this handle drags: `(left, top, right, bottom)`.
    pub fn edges(self) -> (bool, bool, bool, bool) {
        match self {
            Handle::TopLeft => (true, true, false, false),
            Handle::Top => (false, true, false, false),
            Handle::TopRight => (false, true, true, false),
            Handle::Right => (false, false, true, false),
            Handle::BottomRight => (false, false, true, true),
            Handle::Bottom => (false, false, false, true),
            Handle::BottomLeft => (true, false, false, true),
            Handle::Left => (true, false, false, false),
        }
    }

    pub fn is_corner(self) -> bool {
        matches!(self, Handle::TopLeft | Handle::TopRight | Handle::BottomRight | Handle::BottomLeft)
    }

    pub fn index(self) -> usize {
        Handle::ALL.iter().position(|h| *h == self).unwrap_or(0)
    }
}

/// Clickable areas inside chrome sprites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Zone {
    Close,
    Camera,
    Record,
    Stop,
    Alert,
}

/// A hollow rectangle: everything in `outer` that is not in `inner`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ring {
    pub outer: PhysRect,
    pub inner: PhysRect,
}

impl Ring {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.outer.contains(x, y) && !self.inner.contains(x, y)
    }
}

/// The action pill, in its own pixel space (origin = the pill's top-left).
#[derive(Debug, Clone, PartialEq)]
pub struct PillLayout {
    pub size: (i32, i32),
    pub camera: PhysRect,
    /// Empty when there is no hint.
    pub hint: PhysRect,
    pub record: PhysRect,
    /// The hint split into short stacked lines (`Ctrl` / `Alt` / `1`).
    pub hint_lines: Vec<String>,
    pub line_height: i32,
}

impl PillLayout {
    pub fn zone_at(&self, x: i32, y: i32) -> Option<Zone> {
        if self.camera.contains(x, y) {
            Some(Zone::Camera)
        } else if self.record.contains(x, y) {
            Some(Zone::Record)
        } else {
            None
        }
    }
}

/// The recording pill, in its own pixel space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecLayout {
    pub size: (i32, i32),
    pub dot: PhysRect,
    pub text: PhysRect,
    pub stop: PhysRect,
}

impl RecLayout {
    pub fn zone_at(&self, x: i32, y: i32) -> Option<Zone> {
        self.stop.contains(x, y).then_some(Zone::Stop)
    }
}

/// Screen rectangles (physical px) of every piece of one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct ChromeLayout {
    pub dpi: u32,
    /// Interior fill.
    pub tint: PhysRect,
    /// The pastel border: outside the rect for a Region, inside the monitor for Fullscreen.
    pub border: Ring,
    /// Drag-to-move band straddling the border. `None` for Fullscreen.
    pub band: Option<Ring>,
    /// Hit rectangles of the resize handles (the visible square is centred inside). Edge grips
    /// are left out on edges too short to hold them. Empty for Fullscreen.
    pub handles: Vec<(Handle, PhysRect)>,
    pub close: PhysRect,
    pub pill: PhysRect,
    pub pill_parts: PillLayout,
    /// `X` and pill are drawn inside the frame because they would fall off the monitor.
    pub pill_inside: bool,
    pub spinner: PhysRect,
    pub alert: PhysRect,
    pub rec: PhysRect,
    pub rec_parts: RecLayout,
    pub rec_inside: bool,
}

impl ChromeLayout {
    /// The area that keeps the chrome up while the cursor is on it even though it lies outside
    /// the proximity zone: the `X` + pill column with a little slack.
    pub fn keep_alive(&self) -> PhysRect {
        union(self.close, self.pill).inflate(scale_px(COLUMN_GAP_PX, self.dpi))
    }
}

/// Split a hotkey hint into the short lines stacked in the pill (`Ctrl+Alt+1` gives
/// `Ctrl`, `Alt`, `1`). Long key names are abbreviated so every line fits the pill width.
pub fn hint_lines(hint: &str) -> Vec<String> {
    let hint = hint.trim();
    if hint.is_empty() {
        return Vec::new();
    }
    let (head, plus_key) = match hint.strip_suffix("++") {
        Some(head) => (head, true),
        None if hint == "+" => ("", true),
        None => (hint, false),
    };
    let mut lines: Vec<String> = head
        .split('+')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|token| {
            let short = match token.to_ascii_lowercase().as_str() {
                "printscreen" => "PrtSc",
                "pagedown" => "PgDn",
                "pageup" => "PgUp",
                "backspace" => "Bksp",
                "insert" => "Ins",
                "delete" => "Del",
                "control" => "Ctrl",
                "escape" => "Esc",
                _ => token,
            };
            short.chars().take(5).collect()
        })
        .collect();
    if plus_key {
        lines.push("+".to_string());
    }
    lines.truncate(5);
    lines
}

fn pill_layout(dpi: u32, hint: &str) -> PillLayout {
    let s = |v: i32| scale_px(v, dpi);
    let width = s(PILL_W_PX);
    let pad = s(PILL_PAD_PX);
    let button = s(BUTTON_PX);
    let lines = hint_lines(hint);
    let line_height = s(HINT_LINE_PX);
    let x = (width - button) / 2;
    let camera = PhysRect::new(x, pad, button, button);
    let mut y = camera.bottom();
    let hint_rect = if lines.is_empty() {
        y += s(2);
        PhysRect::default()
    } else {
        let h = line_height * lines.len() as i32;
        let r = PhysRect::new(0, y + s(3), width, h);
        y = r.bottom() + s(3);
        r
    };
    let record = PhysRect::new(x, y, button, button);
    PillLayout {
        size: (width, record.bottom() + pad),
        camera,
        hint: hint_rect,
        record,
        hint_lines: lines,
        line_height,
    }
}

fn rec_layout(dpi: u32) -> RecLayout {
    let s = |v: i32| scale_px(v, dpi);
    let (w, h) = (s(REC_W_PX), s(REC_H_PX));
    let dot = s(8);
    let stop = s(22);
    let stop_rect = PhysRect::new(w - s(3) - stop, (h - stop) / 2, stop, stop);
    let dot_rect = PhysRect::new(s(10), (h - dot) / 2, dot, dot);
    let text_x = dot_rect.right() + s(6);
    RecLayout {
        size: (w, h),
        dot: dot_rect,
        text: PhysRect::new(text_x, 0, (stop_rect.x - s(4) - text_x).max(0), h),
        stop: stop_rect,
    }
}

/// Lay out one frame. `monitor` is the full rectangle of the monitor the frame is on and `dpi`
/// that monitor's DPI; `hint` is the hotkey hint shown in the pill (it sets the pill height).
pub fn chrome_layout(rect: PhysRect, monitor: PhysRect, dpi: u32, kind: WindowKind, hint: &str) -> ChromeLayout {
    let s = |v: i32| scale_px(v, dpi);
    let full = kind == WindowKind::Fullscreen;
    let bw = s(BORDER_PX).max(1);
    let gap = s(GAP_PX);
    let margin = s(SCREEN_MARGIN_PX);

    let border = if full {
        Ring { outer: rect, inner: rect.inflate(-bw) }
    } else {
        Ring { outer: rect.inflate(bw), inner: rect }
    };
    let tint = border.inner;

    let band = (!full).then(|| Ring {
        outer: rect.inflate(bw + s(BAND_OUTSIDE_PX)),
        inner: rect.inflate(-s(BAND_INSIDE_PX)),
    });

    let mut handles = Vec::new();
    if !full {
        let hit = s(HANDLE_HIT_PX);
        let long = s(GRIP_LONG_PX);
        let min_edge = s(GRIP_MIN_EDGE_PX);
        let (cx, cy) = (rect.x + rect.w / 2, rect.y + rect.h / 2);
        for handle in Handle::ALL {
            let (left, top, right, bottom) = handle.edges();
            let x = if left { rect.x } else if right { rect.right() } else { cx };
            let y = if top { rect.y } else if bottom { rect.bottom() } else { cy };
            let (w, h) = if handle.is_corner() {
                (hit, hit)
            } else if top || bottom {
                if rect.w < min_edge {
                    continue;
                }
                (long, hit)
            } else {
                if rect.h < min_edge {
                    continue;
                }
                (hit, long)
            };
            handles.push((handle, PhysRect::new(x - w / 2, y - h / 2, w, h)));
        }
    }

    // `X` on top of the pill, as one column on the outer right edge.
    let pill_parts = pill_layout(dpi, hint);
    let close_size = s(CLOSE_PX);
    let (col_w, pill_h) = pill_parts.size;
    let col_h = close_size + s(COLUMN_GAP_PX) + pill_h;
    let outside_x = rect.right() + bw + gap;
    let fits_outside = !full && outside_x + col_w + margin <= monitor.right();
    let (col_x, col_top) = if fits_outside {
        (outside_x, rect.y)
    } else {
        let x = (rect.right() - gap - col_w).min(monitor.right() - margin - col_w).max(monitor.x + margin);
        (x, rect.y + gap)
    };
    let col_y = col_top.min(monitor.bottom() - margin - col_h).max(monitor.y + margin);
    let close = PhysRect::new(col_x + (col_w - close_size) / 2, col_y, close_size, close_size);
    let pill = PhysRect::new(col_x, close.bottom() + s(COLUMN_GAP_PX), col_w, pill_h);

    // Status indicators sit in the bottom corners; tiny frames shrink the inset so they fit.
    let ind = s(INDICATOR_PX);
    let roomy = tint.w >= s(96) && tint.h >= s(64);
    let inset = if roomy { gap } else { s(2) };
    let spinner = PhysRect::new(tint.x + inset, tint.bottom() - inset - ind, ind, ind);
    let mut alert = PhysRect::new(tint.right() - inset - ind, tint.bottom() - inset - ind, ind, ind);
    if !fits_outside && alert.inflate(gap / 2).intersect(&union(close, pill)).is_some() {
        // The inside pill occupies the right edge: slide the badge to its left.
        let x = pill.x - gap - ind;
        if x >= spinner.right() {
            alert.x = x;
        }
    }

    let rec_parts = rec_layout(dpi);
    let (rec_w, rec_h) = rec_parts.size;
    let above_y = rect.y - bw - gap - rec_h;
    let rec_inside = full || above_y < monitor.y + margin;
    let rec_y = if rec_inside { rect.y + gap } else { above_y };
    let rec_x = (rect.x + (rect.w - rec_w) / 2).min(monitor.right() - margin - rec_w).max(monitor.x + margin);
    let rec = PhysRect::new(rec_x, rec_y, rec_w, rec_h);

    ChromeLayout {
        dpi,
        tint,
        border,
        band,
        handles,
        close,
        pill,
        pill_parts,
        pill_inside: !fits_outside,
        spinner,
        alert,
        rec,
        rec_parts,
        rec_inside,
    }
}

/// Which pieces of a frame are on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PartVisibility {
    pub tint: bool,
    pub border: bool,
    pub band: bool,
    pub handles: bool,
    pub close: bool,
    pub pill: bool,
    pub spinner: bool,
    pub alert: bool,
    pub rec: bool,
}

/// PRD §5.2 states. `shown` is the global hide switch (Minimize), `chrome` the proximity state,
/// `tint_needed` whether the fill has any opacity or must catch clicks.
pub fn part_visibility(
    kind: WindowKind,
    shown: bool,
    chrome: bool,
    indicators: FrameIndicators,
    tint_needed: bool,
) -> PartVisibility {
    if !shown {
        return PartVisibility::default();
    }
    let region = kind == WindowKind::Region;
    PartVisibility {
        tint: tint_needed,
        border: true,
        band: chrome && region,
        handles: chrome && region,
        close: chrome,
        pill: chrome,
        spinner: indicators.spinner,
        alert: indicators.alert,
        rec: indicators.recording.is_some(),
    }
}

/// Minimum frame size in physical px for a DPI.
pub fn min_frame_size(dpi: u32) -> i32 {
    scale_px(MIN_FRAME_PX, dpi)
}

/// New rect after dragging `handle` by `(dx, dy)` from `start`. The opposite edges stay put,
/// the size never drops below `min` and the dragged edges stay inside `bounds`.
pub fn resize_rect(start: PhysRect, handle: Handle, dx: i32, dy: i32, min: i32, bounds: PhysRect) -> PhysRect {
    let (left, top, right, bottom) = handle.edges();
    let (mut l, mut t, mut r, mut b) = (start.x, start.y, start.right(), start.bottom());
    if left {
        l = (l + dx).max(bounds.x).min(r - min);
    }
    if right {
        r = (r + dx).min(bounds.right()).max(l + min);
    }
    if top {
        t = (t + dy).max(bounds.y).min(b - min);
    }
    if bottom {
        b = (b + dy).min(bounds.bottom()).max(t + min);
    }
    PhysRect::new(l, t, r - l, b - t)
}

/// New rect after moving `start` by `(dx, dy)`, kept inside `bounds` (the virtual desktop).
pub fn move_rect(start: PhysRect, dx: i32, dy: i32, bounds: PhysRect) -> PhysRect {
    let clamp = |v: i32, lo: i32, hi: i32| if hi < lo { lo } else { v.clamp(lo, hi) };
    PhysRect::new(
        clamp(start.x + dx, bounds.x, bounds.right() - start.w),
        clamp(start.y + dy, bounds.y, bounds.bottom() - start.h),
        start.w,
        start.h,
    )
}

/// Smallest rect containing both.
pub fn union(a: PhysRect, b: PhysRect) -> PhysRect {
    if a.is_empty() {
        return b;
    }
    if b.is_empty() {
        return a;
    }
    PhysRect::from_ltrb(a.x.min(b.x), a.y.min(b.y), a.right().max(b.right()), a.bottom().max(b.bottom()))
}

/// The parts of `a` not covered by `b`, as up to four non-overlapping rects.
pub fn rect_diff(a: PhysRect, b: PhysRect) -> Vec<PhysRect> {
    if a.is_empty() {
        return Vec::new();
    }
    let Some(i) = a.intersect(&b) else { return vec![a] };
    let mut out = Vec::with_capacity(4);
    if i.y > a.y {
        out.push(PhysRect::new(a.x, a.y, a.w, i.y - a.y));
    }
    if i.bottom() < a.bottom() {
        out.push(PhysRect::new(a.x, i.bottom(), a.w, a.bottom() - i.bottom()));
    }
    if i.x > a.x {
        out.push(PhysRect::new(a.x, i.y, i.x - a.x, i.h));
    }
    if i.right() < a.right() {
        out.push(PhysRect::new(i.right(), i.y, a.right() - i.right(), i.h));
    }
    out
}

/// The rectangle dragged from `start` to `end`, clipped to `bounds`. `None` when either side is
/// shorter than `MIN_SELECTION_PX` (a click or an accidental twitch cancels the selection).
pub fn selection_rect(start: (i32, i32), end: (i32, i32), bounds: PhysRect) -> Option<PhysRect> {
    let rect = PhysRect::from_ltrb(start.0, start.1, end.0, end.1).intersect(&bounds)?;
    (rect.w >= MIN_SELECTION_PX && rect.h >= MIN_SELECTION_PX).then_some(rect)
}

/// Bounding rect of a freeform path, clipped to `bounds`; `None` when it is too small.
pub fn path_bounds(points: &[(i32, i32)], bounds: PhysRect) -> Option<PhysRect> {
    let (first, rest) = points.split_first()?;
    let (mut l, mut t, mut r, mut b) = (first.0, first.1, first.0, first.1);
    for &(x, y) in rest {
        l = l.min(x);
        t = t.min(y);
        r = r.max(x);
        b = b.max(y);
    }
    selection_rect((l, t), (r + 1, b + 1), bounds)
}

/// Uniform alpha of the tint window for a fill opacity (PRD §3.2: 0% to 30%).
pub fn fill_alpha(opacity: f32) -> u8 {
    (opacity.clamp(0.0, 0.30) * 255.0).round() as u8
}

/// Uniform alpha of the border window for a border opacity (PRD §3.2: 40% to 100%).
pub fn border_alpha(opacity: f32) -> u8 {
    (opacity.clamp(0.40, 1.0) * 255.0).round() as u8
}

/// Linear blend of two RGB colours, `t` in 0..=1.
pub fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let ch = |i: usize| (f32::from(a[i]) + (f32::from(b[i]) - f32::from(a[i])) * t).round() as u8;
    [ch(0), ch(1), ch(2)]
}

/// Countdown text for the recording pill: remaining time rounded up to whole seconds, `m:ss`.
pub fn countdown_text(remaining_ms: u32) -> String {
    let secs = remaining_ms.div_ceil(1000);
    format!("{}:{:02}", secs / 60, secs % 60)
}
