import { readFileSync } from 'node:fs';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { mockState, mockWindow, resetMock } from '../../../src/lib/mock';
import type { IslandMetrics } from '../../../src/lib/types';
import IslandBar from '../../../src/windows/IslandBar';
import { CELL, GAP, PADDING, capacity, columnsShown, islandMetrics, optionsHeight, optionsLayout, sizeForColumns } from '../../../src/windows/island/metrics';
import { callsTo, openView, settle } from './helpers';

const button = (name: string) => screen.getByRole('button', { name });

async function renderBar() {
  const view = render(<IslandBar />);
  await screen.findByRole('toolbar', { name: 'Snipa' });
  return view;
}

function setWidth(width: number) {
  act(() => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: width });
    window.dispatchEvent(new Event('resize'));
  });
}

beforeEach(() => {
  resetMock();
  openView('view=island');
  Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1024 });
});

describe('Island bar controls', () => {
  it('calls the command behind every control', async () => {
    mockState.windows = [mockWindow(1)];
    await renderBar();

    fireEvent.click(button('New Window'));
    fireEvent.click(button('Classic snip'));
    fireEvent.click(button('Capture all'));
    fireEvent.click(button('Full screen'));
    fireEvent.click(button('Click to capture'));
    fireEvent.click(button('Settings'));
    fireEvent.click(button('Minimize'));
    fireEvent.click(button('Close Snipa'));
    await settle();

    expect(callsTo('start_new_window')).toHaveLength(1);
    expect(callsTo('start_classic_snip')).toEqual([{ mode: undefined, delayS: undefined }]);
    expect(callsTo('capture_all')).toHaveLength(1);
    expect(callsTo('toggle_fullscreen')).toHaveLength(1);
    expect(callsTo('set_settings')).toHaveLength(1);
    expect(callsTo('set_settings')[0].settings).toMatchObject({ clickToCapture: true });
    expect(callsTo('open_settings')).toEqual([{ tab: undefined }]);
    expect(callsTo('minimize_app')).toHaveLength(1);
    expect(callsTo('quit_app')).toHaveLength(1);

    fireEvent.click(button('Collapse to orb'));
    await settle();
    expect(callsTo('set_island_collapsed')).toEqual([{ collapsed: true }]);
    expect(screen.getByRole('button', { name: 'Open Snipa bar' })).toBeInTheDocument();
  });

  it('mirrors click to capture from settings', async () => {
    await renderBar();
    expect(button('Click to capture')).toHaveAttribute('aria-pressed', 'false');
    act(() => emitMock('snipa://settings', { ...mockState.settings, clickToCapture: true }));
    expect(button('Click to capture')).toHaveAttribute('aria-pressed', 'true');
  });

  it('names the verb and the bound hotkey in the tooltip', async () => {
    const user = userEvent.setup();
    await renderBar();
    await user.hover(button('New Window'));
    const tip = await screen.findByRole('tooltip');
    expect(tip).toHaveTextContent('New Window');
    expect(tip).toHaveTextContent(mockState.settings.hotkeys.newWindow);
    await user.unhover(button('New Window'));
    await user.hover(button('Classic snip'));
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Ctrl+Shift+S');
  });

  it('blocks New Window at five Windows and says why', async () => {
    const user = userEvent.setup();
    mockState.windows = [1, 2, 3, 4, 5].map((id) => mockWindow(id));
    await renderBar();
    const add = button('New Window');
    expect(add).toHaveAttribute('aria-disabled', 'true');
    fireEvent.click(add);
    await settle();
    expect(callsTo('start_new_window')).toHaveLength(0);
    await user.hover(add);
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Five Windows are open');
  });

  it('unblocks New Window when a Window closes', async () => {
    mockState.windows = [1, 2, 3, 4, 5].map((id) => mockWindow(id));
    await renderBar();
    act(() => emitMock('snipa://windows', [1, 2, 3, 4].map((id) => mockWindow(id))));
    expect(button('New Window')).not.toHaveAttribute('aria-disabled');
    fireEvent.click(button('New Window'));
    expect(callsTo('start_new_window')).toHaveLength(1);
  });

  it('blocks New Window in full screen and shows Full screen pressed', async () => {
    mockState.windows = [mockWindow(1, { kind: 'fullscreen' })];
    await renderBar();
    expect(button('New Window')).toHaveAttribute('aria-disabled', 'true');
    fireEvent.click(button('New Window'));
    expect(callsTo('start_new_window')).toHaveLength(0);
    expect(button('Full screen')).toHaveAttribute('aria-pressed', 'true');
    // Capture all still works: the full screen Window counts as one.
    expect(button('Capture all')).not.toHaveAttribute('aria-disabled');
  });

  it('blocks Capture all with no Window open', async () => {
    await renderBar();
    const all = button('Capture all');
    expect(all).toHaveAttribute('aria-disabled', 'true');
    fireEvent.click(all);
    expect(callsTo('capture_all')).toHaveLength(0);
    act(() => emitMock('snipa://windows', [mockWindow(2)]));
    expect(button('Capture all')).not.toHaveAttribute('aria-disabled');
    fireEvent.click(button('Capture all'));
    expect(callsTo('capture_all')).toHaveLength(1);
  });

  it('shows one status dot per open Window with its colour and state', async () => {
    mockState.windows = [mockWindow(1), mockWindow(2, { status: 'generating' }), mockWindow(4, { status: 'recording' })];
    const { container } = await renderBar();
    const dots = Array.from(container.querySelectorAll<HTMLElement>('.island-dot'));
    expect(dots.map((d) => d.dataset.status)).toEqual(['idle', 'generating', 'recording']);
    expect(dots[1].style.getPropertyValue('--dot')).toBe('#7fc8a0');
    expect(screen.getByRole('status')).toHaveAccessibleName('Window 1 ready, Window 2 generating, Window 4 recording');
    act(() => emitMock('snipa://windows', []));
    expect(container.querySelectorAll('.island-dot')).toHaveLength(0);
    expect(screen.getByRole('status')).toHaveAccessibleName('No Windows open');
  });
});

describe('Island geometry', () => {
  // `IslandMetrics::capacity` from src-tauri/src/ipc.rs, written out again on purpose.
  const rustCapacity = (m: IslandMetrics, width: number, height: number) => {
    const fit = (len: number) => Math.max(0, Math.floor((len - 2 * m.padding + m.gap) / (m.cell + m.gap) + 1e-6));
    return fit(width) * fit(height - m.extraHeight);
  };

  it('reports the grid it renders', async () => {
    const { container } = await renderBar();
    const count = container.querySelectorAll('.island-cell').length;
    expect(count).toBe(12);
    expect(callsTo('set_island_metrics').at(-1)).toEqual({ metrics: { count, cell: 36, gap: 4, padding: 8, extraHeight: 0 } });
    const bar = container.querySelector<HTMLElement>('.island-bar')!;
    expect(bar.style.getPropertyValue('--cell')).toBe(`${CELL}px`);
    expect(bar.style.getPropertyValue('--gap')).toBe(`${GAP}px`);
    expect(bar.style.getPropertyValue('--pad')).toBe(`${PADDING}px`);
  });

  it('lays the cells out with the reported numbers and nothing else', () => {
    // Vitest runs with CSS processing off, so the stylesheet is read as plain text (the path is from the repo root, where Vitest runs).
    const css = readFileSync('src/windows/island/island.css', 'utf8').replace(/\s+/g, ' ');
    expect(css).toContain('grid-template-columns: repeat(auto-fit, var(--cell));');
    expect(css).toContain('grid-auto-rows: var(--cell);');
    expect(css).toContain('gap: var(--gap);');
    expect(css).toContain('padding: var(--pad);');
    expect(css).toContain('.island-cell { width: var(--cell); height: var(--cell);');
  });

  it('matches the backend capacity formula across sizes', () => {
    const ten: IslandMetrics = { count: 10, cell: 36, gap: 4, padding: 8, extraHeight: 0 };
    // The vectors asserted by `island_metrics_clamp_before_icons_clip` in ipc.rs.
    expect(sizeForColumns(ten, 10)).toEqual({ width: 412, height: 52 });
    expect(capacity(ten, 412, 52)).toBe(10);
    expect(capacity(ten, 411, 52)).toBe(9);
    expect(sizeForColumns(ten, 1)).toEqual({ width: 52, height: 412 });

    for (const extraHeight of [0, 72, 240]) {
      const m = islandMetrics(12, extraHeight);
      for (const [w, h] of [[492, 52], [491, 52], [252, 92], [252, 91], [52, 492], [51, 492], [300, 200], [130, 420], [1000, 51], [8, 8], [640, 124]]) {
        expect(capacity(m, w, h + extraHeight)).toBe(rustCapacity(m, w, h + extraHeight));
      }
      // Every minimum size holds all icons; one pixel less in either direction does not.
      for (let cols = 1; cols <= 12; cols++) {
        const { width, height } = sizeForColumns(m, cols);
        expect(rustCapacity(m, width, height)).toBeGreaterThanOrEqual(12);
        expect(rustCapacity(m, width - 1, height)).toBeLessThan(rustCapacity(m, width, height));
        expect(rustCapacity(m, width, height - 1)).toBeLessThan(rustCapacity(m, width, height));
      }
    }
  });

  it('never shows fewer columns than the backend counted on', () => {
    const m = islandMetrics(12, 0);
    for (let width = 40; width <= 700; width += 0.25) {
      const backend = Math.max(1, rustCapacity(m, width, 52));
      expect(columnsShown(width)).toBeGreaterThanOrEqual(backend);
      expect(columnsShown(width)).toBeLessThanOrEqual(backend + 1);
    }
    // A window that lost a fraction of a pixel to DPI rounding keeps its twelfth column.
    expect(columnsShown(491.6)).toBe(12);
  });
});

describe('Snipa orb', () => {
  beforeEach(() => {
    mockState.settings.island.collapsed = true;
  });

  it('expands on a click that stays put', async () => {
    render(<IslandBar />);
    const orb = await screen.findByRole('button', { name: 'Open Snipa bar' });
    fireEvent.pointerDown(orb, { button: 0, clientX: 20, clientY: 20 });
    fireEvent.pointerMove(orb, { clientX: 22, clientY: 21 });
    fireEvent.pointerUp(orb, { clientX: 22, clientY: 21 });
    fireEvent.click(orb);
    await settle();
    expect(callsTo('set_island_collapsed')).toEqual([{ collapsed: false }]);
    expect(await screen.findByRole('toolbar', { name: 'Snipa' })).toBeInTheDocument();
  });

  it('does not expand when the press was a drag', async () => {
    render(<IslandBar />);
    const orb = await screen.findByRole('button', { name: 'Open Snipa bar' });
    fireEvent.pointerDown(orb, { button: 0, clientX: 20, clientY: 20 });
    fireEvent.pointerMove(orb, { clientX: 24, clientY: 20 });
    fireEvent.pointerMove(orb, { clientX: 60, clientY: 40 });
    fireEvent.pointerUp(orb, { clientX: 60, clientY: 40 });
    fireEvent.click(orb);
    await settle();
    expect(callsTo('set_island_collapsed')).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Open Snipa bar' })).toBeInTheDocument();
  });

  it('expands from the keyboard', async () => {
    const user = userEvent.setup();
    render(<IslandBar />);
    (await screen.findByRole('button', { name: 'Open Snipa bar' })).focus();
    await user.keyboard('{Enter}');
    await waitFor(() => expect(callsTo('set_island_collapsed')).toEqual([{ collapsed: false }]));
  });

  it('follows the collapsed flag from settings', async () => {
    render(<IslandBar />);
    await screen.findByRole('button', { name: 'Open Snipa bar' });
    act(() => emitMock('snipa://settings', { ...mockState.settings, island: { ...mockState.settings.island, collapsed: false } }));
    expect(screen.getByRole('toolbar', { name: 'Snipa' })).toBeInTheDocument();
  });
});

describe('Classic snip options row', () => {
  it('opens below the bar and persists mode and delay', async () => {
    await renderBar();
    expect(screen.queryByRole('group', { name: 'Snip options' })).toBeNull();
    fireEvent.click(button('Snip options'));
    const options = screen.getByRole('group', { name: 'Snip options' });
    expect(button('Snip options')).toHaveAttribute('aria-expanded', 'true');

    const mode = within(options).getByRole('radiogroup', { name: 'Mode' });
    expect(within(mode).getAllByRole('radio').map((r) => r.textContent)).toEqual(['Rectangle', 'Freeform', 'Window', 'Full screen']);
    expect(within(mode).getByRole('radio', { name: 'Rectangle' })).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(within(mode).getByRole('radio', { name: 'Freeform' }));
    await settle();
    expect(callsTo('set_settings').at(-1)!.settings).toMatchObject({ classic: { mode: 'freeform', delayS: 0 } });
    expect(within(mode).getByRole('radio', { name: 'Freeform' })).toHaveAttribute('aria-checked', 'true');

    const delay = within(options).getByRole('radiogroup', { name: 'Delay' });
    expect(within(delay).getAllByRole('radio').map((r) => r.textContent)).toEqual(['None', '3 s', '5 s', '10 s']);
    fireEvent.click(within(delay).getByRole('radio', { name: '5 s' }));
    await settle();
    expect(callsTo('set_settings').at(-1)!.settings).toMatchObject({ classic: { mode: 'freeform', delayS: 5 } });
    expect(mockState.settings.classic).toMatchObject({ mode: 'freeform', delayS: 5 });

    // Pressing the caret again closes the row.
    fireEvent.click(button('Snip options'));
    expect(screen.queryByRole('group', { name: 'Snip options' })).toBeNull();
  });

  it('reports the height the row adds, per layout', async () => {
    await renderBar();
    fireEvent.click(button('Snip options'));
    await settle();
    expect(callsTo('set_island_metrics').at(-1)).toEqual({ metrics: islandMetrics(12, 72) });
    expect(screen.getByRole('group', { name: 'Snip options' })).toHaveAttribute('data-layout', 'words');

    setWidth(252);
    expect(screen.getByRole('group', { name: 'Snip options' })).toHaveAttribute('data-layout', 'icons');
    expect(screen.getByRole('radio', { name: 'Freeform' })).toBeInTheDocument();
    expect(callsTo('set_island_metrics').at(-1)).toEqual({ metrics: islandMetrics(12, 72) });

    setWidth(92);
    expect(screen.getByRole('group', { name: 'Snip options' })).toHaveAttribute('data-layout', 'upright');
    expect(callsTo('set_island_metrics').at(-1)).toEqual({ metrics: islandMetrics(12, 240) });

    fireEvent.click(button('Snip options'));
    expect(callsTo('set_island_metrics').at(-1)).toEqual({ metrics: islandMetrics(12, 0) });
  });

  it('keeps working with icons when the bar is narrow', async () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 252 });
    await renderBar();
    fireEvent.click(button('Snip options'));
    fireEvent.click(screen.getByRole('radio', { name: 'Window' }));
    fireEvent.click(screen.getByRole('radio', { name: '10 s' }));
    await settle();
    expect(mockState.settings.classic).toMatchObject({ mode: 'window', delayS: 10 });
  });

  it('derives the option layout and height from the column count', () => {
    expect(optionsLayout(12)).toBe('words');
    expect(optionsLayout(9)).toBe('words');
    expect(optionsLayout(8)).toBe('icons');
    expect(optionsLayout(4)).toBe('icons');
    expect(optionsLayout(3)).toBe('upright');
    expect(optionsHeight('words')).toBe(72);
    expect(optionsHeight('icons')).toBe(72);
    expect(optionsHeight('upright')).toBe(240);
  });
});
