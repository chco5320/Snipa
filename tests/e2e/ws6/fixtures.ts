import { deflateSync } from 'node:zlib';
import type { Page } from '@playwright/test';

type Rgb = [number, number, number];

const CRC_TABLE = Array.from({ length: 256 }, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});

function crc32(data: Buffer): number {
  let c = 0xffffffff;
  for (const byte of data) c = CRC_TABLE[(c ^ byte) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function chunk(type: string, data: Buffer): Buffer {
  const head = Buffer.alloc(8);
  head.writeUInt32BE(data.length, 0);
  head.write(type, 4, 'ascii');
  const tail = Buffer.alloc(4);
  tail.writeUInt32BE(crc32(Buffer.concat([head.subarray(4), data])), 0);
  return Buffer.concat([head, data, tail]);
}

/** Encode a real 8 bit RGB PNG from a pixel function. */
export function encodePng(width: number, height: number, pixel: (x: number, y: number) => Rgb): Buffer {
  const raw = Buffer.alloc((width * 3 + 1) * height);
  for (let y = 0; y < height; y++) {
    const row = y * (width * 3 + 1);
    for (let x = 0; x < width; x++) raw.set(pixel(x, y), row + 1 + x * 3);
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk('IHDR', ihdr), chunk('IDAT', deflateSync(raw)), chunk('IEND', Buffer.alloc(0))]);
}

export const SNIP_W = 800;
export const SNIP_H = 500;
export const PAPER: Rgb = [255, 255, 255];
export const TEXT: Rgb = [34, 34, 34];
/** Rows of fake text: dark bars on white, under a coloured header band. */
export const TEXT_ROWS = [120, 150, 180, 210, 240, 270, 300, 330, 360, 390, 420, 450];

/** A snip that looks like a page of text, so highlighter and redaction results can be judged. */
export function snipPixel(x: number, y: number): Rgb {
  if (y < 60) return [43, 87, 151];
  const row = TEXT_ROWS.find((r) => y >= r && y < r + 10);
  if (row !== undefined && x >= 60 && x < 700 - ((row * 7) % 180)) return TEXT;
  return PAPER;
}

export const snipDataUrl = (): string => `data:image/png;base64,${encodePng(SNIP_W, SNIP_H, snipPixel).toString('base64')}`;

/** Fill the mock backend before the app boots, and keep the last exported PNG on `window.__png`. */
export async function seed(page: Page, dataUrl: string): Promise<void> {
  await page.addInitScript((url) => {
    type Mock = { mockState: Record<string, any>; setMockHandler: (cmd: string, handler: ((args: any) => unknown) | null) => void };
    (window as any).__SNIPA_SEED__ = (mock: Mock) => {
      const s = mock.mockState;
      const snip = { id: 1, path: url, width: 800, height: 500, mode: 'rect', savedPath: 'C:\\Users\\you\\Pictures\\Screenshots\\Snip 1.png', ocrText: null, createdAt: Date.now() - 60_000 };
      s.snips.set(1, snip);
      s.toast = { snip };
      const hk = (action: object, combo: string, state = combo ? 'registered' : 'unbound', suggestion: string | null = null) => ({ action, combo, state, suggestion });
      s.hotkeys = [
        hk({ kind: 'classic_snip' }, 'Ctrl+Shift+S'),
        hk({ kind: 'new_window' }, 'Ctrl+Alt+N'),
        hk({ kind: 'capture_all' }, 'Ctrl+Alt+Space'),
        ...[1, 2, 3, 4, 5].map((slot) => hk({ kind: 'capture_window', slot }, `Ctrl+Alt+${slot}`, slot === 2 ? 'conflict' : 'registered', slot === 2 ? 'Ctrl+Alt+F2' : null)),
        ...[1, 2, 3, 4, 5].map((slot) => hk({ kind: 'record_window', slot }, slot > 3 ? '' : `Ctrl+Alt+Shift+${slot}`)),
        hk({ kind: 'quick_context_focus' }, 'Ctrl+K', 'on_demand'),
        hk({ kind: 'toggle_panel' }, 'Ctrl+Alt+H'),
        hk({ kind: 'close_window' }, 'Ctrl+Alt+Esc'),
      ];
      const titles = ['Tax form question', 'Chart from the Q3 deck', 'Stack trace in parse()', 'Receipt', 'Kanji on the menu', 'Pricing table', 'Error dialog', 'Flight confirmation'];
      const previews = ['Box 12 holds the code for retirement plan contributions.', 'Revenue by quarter', 'The null check is missing before the loop.', 'Total 42.10', 'It reads "seasonal set meal".', 'Three tiers, billed yearly', 'Reinstall the runtime, then run the repair command.', 'Departs 07:40, gate B12'];
      s.history = titles.map((title, i) => ({ kind: i % 2 ? 'snip' : 'thread', id: i + 1, title, preview: previews[i], thumbPath: i % 3 === 2 ? null : url, color: i % 2 ? null : ['#9ccbf2', '#7fc8a0', '#c5b3f0', '#f2c19c'][(i / 2) % 4], createdAt: Date.now() - i * 86_400_000, updatedAt: Date.now() - i * 86_400_000 }));
      s.protocols.push({ name: 'meeting-notes', title: 'Meeting notes', builtin: false, modifiedAt: 1 });
      s.protocolText.set('meeting-notes', '# Meeting notes\n\nList decisions first, then owners and dates.\n');
      s.protocolText.set('fast-answer', '# Fast answer\n\nAnswer in one to three lines, answer first.\n\n- Add at most three bullets of why, only if they help.\n- Plain Markdown, no preamble.\n- If something cannot be read, say so instead of guessing.\n');
      s.settings.mcp.enabled = true;
      const receiptsDir = 'C:\\Users\\you\\Documents\\Receipts';
      const rawDir = 'C:\\Users\\you\\Pictures\\Raw';
      const receiptsCfg = { actions: { snip: false, text: true, redact: true }, ai: true };
      const emptyCfg = { actions: { snip: false, text: false, redact: false }, ai: false };
      s.settings.folders = [
        { path: receiptsDir, lastUsed: 200 },
        { path: rawDir, lastUsed: 100 },
      ];
      s.folders = [
        { path: receiptsDir, lastUsed: 200, hasConfig: true, config: receiptsCfg, error: null },
        { path: rawDir, lastUsed: 100, hasConfig: false, config: null, error: null },
      ];
      s.folderDocs.set(receiptsDir, {
        path: receiptsDir,
        exists: true,
        config: receiptsCfg,
        body: 'Extract merchant, date, and total in USD.\n',
        error: null,
        modifiedAt: 1000,
      });
      s.folderDocs.set(rawDir, {
        path: rawDir,
        exists: false,
        config: emptyCfg,
        body: '',
        error: null,
        modifiedAt: 0,
      });
      mock.setMockHandler('mcp_info', () => ({ running: true, port: 47813, url: 'http://127.0.0.1:47813/mcp', token: 'tok-0123456789abcdef', stdioCommand: 'snipa.exe --mcp-stdio' }));
      mock.setMockHandler('rebind_hotkey', ({ action, combo }) => {
        const id = JSON.stringify(action);
        s.hotkeys = s.hotkeys.map((h: any) => (JSON.stringify(h.action) === id ? hk(h.action, combo) : h));
        return s.hotkeys;
      });
      const keep = ({ snipId, pngBase64 }: { snipId: number; pngBase64: string }) => {
        (window as any).__png = pngBase64;
        return s.snips.get(snipId);
      };
      mock.setMockHandler('save_snip_edit', keep);
      mock.setMockHandler('copy_snip', keep);
      mock.setMockHandler('detect_pii', () => [
        { kind: 'email', rect: { x: 60, y: 150, w: 180, h: 10 }, text: 'jane.doe@example.com' },
        { kind: 'phone', rect: { x: 300, y: 210, w: 140, h: 10 }, text: '+1 555 010 2030' },
        { kind: 'credit_card', rect: { x: 60, y: 300, w: 220, h: 10 }, text: '4111 1111 1111 1111' },
      ]);
      mock.setMockHandler('ocr_snip', () => ({ text: 'Quarterly report\nRevenue grew 12 percent', lines: [], language: 'en-US' }));
    };
  }, dataUrl);
}

/** Paint a desktop-like backdrop behind the transparent window so screenshots read like the real thing. */
export async function backdrop(page: Page): Promise<void> {
  await page.addStyleTag({ content: 'html { background: #4a5568; } body { padding: 0; }' });
}

/** Decode a base64 PNG in the page and read some of its pixels. */
export async function readPng(page: Page, b64: string, points: Array<[number, number]>): Promise<{ width: number; height: number; px: number[][] }> {
  return page.evaluate(async ({ data, at }) => {
    const img = new Image();
    img.src = `data:image/png;base64,${data}`;
    await img.decode();
    const canvas = document.createElement('canvas');
    canvas.width = img.naturalWidth;
    canvas.height = img.naturalHeight;
    const ctx = canvas.getContext('2d')!;
    ctx.drawImage(img, 0, 0);
    return { width: canvas.width, height: canvas.height, px: at.map(([x, y]) => Array.from(ctx.getImageData(x, y, 1, 1).data)) };
  }, { data: b64, at: points });
}
