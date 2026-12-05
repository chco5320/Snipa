/** Chat panel header: the drag region, the Window's identity, and the panel's actions and pickers. */
import { type FormEvent, useEffect, useRef, useState } from 'react';
import { Camera, ChevronRight, Clipboard, Copy, Cpu, FileDown, FileText, Folder, FolderOpen, Hash, MessageSquarePlus, NotebookPen, PanelRightClose, Pencil, Scaling, ScrollText, Share2, SlidersHorizontal, Webhook, X } from 'lucide-react';
import { api, on } from '../../lib/ipc';
import type { AiWindowInfo, ModelChoice, PanelSize, ProtocolInfo, ProviderId, ProviderStatus, SendTo, Settings } from '../../lib/types';
import { Button, ContextMenu, IconButton, Spinner } from '../../ui/kit';
import { run } from '../island/useSession';
import { MenuButton, MenuHeading, MenuItem } from './Menu';

export type MenuId = 'model' | 'protocol' | 'size' | 'send' | 'folder';

const ICON = { size: 16, strokeWidth: 1.75 } as const;

export interface HeaderActions {
  capture: () => void;
  chooseModel: (choice: ModelChoice) => void;
  chooseProtocol: (name: string) => void;
  setSaveDir: (dir: string | null) => void;
  size: (size: PanelSize) => void;
  collapse: () => void;
  newThread: () => void;
  copyAnswer: () => void;
  sendTo: (target: SendTo) => void;
  exportThread: () => void;
  renameThread: (title: string) => void;
  copyThreadId: () => void;
  close: () => void;
}

interface TierModel { tier: string; model: string }

/** The models Settings holds for one provider. An empty id is skipped, except the CLI's own default. */
function providerModels(settings: Settings, id: ProviderId): TierModel[] {
  const p = settings.providers;
  if (id === 'cli_bridge') return [{ tier: p.cliBridge.model ? 'Model' : 'CLI default', model: p.cliBridge.model }];
  const models = id === 'gemini' ? p.gemini : id === 'claude' ? p.claude : p.openaiCompat;
  return [{ tier: 'Fast', model: models.fast }, { tier: 'Smart', model: models.smart }].filter((m) => m.model !== '');
}

function ModelMenu({ settings, provider, model, onChoose }: { settings: Settings; provider: ProviderId; model: string; onChoose: (choice: ModelChoice) => void }) {
  const [statuses, setStatuses] = useState<ProviderStatus[] | null>(null);
  const [customProvider, setCustomProvider] = useState<ProviderId>(provider);
  const [custom, setCustom] = useState('');

  useEffect(() => {
    let alive = true;
    api.providerStatuses().then(
      (list) => { if (alive) setStatuses(list); },
      (e) => { console.error('Provider lookup failed', e); if (alive) setStatuses([]); },
    );
    return () => { alive = false; };
  }, []);

  if (!statuses) return <div className="menu-loading"><Spinner label="Loading providers" /></div>;

  const ready = statuses.filter((s) => s.ready);
  const target = ready.some((s) => s.id === customProvider) ? customProvider : ready[0]?.id;
  const submit = (e: FormEvent) => {
    e.preventDefault();
    const id = custom.trim();
    if (id && target) onChoose({ provider: target, model: id });
  };

  return (
    <>
      {statuses.map((s) => {
        const note = s.note ?? (s.id === 'cli_bridge' ? 'Slower to start than an API key' : null);
        const models = providerModels(settings, s.id);
        return (
          <div key={s.id} className="menu-group" role="group" aria-label={s.label} data-ready={s.ready}>
            <MenuHeading note={note}>{s.label}</MenuHeading>
            {models.map((m) => (
              <MenuItem
                key={m.tier} disabled={!s.ready} checked={provider === s.id && model === m.model}
                hint={m.model ? <span className="mono">{m.model}</span> : undefined}
                onSelect={() => onChoose({ provider: s.id, model: m.model })}
              >
                {m.tier}
              </MenuItem>
            ))}
            {models.length === 0 && <p className="menu-note">No model ids set in Settings</p>}
          </div>
        );
      })}
      <form className="menu-custom" onSubmit={submit}>
        <label className="menu-custom__label" htmlFor="custom-model">Custom model id</label>
        <div className="menu-custom__row">
          <select className="field" aria-label="Provider for the custom model" value={target ?? ''} disabled={!ready.length} onChange={(e) => setCustomProvider(e.target.value as ProviderId)}>
            {ready.map((s) => <option key={s.id} value={s.id}>{s.label}</option>)}
          </select>
          <input id="custom-model" className="field mono" value={custom} spellCheck={false} autoComplete="off" disabled={!ready.length} onChange={(e) => setCustom(e.target.value)} />
          <Button type="submit" size="sm" disabled={!custom.trim() || !target}>Use</Button>
        </div>
      </form>
    </>
  );
}

function ProtocolMenu({ current, onChoose }: { current: string; onChoose: (name: string) => void }) {
  const [protocols, setProtocols] = useState<ProtocolInfo[] | null>(null);
  useEffect(() => {
    let alive = true;
    let sawEvent = false;
    const off = on('snipa://protocols', (list) => {
      sawEvent = true;
      setProtocols(list);
    });
    api.listProtocols().then(
      (list) => { if (alive && !sawEvent) setProtocols(list); },
      (e) => { console.error('Protocol lookup failed', e); if (alive && !sawEvent) setProtocols([]); },
    );
    return () => {
      alive = false;
      off();
    };
  }, []);

  if (!protocols) return <div className="menu-loading"><Spinner label="Loading protocols" /></div>;
  if (!protocols.length) return <p className="menu-note">No protocols found</p>;
  return (
    <>
      {protocols.map((p) => (
        <MenuItem key={p.name} checked={p.name === current} onSelect={() => onChoose(p.name)}>
          {p.title}
        </MenuItem>
      ))}
    </>
  );
}

const SIZES: ReadonlyArray<{ value: PanelSize; label: string }> = [
  { value: 'tiny', label: 'Tiny' },
  { value: 'mid', label: 'Mid' },
  { value: 'full', label: 'Full' },
];

export function Header({ title, threadId, color, generating, live, settings, panelSize, provider, model, protocol, hasAnswer, menu, setMenu, actions }: {
  title: string;
  threadId: number | null;
  color: string;
  generating: boolean;
  /** The live Window this panel belongs to, or `null` for a saved thread. */
  live: AiWindowInfo | null;
  settings: Settings;
  panelSize: PanelSize;
  provider: ProviderId;
  model: string;
  protocol: string;
  hasAnswer: boolean;
  menu: MenuId | null;
  setMenu: (next: MenuId | null) => void;
  actions: HeaderActions;
}) {
  const [titleMenu, setTitleMenu] = useState<{ x: number; y: number } | null>(null);
  const [renaming, setRenaming] = useState(false);
  const [draft, setDraft] = useState(title);
  const renameInput = useRef<HTMLInputElement>(null);

  useEffect(() => {
    setRenaming(false);
    setDraft(title);
  }, [threadId]);

  useEffect(() => {
    if (renaming) {
      renameInput.current?.focus();
      renameInput.current?.select();
    }
  }, [renaming]);

  const startRename = () => {
    if (threadId === null) return;
    setDraft(title);
    setRenaming(true);
    run(api.takeFocus());
  };

  const commitRename = () => {
    const trimmed = draft.trim();
    setRenaming(false);
    if (trimmed && trimmed !== title) {
      actions.renameThread(trimmed);
    }
  };

  const toggle = (id: MenuId) => () => setMenu(menu === id ? null : id);
  const close = () => setMenu(null);
  const pick = <A extends unknown[]>(fn: (...args: A) => void) => (...args: A) => {
    close();
    fn(...args);
  };

  return (
    <header className="chat-header" data-tauri-drag-region>
      <span className="chat-dot" style={{ background: color }} data-tauri-drag-region />
      {renaming ? (
        <form
          className="chat-title-form"
          onSubmit={(e: FormEvent) => {
            e.preventDefault();
            commitRename();
          }}
        >
          <input
            ref={renameInput}
            className="field chat-title-input"
            aria-label="Rename thread"
            value={draft}
            onChange={(e) => setDraft(e.target.value)}
            onBlur={commitRename}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.preventDefault();
                e.stopPropagation();
                setRenaming(false);
              }
            }}
          />
        </form>
      ) : (
        <h1
          className="chat-title truncate"
          data-tauri-drag-region
          onContextMenu={(e) => {
            if (threadId === null) return;
            e.preventDefault();
            setTitleMenu({ x: e.clientX, y: e.clientY });
          }}
        >
          {title}
        </h1>
      )}
      {generating && <Spinner label="Generating" />}
      <span className="grow chat-header__space" data-tauri-drag-region />
      <div className="chat-actions">
        {live && (
          <IconButton size="sm" tip="Capture again" shortcut={live.hotkey || undefined} onClick={actions.capture}>
            <Camera {...ICON} />
          </IconButton>
        )}
        <MenuButton tip="Choose model" label="Model" role="dialog" icon={<Cpu {...ICON} />} open={menu === 'model'} onToggle={toggle('model')} onClose={close}>
          <ModelMenu settings={settings} provider={provider} model={model} onChoose={pick(actions.chooseModel)} />
        </MenuButton>
        {live && (
          <MenuButton tip="Choose protocol" label="Protocol" icon={<ScrollText {...ICON} />} open={menu === 'protocol'} onToggle={toggle('protocol')} onClose={close}>
            <ProtocolMenu current={protocol} onChoose={pick(actions.chooseProtocol)} />
          </MenuButton>
        )}
        {live && (
          <MenuButton
            tip={live.saveDir ? `Capture folder: ${live.saveDir}` : 'Set capture folder'}
            label="Capture folder"
            icon={live.saveDir ? <FolderOpen {...ICON} /> : <Folder {...ICON} />}
            open={menu === 'folder'}
            onToggle={toggle('folder')}
            onClose={close}
          >
            {live.saveDir && <p className="menu-note mono">{live.saveDir}</p>}
            <MenuItem
              icon={<SlidersHorizontal {...ICON} />}
              disabled={!live.saveDir}
              hint={live.saveDir ? <ChevronRight size={14} strokeWidth={2} aria-hidden="true" /> : 'Choose a folder first'}
              onSelect={pick(() => {
                if (live.saveDir) void api.openSettings('folders', live.saveDir);
              })}
            >
              Folder Actions
            </MenuItem>
            <MenuItem
              icon={<Folder {...ICON} />}
              onSelect={pick(() => {
                void api.pickFolder(`Capture folder for ${title}`).then((dir) => {
                  if (dir) actions.setSaveDir(dir);
                });
              })}
            >
              {live.saveDir ? 'Change folder…' : 'Choose folder…'}
            </MenuItem>
            {live.saveDir && (
              <>
                <MenuItem icon={<FolderOpen {...ICON} />} onSelect={pick(() => { void api.openFolder(live.saveDir!); })}>
                  Open in Explorer
                </MenuItem>
                <MenuItem icon={<X {...ICON} />} onSelect={pick(() => actions.setSaveDir(null))}>
                  Clear folder
                </MenuItem>
              </>
            )}
          </MenuButton>
        )}
        <MenuButton tip="Panel size" label="Panel size" icon={<Scaling {...ICON} />} open={menu === 'size'} onToggle={toggle('size')} onClose={close}>
          {SIZES.map((s) => (
            <MenuItem key={s.value} checked={panelSize === s.value} onSelect={pick(() => actions.size(s.value))}>
              {s.label}
            </MenuItem>
          ))}
        </MenuButton>
        <IconButton size="sm" tip="Collapse panel" shortcut={settings.hotkeys.togglePanel || undefined} onClick={actions.collapse}>
          <PanelRightClose {...ICON} />
        </IconButton>
        {live && (
          <IconButton size="sm" tip="New thread" onClick={actions.newThread}>
            <MessageSquarePlus {...ICON} />
          </IconButton>
        )}
        <MenuButton tip="Send or export" label="Send or export" icon={<Share2 {...ICON} />} open={menu === 'send'} onToggle={toggle('send')} onClose={close}>
          <MenuItem icon={<Copy {...ICON} />} disabled={!hasAnswer} onSelect={pick(actions.copyAnswer)}>Copy answer</MenuItem>
          <MenuItem icon={<Clipboard {...ICON} />} disabled={!hasAnswer} onSelect={pick(() => actions.sendTo('clipboard'))}>Send to clipboard</MenuItem>
          <MenuItem icon={<FileDown {...ICON} />} disabled={!hasAnswer} onSelect={pick(() => actions.sendTo('file'))}>Send to file</MenuItem>
          <MenuItem icon={<NotebookPen {...ICON} />} disabled={!hasAnswer} onSelect={pick(() => actions.sendTo('obsidian'))}>Send to Obsidian</MenuItem>
          <MenuItem icon={<Webhook {...ICON} />} disabled={!hasAnswer} onSelect={pick(() => actions.sendTo('webhook'))}>Send to webhook</MenuItem>
          <MenuItem icon={<FileText {...ICON} />} onSelect={pick(actions.exportThread)}>Export thread</MenuItem>
          {threadId !== null && (
            <>
              <MenuItem icon={<Pencil {...ICON} />} onSelect={pick(startRename)}>Rename thread</MenuItem>
              <MenuItem icon={<Hash {...ICON} />} hint={`#${threadId}`} onSelect={pick(actions.copyThreadId)}>Copy thread ID</MenuItem>
            </>
          )}
        </MenuButton>
        <IconButton size="sm" tip="Close panel" onClick={actions.close}>
          <X {...ICON} />
        </IconButton>
      </div>
      <ContextMenu
        open={titleMenu !== null && threadId !== null}
        x={titleMenu?.x ?? 0}
        y={titleMenu?.y ?? 0}
        label="Thread actions"
        header={threadId !== null ? `Thread ID: #${threadId}` : undefined}
        items={threadId !== null ? [
          { id: 'rename', label: 'Rename thread', icon: <Pencil size={14} />, onSelect: startRename },
          { id: 'copy-id', label: 'Copy thread ID', hint: `#${threadId}`, icon: <Copy size={14} />, onSelect: actions.copyThreadId },
        ] : []}
        onClose={() => setTitleMenu(null)}
      />
    </header>
  );
}
