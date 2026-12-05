/** Fixed choices shown in Settings. Colours here are data written into settings, not theme tokens. */
import type { ClassicMode, HotkeyAction, HotkeyState, PanelSize, ProviderId, SendTo } from '../../lib/types';
import type { SecretName } from '../../lib/ipc';

/** The five accents, each a light tone that keeps `--accent-ink` above 7:1 contrast. */
export const ACCENTS: ReadonlyArray<{ name: string; value: string }> = [
  { name: 'Powder blue', value: '#9ccbf2' },
  { name: 'Lavender', value: '#b9aef5' },
  { name: 'Orchid', value: '#e3a6dc' },
  { name: 'Aqua', value: '#8ed8d0' },
  { name: 'Sand', value: '#e6d3ac' },
];

/** Default pastel per Window (PRD §3.2); mirrors `DEFAULT_PALETTE` in `ipc.rs`. */
export const DEFAULT_PALETTE: readonly string[] = ['#9ccbf2', '#7fc8a0', '#c5b3f0', '#f2c19c', '#f0a3b8'];
export const PALETTE_NAMES: readonly string[] = ['Powder blue', 'Mint sage', 'Soft lavender', 'Warm peach', 'Soft rose'];

export const PROVIDER_LABEL: Record<ProviderId, string> = {
  gemini: 'Google Gemini',
  claude: 'Anthropic Claude',
  openai_compat: 'OpenAI compatible',
  cli_bridge: 'CLI bridge',
};

/** Which vault entry holds a provider's key (the CLI bridge signs in through its own tool). */
export const PROVIDER_SECRET: Partial<Record<ProviderId, SecretName>> = { gemini: 'gemini', claude: 'claude', openai_compat: 'openai_compat' };

export const SEND_TO_OPTIONS: ReadonlyArray<{ value: SendTo; label: string }> = [
  { value: 'clipboard', label: 'Clipboard' },
  { value: 'file', label: 'File in a folder' },
  { value: 'obsidian', label: 'Obsidian note' },
  { value: 'webhook', label: 'Webhook' },
  { value: 'none', label: 'Nowhere' },
];

export const CLASSIC_MODES: ReadonlyArray<{ value: ClassicMode; label: string }> = [
  { value: 'rect', label: 'Rectangle' },
  { value: 'freeform', label: 'Freeform' },
  { value: 'window', label: 'Window' },
  { value: 'fullscreen', label: 'Full screen' },
];

export const PANEL_SIZES: ReadonlyArray<{ value: PanelSize; label: string }> = [
  { value: 'tiny', label: 'Tiny' },
  { value: 'mid', label: 'Mid' },
  { value: 'full', label: 'Full' },
];

export const HOTKEY_STATE_LABEL: Record<HotkeyState, string> = {
  registered: 'Registered',
  conflict: 'Conflict',
  unbound: 'Not set',
  invalid: 'Not valid',
  on_demand: 'On demand',
};

export function hotkeyLabel(action: HotkeyAction): string {
  switch (action.kind) {
    case 'classic_snip': return 'Classic snip';
    case 'new_window': return 'New Window';
    case 'capture_all': return 'Capture all Windows';
    case 'capture_window': return `Capture Window ${action.slot}`;
    case 'record_window': return `Record Window ${action.slot}`;
    case 'quick_context_focus': return 'Focus the Quick Context box';
    case 'toggle_panel': return 'Show or hide the chat panel';
    case 'close_window': return 'Close the active Window';
  }
}

export function hotkeyId(action: HotkeyAction): string {
  return 'slot' in action ? `${action.kind}-${action.slot}` : action.kind;
}

/** Where the source lives. Empty until the repository is published; the About row hides itself. */
export const PROJECT_URL: string = 'https://github.com/chco5320/Snipa';
