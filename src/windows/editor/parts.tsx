/** Presentational pieces of the classic editor: tool options, export menu, redact panel, close guard. */
import { type KeyboardEvent, useEffect, useRef, useState } from 'react';
import { ChevronDown, ImageDown, X } from 'lucide-react';
import type { ImageFormat, Redaction } from '../../lib/types';
import { Button, IconButton, Slider, Spinner, Tip } from '../../ui/kit';
import type { Rect, Tool } from './model';
import { type Ink, MARKER_INKS, PEN_INKS, PII_LABEL } from './tools';

export interface InkSetting { color: string; size: number }

function Swatches({ inks, value, onChange, label }: { inks: readonly Ink[]; value: string; onChange: (color: string) => void; label: string }) {
  return (
    <div className="ed-swatches" role="radiogroup" aria-label={label}>
      {inks.map((ink) => (
        <Tip key={ink.value} text={ink.name}>
          <button type="button" role="radio" aria-checked={ink.value === value} aria-label={ink.name} className="ed-swatch" style={{ background: ink.value }} onClick={() => onChange(ink.value)} />
        </Tip>
      ))}
    </div>
  );
}

interface ToolOptionsProps {
  tool: Tool;
  pen: InkSetting;
  marker: InkSetting;
  onPen: (next: InkSetting) => void;
  onMarker: (next: InkSetting) => void;
  cropDraft: Rect | null;
  onApplyCrop: () => void;
  onCancelCrop: () => void;
  onHideRuler: () => void;
}

/** The strip beside the tools: whatever the active tool can be adjusted with. */
export function ToolOptions({ tool, pen, marker, onPen, onMarker, cropDraft, onApplyCrop, onCancelCrop, onHideRuler }: ToolOptionsProps) {
  if (tool === 'highlighter') {
    return (
      <div className="ed-options">
        <Swatches inks={MARKER_INKS} value={marker.color} onChange={(color) => onMarker({ ...marker, color })} label="Highlighter colour" />
        <label className="ed-size">
          <span className="meta">Width</span>
          <Slider label="Highlighter width" min={8} max={72} value={marker.size} onChange={(size) => onMarker({ ...marker, size })} />
          <span className="meta ed-size-value">{marker.size}</span>
        </label>
      </div>
    );
  }
  if (tool === 'eraser') return <div className="ed-options"><span className="meta">Click or drag across a mark to remove all of it</span></div>;
  if (tool === 'ruler') {
    return (
      <div className="ed-options">
        <span className="meta">Drag or use arrow keys to move. Drag an end, scroll over it, or press [ and ] to rotate.</span>
        <Button size="sm" onClick={onHideRuler}>Hide ruler</Button>
      </div>
    );
  }
  if (tool === 'crop') {
    return (
      <div className="ed-options">
        <span className="meta" aria-live="polite">{cropDraft ? `${cropDraft.w} × ${cropDraft.h}` : ''}</span>
        <Button size="sm" onClick={onApplyCrop}>Apply crop</Button>
        <Button size="sm" variant="ghost" onClick={onCancelCrop}>Cancel</Button>
        <span className="meta ed-hint">Enter applies. Arrow keys move, Shift with arrows resizes.</span>
      </div>
    );
  }
  return (
    <div className="ed-options">
      <Swatches inks={PEN_INKS} value={pen.color} onChange={(color) => onPen({ ...pen, color })} label="Ink colour" />
      <label className="ed-size">
        <span className="meta">Size</span>
        <Slider label="Stroke size" min={1} max={40} value={pen.size} onChange={(size) => onPen({ ...pen, size })} />
        <span className="meta ed-size-value">{pen.size}</span>
      </label>
      {tool !== 'pen' && <span className="meta ed-hint">{tool === 'arrow' ? 'Shift snaps the angle' : tool === 'rect' ? 'Shift draws a square' : 'Shift draws a circle'}</span>}
    </div>
  );
}

const FORMATS: ReadonlyArray<{ format: ImageFormat; label: string }> = [
  { format: 'png', label: 'PNG image' },
  { format: 'jpg', label: 'JPG image' },
  { format: 'gif', label: 'GIF image' },
];

/** "Save as" with its format menu. The menu closes when its own button is pressed again. */
export function SaveAsMenu({ disabled, onPick }: { disabled: boolean; onPick: (format: ImageFormat) => void }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const menu = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    menu.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus();
    const away = (e: PointerEvent) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    };
    window.addEventListener('pointerdown', away);
    return () => window.removeEventListener('pointerdown', away);
  }, [open]);

  const onKey = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === 'Escape') {
      e.stopPropagation();
      setOpen(false);
      root.current?.querySelector<HTMLButtonElement>('button')?.focus();
      return;
    }
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    e.preventDefault();
    const items = [...(menu.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? [])];
    const at = items.indexOf(document.activeElement as HTMLButtonElement);
    items[(at + (e.key === 'ArrowDown' ? 1 : items.length - 1)) % items.length]?.focus();
  };

  return (
    <div className="ed-menu-root" ref={root} onKeyDown={onKey}>
      <Tip text="Save as">
        <button type="button" className="icon-btn ed-menu-btn" aria-label="Save as" aria-haspopup="menu" aria-expanded={open} disabled={disabled} onClick={() => setOpen((o) => !o)}>
          <ImageDown size={18} />
          <ChevronDown size={12} />
        </button>
      </Tip>
      {open && (
        <div className="ed-menu" role="menu" aria-label="Save as" ref={menu}>
          {FORMATS.map((f) => (
            <button key={f.format} type="button" role="menuitem" onClick={() => { setOpen(false); onPick(f.format); }}>
              {f.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

export type PiiState =
  | { status: 'loading' }
  | { status: 'error'; message: string }
  | { status: 'ready'; items: Redaction[]; picked: boolean[] };

interface RedactPanelProps {
  state: PiiState;
  onToggle: (index: number) => void;
  onApply: () => void;
  onRetry: () => void;
  onClose: () => void;
}

/** Review list for Quick redact: every found item can be unticked before the boxes are applied. */
export function RedactPanel({ state, onToggle, onApply, onRetry, onClose }: RedactPanelProps) {
  const count = state.status === 'ready' ? state.picked.filter(Boolean).length : 0;
  return (
    <aside className="ed-panel" aria-label="Quick redact">
      <div className="ed-panel-head">
        <h2>Quick redact</h2>
        <IconButton tip="Close quick redact" size="sm" onClick={onClose}><X size={16} /></IconButton>
      </div>
      {state.status === 'loading' && <div className="ed-panel-state"><Spinner label="Reading text" /><span className="muted">Reading the text in this snip</span></div>}
      {state.status === 'error' && (
        <div className="ed-panel-state" role="alert">
          <strong>Text recognition is unavailable</strong>
          <span className="muted selectable">{state.message}</span>
          <Button size="sm" onClick={onRetry}>Try again</Button>
        </div>
      )}
      {state.status === 'ready' && state.items.length === 0 && (
        <div className="ed-panel-state">
          <strong>Nothing to redact</strong>
          <span className="muted">No emails, phone numbers or card numbers were found in this snip.</span>
        </div>
      )}
      {state.status === 'ready' && state.items.length > 0 && (
        <>
          <ul className="ed-pii">
            {state.items.map((item, i) => (
              <li key={`${item.kind}-${item.rect.x}-${item.rect.y}-${i}`}>
                <label>
                  <input type="checkbox" checked={state.picked[i]} onChange={() => onToggle(i)} />
                  <span className="ed-pii-text">
                    <span className="meta">{PII_LABEL[item.kind]}</span>
                    <span className="truncate">{item.text}</span>
                  </span>
                </label>
              </li>
            ))}
          </ul>
          <Button onClick={onApply} disabled={count === 0}>{count === 1 ? 'Redact 1 item' : `Redact ${count} items`}</Button>
        </>
      )}
      <p className="meta ed-panel-note">Text recognition runs on this PC. Nothing is uploaded.</p>
    </aside>
  );
}

/** Asked before the window closes with unsaved edits. */
export function CloseGuard({ busy, onSave, onDiscard, onCancel }: { busy: boolean; onSave: () => void; onDiscard: () => void; onCancel: () => void }) {
  const first = useRef<HTMLButtonElement>(null);
  useEffect(() => first.current?.focus(), []);
  // Keep Tab inside the dialog while it is open.
  const trap = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === 'Escape') {
      e.stopPropagation();
      onCancel();
      return;
    }
    if (e.key !== 'Tab') return;
    const items = [...e.currentTarget.querySelectorAll<HTMLButtonElement>('button:not(:disabled)')];
    if (items.length === 0) return;
    const at = items.indexOf(document.activeElement as HTMLButtonElement);
    e.preventDefault();
    items[(at + (e.shiftKey ? items.length - 1 : 1)) % items.length].focus();
  };
  return (
    <div className="ed-scrim">
      <div className="ed-dialog" role="alertdialog" aria-modal="true" aria-labelledby="ed-guard-title" aria-describedby="ed-guard-body" onKeyDown={trap}>
        <h2 id="ed-guard-title">Save your changes?</h2>
        <p id="ed-guard-body" className="muted">This snip has edits that are not saved yet. Closing now discards them.</p>
        <div className="ed-dialog-actions">
          <button ref={first} type="button" className="btn btn--primary" disabled={busy} onClick={onSave}>Save and close</button>
          <Button variant="danger" disabled={busy} onClick={onDiscard}>Discard</Button>
          <Button variant="ghost" disabled={busy} onClick={onCancel}>Keep editing</Button>
        </div>
      </div>
    </div>
  );
}
