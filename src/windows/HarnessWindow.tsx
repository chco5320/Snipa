/**
 * Centralized tabbed workspace (Harness): one window with tabs across the top for every open
 * AI Window, so you can switch between Windows, edit preferences, point at folders, and chat
 * without juggling separate floating panels.
 */
import { type CSSProperties, useEffect, useState } from 'react';
import { Plus, X } from 'lucide-react';
import { api, on } from '../lib/ipc';
import { Button, IconButton } from '../ui/kit';
import AgentChatPanel from './AgentChatPanel';
import { ResizeEdges } from './island/chrome';
import { run, useSession } from './island/useSession';
import './chat/chat.css';

export default function HarnessWindow() {
  const { settings, windows } = useSession();
  const ordered = [...windows].sort((a, b) => a.id - b.id);
  const [activeId, setActiveId] = useState<number | null>(null);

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

  if (!settings) return null;
  const surface = { '--panel-alpha': String(settings.chat.panelOpacity) } as CSSProperties;

  return (
    <div className="island harness" style={surface}>
      <nav className="harness-tabs" role="tablist" aria-label="Open Windows" data-tauri-drag-region>
        {ordered.map((w) => {
          const selected = w.id === activeId;
          return (
            <div
              key={w.id}
              className="harness-tab"
              role="tab"
              aria-selected={selected}
              tabIndex={selected ? 0 : -1}
              onClick={() => setActiveId(w.id)}
            >
              <span className="chat-dot" style={{ background: w.color }} data-status={w.status} />
              <span className="truncate">{w.kind === 'fullscreen' ? 'Full screen' : `Window ${w.id}`}</span>
              {w.unread && <span className="harness-tab__unread" aria-label="Unread" />}
              <button
                type="button"
                className="harness-tab__close"
                aria-label={`Close Window ${w.id}`}
                onClick={(e) => {
                  e.stopPropagation();
                  run(api.closeWindow(w.id));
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
      </nav>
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
      <ResizeEdges onResizeStart={() => run(api.setPanelSize('harness', 'free'))} />
    </div>
  );
}
