//! Unit tests for the recorder. They run without a desktop: frames are synthetic, the encoder
//! is the real Media Foundation one, and `ffprobe` / `ffmpeg` verify the result when present.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicU32;

use futures::executor::block_on;
use parking_lot::Mutex;

use super::*;

const MARKER: [u8; 4] = [40, 220, 40, 255];
const RED: [u8; 4] = [30, 30, 230, 255];
const BLUE: [u8; 4] = [230, 60, 30, 255];
const GREY: [u8; 4] = [128, 128, 128, 255];

/// `body` everywhere except a `MARKER` band across the top quarter.
fn banded(width: u32, height: u32, body: [u8; 4]) -> Frame {
    let mut frame = Frame::solid(width, height, body);
    let band = (height / 4) as usize * width as usize * 4;
    for px in frame.bgra[..band].chunks_exact_mut(4) {
        px.copy_from_slice(&MARKER);
    }
    frame
}

/// Hard-to-compress frame: pseudo-random pixels under a `MARKER` band.
fn noisy(width: u32, height: u32, seed: u32) -> Frame {
    let mut frame = banded(width, height, GREY);
    let band = (height / 4) as usize * width as usize * 4;
    let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    for px in frame.bgra[band..].chunks_exact_mut(4) {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        px[0] = (state >> 8) as u8;
        px[1] = (state >> 16) as u8;
        px[2] = (state >> 24) as u8;
    }
    frame
}

fn close(pixel: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
    (0..3).all(|c| pixel[c].abs_diff(expected[c]) <= tolerance)
}

fn has_tool(name: &str) -> bool {
    Command::new(name).arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
}

struct Probe {
    codec: String,
    width: u32,
    height: u32,
    duration: f64,
}

fn probe(path: &Path) -> Option<Probe> {
    if !has_tool("ffprobe") {
        return None;
    }
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "stream=codec_name,width,height:format=duration", "-of", "default=nw=1"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(output.status.success(), "ffprobe failed: {}", String::from_utf8_lossy(&output.stderr));
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let field = |key: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{key}=")).map(str::to_string));
    Some(Probe {
        codec: field("codec_name").expect("codec"),
        width: field("width").expect("width").parse().expect("width"),
        height: field("height").expect("height").parse().expect("height"),
        duration: field("duration").expect("duration").parse().expect("duration"),
    })
}

/// The decoded picture shown at `seconds`, or `None` without `ffmpeg`.
fn decoded_frame(path: &Path, seconds: f64, width: u32, height: u32) -> Option<Frame> {
    if !has_tool("ffmpeg") {
        return None;
    }
    let output = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-ss", &format!("{seconds:.3}"), "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "bgra", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(output.status.success(), "ffmpeg failed: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout.len(), (width * height * 4) as usize, "decoded frame size");
    Some(Frame { width, height, bgra: output.stdout })
}

fn write_clip(bytes: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("clip.mp4");
    std::fs::write(&path, bytes).expect("write clip");
    (dir, path)
}

fn assert_mp4(bytes: &[u8]) {
    assert!(bytes.len() > 500, "MP4 is only {} bytes", bytes.len());
    assert_eq!(&bytes[4..8], b"ftyp", "an MP4 starts with an ftyp box");
}

/// The marker band is at the top and `body` below it: right way up, right colours.
fn assert_upright(frame: &Frame, body: [u8; 4], what: &str) {
    let (w, h) = (frame.width, frame.height);
    let top = frame.pixel(w / 2, h / 8);
    let bottom = frame.pixel(w / 2, h * 3 / 4);
    assert!(close(top, MARKER, 24), "{what}: top is {top:?}, expected the marker {MARKER:?}");
    assert!(close(bottom, body, 24), "{what}: body is {bottom:?}, expected {body:?}");
}

fn cap(seconds: u32, fps: u32, max_edge: u32, payload: u64) -> RecordingCap {
    RecordingCap { max_seconds: seconds, max_edge, fps, max_payload_bytes: payload, ..RecordingCap::laptop_safe() }
}

fn no_ticks() -> Arc<dyn Fn(u32) + Send + Sync> {
    Arc::new(|_| {})
}

// ---------------------------------------------------------------------------------------------
// Hardware cap
// ---------------------------------------------------------------------------------------------

#[test]
fn cap_tiers() {
    let safe = RecordingCap::laptop_safe();
    let numbers = |c: &RecordingCap| (c.max_seconds, c.max_edge, c.fps, c.max_payload_bytes);

    // Weak in any one respect: never above the laptop-safe cap.
    for (ram, cores, encoder, adapter) in [
        (4.0, 8, true, "Intel(R) UHD Graphics"),
        (31.8, 2, true, "NVIDIA GeForce RTX 4070"),
        (63.9, 16, false, "NVIDIA GeForce RTX 4090"),
        (15.8, 10, true, "Microsoft Basic Render Driver"),
        (0.0, 0, false, ""),
    ] {
        let c = cap_from_specs(ram, cores, encoder, adapter);
        assert_eq!(numbers(&c), numbers(&safe), "{ram} GB, {cores} cores, encoder {encoder}, {adapter}");
        assert!(c.from_hardware);
    }
    assert!(!cap_from_specs(15.8, 10, true, "Microsoft Basic Render Driver").hardware_encoder);
    assert!(!cap_from_specs(63.9, 16, false, "NVIDIA GeForce RTX 4090").hardware_encoder);

    let mid = cap_from_specs(7.8, 4, true, "Intel(R) UHD Graphics");
    assert_eq!(numbers(&mid), (30, 1280, 12, 10 * 1024 * 1024));
    let good = cap_from_specs(15.8, 10, true, "Intel(R) Iris(R) Xe Graphics");
    assert_eq!(numbers(&good), (45, 1280, 15, 15 * 1024 * 1024));
    assert!(good.hardware_encoder && good.from_hardware);
    let top = cap_from_specs(63.7, 24, true, "NVIDIA GeForce RTX 4090");
    assert_eq!(numbers(&top), (60, 1280, 15, 15 * 1024 * 1024));
    // Plenty of RAM but few cores stays in the middle tier.
    assert_eq!(cap_from_specs(63.7, 6, true, "AMD Radeon RX 7600").max_seconds, 30);

    // Sweep: the payload never exceeds 15 MB and the length never exceeds 60 s.
    for ram in [1.0, 6.9, 7.0, 14.9, 15.0, 29.9, 30.0, 128.0, 4096.0] {
        for cores in [1, 3, 4, 7, 8, 11, 12, 64, 512] {
            for encoder in [false, true] {
                let c = cap_from_specs(ram, cores, encoder, "Some GPU");
                assert!(c.max_payload_bytes <= 15 * 1024 * 1024 && c.max_seconds <= 60 && c.fps <= 15);
                assert!(c.max_seconds >= safe.max_seconds && c.max_edge == 1280);
            }
        }
    }
}

#[test]
fn cap_summary_is_one_plain_sentence() {
    let good = cap_from_specs(15.8, 10, true, " Intel(R) Iris(R) Xe Graphics ");
    assert_eq!(good.summary, "16 GB RAM, 10 cores, Intel(R) Iris(R) Xe Graphics with hardware video encoding: up to 45 s at 15 fps");
    let weak = cap_from_specs(3.9, 1, false, "");
    assert_eq!(weak.summary, "4 GB RAM, 1 core, no hardware video encoder: up to 15 s at 10 fps");
    let software = cap_from_specs(15.8, 10, true, "Microsoft Basic Render Driver");
    assert!(software.summary.contains("without hardware video encoding"), "{}", software.summary);
    assert!(!good.summary.contains('\n'));
}

#[test]
fn hardware_check_reports_this_machine() {
    let cap = compute_hardware_cap();
    println!("hardware cap: {cap:?}");
    assert!(cap.from_hardware);
    assert!((15..=60).contains(&cap.max_seconds));
    assert!(cap.max_payload_bytes <= 15 * 1024 * 1024);
    assert!(cap.summary.contains("GB RAM") && cap.summary.contains("up to"));
}

// ---------------------------------------------------------------------------------------------
// Keyframes and storyboard
// ---------------------------------------------------------------------------------------------

#[test]
fn select_keyframes_keeps_changes_and_drops_repeats() {
    let a = Frame::solid(64, 48, [10, 10, 10, 255]);
    let b = Frame::solid(64, 48, [200, 10, 10, 255]);
    let mut nearly_b = b.clone();
    nearly_b.bgra[0] = 190;
    let frames: Vec<(u32, Frame)> = vec![
        (0, a.clone()),
        (100, a.clone()),
        (200, b.clone()),
        (300, nearly_b),
        (400, b.clone()),
        (500, a.clone()),
        (600, a.clone()),
    ];
    assert_eq!(select_keyframes(&frames, KEYFRAME_THRESHOLD), vec![0, 2, 5]);
    // The comparison is against the last *kept* frame, so slow drift is caught once it adds up.
    let drift: Vec<(u32, Frame)> = (0..10).map(|i| (i * 100, Frame::solid(32, 32, [i as u8 * 2, 0, 0, 255]))).collect();
    assert_eq!(select_keyframes(&drift, 1.5), vec![0, 3, 6, 9]);
    assert_eq!(select_keyframes(&frames, 255.0), vec![0], "nothing exceeds the maximum score");
    assert_eq!(select_keyframes(&[], 1.0), Vec::<usize>::new());
    assert_eq!(select_keyframes(&frames[..1], 1.0), vec![0]);
}

#[test]
fn collector_matches_select_keyframes_and_stays_bounded() {
    let vision = VisionSettings::default();
    let frames: Vec<(u32, Frame)> =
        (0..30u32).map(|i| (i * 100, Frame::solid(48, 32, [((i / 4) * 40) as u8, 20, 20, 255]))).collect();
    let mut collector = KeyframeCollector::new(KEYFRAME_THRESHOLD, vision.clone());
    for (t, frame) in &frames {
        collector.offer(*t, frame).unwrap();
    }
    let expected: Vec<u32> = select_keyframes(&frames, KEYFRAME_THRESHOLD).into_iter().map(|i| frames[i].0).collect();
    assert_eq!(collector.kept.iter().map(|k| k.t_ms).collect::<Vec<_>>(), expected);
    assert_eq!(imaging::decode(&collector.kept[1].image.bytes).unwrap(), frames[4].1);

    // Every frame differs: the list is thinned evenly instead of growing without bound.
    let mut busy = KeyframeCollector::new(KEYFRAME_THRESHOLD, vision.clone());
    for i in 0..1000u32 {
        busy.offer(i * 66, &Frame::solid(16, 16, [(i * 37) as u8, ((i / 256) * 80) as u8, 0, 255])).unwrap();
        assert!(busy.kept.len() <= MAX_KEYFRAMES);
    }
    let kept: Vec<u32> = busy.finish().iter().map(|k| k.t_ms).collect();
    assert!((MAX_KEYFRAMES / 2..=MAX_KEYFRAMES + 1).contains(&kept.len()), "{} keyframes", kept.len());
    assert_eq!(kept[0], 0, "the first frame survives thinning");
    assert!(kept.windows(2).all(|w| w[0] < w[1]));
    assert!(*kept.last().unwrap() > 60_000, "the end of the 66 s clip is covered: {kept:?}");
    let middle = kept[kept.len() / 2];
    assert!((20_000..46_000).contains(&middle), "keyframes cover the clip evenly, middle one at {middle} ms: {kept:?}");

    // A final picture held back by the spacing rule is appended when the clip ends...
    let (a, b) = (Frame::solid(16, 16, [0, 0, 0, 255]), Frame::solid(16, 16, [255, 255, 255, 255]));
    let mut spaced = KeyframeCollector::new(KEYFRAME_THRESHOLD, vision.clone());
    spaced.min_gap_ms = 1000;
    spaced.offer(0, &a).unwrap();
    spaced.offer(100, &b).unwrap();
    spaced.offer(200, &b).unwrap();
    assert_eq!(spaced.kept.len(), 1);
    assert_eq!(spaced.finish().iter().map(|k| k.t_ms).collect::<Vec<_>>(), vec![0, 200]);
    // ...but not when the picture went back to the last kept one.
    let mut returned = KeyframeCollector::new(KEYFRAME_THRESHOLD, vision);
    returned.min_gap_ms = 1000;
    returned.offer(0, &a).unwrap();
    returned.offer(100, &b).unwrap();
    returned.offer(200, &a).unwrap();
    assert_eq!(returned.finish().len(), 1);
}

fn recording_with_keyframes(times: &[u32]) -> Recording {
    let image = EncodedImage { mime: "image/png", bytes: vec![1, 2, 3], width: 2, height: 2 };
    Recording {
        mp4: Vec::new(),
        duration_ms: 12_000,
        width: 2,
        height: 2,
        fps: 10,
        keyframes: times.iter().map(|&t_ms| Keyframe { t_ms, image: image.clone() }).collect(),
    }
}

#[test]
fn storyboard_thins_evenly_and_keeps_both_ends() {
    let times: Vec<u32> = (0..20).map(|i| i * 600).collect();
    let recording = recording_with_keyframes(&times);
    let (frames, manifest) = recording.storyboard(8);
    let kept: Vec<u32> = frames.iter().map(|f| f.t_ms).collect();
    assert_eq!(kept.len(), 8);
    assert_eq!((kept[0], kept[7]), (0, 11_400), "first and last keyframes are kept");
    assert!(kept.windows(2).all(|w| w[0] < w[1]));
    let gaps: Vec<u32> = kept.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(gaps.iter().all(|&g| (1200..=1800).contains(&g)), "even spacing, got {gaps:?}");
    assert!(manifest.starts_with("Keyframes from a 12.0 s screen recording, in order: Frame 1 @ 0.0s, Frame 2 @ "), "{manifest}");
    assert!(manifest.ends_with("Frame 8 @ 11.4s."), "{manifest}");
    assert_eq!(manifest.matches("Frame ").count(), 8);

    for max in 2..=19 {
        let (frames, _) = recording.storyboard(max);
        assert_eq!(frames.len(), max);
        assert_eq!((frames[0].t_ms, frames[max - 1].t_ms), (0, 11_400), "max {max}");
    }
}

#[test]
fn storyboard_small_and_degenerate_cases() {
    let recording = recording_with_keyframes(&[0, 2400, 5100]);
    let (frames, manifest) = recording.storyboard(8);
    assert_eq!(frames.len(), 3, "fewer keyframes than the limit are all kept");
    assert_eq!(manifest, "Keyframes from a 12.0 s screen recording, in order: Frame 1 @ 0.0s, Frame 2 @ 2.4s, Frame 3 @ 5.1s.");
    assert_eq!(recording.storyboard(3).0.len(), 3);
    assert_eq!(recording.storyboard(2).0.iter().map(|f| f.t_ms).collect::<Vec<_>>(), vec![0, 5100]);
    assert_eq!(recording.storyboard(1).0.iter().map(|f| f.t_ms).collect::<Vec<_>>(), vec![0]);
    let (none, manifest) = recording.storyboard(0);
    assert!(none.is_empty() && manifest.is_empty());
    let (none, manifest) = recording_with_keyframes(&[]).storyboard(8);
    assert!(none.is_empty() && manifest.is_empty());
}

#[test]
fn thin_indices_are_distinct_and_ordered() {
    for len in 0..40 {
        for max in 0..12 {
            let picked = thin_indices(len, max);
            assert_eq!(picked.len(), len.min(max), "len {len} max {max}");
            assert!(picked.windows(2).all(|w| w[0] < w[1]), "len {len} max {max}: {picked:?}");
            if len > 0 && max > 0 {
                assert_eq!(picked[0], 0);
            }
            if len > 1 && max > 1 {
                assert_eq!(*picked.last().unwrap(), len - 1);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Sizing and bitrate
// ---------------------------------------------------------------------------------------------

#[test]
fn video_plan_scales_to_even_dimensions() {
    let size = |w, h, edge| {
        let p = VideoPlan::new(w, h, edge);
        (p.width, p.height)
    };
    assert_eq!(size(1920, 1200, 1280), (1280, 800));
    assert_eq!(size(1200, 1920, 1280), (800, 1280));
    assert_eq!(size(1280, 800, 1280), (1280, 800), "already at the limit");
    assert_eq!(size(641, 401, 1280), (640, 400), "odd edges are trimmed");
    assert_eq!(size(1921, 1081, 1280), (1280, 720));
    assert_eq!(size(3840, 2160, 1280), (1280, 720));
    assert_eq!(size(1000, 333, 500), (500, 166));
    assert_eq!(size(500, 300, 0), (500, 300), "0 means no limit");
    for (w, h) in [(1, 1), (3, 7), (65, 63), (1919, 1079), (2560, 1), (7, 4000)] {
        let p = VideoPlan::new(w, h, 1280);
        assert!(p.width % 2 == 0 && p.height % 2 == 0, "{w}x{h} -> {p:?}");
        assert!(p.width >= MIN_VIDEO_EDGE && p.height >= MIN_VIDEO_EDGE && p.width <= 1280 && p.height <= 1280);
        assert!(p.content_w <= p.width && p.content_h <= p.height);
    }
}

#[test]
fn video_plan_prepares_frames() {
    // Exact fit: borrowed, untouched.
    let plan = VideoPlan::new(320, 240, 1280);
    let frame = banded(320, 240, RED);
    assert!(matches!(plan.prepare(&frame).unwrap(), Cow::Borrowed(_)));

    // Odd size: cropped, pixels exact.
    let plan = VideoPlan::new(321, 241, 1280);
    let odd = banded(321, 241, RED);
    let cropped = plan.prepare(&odd).unwrap();
    assert_eq!((cropped.width, cropped.height), (320, 240));
    assert_eq!(cropped.pixel(319, 239), RED);
    assert_eq!(cropped.pixel(0, 0), MARKER);

    // Too large: resized.
    let plan = VideoPlan::new(1920, 1200, 640);
    let big = banded(1920, 1200, BLUE);
    let small = plan.prepare_owned(big).unwrap();
    assert_eq!((small.width, small.height), (640, 400));
    assert_eq!(small.pixel(320, 300), BLUE);
    assert_eq!(small.pixel(320, 40), MARKER);

    // Tiny: centred on a black canvas the encoder accepts.
    let plan = VideoPlan::new(20, 10, 1280);
    let tiny = plan.prepare_owned(Frame::solid(20, 10, RED)).unwrap();
    assert_eq!((tiny.width, tiny.height), (MIN_VIDEO_EDGE, MIN_VIDEO_EDGE));
    assert_eq!(tiny.pixel(0, 0), [0, 0, 0, 255]);
    assert_eq!(tiny.pixel(32, 32), RED);
    assert_eq!(tiny.pixel(22, 27), RED);
    assert_eq!(tiny.pixel(21, 27), [0, 0, 0, 255]);
    assert_eq!(tiny.pixel(41, 36), RED);
    assert_eq!(tiny.pixel(42, 37), [0, 0, 0, 255]);

    assert!(plan.prepare(&Frame { width: 4, height: 4, bgra: vec![0; 3] }).is_err());
}

#[test]
fn bitrate_fits_the_payload_budget() {
    // Laptop-safe: 15 s must fit 5 MB with headroom.
    let safe = target_bitrate(1280, 800, 10, 15.0, 5 * 1024 * 1024);
    assert!((safe as f64 * 15.0 / 8.0) < 5.0 * 1024.0 * 1024.0 * 0.9, "{safe}");
    assert!(safe > 1_500_000, "{safe}");
    // 60 s in 15 MB.
    let long = target_bitrate(1280, 800, 15, 60.0, 15 * 1024 * 1024);
    assert!((long as f64 * 60.0 / 8.0) < 15.0 * 1024.0 * 1024.0 * 0.9, "{long}");
    // Short clips are limited by what the picture can use, not by the budget.
    let short = target_bitrate(1280, 800, 10, 2.0, 5 * 1024 * 1024);
    assert_eq!(short, (1280.0 * 800.0 * 10.0 * MAX_BITS_PER_PIXEL) as u32);
    assert!(target_bitrate(64, 64, 10, 60.0, 1024) >= MIN_BITRATE);
    assert!(target_bitrate(320, 240, 10, 0.0, 5 * 1024 * 1024) > 0, "a zero length does not divide by zero");
}

#[test]
fn nv12_conversion_matches_bt709_limited_range() {
    let convert = |bgra: [u8; 4]| {
        let mut out = Vec::new();
        mp4::bgra_to_nv12(&Frame::solid(4, 2, bgra), &mut out);
        assert_eq!(out.len(), 4 * 2 * 3 / 2);
        assert!(out[..8].iter().all(|&y| y == out[0]) && out[8..].chunks_exact(2).all(|uv| uv == &out[8..10]));
        (out[0], out[8], out[9])
    };
    assert_eq!(convert([255, 255, 255, 255]), (235, 128, 128));
    assert_eq!(convert([0, 0, 0, 255]), (16, 128, 128));
    assert_eq!(convert([128, 128, 128, 255]), (126, 128, 128));
    let near = |got: (u8, u8, u8), want: (u8, u8, u8)| {
        assert!(got.0.abs_diff(want.0) <= 1 && got.1.abs_diff(want.1) <= 1 && got.2.abs_diff(want.2) <= 1, "{got:?} vs {want:?}");
    };
    near(convert([0, 0, 255, 255]), (63, 102, 240)); // red
    near(convert([0, 255, 0, 255]), (173, 42, 26)); // green
    near(convert([255, 0, 0, 255]), (32, 240, 118)); // blue

    // Chroma comes from the 2x2 block; luma stays per pixel and rows stay in order.
    let mut frame = Frame::solid(2, 4, [0, 0, 0, 255]);
    frame.bgra[..16].copy_from_slice(&[255; 16]);
    let mut out = Vec::new();
    mp4::bgra_to_nv12(&frame, &mut out);
    assert_eq!(&out[..8], &[235, 235, 235, 235, 16, 16, 16, 16], "top rows first");
}

// ---------------------------------------------------------------------------------------------
// Encoder
// ---------------------------------------------------------------------------------------------

#[test]
fn encode_mp4_is_h264_upright_and_timed() {
    // 2 s at 10 fps: red for the first second, blue for the second.
    let frames: Vec<Frame> = (0..20).map(|i| banded(320, 240, if i < 10 { RED } else { BLUE })).collect();
    let mp4 = encode_mp4(&frames, 10, 800_000).unwrap();
    assert_mp4(&mp4);
    println!("encode_mp4: 20 frames 320x240 -> {} bytes", mp4.len());
    assert!(mp4.len() < 400_000);
    let (_dir, path) = write_clip(&mp4);
    let Some(info) = probe(&path) else {
        println!("ffprobe not found: container checks skipped");
        return;
    };
    assert_eq!((info.codec.as_str(), info.width, info.height), ("h264", 320, 240));
    assert!((info.duration - 2.0).abs() < 0.15, "duration {}", info.duration);
    let early = decoded_frame(&path, 0.4, 320, 240).unwrap();
    let late = decoded_frame(&path, 1.6, 320, 240).unwrap();
    println!("decoded marker {:?} (sent {MARKER:?}), red {:?} (sent {RED:?}), blue {:?} (sent {BLUE:?})", early.pixel(160, 30), early.pixel(160, 180), late.pixel(160, 180));
    assert_upright(&early, RED, "first second");
    assert_upright(&late, BLUE, "second second");
}

#[test]
fn encode_mp4_handles_odd_and_tiny_frames() {
    let odd: Vec<Frame> = (0..8).map(|_| banded(427, 323, BLUE)).collect();
    let mp4 = encode_mp4(&odd, 8, 600_000).unwrap();
    assert_mp4(&mp4);
    let (_dir, path) = write_clip(&mp4);
    if let Some(info) = probe(&path) {
        assert_eq!((info.codec.as_str(), info.width, info.height), ("h264", 426, 322), "odd edges are cropped to even");
        assert_upright(&decoded_frame(&path, 0.5, 426, 322).unwrap(), BLUE, "odd-sized clip");
    }

    let tiny: Vec<Frame> = (0..6).map(|_| Frame::solid(20, 10, RED)).collect();
    let mp4 = encode_mp4(&tiny, 6, 200_000).unwrap();
    assert_mp4(&mp4);
    let (_dir, path) = write_clip(&mp4);
    if let Some(info) = probe(&path) {
        assert_eq!((info.width, info.height), (MIN_VIDEO_EDGE, MIN_VIDEO_EDGE));
        let frame = decoded_frame(&path, 0.5, MIN_VIDEO_EDGE, MIN_VIDEO_EDGE).unwrap();
        assert!(close(frame.pixel(32, 32), RED, 24), "centre is {:?}", frame.pixel(32, 32));
        assert!(close(frame.pixel(4, 4), [0, 0, 0, 255], 24), "padding is {:?}", frame.pixel(4, 4));
    }
}

#[test]
fn encode_mp4_rejects_bad_input() {
    assert!(encode_mp4(&[], 10, 500_000).is_err());
    assert!(encode_mp4(&[Frame::solid(64, 64, RED)], 0, 500_000).is_err());
    assert!(encode_mp4(&[Frame::solid(64, 64, RED), Frame::solid(66, 64, RED)], 10, 500_000).is_err());
    assert!(encode_mp4(&[Frame { width: 64, height: 64, bgra: vec![0; 5] }], 10, 500_000).is_err());
}

#[test]
fn oversized_clip_is_reencoded_under_the_limit() {
    // Noise at a generous bitrate, then a limit at a third of what that produced.
    let frames: Vec<Frame> = (0..20).map(|i| noisy(426, 322, i)).collect();
    let mp4 = encode_mp4(&frames, 10, 4_000_000).unwrap();
    assert_mp4(&mp4);
    let stage = |bytes: &[u8]| {
        let file = TempFile::new("mp4");
        std::fs::write(file.path(), bytes).unwrap();
        file
    };
    // A third of the size: reachable; a twentieth: needs a smaller picture as well.
    for divisor in [3, 20] {
        let limit = (mp4.len() / divisor) as u64;
        let fitted = fit_to_payload(stage(&mp4), 10, 4_000_000, limit, (426, 322), true).unwrap();
        println!("re-encode: {} bytes -> {} bytes at {}x{} (limit {limit})", mp4.len(), fitted.mp4.len(), fitted.width, fitted.height);
        assert_mp4(&fitted.mp4);
        assert!(fitted.mp4.len() as u64 <= limit);
        assert!(fitted.width <= 426 && fitted.height <= 322 && fitted.width % 2 == 0 && fitted.height % 2 == 0);
        let (_dir, path) = write_clip(&fitted.mp4);
        if let Some(info) = probe(&path) {
            assert_eq!((info.codec.as_str(), info.width, info.height), ("h264", fitted.width, fitted.height));
            assert!((info.duration - 2.0).abs() < 0.2, "duration {}", info.duration);
            let frame = decoded_frame(&path, 1.0, fitted.width, fitted.height).unwrap();
            let top = frame.pixel(fitted.width / 2, fitted.height / 8);
            assert!(close(top, MARKER, 30), "re-encoded clip is not upright: top is {top:?}");
        }
    }

    // Already small enough: returned as is.
    let same = fit_to_payload(stage(&mp4), 10, 4_000_000, mp4.len() as u64, (426, 322), true).unwrap();
    assert_eq!((same.mp4.len(), same.width, same.height), (mp4.len(), 426, 322));
    // Impossible limit: a clear error, not a bogus clip.
    assert!(fit_to_payload(stage(&mp4), 10, 4_000_000, 300, (426, 322), true).is_err());
}

#[test]
fn temp_files_are_removed() {
    let path = {
        let file = TempFile::new("mp4");
        std::fs::write(file.path(), b"x").unwrap();
        assert!(file.path().exists());
        file.path().to_path_buf()
    };
    assert!(!path.exists());
}

// ---------------------------------------------------------------------------------------------
// Recorder
// ---------------------------------------------------------------------------------------------

/// A source whose picture changes at 0.35 s and 0.7 s.
fn changing_source(calls: Arc<AtomicU32>) -> impl FnMut() -> anyhow::Result<Frame> + Send + 'static {
    let mut started: Option<Instant> = None;
    move || {
        calls.fetch_add(1, Ordering::SeqCst);
        let elapsed = started.get_or_insert_with(Instant::now).elapsed().as_millis();
        let body = match elapsed {
            0..=349 => RED,
            350..=699 => BLUE,
            _ => GREY,
        };
        Ok(banded(320, 240, body))
    }
}

fn request(seconds_tenths: u64, cap: RecordingCap) -> RecordingRequest {
    RecordingRequest { rect: PhysRect::new(0, 0, 320, 240), duration: Duration::from_millis(seconds_tenths * 100), cap }
}

#[test]
fn recorder_paces_ticks_and_finds_keyframes() {
    let calls = Arc::new(AtomicU32::new(0));
    let ticks = Arc::new(Mutex::new(Vec::<u32>::new()));
    let sink = ticks.clone();
    let on_tick: Arc<dyn Fn(u32) + Send + Sync> = Arc::new(move |remaining| sink.lock().push(remaining));
    let started = Instant::now();
    let handle =
        start_with_source(changing_source(calls.clone()), request(10, cap(15, 10, 1280, 5 << 20)), VisionSettings::default(), on_tick)
            .unwrap();
    let recording = block_on(handle.finish()).unwrap();
    let took = started.elapsed();
    println!(
        "recorded {} ms in {took:?}: {} bytes, {} source calls, keyframes at {:?}, ticks {:?}",
        recording.duration_ms,
        recording.mp4.len(),
        calls.load(Ordering::SeqCst),
        recording.keyframes.iter().map(|k| k.t_ms).collect::<Vec<_>>(),
        ticks.lock()
    );
    assert!(took >= Duration::from_millis(950), "finish waits for the timer");
    assert!((950..=1100).contains(&recording.duration_ms), "duration {}", recording.duration_ms);
    assert_eq!((recording.width, recording.height, recording.fps), (320, 240, 10));
    assert_mp4(&recording.mp4);
    assert!(recording.mp4.len() < 5 << 20);

    // Steady 10 fps for one second.
    let grabbed = calls.load(Ordering::SeqCst);
    assert!((9..=11).contains(&grabbed), "{grabbed} frames captured in 1 s at 10 fps");

    // About five ticks a second, counting down to zero.
    let ticks = ticks.lock().clone();
    assert!((5..=8).contains(&ticks.len()), "ticks {ticks:?}");
    assert!(ticks[0] > 900 && *ticks.last().unwrap() == 0, "ticks {ticks:?}");
    assert!(ticks.windows(2).all(|w| w[0] >= w[1]), "ticks {ticks:?}");

    // One keyframe per picture, each right after its change.
    let times: Vec<u32> = recording.keyframes.iter().map(|k| k.t_ms).collect();
    assert_eq!(times.len(), 3, "keyframes {times:?}");
    assert!(times[0] < 60 && (350..=520).contains(&times[1]) && (700..=870).contains(&times[2]), "keyframes {times:?}");
    let first = imaging::decode(&recording.keyframes[0].image.bytes).unwrap();
    assert_eq!(first, banded(320, 240, RED), "keyframes are lossless");
    assert_eq!(imaging::decode(&recording.keyframes[2].image.bytes).unwrap().pixel(160, 200), GREY);

    let (_dir, path) = write_clip(&recording.mp4);
    if let Some(info) = probe(&path) {
        assert_eq!((info.codec.as_str(), info.width, info.height), ("h264", 320, 240));
        assert!((info.duration - 1.0).abs() < 0.15, "video duration {}", info.duration);
        assert_upright(&decoded_frame(&path, 0.15, 320, 240).unwrap(), RED, "start");
        assert_upright(&decoded_frame(&path, 0.55, 320, 240).unwrap(), BLUE, "middle");
        assert_upright(&decoded_frame(&path, 0.85, 320, 240).unwrap(), GREY, "end");
    }
}

#[test]
fn recorder_stops_early() {
    let calls = Arc::new(AtomicU32::new(0));
    let started = Instant::now();
    let handle =
        start_with_source(changing_source(calls), request(80, cap(15, 10, 1280, 5 << 20)), VisionSettings::default(), no_ticks())
            .unwrap();
    std::thread::sleep(Duration::from_millis(450));
    handle.stop();
    handle.stop();
    let recording = block_on(handle.finish()).unwrap();
    let took = started.elapsed();
    assert!(took < Duration::from_secs(4), "stop ended an 8 s recording after {took:?}");
    assert!((400..=700).contains(&recording.duration_ms), "duration {}", recording.duration_ms);
    assert_mp4(&recording.mp4);
    assert!(recording.keyframes.len() == 2, "red and blue were seen: {:?}", recording.keyframes.iter().map(|k| k.t_ms).collect::<Vec<_>>());
    let (_dir, path) = write_clip(&recording.mp4);
    if let Some(info) = probe(&path) {
        assert!((info.duration - recording.duration_ms as f64 / 1000.0).abs() < 0.15, "video duration {}", info.duration);
    }
}

#[test]
fn recorder_clamps_to_the_cap_and_scales() {
    // 30 s requested, the cap allows 1 s; 1000x600 frames, the cap allows a 500 px edge.
    let source = || Ok(banded(1000, 600, BLUE));
    let request = RecordingRequest {
        rect: PhysRect::new(0, 0, 1000, 600),
        duration: Duration::from_secs(30),
        cap: cap(1, 8, 500, 5 << 20),
    };
    let started = Instant::now();
    let recording = block_on(start_with_source(source, request, VisionSettings::default(), no_ticks()).unwrap().finish()).unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!((950..=1100).contains(&recording.duration_ms), "duration {}", recording.duration_ms);
    assert_eq!((recording.width, recording.height, recording.fps), (500, 300, 8));
    assert_eq!(recording.keyframes.len(), 1);
    assert_eq!((recording.keyframes[0].image.width, recording.keyframes[0].image.height), (500, 300));
    let (_dir, path) = write_clip(&recording.mp4);
    if let Some(info) = probe(&path) {
        assert_eq!((info.width, info.height), (500, 300));
        assert_upright(&decoded_frame(&path, 0.5, 500, 300).unwrap(), BLUE, "scaled clip");
    }
}

#[test]
fn recorder_keeps_noise_under_a_small_payload_cap() {
    let mut seed = 0u32;
    let source = move || {
        seed += 1;
        Ok(noisy(320, 240, seed))
    };
    let limit = 60 * 1024;
    let recording =
        block_on(start_with_source(source, request(10, cap(15, 10, 1280, limit)), VisionSettings::default(), no_ticks()).unwrap().finish())
            .unwrap();
    println!("noise clip: {} bytes at {}x{} under a {limit} byte cap", recording.mp4.len(), recording.width, recording.height);
    assert_mp4(&recording.mp4);
    assert!(recording.mp4.len() as u64 <= limit);
    assert!(recording.keyframes.len() <= MAX_KEYFRAMES + 1);
}

#[test]
fn recorder_reports_bad_requests_and_dead_sources() {
    let ok = || Ok(Frame::solid(64, 64, RED));
    let vision = VisionSettings::default;
    let empty = RecordingRequest { rect: PhysRect::new(0, 0, 0, 40), duration: Duration::from_secs(1), cap: cap(15, 10, 1280, 5 << 20) };
    assert!(start_with_source(ok, empty.clone(), vision(), no_ticks()).is_err());
    assert!(start(CaptureEngine::new(), empty, vision(), no_ticks()).is_err());
    assert!(start_with_source(ok, request(0, cap(15, 10, 1280, 5 << 20)), vision(), no_ticks()).is_err(), "zero length");
    assert!(start_with_source(ok, request(10, cap(0, 10, 1280, 5 << 20)), vision(), no_ticks()).is_err(), "zero cap");
    assert!(start_with_source(ok, request(10, cap(15, 10, 1280, 0)), vision(), no_ticks()).is_err(), "zero payload");

    // A source that never produces a frame: `finish` explains why instead of hanging.
    let dead = || -> anyhow::Result<Frame> { Err(anyhow!("the screen is unavailable")) };
    let started = Instant::now();
    let error = block_on(start_with_source(dead, request(4, cap(15, 10, 1280, 5 << 20)), vision(), no_ticks()).unwrap().finish())
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(format!("{error:#}").contains("the screen is unavailable"), "{error:#}");

    // A source that fails now and then only loses those frames.
    let mut n = 0;
    let flaky = move || {
        n += 1;
        if n % 3 == 0 {
            bail!("hiccup")
        }
        Ok(Frame::solid(64, 64, BLUE))
    };
    let recording = block_on(start_with_source(flaky, request(5, cap(15, 10, 1280, 5 << 20)), vision(), no_ticks()).unwrap().finish())
        .unwrap();
    assert_mp4(&recording.mp4);
}

#[test]
fn dropping_the_handle_cancels_the_recording() {
    let calls = Arc::new(AtomicU32::new(0));
    let handle =
        start_with_source(changing_source(calls.clone()), request(100, cap(15, 10, 1280, 5 << 20)), VisionSettings::default(), no_ticks())
            .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    drop(handle);
    std::thread::sleep(Duration::from_millis(300));
    let after_drop = calls.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(calls.load(Ordering::SeqCst), after_drop, "the capture loop kept running after the handle was dropped");
    assert!(after_drop >= 2);
}

#[test]
fn handle_and_finish_future_are_send() {
    fn assert_send<T: Send>(_: &T) {}
    let handle = start_with_source(
        || Ok(Frame::solid(64, 64, RED)),
        request(2, cap(15, 10, 1280, 5 << 20)),
        VisionSettings::default(),
        no_ticks(),
    )
    .unwrap();
    assert_send(&handle);
    let finish = handle.finish();
    assert_send(&finish);
    block_on(finish).unwrap();
}
