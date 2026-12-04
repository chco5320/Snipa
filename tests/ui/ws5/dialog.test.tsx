import { act, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { mockState, resetMock } from '../../../src/lib/mock';
import type { DialogRequest } from '../../../src/lib/types';
import DialogWindow from '../../../src/windows/DialogWindow';
import { callsTo, openView, settle } from './helpers';

const fullscreen: DialogRequest = {
  id: 'fs-1', kind: 'fullscreen_confirm', title: 'Enter Full Screen',
  body: 'Are you sure you want to enter Full Screen? Your current windows will not be saved.',
  confirmLabel: 'Continue', cancelLabel: 'No',
};

async function mount(request: DialogRequest | null = fullscreen) {
  mockState.dialog = request;
  const view = render(<DialogWindow />);
  await settle();
  return view;
}

beforeEach(() => {
  resetMock();
  openView('view=dialog');
});

describe('Dialog window', () => {
  it('shows the request with the labels the backend sent', async () => {
    await mount();
    const dialog = screen.getByRole('alertdialog', { name: 'Enter Full Screen' });
    expect(dialog).toHaveAccessibleDescription(fullscreen.body);
    expect(screen.getByRole('button', { name: 'Continue' })).toHaveClass('btn--primary');
    expect(screen.getByRole('button', { name: 'No' })).not.toHaveClass('btn--primary');
    expect(document.querySelectorAll('.btn--primary')).toHaveLength(1);
    expect(callsTo('get_dialog')).toHaveLength(1);
  });

  it('paints nothing when there is no request', async () => {
    await mount(null);
    expect(screen.queryByRole('alertdialog')).toBeNull();
    fireEvent.keyDown(document, { key: 'Enter' });
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(callsTo('dialog_respond')).toHaveLength(0);
  });

  it('the confirm button confirms', async () => {
    await mount();
    fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
    expect(callsTo('dialog_respond')).toEqual([{ id: 'fs-1', confirmed: true }]);
    expect(screen.queryByRole('alertdialog')).toBeNull();
  });

  it('the cancel button cancels', async () => {
    await mount();
    fireEvent.click(screen.getByRole('button', { name: 'No' }));
    expect(callsTo('dialog_respond')).toEqual([{ id: 'fs-1', confirmed: false }]);
  });

  it('Enter confirms', async () => {
    const user = userEvent.setup();
    await mount();
    expect(screen.getByRole('button', { name: 'Continue' })).toHaveFocus();
    await user.keyboard('{Enter}');
    expect(callsTo('dialog_respond')).toEqual([{ id: 'fs-1', confirmed: true }]);
  });

  it('Enter confirms even when focus is not on a button', async () => {
    await mount();
    (document.activeElement as HTMLElement).blur();
    fireEvent.keyDown(document, { key: 'Enter' });
    expect(callsTo('dialog_respond')).toEqual([{ id: 'fs-1', confirmed: true }]);
  });

  it('Enter on the focused cancel button cancels', async () => {
    const user = userEvent.setup();
    await mount();
    await user.tab();
    expect(screen.getByRole('button', { name: 'No' })).toHaveFocus();
    await user.keyboard('{Enter}');
    expect(callsTo('dialog_respond')).toEqual([{ id: 'fs-1', confirmed: false }]);
  });

  it('Esc cancels, and a second key does not answer twice', async () => {
    await mount();
    fireEvent.keyDown(document, { key: 'Escape' });
    fireEvent.keyDown(document, { key: 'Escape' });
    fireEvent.keyDown(document, { key: 'Enter' });
    expect(callsTo('dialog_respond')).toEqual([{ id: 'fs-1', confirmed: false }]);
  });

  it('shows a request that arrives as an event', async () => {
    await mount(null);
    act(() => emitMock('snipa://dialog', {
      id: 'hw-1', kind: 'hardware_permission', title: 'Check this PC',
      body: 'Allow Snipa to check your CPU, RAM, and GPU encoder specs to calculate the maximum safe recording length for this PC?',
      confirmLabel: 'Allow Hardware Check', cancelLabel: 'Use Standard Laptop Defaults',
    }));
    expect(screen.getByRole('alertdialog', { name: 'Check this PC' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Allow Hardware Check' })).toHaveFocus();
    fireEvent.click(screen.getByRole('button', { name: 'Use Standard Laptop Defaults' }));
    expect(callsTo('dialog_respond')).toEqual([{ id: 'hw-1', confirmed: false }]);
  });
});
