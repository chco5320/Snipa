import { expect, test } from '@playwright/test';
import { backdrop, seed, snipDataUrl } from './fixtures';

const SECTIONS = ['general', 'windows', 'folders', 'hotkeys', 'providers', 'protocols', 'recording', 'classic', 'privacy', 'connections', 'history', 'about'];
const SHOTS = 'test-results/ws6-shots';

for (const scale of [1, 1.5]) {
  test.describe(`settings at ${scale}x`, () => {
    test.use({ viewport: { width: 920, height: 640 }, deviceScaleFactor: scale });

    for (const id of SECTIONS) {
      test(`${id} lays out without overflow`, async ({ page }) => {
        const errors: string[] = [];
        page.on('console', (m) => m.type() === 'error' && errors.push(m.text()));
        page.on('pageerror', (e) => errors.push(String(e)));
        await seed(page, snipDataUrl());
        await page.goto(`/?view=settings&tab=${id}`);
        await backdrop(page);
        const panel = page.getByRole('tabpanel');
        await expect(panel.locator('.set-page')).toBeVisible();
        await expect(page.getByRole('tab', { selected: true })).toHaveAttribute('id', `set-tab-${id}`);
        await page.waitForTimeout(1200);

        const box = await panel.evaluate((el) => ({ sw: el.scrollWidth, cw: el.clientWidth, sh: el.scrollHeight, ch: el.clientHeight }));
        expect(box.sw, 'no sideways scroll').toBeLessThanOrEqual(box.cw);
        // Nothing may be cut off by its own box: every control stays inside the panel's width.
        const clipped = await panel.evaluate((el) => {
          const limit = el.getBoundingClientRect();
          return [...el.querySelectorAll<HTMLElement>('button, input, select, textarea, .set-chip')]
            .filter((n) => n.offsetParent !== null)
            .filter((n) => { const r = n.getBoundingClientRect(); return r.right > limit.right + 0.5 || r.left < limit.left - 0.5; })
            .map((n) => n.outerHTML.slice(0, 120));
        });
        expect(clipped).toEqual([]);

        await page.screenshot({ path: `${SHOTS}/settings-${id}@${scale}x.png` });
        for (let n = 2, top = box.ch - 80; top < box.sh - box.ch + box.ch - 80 && n < 8; n += 1, top += box.ch - 80) {
          await panel.evaluate((el, y) => el.scrollTo(0, y), top);
          await page.screenshot({ path: `${SHOTS}/settings-${id}@${scale}x-${n}.png` });
        }
        expect(errors).toEqual([]);
      });
    }
  });
}

test.describe('settings behaviour in a real browser', () => {
  test.use({ viewport: { width: 920, height: 640 } });

  test('a narrow window still fits every section', async ({ page }) => {
    await page.setViewportSize({ width: 720, height: 520 });
    await seed(page, snipDataUrl());
    for (const id of SECTIONS) {
      await page.goto(`/?view=settings&tab=${id}`);
      await backdrop(page);
      const panel = page.getByRole('tabpanel');
      await expect(panel.locator('.set-page')).toBeVisible();
      await page.waitForTimeout(400);
      const box = await panel.evaluate((el) => ({ sw: el.scrollWidth, cw: el.clientWidth }));
      expect(box.sw, `${id} has no sideways scroll`).toBeLessThanOrEqual(box.cw);
      await page.screenshot({ path: `${SHOTS}/settings-narrow-${id}.png` });
    }
  });

  test('recording a hotkey with real key presses rebinds it', async ({ page }) => {
    await seed(page, snipDataUrl());
    await page.goto('/?view=settings&tab=hotkeys');
    await backdrop(page);
    await page.getByRole('button', { name: /Classic snip/ }).first().click();
    await page.screenshot({ path: `${SHOTS}/settings-hotkeys-recording.png` });
    await page.keyboard.press('Control+Alt+KeyQ');
    await expect(page.getByRole('tabpanel')).toContainText('Ctrl+Alt+Q');
    const call = await page.evaluate(() => (window as any).__SNIPA_MOCK__.mockState.calls.filter((c: [string, unknown]) => c[0] === 'rebind_hotkey').pop());
    expect(call[1]).toEqual({ action: { kind: 'classic_snip' }, combo: 'Ctrl+Alt+Q' });
    await page.screenshot({ path: `${SHOTS}/settings-hotkeys-rebound.png` });
  });

  test('a typed key is stored and never shown again', async ({ page }) => {
    await seed(page, snipDataUrl());
    await page.goto('/?view=settings&tab=providers');
    await backdrop(page);
    const box = page.getByLabel('Claude API key');
    await box.fill('sk-ant-secret-value');
    await box.press('Enter');
    await expect(box).toHaveValue('');
    const stored = await page.evaluate(() => (window as any).__SNIPA_MOCK__.mockState.calls.filter((c: [string, unknown]) => c[0] === 'set_secret'));
    expect(stored).toEqual([['set_secret', { name: 'claude', value: 'sk-ant-secret-value' }]]);
    expect(await page.content()).not.toContain('sk-ant-secret-value');
    const settings = await page.evaluate(() => JSON.stringify((window as any).__SNIPA_MOCK__.mockState.settings));
    expect(settings).not.toContain('sk-ant-secret-value');
  });

  test('keyboard focus is visible on every kind of control', async ({ page }) => {
    await seed(page, snipDataUrl());
    await page.goto('/?view=settings&tab=general');
    await backdrop(page);
    await expect(page.getByRole('tabpanel').locator('.set-page')).toBeVisible();
    await page.getByRole('tab', { selected: true }).focus();
    const seen = new Set<string>();
    for (let i = 0; i < 14; i += 1) {
      await page.keyboard.press('Tab');
      const ring = await page.evaluate(() => {
        const el = document.activeElement as HTMLElement;
        const s = getComputedStyle(el);
        return { tag: `${el.tagName}.${el.className}`, visible: (s.outlineStyle !== 'none' && parseFloat(s.outlineWidth) > 0) || s.boxShadow !== 'none' };
      });
      expect(ring.visible, `focus ring on ${ring.tag}`).toBe(true);
      seen.add(ring.tag);
    }
    await page.screenshot({ path: `${SHOTS}/settings-focus.png` });
    expect(seen.size).toBeGreaterThan(3);
  });

  test('light theme', async ({ page }) => {
    await seed(page, snipDataUrl());
    await page.addInitScript(() => {
      const prev = (window as any).__SNIPA_SEED__;
      (window as any).__SNIPA_SEED__ = (mock: any) => { prev(mock); mock.mockState.settings.theme = 'light'; };
    });
    for (const id of ['general', 'windows', 'folders', 'hotkeys', 'providers', 'protocols', 'history']) {
      await page.goto(`/?view=settings&tab=${id}`);
      await backdrop(page);
      await expect(page.getByRole('tabpanel').locator('.set-page')).toBeVisible();
      await page.waitForTimeout(700);
      await page.screenshot({ path: `${SHOTS}/settings-light-${id}.png` });
    }
  });
});
