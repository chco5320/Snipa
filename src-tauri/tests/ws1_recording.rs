//! WS-1 desktop tests: timed recordings of a real window through the capture engine and the
//! Media Foundation encoder. Both tests hold the cross-process desktop lock.

mod ws1_support;

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use snipa_lib::imaging::{self, Frame};
use snipa_lib::ipc::{PhysRect, RecordingCap, VisionSettings};
use snipa_lib::recording::{self, Recording, RecordingRequest};
use snipa_lib::win32::capture::{monitors, CaptureEngine};
use ws1_support::{close_to, desktop_lock, init_dpi, Bgr, TestWindow};

const MARKER: Bgr = [40, 220, 40];
const RED: Bgr = [30, 30, 230];
const BLUE: Bgr = [230, 60, 30];
const GREY: Bgr = [128, 128, 128];
/// H.264 is lossy and limited-range: decoded colours land within a few levels of the source.
const VIDEO_TOLERANCE: u8 = 28;

/// A window-sized rectangle near the top-left of the primary monitor.
fn window_rect() -> PhysRect {
    init_dpi();
    let monitor = monitors().into_iter().next().expect("at least one monitor");
    PhysRect::new(monitor.rect.x + 60, monitor.rect.y + 60, 320, 240)
}

fn has_tool(name: &str) -> bool {
    Command::new(name).arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// Codec, width, height and duration as `ffprobe` reports them, or `None` without `ffprobe`.
fn probe(path: &Path) -> Option<(String, u32, u32, f64)> {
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
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")).map(str::to_string))
            .unwrap_or_else(|| panic!("ffprobe did not report {key}: {text}"))
    };
    Some((
        field("codec_name"),
        field("width").parse().expect("width"),
        field("height").parse().expect("height"),
        field("duration").parse().expect("duration"),
    ))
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
    assert_eq!(output.stdout.len(), (width * height * 4) as usize, "decoded frame size at {seconds} s");
    Some(Frame { width, height, bgra: output.stdout })
}

/// The marker band is across the top and `body` below it: right way up, right colours.
fn assert_upright(frame: &Frame, body: Bgr, what: &str) {
    let top = frame.pixel(frame.width / 2, frame.height / 8);
    let bottom = frame.pixel(frame.width / 2, frame.height * 3 / 4);
    assert!(close_to(top, MARKER, VIDEO_TOLERANCE), "{what}: top is {top:?}, expected the marker {MARKER:?}");
    assert!(close_to(bottom, body, VIDEO_TOLERANCE), "{what}: body is {bottom:?}, expected {body:?}");
}

fn assert_mp4(recording: &Recording, cap: &RecordingCap) {
    assert!(recording.mp4.len() > 500, "the MP4 is only {} bytes", recording.mp4.len());
    assert!(recording.mp4.len() as u64 <= cap.max_payload_bytes, "the MP4 is over the payload cap");
    assert_eq!(&recording.mp4[4..8], b"ftyp", "an MP4 starts with an ftyp box");
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("tokio runtime")
}

#[test]
fn two_second_clip_of_a_changing_window() {
    let _desktop = desktop_lock();
    let rect = window_rect();
    let window = TestWindow::open(rect, RED);
    window.paint(RED, Some(MARKER));

    let cap = recording::compute_hardware_cap();
    println!("cap: {}", cap.summary);
    let ticks = Arc::new(Mutex::new(Vec::<u32>::new()));
    let seen = ticks.clone();
    let request = RecordingRequest { rect, duration: Duration::from_secs(2), cap: cap.clone() };
    let started = Instant::now();
    let handle = recording::start(
        CaptureEngine::new(),
        request,
        VisionSettings::default(),
        Arc::new(move |remaining| seen.lock().unwrap().push(remaining)),
    )
    .expect("start recording");

    // Two colour changes while the clip runs; the times are measured, not assumed.
    let mut changes = Vec::new();
    for (at_ms, colour) in [(650u64, BLUE), (1350, GREY)] {
        std::thread::sleep(Duration::from_millis(at_ms).saturating_sub(started.elapsed()));
        window.paint_now(colour, Some(MARKER));
        changes.push((started.elapsed().as_millis() as u32, colour));
    }

    let recording = runtime().block_on(handle.finish()).expect("finish recording");
    let wall = started.elapsed();
    drop(window);

    let times: Vec<u32> = recording.keyframes.iter().map(|k| k.t_ms).collect();
    println!(
        "recorded {} ms in {wall:.2?}: {} bytes, {}x{} at {} fps, keyframes at {times:?}, changes at {:?}, ticks {:?}",
        recording.duration_ms,
        recording.mp4.len(),
        recording.width,
        recording.height,
        recording.fps,
        changes.iter().map(|c| c.0).collect::<Vec<_>>(),
        ticks.lock().unwrap(),
    );

    assert_mp4(&recording, &cap);
    assert_eq!((recording.width, recording.height, recording.fps), (320, 240, cap.fps));
    assert!((1800..=2300).contains(&recording.duration_ms), "duration {} ms", recording.duration_ms);
    assert!(wall < Duration::from_secs(6), "a 2 s clip took {wall:?} to record and encode");

    // Countdown: starts near the full length, never goes up, ends at zero.
    let ticks = ticks.lock().unwrap().clone();
    assert!(ticks.len() >= 8, "about five ticks a second expected, got {ticks:?}");
    assert!(ticks[0] > 1700 && *ticks.last().unwrap() == 0, "ticks {ticks:?}");
    assert!(ticks.windows(2).all(|w| w[0] >= w[1]), "ticks {ticks:?}");

    // Keyframes: the first frame, then one shortly after each colour change, each showing the
    // new colour the right way up.
    assert_eq!(times[0], 0, "the first frame is always a keyframe");
    assert_eq!(times.len(), 3, "one keyframe per distinct picture: {times:?}");
    let first = imaging::decode(&recording.keyframes[0].image.bytes).expect("decode keyframe");
    assert_eq!((first.width, first.height), (320, 240));
    assert_upright(&first, RED, "first keyframe");
    for ((changed_at, colour), keyframe) in changes.iter().zip(&recording.keyframes[1..]) {
        let delay = keyframe.t_ms as i64 - *changed_at as i64;
        assert!((-120..=400).contains(&delay), "keyframe at {} ms for a change at {changed_at} ms", keyframe.t_ms);
        let image = imaging::decode(&keyframe.image.bytes).expect("decode keyframe");
        assert_upright(&image, *colour, "keyframe after a change");
    }
    let (storyboard, manifest) = recording.storyboard(8);
    assert_eq!(storyboard.len(), 3);
    assert!(manifest.contains("Frame 1 @ 0.0s") && manifest.contains("Frame 3 @"), "{manifest}");

    // What a player sees: H.264, the window's size, two seconds, upright, the colours in order.
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("clip.mp4");
    std::fs::write(&path, &recording.mp4).expect("write clip");
    match probe(&path) {
        Some((codec, width, height, duration)) => {
            assert_eq!((codec.as_str(), width, height), ("h264", 320, 240));
            assert!((duration - 2.0).abs() < 0.35, "ffprobe duration {duration}");
        }
        None => println!("ffprobe is not on PATH: container checks skipped"),
    }
    let moments = [(0.3, RED), (changes[0].0 as f64 / 1000.0 + 0.4, BLUE), (1.85, GREY)];
    for (seconds, colour) in moments {
        match decoded_frame(&path, seconds, 320, 240) {
            Some(frame) => assert_upright(&frame, colour, &format!("decoded frame at {seconds:.2} s")),
            None => println!("ffmpeg is not on PATH: decoded-frame checks skipped"),
        }
    }
}

#[test]
fn stop_ends_a_recording_early() {
    let _desktop = desktop_lock();
    let rect = window_rect();
    let window = TestWindow::open(rect, BLUE);
    window.paint(BLUE, Some(MARKER));

    // The laptop-safe cap has no hardware encoder: this run covers the software path.
    let cap = RecordingCap::laptop_safe();
    let request = RecordingRequest { rect, duration: Duration::from_secs(10), cap: cap.clone() };
    let started = Instant::now();
    let handle = recording::start(CaptureEngine::new(), request, VisionSettings::default(), Arc::new(|_| {}))
        .expect("start recording");

    // As the app does it: the handle moves into a task that stops and then awaits the clip.
    let runtime = runtime();
    let task = runtime.spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        handle.stop();
        handle.finish().await
    });
    let recording = runtime.block_on(task).expect("recording task").expect("finish recording");
    let wall = started.elapsed();
    drop(window);

    println!("stopped after {} ms of a 10 s request, back in {wall:.2?}, {} bytes", recording.duration_ms, recording.mp4.len());
    assert!(wall < Duration::from_secs(4), "stop() did not end the 10 s recording early: {wall:?}");
    assert!((500..=1300).contains(&recording.duration_ms), "duration {} ms", recording.duration_ms);
    assert_mp4(&recording, &cap);
    assert_eq!(recording.keyframes.len(), 1, "a still window has one keyframe");

    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("clip.mp4");
    std::fs::write(&path, &recording.mp4).expect("write clip");
    if let Some((codec, width, height, duration)) = probe(&path) {
        assert_eq!((codec.as_str(), width, height), ("h264", 320, 240));
        assert!((duration - recording.duration_ms as f64 / 1000.0).abs() < 0.35, "ffprobe duration {duration}");
    }
    if let Some(frame) = decoded_frame(&path, 0.3, 320, 240) {
        assert_upright(&frame, BLUE, "decoded frame");
    }
}
