/**
 * Island bar geometry in CSS px. These numbers are the single source for both the CSS grid
 * (through custom properties set on the bar) and the `IslandMetrics` reported to the backend,
 * so the two can never drift apart (PRD §4.2).
 */
import type { IslandMetrics } from '../../lib/types';

/** One square grid cell: `--control-md`. */
export const CELL = 36;
/** Space between cells: `--space-1`. */
export const GAP = 4;
/** Space between the grid and the bar edge: `--gutter`. */
export const PADDING = 8;
/** Height of one segmented control (`--control-sm` plus its 2 px inset on each side). */
export const SEGMENT_HEIGHT = 32;
/** Height of one option inside a segmented control. */
export const SEGMENT_ITEM = 26;
/**
 * The grid is laid out this much wider than the bar's content box, so a window that lands a
 * fraction of a pixel short after physical pixel rounding still shows every column the backend
 * counted on.
 */
export const SUBPIXEL_SLACK = 1;

/** Below this many columns the options row uses icons instead of words. */
export const WORDS_MIN_COLUMNS = 9;
/** Below this many columns the option groups stand upright. */
export const UPRIGHT_MAX_COLUMNS = 3;

/** How many cells fit along `length`. Mirrors `IslandMetrics::capacity` in `ipc.rs`. */
export function cellsThatFit(length: number, m: Pick<IslandMetrics, 'cell' | 'gap' | 'padding'>): number {
  return Math.max(0, Math.floor((length - 2 * m.padding + m.gap) / (m.cell + m.gap) + 1e-6));
}

/** How many icons a window of this size shows without clipping. */
export function capacity(m: IslandMetrics, width: number, height: number): number {
  return cellsThatFit(width, m) * cellsThatFit(height - m.extraHeight, m);
}

/** Size of the smallest bar with `columns` columns that holds every icon. */
export function sizeForColumns(m: IslandMetrics, columns: number): { width: number; height: number } {
  const count = Math.max(1, m.count);
  const cols = Math.min(Math.max(1, columns), count);
  const rows = Math.ceil(count / cols);
  const span = (n: number) => n * m.cell + Math.max(0, n - 1) * m.gap + 2 * m.padding;
  return { width: span(cols), height: span(rows) + m.extraHeight };
}

/** Columns the CSS grid shows in a window this wide (never fewer than the backend expects). */
export function columnsShown(width: number): number {
  return Math.max(1, cellsThatFit(width + SUBPIXEL_SLACK, { cell: CELL, gap: GAP, padding: PADDING }));
}

export type OptionsLayout = 'words' | 'icons' | 'upright';

/** How the classic snip options are drawn at a given column count. */
export function optionsLayout(columns: number): OptionsLayout {
  if (columns <= UPRIGHT_MAX_COLUMNS) return 'upright';
  return columns >= WORDS_MIN_COLUMNS ? 'words' : 'icons';
}

/** Height the open options row adds below the grid, including the gap above it. */
export function optionsHeight(layout: OptionsLayout, groups = 2, itemsPerGroup = 4): number {
  const group = layout === 'upright' ? itemsPerGroup * SEGMENT_ITEM + (itemsPerGroup - 1) * 2 + 6 : SEGMENT_HEIGHT;
  return groups * (GAP + group);
}

/** The metrics to report for the current control count and options row. */
export function islandMetrics(count: number, extraHeight: number): IslandMetrics {
  return { count, cell: CELL, gap: GAP, padding: PADDING, extraHeight };
}
