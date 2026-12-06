/**
 * In-memory stand-in for the Rust backend, used whenever the UI runs outside Tauri (Vitest,
 * Playwright, a plain browser). It implements enough behaviour for every view to work and
 * lets tests override any command with `setMockHandler` and deliver events with `mockEmitLocal`.
 */
import type {
  AiWindowInfo, Bootstrap, DialogRequest, FolderConfig, FolderConfigDoc, FolderEntry, HistoryItem,
  HotkeyStatus, PanelState, ProtocolInfo, ProviderStatus, QuickContextEvent, Settings, Snip, Thread,
  ToastPayload, Turn,
} from './types';

type Handler = (args: Record<string, unknown>) => unknown;
type Listener = (payload: unknown) => void;

const PALETTE = ['#9ccbf2', '#7fc8a0', '#c5b3f0', '#f2c19c', '#f0a3b8'];

export function defaultSettings(): Settings {
  return {
    theme: 'dark',
    accent: '#9ccbf2',
    windowPresets: PALETTE.map((color) => ({ color, protocol: null, provider: null, model: null, sendTo: null, saveDir: null })),
    fillOpacity: 0.08,
    borderOpacity: 0.85,
    hotkeys: {
      classicSnip: 'Ctrl+Shift+S',
      newWindow: 'Ctrl+Alt+N',
      captureAll: 'Ctrl+Alt+Space',
      captureWindow: [1, 2, 3, 4, 5].map((i) => `Ctrl+Alt+${i}`),
      recordWindow: [1, 2, 3, 4, 5].map((i) => `Ctrl+Alt+Shift+${i}`),
      quickContextFocus: 'Ctrl+K',
      togglePanel: 'Ctrl+Alt+H',
      closeWindow: 'Ctrl+Alt+Esc',
    },
    quickContext: { enabled: true, seconds: 5, plan: 'abort_resend' },
    delivery: 'auto_popup',
    clickToCapture: false,
    clickToCaptureCooldownS: 5,
    providers: {
      defaultProvider: 'gemini',
      defaultTier: 'fast',
      gemini: { fast: 'gemini-flash-lite-latest', smart: 'gemini-flash-latest' },
      claude: { fast: 'claude-haiku-5-5', smart: 'claude-opus-5-5' },
      openaiCompat: { baseUrl: 'http://localhost:11434/v1', fast: '', smart: '' },
      cliBridge: { enabled: false, tool: 'claude', model: '' },
    },
    vision: { nativeMaxEdge: 1280, downscaleMaxEdge: 1568, recentImages: 2 },
    recording: {
      permission: 'unasked',
      durationS: 10,
      cap: { maxSeconds: 15, maxEdge: 1280, fps: 10, maxPayloadBytes: 5 * 1024 * 1024, hardwareEncoder: false, fromHardware: false, summary: 'Standard laptop defaults: up to 15 s at 10 fps' },
    },
    classic: { mode: 'rect', delayS: 0, autoCopy: true, autoSave: true, saveDir: '', showToast: true },
    chat: { startAnswersHidden: false, panelOpacity: 1, defaultSize: 'mid', openOnWindowCreate: true, useHarness: true },
    defaultProtocol: 'fast-answer',
    privacy: { preSendRedaction: false, localOnly: false },
    history: { retentionDays: 30 },
    pruning: { snipsMaxAgeDays: 0, snipsMaxCount: 0, pruneSavedSnipCopies: false, tempMaxAgeDays: 0, folderMaxAgeDays: 0, folderMaxFiles: 0 },
    mcp: { enabled: false, requireApproval: true, port: 47813 },
    sendTo: 'clipboard',
    sendToConfig: { fileDir: '', obsidianNote: '' },
    island: { x: null, y: null, width: null, height: null, collapsed: false },
    folders: [],
    firstRunDone: true,
  };
}

export function mockWindow(id: number, patch: Partial<AiWindowInfo> = {}): AiWindowInfo {
  return {
    id, kind: 'region', rect: { x: 100 * id, y: 100, w: 480, h: 320 }, color: PALETTE[id - 1], hotkey: `Ctrl+Alt+${id}`,
    status: 'idle', unread: false, threadId: id, threadTitle: null, protocol: 'fast-answer', provider: 'gemini', model: 'gemini-flash-lite-latest',
    sendTo: 'clipboard', saveDir: null, recordingRemainingMs: null, recordingTotalMs: null, panelOpen: false, ...patch,
  };
}

export function mockTurn(patch: Partial<Turn> & Pick<Turn, 'id' | 'role' | 'kind'>): Turn {
  return { threadId: 1, text: '', media: [], clipPath: null, savedPath: null, status: 'done', error: null, model: null, parentTurnId: null, createdAt: Date.now(), ...patch };
}

const PROTOCOLS: ProtocolInfo[] = ['fast-answer', 'explain', 'extract-table', 'fix-error', 'translate'].map((name) => ({
  name, title: name.split('-').map((w) => w[0].toUpperCase() + w.slice(1)).join(' '), builtin: true, modifiedAt: 0,
}));

const PROVIDERS: ProviderStatus[] = [
  { id: 'gemini', label: 'Google Gemini', hasKey: true, ready: true, supportsVideo: true, note: null },
  { id: 'claude', label: 'Anthropic Claude', hasKey: false, ready: false, supportsVideo: false, note: 'Add an API key' },
  { id: 'openai_compat', label: 'OpenAI-compatible', hasKey: false, ready: true, supportsVideo: false, note: null },
  { id: 'cli_bridge', label: 'CLI bridge', hasKey: false, ready: false, supportsVideo: false, note: 'Off' },
];

const STARTER_FOLDER_BODY = '<!-- Snipa folder settings. Edit in Snipa > Settings > Folders or here. Agents may read this file. -->\n';

function defaultFolderConfig(): FolderConfig {
  return { actions: { snip: true, text: false, redact: false }, ai: false };
}

function emptyFolderDoc(path: string): FolderConfigDoc {
  return { path, exists: false, config: { actions: { snip: false, text: false, redact: false }, ai: false }, body: '', error: null, modifiedAt: 0 };
}

/** Mutable mock state. Tests may reach in and edit it before rendering. */
export const mockState = {
  settings: defaultSettings(),
  windows: [] as AiWindowInfo[],
  threads: new Map<number, Thread>(),
  snips: new Map<number, Snip>(),
  history: [] as HistoryItem[],
  hotkeys: [] as HotkeyStatus[],
  protocols: PROTOCOLS.map((p) => ({ ...p })),
  protocolText: new Map<string, string>(PROTOCOLS.map((p) => [p.name, `# ${p.title}\n\nAnswer first, in one to three lines.\n`])),
  folders: [] as FolderEntry[],
  folderDocs: new Map<string, FolderConfigDoc>(),
  providers: PROVIDERS.map((p) => ({ ...p })),
  secrets: new Set<string>(['gemini']),
  quickContext: new Map<number, QuickContextEvent>(),
  toast: null as ToastPayload | null,
  dialog: null as DialogRequest | null,
  panels: new Map<string, PanelState>(),
  /** Every call, in order: `[command, args]`. Assert against this in tests. */
  calls: [] as Array<[string, Record<string, unknown>]>,
};

const listeners = new Map<string, Set<Listener>>();
const overrides = new Map<string, Handler>();

export function mockListen(event: string, handler: Listener): () => void {
  if (!listeners.has(event)) listeners.set(event, new Set());
  listeners.get(event)!.add(handler);
  return () => listeners.get(event)?.delete(handler);
}

/** Deliver an event to every mock listener. */
export function mockEmitLocal(event: string, payload: unknown): void {
  listeners.get(event)?.forEach((h) => h(payload));
}

/** Replace one command's behaviour (pass `null` to restore the default). */
export function setMockHandler(cmd: string, handler: Handler | null): void {
  if (handler) overrides.set(cmd, handler);
  else overrides.delete(cmd);
}

/** Restore pristine mock state between tests. */
export function resetMock(): void {
  mockState.settings = defaultSettings();
  mockState.windows = [];
  mockState.threads.clear();
  mockState.snips.clear();
  mockState.history = [];
  mockState.hotkeys = [];
  mockState.folders = [];
  mockState.folderDocs.clear();
  mockState.secrets = new Set(['gemini']);
  mockState.quickContext.clear();
  mockState.toast = null;
  mockState.dialog = null;
  mockState.panels.clear();
  mockState.calls = [];
  overrides.clear();
  listeners.clear();
}

const reject = (code: string, message: string) => Promise.reject({ code, message });
const emitWindows = () => mockEmitLocal('snipa://windows', mockState.windows.map((w) => ({ ...w })));

function touchMockFolder(path: string, doc?: FolderConfigDoc): FolderEntry {
  const existing = mockState.folders.find((f) => f.path.toLowerCase() === path.toLowerCase());
  const d = doc ?? mockState.folderDocs.get(path) ?? emptyFolderDoc(path);
  const entry: FolderEntry = {
    path: existing?.path ?? path,
    lastUsed: Date.now(),
    hasConfig: d.exists,
    config: d.exists && !d.error ? d.config : null,
    error: d.error,
  };
  mockState.folders = [entry, ...mockState.folders.filter((f) => f.path.toLowerCase() !== path.toLowerCase())];
  return entry;
}

const defaults: Record<string, Handler> = {
  get_bootstrap: (): Bootstrap => ({
    version: '0.1.0-mock', settings: mockState.settings, windows: mockState.windows, hotkeys: mockState.hotkeys,
    providers: mockState.providers, protocols: mockState.protocols, systemDark: true, mcpRunning: false,
  }),
  get_settings: () => mockState.settings,
  set_settings: ({ settings }) => {
    mockState.settings = settings as Settings;
    mockEmitLocal('snipa://settings', mockState.settings);
    return mockState.settings;
  },
  set_secret: ({ name }) => void mockState.secrets.add(name as string),
  delete_secret: ({ name }) => void mockState.secrets.delete(name as string),
  has_secret: ({ name }) => mockState.secrets.has(name as string),
  provider_statuses: () => mockState.providers,
  test_provider: () => 'Connected',
  list_openai_models: () => ['gpt-4o-mini', 'gpt-4o', 'qwen2.5vl'],
  hotkey_statuses: () => mockState.hotkeys,
  probe_hotkey: ({ combo }) => ({ combo, state: 'registered' }),
  rebind_hotkey: () => mockState.hotkeys,
  start_new_window: () => {
    if (mockState.windows.length >= 5) return reject('max_windows', 'Five Windows are already open');
    const used = new Set(mockState.windows.map((w) => w.id));
    const id = [1, 2, 3, 4, 5].find((i) => !used.has(i))!;
    mockState.windows.push(mockWindow(id));
    emitWindows();
    return undefined;
  },
  start_classic_snip: () => undefined,
  capture_all: () => mockState.windows.length,
  toggle_fullscreen: () => (mockState.windows.some((w) => w.kind === 'fullscreen') ? 'exited' : mockState.windows.length ? 'needs_confirm' : 'entered'),
  set_island_collapsed: ({ collapsed }) => {
    mockState.settings.island.collapsed = collapsed as boolean;
    mockEmitLocal('snipa://settings', mockState.settings);
  },
  list_windows: () => mockState.windows,
  close_window: ({ id }) => {
    mockState.windows = mockState.windows.filter((w) => w.id !== id);
    emitWindows();
  },
  patch_window: ({ id, patch }) => {
    const w = mockState.windows.find((x) => x.id === id);
    if (!w) return reject('not_found', 'Window not found');
    for (const [k, v] of Object.entries(patch as object)) {
      if (k === 'saveDir' && typeof v === 'string') w.saveDir = v.trim() || null;
      else if (v !== null && v !== undefined) (w as unknown as Record<string, unknown>)[k] = v;
    }
    emitWindows();
    return w;
  },
  get_quick_context: ({ windowId }) => mockState.quickContext.get(windowId as number) ?? null,
  get_thread: ({ threadId }) => mockState.threads.get(threadId as number) ?? reject('not_found', 'Thread not found'),
  stop_turn: () => undefined,
  delete_turn: ({ turnId }) => {
    const id = turnId as number;
    for (const t of mockState.threads.values()) {
      const idx = t.turns.findIndex((x) => x.id === id);
      if (idx === -1) continue;
      const target = t.turns[idx];
      const drop = new Set<number>([id]);
      if (target.role === 'user') {
        for (let i = idx + 1; i < t.turns.length; i++) {
          const next = t.turns[i];
          if (next.parentTurnId === id) {
            drop.add(next.id);
          } else if (next.role === 'assistant' && next.parentTurnId == null) {
            drop.add(next.id);
          } else if (next.parentTurnId == null) {
            break;
          }
        }
        for (const x of t.turns) {
          if (x.parentTurnId === id) drop.add(x.id);
        }
      }
      mockState.threads.set(t.id, { ...t, turns: t.turns.filter((x) => !drop.has(x.id)) });
      mockEmitLocal('snipa://thread', { threadId: t.id, windowId: t.windowId });
      mockEmitLocal('snipa://history', null);
      return undefined;
    }
    return reject('not_found', 'Turn not found');
  },
  new_thread: ({ windowId }) => {
    // Like the real backend: the Window moves to a fresh, empty thread.
    const w = mockState.windows.find((x) => x.id === windowId);
    if (!w) return reject('not_found', 'Window not found');
    const id = Date.now();
    mockState.threads.set(id, {
      id, windowId: w.id, title: `Window ${w.id}`, color: w.color, protocol: w.protocol, provider: w.provider, model: w.model,
      createdAt: id, updatedAt: id, turns: [],
    });
    w.threadId = id;
    w.threadTitle = null;
    w.unread = false;
    emitWindows();
    return id;
  },
  rename_thread: ({ threadId, title }) => {
    const clean = String(title ?? '').trim().slice(0, 160);
    if (!clean) return reject('invalid', 'Thread name cannot be empty');
    const id = threadId as number;
    const t = mockState.threads.get(id);
    if (t) t.title = clean;
    const hist = mockState.history.find((h) => h.kind === 'thread' && h.id === id);
    if (hist) hist.title = clean;
    let winId: number | null = null;
    for (const w of mockState.windows) {
      if (w.threadId === id) {
        w.threadTitle = clean;
        winId = w.id;
      }
    }
    if (!t && !hist && winId === null) return reject('not_found', 'Thread not found');
    if (winId !== null) emitWindows();
    mockEmitLocal('snipa://thread', { threadId: id, windowId: winId });
    mockEmitLocal('snipa://history', null);
    return clean;
  },
  take_focus: () => undefined,
  get_panel_state: ({ label }) => mockState.panels.get(label as string) ?? { label, size: 'mid', collapsed: false },
  set_panel_size: ({ label, size }) => {
    const next = { ...(mockState.panels.get(label as string) ?? { label: label as string, collapsed: false }), size } as PanelState;
    mockState.panels.set(label as string, next);
    mockEmitLocal('snipa://panel', next);
  },
  set_panel_collapsed: ({ label, collapsed }) => {
    const next = { ...(mockState.panels.get(label as string) ?? { label: label as string, size: 'mid' }), collapsed } as PanelState;
    mockState.panels.set(label as string, next);
    mockEmitLocal('snipa://panel', next);
  },
  send_to: () => 'Copied to clipboard',
  export_thread: () => 'C:\\Users\\you\\Documents\\Snipa\\thread\\thread.md',
  get_snip: ({ snipId }) => mockState.snips.get(snipId as number) ?? reject('not_found', 'Snip not found'),
  get_toast: () => mockState.toast,
  ocr_snip: () => ({ text: '', lines: [], language: 'en-US' }),
  detect_pii: () => [],
  save_snip_edit: ({ snipId }) => mockState.snips.get(snipId as number),
  export_snip: () => null,
  list_protocols: () => mockState.protocols,
  read_protocol: ({ name }) => mockState.protocolText.get(name as string) ?? '',
  write_protocol: ({ name, content }) => {
    mockState.protocolText.set(name as string, content as string);
    if (!mockState.protocols.some((p) => p.name === name)) mockState.protocols.push({ name: name as string, title: name as string, builtin: false, modifiedAt: Date.now() });
    mockEmitLocal('snipa://protocols', mockState.protocols);
  },
  delete_protocol: ({ name }) => {
    mockState.protocols = mockState.protocols.filter((p) => p.name !== name || p.builtin);
    mockEmitLocal('snipa://protocols', mockState.protocols);
  },
  open_settings: ({ folder }) => {
    if (typeof folder === 'string' && folder.trim()) touchMockFolder(folder.trim());
  },
  list_folders: () => mockState.folders.map((f) => {
    const doc = mockState.folderDocs.get(f.path);
    return doc ? { ...f, hasConfig: doc.exists, config: doc.exists && !doc.error ? doc.config : null, error: doc.error } : f;
  }),
  read_folder_config: ({ path }) => {
    const p = String(path ?? '').trim();
    return mockState.folderDocs.get(p) ?? emptyFolderDoc(p);
  },
  create_folder_config: ({ path }) => {
    const p = String(path ?? '').trim();
    const existing = mockState.folderDocs.get(p);
    if (existing?.exists) {
      if (existing.error) return reject('io', existing.error);
      return existing;
    }
    const doc: FolderConfigDoc = { path: p, exists: true, config: defaultFolderConfig(), body: STARTER_FOLDER_BODY, error: null, modifiedAt: Date.now() };
    mockState.folderDocs.set(p, doc);
    touchMockFolder(p, doc);
    return doc;
  },
  save_folder_config: ({ path, config, body }) => {
    const p = String(path ?? '').trim();
    const text = String(body ?? '');
    if ([...text].length > 8000) return reject('invalid', 'Folder context exceeds 8000 characters.');
    const existing = mockState.folderDocs.get(p);
    if (existing?.exists && existing.error) return reject('io', `Cannot overwrite malformed snipa.md: ${existing.error}`);
    const doc: FolderConfigDoc = { path: p, exists: true, config: config as FolderConfig, body: text, error: null, modifiedAt: Date.now() };
    mockState.folderDocs.set(p, doc);
    touchMockFolder(p, doc);
    return doc;
  },
  forget_folder: ({ path }) => {
    const p = String(path ?? '').trim().toLowerCase();
    mockState.folders = mockState.folders.filter((f) => f.path.toLowerCase() !== p);
  },
  list_history: () => mockState.history,
  delete_history_item: ({ kind, id }) => void (mockState.history = mockState.history.filter((h) => !(h.kind === kind && h.id === id))),
  purge_history: () => {
    const n = mockState.history.length;
    mockState.history = [];
    return n;
  },
  prune_now: () => 0,
  hardware_check: ({ allow }) => {
    const cap = allow
      ? { maxSeconds: 45, maxEdge: 1280, fps: 15, maxPayloadBytes: 15 * 1024 * 1024, hardwareEncoder: true, fromHardware: true, summary: '16 GB RAM, 10 cores, hardware H.264: up to 45 s' }
      : defaultSettings().recording.cap;
    mockState.settings.recording = { ...mockState.settings.recording, permission: allow ? 'allowed' : 'declined', cap };
    return cap;
  },
  get_dialog: () => mockState.dialog,
  mcp_info: () => ({ running: false, port: 47813, url: 'http://127.0.0.1:47813/mcp', token: null, stdioCommand: 'snipa.exe --mcp-stdio' }),
  pick_folder: () => null,
  pick_files: () => [],
  open_folder: () => undefined,
  reveal_file: () => undefined,
  open_harness: () => undefined,
  check_for_update: () => ({ current: '0.1.0-mock', latest: '0.1.0-mock', available: false, installable: false, notes: '', releaseUrl: '', size: 0 }),
  install_update: () => undefined,
  pick_markdown_file: () => null,
  show_tooltip: () => undefined,
  hide_tooltip: () => undefined,
};

export function mockInvoke<T>(cmd: string, args: Record<string, unknown>): Promise<T> {
  mockState.calls.push([cmd, args]);
  const handler = overrides.get(cmd) ?? defaults[cmd];
  try {
    return Promise.resolve(handler ? handler(args) : undefined) as Promise<T>;
  } catch (e) {
    return Promise.reject(e);
  }
}

/**
 * Browser hook for Playwright and manual checks (never present inside Tauri). A page may define
 * `window.__SNIPA_SEED__ = (mock) => { ... }` before the app loads (`page.addInitScript`) to
 * fill `mock.mockState`, and can keep driving the UI afterwards through `window.__SNIPA_MOCK__`
 * (for example `__SNIPA_MOCK__.mockEmitLocal('snipa://stream', {...})`).
 */
const mockApi = { mockState, mockEmitLocal, setMockHandler, resetMock, mockWindow, mockTurn, defaultSettings };
export type MockApi = typeof mockApi;
if (typeof window !== 'undefined' && !('__TAURI_INTERNALS__' in window)) {
  const w = window as unknown as { __SNIPA_MOCK__?: MockApi; __SNIPA_SEED__?: (mock: MockApi) => void };
  w.__SNIPA_MOCK__ = mockApi;
  w.__SNIPA_SEED__?.(mockApi);
}
