import { useEffect, useState } from 'react';
import { api, errorMessage } from '../../../lib/ipc';
import type { ProviderId, ProviderStatus, Settings } from '../../../lib/types';
import { Button, Segmented, Switch } from '../../../ui/kit';
import { PROVIDER_LABEL, PROVIDER_SECRET } from '../constants';
import { Chip, Group, NumberField, Page, Result, Row, SecretField, SliderRow } from '../parts';
import { useStore } from '../store';

const ORDER: ProviderId[] = ['gemini', 'claude', 'openai_compat', 'cli_bridge'];

type ModelsKey = 'gemini' | 'claude' | 'openaiCompat';
const MODELS_KEY: Partial<Record<ProviderId, ModelsKey>> = { gemini: 'gemini', claude: 'claude', openai_compat: 'openaiCompat' };

function ModelFields({ id, settings }: { id: ProviderId; settings: Settings }) {
  const { update } = useStore();
  const key = MODELS_KEY[id];
  if (!key) return null;
  const models = settings.providers[key];
  const label = PROVIDER_LABEL[id];
  return (
    <div className="set-fields">
      <label>
        <span className="meta">Fast model</span>
        <input className="field mono" spellCheck={false} aria-label={`${label} fast model`} value={models.fast} onChange={(e) => update((d) => { d.providers[key].fast = e.target.value; }, { debounce: true })} />
      </label>
      <label>
        <span className="meta">Smart model</span>
        <input className="field mono" spellCheck={false} aria-label={`${label} smart model`} value={models.smart} onChange={(e) => update((d) => { d.providers[key].smart = e.target.value; }, { debounce: true })} />
      </label>
    </div>
  );
}

function ProviderCard({ id, status }: { id: ProviderId; status: ProviderStatus | undefined }) {
  const { settings: s, update, refreshProviders } = useStore();
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const label = PROVIDER_LABEL[id];
  const secret = PROVIDER_SECRET[id];

  const test = async () => {
    setTesting(true);
    setResult(null);
    try {
      setResult({ ok: true, text: await api.testProvider(id) });
    } catch (e) {
      setResult({ ok: false, text: errorMessage(e) });
    } finally {
      setTesting(false);
    }
  };

  return (
    <section className="set-provider" aria-label={label}>
      <header className="set-provider-head">
        <h4>{label}</h4>
        {status && <Chip tone={status.ready ? 'ok' : 'warn'}>{status.ready ? 'Ready' : status.note ?? 'Not ready'}</Chip>}
        {status?.supportsVideo && <Chip>Takes video</Chip>}
        {id === 'cli_bridge' && <Chip tone="warn">Slower start, about 1.5 to 4 s</Chip>}
        <span className="grow" />
        {result && <Result ok={result.ok}>{result.text}</Result>}
        <Button size="sm" disabled={testing} onClick={() => void test()}>{testing ? 'Testing' : 'Test'}</Button>
      </header>

      {id === 'openai_compat' && (
        <label className="set-field-wide">
          <span className="meta">Base URL</span>
          <input className="field mono" spellCheck={false} aria-label="OpenAI compatible base URL" placeholder="http://localhost:11434/v1" value={s.providers.openaiCompat.baseUrl} onChange={(e) => update((d) => { d.providers.openaiCompat.baseUrl = e.target.value; }, { debounce: true })} />
        </label>
      )}

      {id === 'cli_bridge' ? (
        <>
          <Row label="Use the CLI bridge" hint="Runs a command line tool you are already signed in to, so no API key is needed.">
            <Switch label="Use the CLI bridge" checked={s.providers.cliBridge.enabled} onChange={(on) => update((d) => { d.providers.cliBridge.enabled = on; })} />
          </Row>
          <Row label="Tool">
            <Segmented label="CLI tool" value={s.providers.cliBridge.tool} options={[{ value: 'claude', label: 'Claude' }, { value: 'gemini', label: 'Gemini' }]} onChange={(tool) => update((d) => { d.providers.cliBridge.tool = tool; })} />
          </Row>
          <label className="set-field-wide">
            <span className="meta">Model</span>
            <input className="field mono" spellCheck={false} aria-label="CLI bridge model" placeholder="The tool's own default" value={s.providers.cliBridge.model} onChange={(e) => update((d) => { d.providers.cliBridge.model = e.target.value; }, { debounce: true })} />
          </label>
        </>
      ) : (
        <ModelFields id={id} settings={s} />
      )}

      {secret && (
        <div className="set-field-wide">
          <span className="meta">API key</span>
          <SecretField name={secret} saved={status?.hasKey ?? false} label={`${label} API key`} savedLabel="Key saved" placeholder="Paste your API key" onChanged={refreshProviders} />
          {id === 'openai_compat' && <span className="meta">Local servers such as Ollama and LM Studio need no key.</span>}
        </div>
      )}
    </section>
  );
}

export function Providers() {
  const { settings: s, providers, update, refreshProviders } = useStore();
  const { localOnly } = s.privacy;
  const cliOn = s.providers.cliBridge.enabled;
  // Readiness depends on keys, Local only mode and the CLI switch, so ask again when they change.
  useEffect(() => {
    void refreshProviders().catch(() => undefined);
  }, [refreshProviders, localOnly, cliOn]);

  return (
    <Page lead="Bring your own key. Keys are stored in Windows Credential Manager and are never written to a settings file.">
      <Group title="Defaults">
        <Row label="Default provider">
          <select className="field set-select" aria-label="Default provider" value={s.providers.defaultProvider} onChange={(e) => update((d) => { d.providers.defaultProvider = e.target.value as ProviderId; })}>
            {ORDER.map((id) => <option key={id} value={id}>{PROVIDER_LABEL[id]}</option>)}
          </select>
        </Row>
        <Row label="Default model" hint="Fast answers sooner. Smart reasons longer.">
          <Segmented label="Default model" value={s.providers.defaultTier} options={[{ value: 'fast', label: 'Fast' }, { value: 'smart', label: 'Smart' }]} onChange={(tier) => update((d) => { d.providers.defaultTier = tier; })} />
        </Row>
      </Group>

      <section className="set-group" aria-label="Providers">
        <h3>Providers</h3>
        <div className="set-providers">
          {ORDER.map((id) => <ProviderCard key={id} id={id} status={providers.find((p) => p.id === id)} />)}
        </div>
      </section>

      <Group title="Images">
        <Row label="Recent images kept" hint="How many earlier captures stay in a request as pixels. Older ones stay as text only.">
          <SliderRow label="Recent images kept" min={0} max={8} value={s.vision.recentImages} format={(v) => String(v)} onChange={(v) => update((d) => { d.vision.recentImages = v; }, { debounce: true })} />
        </Row>
        <Row label="Send at native size up to" hint="Captures whose longest edge fits are sent untouched, so small text stays sharp.">
          <NumberField label="Native size edge" min={256} max={4096} suffix="px" value={s.vision.nativeMaxEdge} onChange={(v) => update((d) => { d.vision.nativeMaxEdge = v; d.vision.downscaleMaxEdge = Math.max(d.vision.downscaleMaxEdge, v); }, { debounce: true })} />
        </Row>
        <Row label="Shrink larger captures to" hint="Bigger captures are scaled down to this edge to keep answers quick.">
          <NumberField label="Downscale edge" min={s.vision.nativeMaxEdge} max={8192} suffix="px" value={s.vision.downscaleMaxEdge} onChange={(v) => update((d) => { d.vision.downscaleMaxEdge = v; }, { debounce: true })} />
        </Row>
      </Group>
    </Page>
  );
}
