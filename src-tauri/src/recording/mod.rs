//! Length-controlled Window Recording (PRD §6): timed capture, the hardware-aware cap, an
//! H.264 MP4 encoder (Media Foundation) and the keyframe storyboard for image-only models.
//! Owner: WS-1.

use std::sync::Arc;
use std::time::Duration;

use crate::imaging::{EncodedImage, Frame};
use crate::ipc::{PhysRect, RecordingCap, VisionSettings};
use crate::win32::capture::CaptureEngine;

/// PRD §6.2.2: inspect RAM / CPU (`sysinfo`), the DXGI adapter and the available H.264/HEVC
/// encoder MFTs, and derive a ceiling (up to 45-60 s on capable machines, payload <= 15 MB).
/// Only call after the user allowed the hardware check.
pub fn compute_hardware_cap() -> RecordingCap {
    todo!("WS-1")
}

/// Pure function behind `compute_hardware_cap` (unit-testable).
pub fn cap_from_specs(_ram_gb: f64, _cores: usize, _hardware_encoder: bool, _adapter: &str) -> RecordingCap {
    todo!("WS-1")
}

#[derive(Debug, Clone)]
pub struct RecordingRequest {
    /// Screen region to record (physical px).
    pub rect: PhysRect,
    /// Requested length; clamped to `cap.max_seconds`.
    pub duration: Duration,
    pub cap: RecordingCap,
}

#[derive(Debug, Clone)]
pub struct Keyframe {
    pub t_ms: u32,
    pub image: EncodedImage,
}

/// A finished recording.
#[derive(Debug, Clone)]
pub struct Recording {
    /// H.264 MP4, sized to stay under `cap.max_payload_bytes`.
    pub mp4: Vec<u8>,
    pub duration_ms: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Change-detected, deduplicated frames with timestamps (always includes the first frame).
    pub keyframes: Vec<Keyframe>,
}

impl Recording {
    /// The storyboard for image-only providers: at most `max_frames` (PRD: 6-8) keyframes,
    /// evenly thinned if there are more, plus a manifest such as
    /// `Frame 1 @ 0.0s, Frame 2 @ 2.4s, ...` to send as text alongside the images.
    pub fn storyboard(&self, _max_frames: usize) -> (Vec<Keyframe>, String) {
        todo!("WS-1")
    }
}

/// Live handle for an in-progress recording.
pub struct RecordingHandle {
    _private: (),
}

impl RecordingHandle {
    /// Stop early; `finish` then resolves with what was captured so far.
    pub fn stop(&self) {
        todo!("WS-1")
    }

    /// Wait for the timer (or `stop`), encode, and return the clip.
    pub async fn finish(self) -> anyhow::Result<Recording> {
        todo!("WS-1")
    }
}

/// Start recording on a background thread. `on_tick(remaining_ms)` fires about 5 times a
/// second for the countdown UI. Frames are captured at `cap.fps`, scaled so the longest edge
/// is at most `cap.max_edge`, and the bitrate is chosen so the clip fits `cap.max_payload_bytes`.
pub fn start(
    _engine: CaptureEngine,
    _request: RecordingRequest,
    _vision: VisionSettings,
    _on_tick: Arc<dyn Fn(u32) + Send + Sync>,
) -> anyhow::Result<RecordingHandle> {
    todo!("WS-1")
}

/// Encode frames to an H.264 MP4 with Media Foundation's sink writer (hardware MFT when
/// present). All frames must share one size; odd dimensions are cropped to even.
pub fn encode_mp4(_frames: &[Frame], _fps: u32, _bitrate_bps: u32) -> anyhow::Result<Vec<u8>> {
    todo!("WS-1")
}

/// Change detection: walk `frames` (with timestamps) and keep those whose `diff_score` against
/// the last kept frame exceeds `threshold`; always keeps the first frame.
pub fn select_keyframes(_frames: &[(u32, Frame)], _threshold: f32) -> Vec<usize> {
    todo!("WS-1")
}
