# Snipa — Canonical Product Requirements & Architecture Document (`Snipa_PRD_02`)

**Version:** 2.0 (Peer-Reviewed & Builder-Ready)  
**Date:** 2026-12-03  
**Owner:** Chase (Chaz) Cowan  
**Target Platform:** Windows 11 (x64, multi-monitor, mixed-DPI)  
**Distribution:** Public Open-Source Repository (GitHub, BYOK + optional CLI bridge, zero hardcoded secrets)  
**Target Execution Model:** Single full-product sprint engineered by an orchestrator (e.g., Fable 5.2) with parallel worker subagents, contract-driven reviews, and end-to-end verification.

---

## 1. Executive Summary & Product Vision

**Snipa** is an AI-native Windows 11 snipping tool that combines **complete Windows Snipping Tool parity** (instant one-off snips, clipboard copy/paste, markup editor, local OCR) with a novel, non-blocking **Multi-Window AI Live Region** workflow wrapped in the **Stone Islands** visual design system.

### The Core Loop
1. A sleek, floating **Stone Island Control Bar** sits unobtrusively on screen (draggable, collapsible to a Snipa orb, or minimizable to the taskbar).
2. Clicking **`+`** lets the user drag-select up to **5 persistent highlighted "Windows"** on screen (pastel-tinted, customizable color & opacity) — or enter **Full-Screen Highlight Mode**.
3. While Windows are open, the user **works, clicks, scrolls, and types normally** in underlying apps; Windows never block input or steal focus.
4. Moving the cursor inside or near a Window illuminates **Google Slides–style white corner resize handles**, a **top-right `X`** to close/disconnect that Window, and a **right-side Camera button** (with an independent per-Window hotkey hint).
5. Triggering a capture (per-Window hotkey, per-Window camera button, or the Island's **Capture All** button to fire all open Windows in parallel) immediately captures the Window's pixels and streams them straight to a fast vision model with a short editable Markdown protocol.
6. For **5 seconds** after capture, a compact **Quick-Context box** appears in the Window's top-left corner with a countdown ring: ignore it to let the instant capture complete, or click/hotkey into it to abort and re-send with typed context.
7. A **bottom-left spinner** shows real-time generation per Window. When the response arrives, it either **auto-pops** a dynamic, resizable Stone Island **Agent Chat Panel** or lights up a **bottom-right alert badge** to open on demand.
8. Beyond single frames, users can also trigger **length-controlled Window Recordings** (with a dynamic hardware-aware duration cap) that work seamlessly across both video-native and image-only AI models.

---

## 2. System Architecture & Technology Stack

### 2.1 Locked Stack
| Layer | Technology | Rationale |
|---|---|---|
| **App Shell & IPC** | **Tauri 2** (Rust backend + WebView2 frontend) | Low idle RAM (~40–60 MB), tiny installer, native Win32 access in Rust without C++ build friction, modern web UI for rich Markdown chat & Stone Island styling. |
| **Native Windows Layer** | Rust `windows` crate (Win32 + WinRT APIs) | Zero-compromise multi-monitor DPI handling, click-through hollow overlays, DXGI capture without yellow borders, `Windows.Media.Ocr`, and DPAPI Credential Manager. |
| **Frontend UI** | **React 19 + TypeScript + Vite** | Renders the Floating Island Bar, Agent Chat Panels, Classic Markup Editor, Settings Drawer, and History Gallery inside WebView2 windows. |
| **State & Persistence** | Zustand (UI state) + SQLite (`rusqlite`) for History/Threads + `.md` files for Protocols + JSON for non-secret settings | Fast local queries, human-editable protocols, zero cloud dependency. |
| **Secret Storage** | Windows Credential Manager (`CredWriteW` / `CredReadW` via DPAPI) | API keys never touch plaintext disk files or Git. |

### 2.2 Process & Window Architecture
To eliminate the well-known WebView2 transparency and `WS_EX_TRANSPARENT` click-through bugs, Snipa splits rendering cleanly between **Native Win32 Overlay Windows** and **Tauri WebView2 UI Windows**:

```mermaid
flowchart TB
    subgraph RustCore["Rust Backend (Tauri 2 Core)"]
        WM["Window Manager (Up to 5 AI Windows + Fullscreen)"]
        CAP["Capture Engine (DXGI Desktop Duplication + GDI Fallback)"]
        REC["Recording Engine (Timed Capture + Hardware Cap + Keyframer)"]
        HK["Global Hotkey & Proximity Tracker (RegisterHotKey + 60Hz Cursor Poller)"]
        INF["Inference Router (Parallel Async Streams + Abort Tokens)"]
        OCR["Local OCR Engine (Windows.Media.Ocr)"]
        SEC["Credential Vault (Win32 DPAPI)"]
        DB["SQLite Store + Protocol Watcher"]
        MCP["Opt-in Local MCP Server"]
    end

    subgraph Win32Native["Native Win32 Layered Windows (Zero WebView Overhead)"]
        OVL["Classic Snip Freeze Overlay (All Monitors)"]
        FRM["AI Window Frames (1..5): Hollow Click-Through + White Handles + Spinners"]
    end

    subgraph WebViewUI["Tauri WebView2 Windows (Stone Islands React UI)"]
        ISL["Floating Control Island / Collapsed Snipa Orb"]
        QCTX["5s Quick-Context Popover (Top-Left of Active Window)"]
        CHAT["Dynamic Agent Chat Panel(s)"]
        EDIT["Classic Snip Markup Editor"]
        SET["Settings, Protocols & History Modal"]
    end

    HK --> WM
    WM --> FRM
    WM --> QCTX
    ISL --> WM
    ISL --> CAP
    CAP --> INF
    REC --> INF
    INF --> CHAT
    INF --> FRM
    CAP --> EDIT
    OCR --> EDIT
    SEC --> INF
    DB --> CHAT
    DB --> SET
```

### 2.3 Solving Key Win32 Technical Risks (Mandatory Patterns)
1. **Never Appear in Own Captures:** Every Snipa window (native Win32 frames, Floating Island, Quick-Context box, Agent Chat Panels) MUST call `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` at creation. Captures never flicker and never include Snipa's borders or UI.
2. **Click-Through Interior + Interactive Border/Handles/Buttons:**
   - Do **not** apply blanket `WS_EX_TRANSPARENT` to a single solid window (which would make handles and buttons unclickable).
   - **Required Pattern:** Render each AI Window as a **Win32 layered window** (`WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`) whose interior hit-test returns `HTTRANSPARENT` via `WM_NCHITTEST` (or uses a 4-strip hollow `SetWindowRgn` frame + lightweight child/owned hit-target chrome windows for the 4 white corner handles, top-right `X`, right-side Camera pill, bottom-left Spinner, and bottom-right Alert badge).
   - **Result:** Clicks inside the highlighted area pass straight through to underlying apps at 0ms latency, while hovering/clicking the border, corners, `X`, or Camera button responds crisply without stealing keyboard focus (`WS_EX_NOACTIVATE`).
3. **No Yellow Windows Capture Border:** Use **DXGI Desktop Duplication** (`IDXGIOutputDuplication`) as primary capture engine, with **GDI `BitBlt`** fallback for compatibility. Avoid `Windows.Graphics.Capture` for single-frame grabs unless borderless capture (`IsBorderRequired = false`) is verified on the host OS build.
4. **Mixed-DPI Multi-Monitor Correctness:** Declare `PerMonitorV2` DPI awareness in the application manifest. Store all Window coordinates in **physical screen pixels** in Rust, converting to/from logical CSS pixels at the WebView2 boundary using `GetDpiForMonitor`.
5. **Non-Stealing Focus:** All overlays, frames, spinners, and auto-popping Agent Chat Panels MUST use `WS_EX_NOACTIVATE` on show (`ShowWindow(hwnd, SW_SHOWNOACTIVATE)`). Focus is only taken when the user explicitly clicks into a text input (Quick-Context box or Chat reply box).

---

## 3. Visual Design System: Stone Islands

Snipa adopts the **Stone Islands** design language from `hub_chaz` verbatim. Every React/WebView2 surface and native Win32 accent MUST use these exact tokens. No ad-hoc colors, no outer gradients, and no harsh borders between surfaces—hierarchy is achieved through tone steps and `20px` island geometry.

### 3.1 Canonical CSS Tokens (`tokens.css`)
```css
:root {
  color-scheme: dark;

  /* Neutral Scale (Stone Dark — darkest to lightest) */
  --bg-sunken: #101018;          /* Backdrop / recessed wells */
  --bg: #1b1b21;                 /* Primary island & panel surface */
  --bg-raised: #25252a;          /* Cards, elevated controls inside an island */
  --bg-overlay: #302f36;         /* Popovers, menus, tooltips */
  --line: #f0f0f91a;             /* Subtle hairline divider */
  --line-strong: #5e5e64;        /* Emphasized control border */

  /* Typography Ink */
  --text: #f0f0f9;               /* Primary text */
  --text-muted: #ababb3;         /* Secondary labels & hints */
  --text-faint: #8d8d97;         /* Hotkey badges, timestamps */

  /* Interactive Tone Steps */
  --tone-1: color-mix(in oklab, var(--text) 7%, transparent);
  --tone-2: color-mix(in oklab, var(--text) 12%, transparent);

  /* Primary Accent (Powder Blue default; user-selectable in Settings) */
  --accent: #9ccbf2;
  --accent-ink: #0f1f2c;
  --accent-soft: color-mix(in oklab, var(--accent) 14%, transparent);

  /* Semantic Status */
  --ok: #7fc8a0;                 /* Success / connected / ready */
  --warn: #e5b567;               /* Recording / countdown warning */
  --alert: #f08a80;              /* Error / destructive / unread badge */
  --alert-soft: color-mix(in oklab, var(--alert) 14%, transparent);

  /* Typography */
  --font: 'Figtree', -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif;
  --font-mono: ui-monospace, 'Cascadia Mono', Consolas, monospace;
  --text-meta: 12px;
  --text-body: 14px;
  --text-prose: 16px;
  --text-lead: 17px;
  --text-title: 24px;

  /* Radii & Spacing */
  --radius-inner: 4px;
  --radius: 10px;
  --radius-field: 12px;
  --radius-island: 20px;
  --radius-pill: 9999px;
  --control-sm: 28px;
  --control-md: 36px;
  --gutter: 8px;
  --shadow-overlay: 0 12px 32px -8px rgb(0 0 0 / 0.5);

  /* Motion */
  --ease-out: cubic-bezier(0.23, 1, 0.32, 1);
  --ease-in-out: cubic-bezier(0.77, 0, 0.175, 1);
  --ease-drawer: cubic-bezier(0.32, 0.72, 0, 1);
  --duration-press: 100ms;
  --duration-fast: 150ms;
  --duration-reveal: 200ms;
}
```
*Note: Include a Light Theme override (`[data-theme="light"]`) following Windows theme preference if selected in Settings, defaulting to Stone Dark.*

### 3.2 Default Pastel Window Palette
Each of the up to 5 concurrent AI Windows defaults to a distinct soft pastel (customizable in Settings, along with fill opacity `0%–30%` default `8%` and border opacity `40%–100%` default `85%`):
1. **Window 1 — Powder Blue:** `#9ccbf2`
2. **Window 2 — Mint Sage:** `#7fc8a0`
3. **Window 3 — Soft Lavender:** `#c5b3f0`
4. **Window 4 — Warm Peach:** `#f2c19c`
5. **Window 5 — Soft Rose:** `#f0a3b8`

---

## 4. Floating Control Bar ("The Stone Island")

The primary command surface is a sleek, floating, always-on-top **Stone Island Bar** (`--bg: #1b1b21`, `border-radius: var(--radius-island)`, `--shadow-overlay`, `WDA_EXCLUDEFROMCAPTURE`).

### 4.1 Controls (Left to Right)
| Control | Icon / Visual | Behavior |
|---|---|---|
| **Drag Grip** | Subtle 6-dot handle | Drag the Island anywhere across monitors. |
| **New Window (`+`)** | Plus icon (`+`) | Enters drag-select overlay to spawn a new AI Window (disabled with tooltip if 5 Windows are already open). |
| **Classic Snip** | Scissors / Crop-frame icon | Starts a classic one-off snip (no AI in between; auto-copy to clipboard + optional auto-save + editor toast). |
| **Capture All** | Multi-frame camera icon | Captures **all currently open AI Windows simultaneously in parallel**, dispatching independent concurrent AI requests for each Window. Disabled when 0 Windows are open. |
| **Full-Screen Mode** | **Opposing 45° diagonal arrows** (two double-headed diagonal arrows symmetrically crossed/juxtaposed) | Checks if any AI Windows are open:<br>• **If ≥1 Window open:** Opens a Stone Island confirmation dialog: *"Are you sure you want to enter Full Screen? Your current windows will not be saved."* with **`Continue`** and **`No`** buttons.<br>• **On `Continue` (or if 0 Windows open):** Clears existing Windows and highlights the entire active monitor in the user's chosen light pastel color & opacity, enabling full-screen AI captures, Quick-Context, and recording. |
| **Settings** | Gear icon (next to `+` / utility group) | Opens the Stone Island **Settings & Preferences** window (Window colors & opacity, hotkeys, AI providers & keys, Markdown protocols, recording cap & hardware permission, classic save path, automations). |
| **Collapse Island** | Collapse / chevron-in icon | Collapses the entire Island bar into a compact, circular/pill **Snipa Icon Orb** (draggable anywhere on screen). Clicking the Orb reopens the full Island bar at that position. |
| **Minimize (`-`)** | Minus icon | Minimizes Snipa to the **Windows Taskbar / System Tray**. All on-screen overlays/Windows hide cleanly so the desktop is 100% unobstructed and behaves normally. Clicking the taskbar/tray icon restores Snipa. |
| **Close (`X`)** | Close icon | Terminates all active API connections, saves active chat threads to local history, and exits Snipa cleanly. |

### 4.2 Island Resizing & Minimum Clamp
- The user can freely **move** the Island bar and **resize** its width/height (including switching between horizontal and vertical compact orientations if dragged).
- **Hard Minimum Size Clamp:** Resizing MUST clamp strictly before any icons overlap or clip (minimum width/height calculated dynamically from `icon_count * control_size + gaps + padding`).
- Once at minimum size, to clear screen space the user uses **Collapse** (to the Snipa Orb) or **Minimize** (to the Taskbar).

---

## 5. AI Windows (Up to 5 Persistent Live Regions)

Highlighted persistent areas are officially called **Windows** (Window 1 through Window 5).

### 5.1 Creation & Sizing
- Triggered via the Island's **`+`** button or global hotkey (default: `Ctrl+Alt+N`, auto-checked for conflicts on first run).
- Uses the exact same drag-select mechanics as Windows Snipping Tool (dimmed overlay, crosshair, drag rectangle of any size — tiny snippet, mid-screen, or full-screen).
- On mouse release, the dim overlay vanishes and the rectangle becomes a live **Window** with its own independent **API session / conversation thread** and pastel color.
- Maximum **5 concurrent Windows** (`MAX_WINDOWS = 5`).

### 5.2 Visual States & Proximity Chrome
A lightweight Rust cursor tracker (60Hz `GetCursorPos` while ≥1 Window exists) determines whether the pointer is **inside** or **proximal** (within `24px` outside the border) of a Window:

1. **Resting State (Cursor Away):**
   - Clean, minimal `2px` pastel border + subtle translucent pastel tint (`--window-fill-opacity`, default `8%`).
   - No handles, no `X`, no clutter.
   - Interior is **100% click-through** to apps underneath.
2. **Active / Proximity State (Cursor Inside or Within `24px`):**
   - **White Corner Handles ignite** (crisp `8px × 8px` white squares with subtle dark 1px rim — Google Slides–style) at all 4 corners (plus optional edge midpoint grips) for smooth click-and-drag resizing.
   - **Border Drag-to-Move:** Dragging the border frame repositions the Window smoothly across monitors.
   - **Top-Right `X` Button:** Closes the Window, aborts any in-flight API call, tears down its live connection, and saves its chat history to SQLite.
   - **Right-Side Floating Action Pill:** Attached cleanly to the outer right edge of the Window:
     - **Camera Button:** Triggers an immediate single-frame capture for *this* Window.
     - **Subtle Hotkey Hint:** Displays this Window's independent shortcut (e.g., `Ctrl+1` .. `Ctrl+5`, or user-configured free combo) in `--text-faint` monospace.
     - **Record Button (dot icon):** Starts a length-controlled recording of *this* Window (§6).

### 5.3 Triggering Captures
- **Independent Window Capture:** Click the Window's right-side Camera button, press that Window's dedicated hotkey (`Ctrl+1`..`Ctrl+5` or custom), OR enable optional **"Click-Interior-to-Capture" mode** toggle on the Island when doing rapid-fire clicking sessions (when off—the default—interior clicks always pass through to underlying apps).
- **Parallel Capture All:** Clicking the Island's **Capture All** button (or pressing its global hotkey, e.g., `Ctrl+Alt+Space`) captures all open Windows simultaneously (`tokio::join!` / independent spawned tasks) so all 1–5 models stream responses in parallel.
- **No Confirmation Dialog:** Captures dispatch immediately (<100ms from trigger to image encoded & HTTP request sent).

### 5.4 The 5-Second "Quick-Context" Popover (Top-Left Corner)
Immediately when a capture fires on a Window (configurable on/off in Settings, **ON by default**):
1. A compact Stone Island pill-input appears anchored to the **top-left corner** of that Window (`WS_EX_NOACTIVATE` initially so it doesn't hijack typing unless interacted with).
2. It displays a **dynamic 5.0-second circular countdown ring** (`--accent` depleting over 5s).
3. **Animated Hint Text:**
   - **0.0s – 2.5s:** Shows the focus shortcut hint (e.g., `Ctrl+K` — configurable).
   - **2.5s – 5.0s:** Smoothly crossfades to `"Add context..."`.
4. **Path A — Ignored (5s expires):** The box fades out cleanly (`--duration-fast`), and the initial screenshot API request finishes normally with the default Markdown protocol.
5. **Path B — Engaged (Clicked anywhere in box or shortcut pressed within 5s):**
   - The 5s timer **cancels immediately**; the input takes keyboard focus so the user can type their question/context and press `Enter` (or `Esc` to cancel).
   - **Execution Strategy (Configurable in Settings):**
     - **Default — Abort & Re-send (Plan B):** Immediately cancels the in-flight initial request via its `CancellationToken` (preventing wasted tokens or off-target answers), attaches the **exact captured image** from the original trigger + the user's typed context + protocol, and dispatches a fresh streaming call.
     - **Optional — Append to Thread (Plan A):** Lets the initial image analysis continue/finish and immediately queues the user's typed context as the next user message in the same thread.

### 5.5 Real-Time Generation Spinner & Response Delivery
- **Bottom-Left Spinner:** Whenever a Window has an active API request in flight, a crisp animated spinner renders in its **bottom-left corner**. With 5 Windows open, the user immediately sees which Windows are generating vs. idle.
- **Bottom-Right Delivery (User Setting in Preferences):**
  - **Mode 1 — Auto-Popup:** As soon as the first token streams back, that Window's **Agent Chat Panel** automatically opens/updates (without stealing keyboard focus).
  - **Mode 2 — Alert Badge (Unobtrusive):** A glowing Stone Island **Alert Icon** (`--accent` / `--ok` pulse) appears in the **bottom-right corner** of the Window. Clicking it opens that Window's Agent Chat Panel.

### 5.6 Closing Windows & `Esc` Behavior
- **Per-Window `X` Button:** Always closes that specific Window when clicked.
- **`Esc` Key Safety:** Bare `Esc` is **NEVER** intercepted globally (which would break `Esc` in games, editors, and dialogs). Instead:
  - Pressing `Esc` closes the active Window **only when** that Window's chrome, Quick-Context box, or Agent Chat Panel has focus.
  - A **Global Close Hotkey** (default `Shift+Esc` or `Ctrl+Alt+Esc`, rebindable) closes the most recently active Window from anywhere.

---

## 6. Length-Controlled Window Recording (Dynamic Hardware Cap)

Manual single-frame capture is always primary, but Snipa also supports **length-controlled recording** of any open AI Window (or Full-Screen mode).

### 6.1 User Flow
1. User selects a recording duration preset (e.g., `5s`, `10s`, `15s`, custom slider up to the computed cap) in Settings or the Window's compact record popover.
2. User clicks the Window's **Record** button (or presses its record hotkey).
3. The Window border subtly pulses `--warn` (`#e5b567`) and shows a live countdown timer + manual **Stop Early** button.
4. Recording ends automatically when the timer reaches `0` (or immediately on Stop), encodes the clip, and sends it straight to the Window's AI model.

### 6.2 Dynamic Hardware-Aware Cap & Permission Model
To ensure recordings never freeze a laptop or exceed model payload limits:
1. **First-Run / First-Record Permission Prompt:** Snipa asks the user in a clear Stone Island modal:
   > *"Allow Snipa to check your CPU, RAM, and GPU encoder specs to calculate the maximum safe recording length for this PC?"*  
   > **[Allow Hardware Check]** · **[Use Standard Laptop Defaults]**
2. **If Permitted:** Rust (`sysinfo` + DXGI adapter query) computes a tailored ceiling (e.g., up to `45s–60s` on high-RAM systems with hardware H.264/HEVC encoding, capped to keep encoded payloads ≤ 15 MB).
3. **If Declined (Laptop-Safe Default):** Enforces a conservative, guaranteed-smooth cap: **max 15 seconds**, capped to `1280px` longest edge, `10 fps` (or smart keyframe mode), targeting `≤ 5 MB` payload.

### 6.3 Cross-Provider Video Compatibility (Automatic Degradation)
- **Video-Native Models (e.g., Gemini Flash / Flash-Lite):** Receive the compact encoded MP4/WebM clip directly via inline base64 or Files API.
- **Image-Only Models (e.g., Claude Haiku, OpenAI-compatible vision endpoints):** Snipa automatically extracts a **deduplicated keyframe storyboard** (change-detected frames + timestamps, capped at e.g. 6–8 frames) and sends them in a single multi-image turn with a timestamp manifest so Window Recording works seamlessly on *every* provider.

---

## 7. Dynamic Agent Chat Panel

Each AI Window owns a dedicated, persistent **Agent Chat Panel** styled as a floating Stone Island surface (`--bg: #1b1b21`, `border-radius: var(--radius-island)`).

### 7.1 Placement, Sizing & Collapsing
- **Default Placement:** Docked cleanly near the right edge of the monitor holding the Window (or cascading cleanly when multiple Window panels are open).
- **Flexible Sizing:** Presets for **Tiny** (compact status/preview pill), **Mid** (~1/3 screen width), and **Full Screen**, plus **free edge-drag resize** and **undock/drag to any monitor**. Remembers last size & position.
- **Collapse / Minimize:** One-click collapse to a slim edge tab/pill showing the Window's pastel color dot, status, and first line of the latest answer.
- **Optional Opacity Slider:** Adjustable panel opacity in Settings.

### 7.2 Answer Interaction & Thread UX
- **Streaming First:** Tokens stream into the panel immediately with full Markdown rendering, syntax-highlighted code blocks, clickable URLs, and one-click **Copy** buttons (per code block, full answer, and "Copy Short Answer" for the top 1–3 line protocol summary).
- **Per-Capture Answer Toggle:** Every capture card in the thread has an **Eye Icon** to show/hide its answer (plus an optional global *"Start answers hidden"* setting for quiz/study workflows).
- **Conversational Follow-Ups:** Users can type follow-up questions in the panel's input box, switch models mid-thread (e.g., Fast model → Deep/Reasoning model), or trigger another capture from the Window which appends seamlessly into the same thread.
- **Context Window Hygiene (Latency & Cost Guard):** To prevent 15-screenshot sessions from blowing up latency and token cost, the Inference Router uses a **Sliding Vision Window**: sends full-resolution image data for the **latest capture** (plus up to `N=2` recent images, configurable), while retaining the complete text Q&A transcript of all earlier turns. Includes a one-click **"New Thread / Clear Context"** button.

---

## 8. Classic Snipping Tool Mode (Full Parity + Enhancements)

Classic mode must feel **at least as fast as `Win+Shift+S`** with zero AI latency in between.

### 8.1 Capture Parity
- **Modes:** Rectangle, Freeform, Window, Full Screen.
- **Delay Timer:** None, `3s`, `5s`, `10s`.
- **Frozen Multi-Monitor Overlay:** Instant screen freeze across mixed-DPI displays (<100ms).
- **Instant Clipboard & Auto-Save:** Immediately copies captured image to Windows Clipboard; optional auto-save to configurable folder (default `Pictures\Screenshots`).
- **Toast Notification:** Non-intrusive Stone Island thumbnail toast with quick buttons: **Edit**, **Copy Text (OCR)**, **Pin to Screen**, and **Ask AI** (bridges a classic snip straight into an Agent Chat Panel).

### 8.2 Built-In Markup Editor & Local OCR
- **Markup Tools:** Pen, Highlighter, Eraser, Shapes (Arrow, Rect, Ellipse), Ruler, Crop, Undo/Redo.
- **Export:** Save as PNG / JPG / GIF, Copy, Open With.
- **Offline Local OCR (`Windows.Media.Ocr`):** One-click "Copy All Text" and automatic **Quick Redact** (regex + bounding-box blackout for emails, phone numbers, and credit card patterns) — 100% local, zero network calls.
- **Floating Pin:** Pin any classic snip as a borderless, always-on-top reference image.
- **History Gallery:** Local searchable history of both Classic Snips and AI Window Threads, with configurable retention period and one-click purge.

---

## 9. AI Inference Architecture & Providers

### 9.1 Provider Abstraction (Rust Trait)
All inference backends implement a single strict async streaming interface:
```rust
#[async_trait]
pub trait InferenceProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn supports_video(&self) -> bool;
    async fn stream(
        &self,
        req: InferenceRequest,
        cancel: CancellationToken,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamDelta, ProviderError>> + Send>>, ProviderError>;
}
```

### 9.2 Supported Providers (API-First + Optional CLI Bridge)
Model IDs are **user-configurable strings** with sensible fast/smart defaults (never hardcoded to deprecated/non-existent IDs):

| Priority | Provider | Auth Method | Capabilities | Notes |
|---|---|---|---|---|
| **Primary (API-First)** | **Google Gemini API** | API Key (Windows Credential Manager) | Image + **Native Video** + Streaming | Fastest TTFT (~300–700ms on Flash-Lite/Flash tiers); generous free tier in AI Studio. |
| **Primary (API-First)** | **Anthropic Claude API** | API Key (Windows Credential Manager) | Image + Prompt Caching + Streaming | High OCR/code accuracy on Haiku/Sonnet tiers; caches Markdown protocol for lower latency & cost. |
| **Primary (API-First)** | **OpenAI-Compatible / Hermes Agent** | Custom Base URL + API Key (optional for local) | Image + Streaming | Covers Nous Research / Hermes Agent gateways, OpenRouter, OpenAI, and local Ollama / LM Studio out of the box. |
| **Secondary (Optional)** | **CLI Bridge (`claude -p`, `gemini`)** | Local CLI subscription login | Image + Stdout Stream | Unlocked as an opt-in provider for users who want to leverage consumer subscriptions without API keys; UI displays a subtle badge noting CLI cold-start latency (~1.5–4s). |

### 9.3 Image Optimization Pipeline
Before sending a capture over the network:
- Small regions (`≤ 1280px` longest edge) are sent at **native resolution** as optimized PNG/WebP so small fonts, tables, and code stay razor-sharp.
- Large regions (`> 1568px` longest edge) are downscaled smoothly (Lanczos3) to the provider's optimal vision tile limit (configurable) to minimize TTFT and token spend.

### 9.4 Markdown Protocols (`.md` Files)
- Stored as human-editable `.md` files in `%APPDATA%\Snipa\protocols\` with live file watching.
- Users can switch protocols globally or per-Window.
- **Built-in Presets:**
  1. `fast-answer.md` *(Default)*: 1–3 line direct answer first, optional ≤3 bullet "Why", plain Markdown, no preamble, explicit "say what you can't read instead of guessing".
  2. `explain.md`: Clear conceptual breakdown.
  3. `extract-table.md`: Strict Markdown table / CSV extraction.
  4. `fix-error.md`: Root cause + copyable fix command/code.
  5. `translate.md`: Direct natural translation.

---

## 10. Connections, Automations & Hotkeys

### 10.1 Connections & Automations
- **Send-To Targets:** Clipboard (default), Local File, Markdown/Obsidian Vault (append image + answer to a note), Custom Webhook (Discord/Slack/HTTP POST), and Session Markdown Export (full thread + embedded images).
- **Per-Window Presets:** Each Window can bind a specific `[Protocol + Provider/Model + Pastel Color + Send-To Target]`.
- **Opt-In Local MCP Server:** Disabled by default. When toggled on in Settings, exposes a local stdio/SSE MCP server (`list_windows`, `capture_window`, `get_last_snip`) with an explicit user-approval toggle so external agents (Claude Code, Hermes Agent, etc.) can request captures safely.

### 10.2 Conflict-Free Hotkey System
- On first launch, Snipa probes candidate combos via Win32 `RegisterHotKey` and automatically selects **free ("open") bindings**, showing any OS-reserved conflicts (such as `Print Screen` if Windows Snipping Tool holds it) with one-click rebind in Settings.
- **Default Proposed Bindings (All Rebindable):**
  - Classic Snip: `Ctrl+Shift+S` (or `Print Screen` if free)
  - New AI Window (`+`): `Ctrl+Alt+N`
  - Capture All Open Windows: `Ctrl+Alt+Space`
  - Capture Individual Windows 1–5: `Ctrl+Alt+1` through `Ctrl+Alt+5`
  - Focus 5s Quick-Context Box: `Ctrl+K` (active only during the 5s popover window)
  - Toggle Active Agent Panel Collapse: `Ctrl+Alt+H`
  - Close Active Window (Global): `Ctrl+Alt+Esc` (plus focused-only `Esc` and top-right `X`)

---

## 11. Performance, Privacy & Security Targets

### 11.1 Performance Budgets
| Metric | Target | Hard Ceiling |
|---|---|---|
| Classic snip hotkey → frozen overlay visible | `< 80 ms` | `< 120 ms` |
| Window capture trigger → image encoded & dispatched | `< 60 ms` | `< 100 ms` |
| Capture trigger → first streamed AI token (API providers) | `< 1.5 s` | `< 3.0 s` |
| Idle memory footprint (tray-resident, 0 windows) | `< 60 MB` | `< 100 MB` |
| Idle CPU usage (tray-resident) | `< 0.5%` | `< 1.5%` |

### 11.2 Privacy & Security Guarantees
- **Explicit Trigger Only:** Zero background screen polling, zero telemetry, zero silent uploads. Pixels leave the machine *only* when the user triggers a capture or explicitly starts a timed recording.
- **Visible Transmission Indicators:** Every active upload/generation shows the Window's bottom-left spinner.
- **Optional Pre-Send Auto-Redaction:** Uses local `Windows.Media.Ocr` to mask detected emails, phone numbers, and credit cards before API transmission (off by default, toggleable in Settings).
- **Local-Only Mode:** One toggle disables all external network calls (Classic + Local OCR + Local Ollama/LM Studio only).
- **Zero Plaintext Secrets:** All API keys stored strictly in Windows Credential Manager (DPAPI).

---

## 12. Builder Execution Blueprint (Parallel Subagent Workstreams for Fable 5.2)

To enable **Fable 5.2** (or any multi-agent orchestrator) to architect, delegate to independent worker subagents in parallel, review, and ship cleanly in a single sprint, the codebase is partitioned into **6 cleanly bounded modules** with strict IPC/trait boundaries:

### 12.1 Repository Layout
```text
snipa/
├── src-tauri/
│   ├── src/
│   │   ├── main.rs                 # App bootstrap, tray, single-instance guard
│   │   ├── ipc.rs                  # Typed Tauri command & event contracts
│   │   ├── win32/
│   │   │   ├── capture.rs          # Workstream A: DXGI Desktop Duplication + GDI fallback + DPI
│   │   │   ├── overlay.rs          # Workstream B: Native Win32 AI Window frames, hollow click-through, handles, proximity
│   │   │   ├── hotkeys.rs          # Workstream B: RegisterHotKey conflict scanner & dispatcher
│   │   │   └── ocr.rs              # Workstream E: Windows.Media.Ocr + PII regex redactor
│   │   ├── recording/
│   │   │   ├── mod.rs              # Workstream C: Timed recorder, sysinfo hardware cap, MP4/WebM + keyframer
│   │   ├── inference/
│   │   │   ├── mod.rs              # Workstream D: InferenceProvider trait, parallel router, sliding vision window
│   │   │   ├── gemini.rs           # Gemini REST streaming (image + video)
│   │   │   ├── claude.rs           # Anthropic Messages streaming + prompt caching
│   │   │   ├── openai_compat.rs    # Hermes Agent / OpenRouter / Ollama / OpenAI
│   │   │   └── cli_bridge.rs       # Optional claude/gemini CLI subprocess bridge
│   │   ├── storage/
│   │   │   ├── vault.rs            # Workstream D: Windows Credential Manager (DPAPI)
│   │   │   ├── db.rs               # Workstream E: SQLite threads, snips, settings
│   │   │   └── protocols.rs        # Workstream E: .md protocol loader & file watcher
│   │   └── mcp/
│   │       └── server.rs           # Workstream F: Opt-in local MCP server + webhooks/Obsidian export
├── src/                            # React 19 + TypeScript + Vite (Stone Islands UI)
│   ├── theme/tokens.css            # Canonical Stone Islands CSS variables
│   ├── windows/
│   │   ├── IslandBar.tsx           # Workstream F1: Floating Island, Collapse Orb, Full-Screen confirm
│   │   ├── QuickContext.tsx        # Workstream F1: 5s countdown top-left context popover
│   │   ├── AgentChatPanel.tsx      # Workstream F2: Streaming Markdown chat, eye toggles, resize presets
│   │   ├── ClassicEditor.tsx       # Workstream F3: Markup canvas, OCR, redaction, Ask AI bridge
│   │   └── SettingsModal.tsx       # Workstream F3: Colors, hotkeys, providers, recording cap, protocols
└── tests/                          # Rust unit/integration tests + Playwright/Vitest UI tests
```

### 12.2 Independent Parallel Workstreams
| Workstream | Owner Scope | Key Contracts / Deliverables |
|---|---|---|
| **WS-1: Capture & Recording Engine (Rust)** | `win32/capture.rs`, `recording/` | Mixed-DPI DXGI capture (<60ms), `WDA_EXCLUDEFROMCAPTURE` test, timed recorder, hardware-cap permission & estimator, keyframe extractor for image-only models. |
| **WS-2: Native Win32 Window Frames & Hotkeys (Rust)** | `win32/overlay.rs`, `win32/hotkeys.rs` | Up to 5 concurrent pastel frames, hollow click-through interior, 24px proximity detection, Google Slides white corner resize handles, drag-move, top-right `X`, right-side Camera pill, bottom-left Spinner, bottom-right Alert badge, Full-Screen highlight mode, conflict-free `RegisterHotKey`. |
| **WS-3: Inference Router & Vault (Rust)** | `inference/*`, `storage/vault.rs` | `InferenceProvider` trait, Gemini / Claude / OpenAI-Compat (Hermes) / CLI Bridge adapters, parallel Capture-All dispatch, `CancellationToken` abort for 5s Quick-Context Plan B, sliding vision context window, DPAPI key storage. |
| **WS-4: Storage, OCR, Protocols & Automations (Rust)** | `storage/db.rs`, `storage/protocols.rs`, `win32/ocr.rs`, `mcp/server.rs` | SQLite history & thread persistence, `.md` protocol loader + 5 built-in presets, `Windows.Media.Ocr` + PII redaction, Obsidian/Webhook exporters, opt-in local MCP server. |
| **WS-5: Stone Islands Core UI — Island, Quick-Context & Agent Chat (React/TS)** | `theme/tokens.css`, `IslandBar.tsx`, `QuickContext.tsx`, `AgentChatPanel.tsx` | Exact Stone Islands styling, minimum-clamp resizable Island + Snipa Orb collapse + Minimize/Close, Full-Screen confirmation modal, 5s countdown Quick-Context with 2.5s/2.5s hint swap, streaming Markdown chat with per-capture eye toggle, Tiny/Mid/Full/Free resize. |
| **WS-6: Classic Mode Editor, Settings & History (React/TS)** | `ClassicEditor.tsx`, `SettingsModal.tsx`, Toast & History views | Full markup canvas (pen, highlighter, eraser, shapes, ruler, crop, undo/redo), OCR copy/redact UI, Pin-to-screen, Settings (pastel palette, opacity, hotkeys, providers, Context Plan A/B, Response Auto-Popup vs. Alert Badge, recording cap). |

---

## 13. End-to-End Verification & Acceptance Criteria

Before shipping to the public GitHub repository, all automated tests and manual Windows 11 verification checks MUST pass:

### Core Live Window Workflow
- [ ] Floating Stone Island bar renders with exact Stone Islands tokens, drags across monitors, clamps before icons overlap, collapses into draggable Snipa Orb, and minimizes cleanly to Taskbar (restoring normal desktop).
- [ ] Clicking `+` spawns up to 5 independent pastel Windows with customizable color & opacity; attempting a 6th is cleanly prevented.
- [ ] Interior of every Window is 100% click-through to underlying apps; hovering inside or within ~24px illuminates white Google Slides–style corner handles, top-right `X`, and right-side Camera button + hotkey hint.
- [ ] Dragging corner handles resizes smoothly; dragging border repositions; clicking `X` closes the Window, aborts in-flight requests, and saves history.
- [ ] **Capture All** button captures all open Windows simultaneously in parallel; each Window shows its own bottom-left spinner independently.
- [ ] **Full-Screen** icon (crossed 45° arrows) warns *"Are you sure you want to enter Full Screen? Your current windows will not be saved."* when Windows are open; `Continue` replaces them with a full-screen pastel highlight.
- [ ] **5s Quick-Context** popover appears top-left on capture with countdown ring, shows shortcut hint for first 2.5s and `"Add context..."` for last 2.5s, auto-dismisses at 5s if ignored, and aborts + re-sends with context (Plan B default) or appends (Plan A) if engaged.
- [ ] **Response Delivery** respects user preference: either Auto-Popups the Agent Chat Panel (without stealing focus) or lights up the bottom-right Alert Badge to open on click.
- [ ] Snipa frames, Island bar, and Chat Panels **never** appear in captured images (`WDA_EXCLUDEFROMCAPTURE` verified across DXGI & GDI).
- [ ] Bare `Esc` never intercepts globally in other apps; focused `Esc`, global `Ctrl+Alt+Esc`, and `X` all close cleanly.

### Recording, Chat, Classic Parity & Security
- [ ] Length-controlled Window Recording prompts once for hardware-spec permission, computes dynamic cap (or applies 15s laptop-safe default if declined), and works across both Gemini (native video) and Claude/OpenAI-compat (auto keyframe storyboard).
- [ ] Agent Chat Panel streams Markdown + code blocks, supports per-capture show/hide eye toggles, resizes (Tiny / Mid / Full / Free), and enforces sliding image window to keep long sessions fast.
- [ ] Classic Mode matches Windows Snipping Tool (Rect/Freeform/Window/Fullscreen, 0/3/5/10s delay, <100ms freeze overlay, instant clipboard copy, auto-save, markup editor, local `Windows.Media.Ocr` + redaction, Ask AI bridge).
- [ ] API keys are stored exclusively in Windows Credential Manager (DPAPI); zero secrets in config files or repo; public OSS README + LICENSE + build instructions included.

---

## Appendix A — Traceability to Owner's Vision

- **Original Concept (`Snipa PRD v0.1`):** All 28 original requirements (`R1`–`R28`) are preserved and elevated into deterministic architecture.
- **Peer-Review & Owner Refinement Decisions (`Snipa_PRD_02`):**
  1. **Stack Locked:** Tauri 2 + Native Rust Win32 overlay/capture layer + React/WebView2 UI.
  2. **Inference Locked:** API-first (Gemini, Claude, OpenAI-compatible/Hermes Agent) for `<1.5s` TTFT + optional CLI bridge (`claude`/`gemini`) for subscription auth.
  3. **Delivery Model:** Single full-product canonical PRD for parallel multi-agent sprint (Fable 5.2) targeting a public OSS GitHub release.
  4. **UX & Design System:** Stone Islands (`hub_chaz`) Floating Island Bar, Orb collapse, Taskbar minimize, up to 5 concurrent pastel Windows with Google Slides white corner handles, 24px proximity chrome, parallel Capture All, Full-Screen confirmation flow, 5s Quick-Context popover (Plan B default / Plan A option), bottom-left generation spinners, and bottom-right Alert Badge / Auto-Popup delivery.
  5. **Recording:** Manual-first single capture + length-controlled Window Recording with permissioned hardware-spec dynamic cap (and laptop-safe fallback) + automatic video/keyframe provider adaptation.
