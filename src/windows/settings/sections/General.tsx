import type { ContextPlan } from '../../../lib/types';
import { Segmented, Switch } from '../../../ui/kit';
import { ACCENTS, PANEL_SIZES } from '../constants';
import { Group, Page, Row, SliderRow } from '../parts';
import { useStore } from '../store';

const PLANS: ReadonlyArray<{ value: ContextPlan; label: string; detail: string }> = [
  { value: 'abort_resend', label: 'Abort and resend', detail: 'Stops the first answer and asks again with your context. One focused answer, and nothing is spent finishing the wrong one.' },
  { value: 'append', label: 'Append to thread', detail: 'Lets the first answer finish, then sends your context as a follow up. You keep both answers and pay for both.' },
];

export function General() {
  const { settings: s, update } = useStore();
  return (
    <Page lead="How Snipa looks and how answers reach you.">
      <Group title="Appearance">
        <Row label="Theme">
          <Segmented label="Theme" value={s.theme} onChange={(theme) => update((d) => { d.theme = theme; })} options={[{ value: 'dark', label: 'Dark' }, { value: 'light', label: 'Light' }, { value: 'system', label: 'Match Windows' }]} />
        </Row>
        <Row label="Accent" hint="One colour marks what is selected and the main action.">
          <div className="set-accents" role="radiogroup" aria-label="Accent">
            {ACCENTS.map((a) => (
              <button key={a.value} type="button" role="radio" aria-checked={s.accent.toLowerCase() === a.value} aria-label={a.name} title={a.name} className="set-accent" style={{ background: a.value }} onClick={() => update((d) => { d.accent = a.value; })} />
            ))}
          </div>
        </Row>
      </Group>

      <Group title="Answers">
        <Row label="When an answer arrives" hint={s.delivery === 'auto_popup' ? 'The chat panel opens by itself and never takes the keyboard.' : 'A badge lights up on the Window. Click it to open the chat panel.'}>
          <Segmented label="When an answer arrives" value={s.delivery} onChange={(delivery) => update((d) => { d.delivery = delivery; })} options={[{ value: 'auto_popup', label: 'Auto popup' }, { value: 'alert_badge', label: 'Alert badge' }]} />
        </Row>
        <Row label="Click-to-capture cooldown" hint="Minimum wait between interior clicks in tap mode, to prevent accidental rapid-fire captures.">
          <SliderRow
            label="Click-to-capture cooldown"
            min={0}
            max={30}
            step={0.5}
            value={s.clickToCaptureCooldownS}
            format={(v) => (v === 0 ? 'Off' : `${v} s`)}
            onChange={(v) => update((d) => { d.clickToCaptureCooldownS = v; }, { debounce: true })}
          />
        </Row>
      </Group>

      <Group title="Quick Context">
        <Row label="Offer Quick Context after a capture" hint="A small box counts down in the corner of the Window. Click it to add a question.">
          <Switch label="Offer Quick Context after a capture" checked={s.quickContext.enabled} onChange={(on) => update((d) => { d.quickContext.enabled = on; })} />
        </Row>
        <Row label="Countdown">
          <SliderRow label="Countdown seconds" min={2} max={15} step={0.5} value={s.quickContext.seconds} format={(v) => `${v} s`} onChange={(v) => update((d) => { d.quickContext.seconds = v; }, { debounce: true })} />
        </Row>
        <Row label="When you add context" stack>
          <div className="set-options" role="radiogroup" aria-label="When you add context">
            {PLANS.map((p) => (
              <button key={p.value} type="button" role="radio" aria-checked={s.quickContext.plan === p.value} className="set-option" onClick={() => update((d) => { d.quickContext.plan = p.value; })}>
                <span className="set-option-title">{p.label}</span>
                <span className="meta">{p.detail}</span>
              </button>
            ))}
          </div>
        </Row>
      </Group>

      <Group title="Chat panel">
        <Row label="Chat layout" hint={s.chat.useHarness ? 'One centralized workspace window with tabs across the top for all open Windows.' : 'A separate floating chat panel for each open Window.'}>
          <Segmented
            label="Chat layout"
            value={s.chat.useHarness ? 'harness' : 'panels'}
            options={[{ value: 'harness', label: 'Tabbed workspace' }, { value: 'panels', label: 'Separate panels' }]}
            onChange={(v) => update((d) => { d.chat.useHarness = v === 'harness'; })}
          />
        </Row>
        <Row label="Open chat on Window creation" hint="Populate the chat and preferences for a Window as soon as you draw it, before your first capture.">
          <Switch label="Open chat on Window creation" checked={s.chat.openOnWindowCreate} onChange={(on) => update((d) => { d.chat.openOnWindowCreate = on; })} />
        </Row>
        <Row label="Start answers hidden" hint="Every answer stays covered until you click its eye. Useful for quizzing yourself.">
          <Switch label="Start answers hidden" checked={s.chat.startAnswersHidden} onChange={(on) => update((d) => { d.chat.startAnswersHidden = on; })} />
        </Row>
        <Row label="Panel opacity">
          <SliderRow label="Panel opacity" min={40} max={100} value={Math.round(s.chat.panelOpacity * 100)} format={(v) => `${v}%`} onChange={(v) => update((d) => { d.chat.panelOpacity = v / 100; }, { debounce: true })} />
        </Row>
        <Row label="Default panel size">
          <Segmented label="Default panel size" value={s.chat.defaultSize} options={PANEL_SIZES} onChange={(size) => update((d) => { d.chat.defaultSize = size; })} />
        </Row>
      </Group>
    </Page>
  );
}
