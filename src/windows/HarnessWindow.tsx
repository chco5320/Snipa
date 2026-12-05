/**
 * Centralized tabbed workspace (Harness): one window with tabs across the top for every open
 * AI Window, so you can switch between Windows, edit preferences, point at folders, and chat
 * without juggling separate floating panels.
 */
import { type CSSProperties, type FormEvent, useEffect, useRef, useState } from 'react';
import { Copy, Pencil, Plus, X } from 'lucide-react';
import { api, errorMessage, on } from '../lib/ipc';
import type { AiWindowInfo } from '../lib/types';
import { Button, ContextMenu, IconButton } from '../ui/kit';
import AgentChatPanel from './AgentChatPanel';
import { ResizeEdges } from './island/chrome';
import { run, useSession } from './island/useSession';
import './chat/chat.css';

const tabLabel = (w: AiWindowInfo) => w.threadTitle || (w.kind === 'fullscreen' ? 'Full screen' : `Window ${w.id}`);

export default function HarnessWindow() {
  const { settings, windows } = useSession();
  const ordered = [...windows].sort((a, b) => a.id - b.id);
  const [activeId, setActiveId] = useState<number | null>(null);
  const [tabMenu, setTabMenu] = useState<{ win: AiWindowInfo; x: number; y: number } | null>(null);
  const [editingWindowId, setEditingWindowId] = useState<number | null>(null);
  const [draftTitle, setDraftTitle] = useState('');
  const [notice, setNotice] = useState<{ text: string; tone: 'ok' | 'alert' } | null>(null);
  const renameInput = useRef<HTMLInputElement>(null);
  const noticeTimer = useRef<number | undefined>(undefined);

  const say = (text: string, tone: 'ok' | 'alert' = 'ok') => {
    setNotice({ text, tone });
    window.clearTimeout(noticeTimer.current);
    noticeTimer.current = window.setTimeout(() => setNotice(null), 3500);
  };
  useEffect(() => () => window.clearTimeout(noticeTimer.current), []);

  useEffect(() => {
    const off = on('snipa://harness-tab', (id) => setActiveId(id));
    return off;
  }, []);

  useEffect(() => {
    if (ordered.length === 0) {
      setActiveId(null);
      return;
    }
    if (activeId === null || !ordered.some((w) => w.id === activeId)) {
      setActiveId(ordered[0].id);
    }
  }, [ordered, activeId]);

  useEffect(() => {
    if (editingWindowId !== null) {
      renameInput.current?.focus();
      renameInput.current?.select();
    }
  }, [editingWindowId]);

  const startRename = (w: AiWindowInfo) => {
    setEditingWindowId(w.id);
    setDraftTitle(tabLabel(w));
    run(api.takeFocus());
  };

  const commitRename = async (w: AiWindowInfo) => {
    const trimmed = draftTitle.trim();
    const current = tabLabel(w);
    setEditingWindowId(null);
    if (!trimmed || trimmed === current) return;
    try {
      await api.renameThread(w.threadId, trimmed);
    } catch (e) {
      say(errorMessage(e), 'alert');
    }
  };

  if (!settings) return null;
  const surface = { '--panel-alpha': String(settings.chat.panelOpacity) } as CSSProperties;

  return (
    <div className="island harness" style={surface}>
      <nav className="harness-tabs" role="tablist" aria-label="Open Windows" data-tauri-drag-region>
        {ordered.map((w) => {
          const selected = w.id === activeId;
          const label = tabLabel(w);
          const editing = editingWindowId === w.id;
          return (
            <div
              key={w.id}
              className="harness-tab"
              role="tab"
              aria-selected={selected}
              tabIndex={selected ? 0 : -1}
              onClick={() => setActiveId(w.id)}
              onContextMenu={(e) => {
                e.preventDefault();
                setTabMenu({ win: w, x: e.clientX, y: e.clientY });
              }}
            >
              <span className="chat-dot" style={{ background: w.color }} data-status={w.status} />
              {editing ? (
                <form
                  className="harness-tab__form"
                  onSubmit={(e: FormEvent) => {
                    e.preventDefault();
                    void commitRename(w);
                  }}
                >
                  <input
                    ref={renameInput}
                    className="harness-tab__input"
                    aria-label="Rename thread"
                    value={draftTitle}
                    onClick={(e) => e.stopPropagation()}
                    onPointerDown={(e) => e.stopPropagation()}
                    onChange={(e) => setDraftTitle(e.target.value)}
                    onBlur={() => void commitRename(w)}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape') {
                        e.preventDefault();
                        e.stopPropagation();
                        setEditingWindowId(null);
                      }
                    }}
                  />
                </form>
              ) : (
                <span className="truncate">{label}</span>
              )}
              {w.unread && <span className="harness-tab__unread" aria-label="Unread" />}
              <button
                type="button"
                className="harness-tab__close"
                aria-label={`Close Window ${w.id}`}
                onClick={(e) => {
                  e.stopPropagation();
                  run(api.closeWindow(w.id, true));
                }}
              >
                <X size={12} strokeWidth={1.75} />
              </button>
            </div>
          );
        })}
        <IconButton size="sm" tip="New Window" onClick={() => run(api.startNewWindow())}>
          <Plus size={15} strokeWidth={1.75} />
        </IconButton>
        <span className="grow" data-tauri-drag-region />
        {ordered.length === 0 && (
          <IconButton size="sm" tip="Close panel" onClick={() => run(api.closePanel('harness'))}>
            <X size={15} strokeWidth={1.75} />
          </IconButton>
        )}
      </nav>
      {notice && <p className="chat-notice" data-tone={notice.tone} role="status">{notice.text}</p>}
      <div className="harness-body">
        {activeId !== null ? (
          <AgentChatPanel key={activeId} embeddedWindowId={activeId} harnessLabel="harness" />
        ) : (
          <div className="harness-empty">
            <p className="muted">No Windows are open yet.</p>
            <Button variant="primary" onClick={() => run(api.startNewWindow())}>
              <Plus size={15} strokeWidth={1.75} />
              New Window
            </Button>
          </div>
        )}
      </div>
      <ContextMenu
        open={tabMenu !== null}
        x={tabMenu?.x ?? 0}
        y={tabMenu?.y ?? 0}
        label="Tab actions"
        header={tabMenu ? `Thread ID: #${tabMenu.win.threadId}` : undefined}
        items={tabMenu ? [
          { id: 'rename', label: 'Rename thread', icon: <Pencil size={14} />, onSelect: () => startRename(tabMenu.win) },
          {
            id: 'copy-id',
            label: 'Copy thread ID',
            hint: `#${tabMenu.win.threadId}`,
            icon: <Copy size={14} />,
            onSelect: () => void api.copyText(String(tabMenu.win.threadId)).then(() => say(`Copied thread ID ${tabMenu.win.threadId}`), (e) => say(errorMessage(e), 'alert')),
          },
          { id: 'close', label: 'Close Window', icon: <X size={14} />, danger: true, onSelect: () => run(api.closeWindow(tabMenu.win.id, true)) },
        ] : []}
        onClose={() => setTabMenu(null)}
      />
      <ResizeEdges onResizeStart={() => run(api.setPanelSize('harness', 'free'))} />
    </div>
  );
}
