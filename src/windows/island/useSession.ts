import { useCallback, useEffect, useRef, useState } from 'react';
import { api, on } from '../../lib/ipc';
import { applyTheme } from '../../lib/theme';
import type { AiWindowInfo, Settings } from '../../lib/types';

export interface Session {
  /** `null` until the bootstrap call resolves. */
  settings: Settings | null;
  windows: AiWindowInfo[];
  /** Local, optimistic settings edit; the next `snipa://settings` event replaces it. */
  patchSettings: (edit: (current: Settings) => Settings) => void;
}

/**
 * Settings and open Windows for one webview: loaded from the bootstrap call, kept current by
 * `snipa://settings` and `snipa://windows`, with the theme and accent applied on every change.
 */
export function useSession(): Session {
  const [settings, setSettings] = useState<Settings | null>(null);
  const [windows, setWindows] = useState<AiWindowInfo[]>([]);
  const systemDark = useRef(true);
  const latest = useRef<Settings | null>(null);

  useEffect(() => {
    let alive = true;
    // An event that lands before the bootstrap reply is newer than the reply.
    let sawSettings = false;
    let sawWindows = false;

    const adopt = (next: Settings) => {
      latest.current = next;
      applyTheme(next, systemDark.current);
      setSettings(next);
    };

    const offSettings = on('snipa://settings', (next) => {
      sawSettings = true;
      adopt(next);
    });
    const offWindows = on('snipa://windows', (next) => {
      sawWindows = true;
      setWindows(next);
    });

    api.getBootstrap().then(
      (boot) => {
        if (!alive) return;
        systemDark.current = boot.systemDark;
        if (!sawSettings) adopt(boot.settings);
        else if (latest.current) applyTheme(latest.current, systemDark.current);
        if (!sawWindows) setWindows(boot.windows);
      },
      (e) => console.error('Snipa bootstrap failed', e),
    );

    // The webview follows the Windows app theme, which keeps `theme: system` live.
    const media = typeof window.matchMedia === 'function' ? window.matchMedia('(prefers-color-scheme: dark)') : null;
    const onScheme = (e: MediaQueryListEvent) => {
      systemDark.current = e.matches;
      if (latest.current) applyTheme(latest.current, e.matches);
    };
    media?.addEventListener?.('change', onScheme);

    return () => {
      alive = false;
      offSettings();
      offWindows();
      media?.removeEventListener?.('change', onScheme);
    };
  }, []);

  const patchSettings = useCallback((edit: (current: Settings) => Settings) => {
    if (!latest.current) return;
    const next = edit(latest.current);
    latest.current = next;
    setSettings(next);
  }, []);

  return { settings, windows, patchSettings };
}

/** Run a command for its side effect; a rejection is logged, never thrown into React. */
export function run(call: Promise<unknown>): void {
  call.catch((e) => console.error('Snipa command failed', e));
}
