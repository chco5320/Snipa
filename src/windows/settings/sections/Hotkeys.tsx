import { type KeyboardEvent, type MouseEvent, useEffect, useState } from 'react';
import { X } from 'lucide-react';
import { api, errorCode, errorMessage } from '../../../lib/ipc';
import type { HotkeyState, HotkeyStatus } from '../../../lib/types';
import { Button, IconButton } from '../../../ui/kit';
import { HOTKEY_STATE_LABEL, hotkeyId, hotkeyLabel } from '../constants';
import { modifiersOf, recordKey, recordMouse } from '../hotkeys';
import { Chip, type ChipTone, Group, Page } from '../parts';
import { useStore } from '../store';

const STATE_TONE: Record<HotkeyState, ChipTone> = { registered: 'ok', conflict: 'alert', unbound: 'quiet', invalid: 'alert', on_demand: 'quiet' };

function HotkeyRow({ status }: { status: HotkeyStatus }) {
  const { setHotkeys } = useStore();
  const name = hotkeyLabel(status.action);
  const [recording, setRecording] = useState(false);
  const [held, setHeld] = useState('');
  const [hint, setHint] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const stop = () => {
    setRecording(false);
    setHeld('');
    setHint(null);
  };

  const rebind = async (combo: string) => {
    stop();
    setBusy(true);
    setError(null);
    try {
      setHotkeys(await api.rebindHotkey(status.action, combo));
    } catch (e) {
      setError(errorMessage(e));
      // A conflict may come with a free alternative on the refreshed status.
      if (errorCode(e) === 'conflict') await api.hotkeyStatuses().then(setHotkeys, () => undefined);
    } finally {
      setBusy(false);
    }
  };

  const onKeyDown = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (!recording) return;
    if (e.key === 'Tab') {
      stop();
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    const r = recordKey(e.nativeEvent);
    if (r.type === 'cancel') stop();
    else if (r.type === 'clear') void rebind('');
    else if (r.type === 'combo') void rebind(r.combo);
    else {
      setHeld(r.shown);
      setHint(r.needsModifier ? 'Hold Ctrl, Alt, Shift or Win together with the key.' : null);
    }
  };

  const onMouseDown = (e: MouseEvent<HTMLButtonElement>) => {
    if (!recording) return;
    const r = recordMouse(e.nativeEvent);
    if (!r) return;
    e.preventDefault();
    e.stopPropagation();
    if (r.type === 'combo') void rebind(r.combo);
  };

  const suppressSideMouse = (e: MouseEvent<HTMLButtonElement>) => {
    if (e.button === 3 || e.button === 4) {
      e.preventDefault();
      e.stopPropagation();
    }
  };

  const shown = recording ? (held ? `${held}+…` : 'Press a shortcut') : status.combo || 'Not set';
  const suggestion = status.suggestion && status.suggestion !== status.combo ? status.suggestion : null;

  return (
    <div className="set-hotkey">
      <span className="set-row-label">{name}</span>
      <button
        type="button"
        className="set-recorder mono"
        data-recording={recording || undefined}
        aria-label={recording ? `Recording a shortcut for ${name}. Esc cancels, Backspace clears` : `Shortcut for ${name}: ${status.combo || 'not set'}. Press to change`}
        disabled={busy}
        onClick={() => (recording ? stop() : setRecording(true))}
        onKeyDown={onKeyDown}
        onKeyUp={(e) => recording && setHeld(modifiersOf(e.nativeEvent).join('+'))}
        onMouseDown={onMouseDown}
        onMouseUp={suppressSideMouse}
        onAuxClick={suppressSideMouse}
        onBlur={stop}
      >
        {shown}
      </button>
      <Chip tone={STATE_TONE[status.state]}>{HOTKEY_STATE_LABEL[status.state]}</Chip>
      <IconButton tip="Clear shortcut" size="sm" aria-label={`Clear the shortcut for ${name}`} disabled={busy || !status.combo} onClick={() => void rebind('')}><X size={14} /></IconButton>
      {(hint || error || suggestion) && (
        <div className="set-hotkey-note">
          {hint && <span className="meta">{hint}</span>}
          {error && <span className="meta set-error" role="alert">{error}</span>}
          {suggestion && <Button size="sm" disabled={busy} onClick={() => void rebind(suggestion)}>Use {suggestion}</Button>}
        </div>
      )}
    </div>
  );
}

export function Hotkeys() {
  const { hotkeys, setHotkeys } = useStore();
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    api.hotkeyStatuses().then(setHotkeys, (e) => setError(errorMessage(e)));
  }, [setHotkeys]);

  return (
    <Page lead="Global shortcuts work from any app. Click one, then press the new combination.">
      <Group note="Bare Esc is never captured globally. Esc only closes a Window while its frame, Quick Context box or chat panel has focus. Mouse side buttons (Mouse4, Mouse5) can be bound with or without modifiers. While recording here, Esc cancels and Backspace clears.">
        {hotkeys.length === 0 && <p className="set-empty muted">{error ?? 'No shortcuts are registered yet.'}</p>}
        {hotkeys.map((status) => <HotkeyRow key={hotkeyId(status.action)} status={status} />)}
      </Group>
    </Page>
  );
}
