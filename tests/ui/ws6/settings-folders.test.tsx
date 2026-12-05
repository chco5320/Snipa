import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { resetMock, mockState } from '../../../src/lib/mock';
import SettingsModal from '../../../src/windows/SettingsModal';
import { describeFolderOutput, MAX_FOLDER_CONTEXT_CHARS } from '../../../src/windows/settings/sections/Folders';
import { callsTo, openView, seedProtocols } from './helpers';

const FOLDER_A = 'C:\\Users\\you\\Documents\\Receipts';
const FOLDER_B = 'C:\\Users\\you\\Pictures\\Raw';

const EMPTY_CONFIG = { actions: { snip: false, text: false, redact: false }, ai: false };

function seedFolders() {
  const receiptsCfg = { actions: { snip: false, text: true, redact: true }, ai: true };
  mockState.settings.folders = [
    { path: FOLDER_A, lastUsed: 200 },
    { path: FOLDER_B, lastUsed: 100 },
  ];
  mockState.folders = [
    { path: FOLDER_A, lastUsed: 200, hasConfig: true, config: receiptsCfg, error: null },
    { path: FOLDER_B, lastUsed: 100, hasConfig: false, config: null, error: null },
  ];
  mockState.folderDocs.set(FOLDER_A, {
    path: FOLDER_A,
    exists: true,
    config: receiptsCfg,
    body: 'Extract merchant, date, and total.\n',
    error: null,
    modifiedAt: 1000,
  });
  mockState.folderDocs.set(FOLDER_B, {
    path: FOLDER_B,
    exists: false,
    config: EMPTY_CONFIG,
    body: '',
    error: null,
    modifiedAt: 0,
  });
}

const contextBox = async () =>
  (await screen.findByRole('textbox', { name: 'Folder context' })) as HTMLTextAreaElement;

describe('Settings → Folders', () => {
  beforeEach(() => {
    resetMock();
    seedProtocols();
    seedFolders();
  });

  afterEach(() => {
    cleanup();
  });

  it('preselects the folder query parameter and displays both configured and unconfigured folders', async () => {
    openView(`view=settings&tab=folders&folder=${encodeURIComponent(FOLDER_B)}`);
    render(<SettingsModal />);

    const select = await screen.findByLabelText<HTMLSelectElement>('Folder');
    await waitFor(() => {
      expect(select.value).toBe(FOLDER_B);
    });
    expect(Array.from(select.options).map((o) => o.value)).toEqual([FOLDER_A, FOLDER_B]);
    expect(screen.getByRole('button', { name: /Create snipa\.md/i })).toBeTruthy();

    fireEvent.change(select, { target: { value: FOLDER_A } });
    await waitFor(async () => {
      expect((await contextBox()).value).toBe('Extract merchant, date, and total.\n');
    });
  });

  it('creates snipa.md for an unconfigured folder', async () => {
    openView(`view=settings&tab=folders&folder=${encodeURIComponent(FOLDER_B)}`);
    render(<SettingsModal />);

    const createBtn = await screen.findByRole('button', { name: /Create snipa\.md/i });
    fireEvent.click(createBtn);

    await waitFor(() => {
      expect(callsTo('create_folder_config')).toEqual([{ path: FOLDER_B }]);
    });
    await waitFor(() => {
      expect(screen.getByLabelText<HTMLInputElement>('Snip').checked).toBe(true);
    });
  });

  it('toggles action flags, saves immediately, and updates the output description', async () => {
    openView(`view=settings&tab=folders&folder=${encodeURIComponent(FOLDER_A)}`);
    render(<SettingsModal />);

    const snipBox = await screen.findByLabelText<HTMLInputElement>('Snip');
    const textBox = screen.getByLabelText<HTMLInputElement>('Text');
    const redactBox = screen.getByLabelText<HTMLInputElement>('Redact');
    const aiSwitch = screen.getByRole('switch', { name: 'AI' });

    await waitFor(() => {
      expect(snipBox.checked).toBe(false);
      expect(textBox.checked).toBe(true);
      expect(redactBox.checked).toBe(true);
      expect(aiSwitch.getAttribute('aria-checked')).toBe('true');
    });

    expect(document.body.textContent).toContain(
      describeFolderOutput({ actions: { snip: false, text: true, redact: true }, ai: true }),
    );

    fireEvent.click(snipBox);
    await waitFor(() => {
      expect(callsTo('save_folder_config').length).toBeGreaterThanOrEqual(1);
    });
    expect(callsTo('save_folder_config').at(-1)).toMatchObject({
      path: FOLDER_A,
      config: { actions: { snip: true, text: true, redact: true }, ai: true },
    });

    fireEvent.click(aiSwitch);
    await waitFor(() => {
      expect(callsTo('save_folder_config').at(-1)).toMatchObject({
        path: FOLDER_A,
        config: { actions: { snip: true, text: true, redact: true }, ai: false },
      });
    });
    expect(document.body.textContent).toContain(
      describeFolderOutput({ actions: { snip: true, text: true, redact: true }, ai: false }),
    );
  });

  it('saves folder context on Save button and Ctrl+S, and blocks over-8000 chars', async () => {
    openView(`view=settings&tab=folders&folder=${encodeURIComponent(FOLDER_A)}`);
    render(<SettingsModal />);

    const textarea = await contextBox();
    await waitFor(() => expect(textarea.value).toContain('Extract merchant'));

    fireEvent.change(textarea, { target: { value: 'Summarize invoice lines.\n' } });
    const saveBtn = screen.getByRole('button', { name: /^Save$/i });
    fireEvent.click(saveBtn);

    await waitFor(() => {
      expect(callsTo('save_folder_config').at(-1)).toMatchObject({
        path: FOLDER_A,
        body: 'Summarize invoice lines.\n',
      });
    });

    fireEvent.change(textarea, { target: { value: 'Updated via shortcut.\n' } });
    fireEvent.keyDown(textarea, { key: 's', ctrlKey: true });
    await waitFor(() => {
      expect(callsTo('save_folder_config').at(-1)).toMatchObject({
        path: FOLDER_A,
        body: 'Updated via shortcut.\n',
      });
    });

    const tooLong = 'x'.repeat(MAX_FOLDER_CONTEXT_CHARS + 1);
    fireEvent.change(textarea, { target: { value: tooLong } });
    expect((screen.getByRole('button', { name: /^Save$/i }) as HTMLButtonElement).disabled).toBe(true);
    expect(document.body.textContent).toMatch(/8,?001\s*\/\s*8,?000/);
  });

  it('blocks edits on malformed snipa.md and reloads on Reload click', async () => {
    mockState.folderDocs.set(FOLDER_A, {
      path: FOLDER_A,
      exists: true,
      config: EMPTY_CONFIG,
      body: '',
      error: 'Invalid YAML frontmatter on line 2',
      modifiedAt: 1000,
    });

    openView(`view=settings&tab=folders&folder=${encodeURIComponent(FOLDER_A)}`);
    render(<SettingsModal />);

    await screen.findByText(/Invalid YAML frontmatter on line 2/);
    expect(screen.getByLabelText<HTMLInputElement>('Snip').disabled).toBe(true);
    expect((screen.getByRole('button', { name: /^Save$/i }) as HTMLButtonElement).disabled).toBe(true);

    mockState.folderDocs.set(FOLDER_A, {
      path: FOLDER_A,
      exists: true,
      config: { actions: { snip: true, text: false, redact: false }, ai: false },
      body: 'Fixed\n',
      error: null,
      modifiedAt: 2000,
    });
    fireEvent.click(screen.getByRole('button', { name: /^Reload$/i }));
    await waitFor(() => {
      expect((screen.getByRole('textbox', { name: 'Folder context' }) as HTMLTextAreaElement).value).toBe('Fixed\n');
    });
    expect(screen.getByLabelText<HTMLInputElement>('Snip').disabled).toBe(false);
  });

  it('detects external changes on focus while dirty and offers Load new version / Keep my edits', async () => {
    openView(`view=settings&tab=folders&folder=${encodeURIComponent(FOLDER_A)}`);
    render(<SettingsModal />);

    const textarea = await contextBox();
    await waitFor(() => expect(textarea.value).toContain('Extract merchant'));

    fireEvent.change(textarea, { target: { value: 'Local unsaved draft\n' } });

    mockState.folderDocs.set(FOLDER_A, {
      path: FOLDER_A,
      exists: true,
      config: { actions: { snip: false, text: true, redact: true }, ai: true },
      body: 'Changed externally on disk\n',
      error: null,
      modifiedAt: 9999,
    });

    fireEvent(window, new Event('focus'));
    await screen.findByText(/changed on disk/i);

    fireEvent.click(screen.getByRole('button', { name: /Keep my edits/i }));
    expect(textarea.value).toBe('Local unsaved draft\n');

    mockState.folderDocs.set(FOLDER_A, {
      path: FOLDER_A,
      exists: true,
      config: { actions: { snip: false, text: true, redact: true }, ai: true },
      body: 'Second external version\n',
      error: null,
      modifiedAt: 12000,
    });
    fireEvent(window, new Event('focus'));
    await screen.findByText(/changed on disk/i);
    fireEvent.click(screen.getByRole('button', { name: /Load the new version/i }));
    await waitFor(() => {
      expect(textarea.value).toBe('Second external version\n');
    });
  });

  it('invokes Open in Explorer and Forget folder', async () => {
    openView(`view=settings&tab=folders&folder=${encodeURIComponent(FOLDER_A)}`);
    render(<SettingsModal />);

    await screen.findByLabelText('Folder');
    fireEvent.click(screen.getByRole('button', { name: /Open in Explorer/i }));
    await waitFor(() => {
      expect(callsTo('open_folder')).toEqual([{ path: FOLDER_A }]);
    });

    fireEvent.click(screen.getByRole('button', { name: /Forget folder/i }));
    await waitFor(() => {
      expect(callsTo('forget_folder')).toEqual([{ path: FOLDER_A }]);
    });
  });
});
