//! Length-controlled Window Recording (PRD §6): timed capture, the hardware-aware cap, an
//! H.264 MP4 encoder (Media Foundation) and the keyframe storyboard for image-only models.
//! Owner: WS-1.

mod mp4;

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::Thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};

use crate::imaging::{self, EncodedImage, Frame};
use crate::ipc::{PhysRect, RecordingCap, VisionSettings};
use crate::win32::capture::CaptureEngine;

use mp4::{Mp4Writer, TempFile, HNS_PER_SECOND, MIN_VIDEO_EDGE};

/// `diff_score` above which a recorded frame counts as a new keyframe. A blinking caret or a
/// moving pointer scores well under 0.1; a new paragraph, a scroll or a dialog scores above 2.
pub const KEYFRAME_THRESHOLD: f32 = 1.5;

/// PRD §6.2: no cap may allow a payload above this.
const MAX_PAYLOAD_BYTES: u64 = 15 * 1024 * 1024;

/// Keyframes kept while recording. When a clip changes constantly (video playing in the
/// region) the list is thinned to every other entry, so memory stays bounded.
const MAX_KEYFRAMES: usize = 48;

/// Frames waiting for the encoder. Small on purpose: when the encoder falls behind, frames are
/// dropped (timestamps stay true) instead of piling up in memory.
const FRAME_QUEUE: usize = 4;

const TICK_INTERVAL: Duration = Duration::from_millis(200);

/// Share of the payload budget the video stream may use; the rest covers the MP4 container and
/// the encoder overshooting its target.
const PAYLOAD_HEADROOM: f64 = 0.85;

const MIN_BITRATE: u32 = 120_000;

/// Above this many bits per pixel per frame, screen content gains nothing visible.
const MAX_BITS_PER_PIXEL: f64 = 0.4;

/// PRD §6.2.2: inspect RAM / CPU (`sysinfo`), the DXGI adapter and the available H.264/HEVC
/// encoder MFTs, and derive a ceiling (up to 45-60 s on capable machines, payload <= 15 MB).
/// Only call after the user allowed the hardware check.
pub fn compute_hardware_cap() -> RecordingCap {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    let ram_gb = system.total_memory() as f64 / (1024.0 * 1024.0 * 1024.0);
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    let adapter = primary_adapter_name().unwrap_or_default();
    let encoders = mp4::probe_hardware_encoders();
    tracing::info!(ram_gb, cores, adapter, ?encoders, "hardware check for the recording cap");
    cap_from_specs(ram_gb, cores, !encoders.is_empty(), &adapter)
}

/// Description of the first hardware graphics adapter DXGI lists (the one driving the desktop).
fn primary_adapter_name() -> Option<String> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(index) {
            index += 1;
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            return Some(String::from_utf16_lossy(&desc.Description[..len]).trim().to_string());
        }
    }
    None
}

/// Pure function behind `compute_hardware_cap` (unit-testable).
///
/// Tiers (RAM thresholds sit a little under the nominal size because firmware reserves some):
/// * no hardware encoder, under 8 GB RAM, under 4 cores, or a software display adapter: the
///   laptop-safe numbers (15 s, 10 fps, 5 MB);
/// * hardware encoder, 8 GB, 4 cores: 30 s at 12 fps, 10 MB;
/// * hardware encoder, 16 GB, 8 cores: 45 s at 15 fps, 15 MB;
/// * hardware encoder, 32 GB, 12 cores: 60 s at 15 fps, 15 MB.
pub fn cap_from_specs(ram_gb: f64, cores: usize, hardware_encoder: bool, adapter: &str) -> RecordingCap {
    let adapter = adapter.trim();
    let software_adapter = {
        let lower = adapter.to_ascii_lowercase();
        lower.contains("basic render") || lower.contains("basic display")
    };
    let hardware_encoder = hardware_encoder && !software_adapter;
    let safe = RecordingCap::laptop_safe();
    let (max_seconds, fps, max_payload_bytes) = if !hardware_encoder || ram_gb < 7.0 || cores < 4 {
        (safe.max_seconds, safe.fps, safe.max_payload_bytes)
    } else if ram_gb >= 30.0 && cores >= 12 {
        (60, 15, MAX_PAYLOAD_BYTES)
    } else if ram_gb >= 15.0 && cores >= 8 {
        (45, 15, MAX_PAYLOAD_BYTES)
    } else {
        (30, 12, 10 * 1024 * 1024)
    };
    let graphics = match (adapter.is_empty(), hardware_encoder) {
        (true, true) => "hardware video encoding".to_string(),
        (true, false) => "no hardware video encoder".to_string(),
        (false, true) => format!("{adapter} with hardware video encoding"),
        (false, false) => format!("{adapter} without hardware video encoding"),
    };
    let ram = ram_gb.round().max(1.0) as u64;
    let core_word = if cores == 1 { "core" } else { "cores" };
    RecordingCap {
        max_seconds,
        max_edge: safe.max_edge,
        fps,
        max_payload_bytes: max_payload_bytes.min(MAX_PAYLOAD_BYTES),
        hardware_encoder,
        from_hardware: true,
        summary: format!("{ram} GB RAM, {cores} {core_word}, {graphics}: up to {max_seconds} s at {fps} fps"),
    }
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
    ///
    /// The first and the last keyframe always survive thinning (with `max_frames == 1` only
    /// the first does).
    pub fn storyboard(&self, max_frames: usize) -> (Vec<Keyframe>, String) {
        let frames: Vec<Keyframe> =
            thin_indices(self.keyframes.len(), max_frames).into_iter().map(|i| self.keyframes[i].clone()).collect();
        if frames.is_empty() {
            return (frames, String::new());
        }
        let listing: Vec<String> = frames
            .iter()
            .enumerate()
            .map(|(i, frame)| format!("Frame {} @ {:.1}s", i + 1, frame.t_ms as f64 / 1000.0))
            .collect();
        let manifest = format!(
            "Keyframes from a {:.1} s screen recording, in order: {}.",
            self.duration_ms as f64 / 1000.0,
            listing.join(", ")
        );
        (frames, manifest)
    }
}

/// `max` indices spread evenly over `0..len`, always including the first and the last.
fn thin_indices(len: usize, max: usize) -> Vec<usize> {
    if len <= max {
        return (0..len).collect();
    }
    match max {
        0 => Vec::new(),
        1 => vec![0],
        _ => (0..max).map(|i| (i * (len - 1) + (max - 1) / 2) / (max - 1)).collect(),
    }
}

/// How source frames are fitted to the video: scaled so the longest edge is at most the cap's
/// `max_edge`, made even, and (for very small regions) centred on a canvas the encoder accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VideoPlan {
    content_w: u32,
    content_h: u32,
    width: u32,
    height: u32,
}

impl VideoPlan {
    fn new(source_w: u32, source_h: u32, max_edge: u32) -> Self {
        let longest = source_w.max(source_h).max(1);
        let scale = if max_edge > 0 && longest > max_edge { max_edge as f64 / longest as f64 } else { 1.0 };
        let fit = |v: u32| (((v as f64 * scale).round() as u32) & !1).max(2);
        let (content_w, content_h) = (fit(source_w), fit(source_h));
        Self { content_w, content_h, width: content_w.max(MIN_VIDEO_EDGE), height: content_h.max(MIN_VIDEO_EDGE) }
    }

    /// `frame` at the video's size; borrowed when it already fits.
    fn prepare<'a>(&self, frame: &'a Frame) -> anyhow::Result<Cow<'a, Frame>> {
        if frame.width == 0 || frame.height == 0 || frame.bgra.len() != frame.width as usize * frame.height as usize * 4 {
            bail!("malformed {}x{} frame", frame.width, frame.height);
        }
        let (cw, ch) = (self.content_w, self.content_h);
        let content: Cow<'a, Frame> = if (frame.width, frame.height) == (cw, ch) {
            Cow::Borrowed(frame)
        } else if frame.width >= cw && frame.width - cw <= 1 && frame.height >= ch && frame.height - ch <= 1 {
            // Only an odd edge to trim: cropping keeps every remaining pixel exact.
            Cow::Owned(frame.crop(PhysRect::new(0, 0, cw as i32, ch as i32)))
        } else {
            Cow::Owned(frame.resize_exact(cw, ch)?)
        };
        if (self.width, self.height) == (cw, ch) {
            return Ok(content);
        }
        let mut canvas = Frame::solid(self.width, self.height, [0, 0, 0, 255]);
        let (left, top) = (((self.width - cw) / 2) as usize, ((self.height - ch) / 2) as usize);
        let (src_stride, dst_stride) = (cw as usize * 4, self.width as usize * 4);
        for (row, line) in content.bgra.chunks_exact(src_stride).enumerate() {
            let start = (top + row) * dst_stride + left * 4;
            canvas.bgra[start..start + src_stride].copy_from_slice(line);
        }
        Ok(Cow::Owned(canvas))
    }

    fn prepare_owned(&self, frame: Frame) -> anyhow::Result<Frame> {
        let changed = match self.prepare(&frame)? {
            Cow::Owned(prepared) => Some(prepared),
            Cow::Borrowed(_) => None,
        };
        Ok(changed.unwrap_or(frame))
    }
}

/// Bitrate that keeps a clip of `seconds` inside `max_payload_bytes`, without spending more
/// than screen content can use on short clips.
fn target_bitrate(width: u32, height: u32, fps: u32, seconds: f64, max_payload_bytes: u64) -> u32 {
    let budget = max_payload_bytes as f64 * 8.0 * PAYLOAD_HEADROOM / seconds.max(0.5);
    let useful = (width as f64 * height as f64 * fps as f64 * MAX_BITS_PER_PIXEL).max(600_000.0);
    budget.min(useful).clamp(MIN_BITRATE as f64, u32::MAX as f64) as u32
}

/// Live handle for an in-progress recording.
pub struct RecordingHandle {
    stop: Arc<AtomicBool>,
    capture_thread: Thread,
    result: Option<tokio::sync::oneshot::Receiver<anyhow::Result<Recording>>>,
}

impl RecordingHandle {
    /// Stop early; `finish` then resolves with what was captured so far.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.capture_thread.unpark();
    }

    /// Wait for the timer (or `stop`), encode, and return the clip.
    pub async fn finish(mut self) -> anyhow::Result<Recording> {
        let receiver = self.result.take().ok_or_else(|| anyhow!("the recording result was already taken"))?;
        receiver.await.map_err(|_| anyhow!("the recording thread ended without a result"))?
    }
}

impl Drop for RecordingHandle {
    /// A handle dropped without `finish` cancels the recording instead of leaving the capture
    /// loop running to its deadline.
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start recording on a background thread. `on_tick(remaining_ms)` fires about 5 times a
/// second for the countdown UI. Frames are captured at `cap.fps`, scaled so the longest edge
/// is at most `cap.max_edge`, and the bitrate is chosen so the clip fits `cap.max_payload_bytes`.
pub fn start(
    engine: CaptureEngine,
    request: RecordingRequest,
    vision: VisionSettings,
    on_tick: Arc<dyn Fn(u32) + Send + Sync>,
) -> anyhow::Result<RecordingHandle> {
    let rect = request.rect;
    if rect.is_empty() {
        bail!("the recording region is empty");
    }
    let source = move || engine.capture_rect(rect).map(|(frame, _)| frame).map_err(anyhow::Error::from);
    start_with_source(source, request, vision, on_tick)
}

/// `start` with the frames coming from `source` instead of the screen (the recorder's own
/// tests use it; `request.rect` only supplies the frame size). `source` is called once per
/// frame on the capture thread.
pub fn start_with_source<S>(
    source: S,
    request: RecordingRequest,
    vision: VisionSettings,
    on_tick: Arc<dyn Fn(u32) + Send + Sync>,
) -> anyhow::Result<RecordingHandle>
where
    S: FnMut() -> anyhow::Result<Frame> + Send + 'static,
{
    let RecordingRequest { rect, duration, cap } = request;
    if rect.is_empty() {
        bail!("the recording region is empty");
    }
    let total = duration.min(Duration::from_secs(cap.max_seconds as u64));
    if total.is_zero() {
        bail!("the recording length is zero");
    }
    let max_payload = cap.max_payload_bytes.min(MAX_PAYLOAD_BYTES);
    if max_payload == 0 {
        bail!("the recording payload limit is zero");
    }
    let fps = cap.fps.clamp(1, 60);
    let plan = VideoPlan::new(rect.w as u32, rect.h as u32, cap.max_edge);
    let bitrate = target_bitrate(plan.width, plan.height, fps, total.as_secs_f64(), max_payload);
    let encoder = EncoderJob { plan, fps, bitrate, allow_hardware: cap.hardware_encoder, max_payload, vision };

    let stop = Arc::new(AtomicBool::new(false));
    let (frames_tx, frames_rx) = mpsc::sync_channel::<Message>(FRAME_QUEUE);
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();

    let encoder_stop = stop.clone();
    std::thread::Builder::new()
        .name("snipa-rec-encode".into())
        .spawn(move || {
            let result = encoder.run(frames_rx);
            // Whatever ended the encoder, the capture loop has nothing left to feed.
            encoder_stop.store(true, Ordering::SeqCst);
            let _ = result_tx.send(result);
        })
        .context("start the encoder thread")?;

    let capture_stop = stop.clone();
    let capture = std::thread::Builder::new()
        .name("snipa-rec-capture".into())
        .spawn(move || capture_loop(source, plan, fps, total, &capture_stop, &frames_tx, on_tick.as_ref()))
        .context("start the capture thread")?;

    Ok(RecordingHandle { stop, capture_thread: capture.thread().clone(), result: Some(result_rx) })
}

enum Message {
    Frame { t_ms: u32, frame: Frame },
    /// The capture loop is done. `error` is set when it could not deliver a single frame.
    End { elapsed_ms: u32, error: Option<String> },
}

/// Capture at a steady rate until the deadline or `stop`, handing frames to the encoder.
fn capture_loop<S>(
    mut source: S,
    plan: VideoPlan,
    fps: u32,
    total: Duration,
    stop: &AtomicBool,
    frames: &SyncSender<Message>,
    on_tick: &(dyn Fn(u32) + Send + Sync),
) where
    S: FnMut() -> anyhow::Result<Frame>,
{
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let started = Instant::now();
    let deadline = started + total;
    let mut next_tick = started;
    let mut slot = 0u64;
    let mut delivered = 0u32;
    let mut first_error: Option<String> = None;

    'recording: loop {
        // Frame times are fixed points on the clock, so one slow capture does not shift the rest.
        let slot_time = started + interval.mul_f64(slot as f64);
        loop {
            let now = Instant::now();
            if now >= next_tick {
                on_tick(deadline.saturating_duration_since(now).as_millis() as u32);
                while next_tick <= now {
                    next_tick += TICK_INTERVAL;
                }
            }
            if stop.load(Ordering::SeqCst) || now >= deadline {
                break 'recording;
            }
            if now >= slot_time {
                break;
            }
            std::thread::park_timeout(slot_time.min(next_tick).min(deadline) - now);
        }

        let captured_at = Instant::now();
        match source().and_then(|frame| plan.prepare_owned(frame)) {
            Ok(frame) => {
                let t_ms = (captured_at - started).as_millis() as u32;
                match frames.try_send(Message::Frame { t_ms, frame }) {
                    Ok(()) => delivered += 1,
                    // The encoder is behind: skip this frame rather than queue without bound.
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => break 'recording,
                }
            }
            Err(error) => {
                first_error.get_or_insert_with(|| format!("{error:#}"));
            }
        }

        // Next slot; when this capture overran, skip the slots that are already in the past.
        let position = started.elapsed().as_secs_f64() / interval.as_secs_f64();
        slot = (slot + 1).max((position + 0.5).floor() as u64);
    }

    on_tick(0);
    let elapsed_ms = started.elapsed().min(total).as_millis() as u32;
    let error = if delivered == 0 { Some(first_error.unwrap_or_else(|| "no frame was captured".into())) } else { None };
    let _ = frames.send(Message::End { elapsed_ms, error });
}

/// Incremental change detection with a bounded list of encoded keyframes.
struct KeyframeCollector {
    threshold: f32,
    vision: VisionSettings,
    last_kept: Option<Frame>,
    kept: Vec<Keyframe>,
    /// Minimum spacing between keyframes. Zero until the list first overflows; it then grows so
    /// a constantly changing clip is sampled evenly instead of filling up with its first seconds.
    min_gap_ms: u32,
    /// The newest changed frame that was skipped only because of `min_gap_ms`.
    skipped: Option<(u32, Frame)>,
}

impl KeyframeCollector {
    fn new(threshold: f32, vision: VisionSettings) -> Self {
        Self { threshold, vision, last_kept: None, kept: Vec::new(), min_gap_ms: 0, skipped: None }
    }

    /// Same rule as [`select_keyframes`], applied one frame at a time.
    fn offer(&mut self, t_ms: u32, frame: &Frame) -> anyhow::Result<()> {
        let changed = match &self.last_kept {
            None => true,
            Some(last) => frame.diff_score(last) > self.threshold,
        };
        if !changed {
            // Back to the last kept picture: nothing is pending any more.
            self.skipped = None;
            return Ok(());
        }
        let last_time = self.kept.last().map(|k| k.t_ms);
        if last_time.is_some_and(|last| t_ms.saturating_sub(last) < self.min_gap_ms) {
            self.skipped = Some((t_ms, frame.clone()));
            return Ok(());
        }
        self.keep(t_ms, frame)
    }

    fn keep(&mut self, t_ms: u32, frame: &Frame) -> anyhow::Result<()> {
        let image = imaging::optimize_for_upload(frame, &self.vision).context("encode keyframe")?;
        self.kept.push(Keyframe { t_ms, image });
        self.last_kept = Some(frame.clone());
        self.skipped = None;
        if self.kept.len() > MAX_KEYFRAMES {
            // Keep every other keyframe and space new ones as far apart as the survivors.
            let mut index = 0;
            self.kept.retain(|_| {
                index += 1;
                index % 2 == 1
            });
            let span = t_ms - self.kept[0].t_ms;
            self.min_gap_ms = (span / self.kept.len() as u32).max(self.min_gap_ms * 2).max(1);
        }
        Ok(())
    }

    /// The keyframes, ending with the clip's final picture when spacing had held it back.
    fn finish(mut self) -> Vec<Keyframe> {
        if let Some((t_ms, frame)) = self.skipped.take() {
            if let Err(error) = self.keep(t_ms, &frame) {
                tracing::warn!(%error, "could not encode the final keyframe");
            }
        }
        self.kept
    }
}

struct EncoderJob {
    plan: VideoPlan,
    fps: u32,
    bitrate: u32,
    allow_hardware: bool,
    max_payload: u64,
    vision: VisionSettings,
}

impl EncoderJob {
    /// Encode frames as they arrive; only one raw frame is held at a time.
    fn run(self, frames: Receiver<Message>) -> anyhow::Result<Recording> {
        let file = TempFile::new("mp4");
        let mut writer =
            Mp4Writer::create(file.path(), self.plan.width, self.plan.height, self.fps, self.bitrate, self.allow_hardware)?;
        tracing::debug!(
            width = self.plan.width,
            height = self.plan.height,
            fps = self.fps,
            bitrate = self.bitrate,
            hardware = writer.hardware(),
            "recording encoder ready"
        );
        let mut keyframes = KeyframeCollector::new(KEYFRAME_THRESHOLD, self.vision.clone());
        // A frame is written once the next one arrives, so it gets its real display duration.
        let mut pending: Option<(u32, Frame)> = None;
        let elapsed_ms = loop {
            match frames.recv() {
                Ok(Message::Frame { t_ms, frame }) => {
                    if let Some((shown_at, shown)) = pending.take() {
                        writer.write(&shown, hns(shown_at), hns(t_ms.saturating_sub(shown_at)))?;
                    }
                    keyframes.offer(t_ms, &frame)?;
                    pending = Some((t_ms, frame));
                }
                Ok(Message::End { elapsed_ms, error }) => {
                    if let Some(error) = error {
                        bail!("nothing could be recorded: {error}");
                    }
                    break elapsed_ms;
                }
                Err(_) => bail!("the capture thread ended unexpectedly"),
            }
        };
        let (shown_at, shown) = pending.ok_or_else(|| anyhow!("nothing could be recorded"))?;
        let frame_ms = 1000 / self.fps;
        let duration_ms = elapsed_ms.max(shown_at + frame_ms.min(40));
        writer.write(&shown, hns(shown_at), hns(duration_ms - shown_at))?;
        drop(shown);
        writer.finish()?;
        let size = (self.plan.width, self.plan.height);
        let clip = fit_to_payload(file, self.fps, self.bitrate, self.max_payload, size, self.allow_hardware)?;
        Ok(Recording {
            mp4: clip.mp4,
            duration_ms,
            width: clip.width,
            height: clip.height,
            fps: self.fps,
            keyframes: keyframes.finish(),
        })
    }
}

fn hns(ms: u32) -> i64 {
    ms as i64 * (HNS_PER_SECOND / 1000)
}

/// A clip that fits the payload limit, and the picture size it ended up with.
struct FittedClip {
    mp4: Vec<u8>,
    width: u32,
    height: u32,
}

/// Read the finished clip; when it is over the payload limit, re-encode it until it fits:
/// first at a lower bitrate, then (encoders have a floor on busy pictures) also smaller.
fn fit_to_payload(
    file: TempFile,
    fps: u32,
    bitrate: u32,
    max_payload: u64,
    size: (u32, u32),
    allow_hardware: bool,
) -> anyhow::Result<FittedClip> {
    let mut current = file;
    let mut bitrate = bitrate;
    let (mut width, mut height) = size;
    let mut mp4 = std::fs::read(current.path()).context("read the encoded clip")?;
    for attempt in 0..5 {
        if mp4.len() as u64 <= max_payload {
            return Ok(FittedClip { mp4, width, height });
        }
        let ratio = max_payload as f64 / mp4.len() as f64;
        bitrate = ((bitrate as f64 * ratio * 0.8) as u32).max(MIN_BITRATE / 8);
        // From the second attempt on the bitrate alone was not enough: shrink the picture by
        // the same factor the size has to shrink (area scales with the square of the edge).
        let scaled = (attempt > 0).then(|| {
            let factor = (ratio * 0.7).sqrt().min(0.8);
            let shrink = |v: u32| (((v as f64 * factor) as u32) & !1).max(MIN_VIDEO_EDGE);
            (shrink(width), shrink(height))
        });
        tracing::debug!(size = mp4.len(), max_payload, bitrate, ?scaled, "clip over the payload limit, re-encoding");
        let smaller = TempFile::new("mp4");
        (width, height) = mp4::transcode(current.path(), smaller.path(), fps, bitrate, scaled, allow_hardware)?;
        mp4 = std::fs::read(smaller.path()).context("read the re-encoded clip")?;
        current = smaller;
    }
    if mp4.len() as u64 <= max_payload {
        return Ok(FittedClip { mp4, width, height });
    }
    bail!("the clip is {} KB and could not be brought under the {} KB limit", mp4.len() / 1024, max_payload / 1024)
}

/// Encode frames to an H.264 MP4 with Media Foundation's sink writer (hardware MFT when
/// present). All frames must share one size; odd dimensions are cropped to even.
pub fn encode_mp4(frames: &[Frame], fps: u32, bitrate_bps: u32) -> anyhow::Result<Vec<u8>> {
    let first = frames.first().ok_or_else(|| anyhow!("no frames to encode"))?;
    if fps == 0 {
        bail!("the frame rate is zero");
    }
    if let Some(other) = frames.iter().find(|f| (f.width, f.height) != (first.width, first.height)) {
        bail!("frames differ in size: {}x{} and {}x{}", first.width, first.height, other.width, other.height);
    }
    // No scaling here: `max_edge` 0 keeps the source size (made even).
    let plan = VideoPlan::new(first.width, first.height, 0);
    let file = TempFile::new("mp4");
    let mut writer = Mp4Writer::create(file.path(), plan.width, plan.height, fps, bitrate_bps, true)?;
    for (index, frame) in frames.iter().enumerate() {
        let start = index as i64 * HNS_PER_SECOND / fps as i64;
        let end = (index as i64 + 1) * HNS_PER_SECOND / fps as i64;
        writer.write(plan.prepare(frame)?.as_ref(), start, end - start)?;
    }
    writer.finish()?;
    std::fs::read(file.path()).context("read the encoded clip")
}

/// Change detection: walk `frames` (with timestamps) and keep those whose `diff_score` against
/// the last kept frame exceeds `threshold`; always keeps the first frame.
pub fn select_keyframes(frames: &[(u32, Frame)], threshold: f32) -> Vec<usize> {
    let mut kept: Vec<usize> = Vec::new();
    for (index, (_, frame)) in frames.iter().enumerate() {
        match kept.last() {
            Some(&last) if frame.diff_score(&frames[last].1) <= threshold => {}
            _ => kept.push(index),
        }
    }
    kept
}

#[cfg(test)]
mod tests;
