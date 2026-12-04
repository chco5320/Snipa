/**
 * Screenshots of every WS-5 view against the mock backend, at 1x and 1.5x device scale, written
 * to `test-results/ws5-screens/` for a human (or reviewing agent) to look at.
 */
import { test, type Page } from '@playwright/test';
import { backdrop, seed, type Seed } from './seed';

const OUT = 'test-results/ws5-screens';

interface Shot {
  name: string;
  url: string;
  size: [number, number];
  seed: Seed;
  light?: boolean;
  /** Drive the page into the state to capture. */
  act?: (page: Page) => Promise<void>;
}

const threeWindows: Seed['windows'] = [{ id: 1 }, { id: 2, status: 'generating' }, { id: 4, status: 'recording' }];
const live: Seed = { windows: [{ id: 1, status: 'generating' }], thread: 'full' };

const shots: Shot[] = [
  { name: 'island-bar', url: '/?view=island', size: [492, 52], seed: { windows: threeWindows } },
  { name: 'island-bar-empty', url: '/?view=island', size: [492, 52], seed: {} },
  { name: 'island-bar-light', url: '/?view=island', size: [492, 52], seed: { windows: threeWindows, theme: 'light' }, light: true },
  { name: 'island-fullscreen', url: '/?view=island', size: [492, 52], seed: { windows: [{ id: 1, kind: 'fullscreen' }] } },
  { name: 'island-options', url: '/?view=island', size: [492, 124], seed: { windows: threeWindows }, act: (p) => p.getByRole('button', { name: 'Snip options' }).click() },
  { name: 'island-options-icons', url: '/?view=island', size: [252, 164], seed: { windows: threeWindows }, act: (p) => p.getByRole('button', { name: 'Snip options' }).click() },
  { name: 'island-two-rows', url: '/?view=island', size: [252, 92], seed: { windows: threeWindows } },
  { name: 'island-vertical', url: '/?view=island', size: [52, 492], seed: { windows: threeWindows } },
  { name: 'island-vertical-options', url: '/?view=island', size: [92, 492], seed: { windows: threeWindows }, act: (p) => p.getByRole('button', { name: 'Snip options' }).click() },
  { name: 'island-tooltip', url: '/?view=island', size: [492, 52], seed: { windows: threeWindows }, act: async (p) => { await p.getByRole('button', { name: 'Classic snip' }).hover(); await p.waitForTimeout(500); } },
  { name: 'island-orb', url: '/?view=island', size: [48, 48], seed: { collapsed: true } },

  { name: 'qc-shortcut', url: '/?view=quick-context&id=1', size: [280, 44], seed: { quickContext: { windowId: 1, seconds: 5, hint: 'Ctrl+K' } }, act: (p) => p.waitForTimeout(1200) },
  { name: 'qc-prompt', url: '/?view=quick-context&id=1', size: [280, 44], seed: { quickContext: { windowId: 1, seconds: 5, hint: 'Ctrl+K' } }, act: (p) => p.waitForTimeout(3400) },
  { name: 'qc-engaged', url: '/?view=quick-context&id=1', size: [280, 44], seed: { quickContext: { windowId: 1, seconds: 5, hint: 'Ctrl+K' } }, act: async (p) => { await p.locator('.qc').click(); await p.keyboard.type('only the red line'); } },

  { name: 'chat-mid', url: '/?view=chat&id=1&label=chat-1', size: [440, 860], seed: live },
  { name: 'chat-top', url: '/?view=chat&id=1&label=chat-1', size: [440, 860], seed: live, act: (p) => p.locator('.chat-thread').evaluate((el) => { el.scrollTop = 0; }) },
  { name: 'chat-wide', url: '/?view=chat&id=1&label=chat-1', size: [900, 700], seed: live, act: (p) => p.locator('.chat-thread').evaluate((el) => { el.scrollTop = 0; }) },
  { name: 'chat-narrow', url: '/?view=chat&id=1&label=chat-1', size: [340, 560], seed: live, act: (p) => p.locator('.chat-thread').evaluate((el) => { el.scrollTop = 0; }) },
  { name: 'chat-light', url: '/?view=chat&id=1&label=chat-1', size: [440, 860], seed: { ...live, theme: 'light' }, light: true, act: (p) => p.locator('.chat-thread').evaluate((el) => { el.scrollTop = 0; }) },
  { name: 'chat-translucent', url: '/?view=chat&id=1&label=chat-1', size: [440, 620], seed: { ...live, panelOpacity: 0.5 }, act: (p) => p.locator('.chat-thread').evaluate((el) => { el.scrollTop = 0; }) },
  { name: 'chat-hidden-answers', url: '/?view=chat&id=1&label=chat-1', size: [440, 620], seed: { ...live, startAnswersHidden: true } },
  { name: 'chat-empty', url: '/?view=chat&id=1&label=chat-1', size: [440, 520], seed: { windows: [{ id: 1 }], thread: 'empty' } },
  { name: 'chat-model-menu', url: '/?view=chat&id=1&label=chat-1', size: [440, 620], seed: live, act: async (p) => { await p.getByRole('button', { name: 'Choose model' }).click(); await p.getByRole('group', { name: 'Google Gemini' }).waitFor(); } },
  { name: 'chat-send-menu', url: '/?view=chat&id=1&label=chat-1', size: [440, 620], seed: live, act: (p) => p.getByRole('button', { name: 'Send or export' }).click() },
  { name: 'chat-lightbox', url: '/?view=chat&id=1&label=chat-1', size: [440, 620], seed: live, act: async (p) => { await p.locator('.chat-thread').evaluate((el) => { el.scrollTop = 0; }); await p.getByRole('button', { name: 'Enlarge capture' }).click(); } },
  { name: 'chat-jump', url: '/?view=chat&id=1&label=chat-1', size: [440, 520], seed: live, act: async (p) => { await p.locator('.chat-thread').hover(); await p.mouse.wheel(0, -600); await p.getByText('Jump to latest').waitFor(); } },
  { name: 'chat-composer', url: '/?view=chat&id=1&label=chat-1', size: [440, 520], seed: { windows: [{ id: 1 }], thread: 'full' }, act: async (p) => { await p.getByRole('textbox', { name: 'Ask a follow up' }).click(); await p.keyboard.type('Explain the second option'); await p.keyboard.press('Shift+Enter'); await p.keyboard.type('and when it is the wrong choice'); } },
  { name: 'chat-tiny', url: '/?view=chat&id=1&label=chat-1', size: [360, 44], seed: { ...live, panel: { label: 'chat-1', size: 'tiny', collapsed: false } } },
  { name: 'chat-collapsed', url: '/?view=chat&id=1&label=chat-1', size: [320, 40], seed: { windows: [{ id: 1 }], thread: 'full', panel: { label: 'chat-1', size: 'mid', collapsed: true } } },
  { name: 'chat-collapsed-edge', url: '/?view=chat&id=1&label=chat-1', size: [40, 260], seed: { windows: [{ id: 1 }], thread: 'full', panel: { label: 'chat-1', size: 'mid', collapsed: true } } },

  { name: 'dialog-fullscreen', url: '/?view=dialog', size: [420, 180], seed: { dialog: { title: 'Enter Full Screen', body: 'Are you sure you want to enter Full Screen? Your current windows will not be saved.', confirmLabel: 'Continue', cancelLabel: 'No' } } },
  { name: 'dialog-hardware', url: '/?view=dialog', size: [460, 200], seed: { dialog: { title: 'Check this PC', body: 'Allow Snipa to check your CPU, RAM, and GPU encoder specs to calculate the maximum safe recording length for this PC?', confirmLabel: 'Allow Hardware Check', cancelLabel: 'Use Standard Laptop Defaults' } } },
  { name: 'dialog-light', url: '/?view=dialog', size: [420, 180], seed: { theme: 'light', dialog: { title: 'Enter Full Screen', body: 'Are you sure you want to enter Full Screen? Your current windows will not be saved.', confirmLabel: 'Continue', cancelLabel: 'No' } }, light: true },
];

for (const scale of [1, 1.5]) {
  test.describe(`${scale}x`, () => {
    test.use({ deviceScaleFactor: scale });
    for (const shot of shots) {
      test(shot.name, async ({ page }) => {
        await page.setViewportSize({ width: shot.size[0], height: shot.size[1] });
        await seed(page, shot.seed);
        await page.goto(shot.url);
        await page.locator('.island').first().waitFor();
        await backdrop(page, shot.light);
        await page.evaluate(() => document.fonts.ready);
        await shot.act?.(page);
        await page.screenshot({ path: `${OUT}/${shot.name}@${scale}x.png` });
      });
    }
  });
}
