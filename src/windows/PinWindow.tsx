/**
 * A pinned snip (PRD §8.2 Floating Pin): the image fills a borderless always-on-top window.
 * Drag anywhere to move it, scroll to resize it, double click or press Esc to close it.
 */
import { type PointerEvent as ReactPointerEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { X } from 'lucide-react';
import { api, errorMessage, mediaUrl, viewParams } from '../lib/ipc';
import type { Snip } from '../lib/types';
import { IconButton, Slider } from '../ui/kit';
import { dragOwnWindow, resizeOwnWindow, useBootstrapTheme } from './settings/windowing';
import './pin/pin.css';

const ZOOM_STEP = 1.1;
const MIN_EDGE = 96;
/** Pointer travel, in CSS pixels, that turns a press into a window drag (so double click still works). */
const DRAG_SLOP = 4;

/** The next window size after one zoom step: same aspect, kept between a usable minimum and the screen. */
export function zoomedSize(current: { w: number; h: number }, aspect: number, zoomIn: boolean, max: { w: number; h: number }): { w: number; h: number } {
  const factor = zoomIn ? ZOOM_STEP : 1 / ZOOM_STEP;
  const minW = aspect >= 1 ? MIN_EDGE * aspect : MIN_EDGE;
  const maxW = Math.max(minW, Math.min(max.w, max.h * aspect));
  const w = Math.min(maxW, Math.max(minW, current.w * factor));
  return { w: Math.round(w), h: Math.round(w / aspect) };
}

export default function PinWindow() {
  const { id, label } = useMemo(() => viewParams(), []);
  useBootstrapTheme();
  const [snip, setSnip] = useState<Snip | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [opacity, setOpacity] = useState(100);
  const press = useRef<{ x: number; y: number } | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);

  const close = useCallback(() => void api.closePin(label).catch(() => undefined), [label]);

  useEffect(() => {
    if (id === null) {
      setError('No snip was given to pin.');
      return;
    }
    let live = true;
    api.getSnip(id).then((s) => live && setSnip(s), (e) => live && setError(errorMessage(e)));
    return () => {
      live = false;
    };
  }, [id]);

  const zoom = useCallback((zoomIn: boolean) => {
    if (!snip || snip.width <= 0 || snip.height <= 0) return;
    const next = zoomedSize({ w: window.innerWidth, h: window.innerHeight }, snip.width / snip.height, zoomIn, { w: window.screen.availWidth, h: window.screen.availHeight });
    void resizeOwnWindow(next.w, next.h).catch(() => undefined);
  }, [snip]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') close();
      else if (e.target instanceof HTMLInputElement) return;
      else if (e.key === '+' || e.key === '=') zoom(true);
      else if (e.key === '-') zoom(false);
    };
    // Not passive: the wheel resizes the pin and must not also zoom or scroll the page.
    const onWheel = (e: WheelEvent) => {
      e.preventDefault();
      if (e.deltaY !== 0) zoom(e.deltaY < 0);
    };
    const root = rootRef.current;
    window.addEventListener('keydown', onKey);
    root?.addEventListener('wheel', onWheel, { passive: false });
    return () => {
      window.removeEventListener('keydown', onKey);
      root?.removeEventListener('wheel', onWheel);
    };
  }, [close, zoom]);

  const onPointerDown = (e: ReactPointerEvent) => {
    if (e.button === 0) press.current = { x: e.clientX, y: e.clientY };
  };
  const onPointerMove = (e: ReactPointerEvent) => {
    const p = press.current;
    if (!p || Math.hypot(e.clientX - p.x, e.clientY - p.y) < DRAG_SLOP) return;
    press.current = null;
    void dragOwnWindow().catch(() => undefined);
  };
  const release = () => {
    press.current = null;
  };

  return (
    <div ref={rootRef} className="pin" onPointerDown={onPointerDown} onPointerMove={onPointerMove} onPointerUp={release} onPointerCancel={release} onDoubleClick={close}>
      {snip && <img className="pin-image" src={mediaUrl(snip.path)} alt="Pinned snip" draggable={false} style={{ opacity: opacity / 100 }} />}
      {error && <p className="pin-error" role="alert">{error}</p>}
      {/* Controls sit above the image; presses on them must not start a drag or close the pin. */}
      <div className="pin-controls" onPointerDown={(e) => e.stopPropagation()} onDoubleClick={(e) => e.stopPropagation()}>
        <label className="pin-opacity">
          <span className="meta">Opacity</span>
          <Slider label="Pin opacity" min={20} max={100} step={5} value={opacity} onChange={setOpacity} />
        </label>
        <IconButton tip="Close pin" shortcut="Esc" size="sm" tipSide="left" onClick={close}><X size={14} /></IconButton>
      </div>
    </div>
  );
}
