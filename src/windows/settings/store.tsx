/**
 * Settings window state: one bootstrap load, then every edit is applied locally at once and
 * written through `api.setSettings` as the full object. Sliders and text fields pass
 * `debounce` so a burst of changes becomes one write.
 */
import { createContext, type ReactNode, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { api, errorMessage, on } from '../../lib/ipc';
import { applyTheme } from '../../lib/theme';
import type { Bootstrap, HotkeyStatus, ProtocolInfo, ProviderStatus, Settings } from '../../lib/types';

export const WRITE_DELAY_MS = 250;

export interface SettingsStore {
  version: string;
  settings: Settings;
  hotkeys: HotkeyStatus[];
  providers: ProviderStatus[];
  protocols: ProtocolInfo[];
  /** The last write error, shown in the window footer until the next successful write. */
  writeError: string | null;
  update: (change: (draft: Settings) => void, opts?: { debounce?: boolean }) => void;
  setHotkeys: (next: HotkeyStatus[]) => void;
  setProtocols: (next: ProtocolInfo[]) => void;
  refreshProviders: () => Promise<void>;
  /** Re-read settings after a command that changes them on the backend (hardware check). */
  reloadSettings: () => Promise<void>;
}

const Ctx = createContext<SettingsStore | null>(null);

export function useStore(): SettingsStore {
  const store = useContext(Ctx);
  if (!store) throw new Error('useStore must be used inside SettingsProvider');
  return store;
}

export function SettingsProvider({ children, fallback }: { children: ReactNode; fallback: (error: string | null) => ReactNode }) {
  const [boot, setBoot] = useState<Bootstrap | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [hotkeys, setHotkeys] = useState<HotkeyStatus[]>([]);
  const [providers, setProviders] = useState<ProviderStatus[]>([]);
  const [protocols, setProtocols] = useState<ProtocolInfo[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [writeError, setWriteError] = useState<string | null>(null);

  const latest = useRef<Settings | null>(null);
  const systemDark = useRef(true);
  const timer = useRef<number | undefined>(undefined);
  const inFlight = useRef(0);
  const edits = useRef(0);

  const adopt = useCallback((next: Settings) => {
    latest.current = next;
    setSettings(next);
    applyTheme(next, systemDark.current);
  }, []);

  const flush = useCallback(() => {
    window.clearTimeout(timer.current);
    timer.current = undefined;
    const payload = latest.current;
    if (!payload) return;
    const sent = edits.current;
    inFlight.current += 1;
    api.setSettings(payload).then(
      (clamped) => {
        inFlight.current -= 1;
        setWriteError(null);
        // Take the backend's clamped copy unless the user has already moved on.
        if (clamped && edits.current === sent && timer.current === undefined) adopt(clamped);
      },
      (e) => {
        inFlight.current -= 1;
        setWriteError(errorMessage(e));
      },
    );
  }, [adopt]);

  const update = useCallback<SettingsStore['update']>((change, opts) => {
    if (!latest.current) return;
    const next = structuredClone(latest.current);
    change(next);
    edits.current += 1;
    latest.current = next;
    setSettings(next);
    applyTheme(next, systemDark.current);
    window.clearTimeout(timer.current);
    if (opts?.debounce) timer.current = window.setTimeout(flush, WRITE_DELAY_MS);
    else flush();
  }, [flush]);

  useEffect(() => {
    let live = true;
    api.getBootstrap().then(
      (b) => {
        if (!live) return;
        systemDark.current = b.systemDark;
        setBoot(b);
        setHotkeys(b.hotkeys);
        setProviders(b.providers);
        setProtocols(b.protocols);
        adopt(b.settings);
      },
      (e) => live && setLoadError(errorMessage(e)),
    );
    const offs = [
      // An echo that arrives while an edit is still on its way out would rewind what the user sees.
      on('snipa://settings', (s) => {
        if (timer.current === undefined && inFlight.current === 0) adopt(s);
      }),
      on('snipa://hotkeys', setHotkeys),
      on('snipa://protocols', setProtocols),
    ];
    return () => {
      live = false;
      offs.forEach((off) => off());
      // Do not lose a change that was still waiting for its debounce.
      if (timer.current !== undefined) flush();
    };
  }, [adopt, flush]);

  const refreshProviders = useCallback(async () => setProviders(await api.providerStatuses()), []);
  const reloadSettings = useCallback(async () => adopt(await api.getSettings()), [adopt]);

  const store = useMemo<SettingsStore | null>(
    () => (boot && settings ? { version: boot.version, settings, hotkeys, providers, protocols, writeError, update, setHotkeys, setProtocols, refreshProviders, reloadSettings } : null),
    [boot, settings, hotkeys, providers, protocols, writeError, update, refreshProviders, reloadSettings],
  );

  if (!store) return <>{fallback(loadError)}</>;
  return <Ctx.Provider value={store}>{children}</Ctx.Provider>;
}
