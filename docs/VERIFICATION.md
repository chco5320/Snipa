# Verification

What was tested for Snipa `0.1.0`, how, and what could not be tested. Last full pass:
4 December 2026, on the release build produced by `npm run tauri build`.

## Test machine

Windows 11 Home (build 26300), one display at 1920 × 1200 and 125% scaling, 16 GB RAM, 12 logical
cores, Intel integrated graphics with hardware video encoding. GNU Rust toolchain. No provider
API keys on the machine: every model call in these results went to the local mock server in
`tests/e2e/mock-llm.mjs`, which speaks the Gemini, Claude and OpenAI wire formats.

## Results

| Suite | Command | Result |
|---|---|---|
| TypeScript | `npm run typecheck` | clean |
| UI components (Vitest) | `npm test` | 280 passed |
| UI views in a browser (Playwright) | `npm run test:e2e` | 84 + 43 passed |
| Rust unit tests | `cargo test --lib` | 311 passed, 2 ignored |
| Rust integration tests | `cargo test` | 61 passed, 6 ignored (see below) |
| Lint | `cargo clippy --all-targets` | no warnings |
| Acceptance run against the real app | `npm run test:app -- <snipa.exe>` | 136 passed, 0 failed (three consecutive clean runs) |

Integration tests by file: capture 8, recording 2, hotkeys 6, overlay 10, CLI bridge 4,
providers 13, key vault 5, MCP 13. The six ignored tests are a capture benchmark, four overlay
tests that need a person at the mouse, and one that makes a real request through the Claude CLI.
The two ignored unit tests are OCR benchmarks.

The acceptance run starts the release executable with a temporary data folder, drives it with
real pointer and keyboard input, and reads window state back through a loopback endpoint that
exists only when `SNIPA_E2E=1`. It never touches your settings or saved keys.

## Performance (PRD §11.1)

Ranges are across the acceptance runs on the test machine.

| Metric | Target | Ceiling | Measured |
|---|---|---|---|
| Classic snip → frozen overlay visible | 80 ms | 120 ms | 6 to 10 ms |
| Capture trigger → image encoded | | | 1.7 to 2.7 ms (DXGI) |
| Capture trigger → request dispatched | 60 ms | 100 ms | 8 to 21 ms |
| Capture trigger → request arrives at the server | | | 14 to 31 ms, timed outside the app |
| Capture trigger → first streamed token | 1.5 s | 3.0 s | 147 to 166 ms against the mock, which waits 120 ms before answering. **Not measured against a live provider.** |
| Idle memory, tray only | 60 MB | 100 MB | 35 to 44 MB private, 6 to 7 MB working set, one process |
| Idle CPU, tray only | 0.5% | 1.5% | 0.000% over 21 s |

Idle is reached by destroying every WebView when Snipa is minimized with no Window open; the
hotkeys keep working from the tray.

## Acceptance criteria (PRD §13)

"Run" means the acceptance run; "UI" means the Vitest and Playwright suites.

### Core live Window workflow

| Criterion | Status | Evidence |
|---|---|---|
| Stone Island bar: tokens, drag, clamp, orb, minimize | Verified, one gap | Run: bar is topmost, never takes focus, drags by its grip, remembers its position, wraps icons into rows when squeezed and refuses to go below its minimum, collapses to the orb and back, minimizes and restores. UI: tokens and controls. Gap: dragging across monitors is unit-tested only. |
| `+` opens up to five Windows, a sixth is prevented, colour and opacity | Verified | Run: five Windows in slots 1 to 5 with the default palette and separate threads, the sixth refused. UI: colour and opacity controls. |
| Interior click-through, chrome within 24 px | Verified | Run: interior passes clicks through, chrome lights inside and within 24 px, turns off beyond. Screenshots reviewed for the handles, `X` and pill. |
| Corner resize, border move, `X` closes, aborts and saves | Verified | Run: real pointer drags on a handle and on the border, a real click on `X`; the in-flight request is aborted, the thread stays in history. |
| Capture All in parallel with independent spinners | Verified | Run: five requests in flight at once, each Window generating on its own. |
| Full-Screen warning and replacement | Verified | Run: the warning uses the PRD wording when Windows are open; No keeps them; Continue replaces them with one full-screen Window, and adding another is refused while it is active. |
| 5 s Quick-Context: hint, countdown, Plan B, Plan A | Verified | Run: appears top-left without taking focus, dismisses itself at 5 s, a real click gives it the keyboard, Plan B aborts and re-sends the identical image with the typed context, Plan A appends after the first answer. UI: the hint for 2.5 s then "Add context...", countdown ring. |
| Response delivery: auto popup or alert badge | Verified | Run: the panel opens without taking the foreground; in badge mode the badge lights and a real click opens the panel and clears it. |
| Snipa never appears in captures (DXGI and GDI) | Verified | Run: frames, bar and panels on screen, both backends captured, pixel difference 0.000 of 255 against a capture without them. Every Snipa window carries `WDA_EXCLUDEFROMCAPTURE`. |
| Bare `Esc` never global; focused `Esc`, `Ctrl+Alt+Esc`, `X` | Verified | Run: `Esc` is not a registered hotkey; it closes a Window only from a focused Quick-Context box or chat panel; the global hotkey and `X` close. |

### Recording, chat, classic parity and security

| Criterion | Status | Evidence |
|---|---|---|
| Recording: one hardware prompt, dynamic cap or 15 s, video or storyboard | Verified with the mock | Run: the first recording asks in the PRD wording, declining applies 15 s and it does not ask again; a clip is recorded with a countdown and kept with the thread. Integration tests: Gemini receives the video, Claude and OpenAI-compatible receive a de-duplicated storyboard. The cap on the test machine is 45 s at 15 fps. |
| Chat panel: Markdown, code, eye toggle, sizes, sliding image window | Verified | UI: Markdown, highlighted code, copy, eye toggles, Tiny, Mid, Full and free resize. Run: streaming, typed follow-ups, the latest capture plus two recent images re-sent, all earlier text kept. |
| Classic mode parity | Verified | Run: rectangle, freeform, window and full-screen snips, a 3 s delay, overlay in under 10 ms, auto-save, the toast, the editor (pen stroke and `Ctrl+S`), local OCR, Ask AI. Clipboard copy checked separately: a 320 × 220 snip was read back from the clipboard at that size. UI: 5 s and 10 s delays, all editor tools, redaction, export formats. |
| Keys only in Credential Manager, no secrets in files, README, LICENSE, build steps | Verified | Run: a saved API key appears in Credential Manager and in none of `settings.json`, the database or the logs; the settings file has no key, token or secret fields. Integration tests: the vault round trip for keys, the webhook URL and the MCP token. Tracked files scanned for key patterns: none. README, MIT LICENSE and build instructions are in the repository. |

### Also verified beyond the checklist

* Providers: the Gemini, Claude and OpenAI-compatible request formats, switching provider between
  captures and Claude prompt caching, against the mock.
* Local-Only mode blocks cloud providers and webhooks and still allows a local server.
* Auto-redaction: emails, phone numbers and card numbers on a real window are blacked out in the
  image that is sent and in the copy kept in history (both read back with OCR).
* Send-To: file, Obsidian note, webhook, full thread export, and the automatic preset.
* MCP server: off by default, loopback only, token required, asks before each capture, the three
  tools, the 2026-07-28 revision plus the older handshake revisions and the stdio bridge.
* Hotkeys: conflict detection and substitution, rebinding, `Ctrl+K` registered only while the
  Quick-Context box is showing.
* A second launch brings back the running instance instead of starting another.
* Dialogs give the keyboard back to the app that had it.
* The installer (5.9 MB, NSIS) installs per-user without admin rights, adds a Start Menu entry
  and an uninstaller, and the installed copy starts with a fresh data folder, the five built-in
  protocols and hotkeys substituted where another app held the default.

## Not verified

These could not be tested here. Treat them as open until someone checks them.

1. **Live providers.** No real request was ever sent to Gemini, Claude or OpenAI. Request
   formats follow each vendor's documentation and pass against the mock, but the first-token
   time, error messages and rate-limit handling with real accounts are untested.
2. **More than one display.** Mixed scaling, rotated displays and dragging between monitors are
   covered by unit tests on the coordinate maths only.
3. **CLI bridges.** Both bridges are tested against stand-in scripts. The live Claude CLI test
   was left off because it spends a real request, and the Gemini CLI was not installed.
4. **MCP with third-party clients.** Tested with the project's own HTTP and stdio clients only.
5. **Code signing and upgrades.** The installer is not signed, so Windows SmartScreen will warn
   when it is downloaded. Installing over an older version and uninstalling were not tested.
6. **Windows 10** and ARM64 were not tested.

## Known limitations

* **Redaction depends on OCR.** Windows OCR sometimes drops a line made of repeated digits (the
  test card `4111 1111 1111 1111` was missed; `4012 8888 8888 1881` was caught), and personal
  data that wraps across two lines is not matched. Redaction lowers the risk; it is not a
  guarantee.
* **Redaction is not retroactive.** Images captured before you switch it on are re-sent as they
  were while they remain among the three most recent images of that thread. Start a new thread
  after switching it on.
* **Elevated apps.** When an app running as administrator has the foreground, Windows blocks
  Snipa from taking the keyboard for the Quick-Context box, and the global hotkeys may not fire.
* **First capture after a display change** occasionally uses the slower GDI path for about two
  seconds while desktop duplication restarts. The image is correct; it takes a few milliseconds
  longer.
* **Animation cost.** Five Windows all animating their chrome at once use about 7% of one core.
  At rest the frames cost nothing.
* **Dragging the bar.** The move begins a few milliseconds after the press, so a very fast flick
  can leave the bar a few pixels behind the pointer.
* **Desktop tests need the display on** and nobody at the mouse. Synthetic hotkey tests can fail
  on a heavily loaded machine; rerun them before treating a failure as real.
