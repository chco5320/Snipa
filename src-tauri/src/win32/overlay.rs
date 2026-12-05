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
//!
//! One frame is a set of small windows (see `overlay/frames.rs`): a click-through tint, a
//! click-through hollow border, a nearly invisible grab band and per-pixel-alpha sprites for
//! the handles and buttons. Geometry is pure and lives in `overlay/layout.rs`.

mod frames;
mod layout;
mod render;
mod selection;
mod tooltip;
mod win;

pub use tooltip::TooltipSide;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer, LoadCursorW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SetTimer, TranslateMessage, HWND_MESSAGE, IDC_CROSS, MSG,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_TIMER, WNDCLASSEXW,
};

use crate::imaging::Frame;
use crate::ipc::{PhysRect, WindowKind};

pub use layout::{
    chrome_layout, is_near, min_frame_size, move_rect, part_visibility, resize_rect, scale_px, ChromeLayout, Handle,
    PartVisibility, PillLayout, RecLayout, Ring, Zone, BORDER_PX, MIN_FRAME_PX, MIN_SELECTION_PX, PROXIMITY_PX,
};

/// Window class of every frame piece (tint, border, grab band, sprites).
pub const FRAME_CLASS_NAME: &str = "SnipaFramePart";
/// Window class of the selection overlay.
pub const SELECTION_CLASS_NAME: &str = "SnipaSelection";
/// Most AI Windows that can be open at once (PRD §5.1).
pub const MAX_FRAMES: u8 = crate::ipc::MAX_WINDOWS as u8;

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

/// One of the native windows that make up a frame (see [`OverlayManager::frame_part_hwnd`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FramePart {
    Tint,
    Border,
    /// Drag-to-move band straddling the border.
    Band,
    Handle(Handle),
    Close,
    /// Camera button, hotkey hint and record button.
    Pill,
    Spinner,
    Alert,
    /// Countdown and Stop button shown while recording.
    Recording,
}

const WM_RUN_JOBS: u32 = WM_APP + 1;
const WM_STOP: u32 = WM_APP + 2;
const TIMER_POLL: usize = 1;
const TIMER_SELECTION: usize = 2;
/// Cursor poll / animation tick: about 60 Hz.
const POLL_INTERVAL_MS: u32 = 16;
/// How often the open selection overlay checks for Esc when it could not take the keyboard.
const SELECTION_INTERVAL_MS: u32 = 30;

type Job = Box<dyn FnOnce(&mut State) + Send>;

/// Work that must run after the state borrow is released because it re-enters a window
/// procedure that needs the state.
enum After {
    Paint(HWND),
    /// Take the keyboard for the selection overlay once it is on screen.
    Activate(HWND),
    /// Tear down a finished selection overlay. Runs after its result event is delivered.
    CloseSelection(Box<selection::Selection>),
}

/// Facts the manager handles read without a round trip to the overlay thread.
#[derive(Default)]
struct Shared {
    poll_active: AtomicBool,
    selection_hwnd: AtomicIsize,
    /// Microseconds from `begin_selection` to the end of the first paint, plus one (0 = none).
    first_paint_micros: AtomicU64,
}

/// Everything the overlay thread owns. Lives in a thread-local; window procedures reach it
/// through [`with_state`].
struct State {
    options: OverlayOptions,
    sink: OverlaySink,
    shared: Arc<Shared>,
    control: HWND,
    fonts: render::Fonts,
    epoch: Instant,
    frames: BTreeMap<u8, frames::FrameWin>,
    visible: bool,
    click_capture: bool,
    drag: Option<frames::Drag>,
    pressed: Option<frames::Pressed>,
    hover: Option<(u8, Zone)>,
    poll_on: bool,
    selection: Option<selection::Selection>,
    tooltip: Option<tooltip::TooltipWin>,
    events: Vec<OverlayEvent>,
    after: Vec<After>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static JOBS: RefCell<Option<Receiver<Job>>> = const { RefCell::new(None) };
}

/// Run `f` on the overlay state, then deliver the events it queued. Returns `None` when the
/// state is already borrowed, which happens when Windows re-enters a window procedure from
/// inside one of our own calls (`SetWindowPos`, `ReleaseCapture`, `DestroyWindow` ...): those
/// nested messages need no handling. The sink runs with the borrow released, so it may call
/// straight back into the manager.
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let (result, events, after, sink) = STATE.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        let state = guard.as_mut()?;
        let result = f(state);
        let events = std::mem::take(&mut state.events);
        let after = std::mem::take(&mut state.after);
        let sink = (!events.is_empty()).then(|| state.sink.clone());
        Some((result, events, after, sink))
    })?;
    let (late, early): (Vec<After>, Vec<After>) =
        after.into_iter().partition(|action| matches!(action, After::CloseSelection(_)));
    run_after(early);
    if let Some(sink) = sink {
        for event in events {
            sink(event);
        }
    }
    run_after(late);
    Some(result)
}

/// Deferred follow-ups of a state call. Not generic, so the nested `with_state` below does not
/// make `with_state` instantiate itself without end.
fn run_after(actions: Vec<After>) {
    for action in actions {
        match action {
            After::Paint(hwnd) => unsafe {
                let _ = UpdateWindow(hwnd);
            },
            After::Activate(hwnd) => {
                with_state(|state| state.activate_selection(hwnd));
            }
            After::CloseSelection(selection) => (*selection).close(),
        }
    }
}

/// Read-only peek for stateless window-procedure decisions (cursor shape).
fn peek_state<R>(f: impl FnOnce(&State) -> R) -> Option<R> {
    STATE.with(|cell| cell.try_borrow().ok()?.as_ref().map(f))
}

impl State {
    fn emit(&mut self, event: OverlayEvent) {
        self.events.push(event);
    }

    /// The poll timer runs only while there is something on screen to track.
    fn update_poll(&mut self) {
        let want = self.visible && !self.frames.is_empty();
        if want != self.poll_on {
            unsafe {
                if want {
                    SetTimer(Some(self.control), TIMER_POLL, POLL_INTERVAL_MS, None);
                } else {
                    let _ = KillTimer(Some(self.control), TIMER_POLL);
                }
            }
            self.poll_on = want;
            self.shared.poll_active.store(want, Ordering::SeqCst);
        }
    }

    fn teardown(&mut self) {
        self.end_selection(None);
        self.destroy_tooltip();
        self.destroy_all_frames();
    }
}

struct Inner {
    thread_id: u32,
    control: isize,
    jobs: Mutex<Sender<Job>>,
    join: Mutex<Option<JoinHandle<()>>>,
    shared: Arc<Shared>,
}

impl Inner {
    fn control(&self) -> HWND {
        HWND(self.control as *mut _)
    }

    fn stop(&self) {
        unsafe {
            let _ = PostMessageW(Some(self.control()), WM_STOP, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Handle to the overlay thread. Cheap to clone.
#[derive(Clone)]
pub struct OverlayManager {
    inner: Arc<Inner>,
}

impl OverlayManager {
    /// Spawn the overlay thread and return once its message loop is ready.
    pub fn start(options: OverlayOptions, sink: OverlaySink) -> anyhow::Result<Self> {
        let (ready_tx, ready_rx) = channel::<anyhow::Result<(u32, isize)>>();
        let (jobs_tx, jobs_rx) = channel::<Job>();
        let shared = Arc::new(Shared::default());
        let thread_shared = shared.clone();
        let join = std::thread::Builder::new()
            .name("snipa-overlay".into())
            .spawn(move || overlay_thread(options, sink, thread_shared, jobs_rx, ready_tx))?;
        let (thread_id, control) =
            ready_rx.recv().map_err(|_| anyhow::anyhow!("overlay thread exited during start"))??;
        Ok(Self {
            inner: Arc::new(Inner {
                thread_id,
                control,
                jobs: Mutex::new(jobs_tx),
                join: Mutex::new(Some(join)),
                shared,
            }),
        })
    }

    fn on_overlay_thread(&self) -> bool {
        unsafe { GetCurrentThreadId() == self.inner.thread_id }
    }

    /// Queue `f` for the overlay thread.
    fn post(&self, f: impl FnOnce(&mut State) + Send + 'static) {
        if self.inner.jobs.lock().send(Box::new(f)).is_ok() {
            unsafe {
                let _ = PostMessageW(Some(self.inner.control()), WM_RUN_JOBS, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Run `f` on the overlay thread and wait for its result. `None` after shutdown. Called from
    /// the sink (already on the overlay thread) it runs inline instead of deadlocking.
    fn call<R: Send + 'static>(&self, f: impl FnOnce(&mut State) -> R + Send + 'static) -> Option<R> {
        if self.on_overlay_thread() {
            return with_state(f);
        }
        let (tx, rx) = channel::<R>();
        self.post(move |state| {
            let _ = tx.send(f(state));
        });
        rx.recv().ok()
    }

    /// Show the frozen selection overlay across all monitors. Returns immediately; the outcome
    /// arrives as `SelectionDone` / `SelectionCancelled`. A second call while one is active
    /// cancels the first.
    pub fn begin_selection(&self, request: SelectionRequest) {
        let requested = Instant::now();
        self.inner.shared.first_paint_micros.store(0, Ordering::SeqCst);
        self.post(move |state| state.begin_selection(request, requested));
    }

    /// Dismiss the selection overlay if it is open (emits `SelectionCancelled`).
    pub fn cancel_selection(&self) {
        self.post(|state| state.end_selection(None));
    }

    /// Create (or replace) the frame for Window `id` (1..=5).
    pub fn create_frame(&self, id: u8, spec: FrameSpec) {
        self.post(move |state| state.create_frame(id, spec));
    }

    /// Change colour / opacity / hint / rect of an existing frame.
    pub fn update_frame(&self, id: u8, spec: FrameSpec) {
        self.post(move |state| state.update_frame(id, spec));
    }

    pub fn set_indicators(&self, id: u8, indicators: FrameIndicators) {
        self.post(move |state| state.set_indicators(id, indicators));
    }

    pub fn destroy_frame(&self, id: u8) {
        self.post(move |state| state.destroy_frame(id));
    }

    pub fn destroy_all_frames(&self) {
        self.post(|state| state.destroy_all_frames());
    }

    /// Hide or show every frame (Minimize to tray leaves the desktop 100% unobstructed).
    pub fn set_all_visible(&self, visible: bool) {
        self.post(move |state| state.set_all_visible(visible));
    }

    /// PRD §5.3 Click-Interior-to-Capture: when on, interior clicks emit `InteriorClicked`
    /// instead of passing through.
    pub fn set_click_to_capture(&self, on: bool) {
        self.post(move |state| state.set_click_to_capture(on));
    }

    pub fn show_tooltip(
        &self,
        anchor: crate::ipc::PhysRect,
        text: String,
        shortcut: Option<String>,
        side: TooltipSide,
        dark: bool,
    ) {
        self.post(move |state| state.show_tooltip(anchor, text, shortcut, side, dark));
    }

    pub fn hide_tooltip(&self) {
        self.post(|state| state.hide_tooltip());
    }

    /// Current rect of every live frame.
    pub fn frames(&self) -> Vec<(u8, PhysRect)> {
        self.call(|state| state.frames.iter().map(|(id, f)| (*id, f.spec.rect)).collect()).unwrap_or_default()
    }

    /// Every HWND that belongs to frame `id` (tests: display affinity, ex-styles, hit-testing).
    pub fn frame_hwnds(&self, id: u8) -> Vec<isize> {
        self.call(move |state| state.frames.get(&id).map(|f| f.hwnds()).unwrap_or_default()).unwrap_or_default()
    }

    /// The HWND of one piece of frame `id`. Edge grips exist even while a short edge hides them.
    pub fn frame_part_hwnd(&self, id: u8, part: FramePart) -> Option<isize> {
        self.call(move |state| state.frames.get(&id).map(|f| f.part_hwnd(part))).flatten()
    }

    /// Where every piece of frame `id` currently sits (monitor and DPI already applied).
    pub fn frame_layout(&self, id: u8) -> Option<ChromeLayout> {
        self.call(move |state| state.frames.get(&id).map(|f| f.layout.clone())).flatten()
    }

    /// Whether the 60 Hz cursor poll is running. It runs only while at least one frame exists
    /// and frames are visible; otherwise the overlay thread sleeps in `GetMessage`.
    pub fn poll_active(&self) -> bool {
        self.inner.shared.poll_active.load(Ordering::SeqCst)
    }

    /// HWND of the selection overlay while one is open.
    pub fn selection_hwnd(&self) -> Option<isize> {
        match self.inner.shared.selection_hwnd.load(Ordering::SeqCst) {
            0 => None,
            hwnd => Some(hwnd),
        }
    }

    /// Time from the latest `begin_selection` call to the end of that overlay's first paint.
    pub fn selection_first_paint(&self) -> Option<Duration> {
        match self.inner.shared.first_paint_micros.load(Ordering::SeqCst) {
            0 => None,
            micros => Some(Duration::from_micros(micros - 1)),
        }
    }

    /// Destroy all windows and stop the thread.
    pub fn shutdown(&self) {
        self.inner.stop();
        if !self.on_overlay_thread() {
            if let Some(join) = self.inner.join.lock().take() {
                let _ = join.join();
            }
        }
    }
}

unsafe extern "system" fn control_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_RUN_JOBS => {
            loop {
                let job = JOBS.with(|jobs| jobs.borrow().as_ref().and_then(|rx| rx.try_recv().ok()));
                let Some(job) = job else { break };
                with_state(|state| job(state));
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_POLL => {
                    with_state(|state| state.tick());
                }
                TIMER_SELECTION => {
                    with_state(|state| state.selection_tick());
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_STOP => {
            with_state(|state| state.teardown());
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Register the three window classes. Repeat registrations (a second manager in the same
/// process) fail with "class already exists", which is fine.
fn register_classes() {
    unsafe {
        let instance = win::instance();
        let size = std::mem::size_of::<WNDCLASSEXW>() as u32;
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size,
            lpfnWndProc: Some(control_proc),
            hInstance: instance,
            lpszClassName: win::CONTROL_CLASS,
            ..Default::default()
        });
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size,
            lpfnWndProc: Some(frames::part_proc),
            hInstance: instance,
            lpszClassName: win::FRAME_CLASS,
            cbWndExtra: frames::PART_EXTRA_BYTES,
            ..Default::default()
        });
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size,
            lpfnWndProc: Some(selection::selection_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: win::SELECTION_CLASS,
            ..Default::default()
        });
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size,
            lpfnWndProc: Some(tooltip::tooltip_proc),
            hInstance: instance,
            lpszClassName: win::TOOLTIP_CLASS,
            ..Default::default()
        });
    }
}

fn overlay_thread(
    options: OverlayOptions,
    sink: OverlaySink,
    shared: Arc<Shared>,
    jobs: Receiver<Job>,
    ready: Sender<anyhow::Result<(u32, isize)>>,
) {
    // Physical pixels everywhere, whatever the process manifest says.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    register_classes();
    let control = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            win::CONTROL_CLASS,
            windows::core::w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(win::instance()),
            None,
        )
    };
    let control = match control {
        Ok(hwnd) => hwnd,
        Err(err) => {
            let _ = ready.send(Err(err.into()));
            return;
        }
    };
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(State {
            options,
            sink,
            shared,
            control,
            fonts: render::Fonts::load(),
            epoch: Instant::now(),
            frames: BTreeMap::new(),
            visible: true,
            click_capture: false,
            drag: None,
            pressed: None,
            hover: None,
            poll_on: false,
            selection: None,
            tooltip: None,
            events: Vec::new(),
            after: Vec::new(),
        });
    });
    JOBS.with(|cell| *cell.borrow_mut() = Some(jobs));
    let _ = ready.send(Ok((unsafe { GetCurrentThreadId() }, control.0 as isize)));

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Normally `WM_STOP` already tore everything down; this covers a loop that ended early.
    with_state(|state| state.teardown());
    JOBS.with(|cell| cell.borrow_mut().take());
    STATE.with(|cell| cell.borrow_mut().take());
    unsafe {
        let _ = DestroyWindow(control);
    }
}
