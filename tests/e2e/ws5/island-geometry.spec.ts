/**
 * The Island bar's real CSS layout against the `IslandMetrics` formula in `src-tauri/src/ipc.rs`
 * (PRD §4.2): in every window size the backend allows, each icon is whole, inside the bar and
 * clear of its neighbours.
 */
import { expect, test, type Page } from '@playwright/test';
import { seed } from './seed';

const M = { count: 12, cell: 36, gap: 4, padding: 8 };

// `IslandMetrics::capacity` and `size_for_columns`, replicated.
const fit = (len: number) => Math.max(0, Math.floor((len - 2 * M.padding + M.gap) / (M.cell + M.gap) + 1e-6));
const capacity = (w: number, h: number, extra = 0) => fit(w) * fit(h - extra);
const span = (n: number) => n * M.cell + (n - 1) * M.gap + 2 * M.padding;
const sizeForColumns = (cols: number, extra = 0) => ({ width: span(cols), height: span(Math.ceil(M.count / cols)) + extra });

interface Box { x: number; y: number; w: number; h: number }
const cells = (page: Page) => page.locator('.island-cell').evaluateAll((els) => els.map((el) => {
  const r = el.getBoundingClientRect();
  return { x: r.left, y: r.top, w: r.width, h: r.height };
})) as Promise<Box[]>;

async function open(page: Page, width: number, height: number) {
  await page.setViewportSize({ width, height });
  await seed(page, {});
  await page.goto('/?view=island');
  await page.locator('.island-grid').waitFor();
}

function expectWholeAndApart(boxes: Box[], width: number, bottom: number) {
  expect(boxes).toHaveLength(M.count);
  for (const b of boxes) {
    expect(b.w).toBeCloseTo(M.cell, 3);
    expect(b.h).toBeCloseTo(M.cell, 3);
    // Half a pixel of tolerance: the grid is centred and may sit on a half pixel.
    expect(b.x).toBeGreaterThanOrEqual(M.padding - 0.51);
    expect(b.x + b.w).toBeLessThanOrEqual(width - M.padding + 0.51);
    expect(b.y).toBeGreaterThanOrEqual(M.padding - 0.51);
    expect(b.y + b.h).toBeLessThanOrEqual(bottom - M.padding + 0.51);
  }
  for (let i = 0; i < boxes.length; i++) {
    for (let j = i + 1; j < boxes.length; j++) {
      const a = boxes[i];
      const b = boxes[j];
      const apart = a.x + a.w + M.gap <= b.x + 0.01 || b.x + b.w + M.gap <= a.x + 0.01 || a.y + a.h + M.gap <= b.y + 0.01 || b.y + b.h + M.gap <= a.y + 0.01;
      expect(apart, `cells ${i} and ${j} keep the gap`).toBe(true);
    }
  }
}

const columnsOf = (boxes: Box[]) => new Set(boxes.map((b) => Math.round(b.x))).size;
const rowsOf = (boxes: Box[]) => new Set(boxes.map((b) => Math.round(b.y))).size;

for (const cols of [12, 11, 7, 6, 5, 4, 3, 2, 1]) {
  test(`minimum size for ${cols} columns shows every icon`, async ({ page }) => {
    const { width, height } = sizeForColumns(cols);
    expect(capacity(width, height)).toBeGreaterThanOrEqual(M.count);
    await open(page, width, height);
    const boxes = await cells(page);
    expectWholeAndApart(boxes, width, height);
    expect(columnsOf(boxes)).toBe(cols);
    expect(rowsOf(boxes)).toBe(Math.ceil(M.count / cols));
  });
}

for (const [width, height] of [[640, 80], [300, 200], [130, 420], [413, 96], [255, 140]]) {
  test(`arbitrary allowed size ${width}x${height} shows every icon`, async ({ page }) => {
    expect(capacity(width, height)).toBeGreaterThanOrEqual(M.count);
    await open(page, width, height);
    const boxes = await cells(page);
    expectWholeAndApart(boxes, width, height);
    expect(columnsOf(boxes)).toBe(Math.min(M.count, fit(width)));
  });
}

test('two pixels narrower than the single row wraps (one pixel is absorbed by the DPI slack)', async ({ page }) => {
  const natural = sizeForColumns(12);
  expect(capacity(natural.width - 2, natural.height)).toBe(11);
  await open(page, natural.width - 2, natural.height);
  expect(rowsOf(await cells(page))).toBe(2);
});

for (const [cols, layout, extra] of [[12, 'words', 72], [6, 'icons', 72], [2, 'upright', 240]] as const) {
  test(`options row adds ${extra} px in the ${layout} layout`, async ({ page }) => {
    const closed = sizeForColumns(cols);
    const { width, height } = sizeForColumns(cols, extra);
    await open(page, width, height);
    await page.getByRole('button', { name: 'Snip options' }).click();
    const options = page.locator('.island-options');
    await expect(options).toHaveAttribute('data-layout', layout);
    const box = (await options.boundingBox())!;
    expect(box.height).toBeCloseTo(extra, 3);
    expect(box.y + box.height).toBeCloseTo(height - M.padding, 3);
    // Every option control is inside the bar.
    const radios = await page.getByRole('radio').evaluateAll((els) => els.map((el) => {
      const r = el.getBoundingClientRect();
      return { l: r.left, r: r.right, t: r.top, b: r.bottom };
    }));
    expect(radios).toHaveLength(8);
    for (const r of radios) {
      expect(r.l).toBeGreaterThanOrEqual(M.padding - 0.51);
      expect(r.r).toBeLessThanOrEqual(width - M.padding + 0.51);
      expect(r.b).toBeLessThanOrEqual(height - M.padding + 0.51);
    }
    // The grid above keeps its closed geometry.
    expectWholeAndApart(await cells(page), width, closed.height);
  });
}
