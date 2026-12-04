import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { mockState, resetMock, setMockHandler } from '../../../src/lib/mock';
import SnipToast, { TOAST_MS, TOAST_NOTE_MS, TOAST_RESUME_MS } from '../../../src/windows/SnipToast';
import { callsTo, openView, seedSnip } from './helpers';

/** Let pending promises and timers run for `ms` of fake time. */
const tick = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

async function open() {
  render(<SnipToast />);
  await tick(0);
  return screen.getByRole('group', { name: 'New snip' });
}

const dismissed = () => callsTo('dismiss_toast').length;

beforeEach(() => {
  vi.useFakeTimers();
  resetMock();
  openView('view=toast');
  mockState.toast = { snip: seedSnip(3, { width: 640, height: 360 }) };
});
afterEach(() => vi.useRealTimers());

describe('SnipToast', () => {
  it('shows the snip from get_toast with its thumbnail and four actions', async () => {
    const toast = await open();
    expect(callsTo('get_toast')).toHaveLength(1);
    expect(toast.querySelector('img')).toHaveAttribute('src', '/media/snips/3.png');
    expect(screen.getByText('640 × 360')).toBeInTheDocument();
    expect(screen.getByText('Copied to clipboard')).toBeInTheDocument();
    for (const name of ['Edit', 'Copy text', 'Pin', 'Ask AI', 'Dismiss']) expect(screen.getByRole('button', { name })).toBeInTheDocument();
  });

  it('renders nothing when there is no toast to show', async () => {
    mockState.toast = null;
    const { container } = render(<SnipToast />);
    await tick(0);
    expect(container).toBeEmptyDOMElement();
    await tick(TOAST_MS * 2);
    expect(dismissed()).toBe(0);
  });

  it('dismisses itself after six seconds', async () => {
    await open();
    expect(TOAST_MS).toBe(6000);
    await tick(TOAST_MS - 1);
    expect(dismissed()).toBe(0);
    expect(screen.getByRole('group', { name: 'New snip' })).toBeInTheDocument();
    await tick(1);
    expect(dismissed()).toBe(1);
    expect(screen.queryByRole('group', { name: 'New snip' })).toBeNull();
  });

  it('pauses while hovered and leaves soon after the pointer does', async () => {
    const toast = await open();
    await tick(5000);
    fireEvent.pointerEnter(toast);
    await tick(60_000);
    expect(dismissed()).toBe(0);
    fireEvent.pointerLeave(toast);
    // One second was left; the toast still stays long enough not to vanish under the hand.
    await tick(TOAST_RESUME_MS - 1);
    expect(dismissed()).toBe(0);
    await tick(1);
    expect(dismissed()).toBe(1);
  });

  it('keeps the time that was left when it is more than the minimum', async () => {
    const toast = await open();
    await tick(1000);
    fireEvent.pointerEnter(toast);
    await tick(10_000);
    fireEvent.pointerLeave(toast);
    await tick(4999);
    expect(dismissed()).toBe(0);
    await tick(1);
    expect(dismissed()).toBe(1);
  });

  it('pauses while keyboard focus is inside it', async () => {
    await open();
    const edit = screen.getByRole('button', { name: 'Edit' });
    fireEvent.focus(edit);
    await tick(30_000);
    expect(dismissed()).toBe(0);
    // Focus moving between its own buttons is still inside the toast.
    fireEvent.blur(edit, { relatedTarget: screen.getByRole('button', { name: 'Pin' }) });
    await tick(30_000);
    expect(dismissed()).toBe(0);
    fireEvent.blur(screen.getByRole('button', { name: 'Pin' }), { relatedTarget: null });
    await tick(TOAST_MS);
    expect(dismissed()).toBe(1);
  });

  it('a newer snip replaces the old one and restarts the clock', async () => {
    await open();
    await tick(5000);
    act(() => emitMock('snipa://toast', { snip: seedSnip(4, { width: 100, height: 80 }) }));
    expect(screen.getByText('100 × 80')).toBeInTheDocument();
    expect(screen.getByRole('group', { name: 'New snip' }).querySelector('img')).toHaveAttribute('src', '/media/snips/4.png');
    await tick(TOAST_MS - 1);
    expect(dismissed()).toBe(0);
    await tick(1);
    expect(dismissed()).toBe(1);
    // A snip arriving after the toast has gone brings it back.
    act(() => emitMock('snipa://toast', { snip: seedSnip(5) }));
    expect(screen.getByRole('group', { name: 'New snip' })).toBeInTheDocument();
  });

  it.each([['Edit', 'open_editor'], ['Pin', 'pin_snip'], ['Ask AI', 'ask_ai_snip']])('%s runs its command for this snip, then dismisses', async (name, cmd) => {
    await open();
    fireEvent.click(screen.getByRole('button', { name }));
    await tick(0);
    expect(callsTo(cmd)).toEqual([{ snipId: 3 }]);
    expect(dismissed()).toBe(1);
    expect(mockState.calls.map(([c]) => c).filter((c) => c === cmd || c === 'dismiss_toast')).toEqual([cmd, 'dismiss_toast']);
    expect(screen.queryByRole('group', { name: 'New snip' })).toBeNull();
  });

  it('the thumbnail also opens the editor', async () => {
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Edit snip' }));
    await tick(0);
    expect(callsTo('open_editor')).toEqual([{ snipId: 3 }]);
  });

  it('Copy text runs OCR, copies, confirms with "Copied", then dismisses', async () => {
    setMockHandler('ocr_snip', () => ({ text: ' Hello from the snip \n', lines: [], language: 'en-US' }));
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Copy text' }));
    await tick(0);
    expect(callsTo('ocr_snip')).toEqual([{ snipId: 3 }]);
    expect(callsTo('copy_text')).toEqual([{ text: 'Hello from the snip' }]);
    expect(screen.getByRole('status')).toHaveTextContent('Copied');
    expect(dismissed()).toBe(0);
    await tick(TOAST_NOTE_MS);
    expect(dismissed()).toBe(1);
  });

  it('Copy text says "No text found" and copies nothing when the snip has no text', async () => {
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Copy text' }));
    await tick(0);
    expect(screen.getByRole('status')).toHaveTextContent('No text found');
    expect(callsTo('copy_text')).toHaveLength(0);
    await tick(TOAST_NOTE_MS);
    expect(dismissed()).toBe(1);
  });

  it('keeps the toast and shows the error when an action fails', async () => {
    setMockHandler('pin_snip', () => Promise.reject({ code: 'internal', message: 'The pin window could not be created' }));
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Pin' }));
    await tick(0);
    expect(screen.getByRole('status')).toHaveTextContent('The pin window could not be created');
    expect(dismissed()).toBe(0);
    expect(screen.getByRole('button', { name: 'Pin' })).toBeEnabled();
  });

  it('the close button dismisses at once', async () => {
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(dismissed()).toBe(1);
    expect(screen.queryByRole('group', { name: 'New snip' })).toBeNull();
    await tick(TOAST_MS * 2);
    expect(dismissed()).toBe(1);
  });
});
