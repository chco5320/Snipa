import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { mockState, resetMock, setMockHandler } from '../../../src/lib/mock';
import type { Settings } from '../../../src/lib/types';
import SettingsModal from '../../../src/windows/SettingsModal';
import { callsTo, lastSettings, openView } from './helpers';

const sent = () => lastSettings<Settings>();
const card = (name: string) => screen.getByRole('region', { name });

async function open() {
  openView('view=settings&tab=providers');
  render(<SettingsModal />);
  await screen.findByRole('region', { name: 'Google Gemini' });
}

beforeEach(() => {
  resetMock();
  // Readiness follows the vault, as it does in the real backend.
  setMockHandler('provider_statuses', () => mockState.providers.map((p) => {
    const hasKey = mockState.secrets.has(p.id);
    return p.id === 'claude' || p.id === 'gemini' ? { ...p, hasKey, ready: hasKey, note: hasKey ? null : 'Add an API key' } : p;
  }));
});

describe('Settings: AI providers', () => {
  it('shows a card per provider with readiness from provider_statuses', async () => {
    await open();
    await waitFor(() => expect(callsTo('provider_statuses').length).toBeGreaterThan(0));
    expect(within(card('Google Gemini')).getByText('Ready')).toBeInTheDocument();
    expect(within(card('Google Gemini')).getByText('Takes video')).toBeInTheDocument();
    expect(within(card('Anthropic Claude')).getByText('Add an API key')).toBeInTheDocument();
    expect(within(card('CLI bridge')).getByText('Slower start, about 1.5 to 4 s')).toBeInTheDocument();
    expect(within(card('OpenAI compatible')).getByText(/Local servers such as Ollama and LM Studio need no key/)).toBeInTheDocument();
    expect(screen.getByText(/Keys are stored in Windows Credential Manager/)).toBeInTheDocument();
  });

  it('sets the default provider and tier', async () => {
    await open();
    fireEvent.change(screen.getByLabelText('Default provider'), { target: { value: 'claude' } });
    await waitFor(() => expect(sent()?.providers.defaultProvider).toBe('claude'));
    fireEvent.click(screen.getByRole('radio', { name: 'Smart' }));
    await waitFor(() => expect(sent().providers.defaultTier).toBe('smart'));
  });

  it('edits model ids as free text, written once typing settles', async () => {
    await open();
    const fast = screen.getByLabelText('Google Gemini fast model');
    expect(fast).toHaveValue('gemini-flash-lite-latest');
    fireEvent.change(fast, { target: { value: 'gemini-next' } });
    fireEvent.change(fast, { target: { value: 'gemini-next-lite' } });
    expect(fast).toHaveValue('gemini-next-lite');
    await waitFor(() => expect(sent()?.providers.gemini.fast).toBe('gemini-next-lite'));
    expect(callsTo('set_settings')).toHaveLength(1);
    fireEvent.change(screen.getByLabelText('Anthropic Claude smart model'), { target: { value: 'claude-fable-5-2' } });
    await waitFor(() => expect(sent().providers.claude.smart).toBe('claude-fable-5-2'));
    fireEvent.change(screen.getByLabelText('OpenAI compatible base URL'), { target: { value: 'https://openrouter.ai/api/v1' } });
    await waitFor(() => expect(sent().providers.openaiCompat.baseUrl).toBe('https://openrouter.ai/api/v1'));
  });

  it('saves an API key to the vault, empties the box, and never shows or stores the key', async () => {
    const key = 'sk-ant-TOPSECRET-123';
    await open();
    const claude = card('Anthropic Claude');
    const box = within(claude).getByLabelText('Anthropic Claude API key');
    expect(box).toHaveAttribute('type', 'password');
    expect(box).toHaveAttribute('autocomplete', 'off');
    expect(within(claude).getByRole('button', { name: 'Save' })).toBeDisabled();

    fireEvent.change(box, { target: { value: `  ${key}  ` } });
    fireEvent.click(within(claude).getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(callsTo('set_secret')).toEqual([{ name: 'claude', value: key }]));
    expect(await within(claude).findByText('Key saved')).toBeInTheDocument();
    expect(await within(claude).findByText('Ready')).toBeInTheDocument();

    expect(box).toHaveValue('');
    expect(document.body.innerHTML).not.toContain('TOPSECRET');
    for (const input of document.querySelectorAll('input')) expect(input.value).not.toContain('TOPSECRET');
    // Typing in other fields afterwards writes settings: the key must not be in them.
    fireEvent.change(screen.getByLabelText('Anthropic Claude fast model'), { target: { value: 'claude-haiku-next' } });
    await waitFor(() => expect(sent()?.providers.claude.fast).toBe('claude-haiku-next'));
    expect(JSON.stringify(mockState.calls.filter(([c]) => c !== 'set_secret'))).not.toContain('TOPSECRET');
  });

  it('never renders a key that is already stored, and removes it on request', async () => {
    await open();
    const gemini = card('Google Gemini');
    expect(within(gemini).getByText('Key saved')).toBeInTheDocument();
    expect(within(gemini).getByLabelText('Google Gemini API key')).toHaveValue('');
    expect(within(gemini).getByLabelText('Google Gemini API key')).toHaveAttribute('placeholder', 'Paste a new value to replace it');
    // The UI has no command that could read a key back.
    expect(mockState.calls.map(([c]) => c).filter((c) => /secret/.test(c))).toEqual([]);

    fireEvent.click(within(gemini).getByRole('button', { name: 'Remove' }));
    await waitFor(() => expect(callsTo('delete_secret')).toEqual([{ name: 'gemini' }]));
    expect(await within(gemini).findByText('Not set')).toBeInTheDocument();
    expect(within(gemini).getByText('Add an API key')).toBeInTheDocument();
    expect(within(gemini).queryByRole('button', { name: 'Remove' })).toBeNull();
  });

  it('saves a key with Enter and reports a vault error without keeping the key on screen', async () => {
    setMockHandler('set_secret', () => Promise.reject({ code: 'io', message: 'Credential Manager refused the write' }));
    await open();
    const claude = card('Anthropic Claude');
    const box = within(claude).getByLabelText('Anthropic Claude API key');
    fireEvent.change(box, { target: { value: 'sk-ant-OOPS' } });
    fireEvent.submit(box.closest('form')!);
    expect(await within(claude).findByRole('alert')).toHaveTextContent('Credential Manager refused the write');
    expect(box).toHaveValue('');
  });

  it('tests a provider and shows the result or the error', async () => {
    await open();
    fireEvent.click(within(card('Google Gemini')).getByRole('button', { name: 'Test' }));
    expect(await within(card('Google Gemini')).findByText('Connected')).toBeInTheDocument();
    expect(callsTo('test_provider')).toEqual([{ id: 'gemini' }]);

    setMockHandler('test_provider', () => Promise.reject({ code: 'no_api_key', message: 'No API key is saved for Claude' }));
    fireEvent.click(within(card('Anthropic Claude')).getByRole('button', { name: 'Test' }));
    expect(await within(card('Anthropic Claude')).findByRole('alert')).toHaveTextContent('No API key is saved for Claude');
  });

  it('configures the CLI bridge', async () => {
    await open();
    const cli = card('CLI bridge');
    expect(within(cli).queryByLabelText(/API key/)).toBeNull();
    fireEvent.click(within(cli).getByRole('switch', { name: 'Use the CLI bridge' }));
    await waitFor(() => expect(sent()?.providers.cliBridge.enabled).toBe(true));
    fireEvent.click(within(cli).getByRole('radio', { name: 'Gemini' }));
    await waitFor(() => expect(sent().providers.cliBridge.tool).toBe('gemini'));
    fireEvent.change(within(cli).getByLabelText('CLI bridge model'), { target: { value: 'gemini-pro' } });
    await waitFor(() => expect(sent().providers.cliBridge.model).toBe('gemini-pro'));
  });

  it('keeps the vision settings inside their ranges', async () => {
    await open();
    const recent = screen.getByRole('slider', { name: 'Recent images kept' });
    expect([recent.getAttribute('min'), recent.getAttribute('max')]).toEqual(['0', '8']);
    fireEvent.change(recent, { target: { value: '8' } });
    await waitFor(() => expect(sent()?.vision.recentImages).toBe(8));

    const native = screen.getByRole('textbox', { name: 'Native size edge' });
    fireEvent.focus(native);
    fireEvent.change(native, { target: { value: '99999' } });
    fireEvent.blur(native);
    expect(native).toHaveValue('4096');
    // The downscale edge can never drop below the native edge.
    await waitFor(() => expect(sent().vision).toMatchObject({ nativeMaxEdge: 4096, downscaleMaxEdge: 4096 }));

    const down = screen.getByRole('textbox', { name: 'Downscale edge' });
    fireEvent.focus(down);
    fireEvent.change(down, { target: { value: '100' } });
    fireEvent.blur(down);
    expect(down).toHaveValue('4096');
    fireEvent.focus(down);
    fireEvent.change(down, { target: { value: '6000' } });
    await waitFor(() => expect(sent().vision.downscaleMaxEdge).toBe(6000));
  });
});
