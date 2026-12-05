/** Window chrome shared by the WS-5 views: native move and edge resize of the undecorated window. */
import type { PointerEvent as ReactPointerEvent } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { api, isTauri } from '../../lib/ipc';
import './chrome.css';

export type ResizeDir = 'North' | 'South' | 'East' | 'West' | 'NorthEast' | 'NorthWest' | 'SouthEast' | 'SouthWest';

/** Hand the window to the OS move loop. A no-op in a plain browser. */
export function startWindowDrag(): void {
  if (!isTauri) return;
  void api.hideTooltip();
  getCurrentWindow().startDragging().catch((e) => console.error('Window drag failed', e));
}

/** Hand the window to the OS resize loop from one edge or corner. A no-op in a plain browser. */
export function startWindowResize(dir: ResizeDir): void {
  if (!isTauri) return;
  void api.hideTooltip();
  getCurrentWindow().startResizeDragging(dir).catch((e) => console.error('Window resize failed', e));
}

const ZONES: ReadonlyArray<[ResizeDir, string]> = [
  ['North', 'n'], ['South', 's'], ['East', 'e'], ['West', 'w'],
  ['NorthEast', 'ne'], ['NorthWest', 'nw'], ['SouthEast', 'se'], ['SouthWest', 'sw'],
];

/**
 * Thin invisible zones along the window edges and corners. They sit inside the island's padding
 * so they never cover a control.
 */
export function ResizeEdges({ onResizeStart }: { onResizeStart?: (dir: ResizeDir) => void }) {
  const begin = (dir: ResizeDir) => (e: ReactPointerEvent) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    startWindowResize(dir);
    onResizeStart?.(dir);
  };
  return (
    <>
      {ZONES.map(([dir, key]) => (
        <div key={key} className={`resize-edge resize-edge--${key}`} data-resize={dir} aria-hidden="true" onPointerDown={begin(dir)} />
      ))}
    </>
  );
}
