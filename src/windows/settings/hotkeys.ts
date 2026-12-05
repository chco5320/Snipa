/** Turns keyboard and mouse events into the combo strings the backend parses (`Ctrl+Alt+N`, `PrintScreen`, `Mouse4`). */

export interface KeyLike { key: string; code?: string; ctrlKey: boolean; altKey: boolean; shiftKey: boolean; metaKey: boolean }
export interface MouseLike { button: number; ctrlKey: boolean; altKey: boolean; shiftKey: boolean; metaKey: boolean }

const MODIFIER_KEYS = new Set(['Control', 'Alt', 'Shift', 'Meta', 'OS', 'AltGraph']);

const CODE_NAMES: Record<string, string> = {
  Space: 'Space', Escape: 'Esc', Enter: 'Enter', NumpadEnter: 'Enter', Tab: 'Tab', Backspace: 'Backspace', Delete: 'Delete', Insert: 'Insert',
  Home: 'Home', End: 'End', PageUp: 'PageUp', PageDown: 'PageDown', ArrowUp: 'Up', ArrowDown: 'Down', ArrowLeft: 'Left', ArrowRight: 'Right',
  PrintScreen: 'PrintScreen', Pause: 'Pause', Minus: '-', Equal: '=', BracketLeft: '[', BracketRight: ']', Backslash: '\\', Semicolon: ';',
  Quote: "'", Comma: ',', Period: '.', Slash: '/', Backquote: '`',
};

const KEY_NAMES: Record<string, string> = {
  ' ': 'Space', Escape: 'Esc', Enter: 'Enter', Tab: 'Tab', Backspace: 'Backspace', Delete: 'Delete', Insert: 'Insert', Home: 'Home', End: 'End',
  PageUp: 'PageUp', PageDown: 'PageDown', ArrowUp: 'Up', ArrowDown: 'Down', ArrowLeft: 'Left', ArrowRight: 'Right', PrintScreen: 'PrintScreen', Pause: 'Pause',
};

/** Modifiers held right now, in the backend's canonical order. */
export function modifiersOf(e: Pick<KeyLike, 'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey'>): string[] {
  return [e.ctrlKey && 'Ctrl', e.altKey && 'Alt', e.shiftKey && 'Shift', e.metaKey && 'Win'].filter((m): m is string => Boolean(m));
}

/**
 * The key's name, or null for a modifier or a key that cannot be a hotkey. Prefers the physical
 * `code`, because with Ctrl+Alt held `key` is often a different character than the key cap.
 */
export function keyName(e: KeyLike): string | null {
  if (MODIFIER_KEYS.has(e.key)) return null;
  const code = e.code ?? '';
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^Numpad[0-9]$/.test(code)) return `Num${code.slice(6)}`;
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
  if (CODE_NAMES[code]) return CODE_NAMES[code];
  if (KEY_NAMES[e.key]) return KEY_NAMES[e.key];
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(e.key)) return e.key;
  if (e.key.length === 1 && e.key.trim()) return e.key.toUpperCase();
  return null;
}

export type Recorded =
  | { type: 'combo'; combo: string }
  /** Only modifiers so far, or an unusable key: keep listening and show `shown`. */
  | { type: 'partial'; shown: string; needsModifier: boolean }
  | { type: 'cancel' }
  | { type: 'clear' };

/**
 * What one keydown means while the recorder is listening. Bare Esc cancels and bare Backspace
 * clears; with a modifier both are ordinary keys (`Ctrl+Alt+Esc` is a default binding).
 */
export function recordKey(e: KeyLike): Recorded {
  const mods = modifiersOf(e);
  const name = keyName(e);
  if (name === null) return { type: 'partial', shown: mods.join('+'), needsModifier: false };
  if (mods.length === 0) {
    if (name === 'Esc') return { type: 'cancel' };
    if (name === 'Backspace' || name === 'Delete') return { type: 'clear' };
    // Print Screen is the one key Snipa may hold globally without a modifier.
    if (name === 'PrintScreen') return { type: 'combo', combo: name };
    return { type: 'partial', shown: name, needsModifier: true };
  }
  return { type: 'combo', combo: [...mods, name].join('+') };
}

const MOUSE_BUTTON_NAMES: Record<number, string> = {
  3: 'Mouse4',
  4: 'Mouse5',
};

/**
 * Turns a mouse side-button press (`button === 3` or `4`) into a combo (`Mouse4`, `Ctrl+Mouse5`).
 * Returns null for primary/middle/right clicks so normal UI interaction still works.
 */
export function recordMouse(e: MouseLike): Recorded | null {
  const name = MOUSE_BUTTON_NAMES[e.button];
  if (!name) return null;
  const mods = modifiersOf(e);
  return { type: 'combo', combo: mods.length > 0 ? [...mods, name].join('+') : name };
}
