import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { mockState, resetMock, setMockHandler } from '../../../src/lib/mock';
import type { Settings } from '../../../src/lib/types';
import SettingsModal from '../../../src/windows/SettingsModal';
import { protocolSlug } from '../../../src/windows/settings/sections/Protocols';
import { callsTo, lastSettings, openView, seedProtocols } from './helpers';

const FAST = '# Fast Answer\n\nAnswer first, in one to three lines.\n';

async function open() {
  openView('view=settings&tab=protocols');
  render(<SettingsModal />);
  return (await screen.findByRole('textbox', { name: 'Fast Answer protocol text' })) as HTMLTextAreaElement;
}

const item = (title: string) => within(screen.getByRole('listbox', { name: 'Protocols' })).getByRole('button', { name: new RegExp(`^${title}`) });
const editor = (title: string) => screen.findByRole('textbox', { name: `${title} protocol text` }) as Promise<HTMLTextAreaElement>;
/** An edit made outside Snipa: the file changes and the watcher reports the new list. */
function externalEdit(name: string, text: string) {
  mockState.protocolText.set(name, text);
  mockState.protocols = mockState.protocols.map((p) => (p.name === name ? { ...p, modifiedAt: p.modifiedAt + 1000 } : p));
  emitMock('snipa://protocols', mockState.protocols);
}

beforeEach(() => {
  resetMock();
  seedProtocols();
});

describe('protocol file names', () => {
  it('turns a typed name into a file stem', () => {
    expect(protocolSlug('Meeting notes')).toBe('meeting-notes');
    expect(protocolSlug('  Résumé / CV (v2)  ')).toBe('r-sum-cv-v2');
    expect(protocolSlug('***')).toBe('');
  });
});

describe('Settings: Protocols', () => {
  it('lists protocols from list_protocols and opens the default one in a monospace editor', async () => {
    const text = await open();
    await waitFor(() => expect(callsTo('list_protocols').length).toBeGreaterThan(0));
    expect(within(screen.getByRole('listbox', { name: 'Protocols' })).getAllByRole('option').map((o) => o.textContent)).toEqual(['Fast Answer', 'Explain', 'Extract Table', 'Fix Error', 'Translate']);
    expect(text).toHaveValue(FAST);
    expect(text).toHaveClass('mono');
    expect(callsTo('read_protocol')).toContainEqual({ name: 'fast-answer' });
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
  });

  it('sets the default protocol', async () => {
    await open();
    fireEvent.change(screen.getByLabelText('Default protocol'), { target: { value: 'translate' } });
    await waitFor(() => expect(lastSettings<Settings>()?.defaultProtocol).toBe('translate'));
  });

  it('saves edited Markdown with write_protocol', async () => {
    const text = await open();
    fireEvent.change(text, { target: { value: `${FAST}Be blunt.\n` } });
    expect(within(item('Fast Answer')).getByRole('img', { name: 'Unsaved changes' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(callsTo('write_protocol')).toEqual([{ name: 'fast-answer', content: `${FAST}Be blunt.\n` }]));
    expect(await screen.findByText('Saved')).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled());
    expect(within(item('Fast Answer')).queryByRole('img', { name: 'Unsaved changes' })).toBeNull();
    expect(screen.queryByRole('alert')).toBeNull();
    expect(text).toHaveValue(`${FAST}Be blunt.\n`);
  });

  it('keeps unsaved text when another protocol is opened and back', async () => {
    const text = await open();
    fireEvent.change(text, { target: { value: 'draft in progress' } });
    fireEvent.click(item('Explain'));
    expect(await editor('Explain')).toHaveValue('# Explain\n\nAnswer first, in one to three lines.\n');
    fireEvent.click(item('Fast Answer'));
    expect(await editor('Fast Answer')).toHaveValue('draft in progress');
  });

  it('creates a new protocol from a name with starter text and opens it', async () => {
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'New protocol' }));
    fireEvent.change(screen.getByLabelText('New protocol name'), { target: { value: 'Meeting notes' } });
    fireEvent.click(screen.getByRole('button', { name: 'Create' }));
    await waitFor(() => expect(callsTo('write_protocol')).toHaveLength(1));
    const [{ name, content }] = callsTo('write_protocol') as Array<{ name: string; content: string }>;
    expect(name).toBe('meeting-notes');
    expect(content).toMatch(/^# Meeting notes\n\n\S/);
    const text = await screen.findByRole('textbox', { name: 'meeting-notes protocol text' });
    expect(text).toHaveValue(content);
    expect(screen.getByText('Custom')).toBeInTheDocument();
    expect(screen.getByText('Created meeting-notes.md')).toBeInTheDocument();
  });

  it('refuses an empty or duplicate name', async () => {
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'New protocol' }));
    const name = screen.getByLabelText('New protocol name');
    fireEvent.change(name, { target: { value: 'Fast answer' } });
    fireEvent.submit(name.closest('form')!);
    expect(await screen.findByText('A protocol named fast-answer already exists.')).toBeInTheDocument();
    fireEvent.change(name, { target: { value: '!!!' } });
    fireEvent.submit(name.closest('form')!);
    expect(await screen.findByText(/at least one letter or number/)).toBeInTheDocument();
    expect(callsTo('write_protocol')).toHaveLength(0);
  });

  it('deletes a custom protocol after confirming; built in ones offer Reset instead', async () => {
    mockState.protocols.push({ name: 'mine', title: 'Mine', builtin: false, modifiedAt: 5 });
    mockState.protocolText.set('mine', '# Mine\n');
    await open();
    expect(screen.queryByRole('button', { name: 'Delete' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Reset' })).toBeInTheDocument();

    fireEvent.click(item('Mine'));
    await editor('Mine');
    expect(screen.queryByRole('button', { name: 'Reset' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
    expect(callsTo('delete_protocol')).toHaveLength(0);
    fireEvent.click(screen.getByRole('button', { name: 'Delete this protocol' }));
    await waitFor(() => expect(callsTo('delete_protocol')).toEqual([{ name: 'mine' }]));
    await waitFor(() => expect(within(screen.getByRole('listbox', { name: 'Protocols' })).queryByText('Mine')).toBeNull());
    expect(await editor('Fast Answer')).toHaveValue(FAST);
  });

  it('resets a built in protocol to its original text after confirming', async () => {
    mockState.protocolText.set('fast-answer', '# Fast Answer\n\nMy rewrite.\n');
    setMockHandler('reset_protocol', ({ name }) => void mockState.protocolText.set(name as string, FAST));
    const text = await open();
    expect(text).toHaveValue('# Fast Answer\n\nMy rewrite.\n');
    fireEvent.click(screen.getByRole('button', { name: 'Reset' }));
    expect(callsTo('reset_protocol')).toHaveLength(0);
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    fireEvent.click(screen.getByRole('button', { name: 'Reset' }));
    fireEvent.click(screen.getByRole('button', { name: 'Reset to the original text' }));
    await waitFor(() => expect(callsTo('reset_protocol')).toEqual([{ name: 'fast-answer' }]));
    await waitFor(() => expect(text).toHaveValue(FAST));
    expect(screen.getByText('Reset to the original text')).toBeInTheDocument();
  });

  it('opens the protocols folder', async () => {
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Open folder' }));
    expect(callsTo('open_protocols_folder')).toHaveLength(1);
  });

  it('reloads an external edit when nothing is unsaved', async () => {
    const text = await open();
    externalEdit('fast-answer', '# Fast Answer\n\nEdited in VS Code.\n');
    await waitFor(() => expect(text).toHaveValue('# Fast Answer\n\nEdited in VS Code.\n'));
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
  });

  it('does not silently discard unsaved text when the file changes on disk', async () => {
    const text = await open();
    fireEvent.change(text, { target: { value: 'my unsaved text' } });
    externalEdit('fast-answer', 'their new text');
    const banner = await screen.findByRole('alert');
    expect(banner).toHaveTextContent('This file changed on disk while you were editing it.');
    expect(text).toHaveValue('my unsaved text');

    fireEvent.click(within(banner).getByRole('button', { name: 'Keep my text' }));
    expect(text).toHaveValue('my unsaved text');
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByRole('button', { name: 'Save' })).toBeEnabled();

    externalEdit('fast-answer', 'their newest text');
    fireEvent.click(within(await screen.findByRole('alert')).getByRole('button', { name: 'Load the new version' }));
    expect(text).toHaveValue('their newest text');
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
  });

  it('keeps unsaved text when its file is deleted on disk, and can save it back', async () => {
    mockState.protocols.push({ name: 'mine', title: 'Mine', builtin: false, modifiedAt: 5 });
    mockState.protocolText.set('mine', '# Mine\n');
    await open();
    fireEvent.click(item('Mine'));
    const text = await editor('Mine');
    fireEvent.change(text, { target: { value: '# Mine\n\nUnsaved.\n' } });

    mockState.protocols = mockState.protocols.filter((p) => p.name !== 'mine');
    emitMock('snipa://protocols', mockState.protocols);
    const banner = await screen.findByRole('alert');
    expect(banner).toHaveTextContent('This file was deleted on disk');
    expect(screen.getByRole('textbox', { name: 'mine protocol text' })).toHaveValue('# Mine\n\nUnsaved.\n');

    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(callsTo('write_protocol')).toEqual([{ name: 'mine', content: '# Mine\n\nUnsaved.\n' }]));
    await waitFor(() => expect(screen.queryByRole('alert')).toBeNull());
  });
});
