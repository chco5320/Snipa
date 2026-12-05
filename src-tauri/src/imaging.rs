//! Pixel buffers and the image pipeline (PRD §9.3). Pure CPU code: no Win32, no network.
//! Owner: WS-1.

use std::io::Cursor;
use std::path::Path;

use anyhow::{anyhow, bail, Context};
use fast_image_resize as fir;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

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

/// `diff_score` samples at most about this many columns and rows, so a 1080p compare reads
/// roughly 16 000 pixels instead of two million.
const DIFF_GRID: u32 = 128;

/// JPEG quality for exports: high enough that screenshots of text show no visible ringing.
const JPEG_QUALITY: u8 = 92;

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
    pub fn crop(&self, rect: PhysRect) -> Frame {
        let bounds = PhysRect::new(0, 0, self.width as i32, self.height as i32);
        let Some(r) = rect.intersect(&bounds) else {
            return Frame { width: 0, height: 0, bgra: Vec::new() };
        };
        let (x, y, w, h) = (r.x as usize, r.y as usize, r.w as usize, r.h as usize);
        let src_stride = self.width as usize * 4;
        let mut out = Vec::with_capacity(w * h * 4);
        for row in y..y + h {
            let start = row * src_stride + x * 4;
            out.extend_from_slice(&self.bgra[start..start + w * 4]);
        }
        Frame { width: w as u32, height: h as u32, bgra: out }
    }

    /// BGRA of one pixel. Panics when out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [self.bgra[i], self.bgra[i + 1], self.bgra[i + 2], self.bgra[i + 3]]
    }

    /// Paint opaque black over each rectangle (Quick Redact, pre-send redaction).
    pub fn black_out(&mut self, rects: &[ImgRect]) {
        let (fw, fh) = (self.width as f32, self.height as f32);
        let stride = self.width as usize * 4;
        for r in rects {
            // Grow to whole pixels so a fractional box never leaves a readable sliver.
            let x0 = r.x.floor().clamp(0.0, fw) as usize;
            let y0 = r.y.floor().clamp(0.0, fh) as usize;
            let x1 = (r.x + r.w).ceil().clamp(0.0, fw) as usize;
            let y1 = (r.y + r.h).ceil().clamp(0.0, fh) as usize;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            for row in y0..y1 {
                let line = &mut self.bgra[row * stride + x0 * 4..row * stride + x1 * 4];
                for px in line.chunks_exact_mut(4) {
                    px.copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }
    }

    /// Keep only the pixels inside the polygon (frame pixel space); everything else becomes
    /// transparent (alpha 0). Used by Freeform snips.
    ///
    /// Even-odd rule, sampled at pixel centres. Colour is cleared along with alpha so pixels
    /// outside the selection cannot be recovered from the saved file.
    pub fn mask_polygon(&mut self, points: &[(i32, i32)]) {
        let stride = self.width as usize * 4;
        if stride == 0 {
            return;
        }
        let width = self.width as i64;
        let mut crossings: Vec<f64> = Vec::with_capacity(16);
        for (row, line) in self.bgra.chunks_exact_mut(stride).enumerate() {
            crossings.clear();
            if points.len() >= 3 {
                let yc = row as f64 + 0.5;
                for i in 0..points.len() {
                    let (x0, y0) = points[i];
                    let (x1, y1) = points[(i + 1) % points.len()];
                    let (y0, y1) = (y0 as f64, y1 as f64);
                    // Half-open in y: a vertex shared by two edges is counted exactly once.
                    if (y0 <= yc) != (y1 <= yc) {
                        let t = (yc - y0) / (y1 - y0);
                        crossings.push(x0 as f64 + t * (x1 - x0) as f64);
                    }
                }
                crossings.sort_by(|a, b| a.total_cmp(b));
            }
            // Pixel x is inside when its centre lies in [enter, leave).
            let mut cursor = 0i64;
            for pair in crossings.chunks_exact(2) {
                let enter = ((pair[0] - 0.5).ceil() as i64).clamp(0, width);
                let leave = ((pair[1] - 0.5).ceil() as i64).clamp(0, width);
                if enter > cursor {
                    line[cursor as usize * 4..enter as usize * 4].fill(0);
                }
                cursor = cursor.max(leave);
            }
            if cursor < width {
                line[cursor as usize * 4..].fill(0);
            }
        }
    }

    /// High-quality resize (Lanczos3) so the longest edge equals `max_edge`. No-op when smaller.
    pub fn downscale_to(&self, max_edge: u32) -> Frame {
        let Some((w, h)) = downscaled_size(self.width, self.height, max_edge) else {
            return self.clone();
        };
        self.resize_exact(w, h).unwrap_or_else(|_| self.clone())
    }

    /// Lanczos3 resize to exactly `width` x `height`.
    pub fn resize_exact(&self, width: u32, height: u32) -> anyhow::Result<Frame> {
        if width == self.width && height == self.height {
            return Ok(self.clone());
        }
        let opaque = self.is_opaque();
        let bgra = resize_lanczos3(&self.bgra, self.width, self.height, width, height, fir::PixelType::U8x4, !opaque)?;
        Ok(Frame { width, height, bgra })
    }

    /// Mean absolute per-channel difference against `other` on a coarse grid, 0.0 ..= 255.0.
    /// Frames of different sizes return 255.0. Used by the keyframer.
    pub fn diff_score(&self, other: &Frame) -> f32 {
        if self.width != other.width || self.height != other.height {
            return 255.0;
        }
        if self.width == 0 || self.height == 0 {
            return 0.0;
        }
        let step_x = (self.width / DIFF_GRID).max(1) as usize;
        let step_y = (self.height / DIFF_GRID).max(1) as usize;
        let stride = self.width as usize * 4;
        let mut sum = 0u64;
        let mut samples = 0u64;
        let mut y = step_y / 2;
        while y < self.height as usize {
            let a = &self.bgra[y * stride..(y + 1) * stride];
            let b = &other.bgra[y * stride..(y + 1) * stride];
            let mut x = step_x / 2;
            while x < self.width as usize {
                let i = x * 4;
                sum += a[i].abs_diff(b[i]) as u64 + a[i + 1].abs_diff(b[i + 1]) as u64 + a[i + 2].abs_diff(b[i + 2]) as u64;
                samples += 3;
                x += step_x;
            }
            y += step_y;
        }
        (sum as f64 / samples as f64) as f32
    }

    /// `true` when every pixel has alpha 255 (always the case for screen captures).
    pub fn is_opaque(&self) -> bool {
        self.bgra.chunks_exact(4).fold(0xFFu8, |acc, px| acc & px[3]) == 0xFF
    }

    /// Reject frames whose buffer does not match their dimensions before handing them to a codec.
    fn check(&self) -> anyhow::Result<()> {
        if self.width == 0 || self.height == 0 {
            bail!("cannot encode an empty image");
        }
        if self.bgra.len() != self.width as usize * self.height as usize * 4 {
            bail!("frame buffer is {} bytes, expected {}x{}x4", self.bgra.len(), self.width, self.height);
        }
        Ok(())
    }

    /// RGB bytes, or `None` when some pixel is not fully opaque.
    fn to_rgb_if_opaque(&self) -> Option<Vec<u8>> {
        let mut rgb = vec![0u8; self.width as usize * self.height as usize * 3];
        let mut alpha = 0xFFu8;
        for (dst, src) in rgb.chunks_exact_mut(3).zip(self.bgra.chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            alpha &= src[3];
        }
        (alpha == 0xFF).then_some(rgb)
    }

    fn to_rgba(&self) -> Vec<u8> {
        let mut rgba = self.bgra.clone();
        swap_red_blue(&mut rgba);
        rgba
    }

    /// RGB with transparency composited onto white (formats without alpha).
    fn to_rgb_on_white(&self) -> Vec<u8> {
        let mut rgb = vec![0u8; self.width as usize * self.height as usize * 3];
        for (dst, src) in rgb.chunks_exact_mut(3).zip(self.bgra.chunks_exact(4)) {
            let a = src[3] as u32;
            let over = |c: u8| ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
            dst[0] = over(src[2]);
            dst[1] = over(src[1]);
            dst[2] = over(src[0]);
        }
        rgb
    }
}

/// Target size when the longest edge must shrink to `max_edge`; `None` when no resize is needed.
fn downscaled_size(width: u32, height: u32, max_edge: u32) -> Option<(u32, u32)> {
    let longest = width.max(height);
    if max_edge == 0 || longest <= max_edge {
        return None;
    }
    let scale = max_edge as f64 / longest as f64;
    let shrink = |v: u32| if v == longest { max_edge } else { ((v as f64 * scale).round() as u32).max(1) };
    Some((shrink(width), shrink(height)))
}

fn swap_red_blue(pixels: &mut [u8]) {
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

fn resize_lanczos3(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    pixel: fir::PixelType,
    premultiply_alpha: bool,
) -> anyhow::Result<Vec<u8>> {
    let src = fir::images::ImageRef::new(src_w, src_h, src, pixel).map_err(|e| anyhow!("resize source: {e}"))?;
    let mut dst = fir::images::Image::new(dst_w, dst_h, pixel);
    let options = fir::ResizeOptions::new()
        .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Lanczos3))
        .use_alpha(premultiply_alpha);
    fir::Resizer::new().resize(&src, &mut dst, &options).map_err(|e| anyhow!("resize: {e}"))?;
    Ok(dst.into_vec())
}

/// Lossless PNG tuned for latency: fdeflate (`Fast`) with the `Up` filter. Measured on real
/// desktop captures on the reference machine, `Up` encodes fastest of the PNG filters and
/// yields files within a few percent of the adaptive heuristic at a fraction of its cost.
fn encode_png(pixels: &[u8], width: u32, height: u32, color: ExtendedColorType) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(pixels.len() / 6 + 1024);
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Up)
        .write_image(pixels, width, height, color)
        .context("PNG encode")?;
    Ok(out)
}

fn encode_png_frame(frame: &Frame) -> anyhow::Result<Vec<u8>> {
    match frame.to_rgb_if_opaque() {
        // Opaque captures go out as 24-bit RGB: a quarter less data to filter and deflate.
        Some(rgb) => encode_png(&rgb, frame.width, frame.height, ExtendedColorType::Rgb8),
        None => encode_png(&frame.to_rgba(), frame.width, frame.height, ExtendedColorType::Rgba8),
    }
}

/// Encode with settings tuned for speed (PRD §11.1: capture -> encoded in < 60 ms).
pub fn encode(frame: &Frame, format: ImageFormat) -> anyhow::Result<EncodedImage> {
    frame.check()?;
    let (width, height) = (frame.width, frame.height);
    let (mime, bytes) = match format {
        ImageFormat::Png => ("image/png", encode_png_frame(frame)?),
        ImageFormat::Jpg => {
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
                .encode(&frame.to_rgb_on_white(), width, height, ExtendedColorType::Rgb8)
                .context("JPEG encode")?;
            ("image/jpeg", out)
        }
        ImageFormat::Gif => {
            if width > u16::MAX as u32 || height > u16::MAX as u32 {
                bail!("GIF is limited to 65535 px per side");
            }
            let mut out = Vec::new();
            {
                // Speed 10 trades a little palette quality for a much faster quantiser.
                let mut encoder = image::codecs::gif::GifEncoder::new_with_speed(&mut out, 10);
                encoder.encode(&frame.to_rgba(), width, height, ExtendedColorType::Rgba8).context("GIF encode")?;
            }
            ("image/gif", out)
        }
        ImageFormat::Webp => {
            let mut out = Vec::new();
            let encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
            match frame.to_rgb_if_opaque() {
                Some(rgb) => encoder.encode(&rgb, width, height, ExtendedColorType::Rgb8),
                None => encoder.encode(&frame.to_rgba(), width, height, ExtendedColorType::Rgba8),
            }
            .context("WebP encode")?;
            ("image/webp", out)
        }
    };
    Ok(EncodedImage { mime, bytes, width, height })
}

/// PRD §9.3: native resolution up to `native_max_edge`; Lanczos3 downscale to
/// `downscale_max_edge` when the longest edge exceeds it; then a fast PNG encode.
pub fn optimize_for_upload(frame: &Frame, vision: &VisionSettings) -> anyhow::Result<EncodedImage> {
    frame.check()?;
    let longest = frame.width.max(frame.height);
    // A misconfigured pair (downscale below native) must not shrink images the user asked to
    // keep native, so the larger of the two is the effective limit.
    let limit = vision.downscale_max_edge.max(vision.native_max_edge);
    let target = if longest > limit { downscaled_size(frame.width, frame.height, limit) } else { None };
    let Some((width, height)) = target else {
        return Ok(EncodedImage { mime: "image/png", bytes: encode_png_frame(frame)?, width: frame.width, height: frame.height });
    };
    let bytes = match frame.to_rgb_if_opaque() {
        // Resizing three channels instead of four saves a quarter of the convolution work and
        // the result feeds the encoder without another conversion.
        Some(rgb) => {
            let small = resize_lanczos3(&rgb, frame.width, frame.height, width, height, fir::PixelType::U8x3, false)?;
            encode_png(&small, width, height, ExtendedColorType::Rgb8)?
        }
        None => {
            let small =
                resize_lanczos3(&frame.to_rgba(), frame.width, frame.height, width, height, fir::PixelType::U8x4, true)?;
            encode_png(&small, width, height, ExtendedColorType::Rgba8)?
        }
    };
    Ok(EncodedImage { mime: "image/png", bytes, width, height })
}

/// Decode PNG, JPEG, GIF (first frame) or WebP bytes. Transparency is preserved.
pub fn decode(bytes: &[u8]) -> anyhow::Result<Frame> {
    let image = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("unrecognised image data")?
        .decode()
        .context("image decode")?;
    let rgba = image.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut bgra = rgba.into_raw();
    swap_red_blue(&mut bgra);
    Ok(Frame { width, height, bgra })
}

pub fn load(path: &Path) -> anyhow::Result<Frame> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    decode(&bytes).with_context(|| format!("decode {}", path.display()))
}

/// The format implied by a file extension (png, jpg/jpeg, gif, webp), case-insensitive.
pub fn format_for_path(path: &Path) -> Option<ImageFormat> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpg),
        "gif" => Some(ImageFormat::Gif),
        "webp" => Some(ImageFormat::Webp),
        _ => None,
    }
}

/// Write `frame` to `path`; the format follows the extension (png, jpg/jpeg, gif, webp).
pub fn save(frame: &Frame, path: &Path) -> anyhow::Result<()> {
    let format = format_for_path(path)
        .ok_or_else(|| anyhow!("unsupported image extension: {} (use png, jpg, gif or webp)", path.display()))?;
    let encoded = encode(frame, format)?;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    std::fs::write(path, &encoded.bytes).with_context(|| format!("write {}", path.display()))
}
