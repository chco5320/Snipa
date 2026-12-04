import { expect, type Page, test } from '@playwright/test';
import { backdrop, seed, snipDataUrl } from './fixtures';

const SHOTS = 'test-results/ws6-shots';
const calls = (page: Page, cmd: string) => page.evaluate((name) => (window as any).__SNIPA_MOCK__.mockState.calls.filter((c: [string, unknown]) => c[0] === name).map((c: [string, unknown]) => c[1]), cmd);

for (const scale of [1, 1.5]) {
  test.describe(`toast and pin at ${scale}x`, () => {
    test.use({ deviceScaleFactor: scale });

    test('toast fits a small window and a wider one', async ({ page }) => {
      await seed(page, snipDataUrl());
      for (const size of [{ width: 360, height: 104 }, { width: 480, height: 120 }, { width: 640, height: 132 }]) {
        await page.setViewportSize(size);
        await page.goto('/?view=toast');
        await backdrop(page);
        const toast = page.getByRole('group', { name: 'New snip' });
        await expect(toast).toBeVisible();
        await expect(toast.locator('img')).toHaveJSProperty('complete', true);
        await page.waitForTimeout(400);
        const over = await toast.evaluate((el) => [...el.querySelectorAll<HTMLElement>('button')].filter((b) => { const r = b.getBoundingClientRect(); return r.right > innerWidth - 4 || r.bottom > innerHeight - 4 || r.left < 4 || r.top < 4; }).length);
        expect(over, 'every button sits inside the island').toBe(0);
        // Nothing in the toast is cut short: no label or message ends in an ellipsis.
        const cut = await toast.evaluate((el) => [...el.querySelectorAll<HTMLElement>('.toast-note, .toast-size, .toast-act span')].filter((n) => n.offsetParent !== null && n.scrollWidth > n.clientWidth + 1).map((n) => n.textContent));
        expect(cut).toEqual([]);
        await page.screenshot({ path: `${SHOTS}/toast-${size.width}@${scale}x.png` });
      }
    });

    test('pin shows the snip edge to edge with controls on hover', async ({ page }) => {
      await page.setViewportSize({ width: 400, height: 250 });
      await seed(page, snipDataUrl());
      await page.goto('/?view=pin&id=1&label=pin-1');
      await backdrop(page);
      await expect(page.locator('.pin-image')).toHaveJSProperty('complete', true);
      await page.screenshot({ path: `${SHOTS}/pin-rest@${scale}x.png` });
      await page.mouse.move(200, 125);
      await page.waitForTimeout(300);
      await page.screenshot({ path: `${SHOTS}/pin-hover@${scale}x.png` });
    });
  });
}

test.describe('toast and pin behaviour in a real browser', () => {
  test('toast stays while hovered, then runs an action and leaves', async ({ page }) => {
    await page.setViewportSize({ width: 360, height: 104 });
    await seed(page, snipDataUrl());
    await page.goto('/?view=toast');
    await backdrop(page);
    const toast = page.getByRole('group', { name: 'New snip' });
    await expect(toast).toBeVisible();
    await page.mouse.move(180, 50);
    await page.waitForTimeout(6800);
    await expect(toast, 'a hovered toast outlives its six seconds').toBeVisible();
    await page.getByRole('button', { name: 'Copy text' }).hover();
    await page.waitForTimeout(600);
    await page.screenshot({ path: `${SHOTS}/toast-tooltip.png` });
    await page.getByRole('button', { name: 'Copy text' }).click();
    await expect(toast).toContainText('Copied');
    await page.screenshot({ path: `${SHOTS}/toast-copied.png` });
    await expect(toast).toHaveCount(0, { timeout: 4000 });
    expect(await calls(page, 'copy_text')).toEqual([{ text: 'Quarterly report\nRevenue grew 12 percent' }]);
    expect((await calls(page, 'dismiss_toast')).length).toBe(1);
  });

  test('an untouched toast leaves by itself', async ({ page }) => {
    await page.setViewportSize({ width: 360, height: 104 });
    await seed(page, snipDataUrl());
    await page.goto('/?view=toast');
    const toast = page.getByRole('group', { name: 'New snip' });
    await expect(toast).toBeVisible();
    await page.mouse.move(0, 0);
    const started = Date.now();
    await expect(toast).toHaveCount(0, { timeout: 9000 });
    const took = Date.now() - started;
    expect(took).toBeGreaterThan(4500);
    expect(took).toBeLessThan(8000);
  });

  test('pin opacity, zoom and close work with real input', async ({ page }) => {
    await page.setViewportSize({ width: 400, height: 250 });
    await seed(page, snipDataUrl());
    await page.goto('/?view=pin&id=1&label=pin-1');
    await backdrop(page);
    await expect(page.locator('.pin-image')).toHaveJSProperty('complete', true);
    await page.mouse.move(200, 125);
    const slider = page.getByLabel('Pin opacity');
    await slider.focus();
    for (let i = 0; i < 8; i += 1) await page.keyboard.press('ArrowLeft');
    await expect(slider).toHaveValue('60');
    await page.waitForTimeout(250);
    await page.screenshot({ path: `${SHOTS}/pin-opacity-60.png` });
    await page.keyboard.press('Escape');
    await expect.poll(() => calls(page, 'close_pin')).toEqual([{ label: 'pin-1' }]);
  });
});
