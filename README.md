# Snipa

An AI-native snipping tool for Windows 11. Draw up to five persistent regions on your screen,
press a hotkey, and a vision model answers about what is inside them: streamed into a floating
chat panel, with your own API key, without leaving the app you are working in.

Snipa also replaces the classic Snipping Tool: rectangle, freeform, window and full-screen snips
with a markup editor, local OCR, redaction and pinning, and no AI in the path unless you ask.

**[⬇ Download Snipa for Windows (.exe installer)](https://github.com/chco5320/Snipa/releases/latest)**

> Status: `0.1.1`. Built and verified on Windows 11 (x64).

## What it does

**AI Windows.** Press `Ctrl+Alt+N` (or `+` on the bar) and drag a rectangle. It becomes a
*Window*: a thin pastel frame whose interior is fully click-through, so the app underneath keeps
working. Each Window has its own conversation thread, model, protocol and color. Move the pointer
near a Window and its chrome appears: white corner handles to resize, a draggable border, an `X`,
and a pill with a camera button, a record button and the Window's hotkey.

**Capture.** `Ctrl+Alt+1` to `Ctrl+Alt+5` capture one Window; `Ctrl+Alt+Space` captures all of
them in parallel, each with its own request. The capture is sent the moment you press: no
confirmation. A spinner in the Window's bottom-left corner shows which Windows are generating.

**Quick-Context.** For five seconds after a capture, a small box sits at the Window's top-left
corner. Ignore it and the answer arrives as normal. Click it (or press `Ctrl+K`), type a question
and press `Enter`: by default Snipa cancels the request already in flight and re-sends the same
image with your question, so you never pay for an off-target answer. You can instead have the
question queued as a follow-up.

**Chat panels.** Answers stream into a floating panel per Window with Markdown, highlighted code,
copy buttons, an eye toggle to hide each answer (handy for self-quizzing), follow-up questions,
model switching mid-thread, and a new-thread button. Long sessions stay fast: only the most
recent images are re-sent, the text of earlier turns is always kept.

**Recording.** Record a Window for a few seconds and send the clip. Gemini receives the video;
image-only providers receive a de-duplicated storyboard of key frames with timestamps. The
maximum length is computed from your hardware (with your permission) or capped at a laptop-safe
15 seconds.

**Full-Screen mode** turns a whole monitor into one Window.

**Classic snips.** `Ctrl+Shift+S` freezes the screen for a rectangle, freeform, window or
full-screen snip, with an optional 3, 5 or 10 second delay. The result goes to the clipboard at
once, is saved to `Pictures\Screenshots` if you want, and a toast offers Edit, Copy text (OCR),
Pin to screen and Ask AI. The editor has pen, highlighter, eraser, arrow, rectangle, ellipse,
ruler, crop, undo and redo, quick redaction of emails, phone numbers and card numbers, and export
to PNG, JPG or GIF.

**Send-To.** Each answer can go to the clipboard, a local file, an Obsidian vault note, a webhook
(Discord, Slack or plain HTTP), or a full thread export as Markdown with images.

**History.** Threads and snips are kept in a local, searchable history with a retention period
you choose and a one-click purge.

## Providers

Bring your own key. Model ids are plain strings you can change in Settings.

| Provider | Sign-in | Images | Video | Notes |
|---|---|---|---|---|
| Google Gemini | API key | yes | native | Fastest first token; free tier in AI Studio |
| Anthropic Claude | API key | yes | storyboard | Caches the protocol prompt |
| OpenAI-compatible | Base URL, optional key | yes | storyboard | OpenAI, OpenRouter, Hermes gateways, Ollama, LM Studio |
| CLI bridge (`claude`, `gemini`) | Your CLI login | yes | storyboard | Opt-in; slower start (about 1.5 to 4 s) |

Keys live only in Windows Credential Manager (entries named `Snipa/<provider>`). They are never
written to the settings file, the database or the logs.

### Getting started

1. Install Snipa (see [Build](#build)) and launch it. The Stone Island bar appears; Snipa picks
   hotkeys that are free on your machine and tells you if any default was taken.
2. Open **Settings → Providers**, paste a key for Gemini or Claude, or point the
   OpenAI-compatible provider at a server (for a local model: `http://localhost:11434/v1` for
   Ollama), and press **Test**.
3. Press `Ctrl+Alt+N`, drag a region, then press `Ctrl+Alt+1`.

## Hotkeys

All of these are rebindable in Settings. On first launch Snipa checks each one with
`RegisterHotKey` and substitutes a free combination where another app already owns the default.

| Action | Default |
|---|---|
| Classic snip | `Ctrl+Shift+S` |
| New AI Window | `Ctrl+Alt+N` |
| Capture all Windows | `Ctrl+Alt+Space` |
| Capture Window 1 to 5 | `Ctrl+Alt+1` to `Ctrl+Alt+5` |
| Record Window 1 to 5 | `Ctrl+Alt+Shift+1` to `Ctrl+Alt+Shift+5` |
| Focus the Quick-Context box | `Ctrl+K` (registered only while the box is showing) |
| Collapse or expand the active chat panel | `Ctrl+Alt+H` |
| Close the most recent Window | `Ctrl+Alt+Esc` |

Bare `Esc` is never taken from other apps. It closes a Window only when that Window's
Quick-Context box or chat panel has the keyboard.

## Protocols

A protocol is the system prompt for a Window: a Markdown file in `%APPDATA%\Snipa\protocols\`.
Edit them in any editor; Snipa picks up changes as you save. Five are built in: `fast-answer`
(the default: a one to three line answer first), `explain`, `extract-table`, `fix-error` and
`translate`. Choose one globally or per Window.

## Folder Actions

Assign a folder to a Window and add a `snipa.md` file inside it (via the Window's Folder menu →
**Folder Actions**, or **Settings → Folders**). When `snipa.md` is active, captures into that
folder follow its frontmatter flags (`snip`, `text`, `redact`, `ai`) and write at most one new file
per capture (`snip-NNNN.png` for image-only captures, or `snip-NNNN.md` with optional inline image,
recognized text under `## Text`, and AI answer under `## Answer`), skipping the default Window
image copy. The Markdown body of `snipa.md` (up to 8,000 characters) is appended to that Window's
protocol as folder context for AI calls.

## Privacy

* **Explicit trigger only.** Snipa reads the screen when you capture, snip or record, and at no
  other time. There is no background polling and no telemetry.
* **Visible transmission.** Every request in flight shows a spinner on its Window.
* **Snipa never photographs itself.** Every Snipa surface is excluded from capture
  (`WDA_EXCLUDEFROMCAPTURE`), so frames, the bar and panels do not appear in what is sent.
* **Auto-redaction (optional).** Local OCR finds emails, phone numbers and card numbers and
  blacks them out before an image leaves the machine.
* **Local-Only mode.** One switch blocks every external network call. Classic snips, OCR and a
  local OpenAI-compatible server (Ollama, LM Studio) keep working.
* **No plaintext secrets.** Keys, the webhook URL and the MCP token are in Windows Credential
  Manager.

Data stays in `%APPDATA%\Snipa`: `settings.json`, `protocols\`, `snipa.db`, `media\` and `logs\`.
Logs record events and timings, never pixels, prompts, answers or keys.

## MCP server (opt-in)

Off by default. Turn it on in **Settings → Connections** to let a local agent ask for captures:

| Tool | What it returns |
|---|---|
| `list_windows` | The open Windows and their rectangles |
| `capture_window` | A fresh image of one Window (no model call) |
| `get_last_snip` | The most recent classic snip |
| `list_folders` | Known folders and their `snipa.md` status (read-only, no approval) |
| `get_folder_context` | Parsed `snipa.md` frontmatter and body for a folder (read-only, no approval) |

The server listens on loopback only, requires a bearer token, and (unless you turn approval off)
asks you before each capture. For clients that speak stdio, run `snipa.exe --mcp-stdio`: it
bridges to the running app.

## Build

Requirements: Windows 10 1903 or newer (Windows 11 recommended), [Node.js](https://nodejs.org) 20+,
[Rust](https://rustup.rs) stable, and the WebView2 runtime (preinstalled on Windows 11).

### With the MSVC toolchain (the usual setup)

Install the "Desktop development with C++" workload of Visual Studio Build Tools, then:
(`npm run tauri build` checks for Rust first and installs rustup via winget if it is missing.)

```powershell
git clone https://github.com/chco5320/Snipa.git
cd Snipa
npm install
npm run tauri build
```

The installer is written to `src-tauri\target\release\bundle\nsis\`, and the bare executable to
`src-tauri\target\release\snipa.exe`.

### With the GNU toolchain (no Visual Studio, no admin rights)

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
rustup default stable-x86_64-pc-windows-gnu
winget install BrechtSanders.WinLibs.POSIX.UCRT
```

Then, in Git Bash:

```bash
git clone https://github.com/chco5320/Snipa.git && cd Snipa
source scripts/env.sh     # puts cargo and MinGW (gcc, windres) on PATH for this shell
npm install
npm run tauri build
```

### Develop

```bash
npm run tauri dev         # the app, with hot reload for the UI
npm run dev               # the UI alone in a browser, against an in-memory mock backend
```

## Test

```bash
npm run typecheck
npm test                                  # Vitest: UI components against the mock backend
npm run test:e2e                          # Playwright: the UI views in a browser
cd src-tauri && cargo test                # Rust unit and integration tests
npm run test:app -- src-tauri/target/release/snipa.exe   # the real app, end to end
```

Some Rust tests and the whole end-to-end run drive the real desktop: they create windows, move
the pointer and capture the screen, so leave the machine alone while they run. The end-to-end
runner starts Snipa with a temporary data folder and a local mock model server; it needs no API
key and touches none of your settings or saved keys.

## Architecture

Tauri 2: a Rust backend that owns every native Windows concern (capture, overlay frames, hotkeys,
recording, inference, storage) and a React 19 UI in WebView2 windows.

## License & Attribution

Copyright (C) 2026 **Chase Cowan**.

Snipa is licensed under the **[PolyForm Noncommercial License 1.0.0](LICENSE)**. It is
source-available, not OSI open source: you may use, copy, modify, and share it for noncommercial
purposes, but commercial use requires a separate written license from Chase Cowan. Keep the
[`LICENSE`](LICENSE) and [`NOTICE`](NOTICE) files with any copy you share.
