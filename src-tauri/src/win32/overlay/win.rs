//! Thin Win32 helpers shared by the frame windows and the selection overlay.

use tiny_skia::Pixmap;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateCompatibleDC, CreateDIBSection, CreateRectRgn, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromPoint, MonitorFromRect, ReleaseDC, SelectObject, SetWindowRgn, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    RGN_DIFF,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetMessagePos, GetSystemMetrics, UpdateLayeredWindow, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, ULW_ALPHA,
};

use crate::ipc::PhysRect;

use super::layout::Ring;
use super::render::bgra_bytes;

pub const FRAME_CLASS: PCWSTR = w!("SnipaFramePart");
pub const SELECTION_CLASS: PCWSTR = w!("SnipaSelection");
pub const CONTROL_CLASS: PCWSTR = w!("SnipaOverlayControl");
pub const TOOLTIP_CLASS: PCWSTR = w!("SnipaTooltip");

pub fn to_rect(r: PhysRect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() }
}

pub fn from_rect(r: RECT) -> PhysRect {
    PhysRect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

/// Bounding rectangle of all monitors, in physical px.
pub fn virtual_desktop() -> PhysRect {
    unsafe {
        PhysRect::new(
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

fn monitor_details(monitor: HMONITOR) -> (PhysRect, PhysRect, u32) {
    unsafe {
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (rect, work) = if GetMonitorInfoW(monitor, &mut info).as_bool() {
            (from_rect(info.rcMonitor), from_rect(info.rcWork))
        } else {
            let vd = virtual_desktop();
            (vd, vd)
        };
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_err() || dpi_x == 0 {
            dpi_x = 96;
        }
        (rect, work, dpi_x)
    }
}

/// Rectangle and DPI of the monitor that holds most of `rect`.
pub fn monitor_of(rect: PhysRect) -> (PhysRect, u32) {
    let (m, _, dpi) = monitor_details(unsafe { MonitorFromRect(&to_rect(rect), MONITOR_DEFAULTTONEAREST) });
    (m, dpi)
}

/// Work area (excluding taskbar) and DPI of the monitor that holds most of `rect`.
pub fn monitor_work_of(rect: PhysRect) -> (PhysRect, u32) {
    let (_, work, dpi) = monitor_details(unsafe { MonitorFromRect(&to_rect(rect), MONITOR_DEFAULTTONEAREST) });
    (work, dpi)
}

/// Rectangle and DPI of the monitor under a point.
pub fn monitor_at(point: (i32, i32)) -> (PhysRect, u32) {
    let (m, _, dpi) = monitor_details(unsafe { MonitorFromPoint(POINT { x: point.0, y: point.1 }, MONITOR_DEFAULTTONEAREST) });
    (m, dpi)
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    Some((p.x, p.y))
}

/// Screen position of the cursor when the message being handled was posted. Unlike the client
/// coordinates in `lParam`, this stays correct while the window itself is being dragged.
pub fn message_pos() -> (i32, i32) {
    let packed = unsafe { GetMessagePos() };
    (i32::from(packed as u16 as i16), i32::from((packed >> 16) as u16 as i16))
}

/// A top-down 32-bit DIB section selected into its own memory DC.
pub struct Canvas {
    pub dc: HDC,
    bitmap: HBITMAP,
    previous: windows::Win32::Graphics::Gdi::HGDIOBJ,
    bits: *mut u8,
    pub width: i32,
    pub height: i32,
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 {
            return None;
        }
        unsafe {
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) if !bits.is_null() => bitmap,
                _ => {
                    let _ = DeleteDC(dc);
                    return None;
                }
            };
            let previous = SelectObject(dc, bitmap.into());
            Some(Self { dc, bitmap, previous, bits: bits.cast(), width, height })
        }
    }

    /// BGRA pixels, top row first.
    pub fn pixels(&mut self) -> &mut [u8] {
        // The DIB section owns `width * height * 4` bytes for as long as the bitmap lives.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4) }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Replace the content of a per-pixel-alpha layered window and move it to `(x, y)`.
pub fn present(hwnd: HWND, pixmap: &Pixmap, x: i32, y: i32) -> bool {
    let (w, h) = (pixmap.width() as i32, pixmap.height() as i32);
    let Some(mut canvas) = Canvas::new(w, h) else { return false };
    canvas.pixels().copy_from_slice(&bgra_bytes(pixmap));
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    unsafe {
        let screen = GetDC(None);
        let ok = UpdateLayeredWindow(
            hwnd,
            Some(screen),
            Some(&POINT { x, y }),
            Some(&SIZE { cx: w, cy: h }),
            Some(canvas.dc),
            Some(&POINT { x: 0, y: 0 }),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
        .is_ok();
        ReleaseDC(None, screen);
        ok
    }
}

/// Clip a window to a hollow ring. `ring` is in the window's own coordinates.
pub fn set_ring_region(hwnd: HWND, ring: Ring) {
    unsafe {
        let outer = CreateRectRgn(ring.outer.x, ring.outer.y, ring.outer.right(), ring.outer.bottom());
        if !ring.inner.is_empty() {
            let inner = CreateRectRgn(ring.inner.x, ring.inner.y, ring.inner.right(), ring.inner.bottom());
            CombineRgn(Some(outer), Some(outer), Some(inner), RGN_DIFF);
            let _ = DeleteObject(inner.into());
        }
        // On success the system owns the region; on failure it is ours to free.
        if SetWindowRgn(hwnd, Some(outer), true) == 0 {
            let _ = DeleteObject(outer.into());
        }
    }
}

pub fn colorref(rgb: [u8; 3]) -> COLORREF {
    COLORREF(u32::from(rgb[0]) | u32::from(rgb[1]) << 8 | u32::from(rgb[2]) << 16)
}

pub fn instance() -> HINSTANCE {
    unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map(Into::into).unwrap_or_default() }
}
