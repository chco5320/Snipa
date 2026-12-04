//! Screen capture: DXGI Desktop Duplication first, GDI `BitBlt` fallback, mixed-DPI aware
//! (PRD §2.3.3, §2.3.4). Owner: WS-1.
//!
//! All rectangles are physical pixels in virtual-desktop space (the primary monitor's top-left
//! is 0,0; monitors to the left or above have negative coordinates).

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

/// Every attached monitor, primary first.
pub fn monitors() -> Vec<MonitorInfo> {
    todo!("WS-1")
}

/// Bounding rectangle of all monitors.
pub fn virtual_screen() -> PhysRect {
    todo!("WS-1")
}

/// The monitor containing the point, or the nearest one.
pub fn monitor_from_point(_x: i32, _y: i32) -> MonitorInfo {
    todo!("WS-1")
}

/// The monitor with the largest intersection with `rect`, or the nearest one.
pub fn monitor_from_rect(_rect: PhysRect) -> MonitorInfo {
    todo!("WS-1")
}

/// Current cursor position in physical virtual-desktop pixels.
pub fn cursor_pos() -> (i32, i32) {
    todo!("WS-1")
}

/// Thread-safe capture engine. Duplication sessions are created lazily, cached per output and
/// recreated on `DXGI_ERROR_ACCESS_LOST`. Cheap to clone (`Arc` inside).
#[derive(Clone)]
pub struct CaptureEngine {
    _inner: std::sync::Arc<()>,
}

impl CaptureEngine {
    pub fn new() -> Self {
        todo!("WS-1")
    }

    /// Capture `rect` (may span monitors). Tries DXGI, falls back to GDI. Returns the frame and
    /// the backend that produced it. Snipa's own windows never appear (they are created with
    /// `WDA_EXCLUDEFROMCAPTURE`).
    pub fn capture_rect(&self, _rect: PhysRect) -> Result<(Frame, CaptureBackend), CaptureError> {
        todo!("WS-1")
    }

    /// Capture with one specific backend (tests and diagnostics).
    pub fn capture_rect_with(&self, _rect: PhysRect, _backend: CaptureBackend) -> Result<Frame, CaptureError> {
        todo!("WS-1")
    }

    /// Capture the whole virtual desktop. The frame's (0,0) is `virtual_screen()`'s top-left.
    pub fn capture_virtual_screen(&self) -> Result<(Frame, CaptureBackend), CaptureError> {
        self.capture_rect(virtual_screen())
    }

    /// Drop cached duplication sessions (called when no AI Window is open, so Snipa holds no
    /// capture resources while idle).
    pub fn release_sessions(&self) {
        todo!("WS-1")
    }
}

impl Default for CaptureEngine {
    fn default() -> Self {
        Self::new()
    }
}
