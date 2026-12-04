//! Screen capture: DXGI Desktop Duplication first, GDI `BitBlt` fallback, mixed-DPI aware
//! (PRD §2.3.3, §2.3.4). Owner: WS-1.
//!
//! All rectangles are physical pixels in virtual-desktop space (the primary monitor's top-left
//! is 0,0; monitors to the left or above have negative coordinates).

use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270,
    DXGI_MODE_ROTATION_ROTATE90, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_INVALID_CALL,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors, GdiFlush, GetDC,
    GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, HMONITOR, MONITORINFO, MONITORINFOEXW, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, MONITORINFOF_PRIMARY, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::imaging::Frame;
use crate::ipc::PhysRect;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureBackend {
    /// `IDXGIOutputDuplication`. No yellow border, no cursor.
    Dxgi,
    /// `BitBlt` from the screen DC with `CAPTUREBLT`.
    Gdi,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    /// `HMONITOR` as an integer.
    pub handle: isize,
    pub rect: PhysRect,
    /// Work area (monitor minus taskbar).
    pub work: PhysRect,
    /// Effective DPI from `GetDpiForMonitor` (96 = 100%).
    pub dpi: u32,
    pub primary: bool,
    pub name: String,
}

impl MonitorInfo {
    pub fn scale(&self) -> f64 {
        self.dpi as f64 / 96.0
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("the requested rectangle is empty or entirely off-screen")]
    EmptyRect,
    #[error("desktop duplication unavailable: {0}")]
    Dxgi(String),
    #[error("GDI capture failed: {0}")]
    Gdi(String),
}

// ---------------------------------------------------------------------------------------------
// Monitors and DPI
// ---------------------------------------------------------------------------------------------

/// Makes the calling thread PerMonitorV2 aware for its lifetime, so monitor rectangles, the
/// cursor position and screen-DC coordinates are physical pixels even when the host process was
/// started without the app manifest (test binaries, embedding hosts).
struct PhysicalPixels(DPI_AWARENESS_CONTEXT);

impl PhysicalPixels {
    fn enter() -> Self {
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

fn rect_from_win32(r: RECT) -> PhysRect {
    PhysRect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}

unsafe extern "system" fn collect_monitor(monitor: HMONITOR, _dc: HDC, _clip: *mut RECT, data: LPARAM) -> windows::core::BOOL {
    // SAFETY: `data` is the `&mut Vec<HMONITOR>` passed by `monitors`, alive for the whole enumeration.
    let handles = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    handles.push(monitor);
    true.into()
}

/// Every attached monitor, primary first.
pub fn monitors() -> Vec<MonitorInfo> {
    let _physical = PhysicalPixels::enter();
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut handles as *mut Vec<HMONITOR> as isize));
    }
    let mut list: Vec<MonitorInfo> = handles
        .into_iter()
        .filter_map(|handle| {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            let ok = unsafe { GetMonitorInfoW(handle, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO) };
            if !ok.as_bool() {
                return None;
            }
            let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
            if unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() || dpi_x == 0 {
                dpi_x = 96;
            }
            let name_len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
            Some(MonitorInfo {
                handle: handle.0 as isize,
                rect: rect_from_win32(info.monitorInfo.rcMonitor),
                work: rect_from_win32(info.monitorInfo.rcWork),
                dpi: dpi_x,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                name: String::from_utf16_lossy(&info.szDevice[..name_len]),
            })
        })
        .filter(|m| !m.rect.is_empty())
        .collect();
    list.sort_by_key(|m| (!m.primary, m.rect.x, m.rect.y));
    list
}

/// Stand-in used only when Windows reports no monitor at all (no interactive desktop), so the
/// lookups below always have something to return.
fn fallback_monitor() -> MonitorInfo {
    let _physical = PhysicalPixels::enter();
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let rect = PhysRect::new(0, 0, w.max(1), h.max(1));
    MonitorInfo { handle: 0, rect, work: rect, dpi: 96, primary: true, name: String::new() }
}

fn bounding_rect(monitors: &[MonitorInfo]) -> Option<PhysRect> {
    let first = monitors.first()?;
    let (mut l, mut t, mut r, mut b) = (first.rect.x, first.rect.y, first.rect.right(), first.rect.bottom());
    for m in &monitors[1..] {
        l = l.min(m.rect.x);
        t = t.min(m.rect.y);
        r = r.max(m.rect.right());
        b = b.max(m.rect.bottom());
    }
    Some(PhysRect::new(l, t, r - l, b - t))
}

/// Bounding rectangle of all monitors.
pub fn virtual_screen() -> PhysRect {
    bounding_rect(&monitors()).unwrap_or_else(|| {
        let _physical = PhysicalPixels::enter();
        unsafe {
            PhysRect::new(
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            )
        }
    })
}

/// Squared distance from a point to a rectangle (0 when inside).
fn point_distance_sq(rect: &PhysRect, x: i32, y: i32) -> i64 {
    let dx = (rect.x - x).max(x - (rect.right() - 1)).max(0) as i64;
    let dy = (rect.y - y).max(y - (rect.bottom() - 1)).max(0) as i64;
    dx * dx + dy * dy
}

/// Squared gap between two rectangles (0 when they touch or overlap).
fn rect_distance_sq(a: &PhysRect, b: &PhysRect) -> i64 {
    let dx = (a.x - b.right()).max(b.x - a.right()).max(0) as i64;
    let dy = (a.y - b.bottom()).max(b.y - a.bottom()).max(0) as i64;
    dx * dx + dy * dy
}

fn area(rect: &PhysRect) -> i64 {
    rect.w.max(0) as i64 * rect.h.max(0) as i64
}

fn index_for_point(monitors: &[MonitorInfo], x: i32, y: i32) -> Option<usize> {
    (0..monitors.len()).min_by_key(|&i| point_distance_sq(&monitors[i].rect, x, y))
}

fn index_for_rect(monitors: &[MonitorInfo], rect: PhysRect) -> Option<usize> {
    let overlap = |m: &MonitorInfo| m.rect.intersect(&rect).map_or(0, |r| area(&r));
    let best = (0..monitors.len()).max_by_key(|&i| (overlap(&monitors[i]), std::cmp::Reverse(i)))?;
    if overlap(&monitors[best]) > 0 {
        return Some(best);
    }
    (0..monitors.len()).min_by_key(|&i| rect_distance_sq(&monitors[i].rect, &rect))
}

/// The monitor containing the point, or the nearest one.
pub fn monitor_from_point(x: i32, y: i32) -> MonitorInfo {
    let mut list = monitors();
    match index_for_point(&list, x, y) {
        Some(i) => list.swap_remove(i),
        None => fallback_monitor(),
    }
}

/// The monitor with the largest intersection with `rect`, or the nearest one.
pub fn monitor_from_rect(rect: PhysRect) -> MonitorInfo {
    let mut list = monitors();
    match index_for_rect(&list, rect) {
        Some(i) => list.swap_remove(i),
        None => fallback_monitor(),
    }
}

/// Current cursor position in physical virtual-desktop pixels.
pub fn cursor_pos() -> (i32, i32) {
    let _physical = PhysicalPixels::enter();
    let mut point = POINT::default();
    // Fails only without an input desktop (lock screen); the origin is the least surprising answer.
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return (0, 0);
    }
    (point.x, point.y)
}

// ---------------------------------------------------------------------------------------------
// Output rotation
// ---------------------------------------------------------------------------------------------

/// How a duplicated output's texture relates to the desktop. The texture is always in the
/// panel's native orientation; the desktop rectangle is the rotated view of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rotation {
    Identity,
    Rotate90,
    Rotate180,
    Rotate270,
}

impl Rotation {
    fn from_dxgi(rotation: DXGI_MODE_ROTATION) -> Self {
        match rotation {
            r if r == DXGI_MODE_ROTATION_ROTATE90 => Self::Rotate90,
            r if r == DXGI_MODE_ROTATION_ROTATE180 => Self::Rotate180,
            r if r == DXGI_MODE_ROTATION_ROTATE270 => Self::Rotate270,
            _ => Self::Identity,
        }
    }

    /// Desktop size (width, height) shown by a texture of `tex_w` x `tex_h`.
    fn desktop_size(self, tex_w: i32, tex_h: i32) -> (i32, i32) {
        match self {
            Self::Identity | Self::Rotate180 => (tex_w, tex_h),
            Self::Rotate90 | Self::Rotate270 => (tex_h, tex_w),
        }
    }

    /// Texture pixel that is displayed at output-local desktop pixel (`dx`, `dy`).
    fn texture_point(self, tex_w: i32, tex_h: i32, dx: i32, dy: i32) -> (i32, i32) {
        match self {
            Self::Identity => (dx, dy),
            Self::Rotate90 => (dy, tex_h - 1 - dx),
            Self::Rotate180 => (tex_w - 1 - dx, tex_h - 1 - dy),
            Self::Rotate270 => (tex_w - 1 - dy, dx),
        }
    }

    /// Texture-space bounding box of an output-local desktop rectangle.
    fn texture_rect(self, tex_w: i32, tex_h: i32, local: PhysRect) -> PhysRect {
        let (ax, ay) = self.texture_point(tex_w, tex_h, local.x, local.y);
        let (bx, by) = self.texture_point(tex_w, tex_h, local.right() - 1, local.bottom() - 1);
        PhysRect::new(ax.min(bx), ay.min(by), (ax - bx).abs() + 1, (ay - by).abs() + 1)
    }
}

/// Copy `local` (output-local desktop rectangle) out of texture rows into `dst`, undoing the
/// output rotation and forcing alpha to 255.
///
/// `src` holds the texture-space rectangle `tex_rect` with `src_pitch` bytes per row;
/// `dst_offset` is the byte offset of the destination rectangle's first pixel and `dst_stride`
/// the destination row length in bytes.
#[allow(clippy::too_many_arguments)]
fn copy_unrotated(
    rotation: Rotation,
    tex_w: i32,
    tex_h: i32,
    tex_rect: PhysRect,
    src: &[u8],
    src_pitch: usize,
    local: PhysRect,
    dst: &mut [u8],
    dst_offset: usize,
    dst_stride: usize,
) {
    let width = local.w as usize;
    for row in 0..local.h {
        let out = &mut dst[dst_offset + row as usize * dst_stride..][..width * 4];
        if rotation == Rotation::Identity {
            let line = &src[row as usize * src_pitch..][..width * 4];
            for (d, s) in out.chunks_exact_mut(4).zip(line.chunks_exact(4)) {
                d[0] = s[0];
                d[1] = s[1];
                d[2] = s[2];
                d[3] = 255;
            }
            continue;
        }
        for (col, d) in out.chunks_exact_mut(4).enumerate() {
            let (sx, sy) = rotation.texture_point(tex_w, tex_h, local.x + col as i32, local.y + row);
            let i = (sy - tex_rect.y) as usize * src_pitch + (sx - tex_rect.x) as usize * 4;
            d[0] = src[i];
            d[1] = src[i + 1];
            d[2] = src[i + 2];
            d[3] = 255;
        }
    }
}

// ---------------------------------------------------------------------------------------------
// DXGI Desktop Duplication
// ---------------------------------------------------------------------------------------------

/// A DXGI failure, split by what the engine should do about it.
enum DxgiFailure {
    /// The duplication or its device is gone (mode change, desktop switch, driver reset): drop
    /// every cached session, enumerate again and retry.
    Lost(String),
    /// Anything else: report it so the caller can fall back to GDI.
    Other(String),
}

impl DxgiFailure {
    fn from_error(context: &str, error: windows::core::Error) -> Self {
        let code = error.code();
        let message = format!("{context}: {error}");
        if code == DXGI_ERROR_ACCESS_LOST
            || code == DXGI_ERROR_DEVICE_REMOVED
            || code == DXGI_ERROR_DEVICE_RESET
            || code == DXGI_ERROR_INVALID_CALL
        {
            Self::Lost(message)
        } else {
            Self::Other(message)
        }
    }

    fn into_message(self) -> String {
        match self {
            Self::Lost(m) | Self::Other(m) => m,
        }
    }
}

/// How long a brand-new duplication may take to deliver its first frame. Windows hands out the
/// whole desktop immediately; the allowance only covers a busy compositor.
const FIRST_FRAME_TIMEOUT_MS: u32 = 250;

/// When the first frame looks empty, how long to wait for the driver to follow it with a real one.
const EMPTY_FRAME_RETRY_MS: u32 = 80;

/// One duplication of one output, with its own device so sessions never share a D3D context.
struct Session {
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    /// GPU copy of the most recent desktop image. `AcquireNextFrame` only produces a frame when
    /// the desktop changed, so when it times out this is still exactly what is on screen.
    cache: ID3D11Texture2D,
    /// CPU-readable texture; only the requested box is copied into it per capture.
    staging: ID3D11Texture2D,
    tex_w: i32,
    tex_h: i32,
    rotation: Rotation,
    has_image: bool,
    /// The first frame was blank and carried no present time (a quirk of some drivers). Until a
    /// real desktop update arrives the cached image cannot be trusted.
    suspect: bool,
    _device: ID3D11Device,
}

impl Session {
    fn create(adapter: &IDXGIAdapter1, output: &IDXGIOutput1) -> Result<Self, DxgiFailure> {
        let fail = |context: &'static str| move |e: windows::core::Error| DxgiFailure::from_error(context, e);
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(fail("D3D11CreateDevice"))?;
            let (Some(device), Some(context)) = (device, context) else {
                return Err(DxgiFailure::Other("D3D11CreateDevice returned no device".into()));
            };
            let duplication = output.DuplicateOutput(&device).map_err(fail("DuplicateOutput"))?;
            let desc = duplication.GetDesc();
            if desc.ModeDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(DxgiFailure::Other(format!("unsupported desktop format {:?}", desc.ModeDesc.Format)));
            }
            let (tex_w, tex_h) = (desc.ModeDesc.Width, desc.ModeDesc.Height);
            if tex_w == 0 || tex_h == 0 || tex_w > i32::MAX as u32 || tex_h > i32::MAX as u32 {
                return Err(DxgiFailure::Other("duplication reports an empty surface".into()));
            }
            let mut texture_desc = D3D11_TEXTURE2D_DESC {
                Width: tex_w,
                Height: tex_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut cache: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&texture_desc, None, Some(&mut cache)).map_err(fail("create cache texture"))?;
            texture_desc.Usage = D3D11_USAGE_STAGING;
            texture_desc.BindFlags = 0;
            texture_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut staging: Option<ID3D11Texture2D> = None;
            device.CreateTexture2D(&texture_desc, None, Some(&mut staging)).map_err(fail("create staging texture"))?;
            let (Some(cache), Some(staging)) = (cache, staging) else {
                return Err(DxgiFailure::Other("CreateTexture2D returned no texture".into()));
            };
            let mut session = Self {
                context,
                duplication,
                cache,
                staging,
                tex_w: tex_w as i32,
                tex_h: tex_h as i32,
                rotation: Rotation::from_dxgi(desc.Rotation),
                has_image: false,
                suspect: false,
                _device: device,
            };
            session.prime()?;
            Ok(session)
        }
    }

    /// Fetch the first frame and detect drivers whose first frame is blank.
    fn prime(&mut self) -> Result<(), DxgiFailure> {
        let presented = self.refresh(FIRST_FRAME_TIMEOUT_MS)?;
        if !self.has_image || presented {
            return Ok(());
        }
        if self.cache_is_blank()? {
            self.suspect = true;
            // Such drivers deliver the real image as the very next frame.
            self.refresh(EMPTY_FRAME_RETRY_MS)?;
        }
        Ok(())
    }

    /// Bring `cache` up to date with the screen. Returns whether a new desktop image arrived.
    fn refresh(&mut self, timeout_ms: u32) -> Result<bool, DxgiFailure> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        match unsafe { self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
            Err(e) => return Err(DxgiFailure::from_error("AcquireNextFrame", e)),
        }
        // A zero present time means only the pointer moved: the desktop image is unchanged.
        let presented = info.LastPresentTime != 0;
        let copied = if presented || !self.has_image {
            resource
                .as_ref()
                .ok_or_else(|| DxgiFailure::Other("AcquireNextFrame returned no surface".into()))
                .and_then(|r| r.cast::<ID3D11Texture2D>().map_err(|e| DxgiFailure::from_error("frame texture", e)))
                .map(|texture| unsafe { self.context.CopyResource(&self.cache, &texture) })
        } else {
            Ok(())
        };
        drop(resource);
        // The frame must be released even when the copy could not be made.
        let released = unsafe { self.duplication.ReleaseFrame() };
        copied?;
        released.map_err(|e| DxgiFailure::from_error("ReleaseFrame", e))?;
        self.has_image = true;
        if presented {
            self.suspect = false;
        }
        Ok(presented)
    }

    /// Map `tex_rect` of the cached image for reading and hand the rows to `read`.
    fn read_texture<T>(&self, tex_rect: PhysRect, read: impl FnOnce(&[u8], usize) -> T) -> Result<T, DxgiFailure> {
        let bounds = PhysRect::new(0, 0, self.tex_w, self.tex_h);
        if tex_rect.is_empty() || tex_rect.intersect(&bounds) != Some(tex_rect) {
            return Err(DxgiFailure::Other("rectangle outside the duplicated surface".into()));
        }
        let (x, y, w, h) = (tex_rect.x as u32, tex_rect.y as u32, tex_rect.w as u32, tex_rect.h as u32);
        let source_box = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        unsafe {
            self.context.CopySubresourceRegion(&self.staging, 0, x, y, 0, &self.cache, 0, Some(&source_box));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| DxgiFailure::from_error("Map", e))?;
            let pitch = mapped.RowPitch as usize;
            let result = if mapped.pData.is_null() || pitch < self.tex_w as usize * 4 {
                Err(DxgiFailure::Other("staging texture mapped without data".into()))
            } else {
                // SAFETY: a mapped staging texture exposes `RowPitch` bytes for every row but the
                // last, which holds at least `width * 4`; the slice ends at the last requested
                // pixel, inside that range.
                let start = y as usize * pitch + x as usize * 4;
                let len = (h as usize - 1) * pitch + w as usize * 4;
                let rows = std::slice::from_raw_parts((mapped.pData as *const u8).add(start), len);
                Ok(read(rows, pitch))
            };
            self.context.Unmap(&self.staging, 0);
            result
        }
    }

    /// Whether the cached image is black everywhere on a coarse grid.
    fn cache_is_blank(&self) -> Result<bool, DxgiFailure> {
        let full = PhysRect::new(0, 0, self.tex_w, self.tex_h);
        let (w, h) = (self.tex_w as usize, self.tex_h as usize);
        self.read_texture(full, |rows, pitch| {
            let (step_x, step_y) = ((w / 48).max(1), (h / 48).max(1));
            (0..h).step_by(step_y).all(|y| {
                (0..w).step_by(step_x).all(|x| {
                    let i = y * pitch + x * 4;
                    rows[i] == 0 && rows[i + 1] == 0 && rows[i + 2] == 0
                })
            })
        })
    }

    /// Copy the current screen content of `local` (output-local desktop rectangle) into `dst`.
    fn capture(&mut self, local: PhysRect, dst: &mut [u8], dst_offset: usize, dst_stride: usize) -> Result<(), DxgiFailure> {
        self.refresh(0)?;
        if !self.has_image {
            return Err(DxgiFailure::Other("no desktop frame has been delivered yet".into()));
        }
        if self.suspect {
            return Err(DxgiFailure::Other("the driver has only delivered a blank first frame".into()));
        }
        let (rotation, tex_w, tex_h) = (self.rotation, self.tex_w, self.tex_h);
        let (desk_w, desk_h) = rotation.desktop_size(tex_w, tex_h);
        if local.intersect(&PhysRect::new(0, 0, desk_w, desk_h)) != Some(local) {
            return Err(DxgiFailure::Lost("output geometry changed".into()));
        }
        let tex_rect = rotation.texture_rect(tex_w, tex_h, local);
        self.read_texture(tex_rect, |rows, pitch| {
            copy_unrotated(rotation, tex_w, tex_h, tex_rect, rows, pitch, local, dst, dst_offset, dst_stride)
        })
    }
}

/// After a duplication could not be created, wait this long before trying again so a machine
/// where DXGI is unavailable (remote session, secure desktop) is not slowed down on every capture.
const SESSION_RETRY_DELAY: Duration = Duration::from_secs(2);

#[derive(Default)]
struct SessionState {
    session: Option<Session>,
    failed_at: Option<Instant>,
}

impl SessionState {
    /// The live session, creating it on first use.
    fn get_or_create(&mut self, adapter: &IDXGIAdapter1, output: &IDXGIOutput1) -> Result<&mut Session, DxgiFailure> {
        if self.session.is_none() {
            if self.failed_at.is_some_and(|at| at.elapsed() < SESSION_RETRY_DELAY) {
                return Err(DxgiFailure::Other("desktop duplication recently failed to start".into()));
            }
            match Session::create(adapter, output) {
                Ok(session) => {
                    self.failed_at = None;
                    self.session = Some(session);
                }
                Err(failure) => {
                    self.failed_at = Some(Instant::now());
                    return Err(failure);
                }
            }
        }
        self.session.as_mut().ok_or_else(|| DxgiFailure::Other("no duplication session".into()))
    }
}

/// One desktop output and its lazily created duplication session.
struct OutputSlot {
    desktop: PhysRect,
    adapter: IDXGIAdapter1,
    output: IDXGIOutput1,
    state: Mutex<SessionState>,
}

// SAFETY: DXGI adapter and output objects are free-threaded; the `windows` crate marks them
// `Send` but not `Sync`. The engine only calls `DuplicateOutput` on them, under the slot's
// state mutex.
unsafe impl Sync for OutputSlot {}

#[derive(Default)]
struct DxgiState {
    factory: Option<IDXGIFactory1>,
    outputs: Vec<Arc<OutputSlot>>,
}

impl DxgiState {
    /// The cached output list, rebuilt when it is missing or the display topology changed.
    fn current_outputs(&mut self) -> Result<Vec<Arc<OutputSlot>>, DxgiFailure> {
        let stale = match &self.factory {
            Some(factory) => !unsafe { factory.IsCurrent() }.as_bool(),
            None => true,
        };
        if stale {
            self.outputs.clear();
            self.factory = None;
            let factory: IDXGIFactory1 =
                unsafe { CreateDXGIFactory1() }.map_err(|e| DxgiFailure::Other(format!("CreateDXGIFactory1: {e}")))?;
            let mut outputs = Vec::new();
            let mut adapter_index = 0;
            while let Ok(adapter) = unsafe { factory.EnumAdapters1(adapter_index) } {
                adapter_index += 1;
                let mut output_index = 0;
                while let Ok(output) = unsafe { adapter.EnumOutputs(output_index) } {
                    output_index += 1;
                    let Ok(desc) = (unsafe { output.GetDesc() }) else { continue };
                    let Ok(output1) = output.cast::<IDXGIOutput1>() else { continue };
                    let desktop = rect_from_win32(desc.DesktopCoordinates);
                    if desc.AttachedToDesktop.as_bool() && !desktop.is_empty() {
                        outputs.push(Arc::new(OutputSlot {
                            desktop,
                            adapter: adapter.clone(),
                            output: output1,
                            state: Mutex::new(SessionState::default()),
                        }));
                    }
                }
            }
            self.outputs = outputs;
            self.factory = Some(factory);
        }
        Ok(self.outputs.clone())
    }

    fn clear(&mut self) {
        self.outputs.clear();
        self.factory = None;
    }
}

struct EngineInner {
    dxgi: Mutex<DxgiState>,
}

/// Thread-safe capture engine. Duplication sessions are created lazily, cached per output and
/// recreated on `DXGI_ERROR_ACCESS_LOST`. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct CaptureEngine {
    inner: Arc<EngineInner>,
}

/// The parts of `rect` that lie on a monitor, and the total area they cover.
fn visible_parts(rect: PhysRect, monitors: &[MonitorInfo]) -> (Vec<PhysRect>, i64) {
    let parts: Vec<PhysRect> = monitors.iter().filter_map(|m| m.rect.intersect(&rect)).collect();
    let covered = parts.iter().map(area).sum();
    (parts, covered)
}

/// A zeroed BGRA buffer for `rect`, or an error when it is empty or too large to address.
fn blank_buffer(rect: PhysRect) -> Result<Vec<u8>, CaptureError> {
    if rect.is_empty() {
        return Err(CaptureError::EmptyRect);
    }
    let bytes = (rect.w as usize).checked_mul(rect.h as usize).and_then(|n| n.checked_mul(4));
    match bytes {
        Some(n) if n <= i32::MAX as usize => Ok(vec![0u8; n]),
        _ => Err(CaptureError::EmptyRect),
    }
}

/// Off-monitor areas stay black but must still be opaque.
fn force_opaque(bgra: &mut [u8]) {
    for px in bgra.chunks_exact_mut(4) {
        px[3] = 255;
    }
}

impl CaptureEngine {
    pub fn new() -> Self {
        Self { inner: Arc::new(EngineInner { dxgi: Mutex::new(DxgiState::default()) }) }
    }

    /// Capture `rect` (may span monitors). Tries DXGI, falls back to GDI. Returns the frame and
    /// the backend that produced it. Snipa's own windows never appear (they are created with
    /// `WDA_EXCLUDEFROMCAPTURE`).
    pub fn capture_rect(&self, rect: PhysRect) -> Result<(Frame, CaptureBackend), CaptureError> {
        let monitors = monitors();
        match self.capture_dxgi(rect, &monitors) {
            Ok(frame) => Ok((frame, CaptureBackend::Dxgi)),
            Err(CaptureError::EmptyRect) => Err(CaptureError::EmptyRect),
            Err(error) => {
                tracing::info!(%error, "DXGI capture failed, using GDI");
                capture_gdi(rect, &monitors).map(|frame| (frame, CaptureBackend::Gdi))
            }
        }
    }

    /// Capture with one specific backend (tests and diagnostics).
    pub fn capture_rect_with(&self, rect: PhysRect, backend: CaptureBackend) -> Result<Frame, CaptureError> {
        let monitors = monitors();
        match backend {
            CaptureBackend::Dxgi => self.capture_dxgi(rect, &monitors),
            CaptureBackend::Gdi => capture_gdi(rect, &monitors),
        }
    }

    /// Capture the whole virtual desktop. The frame's (0,0) is `virtual_screen()`'s top-left.
    pub fn capture_virtual_screen(&self) -> Result<(Frame, CaptureBackend), CaptureError> {
        self.capture_rect(virtual_screen())
    }

    /// Drop cached duplication sessions (called when no AI Window is open, so Snipa holds no
    /// capture resources while idle).
    pub fn release_sessions(&self) {
        self.inner.dxgi.lock().clear();
    }

    /// Create the duplication session of every output now. Creating one takes tens of
    /// milliseconds, so calling this when an AI Window opens keeps the first capture inside the
    /// latency budget. Returns how many outputs have a live session afterwards.
    pub fn warm_up(&self) -> usize {
        let Ok(outputs) = self.inner.dxgi.lock().current_outputs() else { return 0 };
        outputs
            .iter()
            .filter(|slot| match slot.state.lock().get_or_create(&slot.adapter, &slot.output) {
                Ok(_) => true,
                Err(failure) => {
                    tracing::info!(error = %failure.into_message(), "desktop duplication warm-up failed");
                    false
                }
            })
            .count()
    }

    fn capture_dxgi(&self, rect: PhysRect, monitors: &[MonitorInfo]) -> Result<Frame, CaptureError> {
        let mut bgra = blank_buffer(rect)?;
        let (_, visible_area) = visible_parts(rect, monitors);
        if visible_area == 0 {
            return Err(CaptureError::EmptyRect);
        }
        // A lost duplication is recreated once; a second loss in a row is reported.
        let mut last_error = String::new();
        for _attempt in 0..2 {
            match self.fill_from_outputs(rect, visible_area, &mut bgra) {
                Ok(covered) => {
                    if covered < area(&rect) {
                        force_opaque(&mut bgra);
                    }
                    return Ok(Frame { width: rect.w as u32, height: rect.h as u32, bgra });
                }
                Err(DxgiFailure::Lost(message)) => {
                    self.inner.dxgi.lock().clear();
                    last_error = message;
                }
                Err(failure) => return Err(CaptureError::Dxgi(failure.into_message())),
            }
        }
        Err(CaptureError::Dxgi(last_error))
    }

    /// Copy every output's share of `rect` into `bgra`; returns the area that was filled.
    fn fill_from_outputs(&self, rect: PhysRect, visible_area: i64, bgra: &mut [u8]) -> Result<i64, DxgiFailure> {
        let outputs = self.inner.dxgi.lock().current_outputs()?;
        let stride = rect.w as usize * 4;
        let mut covered = 0i64;
        for slot in &outputs {
            let Some(part) = slot.desktop.intersect(&rect) else { continue };
            let local = PhysRect::new(part.x - slot.desktop.x, part.y - slot.desktop.y, part.w, part.h);
            let offset = (part.y - rect.y) as usize * stride + (part.x - rect.x) as usize * 4;
            // Held for the whole copy: the session's D3D context is single-threaded.
            let mut state = slot.state.lock();
            state.get_or_create(&slot.adapter, &slot.output)?.capture(local, bgra, offset, stride)?;
            covered += area(&part);
        }
        // A monitor that DXGI does not list (or lists at another position) would silently come
        // out black; hand the capture to GDI instead.
        if covered != visible_area {
            return Err(DxgiFailure::Other("DXGI outputs do not match the monitor layout".into()));
        }
        Ok(covered)
    }
}

impl Default for CaptureEngine {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------------------------
// GDI fallback
// ---------------------------------------------------------------------------------------------

/// Owns the GDI objects of one capture so they are released on every exit path.
struct GdiSurface {
    screen: HDC,
    memory: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
}

impl Drop for GdiSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.memory.is_invalid() {
                if !self.previous.is_invalid() {
                    SelectObject(self.memory, self.previous);
                }
                let _ = DeleteDC(self.memory);
            }
            if !self.bitmap.is_invalid() {
                let _ = DeleteObject(self.bitmap.into());
            }
            if !self.screen.is_invalid() {
                ReleaseDC(None, self.screen);
            }
        }
    }
}

fn capture_gdi(rect: PhysRect, monitors: &[MonitorInfo]) -> Result<Frame, CaptureError> {
    let mut bgra = blank_buffer(rect)?;
    let (parts, visible_area) = visible_parts(rect, monitors);
    if visible_area == 0 {
        return Err(CaptureError::EmptyRect);
    }
    let _physical = PhysicalPixels::enter();
    unsafe {
        let mut surface =
            GdiSurface { screen: GetDC(None), memory: HDC::default(), bitmap: HBITMAP::default(), previous: HGDIOBJ::default() };
        if surface.screen.is_invalid() {
            return Err(CaptureError::Gdi("no screen device context".into()));
        }
        surface.memory = CreateCompatibleDC(Some(surface.screen));
        if surface.memory.is_invalid() {
            return Err(CaptureError::Gdi("CreateCompatibleDC failed".into()));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rect.w,
                // Negative height: rows are stored top-down, like `Frame`.
                biHeight: -rect.h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        surface.bitmap = CreateDIBSection(Some(surface.screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| CaptureError::Gdi(format!("CreateDIBSection: {e}")))?;
        if bits.is_null() {
            return Err(CaptureError::Gdi("CreateDIBSection returned no pixel memory".into()));
        }
        surface.previous = SelectObject(surface.memory, surface.bitmap.into());
        // The section starts zeroed, so anything not blitted from a monitor stays black.
        for part in &parts {
            BitBlt(
                surface.memory,
                part.x - rect.x,
                part.y - rect.y,
                part.w,
                part.h,
                Some(surface.screen),
                part.x,
                part.y,
                SRCCOPY | CAPTUREBLT,
            )
            .map_err(|e| CaptureError::Gdi(format!("BitBlt: {e}")))?;
        }
        let _ = GdiFlush();
        // SAFETY: the DIB section is `w * h * 4` bytes and stays alive until `surface` drops.
        let pixels = std::slice::from_raw_parts(bits as *const u8, bgra.len());
        for (dst, src) in bgra.chunks_exact_mut(4).zip(pixels.chunks_exact(4)) {
            dst[0] = src[0];
            dst[1] = src[1];
            dst[2] = src[2];
            dst[3] = 255;
        }
    }
    Ok(Frame { width: rect.w as u32, height: rect.h as u32, bgra })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(x: i32, y: i32, w: i32, h: i32, dpi: u32, primary: bool) -> MonitorInfo {
        let rect = PhysRect::new(x, y, w, h);
        MonitorInfo { handle: 1, rect, work: rect, dpi, primary, name: String::new() }
    }

    /// Primary 1920x1200 at 125%, a 4K monitor at 150% to the left, a portrait one at 100% on the
    /// right and slightly above.
    fn mixed_layout() -> Vec<MonitorInfo> {
        vec![
            monitor(0, 0, 1920, 1200, 120, true),
            monitor(-3840, -300, 3840, 2160, 144, false),
            monitor(1920, -400, 1080, 1920, 96, false),
        ]
    }

    #[test]
    fn scale_follows_dpi() {
        let layout = mixed_layout();
        assert_eq!(layout[0].scale(), 1.25);
        assert_eq!(layout[1].scale(), 1.5);
        assert_eq!(layout[2].scale(), 1.0);
    }

    #[test]
    fn bounding_rect_spans_negative_coordinates() {
        assert_eq!(bounding_rect(&mixed_layout()), Some(PhysRect::new(-3840, -400, 6840, 2260)));
        assert_eq!(bounding_rect(&[]), None);
    }

    #[test]
    fn point_lookup_picks_containing_then_nearest() {
        let layout = mixed_layout();
        assert_eq!(index_for_point(&layout, 10, 10), Some(0));
        assert_eq!(index_for_point(&layout, -1, 0), Some(1), "one pixel left of the primary");
        assert_eq!(index_for_point(&layout, 1919, 1199), Some(0), "last pixel of the primary");
        assert_eq!(index_for_point(&layout, 1920, 0), Some(2), "right edge is exclusive");
        assert_eq!(index_for_point(&layout, 2500, -399), Some(2));
        // In the gap below the primary: the primary is nearest.
        assert_eq!(index_for_point(&layout, 900, 1300), Some(0));
        // Far above the 4K monitor.
        assert_eq!(index_for_point(&layout, -2000, -5000), Some(1));
        assert_eq!(index_for_point(&[], 0, 0), None);
    }

    #[test]
    fn rect_lookup_picks_largest_overlap_then_nearest() {
        let layout = mixed_layout();
        assert_eq!(index_for_rect(&layout, PhysRect::new(100, 100, 400, 300)), Some(0));
        // Straddles the primary / 4K seam, mostly on the 4K side.
        assert_eq!(index_for_rect(&layout, PhysRect::new(-300, 100, 400, 300)), Some(1));
        assert_eq!(index_for_rect(&layout, PhysRect::new(-100, 100, 400, 300)), Some(0));
        // Straddles the primary / portrait seam.
        assert_eq!(index_for_rect(&layout, PhysRect::new(1800, 0, 400, 300)), Some(2));
        // Entirely off every monitor: nearest wins.
        assert_eq!(index_for_rect(&layout, PhysRect::new(500, 1500, 100, 100)), Some(0));
        assert_eq!(index_for_rect(&layout, PhysRect::new(500, 3000, 100, 100)), Some(1), "diagonal gap is shorter");
        assert_eq!(index_for_rect(&layout, PhysRect::new(5000, 0, 10, 10)), Some(2));
        assert_eq!(index_for_rect(&[], PhysRect::new(0, 0, 1, 1)), None);
    }

    #[test]
    fn visible_parts_split_across_monitors() {
        let layout = mixed_layout();
        let rect = PhysRect::new(-100, 1100, 300, 200);
        let (parts, covered) = visible_parts(rect, &layout);
        assert_eq!(parts, vec![PhysRect::new(0, 1100, 200, 100), PhysRect::new(-100, 1100, 100, 200)]);
        assert_eq!(covered, 200 * 100 + 100 * 200);
        assert!(covered < area(&rect), "the corner below the primary is off-screen");
        assert_eq!(visible_parts(PhysRect::new(0, 5000, 10, 10), &layout).1, 0);
    }

    #[test]
    fn blank_buffer_rejects_empty_and_huge_rects() {
        assert!(matches!(blank_buffer(PhysRect::new(0, 0, 0, 10)), Err(CaptureError::EmptyRect)));
        assert!(matches!(blank_buffer(PhysRect::new(0, 0, 10, -1)), Err(CaptureError::EmptyRect)));
        assert!(matches!(blank_buffer(PhysRect::new(0, 0, i32::MAX, i32::MAX)), Err(CaptureError::EmptyRect)));
        assert_eq!(blank_buffer(PhysRect::new(5, 5, 3, 2)).unwrap().len(), 24);
    }

    #[test]
    fn rotation_maps_corners_like_the_desktop_duplication_sample() {
        // A 4x3 landscape panel.
        let (w, h) = (4, 3);
        assert_eq!(Rotation::Identity.desktop_size(w, h), (4, 3));
        assert_eq!(Rotation::Rotate90.desktop_size(w, h), (3, 4));
        // 90 degrees: the texture's top-left pixel is shown at the desktop's top-right.
        assert_eq!(Rotation::Rotate90.texture_point(w, h, 2, 0), (0, 0));
        assert_eq!(Rotation::Rotate90.texture_point(w, h, 0, 0), (0, 2));
        assert_eq!(Rotation::Rotate90.texture_point(w, h, 0, 3), (3, 2));
        // 180 degrees: top-left is shown at the bottom-right.
        assert_eq!(Rotation::Rotate180.texture_point(w, h, 3, 2), (0, 0));
        // 270 degrees: the texture's top-left pixel is shown at the desktop's bottom-left.
        assert_eq!(Rotation::Rotate270.texture_point(w, h, 0, 3), (0, 0));
        assert_eq!(Rotation::Rotate270.texture_point(w, h, 0, 0), (3, 0));
        assert_eq!(Rotation::Rotate270.texture_point(w, h, 2, 0), (3, 2));
    }

    #[test]
    fn rotation_is_a_bijection_and_rects_bound_their_points() {
        let (w, h) = (7, 5);
        for rotation in [Rotation::Identity, Rotation::Rotate90, Rotation::Rotate180, Rotation::Rotate270] {
            let (dw, dh) = rotation.desktop_size(w, h);
            let mut seen = std::collections::HashSet::new();
            for dy in 0..dh {
                for dx in 0..dw {
                    let (sx, sy) = rotation.texture_point(w, h, dx, dy);
                    assert!((0..w).contains(&sx) && (0..h).contains(&sy), "{rotation:?} {dx},{dy} -> {sx},{sy}");
                    assert!(seen.insert((sx, sy)), "{rotation:?} maps two desktop pixels to {sx},{sy}");
                }
            }
            assert_eq!(seen.len(), (w * h) as usize);

            let local = PhysRect::new(1, 2, 2, 3).intersect(&PhysRect::new(0, 0, dw, dh)).unwrap();
            let tex = rotation.texture_rect(w, h, local);
            assert_eq!(area(&tex), area(&local));
            for dy in local.y..local.bottom() {
                for dx in local.x..local.right() {
                    let (sx, sy) = rotation.texture_point(w, h, dx, dy);
                    assert!(tex.contains(sx, sy), "{rotation:?}: {sx},{sy} outside {tex:?}");
                }
            }
        }
    }

    #[test]
    fn copy_unrotated_restores_the_desktop_view() {
        // Texture pixels are numbered row by row; the pitch is wider than the row, as on real GPUs.
        let (w, h) = (4i32, 3i32);
        let pitch = 20usize;
        let mut texture = vec![0u8; pitch * h as usize];
        for y in 0..h {
            for x in 0..w {
                let i = y as usize * pitch + x as usize * 4;
                texture[i] = (y * w + x) as u8;
                texture[i + 3] = 7;
            }
        }
        let view = |rotation: Rotation, local: PhysRect| -> Vec<u8> {
            let tex_rect = rotation.texture_rect(w, h, local);
            let src = &texture[tex_rect.y as usize * pitch + tex_rect.x as usize * 4..];
            let mut out = vec![0u8; (local.w * local.h * 4) as usize];
            copy_unrotated(rotation, w, h, tex_rect, src, pitch, local, &mut out, 0, local.w as usize * 4);
            assert!(out.chunks_exact(4).all(|px| px[3] == 255), "alpha is forced");
            out.chunks_exact(4).map(|px| px[0]).collect()
        };
        assert_eq!(view(Rotation::Identity, PhysRect::new(0, 0, 4, 3)), (0..12).collect::<Vec<u8>>());
        assert_eq!(view(Rotation::Identity, PhysRect::new(1, 1, 2, 2)), vec![5, 6, 9, 10]);
        // Rotated 90 degrees clockwise: the first desktop row is the texture's first column, bottom-up.
        assert_eq!(view(Rotation::Rotate90, PhysRect::new(0, 0, 3, 4)), vec![8, 4, 0, 9, 5, 1, 10, 6, 2, 11, 7, 3]);
        assert_eq!(view(Rotation::Rotate180, PhysRect::new(0, 0, 4, 3)), (0..12).rev().collect::<Vec<u8>>());
        assert_eq!(view(Rotation::Rotate270, PhysRect::new(0, 0, 3, 4)), vec![3, 7, 11, 2, 6, 10, 1, 5, 9, 0, 4, 8]);
        assert_eq!(view(Rotation::Rotate90, PhysRect::new(1, 1, 2, 2)), vec![5, 1, 6, 2]);
    }

    #[test]
    fn engine_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync + Clone>() {}
        assert_send_sync::<CaptureEngine>();
    }
}
