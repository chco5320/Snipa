import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { mockState, resetMock } from '../../../src/lib/mock';
import type { QuickContextEvent } from '../../../src/lib/types';
import QuickContext, { FADE_MS } from '../../../src/windows/QuickContext';
import { callsTo, openView } from './helpers';

const show = (patch: Partial<Extract<QuickContextEvent, { type: 'show' }>> = {}): QuickContextEvent => ({
  type: 'show', windowId: 1, color: '#9ccbf2', seconds: 5, hint: 'Ctrl+K', ...patch,
});

/** Advance the fake clock (timers, animation frames and `performance.now()` together). */
const advance = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const emit = (ev: QuickContextEvent) => act(() => emitMock('snipa://quick-context', ev));

const box = () => document.querySelector<HTMLElement>('.qc');
const hint = (which: 'shortcut' | 'prompt') => document.querySelector<HTMLElement>(`[data-hint="${which}"]`)!;
const active = (which: 'shortcut' | 'prompt') => hint(which).dataset.active === 'true';
const input = () => screen.getByRole('textbox', { name: 'Add context' });

async function mount() {
  const view = render(<QuickContext />);
  await advance(0);
  return view;
}

beforeEach(() => {
  resetMock();
  openView('view=quick-context&id=1');
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe('Quick-Context countdown', () => {
  it('paints nothing until a capture fires', async () => {
    await mount();
    expect(box()).toBeNull();
    expect(callsTo('get_quick_context')).toEqual([{ windowId: 1 }]);
  });

  it('shows the shortcut for the first half and "Add context..." for the second', async () => {
    await mount();
    emit(show());
    expect(box()).toHaveAttribute('data-phase', 'counting');
    expect(hint('shortcut')).toHaveTextContent('Ctrl+K');
    expect(hint('shortcut').querySelector('kbd')).not.toBeNull();
    expect(active('shortcut')).toBe(true);
    expect(active('prompt')).toBe(false);

    await advance(2499);
    expect(active('shortcut')).toBe(true);
    expect(active('prompt')).toBe(false);

    await advance(1);
    expect(active('shortcut')).toBe(false);
    expect(active('prompt')).toBe(true);
    expect(hint('prompt')).toHaveTextContent('Add context...');
  });

  it('depletes the ring with elapsed time', async () => {
    await mount();
    emit(show());
    const arc = document.querySelector<SVGCircleElement>('.qc-ring__arc')!;
    const length = Number(arc.getAttribute('stroke-dasharray'));
    await advance(2500);
    expect(Number(arc.style.strokeDashoffset) / length).toBeCloseTo(0.5, 1);
    await advance(2000);
    expect(Number(arc.style.strokeDashoffset) / length).toBeCloseTo(0.9, 1);
  });

  it('fades at 5 s and reports the dismissal exactly once', async () => {
    await mount();
    emit(show());
    await advance(4999);
    expect(box()).toHaveAttribute('data-phase', 'counting');
    expect(callsTo('qc_dismiss')).toHaveLength(0);

    await advance(1);
    expect(box()).toHaveAttribute('data-phase', 'leaving');
    expect(callsTo('qc_dismiss')).toHaveLength(0);

    await advance(FADE_MS);
    expect(box()).toBeNull();
    expect(callsTo('qc_dismiss')).toEqual([{ windowId: 1 }]);

    await advance(20_000);
    expect(callsTo('qc_dismiss')).toHaveLength(1);
    expect(callsTo('qc_engage')).toHaveLength(0);
  });

  it('splits a custom duration at its own half', async () => {
    await mount();
    emit(show({ seconds: 8 }));
    await advance(3999);
    expect(active('shortcut')).toBe(true);
    await advance(1);
    expect(active('prompt')).toBe(true);
    await advance(3999);
    expect(box()).toHaveAttribute('data-phase', 'counting');
    await advance(1 + FADE_MS);
    expect(callsTo('qc_dismiss')).toHaveLength(1);
  });

  it('picks up a countdown that started before the window loaded', async () => {
    mockState.quickContext.set(1, show({ hint: 'Ctrl+J' }));
    await mount();
    expect(box()).toHaveAttribute('data-phase', 'counting');
    expect(hint('shortcut')).toHaveTextContent('Ctrl+J');
  });

  it('restarts everything on a new show while visible', async () => {
    await mount();
    emit(show());
    await advance(3000);
    expect(active('prompt')).toBe(true);
    emit(show());
    expect(active('shortcut')).toBe(true);
    await advance(4999);
    expect(callsTo('qc_dismiss')).toHaveLength(0);
    await advance(1 + FADE_MS);
    expect(callsTo('qc_dismiss')).toHaveLength(1);
  });

  it('ignores events for another Window', async () => {
    await mount();
    emit(show({ windowId: 2 }));
    expect(box()).toBeNull();
    emit(show());
    emit({ type: 'hide', windowId: 2 });
    expect(box()).toHaveAttribute('data-phase', 'counting');
  });

  it('fades out on hide without reporting a dismissal', async () => {
    await mount();
    emit(show());
    await advance(1000);
    emit({ type: 'hide', windowId: 1 });
    expect(box()).toHaveAttribute('data-phase', 'leaving');
    await advance(FADE_MS);
    expect(box()).toBeNull();
    await advance(10_000);
    expect(callsTo('qc_dismiss')).toHaveLength(0);
  });

  it('shows the prompt throughout when no shortcut is bound', async () => {
    await mount();
    emit(show({ hint: '' }));
    expect(active('prompt')).toBe(true);
    expect(active('shortcut')).toBe(false);
  });
});

describe('Quick-Context engaged', () => {
  it('a click stops the countdown, engages once and focuses the input', async () => {
    await mount();
    emit(show());
    await advance(1000);
    fireEvent.pointerDown(box()!, { button: 0 });
    expect(box()).toHaveAttribute('data-phase', 'engaged');
    expect(document.querySelector('.qc-ring__arc')).toBeNull();
    expect(callsTo('qc_engage')).toEqual([{ windowId: 1 }]);
    expect(input()).toHaveFocus();
    expect(active('prompt')).toBe(true);

    fireEvent.pointerDown(box()!, { button: 0 });
    expect(callsTo('qc_engage')).toHaveLength(1);

    await advance(30_000);
    expect(box()).toHaveAttribute('data-phase', 'engaged');
    expect(callsTo('qc_dismiss')).toHaveLength(0);
  });

  it('the focus hotkey focuses the input without calling qcEngage', async () => {
    await mount();
    emit(show());
    await advance(1000);
    emit({ type: 'focus', windowId: 1 });
    expect(box()).toHaveAttribute('data-phase', 'engaged');
    expect(input()).toHaveFocus();
    expect(callsTo('qc_engage')).toHaveLength(0);
    await advance(30_000);
    expect(callsTo('qc_dismiss')).toHaveLength(0);
  });

  it('Enter submits the typed text and shows nothing further', async () => {
    await mount();
    emit(show());
    fireEvent.pointerDown(box()!, { button: 0 });
    fireEvent.change(input(), { target: { value: '  only the red line ' } });
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(callsTo('qc_submit')).toEqual([{ windowId: 1, text: 'only the red line' }]);
    expect(callsTo('qc_dismiss')).toHaveLength(0);
    expect(box()).toBeNull();
    await advance(30_000);
    expect(callsTo('qc_dismiss')).toHaveLength(0);
  });

  it('Enter with no text dismisses', async () => {
    await mount();
    emit(show());
    fireEvent.pointerDown(box()!, { button: 0 });
    fireEvent.keyDown(input(), { key: 'Enter' });
    expect(callsTo('qc_submit')).toHaveLength(0);
    expect(callsTo('qc_dismiss')).toEqual([{ windowId: 1 }]);
    expect(box()).toBeNull();
  });

  it('Esc dismisses and drops the typed text', async () => {
    await mount();
    emit(show());
    fireEvent.pointerDown(box()!, { button: 0 });
    fireEvent.change(input(), { target: { value: 'never mind' } });
    fireEvent.keyDown(input(), { key: 'Escape' });
    expect(callsTo('qc_dismiss')).toEqual([{ windowId: 1 }]);
    expect(callsTo('qc_submit')).toHaveLength(0);
    expect(box()).toBeNull();

    emit(show());
    expect(input()).toHaveValue('');
  });

  it('typing replaces the hint', async () => {
    await mount();
    emit(show());
    fireEvent.pointerDown(box()!, { button: 0 });
    fireEvent.change(input(), { target: { value: 'a' } });
    expect(document.querySelector('.qc-hint')).toBeNull();
  });
});
