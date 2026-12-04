import { expect, type Page, test } from '@playwright/test';
import { backdrop, readPng, seed, SNIP_H, SNIP_W, snipDataUrl } from './fixtures';

const SHOTS = 'test-results/ws6-shots';
const RED = [229, 72, 77];

type Shown = { x: number; y: number; w: number; h: number };
const FULL: Shown = { x: 0, y: 0, w: SNIP_W, h: SNIP_H };

async function openEditor(page: Page): Promise<void> {
  await seed(page, snipDataUrl());
  await page.goto('/?view=editor&id=1');
  await backdrop(page);
  await expect(page.getByRole('button', { name: /^Zoom \d+ percent/ })).toBeEnabled();
}

/** Screen position of an image pixel while the view is fitted: the shown part sits centred in the stage. */
async function locate(page: Page, shown: Shown = FULL): Promise<(x: number, y: number) => { x: number; y: number }> {
  const stage = (await page.getByRole('application', { name: 'Snip canvas' }).boundingBox())!;
  const label = (await page.getByRole('button', { name: /^Zoom \d+ percent/ }).getAttribute('aria-label'))!;
  const dpr = await page.evaluate(() => window.devicePixelRatio);
  const scale = Number(/Zoom (\d+)/.exec(label)![1]) / 100 / dpr;
  return (x, y) => ({
    x: stage.x + stage.width / 2 + (x - shown.x - shown.w / 2) * scale,
    y: stage.y + stage.height / 2 + (y - shown.y - shown.h / 2) * scale,
  });
}

async function drag(page: Page, at: (x: number, y: number) => { x: number; y: number }, from: [number, number], to: [number, number]): Promise<void> {
  const a = at(...from);
  const b = at(...to);
  await page.mouse.move(a.x, a.y);
  await page.mouse.down();
  await page.mouse.move(b.x, b.y, { steps: 16 });
  await page.mouse.up();
}

/** Press Ctrl+S and return the PNG the editor handed to the backend. */
async function exported(page: Page): Promise<string> {
  await page.evaluate(() => { (window as any).__png = null; });
  await page.getByRole('application', { name: 'Snip canvas' }).focus();
  await page.keyboard.press('Control+s');
  await page.waitForFunction(() => typeof (window as any).__png === 'string');
  return page.evaluate(() => (window as any).__png as string);
}

const near = (px: number[], rgb: number[], slack = 24) => rgb.every((c, i) => Math.abs(px[i] - c) <= slack);
const isPaper = (px: number[]) => near(px, [255, 255, 255], 4);

test.describe('editor at 1x', () => {
  test.use({ viewport: { width: 1100, height: 760 }, deviceScaleFactor: 1 });

  test('pen, highlighter, arrow, rectangle and ellipse land in the exported PNG', async ({ page }) => {
    const errors: string[] = [];
    page.on('pageerror', (e) => errors.push(String(e)));
    await openEditor(page);
    await page.screenshot({ path: `${SHOTS}/editor-open@1x.png` });
    const at = await locate(page);

    await drag(page, at, [100, 90], [300, 90]);
    await page.keyboard.press('h');
    await drag(page, at, [60, 155], [400, 155]);
    await page.keyboard.press('a');
    await drag(page, at, [450, 80], [650, 100]);
    await page.keyboard.press('r');
    await drag(page, at, [500, 200], [700, 280]);
    await page.keyboard.press('o');
    await drag(page, at, [100, 330], [300, 440]);
    await page.mouse.move(20, 20);
    await page.screenshot({ path: `${SHOTS}/editor-marked@1x.png` });

    const png = await readPng(page, await exported(page), [[200, 90], [200, 149], [200, 155], [550, 90], [600, 200], [100, 385], [750, 470], [10, 10], [200, 185]]);
    expect([png.width, png.height]).toEqual([SNIP_W, SNIP_H]);
    const [pen, markerPaper, markerText, arrow, rect, ellipse, untouched, header, untouchedText] = png.px;
    expect(near(pen, RED), `pen ${pen}`).toBe(true);
    expect(markerPaper[0] > 230 && markerPaper[1] > 200 && markerPaper[2] < 170, `highlighter on paper ${markerPaper}`).toBe(true);
    // Text under the highlighter stays dark enough to read.
    expect(markerText[0] + markerText[1] + markerText[2], `text under highlighter ${markerText}`).toBeLessThan(330);
    expect(near(arrow, RED), `arrow ${arrow}`).toBe(true);
    expect(near(rect, RED), `rectangle ${rect}`).toBe(true);
    expect(near(ellipse, RED), `ellipse ${ellipse}`).toBe(true);
    expect(isPaper(untouched)).toBe(true);
    expect(near(header, [43, 87, 151], 2)).toBe(true);
    expect(near(untouchedText, [34, 34, 34], 2)).toBe(true);
    await expect(page.getByRole('status').last()).toContainText('Saved');
    expect(errors).toEqual([]);
  });

  test('eraser removes a whole mark, undo and redo bring it back and take it away', async ({ page }) => {
    await openEditor(page);
    const at = await locate(page);
    await page.keyboard.press('r');
    await drag(page, at, [500, 200], [700, 280]);
    const edge: Array<[number, number]> = [[600, 200], [500, 230]];
    expect((await readPng(page, await exported(page), edge)).px.every((p) => near(p, RED))).toBe(true);

    await page.keyboard.press('e');
    const hit = at(600, 200);
    await page.mouse.move(hit.x, hit.y);
    await page.screenshot({ path: `${SHOTS}/editor-eraser@1x.png` });
    await page.mouse.down();
    await page.mouse.up();
    expect((await readPng(page, await exported(page), edge)).px.every(isPaper)).toBe(true);

    await page.keyboard.press('Control+z');
    expect((await readPng(page, await exported(page), edge)).px.every((p) => near(p, RED))).toBe(true);
    await page.keyboard.press('Control+y');
    expect((await readPng(page, await exported(page), edge)).px.every(isPaper)).toBe(true);
  });

  test('crop changes the exported size and keeps marks where they were drawn', async ({ page }) => {
    await openEditor(page);
    const at = await locate(page);
    await drag(page, at, [150, 100], [450, 100]);
    await page.keyboard.press('c');
    await drag(page, at, [0, 0], [100, 80]);
    await drag(page, at, [800, 500], [500, 380]);
    await page.mouse.move(20, 20);
    await page.screenshot({ path: `${SHOTS}/editor-crop-draft@1x.png` });
    await page.keyboard.press('Enter');
    await page.waitForTimeout(200);
    await page.screenshot({ path: `${SHOTS}/editor-cropped@1x.png` });

    // The pen line at image (150..450, 100) is at (50..350, 20) in a 400 by 300 crop that starts at (100, 80).
    const png = await readPng(page, await exported(page), [[200, 20], [200, 10], [399, 299]]);
    expect([png.width, png.height]).toEqual([400, 300]);
    expect(near(png.px[0], RED), `line after crop ${png.px[0]}`).toBe(true);
    expect(isPaper(png.px[1])).toBe(true);

    // Drawing after the crop still lands under the pointer.
    const cropped = await locate(page, { x: 100, y: 80, w: 400, h: 300 });
    await drag(page, cropped, [150, 370], [450, 370]);
    const after = await readPng(page, await exported(page), [[200, 290]]);
    expect(near(after.px[0], RED), `line drawn after crop ${after.px[0]}`).toBe(true);
  });

  test('quick redact covers every found item with opaque boxes', async ({ page }) => {
    await openEditor(page);
    await page.getByRole('button', { name: 'Quick redact' }).click();
    await expect(page.getByRole('complementary', { name: 'Quick redact' })).toContainText('jane.doe@example.com');
    await page.screenshot({ path: `${SHOTS}/editor-redact-review@1x.png` });
    await page.getByRole('checkbox').nth(1).uncheck();
    await page.getByRole('button', { name: 'Redact 2 items' }).click();
    await page.screenshot({ path: `${SHOTS}/editor-redacted@1x.png` });

    const png = await readPng(page, await exported(page), [[150, 155], [61, 151], [170, 305], [370, 215], [370, 205]]);
    const [email, emailEdge, card, skippedPhone, paper] = png.px;
    for (const px of [email, emailEdge, card]) expect(px, 'redaction is solid black').toEqual([0, 0, 0, 255]);
    expect(near(skippedPhone, [34, 34, 34], 2), 'the unticked item is left alone').toBe(true);
    expect(isPaper(paper)).toBe(true);
  });

  test('ruler keeps a pen stroke straight', async ({ page }) => {
    await openEditor(page);
    await page.keyboard.press('l');
    await page.screenshot({ path: `${SHOTS}/editor-ruler@1x.png` });
    await page.keyboard.press('p');
    const at = await locate(page);
    // The ruler starts centred and level with its top edge at y 215. A wobbly stroke begun just above follows the edge.
    const a = at(200, 206);
    await page.mouse.move(a.x, a.y);
    await page.mouse.down();
    for (let i = 1; i <= 20; i += 1) await page.mouse.move(a.x + i * 20, a.y + (i % 2 ? -3 : 3));
    await page.mouse.up();
    await page.mouse.move(20, 20);
    await page.screenshot({ path: `${SHOTS}/editor-ruler-stroke@1x.png` });
    await page.keyboard.press('l');
    await page.keyboard.press('l');
    // Every sample of the stroke sits on one row: the line is level from end to end.
    const png = await page.evaluate(async (data) => {
      const img = new Image();
      img.src = `data:image/png;base64,${data}`;
      await img.decode();
      const c = document.createElement('canvas');
      c.width = img.naturalWidth;
      c.height = img.naturalHeight;
      const ctx = c.getContext('2d')!;
      ctx.drawImage(img, 0, 0);
      const rows = new Set<number>();
      for (let x = 220; x <= 580; x += 20) {
        const col = ctx.getImageData(x, 100, 1, 300).data;
        for (let y = 0; y < 300; y += 1) if (col[y * 4] > 200 && col[y * 4 + 1] < 110 && col[y * 4 + 2] < 110) rows.add(y + 100);
      }
      return [...rows].sort((a, b) => a - b);
    }, await exported(page));
    expect(png.length, `red rows ${png}`).toBeGreaterThan(0);
    expect(png[png.length - 1] - png[0], `red rows ${png}`).toBeLessThanOrEqual(3);
  });

  test('closing with unsaved edits asks first', async ({ page }) => {
    await openEditor(page);
    const at = await locate(page);
    await drag(page, at, [100, 90], [300, 90]);
    await expect(page.getByRole('img', { name: 'Unsaved changes' })).toBeVisible();
    await page.getByRole('button', { name: 'Close', exact: true }).click();
    await expect(page.getByRole('alertdialog')).toContainText('Save your changes?');
    await page.screenshot({ path: `${SHOTS}/editor-close-guard@1x.png` });
    expect(await page.locator('.btn--primary:visible').count(), 'one filled button on screen').toBe(1);
    await page.keyboard.press('Escape');
    await expect(page.getByRole('alertdialog')).toHaveCount(0);
  });

  test('save as menu, copy text and tooltips', async ({ page }) => {
    await openEditor(page);
    await page.getByRole('button', { name: 'Save as' }).click();
    await expect(page.getByRole('menu')).toBeVisible();
    await page.screenshot({ path: `${SHOTS}/editor-save-as@1x.png` });
    await page.keyboard.press('Escape');
    await page.getByRole('button', { name: 'Copy all text' }).click();
    await expect(page.getByRole('status').last()).toContainText('Text copied');
    await page.getByRole('button', { name: 'Highlighter' }).click();
    await page.getByRole('button', { name: 'Highlighter' }).hover();
    await page.waitForTimeout(700);
    await page.screenshot({ path: `${SHOTS}/editor-highlighter-options@1x.png` });
  });

  test('a small window keeps every control reachable', async ({ page }) => {
    await page.setViewportSize({ width: 640, height: 460 });
    await openEditor(page);
    await page.screenshot({ path: `${SHOTS}/editor-small@1x.png` });
    const over = await page.evaluate(() => [...document.querySelectorAll<HTMLElement>('.ed button')].filter((b) => { const r = b.getBoundingClientRect(); return r.width > 0 && (r.right > innerWidth + 0.5 || r.left < -0.5); }).map((b) => b.getAttribute('aria-label') ?? b.textContent));
    expect(over).toEqual([]);
    // Clipping hides a control just as surely as running off the window does.
    const clipped = await page.evaluate(() => [...document.querySelectorAll<HTMLElement>('.ed-bar button, .ed-bar input')].filter((n) => {
      const r = n.getBoundingClientRect();
      const box = n.closest('.ed-options, .ed-tools, .ed-zoom')!.getBoundingClientRect();
      return r.right > box.right + 0.5 || r.left < box.left - 0.5;
    }).map((n) => n.getAttribute('aria-label')));
    expect(clipped).toEqual([]);
    await page.keyboard.press('h');
    await page.screenshot({ path: `${SHOTS}/editor-small-highlighter@1x.png` });
  });
});

test.describe('editor at 1.5x', () => {
  test.use({ viewport: { width: 1100, height: 760 }, deviceScaleFactor: 1.5 });

  test('marks land on the same image pixels on a scaled display', async ({ page }) => {
    await openEditor(page);
    const at = await locate(page);
    await drag(page, at, [100, 90], [300, 90]);
    await page.keyboard.press('h');
    await drag(page, at, [60, 155], [400, 155]);
    await page.keyboard.press('r');
    await drag(page, at, [500, 200], [700, 280]);
    await page.mouse.move(20, 20);
    await page.screenshot({ path: `${SHOTS}/editor-marked@1.5x.png` });
    const png = await readPng(page, await exported(page), [[200, 90], [600, 200], [200, 149], [750, 470]]);
    expect([png.width, png.height]).toEqual([SNIP_W, SNIP_H]);
    expect(near(png.px[0], RED), `pen ${png.px[0]}`).toBe(true);
    expect(near(png.px[1], RED), `rectangle ${png.px[1]}`).toBe(true);
    expect(png.px[2][2] < 170, `highlighter ${png.px[2]}`).toBe(true);
    expect(isPaper(png.px[3])).toBe(true);
  });
});
