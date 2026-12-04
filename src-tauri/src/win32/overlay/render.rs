//! Sprite rendering for frame chrome: anti-aliased shapes with `tiny-skia`, monospace text with
//! `fontdue`. Everything is drawn in Stone Islands tokens (PRD §3.1) and scaled by monitor DPI.
//! Output is a premultiplied RGBA pixmap; `bgra_bytes` converts it for `UpdateLayeredWindow`.

use fontdue::{Font, FontSettings};
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::ipc::PhysRect;

use super::layout::{dpi_scale, Handle, PillLayout, RecLayout, Zone};

pub const SURFACE: [u8; 3] = [0x1b, 0x1b, 0x21];
pub const RAISED: [u8; 3] = [0x25, 0x25, 0x2a];
pub const OVERLAY: [u8; 3] = [0x30, 0x2f, 0x36];
pub const TEXT: [u8; 3] = [0xf0, 0xf0, 0xf9];
pub const FAINT: [u8; 3] = [0x8d, 0x8d, 0x97];
pub const ACCENT: [u8; 3] = [0x9c, 0xcb, 0xf2];
pub const OK: [u8; 3] = [0x7f, 0xc8, 0xa0];
pub const WARN: [u8; 3] = [0xe5, 0xb5, 0x67];
pub const ALERT: [u8; 3] = [0xf0, 0x8a, 0x80];

/// Icon stroke width in logical px.
const ICON_STROKE: f32 = 1.75;
/// Opacity of the hairline around dark surfaces (`--line`).
const HAIRLINE_ALPHA: f32 = 0.10;

/// The monospace face used for the hotkey hint, the countdown and the size label.
pub struct Fonts {
    mono: Option<Font>,
}

impl Fonts {
    /// Load a system monospace font. Text is simply left out when none can be read.
    pub fn load() -> Self {
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into());
        let mono = ["consola.ttf", "CascadiaMono.ttf", "cour.ttf", "lucon.ttf", "segoeui.ttf"]
            .iter()
            .filter_map(|file| std::fs::read(format!("{windir}\\Fonts\\{file}")).ok())
            .find_map(|bytes| Font::from_bytes(bytes, FontSettings::default()).ok());
        if mono.is_none() {
            tracing::warn!("no monospace system font could be loaded; overlay text is disabled");
        }
        Self { mono }
    }

    pub fn has_text(&self) -> bool {
        self.mono.is_some()
    }

    /// Advance width of `text` at `px`.
    pub fn width(&self, text: &str, px: f32) -> f32 {
        match &self.mono {
            Some(font) => text.chars().map(|c| font.metrics(c, px).advance_width).sum(),
            None => 0.0,
        }
    }

    /// Height of a capital letter at `px` (used to centre text optically).
    fn cap_height(&self, px: f32) -> f32 {
        match &self.mono {
            Some(font) => font.metrics('H', px).height as f32,
            None => 0.0,
        }
    }

    /// Draw `text` with its left edge at `x` and its baseline at `baseline`.
    pub fn draw(&self, pm: &mut Pixmap, text: &str, x: f32, baseline: f32, px: f32, rgb: [u8; 3]) {
        let Some(font) = &self.mono else { return };
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let data = pm.data_mut();
        let mut pen = x;
        for ch in text.chars() {
            let (m, coverage) = font.rasterize(ch, px);
            let gx = pen.round() as i32 + m.xmin;
            let gy = baseline.round() as i32 - m.ymin - m.height as i32;
            for row in 0..m.height as i32 {
                let py = gy + row;
                if py < 0 || py >= ph {
                    continue;
                }
                for col in 0..m.width as i32 {
                    let px_x = gx + col;
                    if px_x < 0 || px_x >= pw {
                        continue;
                    }
                    let a = u32::from(coverage[(row * m.width as i32 + col) as usize]);
                    if a == 0 {
                        continue;
                    }
                    // Source-over on premultiplied RGBA.
                    let i = ((py * pw + px_x) * 4) as usize;
                    for (k, c) in rgb.iter().enumerate() {
                        let src = u32::from(*c) * a / 255;
                        data[i + k] = (src + u32::from(data[i + k]) * (255 - a) / 255) as u8;
                    }
                    data[i + 3] = (a + u32::from(data[i + 3]) * (255 - a) / 255) as u8;
                }
            }
            pen += m.advance_width;
        }
    }

    /// Draw `text` centred in `area` (pixmap coordinates).
    pub fn draw_centered(&self, pm: &mut Pixmap, text: &str, area: PhysRect, px: f32, rgb: [u8; 3]) {
        let x = area.x as f32 + (area.w as f32 - self.width(text, px)) / 2.0;
        let baseline = area.y as f32 + (area.h as f32 + self.cap_height(px)) / 2.0;
        self.draw(pm, text, x, baseline, px, rgb);
    }
}

fn paint(rgb: [u8; 3], alpha: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(rgb[0], rgb[1], rgb[2], (alpha.clamp(0.0, 1.0) * 255.0).round() as u8);
    p.anti_alias = true;
    p
}

fn stroke(width: f32) -> Stroke {
    Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() }
}

fn fill(pm: &mut Pixmap, path: Option<Path>, rgb: [u8; 3], alpha: f32) {
    if let Some(path) = path {
        pm.fill_path(&path, &paint(rgb, alpha), FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_stroke(pm: &mut Pixmap, path: Option<Path>, rgb: [u8; 3], alpha: f32, width: f32) {
    if let Some(path) = path {
        pm.stroke_path(&path, &paint(rgb, alpha), &stroke(width), Transform::identity(), None);
    }
}

/// Rectangle with corner radius `r` (clamped to a full pill).
fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    if r <= 0.01 {
        return Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect);
    }
    // Cubic approximation of a quarter circle.
    let k = r * 0.552_284_8;
    let (l, t, rt, b) = (x, y, x + w, y + h);
    let mut pb = PathBuilder::new();
    pb.move_to(l + r, t);
    pb.line_to(rt - r, t);
    pb.cubic_to(rt - r + k, t, rt, t + r - k, rt, t + r);
    pb.line_to(rt, b - r);
    pb.cubic_to(rt, b - r + k, rt - r + k, b, rt - r, b);
    pb.line_to(l + r, b);
    pb.cubic_to(l + r - k, b, l, b - r + k, l, b - r);
    pb.line_to(l, t + r);
    pb.cubic_to(l, t + r - k, l + r - k, t, l + r, t);
    pb.close();
    pb.finish()
}

fn circle(cx: f32, cy: f32, r: f32) -> Option<Path> {
    PathBuilder::from_circle(cx, cy, r.max(0.1))
}

/// Open arc from `start` sweeping `sweep` degrees clockwise (0 = 3 o'clock).
fn arc(cx: f32, cy: f32, r: f32, start: f32, sweep: f32) -> Option<Path> {
    let steps = (sweep.abs() / 6.0).ceil().max(1.0) as i32;
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let a = (start + sweep * i as f32 / steps as f32).to_radians();
        let (x, y) = (cx + r * a.cos(), cy + r * a.sin());
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    pb.finish()
}

fn line(x0: f32, y0: f32, x1: f32, y1: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    pb.finish()
}

fn new_pixmap(w: i32, h: i32) -> Pixmap {
    // `Pixmap::new` only refuses a zero or overflowing size, which the clamp rules out.
    Pixmap::new(w.clamp(1, 4096) as u32, h.clamp(1, 4096) as u32).expect("pixmap size is clamped to a valid range")
}

/// Dark island surface with the `--line` hairline, as a pill / circle filling `w` x `h`.
fn island(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, rgb: [u8; 3]) {
    let r = w.min(h) / 2.0;
    fill(pm, rounded_rect(x, y, w, h, r), rgb, 1.0);
    draw_stroke(pm, rounded_rect(x + 0.5, y + 0.5, w - 1.0, h - 1.0, r), TEXT, HAIRLINE_ALPHA, 1.0);
}

fn button_tone(zone: Zone, hover: Option<Zone>, pressed: Option<Zone>) -> Option<[u8; 3]> {
    if pressed == Some(zone) {
        Some(RAISED)
    } else if hover == Some(zone) {
        Some(OVERLAY)
    } else {
        None
    }
}

fn rect_center(r: PhysRect) -> (f32, f32) {
    (r.x as f32 + r.w as f32 / 2.0, r.y as f32 + r.h as f32 / 2.0)
}

/// A resize handle: white square (corners) or short white bar (edges) with a 1 px dark rim,
/// centred in a nearly invisible hit area that makes it easier to grab.
pub fn handle_sprite(handle: Handle, w: i32, h: i32, dpi: u32) -> Pixmap {
    let s = dpi_scale(dpi);
    let mut pm = new_pixmap(w, h);
    // Alpha 1/255 everywhere: invisible, but layered windows only hit-test non-zero pixels.
    for px in pm.data_mut().chunks_exact_mut(4) {
        px.copy_from_slice(&[0, 0, 0, 1]);
    }
    let rim = (1.0 * s).round().max(1.0);
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let (vw, vh, radius) = if handle.is_corner() {
        ((8.0 * s).round(), (8.0 * s).round(), 0.0)
    } else if matches!(handle, Handle::Top | Handle::Bottom) {
        ((14.0 * s).round(), (5.0 * s).round(), 3.0 * s)
    } else {
        ((5.0 * s).round(), (14.0 * s).round(), 3.0 * s)
    };
    let (x, y) = ((cx - vw / 2.0).round(), (cy - vh / 2.0).round());
    if handle.is_corner() {
        // Pixel-aligned and not anti-aliased so the square stays crisp.
        let mut dark = paint(SURFACE, 0.85);
        dark.anti_alias = false;
        let mut white = paint([255, 255, 255], 1.0);
        white.anti_alias = false;
        if let Some(r) = Rect::from_xywh(x - rim, y - rim, vw + 2.0 * rim, vh + 2.0 * rim) {
            pm.fill_rect(r, &dark, Transform::identity(), None);
        }
        if let Some(r) = Rect::from_xywh(x, y, vw, vh) {
            pm.fill_rect(r, &white, Transform::identity(), None);
        }
    } else {
        fill(&mut pm, rounded_rect(x - rim, y - rim, vw + 2.0 * rim, vh + 2.0 * rim, radius + rim), SURFACE, 0.85);
        fill(&mut pm, rounded_rect(x, y, vw, vh, radius), [255, 255, 255], 1.0);
    }
    pm
}

/// The round `X` button.
pub fn close_sprite(size: i32, dpi: u32, hover: bool, pressed: bool) -> Pixmap {
    let s = dpi_scale(dpi);
    let mut pm = new_pixmap(size, size);
    let tone = if pressed { RAISED } else if hover { OVERLAY } else { SURFACE };
    island(&mut pm, 0.0, 0.0, size as f32, size as f32, tone);
    let c = size as f32 / 2.0;
    let d = 4.2 * s;
    let ink = if hover || pressed { TEXT } else { [0xab, 0xab, 0xb3] };
    draw_stroke(&mut pm, line(c - d, c - d, c + d, c + d), ink, 1.0, ICON_STROKE * s);
    draw_stroke(&mut pm, line(c + d, c - d, c - d, c + d), ink, 1.0, ICON_STROKE * s);
    pm
}

fn camera_icon(pm: &mut Pixmap, cx: f32, cy: f32, s: f32) {
    let (bw, bh) = (15.0 * s, 10.5 * s);
    let (x, y) = (cx - bw / 2.0, cy - bh / 2.0 + 1.25 * s);
    let width = ICON_STROKE * s;
    draw_stroke(pm, rounded_rect(x, y, bw, bh, 2.5 * s), TEXT, 1.0, width);
    // Viewfinder hump on top of the body.
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 3.6 * s, y);
    pb.line_to(cx - 2.2 * s, y - 2.4 * s);
    pb.line_to(cx + 2.2 * s, y - 2.4 * s);
    pb.line_to(cx + 3.6 * s, y);
    draw_stroke(pm, pb.finish(), TEXT, 1.0, width);
    draw_stroke(pm, circle(cx, y + bh / 2.0, 2.7 * s), TEXT, 1.0, width);
}

/// The action pill: camera button, stacked hotkey hint, record button.
pub fn pill_sprite(parts: &PillLayout, dpi: u32, hover: Option<Zone>, pressed: Option<Zone>, fonts: &Fonts) -> Pixmap {
    let s = dpi_scale(dpi);
    let (w, h) = parts.size;
    let mut pm = new_pixmap(w, h);
    island(&mut pm, 0.0, 0.0, w as f32, h as f32, SURFACE);

    let (cx, cy) = rect_center(parts.camera);
    if let Some(tone) = button_tone(Zone::Camera, hover, pressed) {
        fill(&mut pm, circle(cx, cy, parts.camera.w as f32 / 2.0), tone, 1.0);
    }
    camera_icon(&mut pm, cx, cy, s);

    if !parts.hint_lines.is_empty() && fonts.has_text() {
        // Shrink the type until the widest line fits the pill.
        let room = w as f32 - 6.0 * s;
        let mut px = 9.5 * s;
        let widest = parts.hint_lines.iter().map(|l| fonts.width(l, px)).fold(0.0, f32::max);
        if widest > room {
            px *= room / widest;
        }
        for (i, text) in parts.hint_lines.iter().enumerate() {
            let slot = PhysRect::new(0, parts.hint.y + i as i32 * parts.line_height, w, parts.line_height);
            fonts.draw_centered(&mut pm, text, slot, px, FAINT);
        }
    }

    let (rx, ry) = rect_center(parts.record);
    if let Some(tone) = button_tone(Zone::Record, hover, pressed) {
        fill(&mut pm, circle(rx, ry, parts.record.w as f32 / 2.0), tone, 1.0);
    }
    fill(&mut pm, circle(rx, ry, 5.0 * s), ALERT, 1.0);
    pm
}

/// Generation spinner: an accent arc turning on a dark disc. `phase` is 0..1 per revolution.
pub fn spinner_sprite(size: i32, dpi: u32, phase: f32) -> Pixmap {
    let s = dpi_scale(dpi);
    let mut pm = new_pixmap(size, size);
    island(&mut pm, 0.0, 0.0, size as f32, size as f32, SURFACE);
    let c = size as f32 / 2.0;
    let r = size as f32 * 0.29;
    draw_stroke(&mut pm, circle(c, c, r), TEXT, 0.12, 2.0 * s);
    draw_stroke(&mut pm, arc(c, c, r, phase * 360.0 - 90.0, 110.0), ACCENT, 1.0, 2.0 * s);
    pm
}

/// Unread-answer badge: a dot that breathes between accent and ok with an expanding ring.
/// `pulse` is 0..1 along one breath.
pub fn alert_sprite(size: i32, dpi: u32, pulse: f32, hover: bool, pressed: bool) -> Pixmap {
    let s = dpi_scale(dpi);
    let mut pm = new_pixmap(size, size);
    let tone = if pressed { RAISED } else if hover { OVERLAY } else { SURFACE };
    island(&mut pm, 0.0, 0.0, size as f32, size as f32, tone);
    let c = size as f32 / 2.0;
    // Triangle wave so the colour eases there and back.
    let swing = 1.0 - (2.0 * pulse - 1.0).abs();
    let colour = super::layout::mix_rgb(ACCENT, OK, swing);
    let ring = size as f32 * (0.20 + 0.18 * pulse);
    draw_stroke(&mut pm, circle(c, c, ring), colour, (1.0 - pulse) * 0.7, 1.5 * s);
    fill(&mut pm, circle(c, c, size as f32 * 0.17), colour, 1.0);
    pm
}

/// Recording pill: pulsing warn dot, countdown, Stop button.
pub fn rec_sprite(
    parts: &RecLayout,
    dpi: u32,
    text: &str,
    pulse: f32,
    hover: bool,
    pressed: bool,
    fonts: &Fonts,
) -> Pixmap {
    let s = dpi_scale(dpi);
    let (w, h) = parts.size;
    let mut pm = new_pixmap(w, h);
    island(&mut pm, 0.0, 0.0, w as f32, h as f32, SURFACE);

    let (dx, dy) = rect_center(parts.dot);
    let swing = 1.0 - (2.0 * pulse - 1.0).abs();
    fill(&mut pm, circle(dx, dy, parts.dot.w as f32 / 2.0), WARN, 0.45 + 0.55 * swing);

    let px = 13.0 * s;
    let baseline = (h as f32 + fonts.cap_height(px)) / 2.0;
    fonts.draw(&mut pm, text, parts.text.x as f32, baseline, px, TEXT);

    let (sx, sy) = rect_center(parts.stop);
    let tone = if pressed { SURFACE } else if hover { OVERLAY } else { RAISED };
    fill(&mut pm, circle(sx, sy, parts.stop.w as f32 / 2.0), tone, 1.0);
    let q = 4.0 * s;
    fill(&mut pm, rounded_rect(sx - q, sy - q, 2.0 * q, 2.0 * q, 1.5 * s), TEXT, 1.0);
    pm
}

/// `W x H` label shown next to the selection rectangle.
pub fn size_label(text: &str, dpi: u32, fonts: &Fonts) -> Pixmap {
    let s = dpi_scale(dpi);
    let px = 12.0 * s;
    let w = (fonts.width(text, px) + 16.0 * s).ceil() as i32;
    let h = (22.0 * s).round() as i32;
    let mut pm = new_pixmap(w, h);
    island(&mut pm, 0.0, 0.0, w as f32, h as f32, OVERLAY);
    fonts.draw_centered(&mut pm, text, PhysRect::new(0, 0, w, h), px, TEXT);
    pm
}

/// Premultiplied BGRA bytes (what GDI layered windows expect) of a pixmap.
pub fn bgra_bytes(pm: &Pixmap) -> Vec<u8> {
    let mut out = pm.data().to_vec();
    for px in out.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::WindowKind;
    use crate::win32::overlay::layout::chrome_layout;

    fn pixel(pm: &Pixmap, x: i32, y: i32) -> [u8; 4] {
        let i = ((y * pm.width() as i32 + x) * 4) as usize;
        let d = pm.data();
        [d[i], d[i + 1], d[i + 2], d[i + 3]]
    }

    fn layout(dpi: u32) -> super::super::layout::ChromeLayout {
        let m = PhysRect::new(0, 0, 2880, 1800);
        chrome_layout(PhysRect::new(400, 300, 600, 400), m, dpi, WindowKind::Region, "Ctrl+Alt+1")
    }

    #[test]
    fn corner_handle_is_a_white_square_with_a_dark_rim() {
        for dpi in [96, 144] {
            let s = dpi_scale(dpi);
            let size = (16.0 * s) as i32;
            let pm = handle_sprite(Handle::TopLeft, size, size, dpi);
            let c = size / 2;
            assert_eq!(pixel(&pm, c, c), [255, 255, 255, 255], "white centre at {dpi} dpi");
            let half = (4.0 * s) as i32;
            // Just outside the white square: the rim, dark and mostly opaque.
            let rim = pixel(&pm, c - half - 1, c);
            assert!(rim[3] > 200 && rim[0] < 40, "{rim:?}");
            // The corner of the sprite is only the hit area.
            assert_eq!(pixel(&pm, 0, 0), [0, 0, 0, 1]);
            assert!(pm.data().chunks_exact(4).all(|p| p[3] > 0), "the whole hit area is clickable");
        }
    }

    #[test]
    fn edge_grips_follow_their_edge() {
        let top = handle_sprite(Handle::Top, 24, 16, 96);
        assert_eq!(pixel(&top, 12, 8), [255, 255, 255, 255]);
        assert_eq!(pixel(&top, 6, 8)[3], 255, "wide along the edge");
        assert_eq!(pixel(&top, 12, 2), [0, 0, 0, 1], "thin across it");
        let left = handle_sprite(Handle::Left, 16, 24, 96);
        assert_eq!(pixel(&left, 8, 6)[3], 255);
        assert_eq!(pixel(&left, 2, 12), [0, 0, 0, 1]);
    }

    #[test]
    fn close_button_is_round_and_lightens_on_hover() {
        let rest = close_sprite(24, 96, false, false);
        let hover = close_sprite(24, 96, true, false);
        assert_eq!(pixel(&rest, 0, 0)[3], 0, "corners are transparent");
        // A spot on the disc away from the X strokes.
        let (r, h) = (pixel(&rest, 12, 4), pixel(&hover, 12, 4));
        assert_eq!(r[3], 255);
        assert_eq!([r[0], r[1], r[2]], SURFACE);
        assert_eq!([h[0], h[1], h[2]], OVERLAY);
        // The centre is where the strokes cross.
        assert!(pixel(&hover, 12, 12)[0] > 200);
    }

    #[test]
    fn pill_draws_buttons_hint_and_hover() {
        let fonts = Fonts::load();
        let l = layout(96);
        let parts = &l.pill_parts;
        let rest = pill_sprite(parts, 96, None, None, &fonts);
        assert_eq!((rest.width() as i32, rest.height() as i32), parts.size);
        assert_eq!(pixel(&rest, 0, 0)[3], 0, "pill ends are rounded");

        // Record dot uses the alert token.
        let (rx, ry) = (parts.record.x + parts.record.w / 2, parts.record.y + parts.record.h / 2);
        let dot = pixel(&rest, rx, ry);
        assert_eq!([dot[0], dot[1], dot[2]], ALERT);

        // Hovering the camera lightens its button only.
        let hover = pill_sprite(parts, 96, Some(Zone::Camera), None, &fonts);
        let probe = (parts.camera.x + parts.camera.w / 2, parts.camera.y + 2);
        assert_eq!(pixel(&rest, probe.0, probe.1)[..3], SURFACE);
        assert_eq!(pixel(&hover, probe.0, probe.1)[..3], OVERLAY);
        assert_eq!(pixel(&hover, rx, parts.record.y + 2)[..3], SURFACE);

        if fonts.has_text() {
            let inked = |pm: &Pixmap| {
                let r = parts.hint;
                (r.y..r.bottom())
                    // Skip the outermost columns: the pill's hairline runs there.
                    .flat_map(|y| (r.x + 3..r.right() - 3).map(move |x| (x, y)))
                    .filter(|&(x, y)| pixel(pm, x, y)[..3] != SURFACE)
                    .count()
            };
            assert!(inked(&rest) > 20, "the hint is drawn");
            let mut bare = parts.clone();
            bare.hint_lines.clear();
            assert_eq!(inked(&pill_sprite(&bare, 96, None, None, &fonts)), 0);
        }
    }

    #[test]
    fn animated_sprites_change_with_phase() {
        let a = spinner_sprite(22, 96, 0.0);
        let b = spinner_sprite(22, 96, 0.5);
        assert_ne!(a.data(), b.data());
        assert_eq!(pixel(&a, 11, 11)[..3], SURFACE);
        let has_accent = |pm: &Pixmap| pm.data().chunks_exact(4).any(|p| p[..3] == ACCENT);
        assert!(has_accent(&a) && has_accent(&b));

        let quiet = alert_sprite(22, 96, 0.0, false, false);
        let mid = alert_sprite(22, 96, 0.5, false, false);
        assert_eq!(pixel(&quiet, 11, 11)[..3], ACCENT);
        assert_eq!(pixel(&mid, 11, 11)[..3], OK);
        assert_ne!(quiet.data(), mid.data());
    }

    #[test]
    fn recording_pill_shows_countdown_and_stop() {
        let fonts = Fonts::load();
        let l = layout(144);
        let parts = &l.rec_parts;
        let a = rec_sprite(parts, 144, "0:07", 0.5, false, false, &fonts);
        assert_eq!((a.width() as i32, a.height() as i32), parts.size);
        let (sx, sy) = (parts.stop.x + parts.stop.w / 2, parts.stop.y + parts.stop.h / 2);
        assert_eq!(pixel(&a, sx, sy)[..3], TEXT, "stop square");
        let (dx, dy) = (parts.dot.x + parts.dot.w / 2, parts.dot.y + parts.dot.h / 2);
        assert_eq!(pixel(&a, dx, dy)[..3], WARN, "dot is fully warn at the peak");
        if fonts.has_text() {
            let b = rec_sprite(parts, 144, "0:06", 0.5, false, false, &fonts);
            assert_ne!(a.data(), b.data());
        }
    }

    #[test]
    fn label_and_bgra_conversion() {
        let fonts = Fonts::load();
        let label = size_label("640 × 480", 96, &fonts);
        assert_eq!(label.height(), 22);
        if fonts.has_text() {
            assert!(label.width() > 60);
            assert!(fonts.width("0:07", 13.0) > 0.0);
        }
        let mut pm = new_pixmap(2, 1);
        pm.data_mut().copy_from_slice(&[10, 20, 30, 255, 1, 2, 3, 4]);
        assert_eq!(bgra_bytes(&pm), vec![30, 20, 10, 255, 3, 2, 1, 4]);
    }
}
