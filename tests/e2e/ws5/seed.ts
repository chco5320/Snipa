/**
 * Mock seeding for the WS-5 browser checks. Runs inside the page before the app loads, through
 * the `__SNIPA_SEED__` hook documented at the bottom of `src/lib/mock.ts`.
 */
import type { Page } from '@playwright/test';

export interface Seed {
  windows?: Array<{ id: number; status?: 'idle' | 'generating' | 'recording'; kind?: 'region' | 'fullscreen'; unread?: boolean }>;
  collapsed?: boolean;
  theme?: 'dark' | 'light';
  panelOpacity?: number;
  startAnswersHidden?: boolean;
  thread?: 'full' | 'empty';
  panel?: { label: string; size: 'tiny' | 'mid' | 'full' | 'free'; collapsed: boolean };
  quickContext?: { windowId: number; seconds: number; hint: string };
  dialog?: { title: string; body: string; confirmLabel: string; cancelLabel: string };
}

const ANSWER = `**TS2345** means the value you pass does not match the parameter type.
\`fetchUser\` expects a \`number\` and receives a \`string\` from the route params.

- Route params are always strings
- \`Number(id)\` converts once, at the edge
- Validate before the call so \`NaN\` never reaches the API

\`\`\`ts
const id = Number(params.id);
if (!Number.isInteger(id)) throw new Error('Bad user id');
const user = await fetchUser(id); // number, as declared
\`\`\`

| Option | Cost | Safe |
| --- | --- | --- |
| \`Number(id)\` | none | with a check |
| \`parseInt(id, 10)\` | none | with a check |
| \`as unknown as number\` | none | no |

See the [handbook on narrowing](https://www.typescriptlang.org/docs/handbook/2/narrowing.html).`;

export async function seed(page: Page, data: Seed): Promise<void> {
  await page.addInitScript(({ data, answer }) => {
    // A stand-in screenshot: an editor-like card drawn as SVG so no file is needed.
    const shot = (hue: number) => 'data:image/svg+xml;utf8,' + encodeURIComponent(
      `<svg xmlns="http://www.w3.org/2000/svg" width="640" height="400"><rect width="640" height="400" fill="hsl(${hue} 18% 16%)"/>` +
      Array.from({ length: 11 }, (_, i) => `<rect x="${32 + (i % 3) * 18}" y="${40 + i * 28}" width="${180 + ((i * 97) % 300)}" height="10" rx="5" fill="hsl(${hue + i * 14} 45% ${48 + (i % 4) * 8}%)"/>`).join('') +
      `<rect x="32" y="352" width="420" height="10" rx="5" fill="hsl(4 70% 66%)"/></svg>`,
    );
    (window as unknown as { __SNIPA_SEED__: (mock: any) => void }).__SNIPA_SEED__ = (mock) => {
      const s = mock.mockState;
      if (data.theme) s.settings.theme = data.theme;
      if (data.collapsed) s.settings.island.collapsed = true;
      if (data.panelOpacity !== undefined) s.settings.chat.panelOpacity = data.panelOpacity;
      if (data.startAnswersHidden) s.settings.chat.startAnswersHidden = true;
      for (const w of data.windows ?? []) s.windows.push(mock.mockWindow(w.id, { status: w.status ?? 'idle', kind: w.kind ?? 'region', unread: w.unread ?? false }));
      if (data.panel) s.panels.set(data.panel.label, data.panel);
      if (data.quickContext) s.quickContext.set(data.quickContext.windowId, { type: 'show', color: '#9ccbf2', ...data.quickContext });
      if (data.dialog) s.dialog = { id: 'd1', kind: 'fullscreen_confirm', ...data.dialog };
      if (data.thread) {
        const now = Date.now();
        const turn = (p: Record<string, unknown>) => mock.mockTurn({ threadId: 1, createdAt: now, ...p });
        const turns = data.thread === 'empty' ? [] : [
          turn({ id: 1, role: 'user', kind: 'capture', text: 'Why does this call fail to compile?', media: [{ path: shot(215), mime: 'image/png', width: 640, height: 400, tMs: null }] }),
          turn({ id: 2, role: 'assistant', kind: 'answer', text: answer, model: 'gemini-flash-lite-latest' }),
          turn({ id: 3, role: 'user', kind: 'recording', media: [0, 1400, 3100, 4800].map((tMs, i) => ({ path: shot(150 + i * 40), mime: 'image/png', width: 640, height: 400, tMs })) }),
          turn({ id: 4, role: 'assistant', kind: 'answer', status: 'error', error: 'The provider returned 429: rate limit reached', model: 'gemini-flash-lite-latest' }),
          turn({ id: 5, role: 'user', kind: 'text', text: 'Show the same fix with zod instead.' }),
          turn({ id: 6, role: 'assistant', kind: 'answer', status: 'streaming', text: 'With zod the check and the conversion are one step.\n\n```ts\nconst Id = z.coerce.number().int();\n' }),
        ];
        s.threads.set(1, { id: 1, windowId: 1, title: 'Window 1', color: '#9ccbf2', protocol: 'fast-answer', provider: 'gemini', model: 'gemini-flash-lite-latest', createdAt: now, updatedAt: now, turns });
      }
    };
  }, { data, answer: ANSWER });
}

/** Paint a desktop-like backdrop behind the transparent window so edges and alpha are visible. */
export async function backdrop(page: Page, light = false): Promise<void> {
  await page.addStyleTag({ content: `html { background: ${light ? 'linear-gradient(135deg, #dfe6ee, #f3efe6)' : 'linear-gradient(135deg, #2c3a4a, #4a3f52)'} !important; }` });
}
