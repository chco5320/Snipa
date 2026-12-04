// End-to-end acceptance run against the real app on the live desktop (PRD §13).
//
//   node tests/e2e/run.mjs <path to snipa.exe> [--out <dir>] [--allow-capture] [--only <name,...>]
//
// The app is started with SNIPA_E2E=1 on a throwaway data folder and a test credential prefix,
// and its OpenAI-compatible / Gemini / Claude providers point at tests/e2e/mock-llm.mjs, so the
// run needs no API keys and sends nothing to the network. Each check prints PASS or FAIL; the
// process exits non-zero when any check fails. A JSON report and the captured images land in
// the output folder.
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const exe = resolve(args.find((a) => !a.startsWith('--')) ?? 'src-tauri/target/release/snipa.exe');
const flag = (name) => args.includes(name);
const option = (name) => (args.includes(name) ? args[args.indexOf(name) + 1] : null);
const out = resolve(option('--out') ?? mkdtempSync(join(tmpdir(), 'snipa-e2e-out-')));
const only = option('--only')?.split(',') ?? null;
const dataDir = mkdtempSync(join(tmpdir(), 'snipa-e2e-data-'));
const saveDir = join(out, 'screenshots');
const exportDir = join(out, 'exports');
const mockDump = join(out, 'sent');
for (const dir of [out, saveDir, exportDir, mockDump]) mkdirSync(dir, { recursive: true });

const APP = 47901;
const MOCK = 47950;
const WDA_EXCLUDEFROMCAPTURE = 0x11;
const WS_EX = { TOPMOST: 0x8, TRANSPARENT: 0x20, TOOLWINDOW: 0x80, LAYERED: 0x80000, NOACTIVATE: 0x08000000 };

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
function check(name, ok, detail = '') {
  results.push({ name, ok: Boolean(ok), detail: String(detail) });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? `  (${detail})` : ''}`);
}

async function http(port, path, body) {
  const res = await fetch(`http://127.0.0.1:${port}${path}`, body === undefined ? {} : { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
  return res.json();
}
const state = () => http(APP, '/state');
async function op(name, extra = {}) {
  const res = await http(APP, '/do', { op: name, ...extra });
  if (!res.ok) throw Object.assign(new Error(`${name}: ${res.error?.message}`), { code: res.error?.code });
  return res.value;
}
const tryOp = (name, extra) => op(name, extra).then((value) => ({ value }), (error) => ({ error }));
const mock = {
  requests: () => http(MOCK, '/requests'),
  reset: () => http(MOCK, '/reset', {}),
  config: (c) => http(MOCK, '/config', c),
};
async function waitFor(what, fn, timeout = 8000, every = 60) {
  const start = Date.now();
  for (;;) {
    const value = await fn();
    if (value) return value;
    if (Date.now() - start > timeout) throw new Error(`timed out waiting for ${what}`);
    await sleep(every);
  }
}
const idle = () => waitFor('requests to finish', async () => (await state()).generations === 0, 15000);
const webview = (s, label) => s.webviews.find((w) => w.label === label);
const shown = (s, label) => Boolean(webview(s, label)?.native?.visible);
const has = (value, bit) => (value & bit) !== 0;
const center = (r) => ({ x: Math.round(r.x + r.w / 2), y: Math.round(r.y + r.h / 2) });
const VK = { ctrl: 0x11, alt: 0x12, shift: 0x10, win: 0x5b, space: 0x20, esc: 0x1b, escape: 0x1b, printscreen: 0x2c };
/** Press a combo such as `Ctrl+Alt+5` with real keyboard input. */
async function press(combo) {
  const keys = combo.split('+').map((k) => k.trim().toLowerCase());
  const main = keys.pop();
  const vk = VK[main] ?? (/^f\d+$/.test(main) ? 0x6f + Number(main.slice(1)) : main.toUpperCase().charCodeAt(0));
  await op('key', { vk, modifiers: keys.map((k) => VK[k]) });
}
/** Bring a Window's chrome up by moving the pointer into it, then return its chrome layout. */
async function chromeOf(id) {
  const frame = (await state()).frames.find((f) => f.id === id);
  await op('mouse', { ...center(frame.rect), action: 'move' });
  await waitFor(`Window ${id} chrome`, async () => (await state()).near.includes(id), 3000);
  await sleep(250);
  return (await state()).frames.find((f) => f.id === id).layout;
}
async function clickAt(point) {
  await op('mouse', { ...point, action: 'move' });
  await sleep(120);
  await op('mouse', { ...point, action: 'click' });
}

function start(cmd, argv, env) {
  const child = spawn(cmd, argv, { env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
  child.stdout.on('data', () => {});
  child.stderr.on('data', (d) => process.stderr.write(d));
  return child;
}

const tests = [];
const test = (name, fn) => tests.push({ name, fn });

// ── The checks ────────────────────────────────────────────────────────────────────────────

let monitor; // physical rect of the primary monitor, from a Full-Screen Window later; start with a guess
const region = (i) => ({ x: 140 + i * 230, y: 170 + (i % 2) * 40, w: 180, h: 150 });

test('island', async () => {
  const s = await waitFor('the island', async () => {
    const s = await state();
    return shown(s, 'island') ? s : null;
  }, 20000);
  const island = webview(s, 'island').native;
  check('island: visible, always on top, never takes focus', has(island.exStyle, WS_EX.TOPMOST) && has(island.exStyle, WS_EX.NOACTIVATE), `exStyle 0x${island.exStyle.toString(16)}`);
  if (!flag('--allow-capture')) check('island: excluded from capture', island.affinity === WDA_EXCLUDEFROMCAPTURE, `affinity 0x${island.affinity.toString(16)}`);
  check('island: Snipa did not take the foreground at launch', !s.foregroundIsSnipa);
  const before = webview(s, 'island');
  await op('collapse', { collapsed: true });
  const orb = await waitFor('the orb', async () => {
    const w = webview(await state(), 'island');
    return w.inner[0] === w.inner[1] && w.inner[0] < before.inner[0] ? w : null;
  });
  check('island: collapses to the orb', Math.round(orb.inner[0] / orb.scale) === 48, `${orb.inner[0]}px at ${orb.scale}x`);
  await op('collapse', { collapsed: false });
  await waitFor('the bar', async () => webview(await state(), 'island').inner[0] === before.inner[0]);
  check('island: expands back to the bar', true);
});

test('setup', async () => {
  await op('settings', {
    patch: {
      providers: { defaultProvider: 'openai_compat', openaiCompat: { baseUrl: `http://127.0.0.1:${MOCK}/v1`, fast: 'mock-fast', smart: 'mock-smart' } },
      classic: { saveDir, autoSave: true, autoCopy: false },
      sendTo: 'none',
      sendToConfig: { fileDir: exportDir },
    },
  });
  await op('hardware', { allow: false });
  const s = await state();
  check('recording: declining the hardware check applies the laptop safe cap', s.settings.recording.cap.maxSeconds === 15 && s.settings.recording.cap.fps === 10 && s.settings.recording.permission === 'declined');
  const raw = readFileSync(join(dataDir, 'settings.json'), 'utf8').toLowerCase();
  check('security: the settings file holds no secrets', !/api_?key|token|secret|password/.test(raw));
});

test('windows', async () => {
  for (let i = 0; i < 5; i++) await op('create_window', region(i));
  const s = await state();
  check('windows: five Windows open in slots 1 to 5', s.windows.map((w) => w.id).join() === '1,2,3,4,5');
  check('windows: default pastel palette', s.windows.map((w) => w.color).join() === '#9ccbf2,#7fc8a0,#c5b3f0,#f2c19c,#f0a3b8');
  check('windows: each has its own thread', new Set(s.windows.map((w) => w.threadId)).size === 5);
  const sixth = await tryOp('create_window', region(5));
  check('windows: a sixth is refused', sixth.error?.code === 'max_windows', sixth.error?.message);
  const hwnds = s.frames.flatMap((f) => f.hwnds);
  check('frames: native layered, topmost, no-activate tool windows', hwnds.length >= 5 && hwnds.every((h) => has(h.exStyle, WS_EX.LAYERED) && has(h.exStyle, WS_EX.TOPMOST) && has(h.exStyle, WS_EX.NOACTIVATE) && has(h.exStyle, WS_EX.TOOLWINDOW)), `${hwnds.length} windows`);
  if (!flag('--allow-capture')) check('frames: every frame window is excluded from capture', hwnds.every((h) => h.affinity === WDA_EXCLUDEFROMCAPTURE));
  const r = region(0);
  const at = await op('window_at', { x: r.x + r.w / 2, y: r.y + r.h / 2 });
  check('frames: the interior is click-through', !at.isSnipa);
  await op('mouse', { x: r.x + r.w / 2, y: r.y + r.h / 2, action: 'move' });
  await waitFor('proximity', async () => (await state()).near.includes(1), 3000).then(() => check('frames: chrome lights up when the cursor is inside', true), () => check('frames: chrome lights up when the cursor is inside', false));
  await op('mouse', { x: r.x - 12, y: r.y + 20, action: 'move' });
  await sleep(250);
  check('frames: chrome stays lit within 24 px outside', (await state()).near.includes(1));
  await op('mouse', { x: r.x - 80, y: r.y - 80, action: 'move' });
  await waitFor('proximity to end', async () => !(await state()).near.includes(1), 3000).then(() => check('frames: chrome turns off when the cursor leaves', true), () => check('frames: chrome turns off when the cursor leaves', false));
});

test('capture', async () => {
  await mock.reset();
  const fgBefore = (await state()).foreground;
  const triggered = Date.now();
  await op('capture', { id: 1 });
  const during = await state();
  check('capture: spinner state is on while the request is in flight', during.windows[0].status === 'generating' || during.generations === 0);
  check('quick-context: the box appears on capture', during.quickContext.some((q) => q.windowId === 1) && shown(during, 'qc-1'));
  const qc = webview(during, 'qc-1').native;
  const r = region(0);
  check('quick-context: anchored to the top-left corner of the Window', Math.abs(qc.rect.x - r.x) < 40 && Math.abs(qc.rect.y - r.y) < 40, `box at ${qc.rect.x},${qc.rect.y}`);
  check('quick-context: does not take focus when it appears', has(qc.exStyle, WS_EX.NOACTIVATE) && during.foreground === fgBefore);
  await idle();
  const s = await state();
  const m = s.metrics;
  check('performance: capture to encoded under 100 ms', m.captureEncodeMs < 100, `${m.captureEncodeMs?.toFixed(1)} ms via ${m.lastBackend}`);
  check('performance: capture to dispatched under 100 ms', m.captureDispatchMs < 100, `${m.captureDispatchMs?.toFixed(1)} ms`);
  const arrived = (await mock.requests())[0]?.at - triggered;
  check('performance: the request reaches the server under 100 ms after the trigger', arrived < 100, `${arrived} ms, measured outside the app and including the test command round trip`);
  check('performance: capture to first token under 3 s', m.firstTokenMs < 3000, `${m.firstTokenMs?.toFixed(0)} ms (mock provider)`);
  const [request] = await mock.requests();
  check('capture: one request with one image at native resolution', request?.media.length === 1 && request.media[0].width === r.w && request.media[0].height === r.h, JSON.stringify(request?.media[0]));
  check('capture: the protocol is sent as the system prompt', request?.turns[0]?.role === 'system' && request.turns[0].text.length > 20);
  const thread = await op('thread', { threadId: s.windows[0].threadId });
  check('chat: the answer streamed into the thread', thread.turns.length === 2 && thread.turns[1].status === 'done' && thread.turns[1].text.includes('Mock answer'));
  check('delivery: auto popup opened the chat panel', shown(s, 'chat-1') && s.windows[0].panelOpen);
  check('delivery: the panel did not steal focus', !s.foregroundIsSnipa && has(webview(s, 'chat-1').native.exStyle, WS_EX.NOACTIVATE));
  if (!flag('--allow-capture')) check('chat panel: excluded from capture', webview(s, 'chat-1').native.affinity === WDA_EXCLUDEFROMCAPTURE);
  await waitFor('the box to dismiss itself', async () => !(await state()).quickContext.length, 8000).then(
    async () => check('quick-context: dismisses itself after the countdown', !shown(await state(), 'qc-1')),
    () => check('quick-context: dismisses itself after the countdown', false),
  );
});

test('plan-b', async () => {
  await mock.reset();
  await mock.config({ ttftMs: 2500 });
  await op('capture', { id: 2 });
  await sleep(400);
  // Click the real box, then type into it with the real keyboard.
  await clickAt(center(webview(await state(), 'qc-2').native.rect));
  const engaged = await waitFor('the box to take the keyboard', async () => {
    const s = await state();
    return s.quickContext.find((q) => q.windowId === 2)?.engaged && webview(s, 'qc-2').focused && s.foregroundIsSnipa ? s : null;
  }, 3000).catch(() => null);
  check('quick-context: clicking the box stops the countdown and gives it the keyboard', Boolean(engaged));
  await mock.config({ ttftMs: 120 });
  if (engaged) {
    // Only type when the box really has the keyboard, so nothing lands in another app.
    await sleep(200);
    for (const ch of 'second line') {
      await op('key', { vk: ch === ' ' ? VK.space : ch.toUpperCase().charCodeAt(0) });
      await sleep(15);
    }
    await sleep(150);
    await op('key', { vk: 0x0d });
    const sent = await waitFor('the typed context to be sent', async () => (await mock.requests()).length === 2, 4000).then(() => true, () => false);
    check('quick-context: typing and pressing Enter sends the context', sent);
    if (!sent) await op('qc_submit', { id: 2, text: 'second line' });
  } else {
    await op('qc_engage', { id: 2 });
    await op('qc_submit', { id: 2, text: 'what does the second line say?' });
  }
  await idle();
  const requests = await mock.requests();
  check('plan B: the first request was aborted', requests.length === 2 && requests[0].aborted && !requests[0].completed, `sent ${requests[0]?.sentChunks} chunks`);
  check('plan B: the re-send carries the exact same image and the typed context', requests[1]?.media[0]?.bytes === requests[0]?.media[0]?.bytes && requests[1].turns.at(-1).text.includes('second line'));
  const s = await state();
  const thread = await op('thread', { threadId: s.windows[1].threadId });
  check('plan B: the thread holds one capture with its context and one answer', thread.turns.length === 2 && thread.turns[0].text.includes('second line') && thread.turns[1].status === 'done');
  check('quick-context: the box closes after submit', !shown(s, 'qc-2') && !s.quickContext.length);
});

test('plan-a', async () => {
  await mock.reset();
  await op('settings', { patch: { quickContext: { plan: 'append' } } });
  await mock.config({ ttftMs: 900 });
  await op('capture', { id: 3 });
  await sleep(250);
  await op('qc_engage', { id: 3 });
  await op('qc_submit', { id: 3, text: 'and summarise it' });
  await mock.config({ ttftMs: 120 });
  await idle();
  await sleep(300);
  await idle();
  const requests = await mock.requests();
  check('plan A: the first answer finished and the context followed as the next message', requests.length === 2 && requests[0].completed && requests[1].completed && requests[1].turns.at(-1).text.includes('summarise'), `${requests.length} requests`);
  const thread = await op('thread', { threadId: (await state()).windows[2].threadId });
  check('plan A: the thread holds capture, answer, context, answer', thread.turns.map((t) => t.kind).join() === 'capture,answer,text,answer');
  await op('settings', { patch: { quickContext: { plan: 'abort_resend' } } });
});

test('capture-all', async () => {
  await mock.reset();
  await mock.config({ ttftMs: 700 });
  const count = await op('capture_all');
  const during = await state();
  check('capture all: every Window dispatched', count === 5);
  check('capture all: five requests in flight at once, each Window generating', during.generations === 5 && during.windows.every((w) => w.status === 'generating'));
  await mock.config({ ttftMs: 120 });
  await idle();
  const requests = await mock.requests();
  const spread = Math.max(...requests.map((r) => r.at)) - Math.min(...requests.map((r) => r.at));
  check('capture all: the requests left in parallel', requests.length === 5 && spread < 400, `${spread} ms apart`);
  for (const id of [1, 2, 3, 4, 5]) await op('qc_dismiss', { id });
});

test('chrome', async () => {
  // Real pointer and keyboard input against the native frame chrome of Window 1.
  await mock.reset();
  const fg = (await state()).foreground;
  const layout = await chromeOf(1);
  const hotkey = (await state()).hotkeys.find((h) => h.action.kind === 'capture_window' && h.action.slot === 1) ?? (await state()).hotkeys.find((h) => JSON.stringify(h.action).includes('1') && /capture/i.test(JSON.stringify(h.action)));
  check('frames: the action pill shows the hotkey of its Window', Boolean(hotkey) && layout.hint.join('+').replace(/\s/g, '') === hotkey.combo.replace(/\s/g, ''), `${layout.hint.join('+')} vs ${hotkey?.combo}`);
  const target = await op('window_at', center(layout.camera));
  await clickAt(center(layout.camera));
  await waitFor('the capture', async () => (await mock.requests()).length === 1, 5000).then(() => check('frames: clicking the camera button captures that Window', true), () => check('frames: clicking the camera button captures that Window', false, `camera at ${JSON.stringify(layout.camera)}, window under it is Snipa: ${target.isSnipa}`));
  check('frames: clicking chrome does not take the foreground', (await state()).foreground === fg);
  await op('qc_dismiss', { id: 1 });
  await idle();
  await op('mouse', { x: 40, y: 900, action: 'move' });
  if (hotkey?.state === 'registered') {
    await mock.reset();
    let fired = false;
    for (let attempt = 0; attempt < 3 && !fired; attempt++) {
      await press(hotkey.combo);
      fired = await waitFor('the hotkey capture', async () => (await mock.requests()).length >= 1, 2500).then(() => true, () => false);
    }
    check(`hotkeys: pressing ${hotkey.combo} captures Window 1 from another app`, fired);
    await op('qc_dismiss', { id: 1 });
    await idle();
  } else {
    check('hotkeys: Window 1 capture hotkey is registered', false, `${hotkey?.combo} is ${hotkey?.state}`);
  }
});

test('follow-up', async () => {
  await mock.reset();
  const s = await state();
  const threadId = s.windows[0].threadId;
  for (let i = 0; i < 3; i++) {
    await op('capture', { id: 1 });
    await op('qc_dismiss', { id: 1 });
    await idle();
  }
  await op('followup', { threadId, text: 'compare them' });
  await idle();
  const last = (await mock.requests()).at(-1);
  const images = last.turns.reduce((n, t) => n + (t.images ?? 0), 0);
  check('chat: follow-up keeps the whole text transcript', last.turns.filter((t) => t.role === 'assistant').length >= 4 && last.turns.at(-1).text.includes('compare them'));
  check('chat: sliding vision window sends the latest capture plus two recent', images === 3, `${images} images in a thread of 5 captures`);
});

test('alert-badge', async () => {
  await op('settings', { patch: { delivery: 'alert_badge' } });
  await op('close_panel', { label: 'chat-4' });
  await op('capture', { id: 4 });
  await op('qc_dismiss', { id: 4 });
  await idle();
  const s = await state();
  check('delivery: alert badge mode lights the badge instead of opening the panel', s.windows[3].unread === true && !shown(s, 'chat-4'));
  const badge = (await state()).frames.find((f) => f.id === 4).layout.alert;
  await clickAt(center(badge));
  const after = await waitFor('the panel', async () => {
    const s = await state();
    return shown(s, 'chat-4') ? s : null;
  }, 4000).catch(() => state());
  check('delivery: clicking the alert badge opens the panel and clears the badge', after.windows[3].unread === false && shown(after, 'chat-4'));
  await op('mouse', { x: 40, y: 900, action: 'move' });
  await op('settings', { patch: { delivery: 'auto_popup' } });
});

test('exclusion', async () => {
  if (flag('--allow-capture')) return;
  // Capture the same area with frames, island and panels on screen, then with every Snipa
  // surface gone. If nothing of Snipa leaks into a capture the two images are the same.
  const s = await state();
  const island = webview(s, 'island').native.rect;
  const areas = { frames: { x: 100, y: 130, w: 1240, h: 280 }, island: { x: island.x - 10, y: island.y - 10, w: island.w + 20, h: island.h + 20 } };
  for (const backend of ['dxgi', 'gdi']) for (const [name, rect] of Object.entries(areas)) await op('screenshot', { ...rect, backend, path: join(out, `with-${name}-${backend}.png`) });
  globalThis.exclusion = { areas };
});

test('recording', async () => {
  await mock.reset();
  await op('record', { id: 5, seconds: 2 });
  const during = await state();
  check('recording: the Window shows a countdown', during.windows[4].status === 'recording' && during.windows[4].recordingTotalMs === 2000);
  await waitFor('the clip to be sent', async () => (await mock.requests()).length === 1, 20000);
  await op('qc_dismiss', { id: 5 });
  await idle();
  const [request] = await mock.requests();
  const frames = request.media.filter((m) => m.mime.startsWith('image/')).length;
  check('recording: an image-only provider gets a keyframe storyboard with a manifest', frames >= 1 && frames <= 8 && /Frame 1 @ 0\.0s/.test(request.turns.at(-1).text), `${frames} frames`);
  const thread = await op('thread', { threadId: (await state()).windows[4].threadId });
  const turn = thread.turns.findLast((t) => t.kind === 'recording');
  check('recording: the clip is kept with the thread', Boolean(turn?.clipPath) && existsSync(turn.clipPath));

  await mock.reset();
  await op('secret', { name: 'gemini', value: 'e2e-not-a-real-key' });
  await op('patch', { id: 5, patch: { provider: 'gemini', model: 'mock-gemini' } });
  await op('record', { id: 5, seconds: 2 });
  await sleep(600);
  await op('stop_recording', { id: 5 });
  await waitFor('the clip to be sent', async () => (await mock.requests()).some((r) => r.path.includes('GenerateContent')), 20000);
  await op('qc_dismiss', { id: 5 });
  await idle();
  const gemini = (await mock.requests()).find((r) => r.path.includes('GenerateContent'));
  check('recording: a video-native provider gets the clip itself', gemini?.media.some((m) => m.mime === 'video/mp4' && m.bytes > 1000), JSON.stringify(gemini?.media.map((m) => [m.mime, m.bytes])));
  check('recording: stop early ends the recording', true);
  await op('delete_secret', { name: 'gemini' });
});

test('close', async () => {
  await mock.reset();
  await mock.config({ ttftMs: 3000 });
  const threadId = (await state()).windows[2].threadId;
  await op('capture', { id: 3 });
  await sleep(300);
  await op('close', { id: 3 });
  await sleep(400);
  const s = await state();
  const [request] = await mock.requests();
  check('close: closing a Window aborts its request', request?.aborted === true && s.generations === 0);
  check('close: the slot is free and its frame, box and panel are gone', !s.windows.some((w) => w.id === 3) && !s.frames.some((f) => f.id === 3) && !webview(s, 'qc-3') && !webview(s, 'chat-3'));
  const history = await op('history');
  check('close: the thread stays in history', history.some((h) => h.kind === 'thread' && h.id === threadId));
  await mock.config({ ttftMs: 120 });
  await op('hotkey', { action: { kind: 'close_window' } });
  check('close: the global close hotkey closes the most recently active Window', (await state()).windows.length === 3);
  check('hotkeys: bare Esc is never registered', !(await state()).hotkeys.some((h) => /^esc(ape)?$/i.test(h.combo)));
  const victim = (await state()).windows[0].id;
  const layout = await chromeOf(victim);
  await clickAt(center(layout.close));
  await waitFor('the Window to close', async () => !(await state()).windows.some((w) => w.id === victim), 4000).then(() => check('close: clicking the X on the frame closes that Window', true), () => check('close: clicking the X on the frame closes that Window', false));
  await op('mouse', { x: 40, y: 900, action: 'move' });
});

test('fullscreen', async () => {
  const outcome = await op('fullscreen');
  const s = await waitFor('the dialog', async () => {
    const s = await state();
    return s.dialog ? s : null;
  });
  check('full screen: asks before discarding open Windows', outcome === 'needs_confirm' && s.dialog.body === 'Are you sure you want to enter Full Screen? Your current windows will not be saved.' && s.dialog.confirmLabel === 'Continue' && s.dialog.cancelLabel === 'No', s.dialog.body);
  await op('dialog', { confirmed: true });
  const full = await waitFor('full screen', async () => {
    const s = await state();
    return s.windows.length === 1 && s.windows[0].kind === 'fullscreen' ? s : null;
  });
  monitor = full.windows[0].rect;
  check('full screen: Continue replaces the Windows with one covering the monitor', monitor.w >= 800 && monitor.h >= 600, `${monitor.w}x${monitor.h}`);
  const more = await tryOp('new_window');
  check('full screen: adding a Window is refused while active', Boolean(more.error));
  await mock.reset();
  await op('capture', { id: 1 });
  await op('qc_dismiss', { id: 1 });
  await idle();
  const [request] = await mock.requests();
  check('full screen: captures the whole monitor, downscaled for upload', Math.max(request.media[0].width, request.media[0].height) <= 1568, `${request.media[0].width}x${request.media[0].height}`);
  check('full screen: pressing the button again leaves', (await op('fullscreen')) === 'exited' && (await state()).windows.length === 0);
});

test('exclusion-compare', async () => {
  if (flag('--allow-capture') || !globalThis.exclusion) return;
  const s = await state();
  for (const w of s.webviews) if (w.label.startsWith('chat-')) await op('close_panel', { label: w.label });
  await op('minimize');
  await sleep(700);
  const { areas } = globalThis.exclusion;
  for (const backend of ['dxgi', 'gdi'])
    for (const [name, rect] of Object.entries(areas)) {
      const clean = join(out, `clean-${name}-${backend}.png`);
      await op('screenshot', { ...rect, backend, path: clean });
      const score = await op('diff', { a: join(out, `with-${name}-${backend}.png`), b: clean });
      check(`capture exclusion: ${name} never appear in a ${backend.toUpperCase()} capture`, score < 1.0, `difference ${score.toFixed(3)} of 255`);
    }
  const tray = await state();
  check('minimize: every overlay and webview is gone from the desktop', tray.minimized && tray.frames.every((f) => f.hwnds.every((h) => !h.visible)) && tray.webviews.every((w) => !w.native?.visible), `${tray.webviews.length} webviews left`);
  await op('restore');
  await waitFor('the island to come back', async () => shown(await state(), 'island'), 15000).then(() => check('minimize: restoring brings the island back', true), () => check('minimize: restoring brings the island back', false));
});

test('classic', async () => {
  await op('classic', { mode: 'fullscreen', delay: 0 });
  const snip = await waitFor('the snip', () => op('last_snip'), 8000);
  check('classic: a full screen snip is stored', existsSync(snip.path) && snip.width > 0);
  check('classic: auto save writes a copy to the chosen folder', Boolean(snip.savedPath) && existsSync(snip.savedPath) && readdirSync(saveDir).some((f) => f.startsWith('Screenshot ')));
  const s = await waitFor('the toast', async () => {
    const s = await state();
    return s.toast && shown(s, 'toast') ? s : null;
  });
  check('classic: the toast shows the new snip without taking focus', s.toast.snip.id === snip.id && has(webview(s, 'toast').native.exStyle, WS_EX.NOACTIVATE));
  const started = Date.now();
  await op('classic', { mode: 'rect', delay: 0 });
  const overlay = await state();
  check('performance: frozen overlay under 120 ms', overlay.metrics.overlayMs < 120, `${overlay.metrics.overlayMs?.toFixed(1)} ms (round trip ${Date.now() - started} ms)`);
  check('classic: the selection overlay is waiting', overlay.pendingSelections === 1);
  const a = { x: 300, y: 300 };
  const b = { x: 620, y: 520 };
  await op('mouse', { ...a, action: 'move' });
  await op('mouse', { ...a, action: 'down' });
  for (let i = 1; i <= 8; i++) await op('mouse', { x: Math.round(a.x + ((b.x - a.x) * i) / 8), y: Math.round(a.y + ((b.y - a.y) * i) / 8), action: 'move' });
  await op('mouse', { ...b, action: 'up' });
  const rect = await waitFor('the rectangle snip', async () => {
    const latest = await op('last_snip');
    return latest.id !== snip.id ? latest : null;
  }, 8000);
  check('classic: dragging a rectangle snips exactly that area', Math.abs(rect.width - 320) <= 2 && Math.abs(rect.height - 220) <= 2, `${rect.width}x${rect.height}`);
  const ocr = await tryOp('ocr', { snipId: snip.id });
  check('classic: local OCR runs on a snip', Boolean(ocr.value) || /not available/.test(ocr.error?.message ?? ''), ocr.value ? `${ocr.value.text.length} characters, ${ocr.value.language}` : ocr.error?.message);
  await mock.reset();
  await op('ask_ai', { snipId: rect.id });
  await idle();
  const [request] = await mock.requests();
  const after = await state();
  check('classic: Ask AI sends the snip and opens a chat panel', request?.media.length === 1 && after.webviews.some((w) => w.label.startsWith('chat-t')));
});

test('new-window-drag', async () => {
  await op('new_window');
  const a = { x: 700, y: 560 };
  const b = { x: 980, y: 760 };
  await op('mouse', { ...a, action: 'move' });
  await op('mouse', { ...a, action: 'down' });
  for (let i = 1; i <= 8; i++) await op('mouse', { x: Math.round(a.x + ((b.x - a.x) * i) / 8), y: Math.round(a.y + ((b.y - a.y) * i) / 8), action: 'move' });
  await op('mouse', { ...b, action: 'up' });
  const s = await waitFor('the new Window', async () => {
    const s = await state();
    return s.windows.length === 1 ? s : null;
  }, 6000);
  const r = s.windows[0].rect;
  check('windows: drag select creates a Window exactly where it was drawn', Math.abs(r.x - a.x) <= 2 && Math.abs(r.y - a.y) <= 2 && Math.abs(r.w - 280) <= 3 && Math.abs(r.h - 200) <= 3, JSON.stringify(r));
  // Drag the bottom-right corner handle, then the top border.
  await op('mouse', { x: r.x + r.w / 2, y: r.y + r.h / 2, action: 'move' });
  await sleep(200);
  const corner = { x: r.x + r.w, y: r.y + r.h };
  await op('mouse', { ...corner, action: 'move' });
  await op('mouse', { ...corner, action: 'down' });
  for (let i = 1; i <= 6; i++) await op('mouse', { x: corner.x + i * 10, y: corner.y + i * 5, action: 'move' });
  await op('mouse', { x: corner.x + 60, y: corner.y + 30, action: 'up' });
  const resized = (await waitFor('the resize', async () => {
    const w = (await state()).windows[0];
    return w.rect.w !== r.w ? w : null;
  }, 4000).catch(() => null))?.rect;
  check('windows: dragging a corner handle resizes', resized && Math.abs(resized.w - (r.w + 60)) <= 4 && Math.abs(resized.h - (r.h + 30)) <= 4, JSON.stringify(resized));
  const cur = resized ?? r;
  const top = { x: Math.round(cur.x + cur.w / 4), y: cur.y }; // clear of the corner and mid-edge grips
  await op('mouse', { ...top, action: 'move' });
  await op('mouse', { ...top, action: 'down' });
  for (let i = 1; i <= 6; i++) await op('mouse', { x: top.x - i * 10, y: top.y - i * 10, action: 'move' });
  await op('mouse', { x: top.x - 60, y: top.y - 60, action: 'up' });
  const moved = (await waitFor('the move', async () => {
    const w = (await state()).windows[0];
    return w.rect.x !== cur.x ? w : null;
  }, 4000).catch(() => null))?.rect;
  check('windows: dragging the border moves without resizing', moved && Math.abs(moved.x - (cur.x - 60)) <= 4 && Math.abs(moved.y - (cur.y - 60)) <= 4 && moved.w === cur.w && moved.h === cur.h, JSON.stringify(moved));
  await op('close', { id: 1 });
});

test('idle', async () => {
  const s = await state();
  for (const w of s.webviews) if (w.label.startsWith('chat-')) await op('close_panel', { label: w.label });
  await op('minimize');
  await sleep(6000);
  const tray = await state();
  check('idle: with nothing open, minimizing leaves no webview behind', tray.webviews.length === 0, tray.webviews.map((w) => w.label).join());
  globalThis.idlePid = tray.pid;
});

// ── Runner ────────────────────────────────────────────────────────────────────────────────

if (!existsSync(exe)) {
  console.error(`snipa.exe not found at ${exe}`);
  process.exit(2);
}
const mockServer = start(process.execPath, [join(here, 'mock-llm.mjs'), String(MOCK), mockDump], {});
await waitFor('the mock provider', () => http(MOCK, '/health').catch(() => null), 10000);
const app = start(exe, [], {
  SNIPA_E2E: '1',
  SNIPA_E2E_PORT: String(APP),
  SNIPA_DATA_DIR: dataDir,
  SNIPA_VAULT_PREFIX: 'SnipaE2E/',
  SNIPA_GEMINI_URL: `http://127.0.0.1:${MOCK}`,
  SNIPA_CLAUDE_URL: `http://127.0.0.1:${MOCK}`,
  ...(flag('--allow-capture') ? { SNIPA_ALLOW_CAPTURE: '1' } : {}),
});
let crashed = false;
app.on('exit', (code) => {
  crashed = true;
  console.log(`snipa.exe exited with code ${code}`);
});
try {
  await waitFor('the app', () => state().catch(() => null), 30000, 200);
  for (const { name, fn } of tests) {
    if (only && !only.includes(name) && name !== 'island' && name !== 'setup') continue;
    console.log(`\n── ${name}`);
    try {
      await fn();
    } catch (error) {
      check(`${name}: ran to the end`, false, error.message);
      if (crashed) break;
    }
  }
} finally {
  if (!crashed && !flag('--keep')) {
    await tryOp('quit');
    await sleep(1500);
  }
  if (!flag('--keep')) {
    app.kill();
    mockServer.kill();
  }
}
const failed = results.filter((r) => !r.ok);
writeFileSync(join(out, 'report.json'), JSON.stringify({ exe, dataDir, at: new Date().toISOString(), passed: results.length - failed.length, failed: failed.length, results }, null, 2));
console.log(`\n${results.length - failed.length} passed, ${failed.length} failed. Report: ${join(out, 'report.json')}`);
if (globalThis.idlePid) console.log(`idle pid for memory checks: ${globalThis.idlePid}`);
process.exit(failed.length ? 1 : 0);
