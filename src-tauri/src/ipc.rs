//! Typed IPC contracts.
//!
//! Every type here is shared by the Rust modules and, through `ts-rs`, by the React frontend
//! (`src/lib/bindings/*.ts`, regenerated with `cargo test export_bindings`). This file holds data
//! only: no Tauri, no Win32. Command handlers live in `app/commands.rs`; the event names they
//! emit are the `EVT_*` constants below.
//!
//! Conventions: coordinates are **physical screen pixels** in virtual-desktop space unless a
//! field says otherwise; timestamps are Unix milliseconds; ids are SQLite rowids.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// PRD §5.1: at most five concurrent AI Windows.
pub const MAX_WINDOWS: usize = 5;
/// PRD §5.2: chrome lights up when the cursor is inside or within this many px of a Window.
pub const PROXIMITY_PX: i32 = 24;
/// PRD §3.2 default pastel palette, Window 1 through Window 5.
pub const DEFAULT_PALETTE: [&str; MAX_WINDOWS] = ["#9ccbf2", "#7fc8a0", "#c5b3f0", "#f2c19c", "#f0a3b8"];
/// Maximum number of recently used capture folders retained in settings.
pub const MAX_KNOWN_FOLDERS: usize = 50;

// ---------------------------------------------------------------------------------------------
// Event names (Rust -> every webview, via `AppHandle::emit`)
// ---------------------------------------------------------------------------------------------
/// Payload: [`Settings`].
pub const EVT_SETTINGS: &str = "snipa://settings";
/// Payload: `Vec<AiWindowInfo>` (the full list, every time anything about a Window changes).
pub const EVT_WINDOWS: &str = "snipa://windows";
/// Payload: [`QuickContextEvent`].
pub const EVT_QUICK_CONTEXT: &str = "snipa://quick-context";
/// Payload: [`StreamEvent`].
pub const EVT_STREAM: &str = "snipa://stream";
/// Payload: [`ThreadChanged`]. Re-fetch the thread with `get_thread`.
pub const EVT_THREAD: &str = "snipa://thread";
/// Payload: [`ToastPayload`].
pub const EVT_TOAST: &str = "snipa://toast";
/// Payload: `Vec<ProtocolInfo>`.
pub const EVT_PROTOCOLS: &str = "snipa://protocols";
/// Payload: `Vec<HotkeyStatus>`.
pub const EVT_HOTKEYS: &str = "snipa://hotkeys";
/// Payload: [`DialogRequest`].
pub const EVT_DIALOG: &str = "snipa://dialog";
/// Payload: [`PanelState`].
pub const EVT_PANEL: &str = "snipa://panel";
/// Payload: none. History rows changed; re-run the current query.
pub const EVT_HISTORY: &str = "snipa://history";
/// Payload: `u8` (Window id). Focus this Window's tab in the centralized harness.
pub const EVT_HARNESS_TAB: &str = "snipa://harness-tab";
/// Payload: [`UpdateProgress`].
pub const EVT_UPDATE: &str = "snipa://update";

// ---------------------------------------------------------------------------------------------
// Geometry
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PhysRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl PhysRect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn from_ltrb(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self { x: l.min(r), y: t.min(b), w: (r - l).abs(), h: (b - t).abs() }
    }
    pub const fn right(&self) -> i32 {
        self.x + self.w
    }
    pub const fn bottom(&self) -> i32 {
        self.y + self.h
    }
    pub const fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
    pub const fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
    /// Grow (or shrink, when negative) by `d` px on every side.
    pub const fn inflate(&self, d: i32) -> Self {
        Self { x: self.x - d, y: self.y - d, w: self.w + 2 * d, h: self.h + 2 * d }
    }
    pub fn intersect(&self, o: &PhysRect) -> Option<PhysRect> {
        let l = self.x.max(o.x);
        let t = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        (r > l && b > t).then(|| PhysRect::new(l, t, r - l, b - t))
    }
    pub fn longest_edge(&self) -> i32 {
        self.w.max(self.h)
    }
}

// ---------------------------------------------------------------------------------------------
// Settings (non-secret JSON at <data>/settings.json). Secrets never appear here: API keys and
// webhook URLs live in Windows Credential Manager (`storage::vault`).
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Theme {
    #[default]
    Dark,
    Light,
    /// Follow the Windows app theme.
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ProviderId {
    #[default]
    Gemini,
    Claude,
    OpenaiCompat,
    CliBridge,
}

impl ProviderId {
    pub const ALL: [ProviderId; 4] = [Self::Gemini, Self::Claude, Self::OpenaiCompat, Self::CliBridge];
    /// Stable string id; also the vault secret name for the provider's API key.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::Claude => "claude",
            Self::OpenaiCompat => "openai_compat",
            Self::CliBridge => "cli_bridge",
        }
    }
}

/// PRD §5.4 execution strategy when the user engages the Quick-Context box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ContextPlan {
    /// Plan B (default): cancel the in-flight request and re-send image + typed context.
    #[default]
    AbortResend,
    /// Plan A: let the first answer finish and queue the context as the next user message.
    Append,
}

/// PRD §5.5 bottom-right delivery mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DeliveryMode {
    #[default]
    AutoPopup,
    AlertBadge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ModelTier {
    #[default]
    Fast,
    Smart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CliTool {
    #[default]
    Claude,
    Gemini,
}

/// Where a finished answer (and its capture) is sent. PRD §10.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SendTo {
    /// Do nothing automatically.
    None,
    /// Copy the answer text to the clipboard.
    #[default]
    Clipboard,
    /// Write image + answer into `SendToConfig::file_dir`.
    File,
    /// Append image + answer to the Markdown note at `SendToConfig::obsidian_note`.
    Obsidian,
    /// HTTP POST to the webhook URL stored in the vault under `webhook`.
    Webhook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ClassicMode {
    #[default]
    Rect,
    Freeform,
    Window,
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum PanelSize {
    /// Compact status / preview pill.
    Tiny,
    /// About one third of the monitor width.
    #[default]
    Mid,
    /// The whole work area of the monitor.
    Full,
    /// User-dragged size (remembered).
    Free,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum HardwarePermission {
    #[default]
    Unasked,
    Allowed,
    Declined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ImageFormat {
    #[default]
    Png,
    Jpg,
    Gif,
    Webp,
}

/// Per-Window preset: `[Protocol + Provider/Model + Pastel Color + Send-To Target]` (PRD §10.1).
/// `None` means "use the global default".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct WindowPreset {
    /// `#rrggbb`
    pub color: String,
    pub protocol: Option<String>,
    pub provider: Option<ProviderId>,
    pub model: Option<String>,
    pub send_to: Option<SendTo>,
    /// Optional folder where captures for this Window are automatically saved.
    pub save_dir: Option<String>,
}

impl Default for WindowPreset {
    fn default() -> Self {
        Self { color: DEFAULT_PALETTE[0].into(), protocol: None, provider: None, model: None, send_to: None, save_dir: None }
    }
}

/// Global hotkeys as human-readable combos such as `Ctrl+Alt+N`. An empty string means unbound.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct HotkeyMap {
    pub classic_snip: String,
    pub new_window: String,
    pub capture_all: String,
    /// Index 0 is Window 1. Always `MAX_WINDOWS` entries.
    pub capture_window: Vec<String>,
    /// Index 0 is Window 1. Always `MAX_WINDOWS` entries.
    pub record_window: Vec<String>,
    /// Registered only while a Quick-Context box is counting down.
    pub quick_context_focus: String,
    pub toggle_panel: String,
    pub close_window: String,
}

impl Default for HotkeyMap {
    fn default() -> Self {
        Self {
            classic_snip: "Ctrl+Shift+S".into(),
            new_window: "Ctrl+Alt+N".into(),
            capture_all: "Ctrl+Alt+Space".into(),
            capture_window: (1..=MAX_WINDOWS).map(|i| format!("Ctrl+Alt+{i}")).collect(),
            record_window: (1..=MAX_WINDOWS).map(|i| format!("Ctrl+Alt+Shift+{i}")).collect(),
            quick_context_focus: "Ctrl+K".into(),
            toggle_panel: "Ctrl+Alt+H".into(),
            close_window: "Ctrl+Alt+Esc".into(),
        }
    }
}

/// Identifies one bindable action. Serialized as e.g. `{"kind":"capture_window","slot":2}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "slot", rename_all = "snake_case")]
#[ts(export)]
pub enum HotkeyAction {
    ClassicSnip,
    NewWindow,
    CaptureAll,
    /// Slot 1..=5.
    CaptureWindow(u8),
    /// Slot 1..=5.
    RecordWindow(u8),
    QuickContextFocus,
    TogglePanel,
    CloseWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum HotkeyState {
    Registered,
    /// Another app (or Windows) owns the combo.
    Conflict,
    Unbound,
    /// The combo string could not be parsed.
    Invalid,
    /// Valid, but only registered on demand (Quick-Context focus).
    OnDemand,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HotkeyStatus {
    pub action: HotkeyAction,
    pub combo: String,
    pub state: HotkeyState,
    /// A free alternative found by the conflict scanner, when `state` is `Conflict`.
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct QuickContextSettings {
    pub enabled: bool,
    pub seconds: f32,
    pub plan: ContextPlan,
}

impl Default for QuickContextSettings {
    fn default() -> Self {
        Self { enabled: true, seconds: 5.0, plan: ContextPlan::AbortResend }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct ProviderModels {
    pub fast: String,
    pub smart: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct OpenAiCompatSettings {
    /// e.g. `https://openrouter.ai/api/v1`, `http://localhost:11434/v1`.
    pub base_url: String,
    pub fast: String,
    pub smart: String,
}

impl Default for OpenAiCompatSettings {
    fn default() -> Self {
        Self { base_url: "http://localhost:11434/v1".into(), fast: String::new(), smart: String::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct CliBridgeSettings {
    pub enabled: bool,
    pub tool: CliTool,
    /// Optional `--model` passed to the CLI; empty means the CLI's own default.
    pub model: String,
}

/// Model ids are user-editable strings (PRD §9.2); these are only the shipped defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct ProvidersSettings {
    pub default_provider: ProviderId,
    pub default_tier: ModelTier,
    pub gemini: ProviderModels,
    pub claude: ProviderModels,
    pub openai_compat: OpenAiCompatSettings,
    pub cli_bridge: CliBridgeSettings,
}

impl Default for ProvidersSettings {
    fn default() -> Self {
        Self {
            default_provider: ProviderId::Gemini,
            default_tier: ModelTier::Fast,
            gemini: ProviderModels {
                fast: crate::inference::defaults::GEMINI_FAST.into(),
                smart: crate::inference::defaults::GEMINI_SMART.into(),
            },
            claude: ProviderModels {
                fast: crate::inference::defaults::CLAUDE_FAST.into(),
                smart: crate::inference::defaults::CLAUDE_SMART.into(),
            },
            openai_compat: OpenAiCompatSettings::default(),
            cli_bridge: CliBridgeSettings::default(),
        }
    }
}

/// PRD §9.3 image pipeline and §7.2 sliding vision window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct VisionSettings {
    /// Regions whose longest edge is at most this are sent at native resolution.
    pub native_max_edge: u32,
    /// Regions whose longest edge exceeds this are downscaled (Lanczos3) to it.
    pub downscale_max_edge: u32,
    /// How many of the most recent images keep their pixel data in a request (latest + N-1... see
    /// `inference::apply_sliding_vision_window`). PRD default: latest capture plus 2 recent.
    pub recent_images: u32,
}

impl Default for VisionSettings {
    fn default() -> Self {
        Self { native_max_edge: 1280, downscale_max_edge: 1568, recent_images: 2 }
    }
}

/// PRD §6.2. Either measured from hardware (with permission) or the laptop-safe default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RecordingCap {
    pub max_seconds: u32,
    /// Longest edge of the encoded video in px.
    pub max_edge: u32,
    pub fps: u32,
    #[ts(type = "number")]
    pub max_payload_bytes: u64,
    pub hardware_encoder: bool,
    /// `true` when computed from the hardware check, `false` for the laptop-safe default.
    pub from_hardware: bool,
    /// One human-readable line, e.g. "16 GB RAM, 10 cores, Intel H.264 encoder: up to 45 s".
    pub summary: String,
}

impl RecordingCap {
    /// PRD §6.2.3: max 15 s, 1280 px longest edge, 10 fps, <= 5 MB.
    pub fn laptop_safe() -> Self {
        Self {
            max_seconds: 15,
            max_edge: 1280,
            fps: 10,
            max_payload_bytes: 5 * 1024 * 1024,
            hardware_encoder: false,
            from_hardware: false,
            summary: "Standard laptop defaults: up to 15 s at 10 fps".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct RecordingSettings {
    pub permission: HardwarePermission,
    /// Selected duration preset in seconds (clamped to `cap.max_seconds`).
    pub duration_s: u32,
    pub cap: RecordingCap,
}

impl Default for RecordingSettings {
    fn default() -> Self {
        Self { permission: HardwarePermission::Unasked, duration_s: 10, cap: RecordingCap::laptop_safe() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct ClassicSettings {
    pub mode: ClassicMode,
    /// 0, 3, 5 or 10.
    pub delay_s: u32,
    pub auto_copy: bool,
    pub auto_save: bool,
    /// Empty means `Pictures\Screenshots`.
    pub save_dir: String,
    pub show_toast: bool,
}

impl Default for ClassicSettings {
    fn default() -> Self {
        Self {
            mode: ClassicMode::Rect,
            delay_s: 0,
            auto_copy: true,
            auto_save: true,
            save_dir: String::new(),
            show_toast: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct ChatSettings {
    pub start_answers_hidden: bool,
    /// 0.4 ..= 1.0
    pub panel_opacity: f32,
    pub default_size: PanelSize,
    /// Open the chat panel/workspace automatically when a new Window is created.
    pub open_on_window_create: bool,
    /// Use the centralized tabbed workspace window instead of separate panels per Window.
    pub use_harness: bool,
}

impl Default for ChatSettings {
    fn default() -> Self {
        Self {
            start_answers_hidden: false,
            panel_opacity: 1.0,
            default_size: PanelSize::Mid,
            open_on_window_create: true,
            use_harness: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct PrivacySettings {
    /// Mask emails, phone numbers and card numbers (local OCR) before any upload. Off by default.
    pub pre_send_redaction: bool,
    /// Block every non-loopback network call.
    pub local_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct HistorySettings {
    /// 0 keeps history forever.
    pub retention_days: u32,
}

impl Default for HistorySettings {
    fn default() -> Self {
        Self { retention_days: 30 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct McpSettings {
    /// Off by default (PRD §10.1).
    pub enabled: bool,
    /// Ask before every capture an external agent requests.
    pub require_approval: bool,
    /// Loopback port for the HTTP/SSE endpoint.
    pub port: u16,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self { enabled: false, require_approval: true, port: 47813 }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct SendToConfig {
    /// Folder for `SendTo::File`. Empty means `Documents\Snipa`.
    pub file_dir: String,
    /// Full path of the Markdown note for `SendTo::Obsidian`.
    pub obsidian_note: String,
}

/// Island geometry in physical px. `None` position means "place bottom-centre of the primary monitor".
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct IslandState {
    pub x: Option<i32>,
    pub y: Option<i32>,
    /// Logical (CSS px) size of the expanded bar; `None` means the natural size.
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub collapsed: bool,
}

// ---------------------------------------------------------------------------------------------
// Folder Actions (`snipa.md` per capture folder)
// ---------------------------------------------------------------------------------------------

/// A folder a Window has captured into or opened in Settings -> Folders.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct KnownFolder {
    pub path: String,
    #[ts(type = "number")]
    pub last_used: i64,
}

/// Which capture steps run when a Window points at a folder with `snipa.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct FolderActions {
    pub snip: bool,
    pub text: bool,
    pub redact: bool,
}

/// Parsed frontmatter configuration for a folder (`snipa.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct FolderConfig {
    pub actions: FolderActions,
    pub ai: bool,
}

impl FolderConfig {
    /// True when at least one capture step or AI is turned on.
    pub fn is_active(&self) -> bool {
        self.actions.snip || self.actions.text || self.actions.redact || self.ai
    }
}

/// Summary of a known folder and its `snipa.md` status for Settings and MCP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderEntry {
    pub path: String,
    #[ts(type = "number")]
    pub last_used: i64,
    pub has_config: bool,
    pub config: Option<FolderConfig>,
    pub error: Option<String>,
}

/// Full contents of `<folder>/snipa.md` for the Settings -> Folders editor and MCP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderConfigDoc {
    pub path: String,
    pub exists: bool,
    pub config: FolderConfig,
    pub body: String,
    pub error: Option<String>,
    #[ts(type = "number")]
    pub modified_at: i64,
}

/// Canonical lookup key for deduplicating Windows folder paths.
pub fn normalize_folder_key(path: &str) -> String {
    let mut s = path.trim().replace('/', "\\");
    while s.ends_with('\\') {
        let bytes = s.as_bytes();
        if s.len() == 1 || (s.len() == 3 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic()) {
            break;
        }
        s.pop();
    }
    s.to_ascii_lowercase()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct Settings {
    pub theme: Theme,
    /// `#rrggbb`; default powder blue.
    pub accent: String,
    /// Always `MAX_WINDOWS` entries; index 0 is Window 1.
    pub window_presets: Vec<WindowPreset>,
    /// 0.0 ..= 0.30 (default 0.08)
    pub fill_opacity: f32,
    /// 0.40 ..= 1.0 (default 0.85)
    pub border_opacity: f32,
    pub hotkeys: HotkeyMap,
    pub quick_context: QuickContextSettings,
    pub delivery: DeliveryMode,
    /// Island toggle: interior clicks capture instead of passing through. Off by default.
    pub click_to_capture: bool,
    /// Cooldown in seconds between click-to-capture triggers on the same Window (0..=30, default 5).
    pub click_to_capture_cooldown_s: f32,
    pub providers: ProvidersSettings,
    pub vision: VisionSettings,
    pub recording: RecordingSettings,
    pub classic: ClassicSettings,
    pub chat: ChatSettings,
    /// Protocol file stem, e.g. `fast-answer`.
    pub default_protocol: String,
    pub privacy: PrivacySettings,
    pub history: HistorySettings,
    pub mcp: McpSettings,
    pub send_to: SendTo,
    pub send_to_config: SendToConfig,
    pub island: IslandState,
    /// Recently used capture folders (non-secret paths, max `MAX_KNOWN_FOLDERS`).
    pub folders: Vec<KnownFolder>,
    /// Set after the first-run hotkey conflict scan has chosen free bindings.
    pub first_run_done: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            accent: "#9ccbf2".into(),
            window_presets: DEFAULT_PALETTE
                .iter()
                .map(|c| WindowPreset { color: (*c).into(), ..WindowPreset::default() })
                .collect(),
            fill_opacity: 0.08,
            border_opacity: 0.85,
            hotkeys: HotkeyMap::default(),
            quick_context: QuickContextSettings::default(),
            delivery: DeliveryMode::AutoPopup,
            click_to_capture: false,
            click_to_capture_cooldown_s: 5.0,
            providers: ProvidersSettings::default(),
            vision: VisionSettings::default(),
            recording: RecordingSettings::default(),
            classic: ClassicSettings::default(),
            chat: ChatSettings::default(),
            default_protocol: "fast-answer".into(),
            privacy: PrivacySettings::default(),
            history: HistorySettings::default(),
            mcp: McpSettings::default(),
            send_to: SendTo::Clipboard,
            send_to_config: SendToConfig::default(),
            island: IslandState::default(),
            folders: Vec::new(),
            first_run_done: false,
        }
    }
}

impl Settings {
    /// Clamp every numeric field to its documented range and repair list lengths. Call after
    /// loading from disk and after every `set_settings`.
    pub fn sanitize(&mut self) {
        self.fill_opacity = self.fill_opacity.clamp(0.0, 0.30);
        self.border_opacity = self.border_opacity.clamp(0.40, 1.0);
        self.chat.panel_opacity = self.chat.panel_opacity.clamp(0.4, 1.0);
        self.quick_context.seconds = self.quick_context.seconds.clamp(2.0, 15.0);
        self.click_to_capture_cooldown_s = self.click_to_capture_cooldown_s.clamp(0.0, 30.0);
        self.vision.recent_images = self.vision.recent_images.clamp(0, 8);
        self.vision.native_max_edge = self.vision.native_max_edge.clamp(256, 4096);
        self.vision.downscale_max_edge = self.vision.downscale_max_edge.clamp(self.vision.native_max_edge, 8192);
        if ![0, 3, 5, 10].contains(&self.classic.delay_s) {
            self.classic.delay_s = 0;
        }
        self.recording.duration_s = self.recording.duration_s.clamp(1, self.recording.cap.max_seconds.max(1));
        let defaults = Settings::default();
        self.window_presets.truncate(MAX_WINDOWS);
        while self.window_presets.len() < MAX_WINDOWS {
            self.window_presets.push(defaults.window_presets[self.window_presets.len()].clone());
        }
        for (list, def) in [
            (&mut self.hotkeys.capture_window, &defaults.hotkeys.capture_window),
            (&mut self.hotkeys.record_window, &defaults.hotkeys.record_window),
        ] {
            list.truncate(MAX_WINDOWS);
            while list.len() < MAX_WINDOWS {
                list.push(def[list.len()].clone());
            }
        }
        if self.default_protocol.trim().is_empty() {
            self.default_protocol = defaults.default_protocol;
        }
        let mut deduped: std::collections::HashMap<String, KnownFolder> = std::collections::HashMap::new();
        for mut folder in std::mem::take(&mut self.folders) {
            folder.path = folder.path.trim().to_string();
            if folder.path.is_empty() {
                continue;
            }
            let key = normalize_folder_key(&folder.path);
            match deduped.get_mut(&key) {
                Some(existing) if folder.last_used > existing.last_used => *existing = folder,
                Some(_) => {}
                None => {
                    deduped.insert(key, folder);
                }
            }
        }
        let mut folders: Vec<KnownFolder> = deduped.into_values().collect();
        folders.sort_by(|a, b| b.last_used.cmp(&a.last_used).then_with(|| a.path.cmp(&b.path)));
        folders.truncate(MAX_KNOWN_FOLDERS);
        self.folders = folders;
    }

    /// Record or refresh a folder in `folders` and keep the list sanitized.
    pub fn touch_folder(&mut self, path: &str, now_ms: i64) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = normalize_folder_key(trimmed);
        if let Some(existing) = self.folders.iter_mut().find(|f| normalize_folder_key(&f.path) == key) {
            existing.path = trimmed.to_string();
            existing.last_used = now_ms;
        } else {
            self.folders.push(KnownFolder { path: trimmed.to_string(), last_used: now_ms });
        }
        self.sanitize();
    }

    /// Remove a folder from the saved list (never touches files on disk).
    pub fn forget_folder(&mut self, path: &str) {
        let key = normalize_folder_key(path);
        if key.is_empty() {
            return;
        }
        self.folders.retain(|f| normalize_folder_key(&f.path) != key);
    }

    /// The provider + model a Window in `slot` (1..=5) uses when it has no explicit override.
    pub fn model_for_slot(&self, slot: u8) -> (ProviderId, String) {
        let preset = self.window_presets.get(slot.saturating_sub(1) as usize);
        let provider = preset.and_then(|p| p.provider).unwrap_or(self.providers.default_provider);
        let model = preset
            .and_then(|p| p.model.clone())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| self.providers.model(provider, self.providers.default_tier));
        (provider, model)
    }
}

impl ProvidersSettings {
    pub fn model(&self, provider: ProviderId, tier: ModelTier) -> String {
        let pick = |fast: &str, smart: &str| match tier {
            ModelTier::Fast => fast.to_string(),
            ModelTier::Smart => smart.to_string(),
        };
        match provider {
            ProviderId::Gemini => pick(&self.gemini.fast, &self.gemini.smart),
            ProviderId::Claude => pick(&self.claude.fast, &self.claude.smart),
            ProviderId::OpenaiCompat => pick(&self.openai_compat.fast, &self.openai_compat.smart),
            ProviderId::CliBridge => self.cli_bridge.model.clone(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// AI Windows
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum WindowKind {
    #[default]
    Region,
    /// Full-Screen Highlight Mode: the Window covers one whole monitor.
    Fullscreen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum WindowStatus {
    #[default]
    Idle,
    /// A request is in flight (bottom-left spinner visible).
    Generating,
    Recording,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AiWindowInfo {
    /// Slot 1..=5 (Window 1 .. Window 5).
    pub id: u8,
    pub kind: WindowKind,
    pub rect: PhysRect,
    /// `#rrggbb`
    pub color: String,
    /// Capture hotkey combo, or empty when unbound.
    pub hotkey: String,
    pub status: WindowStatus,
    /// An answer arrived that the user has not opened (alert badge lit).
    pub unread: bool,
    #[ts(type = "number")]
    pub thread_id: i64,
    pub protocol: String,
    pub provider: ProviderId,
    pub model: String,
    pub send_to: SendTo,
    /// Optional folder attached to this Window for auto-saving captures and workspace context.
    pub save_dir: Option<String>,
    /// Remaining / total recording time in ms while `status` is `Recording`.
    pub recording_remaining_ms: Option<u32>,
    pub recording_total_ms: Option<u32>,
    pub panel_open: bool,
}

/// Per-Window overrides set from the chat panel or Settings. `None` leaves a field unchanged.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct WindowPatch {
    pub color: Option<String>,
    pub protocol: Option<String>,
    pub provider: Option<ProviderId>,
    pub model: Option<String>,
    pub send_to: Option<SendTo>,
    /// `Some("")` clears the folder; `Some(path)` sets it; `None` leaves it unchanged.
    pub save_dir: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Quick-Context (PRD §5.4)
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
#[ts(export)]
pub enum QuickContextEvent {
    /// A capture fired: start the countdown. `hint` is the focus shortcut (e.g. `Ctrl+K`).
    Show { window_id: u8, color: String, seconds: f32, hint: String },
    /// The focus hotkey was pressed (or the box clicked): cancel the timer and focus the input.
    Focus { window_id: u8 },
    /// Fade out now (timer expired elsewhere, Window closed, or submit handled).
    Hide { window_id: u8 },
}

// ---------------------------------------------------------------------------------------------
// Threads, turns, streaming
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum TurnKind {
    /// User turn: a single-frame capture (optionally with typed context in `text`).
    Capture,
    /// User turn: a timed recording (media holds the keyframe storyboard; the clip path is in `clip_path`).
    Recording,
    /// User turn: a typed follow-up.
    Text,
    /// Assistant turn.
    Answer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum TurnStatus {
    Pending,
    Streaming,
    Done,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MediaRef {
    /// Absolute path under `<data>/media`. Load in a webview with `mediaUrl(path)`.
    pub path: String,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    /// Timestamp inside a recording, for storyboard frames.
    pub t_ms: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Turn {
    #[ts(type = "number")]
    pub id: i64,
    #[ts(type = "number")]
    pub thread_id: i64,
    pub role: Role,
    pub kind: TurnKind,
    pub text: String,
    pub media: Vec<MediaRef>,
    /// Encoded clip for `Recording` turns.
    pub clip_path: Option<String>,
    pub status: TurnStatus,
    pub error: Option<String>,
    /// Model that produced an `Answer` turn.
    pub model: Option<String>,
    /// Optional parent capture turn id when this follow-up is linked to a specific snip.
    #[ts(type = "number | null")]
    pub parent_turn_id: Option<i64>,
    #[ts(type = "number")]
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Thread {
    #[ts(type = "number")]
    pub id: i64,
    /// Slot of the live Window that owns the thread, if it is still open.
    pub window_id: Option<u8>,
    pub title: String,
    pub color: String,
    pub protocol: String,
    pub provider: ProviderId,
    pub model: String,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
    pub turns: Vec<Turn>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ThreadChanged {
    #[ts(type = "number")]
    pub thread_id: i64,
    pub window_id: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
#[ts(export)]
pub enum StreamEvent {
    /// The assistant turn exists and the request has been dispatched.
    Start {
        #[ts(type = "number")]
        thread_id: i64,
        #[ts(type = "number")]
        turn_id: i64,
        window_id: Option<u8>,
    },
    Delta {
        #[ts(type = "number")]
        thread_id: i64,
        #[ts(type = "number")]
        turn_id: i64,
        text: String,
    },
    End {
        #[ts(type = "number")]
        thread_id: i64,
        #[ts(type = "number")]
        turn_id: i64,
        status: TurnStatus,
        error: Option<String>,
    },
}

/// Size / collapse state of one Agent Chat Panel window (label `chat-<window_id>` or `chat-t<thread_id>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PanelState {
    pub label: String,
    pub size: PanelSize,
    pub collapsed: bool,
}

// ---------------------------------------------------------------------------------------------
// Classic snips, OCR, history
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Snip {
    #[ts(type = "number")]
    pub id: i64,
    /// Absolute PNG path under `<data>/media/snips`.
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub mode: ClassicMode,
    /// Where auto-save put a copy, if enabled.
    pub saved_path: Option<String>,
    pub ocr_text: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
}

/// A rectangle in **image pixel** space (not screen space).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ImgRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OcrWord {
    pub text: String,
    pub rect: ImgRect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OcrLine {
    pub text: String,
    pub rect: ImgRect,
    pub words: Vec<OcrWord>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OcrResult {
    /// Lines joined with `\n`.
    pub text: String,
    pub lines: Vec<OcrLine>,
    /// BCP-47 tag of the recognizer language, e.g. `en-US`.
    pub language: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum PiiKind {
    Email,
    Phone,
    CreditCard,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Redaction {
    pub kind: PiiKind,
    pub rect: ImgRect,
    /// The matched text (shown in the editor's review list; never logged or uploaded).
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum HistoryKind {
    Thread,
    Snip,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistoryItem {
    pub kind: HistoryKind,
    #[ts(type = "number")]
    pub id: i64,
    pub title: String,
    /// First line of the latest answer, or the snip's OCR text.
    pub preview: String,
    pub thumb_path: Option<String>,
    pub color: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export)]
pub struct HistoryQuery {
    /// Free-text search over titles, answers and OCR text. Empty matches everything.
    pub text: String,
    pub kind: Option<HistoryKind>,
    pub limit: u32,
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ToastPayload {
    pub snip: Snip,
}

// ---------------------------------------------------------------------------------------------
// Protocols, providers, dialogs, bootstrap
// ---------------------------------------------------------------------------------------------
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProtocolInfo {
    /// File stem, e.g. `fast-answer`.
    pub name: String,
    /// First Markdown heading, or the name.
    pub title: String,
    pub builtin: bool,
    #[ts(type = "number")]
    pub modified_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProviderStatus {
    pub id: ProviderId,
    pub label: String,
    /// A key is stored in Windows Credential Manager (always `false` for the CLI bridge).
    pub has_key: bool,
    /// Usable right now: key present (or not needed), not blocked by Local-Only mode.
    pub ready: bool,
    pub supports_video: bool,
    /// Why it is not ready, or a note such as the CLI cold-start latency badge.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DialogKind {
    /// "Are you sure you want to enter Full Screen? Your current windows will not be saved."
    FullscreenConfirm,
    /// Closing a Window while its chat panel is open.
    CloseWindowConfirm,
    /// PRD §6.2 hardware-check permission prompt.
    HardwarePermission,
    /// An external MCP agent asked for a capture.
    McpApproval,
    Info,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DialogRequest {
    /// Echo back in `dialog_respond`.
    pub id: String,
    pub kind: DialogKind,
    pub title: String,
    pub body: String,
    /// Primary (filled) button label.
    pub confirm_label: String,
    pub cancel_label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Bootstrap {
    pub version: String,
    pub settings: Settings,
    pub windows: Vec<AiWindowInfo>,
    pub hotkeys: Vec<HotkeyStatus>,
    pub providers: Vec<ProviderStatus>,
    pub protocols: Vec<ProtocolInfo>,
    /// The Windows app theme right now (`true` = dark), for `Theme::System`.
    pub system_dark: bool,
    pub mcp_running: bool,
}

/// Result of pressing the Full-Screen button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum FullscreenOutcome {
    Entered,
    Exited,
    /// Windows are open: the confirmation dialog is now showing.
    NeedsConfirm,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProbeResult {
    pub combo: String,
    pub state: HotkeyState,
}

/// Connection details for the opt-in MCP server (Settings shows them for client setup).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct McpInfo {
    pub running: bool,
    pub port: u16,
    /// `http://127.0.0.1:<port>/mcp`
    pub url: String,
    /// Bearer token (from the vault). Only returned to the Settings window.
    pub token: Option<String>,
    /// Command line for stdio-only MCP clients.
    pub stdio_command: String,
}

/// What GitHub says about the newest published Snipa release (see `app/updater.rs`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateInfo {
    /// The running version.
    pub current: String,
    /// The newest release's version, without a leading `v`.
    pub latest: String,
    /// True when `latest` is newer than `current`.
    pub available: bool,
    /// True when the release carries a Windows installer the app can run itself.
    pub installable: bool,
    /// Release notes (Markdown), trimmed to a sensible length.
    pub notes: String,
    /// The release page on GitHub.
    pub release_url: String,
    /// Installer size in bytes (0 when there is none).
    #[ts(type = "number")]
    pub size: u64,
}

/// Where an in-app update is: `downloading`, `verifying`, `installing`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateProgress {
    pub stage: String,
    #[ts(type = "number")]
    pub downloaded: u64,
    #[ts(type = "number")]
    pub total: u64,
}

/// Explicit model choice for a follow-up (switch models mid-thread).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ModelChoice {
    pub provider: ProviderId,
    pub model: String,
}

/// What the Island bar needs to keep every icon visible (PRD §4.2), in CSS px. Icons sit in a
/// wrapping grid of `cell`-sized squares, so a window of `w x h` shows
/// `floor((w - 2*padding + gap) / (cell + gap))` columns and likewise rows (after subtracting
/// `extra_height`); the backend refuses any resize where `columns * rows < count`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct IslandMetrics {
    /// Number of grid cells (the drag grip counts as one).
    pub count: u32,
    pub cell: f64,
    pub gap: f64,
    pub padding: f64,
    /// Height of anything below the icon grid (the classic-snip options row), 0 when closed.
    pub extra_height: f64,
}

impl IslandMetrics {
    fn fit_axis(&self, length: f64) -> u32 {
        (((length - 2.0 * self.padding + self.gap) / (self.cell + self.gap)) + 1e-6).floor().max(0.0) as u32
    }
    /// How many icons fit in a window of this size.
    pub fn capacity(&self, width: f64, height: f64) -> u32 {
        self.fit_axis(width) * self.fit_axis(height - self.extra_height)
    }
    /// Size of the smallest grid with `columns` columns that holds every icon.
    pub fn size_for_columns(&self, columns: u32) -> (f64, f64) {
        let columns = columns.clamp(1, self.count.max(1));
        let rows = self.count.max(1).div_ceil(columns);
        let span = |n: u32| n as f64 * self.cell + (n.saturating_sub(1)) as f64 * self.gap + 2.0 * self.padding;
        (span(columns), span(rows) + self.extra_height)
    }
    /// The single-row bar.
    pub fn natural_size(&self) -> (f64, f64) {
        self.size_for_columns(self.count)
    }
    /// Snap a proposed resize to a tight, zero-void-space grid based on which edge is dragged:
    /// - Horizontal drag (`horizontal = Some(true)`): proposed width selects columns; height tightens to fit.
    /// - Vertical drag (`horizontal = Some(false)`): proposed height selects rows; width slims to fit.
    /// - Corner / general (`horizontal = None`): picks the tight non-redundant grid closest to the proposed rectangle.
    pub fn snap_for_resize(&self, width: f64, height: f64, horizontal: Option<bool>) -> (f64, f64) {
        let count = self.count.max(1);
        match horizontal {
            Some(true) => {
                let cols = self.fit_axis(width).clamp(1, count);
                let rows = count.div_ceil(cols);
                let tight_cols = count.div_ceil(rows);
                self.size_for_columns(tight_cols)
            }
            Some(false) => {
                let rows = self.fit_axis(height - self.extra_height).clamp(1, count);
                let cols = count.div_ceil(rows);
                self.size_for_columns(cols)
            }
            None => {
                let mut best = self.size_for_columns(count);
                let mut best_dist = f64::INFINITY;
                for rows in 1..=count {
                    let cols = count.div_ceil(rows);
                    let candidate = self.size_for_columns(cols);
                    let dw = candidate.0 - width;
                    let dh = candidate.1 - height;
                    let dist = dw * dw + dh * dh;
                    if dist < best_dist {
                        best_dist = dist;
                        best = candidate;
                    }
                }
                best
            }
        }
    }
    /// Smallest tight valid grid closest to the proposed size (never leaves voided space or clips).
    pub fn clamp(&self, width: f64, height: f64) -> (f64, f64) {
        self.snap_for_resize(width, height, None)
    }
}

/// Error shape every command rejects with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, thiserror::Error)]
#[error("{message}")]
#[ts(export)]
pub struct IpcError {
    /// Machine-readable: `max_windows`, `not_found`, `no_api_key`, `local_only`, `conflict`,
    /// `invalid`, `io`, `provider`, `internal`.
    pub code: String,
    pub message: String,
}

impl IpcError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
    pub fn internal(e: impl std::fmt::Display) -> Self {
        Self::new("internal", e.to_string())
    }
    pub fn not_found(what: impl std::fmt::Display) -> Self {
        Self::new("not_found", format!("{what} not found"))
    }
}

impl From<anyhow::Error> for IpcError {
    fn from(e: anyhow::Error) -> Self {
        Self::internal(format!("{e:#}"))
    }
}

pub type IpcResult<T> = Result<T, IpcError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_metrics_clamp_before_icons_clip() {
        let m = IslandMetrics { count: 12, cell: 36.0, gap: 4.0, padding: 8.0, extra_height: 0.0 };
        assert_eq!(m.natural_size(), (12.0 * 36.0 + 11.0 * 4.0 + 16.0, 52.0));
        assert_eq!(m.capacity(492.0, 52.0), 12);
        assert_eq!(m.capacity(491.0, 52.0), 11);
        // Too small in both directions: snaps to a valid tight grid holding all icons.
        let (w, h) = m.clamp(100.0, 52.0);
        assert!(m.capacity(w, h) >= 12, "clamped size {w}x{h} must hold all icons");
        // One column is the vertical compact orientation.
        assert_eq!(m.size_for_columns(1), (52.0, 12.0 * 36.0 + 11.0 * 4.0 + 16.0));
        // Mushed square (4x3 = 172x132) dragged wider horizontally contracts height back to lean 1-row (492x52).
        assert_eq!(m.snap_for_resize(492.0, 132.0, Some(true)), (492.0, 52.0));
        // Mushed square (172x132) dragged taller vertically slims width to 1-column vertical (52x492).
        assert_eq!(m.snap_for_resize(172.0, 492.0, Some(false)), (52.0, 492.0));
        // Mushed square (172x132) dragged vertically to 6 rows slims width to 2 columns (92x252).
        assert_eq!(m.snap_for_resize(172.0, 252.0, Some(false)), (92.0, 252.0));
        // Corner drag wide snaps to lean horizontal; corner drag tall snaps to lean vertical.
        assert_eq!(m.snap_for_resize(500.0, 132.0, None), (492.0, 52.0));
        assert_eq!(m.snap_for_resize(172.0, 500.0, None), (52.0, 492.0));
    }

    #[test]
    fn rect_math() {
        let r = PhysRect::new(10, 20, 100, 50);
        assert!(r.contains(10, 20) && !r.contains(110, 20));
        assert_eq!(r.inflate(24), PhysRect::new(-14, -4, 148, 98));
        assert_eq!(r.intersect(&PhysRect::new(100, 0, 50, 30)), Some(PhysRect::new(100, 20, 10, 10)));
        assert_eq!(PhysRect::from_ltrb(50, 60, 10, 20), PhysRect::new(10, 20, 40, 40));
    }

    #[test]
    fn settings_defaults_match_prd() {
        let s = Settings::default();
        assert_eq!(s.window_presets.len(), MAX_WINDOWS);
        assert_eq!(s.window_presets[2].color, "#c5b3f0");
        assert_eq!(s.fill_opacity, 0.08);
        assert_eq!(s.border_opacity, 0.85);
        assert!(s.quick_context.enabled && s.quick_context.seconds == 5.0);
        assert_eq!(s.quick_context.plan, ContextPlan::AbortResend);
        assert!(!s.mcp.enabled && !s.privacy.pre_send_redaction && !s.click_to_capture);
        assert_eq!(s.hotkeys.capture_window[4], "Ctrl+Alt+5");
    }

    #[test]
    fn sanitize_repairs_and_clamps() {
        let mut s = Settings { fill_opacity: 0.9, border_opacity: 0.1, ..Default::default() };
        s.window_presets.truncate(2);
        s.hotkeys.capture_window.clear();
        s.classic.delay_s = 7;
        s.recording.duration_s = 999;
        s.sanitize();
        assert_eq!(s.fill_opacity, 0.30);
        assert_eq!(s.border_opacity, 0.40);
        assert_eq!(s.window_presets.len(), MAX_WINDOWS);
        assert_eq!(s.window_presets[4].color, DEFAULT_PALETTE[4]);
        assert_eq!(s.hotkeys.capture_window.len(), MAX_WINDOWS);
        assert_eq!(s.classic.delay_s, 0);
        assert_eq!(s.recording.duration_s, 15);
    }

    #[test]
    fn settings_load_tolerates_partial_json() {
        let s: Settings = serde_json::from_str(r#"{"theme":"light","quickContext":{"plan":"append"}}"#).unwrap();
        assert_eq!(s.theme, Theme::Light);
        assert_eq!(s.quick_context.plan, ContextPlan::Append);
        assert!(s.quick_context.enabled);
        assert!(s.folders.is_empty());
    }

    #[test]
    fn sanitize_dedups_sorts_and_caps_known_folders() {
        let mut s = Settings::default();
        s.folders = vec![
            KnownFolder { path: "   ".into(), last_used: 999 },
            KnownFolder { path: "C:\\Notes\\".into(), last_used: 10 },
            KnownFolder { path: "c:/notes".into(), last_used: 25 },
            KnownFolder { path: "C:\\".into(), last_used: 5 },
        ];
        for i in 0..60 {
            s.folders.push(KnownFolder { path: format!("D:\\Folder{i:02}"), last_used: 100 + i });
        }
        s.sanitize();
        assert_eq!(s.folders.len(), MAX_KNOWN_FOLDERS);
        assert_eq!(s.folders[0], KnownFolder { path: "D:\\Folder59".into(), last_used: 159 });
        assert!(!s.folders.iter().any(|f| f.path.trim().is_empty()));

        let mut dup = Settings::default();
        dup.touch_folder("C:\\Notes\\", 100);
        dup.touch_folder("c:/notes", 200);
        assert_eq!(dup.folders, vec![KnownFolder { path: "c:/notes".into(), last_used: 200 }]);
        dup.forget_folder("C:\\NOTES");
        assert!(dup.folders.is_empty());
    }
}
