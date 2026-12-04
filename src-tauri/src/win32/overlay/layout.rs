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

#[cfg(test)]
mod tests {
    use super::*;

    const MONITOR: PhysRect = PhysRect::new(0, 0, 1920, 1200);

    fn region(rect: PhysRect, dpi: u32) -> ChromeLayout {
        chrome_layout(rect, MONITOR, dpi, WindowKind::Region, "Ctrl+Alt+1")
    }

    fn handle(layout: &ChromeLayout, h: Handle) -> Option<PhysRect> {
        layout.handles.iter().find(|(x, _)| *x == h).map(|(_, r)| *r)
    }

    fn center(r: PhysRect) -> (i32, i32) {
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    #[test]
    fn scale_rounds_to_nearest() {
        assert_eq!(scale_px(24, 96), 24);
        assert_eq!(scale_px(24, 144), 36);
        assert_eq!(scale_px(2, 120), 3);
        assert_eq!(scale_px(1, 120), 1);
        assert_eq!(scale_px(8, 192), 16);
        assert_eq!(dpi_scale(144), 1.5);
    }

    #[test]
    fn proximity_at_23_24_25_px() {
        let rect = PhysRect::new(500, 400, 300, 200);
        let (last_x, last_y) = (rect.right() - 1, rect.bottom() - 1);
        assert!(is_near(rect, (600, 500), 96), "inside");
        for (d, near) in [(0, true), (23, true), (24, true), (25, false), (200, false)] {
            assert_eq!(is_near(rect, (last_x + d, 500), 96), near, "right +{d}");
            assert_eq!(is_near(rect, (rect.x - d, 500), 96), near, "left -{d}");
            assert_eq!(is_near(rect, (600, rect.y - d), 96), near, "top -{d}");
            assert_eq!(is_near(rect, (600, last_y + d), 96), near, "bottom +{d}");
        }
        // Corners use the same square zone.
        assert!(is_near(rect, (rect.x - 24, rect.y - 24), 96));
        assert!(!is_near(rect, (rect.x - 25, rect.y - 24), 96));
        // 150% DPI: the zone is 36 physical px.
        assert!(is_near(rect, (last_x + 36, 500), 144));
        assert!(!is_near(rect, (last_x + 37, 500), 144));
    }

    #[test]
    fn layout_normal_region() {
        let rect = PhysRect::new(400, 300, 600, 400);
        let l = region(rect, 96);
        assert_eq!(l.tint, rect);
        assert_eq!(l.border, Ring { outer: rect.inflate(2), inner: rect });
        let band = l.band.unwrap();
        assert_eq!(band.outer.x, rect.x - 5);
        assert_eq!(band.inner.x, rect.x + 3);
        assert_eq!(band.inner.x - band.outer.x, 8, "about 8 px straddling the border");
        assert!(band.contains(rect.x - 1, rect.y + 50) && !band.contains(rect.x + 20, rect.y + 50));

        assert_eq!(l.handles.len(), 8);
        assert_eq!(center(handle(&l, Handle::TopLeft).unwrap()), (rect.x, rect.y));
        assert_eq!(center(handle(&l, Handle::BottomRight).unwrap()), (rect.right(), rect.bottom()));
        assert_eq!(center(handle(&l, Handle::Top).unwrap()), (rect.x + 300, rect.y));
        assert_eq!(center(handle(&l, Handle::Left).unwrap()), (rect.x, rect.y + 200));

        // X and pill hang off the outer right edge, top aligned, X above the pill.
        assert!(!l.pill_inside);
        assert_eq!(l.pill.x, rect.right() + 2 + 8);
        assert_eq!(l.close.y, rect.y);
        assert!(l.close.x >= l.pill.x && l.close.right() <= l.pill.right());
        assert_eq!(l.pill.y, l.close.bottom() + 6);
        assert!(l.close.intersect(&handle(&l, Handle::TopRight).unwrap()).is_none());
        assert!(l.pill.intersect(&handle(&l, Handle::Right).unwrap()).is_none());

        // Indicators: bottom-left spinner, bottom-right badge, both inside.
        assert_eq!((l.spinner.x, l.spinner.bottom()), (rect.x + 8, rect.bottom() - 8));
        assert_eq!((l.alert.right(), l.alert.bottom()), (rect.right() - 8, rect.bottom() - 8));

        // Recording pill floats above the top edge, centred.
        assert!(!l.rec_inside);
        assert_eq!(l.rec.bottom(), rect.y - 2 - 8);
        assert_eq!(l.rec.x + l.rec.w / 2, rect.x + rect.w / 2);
    }

    #[test]
    fn layout_flush_right_edge_moves_pill_inside() {
        let rect = PhysRect::new(1320, 300, 600, 400);
        let l = region(rect, 96);
        assert!(l.pill_inside);
        assert!(l.pill.right() <= rect.right() - 8 && l.pill.x >= rect.x);
        assert!(l.close.right() <= MONITOR.right() && l.close.y == rect.y + 8);
        assert!(l.close.intersect(&handle(&l, Handle::TopRight).unwrap()).is_none());
        assert!(MONITOR.intersect(&l.pill) == Some(l.pill));

        // One pixel of room short of the pill width still flips it inside; enough room keeps it out.
        let col = l.pill.w + 2 + 8 + 4;
        let just_fits = PhysRect::new(1920 - col - 600, 300, 600, 400);
        assert!(!region(just_fits, 96).pill_inside);
        let just_short = PhysRect::new(1920 - col - 600 + 1, 300, 600, 400);
        assert!(region(just_short, 96).pill_inside);
    }

    #[test]
    fn layout_keeps_column_and_rec_pill_on_the_monitor() {
        // Frame at the very bottom: the column slides up instead of falling off.
        let low = PhysRect::new(200, 1100, 300, 100);
        let l = region(low, 96);
        assert!(l.pill.bottom() <= MONITOR.bottom() - 4);
        assert!(l.close.y < low.y);
        // Frame at the very top: the recording pill moves inside.
        let high = PhysRect::new(200, 0, 300, 200);
        let l = region(high, 96);
        assert!(l.rec_inside);
        assert_eq!(l.rec.y, high.y + 8);
        // Frame hugging the left edge: recording pill stays on screen.
        let left = PhysRect::new(0, 300, 48, 48);
        assert!(region(left, 96).rec.x >= 4);
    }

    #[test]
    fn layout_fullscreen() {
        let l = chrome_layout(MONITOR, MONITOR, 96, WindowKind::Fullscreen, "Ctrl+Alt+1");
        assert!(l.handles.is_empty());
        assert!(l.band.is_none());
        assert_eq!(l.border, Ring { outer: MONITOR, inner: MONITOR.inflate(-2) });
        assert_eq!(l.tint, MONITOR.inflate(-2));
        assert!(l.pill_inside && l.rec_inside);
        for r in [l.close, l.pill, l.spinner, l.alert, l.rec] {
            assert_eq!(MONITOR.intersect(&r), Some(r), "{r:?} is on the monitor");
        }
        assert!(l.pill.right() <= MONITOR.right() - 8);
        assert!(l.alert.intersect(&l.pill).is_none());

        // A second monitor to the left of the primary, with negative coordinates.
        let second = PhysRect::new(-2560, -200, 2560, 1440);
        let l = chrome_layout(second, second, 144, WindowKind::Fullscreen, "");
        for r in [l.close, l.pill, l.spinner, l.alert, l.rec] {
            assert_eq!(second.intersect(&r), Some(r));
        }
    }

    #[test]
    fn layout_tiny_frame() {
        let rect = PhysRect::new(600, 500, 48, 48);
        let l = region(rect, 96);
        // Only the corner handles fit.
        assert_eq!(l.handles.len(), 4);
        assert!(l.handles.iter().all(|(h, _)| h.is_corner()));
        for (i, (_, a)) in l.handles.iter().enumerate() {
            for (_, b) in &l.handles[i + 1..] {
                assert!(a.intersect(b).is_none(), "corner hit areas do not overlap");
            }
        }
        // Indicators still fit inside without overlapping.
        assert_eq!(rect.intersect(&l.spinner), Some(l.spinner));
        assert_eq!(rect.intersect(&l.alert), Some(l.alert));
        assert!(l.spinner.intersect(&l.alert).is_none());
        assert!(!l.pill_inside);

        // Wide but short: top / bottom grips only.
        let l = region(PhysRect::new(600, 500, 300, 48), 96);
        assert!(handle(&l, Handle::Top).is_some() && handle(&l, Handle::Bottom).is_some());
        assert!(handle(&l, Handle::Left).is_none() && handle(&l, Handle::Right).is_none());

        // Tiny frame flush right: the inside column stays on the monitor.
        let l = region(PhysRect::new(1872, 500, 48, 48), 96);
        assert!(l.pill_inside);
        assert!(l.pill.right() <= MONITOR.right() - 4 && l.close.x >= 0);
    }

    #[test]
    fn layout_scales_with_dpi() {
        let rect = PhysRect::new(400, 300, 600, 400);
        let big = PhysRect::new(0, 0, 2880, 1800);
        let l1 = chrome_layout(rect, big, 96, WindowKind::Region, "Ctrl+Alt+1");
        let l15 = chrome_layout(rect, big, 144, WindowKind::Region, "Ctrl+Alt+1");
        assert_eq!(l15.border.outer, rect.inflate(3));
        assert_eq!(handle(&l1, Handle::TopLeft).unwrap().w, 16);
        assert_eq!(handle(&l15, Handle::TopLeft).unwrap().w, 24);
        assert_eq!(center(handle(&l15, Handle::TopLeft).unwrap()), (rect.x, rect.y));
        assert_eq!((l1.close.w, l15.close.w), (24, 36));
        assert_eq!((l1.pill.w, l15.pill.w), (36, 54));
        assert_eq!(l15.pill.x, rect.right() + 3 + 12);
        // Every part is rounded on its own, so the total is 1.5x only to within a few px.
        assert!((l15.pill.h * 2 - l1.pill.h * 3).abs() <= 12, "{} vs {}", l15.pill.h, l1.pill.h);
        assert_eq!((l1.spinner.w, l15.spinner.w), (22, 33));
        assert_eq!(l15.spinner.x, rect.x + 12);
        assert_eq!(l15.pill_parts.camera.w, 42);
        assert_eq!(min_frame_size(144), 72);
    }

    #[test]
    fn pill_grows_with_the_hint() {
        assert!(hint_lines("").is_empty());
        assert_eq!(hint_lines("Ctrl+Alt+1"), ["Ctrl", "Alt", "1"]);
        assert_eq!(hint_lines("Ctrl+Alt+Shift+PrintScreen"), ["Ctrl", "Alt", "Shift", "PrtSc"]);
        assert_eq!(hint_lines("Ctrl++"), ["Ctrl", "+"]);
        assert_eq!(hint_lines("Ctrl+Backspace"), ["Ctrl", "Bksp"]);

        let none = pill_layout(96, "");
        let three = pill_layout(96, "Ctrl+Alt+1");
        let four = pill_layout(96, "Ctrl+Alt+Shift+1");
        assert!(none.hint.is_empty());
        assert_eq!(three.hint.h, 33);
        assert_eq!(four.size.1 - three.size.1, 11);
        assert!(none.size.1 < three.size.1);
        assert!(three.camera.bottom() <= three.hint.y && three.hint.bottom() <= three.record.y);
        assert_eq!(three.size.1, three.record.bottom() + 4);
    }

    #[test]
    fn hit_zones() {
        let pill = pill_layout(96, "Ctrl+Alt+1");
        let (cx, cy) = center(pill.camera);
        assert_eq!(pill.zone_at(cx, cy), Some(Zone::Camera));
        let (rx, ry) = center(pill.record);
        assert_eq!(pill.zone_at(rx, ry), Some(Zone::Record));
        let (hx, hy) = center(pill.hint);
        assert_eq!(pill.zone_at(hx, hy), None, "the hint text is not a button");
        assert_eq!(pill.zone_at(-1, cy), None);
        assert_eq!(pill.zone_at(cx, pill.size.1 + 3), None);

        let rec = rec_layout(96);
        let (sx, sy) = center(rec.stop);
        assert_eq!(rec.zone_at(sx, sy), Some(Zone::Stop));
        assert_eq!(rec.zone_at(rec.dot.x, sy), None);
        assert!(rec.text.right() <= rec.stop.x && rec.dot.right() <= rec.text.x);
        assert!(rec.stop.right() <= rec.size.0);

        // Screen-space hit rects of a frame: each handle is found at its own corner only.
        let rect = PhysRect::new(400, 300, 600, 400);
        let l = region(rect, 96);
        let hit = |x: i32, y: i32| l.handles.iter().find(|(_, r)| r.contains(x, y)).map(|(h, _)| *h);
        assert_eq!(hit(rect.x, rect.y), Some(Handle::TopLeft));
        assert_eq!(hit(rect.right() + 5, rect.bottom() - 5), Some(Handle::BottomRight));
        assert_eq!(hit(rect.x + 300, rect.bottom()), Some(Handle::Bottom));
        assert_eq!(hit(rect.x + 100, rect.y), None, "plain border is the move band, not a handle");
        assert!(l.band.unwrap().contains(rect.x + 100, rect.y));
        assert_eq!(hit(rect.x + 300, rect.y + 200), None, "interior");
        assert!(!l.band.unwrap().contains(rect.x + 300, rect.y + 200));
        assert!(l.keep_alive().contains(l.pill.x + 2, l.pill.bottom() - 1));
        assert!(l.keep_alive().contains(l.close.x, l.close.bottom() + 3), "gap between X and pill");
    }

    #[test]
    fn visibility_by_state() {
        let idle = FrameIndicators::default();
        let rest = part_visibility(WindowKind::Region, true, false, idle, true);
        assert_eq!(rest, PartVisibility { tint: true, border: true, ..Default::default() });

        let near = part_visibility(WindowKind::Region, true, true, idle, true);
        assert!(near.band && near.handles && near.close && near.pill);
        assert!(!near.spinner && !near.alert && !near.rec);

        let full = part_visibility(WindowKind::Fullscreen, true, true, idle, true);
        assert!(!full.band && !full.handles && full.close && full.pill);

        let busy = FrameIndicators { spinner: true, alert: true, recording: Some((7000, 15000)) };
        let rest_busy = part_visibility(WindowKind::Region, true, false, busy, false);
        assert!(rest_busy.spinner && rest_busy.alert && rest_busy.rec && !rest_busy.tint && !rest_busy.close);

        assert_eq!(part_visibility(WindowKind::Region, false, true, busy, true), PartVisibility::default());
    }

    #[test]
    fn resize_respects_minimum_and_bounds() {
        let start = PhysRect::new(100, 100, 200, 150);
        let b = MONITOR;
        assert_eq!(resize_rect(start, Handle::BottomRight, 50, 30, 48, b), PhysRect::new(100, 100, 250, 180));
        assert_eq!(resize_rect(start, Handle::TopLeft, -20, 10, 48, b), PhysRect::new(80, 110, 220, 140));
        assert_eq!(resize_rect(start, Handle::Right, 40, 999, 48, b), PhysRect::new(100, 100, 240, 150));
        assert_eq!(resize_rect(start, Handle::Top, 999, -40, 48, b), PhysRect::new(100, 60, 200, 190));
        // Dragging past the opposite edge stops at the minimum size, anchored on that edge.
        assert_eq!(resize_rect(start, Handle::BottomRight, -500, -500, 48, b), PhysRect::new(100, 100, 48, 48));
        assert_eq!(resize_rect(start, Handle::TopLeft, 500, 500, 48, b), PhysRect::new(252, 202, 48, 48));
        assert_eq!(resize_rect(start, Handle::Left, 500, 0, 72, b), PhysRect::new(228, 100, 72, 150));
        // Edges stop at the desktop bounds.
        assert_eq!(resize_rect(start, Handle::BottomRight, 5000, 5000, 48, b), PhysRect::new(100, 100, 1820, 1100));
        assert_eq!(resize_rect(start, Handle::TopLeft, -5000, -5000, 48, b), PhysRect::new(0, 0, 300, 250));
    }

    #[test]
    fn move_stays_on_the_virtual_desktop() {
        let start = PhysRect::new(100, 100, 200, 150);
        // Two monitors side by side: moving across the seam is free.
        let desktop = PhysRect::new(-1920, 0, 3840, 1200);
        assert_eq!(move_rect(start, -800, 20, desktop), PhysRect::new(-700, 120, 200, 150));
        assert_eq!(move_rect(start, -5000, -5000, desktop), PhysRect::new(-1920, 0, 200, 150));
        assert_eq!(move_rect(start, 5000, 5000, desktop), PhysRect::new(1720, 1050, 200, 150));
        // A rect larger than the bounds pins to the top-left.
        let huge = PhysRect::new(0, 0, 5000, 100);
        assert_eq!(move_rect(huge, 30, 30, desktop).x, -1920);
    }

    #[test]
    fn rect_difference() {
        let a = PhysRect::new(0, 0, 100, 100);
        assert_eq!(rect_diff(a, PhysRect::new(200, 200, 10, 10)), vec![a]);
        assert!(rect_diff(a, a).is_empty());
        assert!(rect_diff(a, a.inflate(5)).is_empty());
        let pieces = rect_diff(a, PhysRect::new(25, 25, 50, 50));
        assert_eq!(pieces.len(), 4);
        assert_eq!(pieces.iter().map(|r| r.w * r.h).sum::<i32>(), 100 * 100 - 50 * 50);
        for (i, p) in pieces.iter().enumerate() {
            assert!(p.intersect(&PhysRect::new(25, 25, 50, 50)).is_none());
            for q in &pieces[i + 1..] {
                assert!(p.intersect(q).is_none());
            }
        }
        // Growing a selection to the right leaves one strip to repaint.
        assert_eq!(rect_diff(PhysRect::new(0, 0, 120, 100), a), vec![PhysRect::new(100, 0, 20, 100)]);
        assert_eq!(union(a, PhysRect::new(50, 50, 100, 100)), PhysRect::new(0, 0, 150, 150));
        assert_eq!(union(PhysRect::default(), a), a);
    }

    #[test]
    fn selection_rules() {
        let desktop = PhysRect::new(-1920, 0, 3840, 1200);
        assert_eq!(selection_rect((10, 20), (110, 80), desktop), Some(PhysRect::new(10, 20, 100, 60)));
        // Any drag direction gives the same rect.
        assert_eq!(selection_rect((110, 80), (10, 20), desktop), Some(PhysRect::new(10, 20, 100, 60)));
        // Shorter than 3 px on a side cancels.
        assert_eq!(selection_rect((10, 20), (12, 80), desktop), None);
        assert_eq!(selection_rect((10, 20), (110, 22), desktop), None);
        assert_eq!(selection_rect((10, 20), (10, 20), desktop), None);
        assert_eq!(selection_rect((10, 20), (13, 23), desktop), Some(PhysRect::new(10, 20, 3, 3)));
        // Clipped to the desktop, negative coordinates included.
        assert_eq!(selection_rect((-2000, -50), (-1800, 100), desktop), Some(PhysRect::new(-1920, 0, 120, 100)));

        assert_eq!(path_bounds(&[], desktop), None);
        assert_eq!(path_bounds(&[(5, 5), (6, 5)], desktop), None);
        assert_eq!(path_bounds(&[(5, 9), (40, 5), (20, 30)], desktop), Some(PhysRect::new(5, 5, 36, 26)));
    }

    #[test]
    fn opacity_colour_and_countdown_helpers() {
        assert_eq!(fill_alpha(0.08), 20);
        assert_eq!(fill_alpha(0.0), 0);
        assert_eq!(fill_alpha(0.9), 77, "clamped to 30%");
        assert_eq!(border_alpha(0.85), 217);
        assert_eq!(border_alpha(0.1), 102, "clamped to 40%");
        assert_eq!(border_alpha(1.0), 255);
        assert_eq!(mix_rgb([0, 100, 200], [100, 200, 0], 0.5), [50, 150, 100]);
        assert_eq!(mix_rgb([1, 2, 3], [9, 9, 9], 0.0), [1, 2, 3]);
        assert_eq!(countdown_text(7000), "0:07");
        assert_eq!(countdown_text(6001), "0:07");
        assert_eq!(countdown_text(0), "0:00");
        assert_eq!(countdown_text(75_000), "1:15");
    }
}
