/**
 * The one door between the React UI and the Rust backend. Every command and event the UI may
 * use is declared here with its types; components never call `invoke` or `listen` directly.
 *
 * Outside Tauri (Vitest, Playwright, `npm run dev` in a browser) calls are routed to the mock
 * backend in `mock.ts`, so every view renders and behaves without the native app.
 */
import { invoke as tauriInvoke } from '@tauri-apps/api/core';
import { listen as tauriListen } from '@tauri-apps/api/event';
import { mockEmitLocal, mockInvoke, mockListen } from './mock';
import type {
  AiWindowInfo, Bootstrap, ClassicMode, DialogRequest, FolderConfig, FolderConfigDoc, FolderEntry,
  FullscreenOutcome, HistoryItem, HistoryKind, HistoryQuery, HotkeyAction, HotkeyStatus, ImageFormat,
  IslandMetrics, McpInfo, ModelChoice, OcrResult, PanelSize, PanelState, ProbeResult, ProtocolInfo,
  ProviderId, ProviderStatus, QuickContextEvent, RecordingCap, Redaction, SendTo, Settings, Snip,
  StreamEvent, Thread, ThreadChanged, ToastPayload, UpdateInfo, UpdateProgress, WindowPatch,
} from './types';

export const isTauri = typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;

/** Secrets that may be stored in Windows Credential Manager. They are write-only from the UI. */
export type SecretName = 'gemini' | 'claude' | 'openai_compat' | 'webhook';

function call<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  return isTauri ? tauriInvoke<T>(cmd, args) : mockInvoke<T>(cmd, args ?? {});
}

/** Rust -> UI events. Names mirror the `EVT_*` constants in `src-tauri/src/ipc.rs`. */
export interface SnipaEvents {
  'snipa://settings': Settings;
  'snipa://windows': AiWindowInfo[];
  'snipa://quick-context': QuickContextEvent;
  'snipa://stream': StreamEvent;
  'snipa://thread': ThreadChanged;
  'snipa://toast': ToastPayload;
  'snipa://protocols': ProtocolInfo[];
  'snipa://hotkeys': HotkeyStatus[];
  'snipa://dialog': DialogRequest;
  'snipa://panel': PanelState;
  'snipa://history': null;
  'snipa://harness-tab': number;
  'snipa://update': UpdateProgress;
}

/** Subscribe to a backend event. Returns an unsubscribe function (safe to call before it resolves). */
export function on<K extends keyof SnipaEvents>(event: K, handler: (payload: SnipaEvents[K]) => void): () => void {
  if (!isTauri) return mockListen(event, handler as (p: unknown) => void);
  let off: (() => void) | undefined;
  let cancelled = false;
  void tauriListen<SnipaEvents[K]>(event, (e) => handler(e.payload)).then((un) => {
    if (cancelled) un();
    else off = un;
  });
  return () => {
    cancelled = true;
    off?.();
  };
}

/** Test helper: deliver an event as if the backend had emitted it (mock mode only). */
export const emitMock = mockEmitLocal;

/**
 * URL a webview can load for a file under the app's media folder (captures, snips, clips).
 * Served by the `snipamedia` URI scheme, which refuses anything outside that folder.
 */
export function mediaUrl(path: string): string {
  if (!isTauri) return path.startsWith('data:') || path.startsWith('http') || path.startsWith('/') ? path : `/${path}`;
  return `http://snipamedia.localhost/${encodeURIComponent(path)}`;
}

export const api = {
  // ── Bootstrap & settings ────────────────────────────────────────────────────────────────
  getBootstrap: () => call<Bootstrap>('get_bootstrap'),
  getSettings: () => call<Settings>('get_settings'),
  /** Full replace. The backend clamps, persists, applies and re-emits `snipa://settings`. */
  setSettings: (settings: Settings) => call<Settings>('set_settings', { settings }),
  setSecret: (name: SecretName, value: string) => call<void>('set_secret', { name, value }),
  deleteSecret: (name: SecretName) => call<void>('delete_secret', { name }),
  hasSecret: (name: SecretName) => call<boolean>('has_secret', { name }),
  providerStatuses: () => call<ProviderStatus[]>('provider_statuses'),
  /** One-token round trip. Resolves with a short human message, rejects with `IpcError`. */
  testProvider: (id: ProviderId) => call<string>('test_provider', { id }),
  /** Fetch model IDs from the configured OpenAI-compatible `/models` endpoint. */
  listOpenaiModels: () => call<string[]>('list_openai_models'),

  // ── Hotkeys ─────────────────────────────────────────────────────────────────────────────
  hotkeyStatuses: () => call<HotkeyStatus[]>('hotkey_statuses'),
  probeHotkey: (combo: string) => call<ProbeResult>('probe_hotkey', { combo }),
  /** Rejects with code `conflict` (taken by another app) or `invalid`. Empty combo unbinds. */
  rebindHotkey: (action: HotkeyAction, combo: string) => call<HotkeyStatus[]>('rebind_hotkey', { action, combo }),

  // ── Island ──────────────────────────────────────────────────────────────────────────────
  /** Enter drag-select for a new AI Window. Rejects with code `max_windows` when 5 are open. */
  startNewWindow: () => call<void>('start_new_window'),
  /** Start a classic snip. Omitted arguments use the saved classic settings. */
  startClassicSnip: (mode?: ClassicMode, delayS?: number) => call<void>('start_classic_snip', { mode, delayS }),
  /** Capture every open Window in parallel. Resolves with how many were dispatched. */
  captureAll: () => call<number>('capture_all'),
  /** Full-Screen button. `needs_confirm` means the confirmation dialog is now showing. */
  toggleFullscreen: () => call<FullscreenOutcome>('toggle_fullscreen'),
  setIslandCollapsed: (collapsed: boolean) => call<void>('set_island_collapsed', { collapsed }),
  /**
   * Report the icon grid so the backend can size the bar and refuse any resize that would clip
   * or overlap icons (PRD §4.2). Call whenever the icon count or the options row changes.
   */
  setIslandMetrics: (metrics: IslandMetrics) => call<void>('set_island_metrics', { metrics }),
  /** Show a native topmost tooltip outside the WebView bounds (used by vertical/narrow island). */
  showTooltip: (args: {
    anchorX: number;
    anchorY: number;
    anchorW: number;
    anchorH: number;
    text: string;
    shortcut?: string;
    side: 'top' | 'bottom' | 'left' | 'right';
  }) => call<void>('show_tooltip', args),
  /** Hide any active native topmost tooltip. */
  hideTooltip: () => call<void>('hide_tooltip'),
  /** Hide every overlay and minimize to the taskbar / tray. */
  minimizeApp: () => call<void>('minimize_app'),
  /** Abort requests, save threads, exit. */
  quitApp: () => call<void>('quit_app'),
  openSettings: (tab?: string, folder?: string) => call<void>('open_settings', folder !== undefined ? { tab, folder } : { tab }),
  openHistory: () => call<void>('open_settings', { tab: 'history' }),

  // ── AI Windows ──────────────────────────────────────────────────────────────────────────
  listWindows: () => call<AiWindowInfo[]>('list_windows'),
  captureWindow: (id: number) => call<void>('capture_window', { id }),
  closeWindow: (id: number, force?: boolean) => call<void>('close_window', { id, force }),
  patchWindow: (id: number, patch: WindowPatch) => call<AiWindowInfo>('patch_window', { id, patch }),
  /** Start a timed recording. Shows the hardware-permission dialog first if never answered. */
  recordWindow: (id: number, durationS?: number) => call<void>('record_window', { id, durationS }),
  stopRecording: (id: number) => call<void>('stop_recording', { id }),

  // ── Quick-Context (PRD §5.4) ────────────────────────────────────────────────────────────
  /** The current countdown for this Window, if one is running (call on mount to avoid a race). */
  getQuickContext: (windowId: number) => call<QuickContextEvent | null>('get_quick_context', { windowId }),
  /** The user clicked into the box: cancel the timer and take keyboard focus. */
  qcEngage: (windowId: number) => call<void>('qc_engage', { windowId }),
  /** Enter: send the typed context (Plan B aborts and re-sends; Plan A appends). */
  qcSubmit: (windowId: number, text: string) => call<void>('qc_submit', { windowId, text }),
  /** Esc, or the countdown ran out untouched: hide the box and let the first request finish. */
  qcDismiss: (windowId: number) => call<void>('qc_dismiss', { windowId }),

  // ── Agent Chat Panel ────────────────────────────────────────────────────────────────────
  getThread: (threadId: number) => call<Thread>('get_thread', { threadId }),
  sendFollowup: (threadId: number, text: string, model?: ModelChoice, parentTurnId?: number | null, attachments?: string[]) =>
    call<void>('send_followup', { threadId, text, model, parentTurnId: parentTurnId ?? null, attachments }),
  stopGeneration: (threadId: number) => call<void>('stop_generation', { threadId }),
  /** Cancel a single in-flight answer turn without affecting other snips in the thread. */
  stopTurn: (turnId: number) => call<void>('stop_turn', { turnId }),
  /** Delete a snip/card (its user turn, answers, linked replies, and folder file). */
  deleteTurn: (turnId: number) => call<void>('delete_turn', { turnId }),
  /** Re-run a failed or cancelled answer turn with the same input. */
  retryTurn: (turnId: number) => call<void>('retry_turn', { turnId }),
  /** New Thread / Clear Context for a live Window. Resolves with the new thread id. */
  newThread: (windowId: number) => call<number>('new_thread', { windowId }),
  renameThread: (threadId: number, title: string) => call<string>('rename_thread', { threadId, title }),
  takeFocus: () => call<void>('take_focus'),
  openPanel: (windowId: number) => call<void>('open_panel', { windowId }),
  openHarness: (focusWindowId?: number) => call<void>('open_harness', { focusWindowId: focusWindowId ?? null }),
  /** Open a saved thread from History in its own panel. */
  openThread: (threadId: number) => call<void>('open_thread', { threadId }),
  /** `label` is the calling window's label. Tiny / Mid / Full snap; Free keeps the dragged size. */
  setPanelSize: (label: string, size: PanelSize) => call<void>('set_panel_size', { label, size }),
  setPanelCollapsed: (label: string, collapsed: boolean) => call<void>('set_panel_collapsed', { label, collapsed }),
  getPanelState: (label: string) => call<PanelState>('get_panel_state', { label }),
  closePanel: (label: string) => call<void>('close_panel', { label }),
  /** Clears the Window's alert badge. */
  markRead: (windowId: number) => call<void>('mark_read', { windowId }),
  /** Send one answer turn to a target now. Resolves with a short human confirmation. */
  sendTo: (turnId: number, target: SendTo) => call<string>('send_to', { turnId, target }),
  /** Session Markdown Export. Resolves with the path written. */
  exportThread: (threadId: number) => call<string>('export_thread', { threadId }),
  copyText: (text: string) => call<void>('copy_text', { text }),
  /** Open an http(s) link in the default browser. */
  openUrl: (url: string) => call<void>('open_url', { url }),
  /** Ask GitHub for the newest release and compare it with the running version. */
  checkForUpdate: () => call<UpdateInfo>('check_for_update'),
  /** Download, verify and run the newest installer. The app quits and restarts itself. */
  installUpdate: () => call<void>('install_update'),

  // ── Classic snips, editor, toast, pins ──────────────────────────────────────────────────
  getSnip: (snipId: number) => call<Snip>('get_snip', { snipId }),
  /** The snip the toast window should show right now. */
  getToast: () => call<ToastPayload | null>('get_toast'),
  dismissToast: () => call<void>('dismiss_toast'),
  openEditor: (snipId: number) => call<void>('open_editor', { snipId }),
  ocrSnip: (snipId: number) => call<OcrResult>('ocr_snip', { snipId }),
  /** OCR + PII detection: boxes for emails, phone numbers and card numbers. */
  detectPii: (snipId: number) => call<Redaction[]>('detect_pii', { snipId }),
  /** Overwrite the snip with the edited image (`pngBase64` has no `data:` prefix). */
  saveSnipEdit: (snipId: number, pngBase64: string) => call<Snip>('save_snip_edit', { snipId, pngBase64 }),
  /** Native Save As dialog. Resolves with the saved path, or null if cancelled. */
  exportSnip: (snipId: number, format: ImageFormat, pngBase64?: string) => call<string | null>('export_snip', { snipId, format, pngBase64 }),
  /** Copy the snip (or the edited image, when given) to the clipboard as an image. */
  copySnip: (snipId: number, pngBase64?: string) => call<void>('copy_snip', { snipId, pngBase64 }),
  /** Pin as a borderless always-on-top reference image. */
  pinSnip: (snipId: number) => call<void>('pin_snip', { snipId }),
  closePin: (label: string) => call<void>('close_pin', { label }),
  /** Bridge a classic snip into an Agent Chat Panel. */
  askAiSnip: (snipId: number) => call<void>('ask_ai_snip', { snipId }),
  /** Windows "Open with" picker. */
  openWith: (snipId: number) => call<void>('open_with', { snipId }),

  // ── Protocols ───────────────────────────────────────────────────────────────────────────
  listProtocols: () => call<ProtocolInfo[]>('list_protocols'),
  readProtocol: (name: string) => call<string>('read_protocol', { name }),
  writeProtocol: (name: string, content: string) => call<void>('write_protocol', { name, content }),
  deleteProtocol: (name: string) => call<void>('delete_protocol', { name }),
  resetProtocol: (name: string) => call<void>('reset_protocol', { name }),
  openProtocolsFolder: () => call<void>('open_protocols_folder'),

  // ── Folder Actions ──────────────────────────────────────────────────────────────────────
  listFolders: () => call<FolderEntry[]>('list_folders'),
  readFolderConfig: (path: string) => call<FolderConfigDoc>('read_folder_config', { path }),
  saveFolderConfig: (path: string, config: FolderConfig, body: string) => call<FolderConfigDoc>('save_folder_config', { path, config, body }),
  createFolderConfig: (path: string) => call<FolderConfigDoc>('create_folder_config', { path }),
  forgetFolder: (path: string) => call<void>('forget_folder', { path }),

  // ── History ─────────────────────────────────────────────────────────────────────────────
  listHistory: (query: HistoryQuery) => call<HistoryItem[]>('list_history', { query }),
  deleteHistoryItem: (kind: HistoryKind, id: number) => call<void>('delete_history_item', { kind, id }),
  /** One-click purge. Resolves with how many items were removed. */
  purgeHistory: () => call<number>('purge_history'),
  /** Run configured snip & file pruning now. Resolves with how many items/files were removed. */
  pruneNow: () => call<number>('prune_now'),

  // ── Recording cap, dialogs, MCP ─────────────────────────────────────────────────────────
  /** Answer the hardware permission question; resolves with the cap now in force. */
  hardwareCheck: (allow: boolean) => call<RecordingCap>('hardware_check', { allow }),
  /** The request the dialog window should show (call on mount). */
  getDialog: () => call<DialogRequest | null>('get_dialog'),
  dialogRespond: (id: string, confirmed: boolean) => call<void>('dialog_respond', { id, confirmed }),
  mcpInfo: () => call<McpInfo>('mcp_info'),
  /** Pick a folder with the native dialog. Resolves with null if cancelled. */
  pickFolder: (title: string) => call<string | null>('pick_folder', { title }),
  /** Pick one or more files with the native dialog. */
  pickFiles: (title: string) => call<string[]>('pick_files', { title }),
  /** Open a local folder in File Explorer. */
  openFolder: (path: string) => call<void>('open_folder', { path }),
  /** Open File Explorer with this file selected/highlighted. */
  revealFile: (path: string) => call<void>('reveal_file', { path }),
  /** Pick (or name) a Markdown file with the native dialog. */
  pickMarkdownFile: (title: string) => call<string | null>('pick_markdown_file', { title }),
} as const;

export type Api = typeof api;

/** `?view=…&id=…` parameters of the current webview window. */
export function viewParams(): { view: string; id: number | null; thread: number | null; tab: string | null; folder: string | null; label: string } {
  const q = new URLSearchParams(window.location.search);
  const num = (k: string) => (q.get(k) !== null && q.get(k) !== '' ? Number(q.get(k)) : null);
  return { view: q.get('view') ?? 'island', id: num('id'), thread: num('thread'), tab: q.get('tab'), folder: q.get('folder'), label: q.get('label') ?? q.get('view') ?? 'island' };
}

/** Shape of a rejected command. */
export interface IpcErrorShape { code: string; message: string }
export function errorMessage(e: unknown): string {
  if (e && typeof e === 'object' && 'message' in e) return String((e as IpcErrorShape).message);
  return String(e);
}
export function errorCode(e: unknown): string {
  return e && typeof e === 'object' && 'code' in e ? String((e as IpcErrorShape).code) : 'internal';
}
