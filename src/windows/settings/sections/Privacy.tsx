import { useState } from 'react';
import { api, errorMessage } from '../../../lib/ipc';
import { Button, Switch } from '../../../ui/kit';
import { Group, NumberField, Page, Result, Row } from '../parts';
import { useStore } from '../store';

export function Privacy() {
  const { settings: s, update } = useStore();
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);

  const purge = async () => {
    setBusy(true);
    try {
      const n = await api.purgeHistory();
      setResult({ ok: true, text: n === 1 ? 'Removed 1 item' : `Removed ${n} items` });
    } catch (e) {
      setResult({ ok: false, text: errorMessage(e) });
    } finally {
      setBusy(false);
      setConfirming(false);
    }
  };

  return (
    <Page lead="No telemetry. Pixels leave this PC only when you trigger a capture or a recording.">
      <Group title="Network">
        <Row label="Local only mode" hint="Blocks every network call that leaves this PC. Classic snips, text recognition and local servers such as Ollama keep working.">
          <Switch label="Local only mode" checked={s.privacy.localOnly} onChange={(on) => update((d) => { d.privacy.localOnly = on; })} />
        </Row>
        <Row label="Redact before sending" hint="Reads each capture on this PC and blacks out emails, phone numbers and card numbers before it is uploaded.">
          <Switch label="Redact before sending" checked={s.privacy.preSendRedaction} onChange={(on) => update((d) => { d.privacy.preSendRedaction = on; })} />
        </Row>
      </Group>
      <Group title="History">
        <Row label="Keep history for" hint="Older threads and snips are deleted. 0 keeps everything.">
          <NumberField label="History retention days" min={0} max={3650} suffix="days" value={s.history.retentionDays} onChange={(days) => update((d) => { d.history.retentionDays = days; }, { debounce: true })} />
        </Row>
        <Row label="Purge history" hint="Deletes every saved thread, snip and capture on this PC. This cannot be undone.">
          {confirming ? (
            <span className="set-confirm" role="group" aria-label="Confirm purge">
              <Button size="sm" variant="danger" disabled={busy} onClick={() => void purge()}>Delete everything</Button>
              <Button size="sm" variant="ghost" disabled={busy} onClick={() => setConfirming(false)}>Cancel</Button>
            </span>
          ) : (
            <Button size="sm" onClick={() => { setResult(null); setConfirming(true); }}>Purge history</Button>
          )}
        </Row>
        {result && <div className="set-row-result"><Result ok={result.ok}>{result.text}</Result></div>}
      </Group>
    </Page>
  );
}
