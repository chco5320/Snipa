import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { mockState, resetMock, setMockHandler } from '../../../src/lib/mock';
import type { HotkeyAction, HotkeyStatus } from '../../../src/lib/types';
import SettingsModal from '../../../src/windows/SettingsModal';
import { keyName, recordKey, recordMouse } from '../../../src/windows/settings/hotkeys';
import { callsTo, openView } from './helpers';

const ev = (key: string, code: string, mods: Partial<Record<'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey', boolean>> = {}) => ({ key, code, ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...mods });

describe('hotkey combos from key events', () => {
  it('writes modifiers in Ctrl, Alt, Shift, Win order, then the key', () => {
    expect(recordKey(ev('n', 'KeyN', { ctrlKey: true, altKey: true }))).toEqual({ type: 'combo', combo: 'Ctrl+Alt+N' });
    expect(recordKey(ev('S', 'KeyS', { shiftKey: true, ctrlKey: true }))).toEqual({ type: 'combo', combo: 'Ctrl+Shift+S' });
    expect(recordKey(ev('F2', 'F2', { metaKey: true, shiftKey: true }))).toEqual({ type: 'combo', combo: 'Shift+Win+F2' });
    expect(recordKey(ev('!', 'Digit1', { ctrlKey: true, altKey: true, shiftKey: true }))).toEqual({ type: 'combo', combo: 'Ctrl+Alt+Shift+1' });
    expect(recordKey(ev(' ', 'Space', { ctrlKey: true, altKey: true }))).toEqual({ type: 'combo', combo: 'Ctrl+Alt+Space' });
  });

  it('uses the physical key, since Ctrl+Alt changes the character on many layouts', () => {
    expect(keyName(ev('@', 'KeyQ', { ctrlKey: true, altKey: true }))).toBe('Q');
    expect(keyName(ev('€', 'KeyE', { ctrlKey: true, altKey: true }))).toBe('E');
    expect(keyName(ev('5', 'Numpad5'))).toBe('Num5');
    expect(keyName(ev('ArrowUp', 'ArrowUp'))).toBe('Up');
    // Without a code (some synthetic events) the key itself is used.
    expect(keyName(ev('k', ''))).toBe('K');
  });

  it('treats bare Esc as cancel and bare Backspace as clear, but binds them with a modifier', () => {
    expect(recordKey(ev('Escape', 'Escape'))).toEqual({ type: 'cancel' });
    expect(recordKey(ev('Backspace', 'Backspace'))).toEqual({ type: 'clear' });
    expect(recordKey(ev('Escape', 'Escape', { ctrlKey: true, altKey: true }))).toEqual({ type: 'combo', combo: 'Ctrl+Alt+Esc' });
    expect(recordKey(ev('Backspace', 'Backspace', { ctrlKey: true }))).toEqual({ type: 'combo', combo: 'Ctrl+Backspace' });
  });

  it('keeps listening on modifiers alone and on a bare key, except Print Screen', () => {
    expect(recordKey(ev('Control', 'ControlLeft', { ctrlKey: true }))).toEqual({ type: 'partial', shown: 'Ctrl', needsModifier: false });
    expect(recordKey(ev('Alt', 'AltLeft', { ctrlKey: true, altKey: true }))).toEqual({ type: 'partial', shown: 'Ctrl+Alt', needsModifier: false });
    expect(recordKey(ev('n', 'KeyN'))).toEqual({ type: 'partial', shown: 'N', needsModifier: true });
    expect(recordKey(ev('PrintScreen', 'PrintScreen'))).toEqual({ type: 'combo', combo: 'PrintScreen' });
  });

  it('records mouse side buttons with or without modifiers and ignores primary/right clicks', () => {
    const mev = (button: number, mods: Partial<Record<'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey', boolean>> = {}) => ({ button, ctrlKey: false, altKey: false, shiftKey: false, metaKey: false, ...mods });
    expect(recordMouse(mev(3))).toEqual({ type: 'combo', combo: 'Mouse4' });
    expect(recordMouse(mev(4))).toEqual({ type: 'combo', combo: 'Mouse5' });
    expect(recordMouse(mev(3, { ctrlKey: true, shiftKey: true }))).toEqual({ type: 'combo', combo: 'Ctrl+Shift+Mouse4' });
    expect(recordMouse(mev(0))).toBeNull();
    expect(recordMouse(mev(1))).toBeNull();
    expect(recordMouse(mev(2))).toBeNull();
  });
});

const status = (action: HotkeyAction, combo: string, patch: Partial<HotkeyStatus> = {}): HotkeyStatus => ({ action, combo, state: combo ? 'registered' : 'unbound', suggestion: null, ...patch });

function seedHotkeys() {
  mockState.hotkeys = [
    status({ kind: 'classic_snip' }, 'Ctrl+Shift+S'),
    status({ kind: 'new_window' }, 'Ctrl+Alt+N'),
    status({ kind: 'capture_window', slot: 2 }, 'Ctrl+Alt+2', { state: 'conflict', suggestion: 'Ctrl+Alt+F2' }),
    status({ kind: 'record_window', slot: 1 }, ''),
    status({ kind: 'quick_context_focus' }, 'Ctrl+K', { state: 'on_demand' }),
    status({ kind: 'close_window' }, 'Ctrl+Alt+Esc'),
  ];
  // The backend answers a rebind with the new statuses.
  setMockHandler('rebind_hotkey', ({ action, combo }) => {
    const id = JSON.stringify(action);
    mockState.hotkeys = mockState.hotkeys.map((h) => (JSON.stringify(h.action) === id ? status(h.action, combo as string) : h));
    return mockState.hotkeys;
  });
}

async function open() {
  openView('view=settings&tab=hotkeys');
  render(<SettingsModal />);
  await screen.findByRole('button', { name: /^Shortcut for Classic snip/ });
}

const recorder = (name: string) => screen.getByRole('button', { name: new RegExp(`^(Shortcut for|Recording a shortcut for) ${name}`) });
const row = (name: string) => recorder(name).closest('.set-hotkey') as HTMLElement;

beforeEach(() => {
  resetMock();
  seedHotkeys();
});

describe('Settings: Hotkeys', () => {
  it('lists one row per action from hotkey_statuses with its state', async () => {
    await open();
    await waitFor(() => expect(callsTo('hotkey_statuses').length).toBeGreaterThan(0));
    expect(recorder('Classic snip')).toHaveTextContent('Ctrl+Shift+S');
    expect(within(row('Classic snip')).getByText('Registered')).toBeInTheDocument();
    expect(within(row('Capture Window 2')).getByText('Conflict')).toBeInTheDocument();
    expect(recorder('Record Window 1')).toHaveTextContent('Not set');
    expect(within(row('Record Window 1')).getAllByText('Not set')).toHaveLength(2);
    expect(within(row('Focus the Quick Context box')).getByText('On demand')).toBeInTheDocument();
    expect(screen.getByText(/Bare Esc is never captured globally/)).toBeInTheDocument();
  });

  it('records a combination from the keyboard, showing it live, and rebinds', async () => {
    await open();
    const rec = recorder('New Window');
    fireEvent.click(rec);
    expect(rec).toHaveTextContent('Press a shortcut');
    fireEvent.keyDown(rec, { key: 'Control', code: 'ControlLeft', ctrlKey: true });
    expect(rec).toHaveTextContent('Ctrl+…');
    fireEvent.keyDown(rec, { key: 'Shift', code: 'ShiftLeft', ctrlKey: true, shiftKey: true });
    expect(rec).toHaveTextContent('Ctrl+Shift+…');
    fireEvent.keyDown(rec, { key: 'W', code: 'KeyW', ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(callsTo('rebind_hotkey')).toEqual([{ action: { kind: 'new_window' }, combo: 'Ctrl+Shift+W' }]));
    await waitFor(() => expect(recorder('New Window')).toHaveTextContent('Ctrl+Shift+W'));
  });

  it('asks for a modifier when a bare key is pressed, without calling the backend', async () => {
    await open();
    const rec = recorder('New Window');
    fireEvent.click(rec);
    fireEvent.keyDown(rec, { key: 'w', code: 'KeyW' });
    expect(screen.getByText(/Hold Ctrl, Alt, Shift or Win/)).toBeInTheDocument();
    expect(callsTo('rebind_hotkey')).toHaveLength(0);
    expect(rec).toHaveAttribute('data-recording');
  });

  it('Esc cancels and leaves the binding alone', async () => {
    await open();
    const rec = recorder('New Window');
    fireEvent.click(rec);
    fireEvent.keyDown(rec, { key: 'Escape', code: 'Escape' });
    expect(rec).toHaveTextContent('Ctrl+Alt+N');
    expect(rec).not.toHaveAttribute('data-recording');
    expect(callsTo('rebind_hotkey')).toHaveLength(0);
  });

  it('Backspace clears the binding', async () => {
    await open();
    const rec = recorder('New Window');
    fireEvent.click(rec);
    fireEvent.keyDown(rec, { key: 'Backspace', code: 'Backspace' });
    await waitFor(() => expect(callsTo('rebind_hotkey')).toEqual([{ action: { kind: 'new_window' }, combo: '' }]));
    await waitFor(() => expect(recorder('New Window')).toHaveTextContent('Not set'));
  });

  it('can bind Ctrl+Alt+Esc, the default for closing a Window', async () => {
    await open();
    const rec = recorder('Classic snip');
    fireEvent.click(rec);
    fireEvent.keyDown(rec, { key: 'Escape', code: 'Escape', ctrlKey: true, altKey: true });
    await waitFor(() => expect(callsTo('rebind_hotkey')[0]).toEqual({ action: { kind: 'classic_snip' }, combo: 'Ctrl+Alt+Esc' }));
  });

  it('shows the conflict message and offers the suggestion the status carries', async () => {
    await open();
    setMockHandler('rebind_hotkey', ({ combo }) => {
      if (combo !== 'Ctrl+Alt+F9') return Promise.reject({ code: 'conflict', message: `${combo as string} is already used by another app` });
      mockState.hotkeys = mockState.hotkeys.map((h) => (h.action.kind === 'new_window' ? status(h.action, 'Ctrl+Alt+F9') : h));
      return mockState.hotkeys;
    });
    // After the failed rebind the backend reports a free alternative for this action.
    setMockHandler('hotkey_statuses', () => mockState.hotkeys.map((h) => (h.action.kind === 'new_window' ? { ...h, suggestion: 'Ctrl+Alt+F9' } : h)));

    const rec = recorder('New Window');
    fireEvent.click(rec);
    fireEvent.keyDown(rec, { key: 'p', code: 'KeyP', ctrlKey: true });
    const alert = await within(row('New Window')).findByRole('alert');
    expect(alert).toHaveTextContent('Ctrl+P is already used by another app');
    expect(recorder('New Window')).toHaveTextContent('Ctrl+Alt+N');

    fireEvent.click(await within(row('New Window')).findByRole('button', { name: 'Use Ctrl+Alt+F9' }));
    await waitFor(() => expect(callsTo('rebind_hotkey')).toHaveLength(2));
    expect(callsTo('rebind_hotkey')[1]).toEqual({ action: { kind: 'new_window' }, combo: 'Ctrl+Alt+F9' });
    await waitFor(() => expect(recorder('New Window')).toHaveTextContent('Ctrl+Alt+F9'));
    expect(within(row('New Window')).queryByRole('alert')).toBeNull();
    expect(within(row('New Window')).queryByRole('button', { name: /^Use / })).toBeNull();
  });

  it('offers a one click rebind for a binding that is already in conflict', async () => {
    await open();
    fireEvent.click(within(row('Capture Window 2')).getByRole('button', { name: 'Use Ctrl+Alt+F2' }));
    await waitFor(() => expect(callsTo('rebind_hotkey')).toEqual([{ action: { kind: 'capture_window', slot: 2 }, combo: 'Ctrl+Alt+F2' }]));
    await waitFor(() => expect(within(row('Capture Window 2')).getByText('Registered')).toBeInTheDocument());
  });

  it('shows an invalid combination error from the backend', async () => {
    await open();
    setMockHandler('rebind_hotkey', () => Promise.reject({ code: 'invalid', message: 'unknown key `;`' }));
    const rec = recorder('Classic snip');
    fireEvent.click(rec);
    fireEvent.keyDown(rec, { key: ';', code: 'Semicolon', ctrlKey: true });
    expect(await within(row('Classic snip')).findByRole('alert')).toHaveTextContent('unknown key `;`');
  });

  it('follows hotkey changes pushed by the backend', async () => {
    await open();
    emitMock('snipa://hotkeys', [status({ kind: 'classic_snip' }, 'PrintScreen')]);
    await waitFor(() => expect(recorder('Classic snip')).toHaveTextContent('PrintScreen'));
    expect(screen.queryByRole('button', { name: /^Shortcut for New Window/ })).toBeNull();
  });

  it('binds both mouse side buttons independently without modifiers', async () => {
    await open();
    const snipRec = recorder('Classic snip');
    fireEvent.click(snipRec);
    fireEvent.mouseDown(snipRec, { button: 3 });
    await waitFor(() => expect(callsTo('rebind_hotkey')[0]).toEqual({ action: { kind: 'classic_snip' }, combo: 'Mouse4' }));
    await waitFor(() => expect(recorder('Classic snip')).toHaveTextContent('Mouse4'));

    const winRec = recorder('New Window');
    fireEvent.click(winRec);
    fireEvent.mouseDown(winRec, { button: 4 });
    await waitFor(() => expect(callsTo('rebind_hotkey')[1]).toEqual({ action: { kind: 'new_window' }, combo: 'Mouse5' }));
    await waitFor(() => expect(recorder('New Window')).toHaveTextContent('Mouse5'));
    expect(recorder('Classic snip')).toHaveTextContent('Mouse4');
  });
});
