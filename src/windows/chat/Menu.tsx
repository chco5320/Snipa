/** Header menus for the chat panel: an icon button with a popover that stays inside the window. */
import { type KeyboardEvent as ReactKeyboardEvent, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Check } from 'lucide-react';
import { IconButton } from '../../ui/kit';

const ITEMS = '[role^="menuitem"]:not(:disabled)';

/**
 * An icon button that opens `children` in a popover below it. Pressing the button again,
 * pressing outside, or choosing an item closes it. The popover is placed under the button and
 * pulled back inside the panel when it would cross an edge.
 */
export function MenuButton({ tip, icon, open, onToggle, onClose, label, role = 'menu', children }: {
  tip: string;
  icon: ReactNode;
  open: boolean;
  onToggle: () => void;
  onClose: () => void;
  /** Accessible name of the popover. */
  label: string;
  role?: 'menu' | 'dialog';
  children: ReactNode;
}) {
  const anchor = useRef<HTMLSpanElement>(null);
  const pop = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState<{ left: number; top: number } | null>(null);
  const close = useRef(onClose);
  close.current = onClose;

  useLayoutEffect(() => {
    if (!open) {
      setPlace(null);
      return;
    }
    const position = () => {
      const a = anchor.current?.getBoundingClientRect();
      const p = pop.current;
      if (!a || !p) return;
      const host = (p.offsetParent ?? document.body).getBoundingClientRect();
      const edge = 8;
      const left = Math.max(edge, Math.min(a.right - host.left - p.offsetWidth, host.width - p.offsetWidth - edge));
      setPlace({ left, top: a.bottom - host.top + 6 });
    };
    position();
    window.addEventListener('resize', position);
    return () => window.removeEventListener('resize', position);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    pop.current?.querySelector<HTMLElement>(`${ITEMS}[aria-checked="true"], ${ITEMS}`)?.focus();
    const outside = (e: PointerEvent) => {
      const t = e.target as Node;
      if (pop.current?.contains(t) || anchor.current?.contains(t)) return;
      close.current();
    };
    document.addEventListener('pointerdown', outside, true);
    return () => document.removeEventListener('pointerdown', outside, true);
  }, [open]);

  const onKeyDown = (e: ReactKeyboardEvent) => {
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
    if (e.target instanceof HTMLInputElement || e.target instanceof HTMLSelectElement) return;
    const items = Array.from(pop.current?.querySelectorAll<HTMLElement>(ITEMS) ?? []);
    if (!items.length) return;
    e.preventDefault();
    const at = items.indexOf(document.activeElement as HTMLElement);
    const next = e.key === 'Home' ? 0 : e.key === 'End' ? items.length - 1 : e.key === 'ArrowDown' ? (at + 1) % items.length : (at - 1 + items.length) % items.length;
    items[next].focus();
  };

  return (
    <>
      <span ref={anchor} className="menu-anchor">
        <IconButton size="sm" tip={tip} aria-haspopup={role} aria-expanded={open} onClick={onToggle}>
          {icon}
        </IconButton>
      </span>
      {open && (
        <div
          ref={pop} className="menu" role={role} aria-label={label} onKeyDown={onKeyDown}
          style={{ left: place?.left ?? 8, top: place?.top ?? 0, visibility: place ? 'visible' : 'hidden' }}
        >
          {children}
        </div>
      )}
    </>
  );
}

export function MenuItem({ children, hint, icon, checked, disabled, onSelect }: {
  children: ReactNode;
  /** Secondary text on the right (a model id, a note). */
  hint?: ReactNode;
  icon?: ReactNode;
  /** Present for a choice within a set; the current one shows a check. */
  checked?: boolean;
  disabled?: boolean;
  onSelect: () => void;
}) {
  const radio = checked !== undefined;
  return (
    <button type="button" className="menu-item" role={radio ? 'menuitemradio' : 'menuitem'} aria-checked={radio ? checked : undefined} disabled={disabled} onClick={onSelect}>
      {icon ? <span className="menu-item__icon">{icon}</span> : null}
      <span className="menu-item__label">{children}</span>
      {hint ? <span className="menu-item__hint">{hint}</span> : null}
      {radio ? <span className="menu-item__check">{checked ? <Check size={14} strokeWidth={2} /> : null}</span> : null}
    </button>
  );
}

export function MenuHeading({ children, note }: { children: ReactNode; note?: ReactNode }) {
  return (
    <div className="menu-heading">
      <span>{children}</span>
      {note ? <span className="menu-heading__note">{note}</span> : null}
    </div>
  );
}
