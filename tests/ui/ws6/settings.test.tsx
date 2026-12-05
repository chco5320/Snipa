import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { defaultSettings, mockState, resetMock, setMockHandler } from '../../../src/lib/mock';
import type { Settings } from '../../../src/lib/types';
import SettingsModal from '../../../src/windows/SettingsModal';
import { ACCENTS, DEFAULT_PALETTE, PROJECT_URL } from '../../../src/windows/settings/constants';
import { closeOwnWindow } from '../../../src/windows/settings/windowing';
import { callsTo, lastSettings, openView, seedProtocols } from './helpers';

vi.mock('../../../src/windows/settings/windowing', async (original) => ({
  ...(await original<typeof import('../../../src/windows/settings/windowing')>()),
  closeOwnWindow: vi.fn(async () => undefined),
}));

async function open(tab?: string) {
  openView(tab ? `view=settings&tab=${tab}` : 'view=settings');
  render(<SettingsModal />);
  await waitFor(() => expect(screen.queryByRole('status', { name: 'Loading settings' })).toBeNull());
  return screen.getByRole('tabpanel');
}

const sent = () => lastSettings<Settings>();
const slide = (name: string, value: number) => fireEvent.change(screen.getByRole('slider', { name }), { target: { value: String(value) } });

beforeEach(() => {
  resetMock();
  seedProtocols();
  delete document.documentElement.dataset.theme;
});

describe('Settings window', () => {
  const SECTIONS: Array<[string, string, RegExp]> = [
    ['general', 'General', /How Snipa looks/],
    ['windows', 'Windows', /colour of each Window/],
    ['folders', 'Folders', /snipa\.md/],
    ['hotkeys', 'Hotkeys', /Global shortcuts work from any app/],
    ['providers', 'AI providers', /Windows Credential Manager/],
    ['protocols', 'Protocols', /short Markdown instruction/],
    ['recording', 'Recording', /Timed recordings of a Window/],
    ['classic', 'Classic snip', /plain screenshot with no AI/],
    ['privacy', 'Privacy', /No telemetry/],
    ['connections', 'Connections', /Where finished answers go/],
    ['history', 'History', /saved on this PC/],
    ['about', 'About', /snipping tool for Windows 11/],
  ];

  it.each(SECTIONS)('opens at ?tab=%s and renders the %s section from the bootstrap', async (tab, label, lead) => {
    const panel = await open(tab);
    expect(screen.getByRole('tab', { name: label })).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByRole('heading', { level: 2, name: label })).toBeInTheDocument();
    expect(within(panel).getByText(lead)).toBeInTheDocument();
    expect(callsTo('get_bootstrap')).toHaveLength(1);
  });

  it('lists every section in the sidebar and switches by click and by arrow key', async () => {
    await open();
    const tabs = screen.getAllByRole('tab');
    expect(tabs.map((t) => t.textContent)).toEqual(SECTIONS.map(([, label]) => label));
    expect(screen.getByRole('tab', { name: 'General' })).toHaveAttribute('aria-selected', 'true');

    fireEvent.click(screen.getByRole('tab', { name: 'Privacy' }));
    expect(screen.getByRole('heading', { level: 2, name: 'Privacy' })).toBeInTheDocument();
    fireEvent.keyDown(screen.getByRole('tab', { name: 'Privacy' }), { key: 'ArrowDown' });
    expect(screen.getByRole('tab', { name: 'Connections' })).toHaveAttribute('aria-selected', 'true');
    expect(document.activeElement).toBe(screen.getByRole('tab', { name: 'Connections' }));
    fireEvent.keyDown(screen.getByRole('tab', { name: 'Connections' }), { key: 'Home' });
    expect(screen.getByRole('tab', { name: 'General' })).toHaveAttribute('aria-selected', 'true');
  });

  it('falls back to General for an unknown tab, and closes its own window', async () => {
    await open('nonsense');
    expect(screen.getByRole('tab', { name: 'General' })).toHaveAttribute('aria-selected', 'true');
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(closeOwnWindow).toHaveBeenCalled();
  });

  it('shows why when settings cannot be loaded', async () => {
    setMockHandler('get_bootstrap', () => Promise.reject({ code: 'io', message: 'settings.json is locked' }));
    openView('view=settings');
    render(<SettingsModal />);
    expect(await screen.findByText('Settings could not be loaded')).toBeInTheDocument();
    expect(screen.getByText('settings.json is locked')).toBeInTheDocument();
  });

  it('follows settings changed elsewhere, and shows a failed write', async () => {
    await open('general');
    emitMock('snipa://settings', { ...defaultSettings(), delivery: 'alert_badge' });
    await waitFor(() => expect(screen.getByRole('radio', { name: 'Alert badge' })).toHaveAttribute('aria-checked', 'true'));

    setMockHandler('set_settings', () => Promise.reject({ code: 'io', message: 'The disk is full' }));
    fireEvent.click(screen.getByRole('radio', { name: 'Light' }));
    expect(await screen.findByText(/That change could not be saved\. The disk is full/)).toBeInTheDocument();
  });
});

describe('Settings: General', () => {
  it('writes the theme at once, as the full settings object, and applies it', async () => {
    await open('general');
    fireEvent.click(screen.getByRole('radio', { name: 'Light' }));
    await waitFor(() => expect(sent()?.theme).toBe('light'));
    // A full replace: untouched fields ride along unchanged.
    expect(sent()).toEqual({ ...defaultSettings(), theme: 'light' });
    expect(document.documentElement.dataset.theme).toBe('light');
    fireEvent.click(screen.getByRole('radio', { name: 'Match Windows' }));
    await waitFor(() => expect(sent().theme).toBe('system'));
  });

  it('offers five accents with powder blue as the default', async () => {
    await open('general');
    const accents = within(screen.getByRole('radiogroup', { name: 'Accent' })).getAllByRole('radio');
    expect(accents.map((a) => a.getAttribute('aria-label'))).toEqual(['Powder blue', 'Lavender', 'Orchid', 'Aqua', 'Sand']);
    expect(accents[0]).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(accents[2]);
    await waitFor(() => expect(sent()?.accent).toBe(ACCENTS[2].value));
    expect(document.documentElement.style.getPropertyValue('--accent')).toBe(ACCENTS[2].value);
  });

  it('every accent keeps at least 7:1 contrast with the accent ink', () => {
    const lum = (hex: string) => {
      const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
      return 0.2126 * r + 0.7152 * g + 0.0722 * b;
    };
    for (const accent of ACCENTS) expect((lum(accent.value) + 0.05) / (lum('#0f1f2c') + 0.05)).toBeGreaterThanOrEqual(7);
  });

  it('sets delivery, Quick Context and its strategy', async () => {
    await open('general');
    fireEvent.click(screen.getByRole('radio', { name: 'Alert badge' }));
    await waitFor(() => expect(sent()?.delivery).toBe('alert_badge'));
    expect(screen.getByText(/A badge lights up on the Window/)).toBeInTheDocument();

    fireEvent.click(screen.getByRole('switch', { name: 'Offer Quick Context after a capture' }));
    await waitFor(() => expect(sent().quickContext.enabled).toBe(false));

    const plans = within(screen.getByRole('radiogroup', { name: 'When you add context' })).getAllByRole('radio');
    expect(plans[0]).toHaveAttribute('aria-checked', 'true');
    expect(plans[0]).toHaveTextContent('Abort and resend');
    expect(plans[0]).toHaveTextContent(/Stops the first answer/);
    expect(plans[1]).toHaveTextContent(/pay for both/);
    fireEvent.click(plans[1]);
    await waitFor(() => expect(sent().quickContext.plan).toBe('append'));
  });

  it('debounces sliders into one write and keeps them inside their clamps', async () => {
    await open('general');
    const countdown = screen.getByRole('slider', { name: 'Countdown seconds' });
    expect(countdown).toHaveAttribute('min', '2');
    expect(countdown).toHaveAttribute('max', '15');
    slide('Countdown seconds', 7);
    slide('Countdown seconds', 8);
    slide('Countdown seconds', 9.5);
    // The value shows at once; the write waits for the burst to end.
    expect(screen.getByText('9.5 s')).toBeInTheDocument();
    expect(callsTo('set_settings')).toHaveLength(0);
    await waitFor(() => expect(callsTo('set_settings')).toHaveLength(1));
    expect(sent().quickContext.seconds).toBe(9.5);

    const opacity = screen.getByRole('slider', { name: 'Panel opacity' });
    expect(opacity).toHaveAttribute('min', '40');
    expect(opacity).toHaveAttribute('max', '100');
    slide('Panel opacity', 40);
    await waitFor(() => expect(sent().chat.panelOpacity).toBe(0.4));

    fireEvent.click(screen.getByRole('switch', { name: 'Start answers hidden' }));
    await waitFor(() => expect(sent().chat.startAnswersHidden).toBe(true));
    fireEvent.click(screen.getByRole('radio', { name: 'Tiny' }));
    await waitFor(() => expect(sent().chat.defaultSize).toBe('tiny'));
  });

  it('takes the backend clamp when a write comes back changed', async () => {
    setMockHandler('set_settings', ({ settings }) => {
      const s = settings as Settings;
      mockState.settings = { ...s, quickContext: { ...s.quickContext, seconds: Math.min(s.quickContext.seconds, 12) } };
      return mockState.settings;
    });
    await open('general');
    slide('Countdown seconds', 15);
    expect(await screen.findByText('12 s')).toBeInTheDocument();
  });
});

describe('Settings: Windows', () => {
  it('keeps opacities inside 0 to 30 and 40 to 100 percent and previews them live', async () => {
    await open('windows');
    const fill = screen.getByRole('slider', { name: 'Fill opacity' });
    const border = screen.getByRole('slider', { name: 'Border opacity' });
    expect([fill.getAttribute('min'), fill.getAttribute('max'), (fill as HTMLInputElement).value]).toEqual(['0', '30', '8']);
    expect([border.getAttribute('min'), border.getAttribute('max'), (border as HTMLInputElement).value]).toEqual(['40', '100', '85']);

    slide('Fill opacity', 30);
    slide('Border opacity', 40);
    const frames = screen.getByRole('img', { name: 'Preview of the five Window frames' }).children;
    expect(frames).toHaveLength(5);
    expect((frames[0] as HTMLElement).style.background).toContain('30%');
    expect((frames[0] as HTMLElement).style.borderColor).toContain('40%');
    await waitFor(() => expect(sent()?.borderOpacity).toBe(0.4));
    expect(sent().fillOpacity).toBe(0.3);
    expect(callsTo('set_settings')).toHaveLength(1);
  });

  it('has a colour picker and a reset per Window', async () => {
    mockState.settings.windowPresets[1].color = '#123456';
    await open('windows');
    expect(screen.getAllByLabelText(/^Window \d colour$/)).toHaveLength(5);
    expect(screen.getByRole('button', { name: 'Reset Window 1 colour to default' })).toBeDisabled();

    fireEvent.click(screen.getByRole('button', { name: 'Reset Window 2 colour to default' }));
    await waitFor(() => expect(sent()?.windowPresets[1].color).toBe(DEFAULT_PALETTE[1]));

    fireEvent.change(screen.getByLabelText('Window 3 colour'), { target: { value: '#ff8800' } });
    await waitFor(() => expect(sent().windowPresets[2].color).toBe('#ff8800'));
    expect(sent().windowPresets.map((p) => p.color)).toEqual([DEFAULT_PALETTE[0], DEFAULT_PALETTE[1], '#ff8800', DEFAULT_PALETTE[3], DEFAULT_PALETTE[4]]);
  });

  it('binds a protocol, provider, model and send to target per Window, with Default meaning none', async () => {
    await open('windows');
    fireEvent.change(screen.getByLabelText('Window 2 protocol'), { target: { value: 'explain' } });
    fireEvent.change(screen.getByLabelText('Window 2 provider'), { target: { value: 'claude' } });
    fireEvent.change(screen.getByLabelText('Window 2 send to'), { target: { value: 'obsidian' } });
    fireEvent.change(screen.getByLabelText('Window 2 model'), { target: { value: 'claude-opus-5-5' } });
    await waitFor(() => expect(sent()?.windowPresets[1]).toEqual({ color: DEFAULT_PALETTE[1], protocol: 'explain', provider: 'claude', model: 'claude-opus-5-5', sendTo: 'obsidian', saveDir: null }));
    expect(sent().windowPresets[0]).toEqual({ color: DEFAULT_PALETTE[0], protocol: null, provider: null, model: null, sendTo: null, saveDir: null });

    fireEvent.change(screen.getByLabelText('Window 2 provider'), { target: { value: '' } });
    fireEvent.change(screen.getByLabelText('Window 2 model'), { target: { value: '  ' } });
    await waitFor(() => expect(sent().windowPresets[1]).toMatchObject({ provider: null, model: null }));
  });
});

describe('Settings: Recording', () => {
  it('disables presets above the cap and limits the custom slider to it', async () => {
    mockState.settings.recording = { ...mockState.settings.recording, durationS: 5, cap: { ...mockState.settings.recording.cap, maxSeconds: 10, summary: 'Standard laptop defaults: up to 10 s' } };
    await open('recording');
    const presets = within(screen.getByRole('radiogroup', { name: 'Recording length' })).getAllByRole('radio');
    expect(presets.map((p) => [p.textContent, (p as HTMLButtonElement).disabled])).toEqual([['5 s', false], ['10 s', false], ['15 s', true]]);
    expect(presets[0]).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByRole('slider', { name: 'Custom recording length' })).toHaveAttribute('max', '10');
    expect(screen.getByText('Standard laptop defaults: up to 10 s')).toBeInTheDocument();

    fireEvent.click(presets[2]);
    fireEvent.click(presets[1]);
    await waitFor(() => expect(sent()?.recording.durationS).toBe(10));
    expect(callsTo('set_settings')).toHaveLength(1);

    slide('Custom recording length', 7);
    await waitFor(() => expect(sent().recording.durationS).toBe(7));
    expect(within(screen.getByRole('radiogroup', { name: 'Recording length' })).queryByRole('radio', { checked: true })).toBeNull();
  });

  it('asks the hardware question with both answers and shows the cap that results', async () => {
    await open('recording');
    expect(screen.getByText(/Allow Snipa to check your CPU, RAM and GPU encoder/)).toBeInTheDocument();
    expect(screen.getByText(/has not checked this PC yet/)).toBeInTheDocument();
    expect(screen.getByText('Up to 15 s')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Allow hardware check' }));
    expect(await screen.findByText('Up to 45 s')).toBeInTheDocument();
    expect(callsTo('hardware_check')).toEqual([{ allow: true }]);
    expect(screen.getByText('16 GB RAM, 10 cores, hardware H.264: up to 45 s')).toBeInTheDocument();
    expect(screen.getByRole('slider', { name: 'Custom recording length' })).toHaveAttribute('max', '45');
    expect(screen.getByRole('button', { name: 'Allow hardware check' })).toHaveAttribute('aria-pressed', 'true');

    fireEvent.click(screen.getByRole('button', { name: 'Use standard laptop defaults' }));
    expect(await screen.findByText('Up to 15 s')).toBeInTheDocument();
    expect(callsTo('hardware_check')[1]).toEqual({ allow: false });
    expect(screen.getByText('You chose the standard laptop limit.')).toBeInTheDocument();
  });
});

describe('Settings: Classic snip', () => {
  it('sets mode, delay and the switches', async () => {
    await open('classic');
    fireEvent.click(screen.getByRole('radio', { name: 'Freeform' }));
    await waitFor(() => expect(sent()?.classic.mode).toBe('freeform'));
    expect(within(screen.getByRole('radiogroup', { name: 'Delay' })).getAllByRole('radio').map((r) => r.textContent)).toEqual(['None', '3 s', '5 s', '10 s']);
    fireEvent.click(screen.getByRole('radio', { name: '5 s' }));
    await waitFor(() => expect(sent().classic.delayS).toBe(5));
    fireEvent.click(screen.getByRole('switch', { name: 'Copy to clipboard' }));
    await waitFor(() => expect(sent().classic.autoCopy).toBe(false));
    fireEvent.click(screen.getByRole('switch', { name: 'Save every snip' }));
    await waitFor(() => expect(sent().classic.autoSave).toBe(false));
    fireEvent.click(screen.getByRole('switch', { name: 'Show the snip toast' }));
    await waitFor(() => expect(sent().classic.showToast).toBe(false));
  });

  it('shows the default folder until one is picked, and can go back to it', async () => {
    await open('classic');
    expect(screen.getByText('Pictures\\Screenshots')).toBeInTheDocument();
    // Cancelling the picker changes nothing.
    fireEvent.click(screen.getByRole('button', { name: 'Choose folder' }));
    await waitFor(() => expect(callsTo('pick_folder')).toHaveLength(1));
    expect(callsTo('set_settings')).toHaveLength(0);

    setMockHandler('pick_folder', () => 'D:\\Shots');
    fireEvent.click(screen.getByRole('button', { name: 'Choose folder' }));
    await waitFor(() => expect(sent()?.classic.saveDir).toBe('D:\\Shots'));
    expect(screen.getByText('D:\\Shots')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Use default' }));
    await waitFor(() => expect(sent().classic.saveDir).toBe(''));
  });
});

describe('Settings: Privacy', () => {
  it('explains and sets Local only mode and redaction before sending', async () => {
    await open('privacy');
    expect(screen.getByText(/Blocks every network call that leaves this PC/)).toBeInTheDocument();
    expect(screen.getByText(/blacks out emails, phone numbers and card numbers before it is uploaded/)).toBeInTheDocument();
    expect(screen.getByText(/No telemetry\. Pixels leave this PC only when you trigger a capture or a recording/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('switch', { name: 'Local only mode' }));
    await waitFor(() => expect(sent()?.privacy.localOnly).toBe(true));
    fireEvent.click(screen.getByRole('switch', { name: 'Redact before sending' }));
    await waitFor(() => expect(sent().privacy).toEqual({ localOnly: true, preSendRedaction: true }));
  });

  it('sets retention days, where 0 keeps everything, and never sends a value out of range', async () => {
    await open('privacy');
    const days = screen.getByRole('textbox', { name: 'History retention days' });
    expect(days).toHaveValue('30');
    fireEvent.focus(days);
    fireEvent.change(days, { target: { value: '0' } });
    await waitFor(() => expect(sent()?.history.retentionDays).toBe(0));
    fireEvent.change(days, { target: { value: '99999' } });
    fireEvent.blur(days);
    expect(days).toHaveValue('3650');
    await waitFor(() => expect(sent().history.retentionDays).toBe(3650));
    expect(callsTo('set_settings').every((c) => (c.settings as Settings).history.retentionDays <= 3650)).toBe(true);
  });

  it('purges history only after a second, explicit click, and reports the count', async () => {
    mockState.history = [1, 2, 3].map((id) => ({ kind: 'snip' as const, id, title: `Snip ${id}`, preview: '', thumbPath: null, color: null, createdAt: 0, updatedAt: 0 }));
    await open('privacy');
    fireEvent.click(screen.getByRole('button', { name: 'Purge history' }));
    expect(callsTo('purge_history')).toHaveLength(0);
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(callsTo('purge_history')).toHaveLength(0);
    expect(mockState.history).toHaveLength(3);

    fireEvent.click(screen.getByRole('button', { name: 'Purge history' }));
    fireEvent.click(screen.getByRole('button', { name: 'Delete everything' }));
    expect(await screen.findByText('Removed 3 items')).toBeInTheDocument();
    expect(callsTo('purge_history')).toHaveLength(1);
    expect(screen.getByRole('button', { name: 'Purge history' })).toBeInTheDocument();
  });
});

describe('Settings: Connections', () => {
  it('sets the default target and picks the folder and the note with native dialogs', async () => {
    setMockHandler('pick_folder', () => 'D:\\Answers');
    setMockHandler('pick_markdown_file', () => 'D:\\Vault\\Snipa.md');
    await open('connections');
    fireEvent.change(screen.getByLabelText('Default send to target'), { target: { value: 'webhook' } });
    await waitFor(() => expect(sent()?.sendTo).toBe('webhook'));
    expect(screen.getByText('Documents\\Snipa')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Choose folder' }));
    await waitFor(() => expect(sent().sendToConfig.fileDir).toBe('D:\\Answers'));
    fireEvent.click(screen.getByRole('button', { name: 'Choose note' }));
    await waitFor(() => expect(sent().sendToConfig.obsidianNote).toBe('D:\\Vault\\Snipa.md'));
  });

  it('stores the webhook URL as a write only secret, never in settings', async () => {
    const url = 'https://discord.example/api/webhooks/123/s3cr3t';
    await open('connections');
    const box = screen.getByLabelText('Webhook URL');
    expect(box).toHaveAttribute('type', 'password');
    fireEvent.change(box, { target: { value: url } });
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(callsTo('set_secret')).toEqual([{ name: 'webhook', value: url }]));
    expect(await screen.findByText('Webhook saved')).toBeInTheDocument();
    expect(box).toHaveValue('');
    expect(document.body.innerHTML).not.toContain('s3cr3t');
    expect(JSON.stringify(callsTo('set_settings'))).not.toContain('s3cr3t');

    fireEvent.click(screen.getByRole('button', { name: 'Remove' }));
    await waitFor(() => expect(callsTo('delete_secret')).toEqual([{ name: 'webhook' }]));
    expect(await screen.findByText('Not set')).toBeInTheDocument();
  });

  it('shows MCP connection details only while the server is on, with a copyable token that is not printed', async () => {
    setMockHandler('mcp_info', () => ({ running: true, port: 47813, url: 'http://127.0.0.1:47813/mcp', token: 'tok-abc123', stdioCommand: 'snipa.exe --mcp-stdio' }));
    await open('connections');
    expect(screen.getByRole('switch', { name: 'Run the local MCP server' })).toHaveAttribute('aria-checked', 'false');
    expect(screen.getByRole('switch', { name: 'Ask before every capture' })).toHaveAttribute('aria-checked', 'true');
    expect(screen.queryByText('http://127.0.0.1:47813/mcp')).toBeNull();
    expect(callsTo('mcp_info')).toHaveLength(0);

    fireEvent.click(screen.getByRole('switch', { name: 'Run the local MCP server' }));
    await waitFor(() => expect(sent()?.mcp.enabled).toBe(true));
    expect(await screen.findByText('http://127.0.0.1:47813/mcp')).toBeInTheDocument();
    expect(screen.getByText('Running on port 47813')).toBeInTheDocument();
    expect(screen.getByText('snipa.exe --mcp-stdio')).toBeInTheDocument();
    expect(document.body.innerHTML).not.toContain('tok-abc123');
    fireEvent.click(screen.getByRole('button', { name: 'Copy token' }));
    await waitFor(() => expect(callsTo('copy_text')).toEqual([{ text: 'tok-abc123' }]));

    fireEvent.click(screen.getByRole('switch', { name: 'Ask before every capture' }));
    await waitFor(() => expect(sent().mcp.requireApproval).toBe(false));
    const port = screen.getByRole('textbox', { name: 'MCP port' });
    fireEvent.focus(port);
    fireEvent.change(port, { target: { value: '80' } });
    fireEvent.blur(port);
    await waitFor(() => expect(sent().mcp.port).toBe(1024));
  });
});

describe('Settings: About', () => {
  it('shows the version from the bootstrap and the licence, and a project link only when one is set', async () => {
    await open('about');
    expect(screen.getByText('0.1.0-mock')).toBeInTheDocument();
    expect(screen.getByText('PolyForm Noncommercial 1.0.0')).toBeInTheDocument();
    const link = screen.queryByRole('link', { name: 'Open on GitHub' });
    if (!PROJECT_URL) {
      expect(link).toBeNull();
      return;
    }
    fireEvent.click(link!);
    await waitFor(() => expect(callsTo('open_url')).toEqual([{ url: PROJECT_URL }]));
  });
});

describe('Settings: About updates', () => {
  const newer = { current: '0.1.0', latest: '0.1.1', available: true, installable: true, notes: 'Mouse side buttons.', releaseUrl: 'https://github.com/chco5320/Snipa/releases/tag/v0.1.1', size: 25 * 1024 * 1024 };

  it('checks when the page opens and says when Snipa is current', async () => {
    await open('about');
    expect(await screen.findByText('Up to date')).toBeInTheDocument();
    expect(callsTo('check_for_update')).toHaveLength(1);
    expect(screen.queryByRole('button', { name: /^Update to/ })).toBeNull();
  });

  it('offers the newer release with its notes and installs it on request', async () => {
    setMockHandler('check_for_update', () => newer);
    await open('about');
    expect(await screen.findByText('0.1.1 available')).toBeInTheDocument();
    expect(screen.getByText('Mouse side buttons.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Update to 0.1.1' }));
    await waitFor(() => expect(callsTo('install_update')).toHaveLength(1));
    emitMock('snipa://update', { stage: 'downloading', downloaded: 5 * 1024 * 1024, total: 25 * 1024 * 1024 });
    expect(await screen.findByText(/Downloading… 5\.0 MB of 25\.0 MB/)).toBeInTheDocument();
  });

  it('points to the release page when the release has no installer', async () => {
    setMockHandler('check_for_update', () => ({ ...newer, installable: false, size: 0 }));
    await open('about');
    fireEvent.click(await screen.findByRole('button', { name: 'Open release page' }));
    await waitFor(() => expect(callsTo('open_url')).toEqual([{ url: newer.releaseUrl }]));
  });

  it('shows a failed check and lets the user retry', async () => {
    setMockHandler('check_for_update', () => { throw { code: 'io', message: 'Could not reach GitHub: offline' }; });
    await open('about');
    expect(await screen.findByText('Could not reach GitHub: offline')).toBeInTheDocument();
    setMockHandler('check_for_update', () => mockState.settings && ({ ...newer, available: false }));
    fireEvent.click(screen.getByRole('button', { name: 'Check for updates' }));
    expect(await screen.findByText('Up to date')).toBeInTheDocument();
  });

  it('does not contact GitHub in Local only mode', async () => {
    mockState.settings.privacy.localOnly = true;
    await open('about');
    expect(callsTo('check_for_update')).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Check for updates' })).toBeDisabled();
  });
});
