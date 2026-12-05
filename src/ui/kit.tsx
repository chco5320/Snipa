/**
 * The small shared control kit. Every view builds from these so controls look and behave the
 * same everywhere. Styles live in `theme/base.css`; this file adds behaviour only.
 */
import { type ButtonHTMLAttributes, type KeyboardEvent as ReactKeyboardEvent, type ReactNode, type Ref, useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { api, isTauri } from '../lib/ipc';

type TipSide = 'top' | 'bottom' | 'left' | 'right';

/** Hover / focus label for an icon: the words stay the accessible name. */
export function Tip({
  text,
  shortcut,
  side = 'bottom',
  protrude = false,
  children,
}: {
  text: string;
  shortcut?: string;
  side?: TipSide;
  protrude?: boolean;
  children: ReactNode;
}) {
  const anchor = useRef<HTMLSpanElement>(null);
  const bubble = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const timer = useRef<number | undefined>(undefined);
  const nativeRef = useRef(false);

  const show = useCallback(() => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => setOpen(true), 350);
  }, []);
  const hide = useCallback(() => {
    window.clearTimeout(timer.current);
    setOpen(false);
    setPos(null);
    if (nativeRef.current) {
      nativeRef.current = false;
      void api.hideTooltip();
    }
  }, []);
  useEffect(
    () => () => {
      window.clearTimeout(timer.current);
      if (nativeRef.current) {
        nativeRef.current = false;
        void api.hideTooltip();
      }
    },
    [],
  );

  useEffect(() => {
    if (!open) return;
    window.addEventListener('blur', hide);
    document.addEventListener('mouseleave', hide);
    return () => {
      window.removeEventListener('blur', hide);
      document.removeEventListener('mouseleave', hide);
    };
  }, [open, hide]);

  // Place the bubble on the requested side, flipping / clamping so it never leaves the window.
  // When running in Tauri with `protrude` (or when every in-viewport side overflows), hand off to
  // a native topmost tooltip window so narrow vertical strips never crop hover labels.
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
    const overflows = !Object.values(fits).some(Boolean);
    if (isTauri && (protrude || overflows)) {
      nativeRef.current = true;
      setPos(null);
      void api.showTooltip({
        anchorX: a.left,
        anchorY: a.top,
        anchorW: a.width,
        anchorH: a.height,
        text,
        shortcut,
        side,
      });
      return;
    }
    if (nativeRef.current) {
      nativeRef.current = false;
      void api.hideTooltip();
    }
    const order: TipSide[] = [side, 'bottom', 'top', 'right', 'left'];
    const s = order.find((x) => fits[x]) ?? side;
    let left = s === 'left' ? a.left - gap - b.width : s === 'right' ? a.right + gap : a.left + a.width / 2 - b.width / 2;
    let top = s === 'top' ? a.top - gap - b.height : s === 'bottom' ? a.bottom + gap : a.top + a.height / 2 - b.height / 2;
    left = Math.max(2, Math.min(left, window.innerWidth - b.width - 2));
    top = Math.max(2, Math.min(top, window.innerHeight - b.height - 2));
    setPos({ left, top });
  }, [open, side, text, shortcut, protrude]);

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
  protrude?: boolean;
}

export function IconButton({
  tip,
  shortcut,
  size = 'md',
  variant = 'plain',
  pressed,
  tipSide,
  protrude,
  className = '',
  children,
  ...rest
}: IconButtonProps) {
  const cls = ['icon-btn', size === 'sm' && 'icon-btn--sm', variant === 'primary' && 'icon-btn--primary', variant === 'danger' && 'icon-btn--danger', className].filter(Boolean).join(' ');
  return (
    <Tip text={tip} shortcut={shortcut} side={tipSide} protrude={protrude}>
      <button type="button" className={cls} aria-label={tip} aria-pressed={pressed} {...rest}>
        {children}
      </button>
    </Tip>
  );
}

interface ButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  variant?: 'plain' | 'primary' | 'danger' | 'ghost';
  size?: 'sm' | 'md';
  ref?: Ref<HTMLButtonElement>;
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

export interface ContextMenuItem {
  id: string;
  label: string;
  icon?: ReactNode;
  hint?: ReactNode;
  danger?: boolean;
  onSelect: () => void;
}

/** Floating portal menu anchored at viewport `(x, y)` for right-click and three-dot menus. */
export function ContextMenu({ open, x, y, label, header, items, onClose }: {
  open: boolean;
  x: number;
  y: number;
  label: string;
  header?: ReactNode;
  items: ReadonlyArray<ContextMenuItem>;
  onClose: () => void;
}) {
  const menu = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;

  useLayoutEffect(() => {
    if (!open || !menu.current) {
      setPos(null);
      return;
    }
    const r = menu.current.getBoundingClientRect();
    const vw = window.innerWidth || 1024;
    const vh = window.innerHeight || 768;
    const pad = 8;
    const left = Math.max(pad, Math.min(x, Math.max(pad, vw - r.width - pad)));
    const top = Math.max(pad, Math.min(y, Math.max(pad, vh - r.height - pad)));
    setPos({ left, top });
  }, [open, x, y, items.length]);

  useEffect(() => {
    if (!open) return;
    menu.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    const outside = (e: PointerEvent) => {
      if (menu.current && !menu.current.contains(e.target as Node)) closeRef.current();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        closeRef.current();
      }
    };
    const onScroll = (e: Event) => {
      if (menu.current && e.target instanceof Node && menu.current.contains(e.target)) return;
      closeRef.current();
    };
    const onBlur = () => closeRef.current();
    document.addEventListener('pointerdown', outside, true);
    document.addEventListener('keydown', onKey, true);
    window.addEventListener('scroll', onScroll, true);
    window.addEventListener('blur', onBlur);
    return () => {
      document.removeEventListener('pointerdown', outside, true);
      document.removeEventListener('keydown', onKey, true);
      window.removeEventListener('scroll', onScroll, true);
      window.removeEventListener('blur', onBlur);
    };
  }, [open]);

  const onKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    const els = Array.from(menu.current?.querySelectorAll<HTMLElement>('[role="menuitem"]:not(:disabled)') ?? []);
    if (!els.length) return;
    e.preventDefault();
    const idx = els.indexOf(document.activeElement as HTMLElement);
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? els.length - 1 : e.key === 'ArrowDown' ? (idx + 1) % els.length : (idx - 1 + els.length) % els.length;
    els[next].focus();
  };

  if (!open) return null;
  return createPortal(
    <div
      ref={menu}
      className="ctx-menu"
      role="menu"
      aria-label={label}
      onKeyDown={onKeyDown}
      style={{ left: pos?.left ?? x, top: pos?.top ?? y, visibility: pos ? 'visible' : 'hidden' }}
    >
      {header && <div className="ctx-menu__head mono">{header}</div>}
      {items.map((item) => (
        <button
          key={item.id}
          type="button"
          role="menuitem"
          className="ctx-menu__item"
          data-danger={item.danger ? 'true' : undefined}
          onClick={() => {
            closeRef.current();
            item.onSelect();
          }}
        >
          {item.icon && <span className="ctx-menu__icon">{item.icon}</span>}
          <span className="ctx-menu__label">{item.label}</span>
          {item.hint && <span className="ctx-menu__hint">{item.hint}</span>}
        </button>
      ))}
    </div>,
    document.body,
  );
}
