# Snipa architecture

Snipa is a Tauri 2 app: a Rust backend that owns every native Windows concern, and a React 19 UI
rendered in WebView2 windows. The product spec is [`Snipa_PRD_02.md`](../Snipa_PRD_02.md); this
file is the map of how the code delivers it and the contracts between its parts.

## Two kinds of windows

| Kind | What | Why |
|---|---|---|
| Native Win32 layered windows (`win32/overlay.rs`) | The drag-select / freeze overlay; each AI Window's tint, border, grab band, corner handles, `X`, action pill, spinner, alert badge | Click-through interiors, no focus stealing, no WebView cost, exact physical-pixel placement |
| Tauri WebView2 windows (`src/windows/*.tsx`) | Island bar, Quick-Context box, Agent Chat Panels, Classic editor, Settings / History, snip toast, pinned snips, dialogs | Rich text, Markdown, forms |

Every Snipa window, native or WebView, is excluded from capture with
`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`, is shown without activating
(`WS_EX_NOACTIVATE` / `SW_SHOWNOACTIVATE`), and takes keyboard focus only when the user clicks
into a text input or presses the Quick-Context hotkey.

### WebView window labels and routes

One Vite bundle serves all windows; `src/main.tsx` picks the view from the query string.

| Label | URL | View |
|---|---|---|
| `island` | `index.html?view=island` | `IslandBar` (bar, collapsed orb) |
| `qc-<id>` | `?view=quick-context&id=<id>` | `QuickContext` for Window `<id>` (created hidden when the Window is created) |
| `chat-<id>` | `?view=chat&id=<id>&label=chat-<id>` | `AgentChatPanel` for live Window `<id>` |
| `chat-t<threadId>` | `?view=chat&thread=<threadId>&label=chat-t<threadId>` | `AgentChatPanel` for a saved thread opened from History or Ask AI |
| `dialog` | `?view=dialog` | `DialogWindow` (Full-Screen confirm, hardware permission, MCP approval) |
| `editor-<snipId>` | `?view=editor&id=<snipId>` | `ClassicEditor` |
| `settings` | `?view=settings&tab=<tab>` | `SettingsModal` (tabs include `history` and `protocols`) |
| `toast` | `?view=toast` | `SnipToast` |
| `pin-<snipId>` | `?view=pin&id=<snipId>&label=pin-<snipId>` | `PinWindow` |

## Backend modules

```
src-tauri/src/
  main.rs            entry point (also `--mcp-stdio`)
  lib.rs             module tree
  ipc.rs             every type that crosses a boundary (+ event names); ts-rs exports them
  imaging.rs         Frame (BGRA), crop / mask / resize / encode / decode         WS-1
  win32/capture.rs   DXGI Desktop Duplication + GDI fallback, monitors, DPI        WS-1
  recording/mod.rs   timed recorder, hardware cap, MP4 (Media Foundation), keyframes WS-1
  win32/overlay.rs   selection overlay + AI Window frames + proximity chrome      WS-2
  win32/hotkeys.rs   RegisterHotKey conflict scanner + dispatcher                 WS-2
  inference/*        InferenceProvider trait, Gemini / Claude / OpenAI-compat / CLI, router WS-3
  storage/vault.rs   Windows Credential Manager                                   WS-3
  storage/db.rs      SQLite threads, turns, snips, history                        WS-4
  storage/protocols.rs  .md protocols + watcher + 5 presets                       WS-4
  win32/ocr.rs       Windows.Media.Ocr + PII finder                               WS-4
  mcp/server.rs      opt-in local MCP server + stdio bridge                       WS-4
  mcp/export.rs      Send-To: file, Obsidian, webhook, thread Markdown            WS-4
  storage/paths.rs, storage/settings.rs   data root, settings JSON                (orchestrator)
  app/*              Tauri glue: state, session manager, webview windows, commands (orchestrator)
```

Only `app/` depends on Tauri. Every other module is plain Rust with a callback or trait at its
edge, so it is unit-testable without a webview.

## The core loop

```
trigger (hotkey | camera click | Capture All | interior click)
  └─ app::sessions::capture(window)
       1. CaptureEngine::capture_rect(window.rect)            < 60 ms budget with step 2
       2. imaging::optimize_for_upload(frame)  (+ optional ocr::redact_frame)
       3. db: add Capture turn (PNG saved to media/captures) + pending Answer turn
       4. Router::provider(..).stream(request, cancel_token)   one tokio task per Window
       5. overlay: spinner on;  Quick-Context `Show` event + focus hotkey registered
  stream deltas → db turn text + `snipa://stream` events → chat panel
  first delta   → delivery: auto-popup the panel (no focus) | alert badge on the frame
  end           → spinner off; Send-To target; `snipa://thread`
Quick-Context engaged within the countdown:
  Plan B (default): cancel token → same image + typed context → fresh stream
  Plan A: let the first answer finish, then send the context as the next user turn
```

Capture All runs step 1 to 5 for every open Window as independent spawned tasks.

## Frontend

```
src/
  theme/tokens.css   the only token file (Stone Islands, verbatim from the PRD)
  theme/base.css     shared element styles (.island .btn .icon-btn .field .switch .segmented ...)
  ui/kit.tsx         IconButton, Button, Tip, Switch, Segmented, Slider, Kbd, Spinner
  lib/ipc.ts         `api.*` commands, `on(event)` subscriptions, `mediaUrl`, `viewParams`
  lib/mock.ts        in-memory backend used outside Tauri (tests, browser)
  lib/bindings/      generated from ipc.rs: do not edit by hand
  lib/types.ts       re-exports the bindings
  windows/*.tsx      one file (plus an optional same-named folder) per view
```

Rules for UI code:

* Colours, sizes, radii, fonts and motion come from tokens. No hex values, no `px` font sizes
  outside `tokens.css` (the pastel Window colours arrive as data and are applied inline).
* Buttons are pills; the filled (accent) style appears at most once per screen. Icon buttons carry
  their words in the tooltip and accessible name. Labels are sentence case with no hyphens or
  dashes in text the user reads.
* Hierarchy comes from tone steps (`--bg`, `--bg-raised`, `--tone-1`, `--tone-2`), not borders.
  `--shadow-overlay` is for menus, popovers and tooltips only.
* Focus is always visible (2 px `--accent` outline). Hover styles sit under
  `@media (hover: hover) and (pointer: fine)`. Respect `prefers-reduced-motion`.
* Windows are transparent and undecorated: a view paints one `.island` surface and makes its
  drag region with `data-tauri-drag-region`.
* Components talk to the backend only through `api` and `on` from `lib/ipc.ts`.

## Data on disk

| What | Where |
|---|---|
| Settings (no secrets) | `%APPDATA%\Snipa\settings.json` |
| Protocols | `%APPDATA%\Snipa\protocols\*.md` |
| History database | `%APPDATA%\Snipa\snipa.db` |
| Captures, snips, clips | `%APPDATA%\Snipa\media\{captures,snips,clips}` |
| API keys, webhook URL, MCP token | Windows Credential Manager, `Snipa/<name>` |

`SNIPA_DATA_DIR` moves the data root (tests and end-to-end runs use a temp folder).

## Environment switches (development only)

| Variable | Effect |
|---|---|
| `SNIPA_DATA_DIR` | Data root override |
| `SNIPA_ALLOW_CAPTURE=1` | Skip `WDA_EXCLUDEFROMCAPTURE` so Snipa's own UI can be screenshotted for visual checks |
| `SNIPA_E2E=1` | Start the loopback end-to-end control endpoint used by `tests/e2e` |

## Building and testing

```bash
source scripts/env.sh          # Git Bash: puts cargo + MinGW on PATH (see README for MSVC)
npm install
npm run tauri dev              # run the app
npm test                       # Vitest UI tests
cd src-tauri && cargo test     # Rust unit + integration tests (some drive the real desktop)
cargo test export_bindings     # regenerate src/lib/bindings from ipc.rs
```
