//! Native Win32 overlay windows (PRD §2.2, §2.3, §5): the drag-select / freeze overlay and the
//! AI Window frames with their proximity chrome. Zero WebView involvement. Owner: WS-2.
//!
//! Everything runs on one dedicated UI thread with its own message loop; the public handle
//! ([`OverlayManager`]) is `Send + Sync` and posts commands to that thread. Events flow back
//! through the [`OverlaySink`] callback (called on the overlay thread: keep it quick, never
//! block on the overlay from inside it).
//!
//! Mandatory patterns:
//! * every HWND gets `WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`,
//!   is shown with `SW_SHOWNOACTIVATE` and, unless `OverlayOptions::exclude_from_capture` is
//!   false, `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`;
//! * a frame's interior is 100% click-through (no window, or a `WS_EX_TRANSPARENT` tint
//!   window, covers it) while border, handles and buttons stay interactive without taking focus;
//! * coordinates are physical pixels; chrome is sized by the DPI of the monitor it sits on.

use std::sync::Arc;

use crate::imaging::Frame;
use crate::ipc::{PhysRect, WindowKind};

pub type OverlaySink = Arc<dyn Fn(OverlayEvent) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct OverlayOptions {
    /// `false` only for visual debugging / screenshots (`SNIPA_ALLOW_CAPTURE=1`).
    pub exclude_from_capture: bool,
}

impl Default for OverlayOptions {
    fn default() -> Self {
        Self { exclude_from_capture: true }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionMode {
    /// Drag a rectangle (classic Rect snips and new AI Windows).
    Rect,
    /// Draw a closed freehand path.
    Freeform,
    /// Hover highlights top-level windows; click selects one.
    Window,
}

#[derive(Debug, Clone)]
pub struct SelectionRequest {
    /// Echoed in the result so the caller can match it to its purpose.
    pub token: u64,
    pub mode: SelectionMode,
    /// Snapshot of the whole virtual desktop taken just before the overlay opens; it is what the
    /// overlay paints (dimmed) so the screen appears frozen. `frozen` pixel (0,0) is `origin`.
    pub frozen: Arc<Frame>,
    /// Top-left of the virtual desktop in physical px.
    pub origin: (i32, i32),
    /// Selection outline colour (RGB).
    pub accent: [u8; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectionShape {
    Rect,
    /// Path points in physical virtual-desktop px.
    Freeform(Vec<(i32, i32)>),
    /// `HWND` of the picked window.
    Window(isize),
}

/// Look of one AI Window frame.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameSpec {
    pub rect: PhysRect,
    pub kind: WindowKind,
    /// Pastel colour (RGB).
    pub color: [u8; 3],
    /// 0.0 ..= 0.30
    pub fill_opacity: f32,
    /// 0.40 ..= 1.0
    pub border_opacity: f32,
    /// Shown in the action pill in faint monospace, e.g. `Ctrl+Alt+1`. Empty hides it.
    pub hotkey_hint: String,
}

/// Status indicators drawn on a frame regardless of cursor proximity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FrameIndicators {
    /// Bottom-left animated spinner: a request is in flight.
    pub spinner: bool,
    /// Bottom-right pulsing alert badge: an unread answer is waiting.
    pub alert: bool,
    /// `Some((remaining_ms, total_ms))` while recording: the border pulses `--warn` and a
    /// countdown pill with a Stop button is shown.
    pub recording: Option<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OverlayEvent {
    SelectionDone { token: u64, rect: PhysRect, shape: SelectionShape },
    /// Esc, right-click, or a zero-area drag.
    SelectionCancelled { token: u64 },
    /// The user moved or resized a frame. `done` is true on mouse-up.
    FrameRectChanged { id: u8, rect: PhysRect, done: bool },
    CloseClicked { id: u8 },
    CameraClicked { id: u8 },
    RecordClicked { id: u8 },
    StopRecordingClicked { id: u8 },
    AlertClicked { id: u8 },
    /// Only in Click-Interior-to-Capture mode.
    InteriorClicked { id: u8 },
    /// Cursor entered / left the proximity zone (inside or within `PROXIMITY_PX`).
    Proximity { id: u8, near: bool },
}

/// Handle to the overlay thread. Cheap to clone.
#[derive(Clone)]
pub struct OverlayManager {
    _inner: Arc<()>,
}

impl OverlayManager {
    /// Spawn the overlay thread and return once its message loop is ready.
    pub fn start(_options: OverlayOptions, _sink: OverlaySink) -> anyhow::Result<Self> {
        todo!("WS-2")
    }

    /// Show the frozen selection overlay across all monitors. Returns immediately; the outcome
    /// arrives as `SelectionDone` / `SelectionCancelled`. A second call while one is active
    /// cancels the first.
    pub fn begin_selection(&self, _request: SelectionRequest) {
        todo!("WS-2")
    }

    /// Dismiss the selection overlay if it is open (emits `SelectionCancelled`).
    pub fn cancel_selection(&self) {
        todo!("WS-2")
    }

    /// Create (or replace) the frame for Window `id` (1..=5).
    pub fn create_frame(&self, _id: u8, _spec: FrameSpec) {
        todo!("WS-2")
    }

    /// Change colour / opacity / hint / rect of an existing frame.
    pub fn update_frame(&self, _id: u8, _spec: FrameSpec) {
        todo!("WS-2")
    }

    pub fn set_indicators(&self, _id: u8, _indicators: FrameIndicators) {
        todo!("WS-2")
    }

    pub fn destroy_frame(&self, _id: u8) {
        todo!("WS-2")
    }

    pub fn destroy_all_frames(&self) {
        todo!("WS-2")
    }

    /// Hide or show every frame (Minimize to tray leaves the desktop 100% unobstructed).
    pub fn set_all_visible(&self, _visible: bool) {
        todo!("WS-2")
    }

    /// PRD §5.3 Click-Interior-to-Capture: when on, interior clicks emit `InteriorClicked`
    /// instead of passing through.
    pub fn set_click_to_capture(&self, _on: bool) {
        todo!("WS-2")
    }

    /// Current rect of every live frame.
    pub fn frames(&self) -> Vec<(u8, PhysRect)> {
        todo!("WS-2")
    }

    /// Every HWND that belongs to frame `id` (tests: display affinity, ex-styles, hit-testing).
    pub fn frame_hwnds(&self, _id: u8) -> Vec<isize> {
        todo!("WS-2")
    }

    /// Destroy all windows and stop the thread.
    pub fn shutdown(&self) {
        todo!("WS-2")
    }
}
