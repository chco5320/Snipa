//! WS-1 desktop tests: real screen captures through DXGI Desktop Duplication and GDI.
//! Every test that looks at screen pixels holds the cross-process desktop lock.

mod ws1_support;

use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use snipa_lib::imaging::{self, Frame};
use snipa_lib::ipc::{PhysRect, VisionSettings};
use snipa_lib::win32::capture::{
    cursor_pos, monitor_from_point, monitor_from_rect, monitors, virtual_screen, CaptureBackend, CaptureEngine,
    CaptureError, MonitorInfo,
};
use ws1_support::{assert_opaque, close_to, desktop_lock, fraction_matching, init_dpi, Bgr, TestWindow};

const PINK: Bgr = [200, 30, 220];
const AMBER: Bgr = [20, 190, 245];
const BACKENDS: [CaptureBackend; 2] = [CaptureBackend::Dxgi, CaptureBackend::Gdi];
/// Captured colours are exact in practice; the slack only covers colour-managed displays.
const TOLERANCE: u8 = 3;

fn primary() -> MonitorInfo {
    init_dpi();
    monitors().into_iter().next().expect("at least one monitor")
}

/// A window-sized rectangle near the top-left of the primary monitor.
fn window_rect(monitor: &MonitorInfo) -> PhysRect {
    PhysRect::new(monitor.rect.x + 60, monitor.rect.y + 60, 260, 180)
}

/// The inside of a `w` x `h` frame, away from the edges.
fn interior(w: i32, h: i32) -> PhysRect {
    PhysRect::new(0, 0, w, h).inflate(-8)
}

fn assert_filled(frame: &Frame, colour: Bgr, what: &str) {
    let share = fraction_matching(frame, interior(frame.width as i32, frame.height as i32), colour, TOLERANCE);
    assert!(share > 0.999, "{what}: only {:.1}% of the window is {colour:?}; centre is {:?}", share * 100.0, {
        frame.pixel(frame.width / 2, frame.height / 2)
    });
}

#[test]
fn window_colour_is_captured_and_fresh_with_each_backend() {
    let _desktop = desktop_lock();
    let rect = window_rect(&primary());
    let window = TestWindow::open(rect, PINK);
    let engine = CaptureEngine::new();

    for backend in BACKENDS {
        let frame = engine.capture_rect_with(rect, backend).unwrap_or_else(|e| panic!("{backend:?}: {e}"));
        assert_eq!((frame.width, frame.height), (rect.w as u32, rect.h as u32), "{backend:?}");
        assert_opaque(&frame);
        assert_filled(&frame, PINK, &format!("{backend:?} first capture"));

        // Nothing changed on screen: the duplication reports no new frame and the engine must
        // still return the current image, as often as it is asked.
        let again = engine.capture_rect_with(rect, backend).unwrap();
        let third = engine.capture_rect_with(rect, backend).unwrap();
        assert_filled(&again, PINK, &format!("{backend:?} repeat capture"));
        assert_eq!(again.crop(interior(rect.w, rect.h)), third.crop(interior(rect.w, rect.h)), "{backend:?}");
    }

    window.paint(AMBER, None);
    for backend in BACKENDS {
        let frame = engine.capture_rect_with(rect, backend).unwrap();
        assert_filled(&frame, AMBER, &format!("{backend:?} after the colour change"));
    }

    // Back and forth a few times with both backends interleaved.
    for (round, colour) in [PINK, AMBER, PINK].into_iter().enumerate() {
        window.paint(colour, None);
        for backend in BACKENDS {
            let frame = engine.capture_rect_with(rect, backend).unwrap();
            assert_filled(&frame, colour, &format!("{backend:?} round {round}"));
        }
    }

    let (frame, backend) = engine.capture_rect(rect).unwrap();
    println!("capture_rect used {backend:?}");
    assert_filled(&frame, PINK, "capture_rect");

    // Dropping the sessions must not break the next capture.
    engine.release_sessions();
    let frame = engine.capture_rect_with(rect, CaptureBackend::Dxgi).unwrap();
    assert_filled(&frame, PINK, "DXGI after release_sessions");
    assert!(engine.warm_up() >= 1, "warm_up keeps a session per output");
    drop(window);
}

#[test]
fn excluded_window_is_absent_from_each_backend() {
    let _desktop = desktop_lock();
    let rect = window_rect(&primary());
    let window = TestWindow::open(rect, PINK);
    let engine = CaptureEngine::new();
    let inside = interior(rect.w, rect.h);

    // Control: without the affinity the window is plainly visible to both backends.
    for backend in BACKENDS {
        assert_filled(&engine.capture_rect_with(rect, backend).unwrap(), PINK, &format!("{backend:?} control"));
    }

    assert!(window.set_excluded_from_capture(true), "SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) was refused");
    let mut held = Vec::new();
    for backend in BACKENDS {
        let frame = engine.capture_rect_with(rect, backend).unwrap();
        assert_opaque(&frame);
        let share = fraction_matching(&frame, inside, PINK, TOLERANCE);
        println!("exclusion {backend:?}: {:.2}% of the window area still shows its colour", share * 100.0);
        held.push((backend, share));
    }
    // A fresh engine must not see it either (no stale image from before the exclusion).
    let fresh = CaptureEngine::new();
    let (frame, backend) = fresh.capture_rect(rect).unwrap();
    let fresh_share = fraction_matching(&frame, inside, PINK, TOLERANCE);
    println!("exclusion fresh engine ({backend:?}): {:.2}%", fresh_share * 100.0);

    // The colour comes back once the affinity is cleared, so the test really measured exclusion.
    assert!(window.set_excluded_from_capture(false));
    for backend in BACKENDS {
        assert_filled(&engine.capture_rect_with(rect, backend).unwrap(), PINK, &format!("{backend:?} after clearing"));
    }
    drop(window);

    for (backend, share) in held {
        assert!(share < 0.01, "{backend:?} captured an excluded window ({:.1}% of it)", share * 100.0);
    }
    assert!(fresh_share < 0.01, "a fresh engine captured an excluded window");
}

#[test]
fn partly_offscreen_rect_keeps_its_size_and_visible_part() {
    let _desktop = desktop_lock();
    let monitor = primary();
    let all = monitors();
    let window_at = PhysRect::new(monitor.rect.x, monitor.rect.y, 220, 160);
    let window = TestWindow::open(window_at, AMBER);
    let engine = CaptureEngine::new();
    // 60 px hang off the left edge and 40 px off the top edge of the primary monitor.
    let rect = PhysRect::new(monitor.rect.x - 60, monitor.rect.y - 40, 200, 150);

    for backend in BACKENDS {
        let frame = engine.capture_rect_with(rect, backend).unwrap_or_else(|e| panic!("{backend:?}: {e}"));
        assert_eq!((frame.width, frame.height), (200, 150), "{backend:?}");
        assert_opaque(&frame);
        let (mut on_window, mut off_screen) = (0, 0);
        for y in 0..150i32 {
            for x in 0..200i32 {
                let (sx, sy) = (rect.x + x, rect.y + y);
                let pixel = frame.pixel(x as u32, y as u32);
                if all.iter().all(|m| !m.rect.contains(sx, sy)) {
                    assert_eq!(pixel, [0, 0, 0, 255], "{backend:?}: off-screen pixel {x},{y}");
                    off_screen += 1;
                } else if window_at.inflate(-8).contains(sx, sy) {
                    assert!(close_to(pixel, AMBER, TOLERANCE), "{backend:?}: window pixel {x},{y} is {pixel:?}");
                    on_window += 1;
                }
            }
        }
        assert!(on_window > 10_000, "{backend:?}: the visible part was not checked");
        // Only meaningful where nothing lies left of / above the primary monitor.
        if all.len() == 1 {
            assert_eq!(off_screen, 200 * 150 - 140 * 110, "{backend:?}");
        }
    }
    drop(window);
}

#[test]
fn empty_and_fully_offscreen_rects_are_rejected() {
    let _desktop = desktop_lock();
    init_dpi();
    let engine = CaptureEngine::new();
    let screen = virtual_screen();
    let beyond = PhysRect::new(screen.right() + 500, screen.bottom() + 500, 100, 100);
    for rect in [PhysRect::new(10, 10, 0, 50), PhysRect::new(10, 10, 50, -5), beyond] {
        assert!(matches!(engine.capture_rect(rect), Err(CaptureError::EmptyRect)), "{rect:?}");
        for backend in BACKENDS {
            assert!(matches!(engine.capture_rect_with(rect, backend), Err(CaptureError::EmptyRect)), "{rect:?} {backend:?}");
        }
    }
}

#[test]
fn five_threads_capture_different_rects_at_once() {
    let _desktop = desktop_lock();
    let monitor = primary();
    let m = monitor.rect;
    let window_at = window_rect(&monitor);
    let window = TestWindow::open(window_at, PINK);
    let engine = CaptureEngine::new();
    let rects = [
        window_at,
        PhysRect::new(m.x, m.y, 400, 300),
        PhysRect::new(m.x + m.w / 4, m.y + m.h / 4, m.w / 2, m.h / 2),
        m,
        PhysRect::new(m.right() - 240, m.bottom() - 200, 240, 200),
    ];

    for forced in [None, Some(CaptureBackend::Dxgi), Some(CaptureBackend::Gdi)] {
        // Two rounds: the first one also races to create the duplication session.
        for round in 0..2 {
            let barrier = Arc::new(Barrier::new(rects.len()));
            let threads: Vec<_> = rects
                .iter()
                .map(|&rect| {
                    let (engine, barrier) = (engine.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        barrier.wait();
                        match forced {
                            Some(backend) => engine.capture_rect_with(rect, backend),
                            None => engine.capture_rect(rect).map(|(frame, _)| frame),
                        }
                    })
                })
                .collect();
            for (rect, thread) in rects.iter().zip(threads) {
                let frame = thread.join().expect("capture thread panicked");
                let frame = frame.unwrap_or_else(|e| panic!("{forced:?} round {round} {rect:?}: {e}"));
                assert_eq!((frame.width, frame.height), (rect.w as u32, rect.h as u32), "{forced:?} {rect:?}");
                assert_opaque(&frame);
                // Every rectangle that contains the test window must show it in the right place.
                if let Some(seen) = rect.intersect(&window_at.inflate(-8)).filter(|r| r.w > 50 && r.h > 50) {
                    let local = PhysRect::new(seen.x - rect.x, seen.y - rect.y, seen.w, seen.h);
                    let share = fraction_matching(&frame, local, PINK, TOLERANCE);
                    assert!(share > 0.999, "{forced:?} round {round} {rect:?}: window share {share}");
                }
            }
        }
    }
    drop(window);
}

#[test]
fn virtual_screen_capture_matches_virtual_screen() {
    let _desktop = desktop_lock();
    init_dpi();
    let engine = CaptureEngine::new();
    let screen = virtual_screen();
    let (frame, backend) = engine.capture_virtual_screen().unwrap();
    println!("virtual screen {screen:?} captured with {backend:?}");
    assert_eq!((frame.width as i32, frame.height as i32), (screen.w, screen.h));
    assert_eq!(frame.bgra.len(), screen.w as usize * screen.h as usize * 4);
    assert_opaque(&frame);
    for backend in BACKENDS {
        let frame = engine.capture_rect_with(screen, backend).unwrap();
        assert_eq!((frame.width as i32, frame.height as i32), (screen.w, screen.h), "{backend:?}");
    }
}

#[test]
fn both_backends_agree_on_a_static_region() {
    let _desktop = desktop_lock();
    let monitor = primary();
    let window_at = PhysRect::new(monitor.rect.x + 40, monitor.rect.y + 40, 300, 200);
    let window = TestWindow::open(window_at, AMBER);
    window.paint(AMBER, Some(PINK));
    let engine = CaptureEngine::new();
    let dxgi = engine.capture_rect_with(window_at, CaptureBackend::Dxgi).unwrap();
    let gdi = engine.capture_rect_with(window_at, CaptureBackend::Gdi).unwrap();
    assert_eq!(dxgi, gdi, "DXGI and GDI must return identical pixels for the same static window");
    // The band is the top quarter: orientation and offsets are right.
    assert!(close_to(dxgi.pixel(150, 20), PINK, TOLERANCE));
    assert!(close_to(dxgi.pixel(150, 120), AMBER, TOLERANCE));
    drop(window);
}

#[test]
fn monitor_queries_are_consistent() {
    init_dpi();
    let all = monitors();
    assert!(!all.is_empty());
    assert!(all[0].primary, "primary monitor comes first");
    assert_eq!(all.iter().filter(|m| m.primary).count(), 1);
    assert_eq!((all[0].rect.x, all[0].rect.y), (0, 0), "the primary monitor's top-left is the origin");
    let screen = virtual_screen();
    for m in &all {
        println!("{} {:?} work {:?} dpi {} scale {}", m.name, m.rect, m.work, m.dpi, m.scale());
        assert!(m.dpi >= 96 && m.dpi <= 960, "dpi {}", m.dpi);
        assert!(!m.rect.is_empty() && !m.name.is_empty() && m.handle != 0);
        assert_eq!(m.rect.intersect(&screen), Some(m.rect), "monitor inside the virtual screen");
        assert_eq!(m.work.intersect(&m.rect), Some(m.work), "work area inside the monitor");
        let centre = (m.rect.x + m.rect.w / 2, m.rect.y + m.rect.h / 2);
        assert_eq!(monitor_from_point(centre.0, centre.1).handle, m.handle);
        assert_eq!(monitor_from_rect(m.rect.inflate(-10)).handle, m.handle);
    }
    // Far outside: the nearest monitor is returned rather than nothing.
    let far = monitor_from_point(screen.right() + 10_000, screen.bottom() + 10_000);
    assert!(all.iter().any(|m| m.handle == far.handle));
    let far = monitor_from_rect(PhysRect::new(screen.x - 9_000, screen.y - 9_000, 10, 10));
    assert!(all.iter().any(|m| m.handle == far.handle));
    let (x, y) = cursor_pos();
    assert!(screen.inflate(1).contains(x, y), "cursor {x},{y} outside {screen:?}");
}

fn median_and_worst(samples: &mut [f64]) -> (f64, f64) {
    samples.sort_by(|a, b| a.total_cmp(b));
    (samples[samples.len() / 2], samples[samples.len() - 1])
}

/// PRD §11.1: capture trigger to encoded image. Run with
/// `cargo test --release --test ws1_capture -- --ignored perf_ --nocapture`.
#[test]
#[ignore]
fn perf_capture_and_encode() {
    let _desktop = desktop_lock();
    let monitor = primary();
    let m = monitor.rect;
    let engine = CaptureEngine::new();
    let vision = VisionSettings::default();
    let started = Instant::now();
    let sessions = engine.warm_up();
    println!("warm_up: {sessions} session(s) in {:.1} ms", started.elapsed().as_secs_f64() * 1e3);

    let centred = |w: i32, h: i32| PhysRect::new(m.x + (m.w - w.min(m.w)) / 2, m.y + (m.h - h.min(m.h)) / 2, w.min(m.w), h.min(m.h));
    let cases = [("640x400", centred(640, 400)), ("1280x800", centred(1280, 800)), ("full screen", m)];
    for (name, rect) in cases {
        let (mut capture, mut encode, mut total) = (Vec::new(), Vec::new(), Vec::new());
        let (mut bytes, mut out_size, mut backend) = (0, (0, 0), CaptureBackend::Gdi);
        for _ in 0..20 {
            let t0 = Instant::now();
            let (frame, used) = engine.capture_rect(rect).unwrap();
            let t1 = Instant::now();
            let image = imaging::optimize_for_upload(&frame, &vision).unwrap();
            let t2 = Instant::now();
            capture.push((t1 - t0).as_secs_f64() * 1e3);
            encode.push((t2 - t1).as_secs_f64() * 1e3);
            total.push((t2 - t0).as_secs_f64() * 1e3);
            (bytes, out_size, backend) = (image.bytes.len(), (image.width, image.height), used);
            std::thread::sleep(Duration::from_millis(15));
        }
        let (cap_med, cap_worst) = median_and_worst(&mut capture);
        let (enc_med, enc_worst) = median_and_worst(&mut encode);
        let (median, worst) = median_and_worst(&mut total);
        println!(
            "perf {name} ({}x{} -> {}x{}, {backend:?}, {} KB PNG): total median {median:.1} ms, worst {worst:.1} ms \
             | capture {cap_med:.1}/{cap_worst:.1} | encode {enc_med:.1}/{enc_worst:.1}",
            rect.w,
            rect.h,
            out_size.0,
            out_size.1,
            bytes / 1024
        );
        if name == "1280x800" {
            assert!(median < 100.0, "1280x800 median {median:.1} ms is over the 100 ms hard ceiling");
        }
    }

    for backend in BACKENDS {
        let mut times = Vec::new();
        for _ in 0..20 {
            let t0 = Instant::now();
            engine.capture_rect_with(m, backend).unwrap();
            times.push(t0.elapsed().as_secs_f64() * 1e3);
            std::thread::sleep(Duration::from_millis(15));
        }
        let (median, worst) = median_and_worst(&mut times);
        println!("perf full-screen capture only, {backend:?}: median {median:.1} ms, worst {worst:.1} ms");
    }
}
