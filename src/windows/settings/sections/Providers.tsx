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

const OPENAI_PRESETS: ReadonlyArray<{ label: string; baseUrl: string; fast: string; smart: string }> = [
  { label: 'OpenAI', baseUrl: 'https://api.openai.com/v1', fast: 'gpt-4o-mini', smart: 'gpt-4o' },
  { label: 'OpenRouter', baseUrl: 'https://openrouter.ai/api/v1', fast: 'openai/gpt-4o-mini', smart: 'anthropic/claude-sonnet-4' },
  { label: 'Ollama', baseUrl: 'http://localhost:11434/v1', fast: 'qwen2.5vl', smart: 'qwen2.5vl' },
  { label: 'LM Studio', baseUrl: 'http://localhost:1234/v1', fast: '', smart: '' },
];

/** Mirrors `openai_compat::chat_completions_url` so the user sees the exact route Snipa calls. */
function previewEndpoint(baseUrl: string): { ok: true; url: string } | { ok: false; note: string } {
  const trimmed = baseUrl.trim();
  if (!trimmed) return { ok: false, note: 'Enter a base URL starting with https:// (cloud) or http:// (local server).' };
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      return { ok: false, note: 'Base URL must start with http:// or https://.' };
    }
    const base = trimmed.split(/[?#]/)[0].replace(/\/+$/, '');
    if (base.endsWith('/chat/completions')) return { ok: true, url: base };
    const path = parsed.pathname.replace(/^\/+|\/+$/g, '');
    return { ok: true, url: path ? `${base}/chat/completions` : `${base}/v1/chat/completions` };
  } catch {
    return { ok: false, note: 'Include the scheme: e.g. https://api.openai.com/v1 or http://localhost:11434/v1.' };
  }
}

function ModelFields({ id, settings, listId }: { id: ProviderId; settings: Settings; listId?: string }) {
  const { update } = useStore();
  const key = MODELS_KEY[id];
  if (!key) return null;
  const models = settings.providers[key];
  const label = PROVIDER_LABEL[id];
  const fastPlaceholder = id === 'openai_compat' ? 'e.g. gpt-4o-mini or qwen2.5vl' : undefined;
  const smartPlaceholder = id === 'openai_compat' ? 'e.g. gpt-4o or openai/gpt-4o' : undefined;
  return (
    <div className="set-fields">
      <label>
        <span className="meta">Fast model</span>
        <input className="field mono" spellCheck={false} list={listId} placeholder={fastPlaceholder} aria-label={`${label} fast model`} value={models.fast} onChange={(e) => update((d) => { d.providers[key].fast = e.target.value; }, { debounce: true })} />
      </label>
      <label>
        <span className="meta">Smart model</span>
        <input className="field mono" spellCheck={false} list={listId} placeholder={smartPlaceholder} aria-label={`${label} smart model`} value={models.smart} onChange={(e) => update((d) => { d.providers[key].smart = e.target.value; }, { debounce: true })} />
      </label>
    </div>
  );
}

function ProviderCard({ id, status }: { id: ProviderId; status: ProviderStatus | undefined }) {
  const { settings: s, update, refreshProviders } = useStore();
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [fetchingModels, setFetchingModels] = useState(false);
  const [fetchedModels, setFetchedModels] = useState<string[]>([]);
  const [modelsMsg, setModelsMsg] = useState<{ ok: boolean; text: string } | null>(null);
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

  const fetchModels = async () => {
    setFetchingModels(true);
    setModelsMsg(null);
    try {
      const list = await api.listOpenaiModels();
      setFetchedModels(list);
      setModelsMsg(list.length
        ? { ok: true, text: `Found ${list.length} model${list.length === 1 ? '' : 's'} — pick from the Fast / Smart fields` }
        : { ok: false, text: 'Server returned an empty model list' });
    } catch (e) {
      setModelsMsg({ ok: false, text: errorMessage(e) });
    } finally {
      setFetchingModels(false);
    }
  };

  const routePreview = id === 'openai_compat' ? previewEndpoint(s.providers.openaiCompat.baseUrl) : null;

  return (
    <section className="set-provider" aria-label={label}>
      <header className="set-provider-head">
        <h4>{label}</h4>
        {status && <Chip tone={status.ready ? 'ok' : 'warn'}>{status.ready ? 'Ready' : status.note ?? 'Not ready'}</Chip>}
        {status?.supportsVideo && <Chip>Takes video</Chip>}
        {id === 'cli_bridge' && <Chip tone="warn">Slower start, about 1.5 to 4 s</Chip>}
        <span className="grow" />
        {result && <Result ok={result.ok}>{result.text}</Result>}
        {id === 'openai_compat' && (
          <Button size="sm" disabled={fetchingModels} onClick={() => void fetchModels()}>
            {fetchingModels ? 'Fetching' : 'Fetch models'}
          </Button>
        )}
        <Button size="sm" disabled={testing} onClick={() => void test()}>{testing ? 'Testing' : 'Test'}</Button>
      </header>

      {id === 'openai_compat' && (
        <div className="set-field-wide">
          <div className="set-presets" role="group" aria-label="OpenAI compatible presets">
            <span className="meta">Quick fill:</span>
            {OPENAI_PRESETS.map((p) => (
              <Button
                key={p.label}
                size="sm"
                onClick={() => update((d) => {
                  d.providers.openaiCompat.baseUrl = p.baseUrl;
                  if (p.fast) d.providers.openaiCompat.fast = p.fast;
                  if (p.smart) d.providers.openaiCompat.smart = p.smart;
                })}
              >
                {p.label}
              </Button>
            ))}
          </div>
          <label className="set-field-wide">
            <span className="meta">Base URL</span>
            <input className="field mono" spellCheck={false} aria-label="OpenAI compatible base URL" placeholder="https://api.openai.com/v1 or http://localhost:11434/v1" value={s.providers.openaiCompat.baseUrl} onChange={(e) => update((d) => { d.providers.openaiCompat.baseUrl = e.target.value; }, { debounce: true })} />
          </label>
          {routePreview && (
            <span className={routePreview.ok ? 'meta mono' : 'meta set-route-warn'}>
              {routePreview.ok ? `POST ${routePreview.url}` : routePreview.note}
            </span>
          )}
          <span className="meta">
            Use <span className="mono">https://</span> for cloud APIs (OpenAI, OpenRouter) and <span className="mono">http://</span> for local servers. Bare hosts automatically route to <span className="mono">/v1/chat/completions</span>; custom paths (like <span className="mono">/api/v1</span>) keep their prefix. Model IDs must match the provider&apos;s exact name (click <strong>Fetch models</strong> to list them).
          </span>
          {modelsMsg && <Result ok={modelsMsg.ok}>{modelsMsg.text}</Result>}
          {fetchedModels.length > 0 && (
            <datalist id="openai-compat-models">
              {fetchedModels.map((m) => <option key={m} value={m} />)}
            </datalist>
          )}
        </div>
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
        <ModelFields id={id} settings={s} listId={id === 'openai_compat' && fetchedModels.length > 0 ? 'openai-compat-models' : undefined} />
      )}

      {secret && (
        <div className="set-field-wide">
          <span className="meta">API key</span>
          <SecretField name={secret} saved={status?.hasKey ?? false} label={`${label} API key`} savedLabel="Key saved" placeholder="Paste your API key" onChanged={refreshProviders} />
          {id === 'openai_compat' && <span className="meta">Required for remote endpoints (e.g. OpenAI, OpenRouter). Local servers such as Ollama and LM Studio need no key.</span>}
        </div>
      )}
    </section>
  );
}

export function Providers() {
  const { settings: s, providers, update, refreshProviders } = useStore();
  const { localOnly } = s.privacy;
  const cliOn = s.providers.cliBridge.enabled;
  const openaiBase = s.providers.openaiCompat.baseUrl;
  // Readiness depends on keys, Local only mode, the OpenAI base URL and the CLI switch, so ask again when they change.
  useEffect(() => {
    void refreshProviders().catch(() => undefined);
  }, [refreshProviders, localOnly, cliOn, openaiBase]);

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
