import { useState } from 'react';
import { api, errorMessage } from '../../../lib/ipc';
import { Button, Switch } from '../../../ui/kit';
import { Group, NumberField, Page, Result, Row } from '../parts';
import { useStore } from '../store';

export function Privacy() {
  const { settings: s, update } = useStore();
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [pruningNow, setPruningNow] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [pruneResult, setPruneResult] = useState<{ ok: boolean; text: string } | null>(null);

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

  const runPrune = async () => {
    setPruningNow(true);
    setPruneResult(null);
    try {
      const n = await api.pruneNow();
      setPruneResult({
        ok: true,
        text: n === 0 ? 'Nothing to prune' : n === 1 ? 'Pruned 1 item' : `Pruned ${n} items`,
      });
    } catch (e) {
      setPruneResult({ ok: false, text: errorMessage(e) });
    } finally {
      setPruningNow(false);
    }
  };

  const pruningEnabled =
    s.pruning.snipsMaxAgeDays > 0 ||
    s.pruning.snipsMaxCount > 0 ||
    s.pruning.tempMaxAgeDays > 0 ||
    s.pruning.folderMaxAgeDays > 0 ||
    s.pruning.folderMaxFiles > 0;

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
      <Group title="Snip & file pruning">
        <Row label="Prune random snips after" hint="Deletes classic snips older than this many days. 0 keeps all snips.">
          <NumberField
            label="Prune random snips after days"
            min={0}
            max={3650}
            suffix="days"
            value={s.pruning.snipsMaxAgeDays}
            onChange={(days) => update((d) => { d.pruning.snipsMaxAgeDays = days; }, { debounce: true })}
          />
        </Row>
        <Row label="Max random snips to keep" hint="Keeps only the newest N classic snips and prunes older ones. 0 keeps all.">
          <NumberField
            label="Max random snips"
            min={0}
            max={10000}
            suffix="snips"
            value={s.pruning.snipsMaxCount}
            onChange={(count) => update((d) => { d.pruning.snipsMaxCount = count; }, { debounce: true })}
          />
        </Row>
        <Row label="Also delete saved snip copies" hint="When pruning classic snips, also remove their auto-saved copies in your screenshots folder.">
          <Switch
            label="Also delete saved snip copies"
            checked={s.pruning.pruneSavedSnipCopies}
            onChange={(on) => update((d) => { d.pruning.pruneSavedSnipCopies = on; })}
          />
        </Row>
        <Row label="Prune temp files after" hint="Deletes orphaned temp files in Snipa's media cache older than this many days. 0 keeps all.">
          <NumberField
            label="Prune temp files after days"
            min={0}
            max={3650}
            suffix="days"
            value={s.pruning.tempMaxAgeDays}
            onChange={(days) => update((d) => { d.pruning.tempMaxAgeDays = days; }, { debounce: true })}
          />
        </Row>
        <Row label="Prune folder snips after" hint="Deletes Snipa-created snip files in attached capture folders older than this many days. Never touches snipa.md or other files. 0 keeps all.">
          <NumberField
            label="Prune folder snips after days"
            min={0}
            max={3650}
            suffix="days"
            value={s.pruning.folderMaxAgeDays}
            onChange={(days) => update((d) => { d.pruning.folderMaxAgeDays = days; }, { debounce: true })}
          />
        </Row>
        <Row label="Max snips per folder" hint="Keeps only the newest N Snipa-created snip files per attached folder and prunes older ones. 0 keeps all.">
          <NumberField
            label="Max snips per folder"
            min={0}
            max={10000}
            suffix="snips"
            value={s.pruning.folderMaxFiles}
            onChange={(count) => update((d) => { d.pruning.folderMaxFiles = count; }, { debounce: true })}
          />
        </Row>
        <Row label="Run pruning now" hint={pruningEnabled ? 'Applies the pruning limits above right away.' : 'Nothing is pruned by default. Set a day or count limit above to enable.'}>
          <Button size="sm" disabled={pruningNow || !pruningEnabled} onClick={() => void runPrune()}>
            {pruningNow ? 'Pruning…' : 'Prune now'}
          </Button>
        </Row>
        {pruneResult && <div className="set-row-result"><Result ok={pruneResult.ok}>{pruneResult.text}</Result></div>}
      </Group>
    </Page>
  );
}
