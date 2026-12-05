//! Shared application state. One `Core` lives for the whole process and is handed to every
//! command, event handler and background task as an `Arc`.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::oneshot;

use crate::inference::{CancellationToken, Media, Router};
use crate::ipc::*;
use crate::mcp::server::McpServer;
use crate::storage::db::Db;
use crate::storage::paths::Paths;
use crate::storage::protocols::ProtocolStore;
use crate::storage::settings::SettingsStore;
use crate::storage::vault::Vault;
use crate::win32::capture::CaptureEngine;
use crate::win32::hotkeys::HotkeyManager;
use crate::win32::overlay::OverlayManager;

pub type CoreRef = Arc<Core>;

/// The capture a Quick-Context box refers to (PRD §5.4: Plan B re-sends this exact capture,
/// which is the stored media of `user_turn_id`).
#[derive(Debug, Clone)]
pub struct CaptureCtx {
    pub thread_id: i64,
    pub user_turn_id: i64,
    pub answer_turn_id: i64,
    pub folder_context: Option<String>,
    pub folder_output: Option<std::path::PathBuf>,
}

/// A running Quick-Context box.
pub struct QcState {
    pub capture: CaptureCtx,
    pub event: QuickContextEvent,
    pub started: Instant,
    /// The user clicked in or pressed the focus hotkey: the countdown no longer applies.
    pub engaged: bool,
    /// Foreground window to hand focus back to once the box closes.
    pub previous_foreground: isize,
    /// Bumped per `Show`, so a stale timer cannot hide a newer box.
    pub generation: u64,
}

/// One live AI Window (PRD §5).
pub struct AiWindow {
    pub id: u8,
    pub kind: WindowKind,
    pub rect: PhysRect,
    pub color: String,
    pub thread_id: i64,
    pub thread_title: Option<String>,
    pub protocol: String,
    pub provider: ProviderId,
    pub model: String,
    pub send_to: SendTo,
    pub save_dir: Option<String>,
    pub unread: bool,
    pub panel_open: bool,
    pub near: bool,
    pub recording: Option<RecordingRun>,
    pub qc: Option<QcState>,
    /// Plan A: context typed while the first answer was still streaming, keyed to that answer.
    pub queued_context: Option<(i64, String)>,
    pub last_active: Instant,
    /// Last time click-to-capture triggered on this Window, for cooldown enforcement.
    pub last_click_capture: Option<Instant>,
}

pub struct RecordingRun {
    /// Notified to stop early; the recording task then finishes and encodes.
    pub stop: Arc<tokio::sync::Notify>,
    pub remaining_ms: u32,
    pub total_ms: u32,
}

/// One in-flight inference request.
pub struct Generation {
    pub thread_id: i64,
    pub window_id: Option<u8>,
    pub cancel: CancellationToken,
    /// Unique per run, so a superseded task can tell it no longer owns the turn.
    pub run: u64,
}

/// Media of a fresh recording, prepared for the provider it was recorded for.
#[derive(Clone)]
pub struct FreshRecording {
    pub media: Vec<Media>,
    pub manifest: String,
    pub as_video: bool,
}

/// Latency measurements for the PRD §11.1 budgets (read by the E2E endpoint and the log).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metrics {
    /// Selection trigger -> frozen overlay requested, ms.
    pub overlay_ms: Option<f64>,
    /// Capture trigger -> image encoded, ms.
    pub capture_encode_ms: Option<f64>,
    /// Capture trigger -> request handed to the provider, ms.
    pub capture_dispatch_ms: Option<f64>,
    /// Capture trigger -> first streamed token, ms.
    pub first_token_ms: Option<f64>,
    pub captures: u64,
    pub last_backend: Option<String>,
}

pub struct PendingDialog {
    pub request: DialogRequest,
    pub reply: oneshot::Sender<bool>,
    /// The window that had the keyboard before the dialog took it (0 when it was one of ours).
    pub previous_foreground: isize,
}

/// Why a selection overlay was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionPurpose {
    NewWindow,
    Classic(ClassicMode),
}

pub struct PendingSelection {
    pub purpose: SelectionPurpose,
    pub frozen: Arc<crate::imaging::Frame>,
    pub origin: (i32, i32),
}

/// Remembered geometry of a chat panel (physical px).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PanelGeometry {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// UI bookkeeping that is not part of the Settings contract.
#[derive(Default)]
pub struct UiState {
    pub island_metrics: Option<IslandMetrics>,
    /// Expanded-bar size chosen by the user (logical px); `None` means natural size.
    pub island_user_size: Option<(f64, f64)>,
    pub panels: HashMap<String, PanelState>,
    /// Size + position before a panel was collapsed, to restore on expand.
    pub panel_restore: HashMap<String, PanelGeometry>,
    /// Last free geometry per panel label (PRD §7.1 "remembers last size & position").
    pub panel_free: HashMap<String, PanelGeometry>,
    /// Chat panels that were visible when the app was minimized.
    pub hidden_on_minimize: Vec<String>,
    /// Set while the glue itself is moving a panel, so the resize is not mistaken for a user drag.
    pub programmatic_resize: HashMap<String, Instant>,
    /// Bumped on every island move / resize; the debounced saver persists the last one.
    pub island_epoch: u64,
}

pub struct Core {
    pub app: AppHandle,
    pub paths: Paths,
    pub settings: SettingsStore,
    pub db: Db,
    pub protocols: ProtocolStore,
    pub vault: Vault,
    pub router: Router,
    pub capture: CaptureEngine,
    pub overlay: OverlayManager,
    pub hotkeys: HotkeyManager,
    pub windows: Mutex<BTreeMap<u8, AiWindow>>,
    /// Keyed by the assistant turn id being generated.
    pub gens: Mutex<HashMap<i64, Generation>>,
    pub dialog: Mutex<Option<PendingDialog>>,
    pub toast: Mutex<Option<ToastPayload>>,
    pub selections: Mutex<HashMap<u64, PendingSelection>>,
    /// Serializes overlapping WebView hide/capture/restore sequences so concurrent captures do
    /// not fight over window visibility.
    pub capture_guard: Mutex<()>,
    pub mcp: tokio::sync::Mutex<Option<McpServer>>,
    pub ui: Mutex<UiState>,
    /// Bytes of the newest captures by media path, so a request never waits on the disk.
    pub media_cache: Mutex<VecDeque<(String, Arc<Vec<u8>>)>>,
    /// Keyed by the recording's user turn id.
    pub fresh_recordings: Mutex<HashMap<i64, FreshRecording>>,
    pub metrics: Mutex<Metrics>,
    /// `SNIPA_ALLOW_CAPTURE=1`: leave Snipa's windows visible to capture (visual debugging only).
    pub allow_capture: bool,
    pub minimized: AtomicBool,
    pub quitting: AtomicBool,
    counter: AtomicU64,
}

impl Core {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: AppHandle,
        paths: Paths,
        settings: SettingsStore,
        db: Db,
        protocols: ProtocolStore,
        vault: Vault,
        router: Router,
        capture: CaptureEngine,
        overlay: OverlayManager,
        hotkeys: HotkeyManager,
        allow_capture: bool,
    ) -> Self {
        Self {
            app,
            paths,
            settings,
            db,
            protocols,
            vault,
            router,
            capture,
            overlay,
            hotkeys,
            windows: Mutex::new(BTreeMap::new()),
            gens: Mutex::new(HashMap::new()),
            dialog: Mutex::new(None),
            toast: Mutex::new(None),
            selections: Mutex::new(HashMap::new()),
            capture_guard: Mutex::new(()),
            mcp: tokio::sync::Mutex::new(None),
            ui: Mutex::new(UiState::default()),
            media_cache: Mutex::new(VecDeque::new()),
            fresh_recordings: Mutex::new(HashMap::new()),
            metrics: Mutex::new(Metrics::default()),
            allow_capture,
            minimized: AtomicBool::new(false),
            quitting: AtomicBool::new(false),
            counter: AtomicU64::new(1),
        }
    }

    /// A process-unique id (selection tokens, dialog ids, Quick-Context generations).
    pub fn next_id(&self) -> u64 {
        self.counter.fetch_add(1, Ordering::Relaxed)
    }

    /// Emit an event to every webview. Failures (no listeners yet) are not errors.
    pub fn emit<T: Serialize + Clone>(&self, event: &str, payload: T) {
        if let Err(e) = self.app.emit(event, payload) {
            tracing::debug!("emit {event} failed: {e}");
        }
    }

    pub fn window_info(&self, w: &AiWindow) -> AiWindowInfo {
        let settings = self.settings.get();
        let generating = self.gens.lock().values().any(|g| g.window_id == Some(w.id));
        let status = if w.recording.is_some() {
            WindowStatus::Recording
        } else if generating {
            WindowStatus::Generating
        } else {
            WindowStatus::Idle
        };
        AiWindowInfo {
            id: w.id,
            kind: w.kind,
            rect: w.rect,
            color: w.color.clone(),
            hotkey: settings.hotkeys.capture_window.get(w.id as usize - 1).cloned().unwrap_or_default(),
            status,
            unread: w.unread,
            thread_id: w.thread_id,
            thread_title: w.thread_title.clone(),
            protocol: w.protocol.clone(),
            provider: w.provider,
            model: w.model.clone(),
            send_to: w.send_to,
            save_dir: w.save_dir.clone(),
            recording_remaining_ms: w.recording.as_ref().map(|r| r.remaining_ms),
            recording_total_ms: w.recording.as_ref().map(|r| r.total_ms),
            panel_open: w.panel_open,
        }
    }

    pub fn window_infos(&self) -> Vec<AiWindowInfo> {
        // Lock order everywhere: `windows` before `gens`.
        let windows = self.windows.lock();
        windows.values().map(|w| self.window_info(w)).collect()
    }

    /// Tell every webview the Window list changed.
    pub fn emit_windows(&self) {
        self.emit(EVT_WINDOWS, self.window_infos());
    }

    /// Thread ids owned by live Windows (history purge and retention must keep them).
    pub fn live_threads(&self) -> Vec<i64> {
        self.windows.lock().values().map(|w| w.thread_id).collect()
    }

    /// The live Window that owns `thread_id`, if any.
    pub fn window_for_thread(&self, thread_id: i64) -> Option<u8> {
        self.windows.lock().values().find(|w| w.thread_id == thread_id).map(|w| w.id)
    }

    /// The Window the user touched most recently.
    pub fn most_recent_window(&self) -> Option<u8> {
        self.windows.lock().values().max_by_key(|w| w.last_active).map(|w| w.id)
    }

    pub fn touch(&self, id: u8) {
        if let Some(w) = self.windows.lock().get_mut(&id) {
            w.last_active = Instant::now();
        }
    }

    /// Remember the bytes of a just-captured image (keeps the newest dozen).
    pub fn cache_media(&self, path: String, bytes: Arc<Vec<u8>>) {
        let mut cache = self.media_cache.lock();
        cache.push_back((path, bytes));
        while cache.len() > 12 {
            cache.pop_front();
        }
    }

    pub fn cached_media(&self, path: &str) -> Option<Arc<Vec<u8>>> {
        self.media_cache.lock().iter().rev().find(|(p, _)| p == path).map(|(_, b)| b.clone())
    }

    /// Delete media files returned by a `Db` delete. Paths outside the media folder are ignored.
    pub fn remove_media(&self, files: &[String]) {
        for file in files {
            let path = std::path::Path::new(file);
            if self.paths.is_media_path(path) {
                let _ = std::fs::remove_file(path);
            }
        }
        self.media_cache.lock().retain(|(p, _)| !files.contains(p));
    }
}
