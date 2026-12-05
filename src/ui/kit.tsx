/**
 * The small shared control kit. Every view builds from these so controls look and behave the
 * same everywhere. Styles live in `theme/base.css`; this file adds behaviour only.
 */
import { type ButtonHTMLAttributes, type ReactNode, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

type TipSide = 'top' | 'bottom' | 'left' | 'right';

/** Hover / focus label for an icon: the words stay the accessible name. */
export function Tip({ text, shortcut, side = 'bottom', children }: { text: string; shortcut?: string; side?: TipSide; children: ReactNode }) {
  const anchor = useRef<HTMLSpanElement>(null);
  const bubble = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const timer = useRef<number | undefined>(undefined);

  const show = useCallback(() => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setOpen(true), 350);
  }, []);
  const hide = useCallback(() => {
    window.clearTimeout(timer.current);
    setOpen(false);
    setPos(null);
  }, []);
  useEffect(() => () => window.clearTimeout(timer.current), []);

  // Place the bubble on the requested side, flipping / clamping so it never leaves the window.
  useLayoutEffect(() => {
    if (!open || !anchor.current || !bubble.current) return;
    const a = anchor.current.getBoundingClientRect();
    const b = bubble.current.getBoundingClientRect();
    const gap = 6;
    const fits: Record<TipSide, boolean> = {
      bottom: a.bottom + gap + b.height <= window.innerHeight,
      top: a.top - gap - b.height >= 0,
      right: a.right + gap + b.width <= window.innerWidth,
      left: a.left - gap - b.width >= 0,
    };
    const order: TipSide[] = [side, 'bottom', 'top', 'right', 'left'];
    const s = order.find((x) => fits[x]) ?? side;
    let left = s === 'left' ? a.left - gap - b.width : s === 'right' ? a.right + gap : a.left + a.width / 2 - b.width / 2;
    let top = s === 'top' ? a.top - gap - b.height : s === 'bottom' ? a.bottom + gap : a.top + a.height / 2 - b.height / 2;
    left = Math.max(2, Math.min(left, window.innerWidth - b.width - 2));
    top = Math.max(2, Math.min(top, window.innerHeight - b.height - 2));
    setPos({ left, top });
  }, [open, side]);

  return (
    <span ref={anchor} style={{ display: 'inline-flex' }} onMouseEnter={show} onMouseLeave={hide} onFocus={show} onBlur={hide} onMouseDown={hide}>
      {children}
      {open &&
        createPortal(
          <div ref={bubble} role="tooltip" className="tip" style={{ left: pos?.left ?? 0, top: pos?.top ?? 0, visibility: pos ? 'visible' : 'hidden' }}>
            {text}
            {shortcut ? <kbd>{shortcut}</kbd> : null}
          </div>,
          document.body,
        )}
    </span>
  );
}

interface IconButtonProps extends Omit<ButtonHTMLAttributes<HTMLButtonElement>, 'title'> {
  /** The verb. Shown on hover and used as the accessible name. */
  tip: string;
  shortcut?: string;
  size?: 'sm' | 'md';
  variant?: 'plain' | 'primary' | 'danger';
  pressed?: boolean;
  tipSide?: TipSide;
}

export function IconButton({ tip, shortcut, size = 'md', variant = 'plain', pressed, tipSide, className = '', children, ...rest }: IconButtonProps) {
  const cls = ['icon-btn', size === 'sm' && 'icon-btn--sm', variant === 'primary' && 'icon-btn--primary', variant === 'danger' && 'icon-btn--danger', className].filter(Boolean).join(' ');
  return (
    <Tip text={tip} shortcut={shortcut} side={tipSide}>
      <button type="button" className={cls} aria-label={tip} aria-pressed={pressed} {...rest}>
        {children}
      </button>
    </Tip>
  );
}

interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: 'plain' | 'primary' | 'danger' | 'ghost';
  size?: 'sm' | 'md';
}

export function Button({ variant = 'plain', size = 'md', className = '', ...rest }: ButtonProps) {
  const cls = ['btn', size === 'sm' && 'btn--sm', variant !== 'plain' && `btn--${variant}`, className].filter(Boolean).join(' ');
  return <button type="button" className={cls} {...rest} />;
}

export function Switch({ checked, onChange, label, disabled }: { checked: boolean; onChange: (next: boolean) => void; label: string; disabled?: boolean }) {
  return <button type="button" role="switch" className="switch" aria-checked={checked} aria-label={label} disabled={disabled} onClick={() => onChange(!checked)} />;
}

export function Segmented<T extends string | number>({ value, options, onChange, label }: { value: T; options: ReadonlyArray<{ value: T; label: string }>; onChange: (next: T) => void; label: string }) {
  return (
    <div className="segmented" role="radiogroup" aria-label={label}>
      {options.map((o) => (
        <button key={String(o.value)} type="button" role="radio" aria-checked={o.value === value} onClick={() => onChange(o.value)}>
          {o.label}
        </button>
      ))}
    </div>
  );
}

export function Slider({ value, min, max, step = 1, onChange, label }: { value: number; min: number; max: number; step?: number; onChange: (next: number) => void; label: string }) {
  return <input type="range" className="slider" aria-label={label} value={value} min={min} max={max} step={step} onChange={(e) => onChange(Number(e.target.value))} />;
}

export function Kbd({ children }: { children: ReactNode }) {
  return <kbd className="kbd">{children}</kbd>;
}

export function Spinner({ label = 'Working' }: { label?: string }) {
  return <span className="spinner" role="status" aria-label={label} />;
}
