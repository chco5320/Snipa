/** Layout and input pieces shared by the Settings sections. */
import { type ReactNode, useEffect, useId, useRef, useState } from 'react';
import { api, errorMessage, type SecretName } from '../../lib/ipc';
import { Button } from '../../ui/kit';

/** A section's content: one line of context, then its groups. The title sits in the window's top bar. */
export function Page({ lead, children }: { lead: string; children: ReactNode }) {
  return (
    <div className="set-page">
      <p className="set-lead muted">{lead}</p>
      {children}
    </div>
  );
}

/** A titled run of related rows on one raised surface. */
export function Group({ title, note, children }: { title?: string; note?: ReactNode; children: ReactNode }) {
  const id = useId();
  return (
    <section className="set-group" aria-labelledby={title ? id : undefined}>
      {title && <h3 id={id}>{title}</h3>}
      <div className="set-card">{children}</div>
      {note && <p className="meta set-group-note">{note}</p>}
    </section>
  );
}

/** Label and hint on the left, the control on the right. `stack` puts the control underneath. */
export function Row({ label, hint, stack, children }: { label: string; hint?: ReactNode; stack?: boolean; children: ReactNode }) {
  return (
    <div className={stack ? 'set-row set-row--stack' : 'set-row'}>
      <div className="set-row-text">
        <span className="set-row-label">{label}</span>
        {hint && <span className="meta">{hint}</span>}
      </div>
      <div className="set-row-control">{children}</div>
    </div>
  );
}

export type ChipTone = 'ok' | 'warn' | 'alert' | 'quiet';

export function Chip({ tone = 'quiet', children }: { tone?: ChipTone; children: ReactNode }) {
  return <span className={`set-chip set-chip--${tone}`}>{children}</span>;
}

/** Radio pills where single options can be switched off (recording presets above the cap). */
export function Choices<T extends string | number>({ value, options, onChange, label }: {
  value: T | null;
  options: ReadonlyArray<{ value: T; label: string; disabled?: boolean; why?: string }>;
  onChange: (next: T) => void;
  label: string;
}) {
  return (
    <div className="segmented" role="radiogroup" aria-label={label}>
      {options.map((o) => (
        <button key={String(o.value)} type="button" role="radio" aria-checked={o.value === value} disabled={o.disabled} title={o.disabled ? o.why : undefined} onClick={() => onChange(o.value)}>
          {o.label}
        </button>
      ))}
    </div>
  );
}

/**
 * A number box that only ever reports values inside `min..max`. Typing is free; a valid value is
 * reported as typed, and leaving the box snaps whatever is there into range.
 */
export function NumberField({ value, min, max, onChange, label, suffix }: { value: number; min: number; max: number; onChange: (next: number) => void; label: string; suffix?: string }) {
  const [draft, setDraft] = useState(String(value));
  const focused = useRef(false);
  useEffect(() => {
    if (!focused.current) setDraft(String(value));
  }, [value]);
  const clamp = (n: number) => Math.min(max, Math.max(min, Math.round(n)));
  return (
    <span className="set-number">
      <input
        className="field"
        inputMode="numeric"
        aria-label={label}
        value={draft}
        onFocus={() => { focused.current = true; }}
        onChange={(e) => {
          const text = e.target.value.replace(/[^0-9]/g, '');
          setDraft(text);
          const n = Number(text);
          if (text !== '' && n >= min && n <= max) onChange(n);
        }}
        onBlur={() => {
          focused.current = false;
          const n = draft === '' ? value : clamp(Number(draft));
          setDraft(String(n));
          if (n !== value) onChange(n);
        }}
      />
      {suffix && <span className="meta">{suffix}</span>}
    </span>
  );
}

/** A slider with its value written beside it. */
export function SliderRow({ value, min, max, step = 1, onChange, label, format }: { value: number; min: number; max: number; step?: number; onChange: (next: number) => void; label: string; format: (v: number) => string }) {
  return (
    <span className="set-slider">
      <input type="range" className="slider" aria-label={label} aria-valuetext={format(value)} value={value} min={min} max={max} step={step} onChange={(e) => onChange(Number(e.target.value))} />
      <span className="meta set-slider-value">{format(value)}</span>
    </span>
  );
}

/** A folder or file chosen with a native picker: shows the path, never a free text box. */
export function PathPicker({ path, emptyLabel, pickLabel, onPick, onClear }: { path: string; emptyLabel: string; pickLabel: string; onPick: () => Promise<string | null>; onClear?: () => void }) {
  const [error, setError] = useState<string | null>(null);
  const pick = async () => {
    setError(null);
    try {
      await onPick();
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  return (
    <span className="set-path">
      <span className={path ? 'set-path-value selectable truncate' : 'set-path-value muted truncate'} title={path || undefined}>{path || emptyLabel}</span>
      <Button size="sm" onClick={() => void pick()}>{pickLabel}</Button>
      {path && onClear && <Button size="sm" variant="ghost" onClick={onClear}>Use default</Button>}
      {error && <span className="meta set-error" role="alert">{error}</span>}
    </span>
  );
}

/**
 * Write-only secret box. The stored value is never read back: the box only ever holds what was
 * just typed, and it is emptied the moment the value is handed to Windows Credential Manager.
 */
export function SecretField({ name, saved, label, savedLabel, placeholder, onChanged }: {
  name: SecretName;
  saved: boolean;
  /** Accessible name of the box, such as "Gemini API key". */
  label: string;
  /** Shown when a value is stored, such as "Key saved". */
  savedLabel: string;
  placeholder: string;
  onChanged: () => void | Promise<void>;
}) {
  const [value, setValue] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const act = async (work: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await work();
      await onChanged();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  const save = () => act(async () => {
    const secret = value.trim();
    setValue('');
    await api.setSecret(name, secret);
  });
  const remove = () => act(() => api.deleteSecret(name));

  return (
    <div className="set-secret">
      <form className="set-secret-form" onSubmit={(e) => { e.preventDefault(); if (value.trim() && !busy) void save(); }}>
        <input
          className="field mono"
          type="password"
          autoComplete="off"
          spellCheck={false}
          aria-label={label}
          placeholder={saved ? 'Paste a new value to replace it' : placeholder}
          value={value}
          onChange={(e) => setValue(e.target.value)}
        />
        <Button type="submit" size="sm" disabled={!value.trim() || busy}>{saved ? 'Replace' : 'Save'}</Button>
      </form>
      <div className="set-secret-state">
        {saved ? <Chip tone="ok">{savedLabel}</Chip> : <Chip>Not set</Chip>}
        {saved && <Button size="sm" variant="danger" disabled={busy} onClick={() => void remove()}>Remove</Button>}
        {error && <span className="meta set-error" role="alert">{error}</span>}
      </div>
    </div>
  );
}

/** One line of result text after an action: quiet for success, alert for failure. */
export function Result({ ok, children }: { ok: boolean; children: ReactNode }) {
  return <span className={ok ? 'meta set-ok' : 'meta set-error'} role={ok ? 'status' : 'alert'}>{children}</span>;
}

/** A destructive button that asks once more before it acts. */
export function ConfirmButton({ label, confirmLabel, disabled, onConfirm }: { label: string; confirmLabel: string; disabled?: boolean; onConfirm: () => void }) {
  const [armed, setArmed] = useState(false);
  if (!armed) return <Button size="sm" disabled={disabled} onClick={() => setArmed(true)}>{label}</Button>;
  return (
    <span className="set-confirm" role="group" aria-label={`Confirm: ${label}`}>
      <Button size="sm" variant="danger" disabled={disabled} onClick={() => { setArmed(false); onConfirm(); }}>{confirmLabel}</Button>
      <Button size="sm" variant="ghost" onClick={() => setArmed(false)}>Cancel</Button>
    </span>
  );
}
