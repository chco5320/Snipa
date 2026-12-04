import { useState } from 'react';
import { api, errorMessage } from '../../../lib/ipc';
import type { HardwarePermission } from '../../../lib/types';
import { Button } from '../../../ui/kit';
import { Choices, Chip, Group, Page, Result, Row, SliderRow } from '../parts';
import { useStore } from '../store';

const PRESETS = [5, 10, 15];

const PERMISSION_TEXT: Record<HardwarePermission, string> = {
  unasked: 'Snipa has not checked this PC yet, so recordings use the standard laptop limit.',
  allowed: 'The limit below was worked out from this PC.',
  declined: 'You chose the standard laptop limit.',
};

export function Recording() {
  const { settings: s, update, reloadSettings } = useStore();
  const { cap, permission, durationS } = s.recording;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const answer = async (allow: boolean) => {
    setBusy(true);
    setError(null);
    try {
      await api.hardwareCheck(allow);
      await reloadSettings();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Page lead="Timed recordings of a Window, sent to its model when they end.">
      <Group title="Limit for this PC">
        <div className="set-block">
          <p className="set-question">Allow Snipa to check your CPU, RAM and GPU encoder to work out the longest safe recording for this PC?</p>
          <p className="meta">{PERMISSION_TEXT[permission]}</p>
          <div className="set-block-actions">
            <Button size="sm" disabled={busy} aria-pressed={permission === 'allowed'} onClick={() => void answer(true)}>Allow hardware check</Button>
            <Button size="sm" disabled={busy} aria-pressed={permission === 'declined'} onClick={() => void answer(false)}>Use standard laptop defaults</Button>
            {error && <Result ok={false}>{error}</Result>}
          </div>
        </div>
        <Row label="Current limit" hint={cap.summary}>
          <Chip tone={cap.fromHardware ? 'ok' : 'quiet'}>Up to {cap.maxSeconds} s</Chip>
        </Row>
      </Group>
      <Group title="Length">
        <Row label="Recording length">
          <Choices
            label="Recording length"
            value={PRESETS.includes(durationS) ? durationS : null}
            onChange={(seconds) => update((d) => { d.recording.durationS = seconds; })}
            options={PRESETS.map((p) => ({ value: p, label: `${p} s`, disabled: p > cap.maxSeconds, why: `Longer than the ${cap.maxSeconds} s limit` }))}
          />
        </Row>
        <Row label="Custom length">
          <SliderRow label="Custom recording length" min={1} max={Math.max(1, cap.maxSeconds)} value={Math.min(durationS, cap.maxSeconds)} format={(v) => `${v} s`} onChange={(v) => update((d) => { d.recording.durationS = Math.min(v, cap.maxSeconds); }, { debounce: true })} />
        </Row>
      </Group>
    </Page>
  );
}
