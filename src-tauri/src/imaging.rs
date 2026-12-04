//! Pixel buffers and the image pipeline (PRD §9.3). Pure CPU code: no Win32, no network.
//! Owner: WS-1.

use std::path::Path;

use crate::ipc::{ImageFormat, ImgRect, PhysRect, VisionSettings};

/// A captured bitmap: tightly packed BGRA8, top-down, `stride == width * 4`, alpha forced to 255.
#[derive(Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Frame({}x{})", self.width, self.height)
    }
}

/// An image ready to upload or save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedImage {
    /// `image/png`, `image/jpeg`, `image/webp` or `image/gif`.
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl Frame {
    /// A solid-colour frame (tests and placeholders).
    pub fn solid(width: u32, height: u32, bgra: [u8; 4]) -> Self {
        let mut buf = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            buf.extend_from_slice(&bgra);
        }
        Self { width, height, bgra: buf }
    }

    /// Copy out a sub-rectangle given in this frame's own pixel space (clamped to bounds).
    pub fn crop(&self, _rect: PhysRect) -> Frame {
        todo!("WS-1")
    }

    /// BGRA of one pixel. Panics when out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [self.bgra[i], self.bgra[i + 1], self.bgra[i + 2], self.bgra[i + 3]]
    }

    /// Paint opaque black over each rectangle (Quick Redact, pre-send redaction).
    pub fn black_out(&mut self, _rects: &[ImgRect]) {
        todo!("WS-1")
    }

    /// Keep only the pixels inside the polygon (frame pixel space); everything else becomes
    /// transparent (alpha 0). Used by Freeform snips.
    pub fn mask_polygon(&mut self, _points: &[(i32, i32)]) {
        todo!("WS-1")
    }

    /// High-quality resize (Lanczos3) so the longest edge equals `max_edge`. No-op when smaller.
    pub fn downscale_to(&self, _max_edge: u32) -> Frame {
        todo!("WS-1")
    }

    /// Mean absolute per-channel difference against `other` on a coarse grid, 0.0 ..= 255.0.
    /// Frames of different sizes return 255.0. Used by the keyframer.
    pub fn diff_score(&self, _other: &Frame) -> f32 {
        todo!("WS-1")
    }
}

/// Encode with settings tuned for speed (PRD §11.1: capture -> encoded in < 60 ms).
pub fn encode(_frame: &Frame, _format: ImageFormat) -> anyhow::Result<EncodedImage> {
    todo!("WS-1")
}

/// PRD §9.3: native resolution up to `native_max_edge`; Lanczos3 downscale to
/// `downscale_max_edge` when the longest edge exceeds it; then a fast PNG encode.
pub fn optimize_for_upload(_frame: &Frame, _vision: &VisionSettings) -> anyhow::Result<EncodedImage> {
    todo!("WS-1")
}

pub fn decode(_bytes: &[u8]) -> anyhow::Result<Frame> {
    todo!("WS-1")
}

pub fn load(_path: &Path) -> anyhow::Result<Frame> {
    todo!("WS-1")
}

/// Write `frame` to `path`; the format follows the extension (png, jpg/jpeg, gif, webp).
pub fn save(_frame: &Frame, _path: &Path) -> anyhow::Result<()> {
    todo!("WS-1")
}
