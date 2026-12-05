/**
 * The Settings, Protocols and History window: a sidebar of sections beside one scrolling
 * column. State and writes live in `settings/store.tsx`; each section is a file in
 * `settings/sections/`.
 */
import { type KeyboardEvent, useMemo, useRef, useState } from 'react';
import { AppWindow, Bot, FileText, FolderCog, History as HistoryIcon, Info, Keyboard, Plug, Scissors, Settings as SettingsIcon, ShieldCheck, Video, X } from 'lucide-react';
import { viewParams } from '../lib/ipc';
import { IconButton, Spinner } from '../ui/kit';
import { About } from './settings/sections/About';
import { Classic } from './settings/sections/Classic';
import { Connections } from './settings/sections/Connections';
import { Folders } from './settings/sections/Folders';
import { General } from './settings/sections/General';
import { History } from './settings/sections/History';
import { Hotkeys } from './settings/sections/Hotkeys';
import { Privacy } from './settings/sections/Privacy';
import { Protocols } from './settings/sections/Protocols';
import { Providers } from './settings/sections/Providers';
import { Recording } from './settings/sections/Recording';
import { WindowsSection } from './settings/sections/WindowsSection';
import { SettingsProvider, useStore } from './settings/store';
import { closeOwnWindow } from './settings/windowing';
import './settings/settings.css';

const SECTIONS = [
  { id: 'general', label: 'General', icon: SettingsIcon, view: General },
  { id: 'windows', label: 'Windows', icon: AppWindow, view: WindowsSection },
  { id: 'folders', label: 'Folders', icon: FolderCog, view: Folders },
  { id: 'hotkeys', label: 'Hotkeys', icon: Keyboard, view: Hotkeys },
  { id: 'providers', label: 'AI providers', icon: Bot, view: Providers },
  { id: 'protocols', label: 'Protocols', icon: FileText, view: Protocols },
  { id: 'recording', label: 'Recording', icon: Video, view: Recording },
  { id: 'classic', label: 'Classic snip', icon: Scissors, view: Classic },
  { id: 'privacy', label: 'Privacy', icon: ShieldCheck, view: Privacy },
  { id: 'connections', label: 'Connections', icon: Plug, view: Connections },
  { id: 'history', label: 'History', icon: HistoryIcon, view: History },
  { id: 'about', label: 'About', icon: Info, view: About },
] as const;

type SectionId = (typeof SECTIONS)[number]['id'];

function WriteError() {
  const { writeError } = useStore();
  if (!writeError) return null;
  return <p className="set-write-error" role="alert">That change could not be saved. {writeError}</p>;
}

export default function SettingsModal() {
  const initial = useMemo<SectionId>(() => {
    const tab = viewParams().tab;
    return SECTIONS.find((s) => s.id === tab)?.id ?? 'general';
  }, []);
  const [tab, setTab] = useState<SectionId>(initial);
  const nav = useRef<HTMLDivElement>(null);
  const View = SECTIONS.find((s) => s.id === tab)?.view ?? General;

  // Arrow keys walk the section list, as in any vertical tab list.
  const onNavKey = (e: KeyboardEvent<HTMLDivElement>) => {
    const at = SECTIONS.findIndex((s) => s.id === tab);
    const next = e.key === 'ArrowDown' ? at + 1 : e.key === 'ArrowUp' ? at - 1 : e.key === 'Home' ? 0 : e.key === 'End' ? SECTIONS.length - 1 : -1;
    if (next < 0 || next >= SECTIONS.length || next === at) return;
    e.preventDefault();
    setTab(SECTIONS[next].id);
    nav.current?.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus();
  };

  return (
    <div className="island set">
      <aside className="set-side">
        <div className="set-side-head" data-tauri-drag-region>
          <h1 data-tauri-drag-region>Settings</h1>
        </div>
        <div className="set-nav" role="tablist" aria-label="Settings sections" aria-orientation="vertical" ref={nav} onKeyDown={onNavKey}>
          {SECTIONS.map((s) => (
            <button key={s.id} type="button" role="tab" id={`set-tab-${s.id}`} aria-selected={s.id === tab} aria-controls="set-panel" tabIndex={s.id === tab ? 0 : -1} onClick={() => setTab(s.id)}>
              <s.icon size={16} aria-hidden="true" />
              {s.label}
            </button>
          ))}
        </div>
      </aside>
      <main className="set-main">
        <div className="set-top" data-tauri-drag-region>
          <h2 data-tauri-drag-region>{SECTIONS.find((s) => s.id === tab)?.label}</h2>
          <IconButton tip="Close" variant="danger" onClick={() => void closeOwnWindow()}><X size={18} /></IconButton>
        </div>
        <div className="set-scroll" id="set-panel" role="tabpanel" aria-labelledby={`set-tab-${tab}`} tabIndex={-1}>
          <SettingsProvider
            fallback={(error) => (
              <div className="set-loading" role={error ? 'alert' : 'status'}>
                {error ? <><strong>Settings could not be loaded</strong><span className="muted selectable">{error}</span></> : <Spinner label="Loading settings" />}
              </div>
            )}
          >
            <View key={tab} />
            <WriteError />
          </SettingsProvider>
        </div>
      </main>
    </div>
  );
}
