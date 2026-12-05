import { Folder, RotateCcw, X } from 'lucide-react';
import { api } from '../../../lib/ipc';
import type { ProviderId, SendTo } from '../../../lib/types';
import { Button, IconButton } from '../../../ui/kit';
import { DEFAULT_PALETTE, PALETTE_NAMES, PROVIDER_LABEL, SEND_TO_OPTIONS } from '../constants';
import { Group, Page, Row, SliderRow } from '../parts';
import { useStore } from '../store';

const PROVIDER_IDS = Object.keys(PROVIDER_LABEL) as ProviderId[];

/** Five small frames drawn the way the native overlay draws a Window: tint, border, white handles. */
function FramePreview({ colors, fill, border }: { colors: string[]; fill: number; border: number }) {
  return (
    <div className="set-preview" role="img" aria-label="Preview of the five Window frames">
      {colors.map((color, i) => (
        <div
          key={i}
          className="set-frame"
          style={{
            background: `color-mix(in srgb, ${color} ${Math.round(fill * 100)}%, transparent)`,
            borderColor: `color-mix(in srgb, ${color} ${Math.round(border * 100)}%, transparent)`,
          }}
        >
          <i /><i /><i /><i />
          <span>{i + 1}</span>
        </div>
      ))}
    </div>
  );
}

export function WindowsSection() {
  const { settings: s, protocols, update } = useStore();
  return (
    <Page lead="The colour of each Window and what it uses when you capture it.">
      <Group title="Frame">
        <FramePreview colors={s.windowPresets.map((p) => p.color)} fill={s.fillOpacity} border={s.borderOpacity} />
        <Row label="Fill opacity" hint="How strongly the Window tints what is under it.">
          <SliderRow label="Fill opacity" min={0} max={30} value={Math.round(s.fillOpacity * 100)} format={(v) => `${v}%`} onChange={(v) => update((d) => { d.fillOpacity = v / 100; }, { debounce: true })} />
        </Row>
        <Row label="Border opacity">
          <SliderRow label="Border opacity" min={40} max={100} value={Math.round(s.borderOpacity * 100)} format={(v) => `${v}%`} onChange={(v) => update((d) => { d.borderOpacity = v / 100; }, { debounce: true })} />
        </Row>
      </Group>

      <Group title="Each Window" note="Default means the Window follows the choices in AI providers, Protocols and Connections.">
        {s.windowPresets.map((preset, i) => {
          const n = i + 1;
          const isDefault = preset.color.toLowerCase() === DEFAULT_PALETTE[i];
          return (
            <div key={i} className="set-window" role="group" aria-label={`Window ${n}`}>
              <div className="set-window-head">
                <input type="color" className="set-color" aria-label={`Window ${n} colour`} value={preset.color} onChange={(e) => update((d) => { d.windowPresets[i].color = e.target.value; }, { debounce: true })} />
                <span className="set-row-label">Window {n}</span>
                <span className="meta">{isDefault ? PALETTE_NAMES[i] : 'Custom colour'}</span>
                <span className="grow" />
                <IconButton tip="Reset to default" size="sm" disabled={isDefault} aria-label={`Reset Window ${n} colour to default`} onClick={() => update((d) => { d.windowPresets[i].color = DEFAULT_PALETTE[i]; })}>
                  <RotateCcw size={14} />
                </IconButton>
              </div>
              <div className="set-window-fields">
                <label>
                  <span className="meta">Protocol</span>
                  <select className="field" aria-label={`Window ${n} protocol`} value={preset.protocol ?? ''} onChange={(e) => update((d) => { d.windowPresets[i].protocol = e.target.value || null; })}>
                    <option value="">Default</option>
                    {protocols.map((p) => <option key={p.name} value={p.name}>{p.title}</option>)}
                  </select>
                </label>
                <label>
                  <span className="meta">Provider</span>
                  <select className="field" aria-label={`Window ${n} provider`} value={preset.provider ?? ''} onChange={(e) => update((d) => { d.windowPresets[i].provider = (e.target.value || null) as ProviderId | null; })}>
                    <option value="">Default</option>
                    {PROVIDER_IDS.map((id) => <option key={id} value={id}>{PROVIDER_LABEL[id]}</option>)}
                  </select>
                </label>
                <label>
                  <span className="meta">Model</span>
                  <input className="field mono" aria-label={`Window ${n} model`} spellCheck={false} placeholder="Default" value={preset.model ?? ''} onChange={(e) => update((d) => { d.windowPresets[i].model = e.target.value.trim() ? e.target.value : null; }, { debounce: true })} />
                </label>
                <label>
                  <span className="meta">Send to</span>
                  <select className="field" aria-label={`Window ${n} send to`} value={preset.sendTo ?? ''} onChange={(e) => update((d) => { d.windowPresets[i].sendTo = (e.target.value || null) as SendTo | null; })}>
                    <option value="">Default</option>
                    {SEND_TO_OPTIONS.map((o) => <option key={o.value} value={o.value}>{o.label}</option>)}
                  </select>
                </label>
              </div>
              <div className="set-window-folder">
                <span className="meta">Capture folder</span>
                <span className="mono truncate set-window-folder__path">{preset.saveDir || 'Default (history only)'}</span>
                <Button size="sm" onClick={() => void api.pickFolder(`Capture folder for Window ${n}`).then((dir) => { if (dir) update((d) => { d.windowPresets[i].saveDir = dir; }); })}>
                  <Folder size={14} /> Choose
                </Button>
                {preset.saveDir && (
                  <IconButton size="sm" tip="Clear capture folder" onClick={() => update((d) => { d.windowPresets[i].saveDir = null; })}>
                    <X size={14} />
                  </IconButton>
                )}
              </div>
            </div>
          );
        })}
      </Group>
    </Page>
  );
}
