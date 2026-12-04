/**
 * The few native window calls the WS-6 views need, each a no-op outside Tauri so the views run
 * unchanged in a browser and under test.
 */
import { useEffect, useState } from 'react';
import { getCurrentWindow, LogicalSize } from '@tauri-apps/api/window';
import { api, isTauri, on } from '../../lib/ipc';
import { applyTheme } from '../../lib/theme';
import type { Bootstrap } from '../../lib/types';

/** Close the webview window this view lives in, without asking (the caller has already decided). */
export async function closeOwnWindow(): Promise<void> {
  if (isTauri) await getCurrentWindow().destroy();
}

/**
 * Hear about a close that did not come from the view's own button (Alt+F4, the taskbar). Return
 * `false` from `allow` to keep the window open. Returns the unsubscribe function.
 */
export function onOwnCloseRequest(allow: () => boolean): () => void {
  if (!isTauri) return () => undefined;
  let off: (() => void) | undefined;
  let gone = false;
  void getCurrentWindow().onCloseRequested((event) => {
    if (!allow()) event.preventDefault();
  }).then((unlisten) => {
    if (gone) unlisten();
    else off = unlisten;
  });
  return () => {
    gone = true;
    off?.();
  };
}

/** Begin a native window move from a pointer press (pinned snips drag from anywhere). */
export async function dragOwnWindow(): Promise<void> {
  if (isTauri) await getCurrentWindow().startDragging();
}

/** Resize this window to a logical (CSS pixel) size. */
export async function resizeOwnWindow(width: number, height: number): Promise<void> {
  if (isTauri) await getCurrentWindow().setSize(new LogicalSize(Math.round(width), Math.round(height)));
}

/**
 * Load the bootstrap once and keep this webview's theme and accent in step with Settings.
 * Returns null until the first load resolves.
 */
export function useBootstrapTheme(): Bootstrap | null {
  const [boot, setBoot] = useState<Bootstrap | null>(null);
  useEffect(() => {
    let live = true;
    let systemDark = true;
    void api.getBootstrap().then((b) => {
      if (!live) return;
      systemDark = b.systemDark;
      applyTheme(b.settings, b.systemDark);
      setBoot(b);
    }).catch(() => undefined);
    const off = on('snipa://settings', (settings) => {
      applyTheme(settings, systemDark);
      setBoot((b) => (b ? { ...b, settings } : b));
    });
    return () => {
      live = false;
      off();
    };
  }, []);
  return boot;
}
