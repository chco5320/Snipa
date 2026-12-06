/**
 * The Agent Chat Panel (PRD §7): one window per live Window or saved thread. It shows the
 * thread as capture cards, streams answers into them, and takes follow-ups.
 */
import { type CSSProperties, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useStore } from 'zustand';
import { ArrowDown, Maximize2, X } from 'lucide-react';
import { api, errorMessage, mediaUrl, on, viewParams } from '../lib/ipc';
import type { MediaRef, ModelChoice, PanelSize, PanelState, SendTo, Thread, Turn, TurnStatus } from '../lib/types';
import { IconButton, Spinner } from '../ui/kit';
import { CaptureCard, useAnswer } from './chat/Card';
import { Composer, type ComposerHandle } from './chat/Composer';
import { Header, type HeaderActions, type MenuId } from './chat/Header';
import { type ChatStore, createChatStore } from './chat/store';
import { groupCards, previewLine } from './chat/text';
import { ResizeEdges } from './island/chrome';
import { run, useSession } from './island/useSession';
import './chat/chat.css';

const isOpen = (status: TurnStatus) => status === 'pending' || status === 'streaming';
/** Within this many px of the end, the thread keeps following new text. */
const FOLLOW_SLOP = 48;
const NOTICE_MS = 4000;

/** A stand-in row for a streaming answer the fetched thread does not hold yet. */
function placeholderAnswer(id: number, threadId: number): Turn {
  return { id, threadId, role: 'assistant', kind: 'answer', text: '', media: [], clipPath: null, savedPath: null, status: 'pending', error: null, model: null, parentTurnId: null, createdAt: 0 };
}

/** Status word and first line of the latest answer, for the tiny pill and the collapsed tab. */
function Preview({ chat, turns, generating, recording }: { chat: ChatStore; turns: Turn[]; generating: boolean; recording: boolean }) {
  const latest = [...turns].reverse().find((t) => t.role === 'assistant') ?? placeholderAnswer(-1, -1);
  const { text, status } = useAnswer(chat, latest);
  const hasAnswer = latest.id !== -1;
  const word = recording ? 'Recording' : generating ? 'Generating' : !hasAnswer ? 'No answer yet' : status === 'error' ? 'Failed' : status === 'cancelled' ? 'Stopped' : 'Ready';
  return (
    <>
      <span className="chat-preview__status" data-busy={generating || recording}>{word}</span>
      <span className="chat-preview__line truncate">{previewLine(text)}</span>
    </>
  );
}

export interface AgentChatPanelProps {
  /** When embedded inside `HarnessWindow`, pass the active live Window id and the harness label. */
  embeddedWindowId?: number | null;
  harnessLabel?: string;
}

export default function AgentChatPanel(props?: AgentChatPanelProps) {
  const params = useMemo(() => viewParams(), []);
  const embedded = props?.embeddedWindowId !== undefined;
  const windowId = embedded ? (props?.embeddedWindowId ?? null) : params.id;
  const label = props?.harnessLabel ?? params.label;
  const { settings, windows } = useSession();
  const chat = useMemo(() => createChatStore(), []);

  const win = windowId !== null ? windows.find((w) => w.id === windowId) ?? null : null;
  // A live Window's thread changes after New thread; a saved thread is fixed by the URL.
  const threadId = windowId !== null ? win?.threadId ?? null : (embedded ? null : params.thread);

  const [thread, setThread] = useState<Thread | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [panel, setPanel] = useState<PanelState>({ label, size: 'mid', collapsed: false });
  const [menu, setMenu] = useState<MenuId | null>(null);
  const [enlarged, setEnlarged] = useState<MediaRef | null>(null);
  const [notice, setNotice] = useState<{ text: string; tone: 'ok' | 'alert' } | null>(null);
  /** Model picked for a saved thread: it applies to the next follow-up. */
  const [choice, setChoice] = useState<ModelChoice | null>(null);
  /** Cards whose answer the user showed or hid by hand. */
  const [toggled, setToggled] = useState<Record<number, boolean>>({});
  /** Capture card currently linked for targeted follow-ups. */
  const [linkedTurnId, setLinkedTurnId] = useState<number | null>(null);
  const [showJump, setShowJump] = useState(false);

  const threadRef = useRef<number | null>(threadId);
  threadRef.current = threadId;
  const applied = useRef(0);
  /** What each card's answer started as, fixed the first time the card is seen. */
  const initialHidden = useRef(new Map<number, boolean>());
  const composer = useRef<ComposerHandle>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const noticeTimer = useRef<number | undefined>(undefined);

  const say = useCallback((text: string, tone: 'ok' | 'alert' = 'ok') => {
    setNotice({ text, tone });
    window.clearTimeout(noticeTimer.current);
    noticeTimer.current = window.setTimeout(() => setNotice(null), NOTICE_MS);
  }, []);
  const fail = useCallback((e: unknown) => say(errorMessage(e), 'alert'), [say]);
  useEffect(() => () => window.clearTimeout(noticeTimer.current), []);

  // ── Thread loading ────────────────────────────────────────────────────────────────────────
  const load = useCallback(() => {
    const id = threadRef.current;
    if (id === null) return;
    const fetch = chat.beginFetch();
    api.getThread(id).then(
      (t) => {
        // Drop replies for a thread we left, and replies that arrive out of order.
        if (threadRef.current !== id || fetch < applied.current) return;
        applied.current = fetch;
        chat.reconcile(t, fetch);
        setThread(t);
        setLoadError(null);
      },
      (e) => { if (threadRef.current === id) setLoadError(errorMessage(e)); },
    );
  }, [chat]);

  useEffect(() => {
    chat.reset();
    applied.current = 0;
    initialHidden.current.clear();
    setThread(null);
    setLoadError(null);
    setToggled({});
    setLinkedTurnId(null);
    following.current = true;
    setShowJump(false);
    load();
  }, [threadId, chat, load]);

  useEffect(() => {
    const offStream = on('snipa://stream', (ev) => {
      if (ev.threadId !== threadRef.current) return;
      chat.apply(ev);
      // The thread row changes at both ends of a stream: a new answer turn, then its final text.
      if (ev.type !== 'delta') load();
    });
    const offThread = on('snipa://thread', (ev) => {
      if (ev.threadId === threadRef.current) load();
    });
    return () => {
      offStream();
      offThread();
      chat.flush();
    };
  }, [chat, load]);

  // ── Panel size and collapse ───────────────────────────────────────────────────────────────
  useEffect(() => {
    let alive = true;
    let sawEvent = false;
    const off = on('snipa://panel', (next) => {
      if (next.label !== label) return;
      sawEvent = true;
      setPanel(next);
    });
    api.getPanelState(label).then(
      (next) => { if (alive && !sawEvent && next) setPanel(next); },
      (e) => console.error('Panel state lookup failed', e),
    );
    return () => {
      alive = false;
      off();
    };
  }, [label]);

  // ── Read state: opening or looking at the panel clears the Window's alert badge ───────────
  const unread = win?.unread ?? false;
  useEffect(() => {
    if (windowId === null) return;
    const mark = () => {
      if (document.visibilityState === 'visible') run(api.markRead(windowId));
    };
    mark();
    document.addEventListener('visibilitychange', mark);
    window.addEventListener('focus', mark);
    return () => {
      document.removeEventListener('visibilitychange', mark);
      window.removeEventListener('focus', mark);
    };
  }, [windowId]);
  useEffect(() => {
    if (windowId !== null && unread && document.visibilityState === 'visible') run(api.markRead(windowId));
  }, [windowId, unread]);

  // ── Derived thread state ──────────────────────────────────────────────────────────────────
  const known = useMemo(() => new Set((thread?.turns ?? []).map((t) => t.id)), [thread]);
  const strayIds = useStore(chat.store, (s) => Object.keys(s.live).filter((id) => !known.has(Number(id))).join(','));
  const endedIds = useStore(chat.store, (s) => Object.values(s.live).filter((l) => l.ended).map((l) => l.turnId).join(','));
  const liveOpen = useStore(chat.store, (s) => Object.values(s.live).some((l) => isOpen(l.status)));

  const turns = useMemo(() => {
    const base = thread?.turns ?? [];
    if (!strayIds || threadId === null) return base;
    return [...base, ...strayIds.split(',').map((id) => placeholderAnswer(Number(id), threadId))];
  }, [thread, strayIds, threadId]);
  const cards = useMemo(() => groupCards(turns), [turns]);

  const ended = useMemo(() => new Set(endedIds ? endedIds.split(',').map(Number) : []), [endedIds]);
  const rowOpen = (thread?.turns ?? []).some((t) => t.role === 'assistant' && isOpen(t.status) && !ended.has(t.id));
  const generating = liveOpen || rowOpen || win?.status === 'generating';
  const hasAnswer = turns.some((t) => t.role === 'assistant');

  const startHidden = settings?.chat.startAnswersHidden ?? false;
  const isHidden = (key: number) => {
    if (key in toggled) return toggled[key];
    let first = initialHidden.current.get(key);
    if (first === undefined) {
      first = startHidden;
      initialHidden.current.set(key, first);
    }
    return first;
  };

  // ── Actions ───────────────────────────────────────────────────────────────────────────────
  const latestAnswer = () => {
    const turn = [...turns].reverse().find((t) => t.role === 'assistant');
    if (!turn) return null;
    const live = chat.store.getState().live[turn.id];
    return { id: turn.id, text: live?.text ?? turn.text };
  };

  const stop = useCallback(() => {
    if (threadRef.current !== null) api.stopGeneration(threadRef.current).catch(fail);
  }, [fail]);

  const closeEverything = useCallback(() => {
    if (windowId !== null) api.closeWindow(windowId).catch(fail);
    else api.closePanel(label).catch(fail);
  }, [windowId, label, fail]);

  const send = useCallback(async (text: string, attachments?: string[]): Promise<boolean> => {
    const id = threadRef.current;
    if (id === null) return false;
    following.current = true;
    try {
      // A live Window answers with its own model; a saved thread uses the one picked here.
      await api.sendFollowup(id, text, windowId === null && choice ? choice : undefined, linkedTurnId, attachments);
      setLinkedTurnId(null);
      return true;
    } catch (e) {
      fail(e);
      return false;
    }
  }, [windowId, choice, linkedTurnId, fail]);

  const toggleCard = useCallback((key: number) => {
    setToggled((prev) => ({ ...prev, [key]: !(key in prev ? prev[key] : initialHidden.current.get(key) ?? false) }));
  }, []);
  const retry = useCallback((turnId: number) => { api.retryTurn(turnId).catch(fail); }, [fail]);
  const stopCard = useCallback((turnIds: number[]) => {
    for (const id of turnIds) api.stopTurn(id).catch(fail);
  }, [fail]);
  const deleteCard = useCallback((card: { key: number }) => {
    api.deleteTurn(card.key).then(() => {
      setLinkedTurnId((prev) => (prev === card.key ? null : prev));
    }, fail);
  }, [fail]);
  const revealFile = useCallback((path: string) => {
    api.revealFile(path).catch(fail);
  }, [fail]);

  const setSaveDir = useCallback((dir: string | null) => {
    if (windowId === null) return;
    api.patchWindow(windowId, { color: null, protocol: null, provider: null, model: null, sendTo: null, saveDir: dir ?? '' })
      .then(() => say(dir ? `Captures will save to ${dir}` : 'Capture folder cleared'), fail);
  }, [windowId, say, fail]);

  const actions: HeaderActions = {
    capture: () => { if (windowId !== null) api.captureWindow(windowId).catch(fail); },
    chooseModel: (next) => {
      if (windowId !== null) api.patchWindow(windowId, { color: null, protocol: null, provider: next.provider, model: next.model, sendTo: null, saveDir: null }).catch(fail);
      else setChoice(next);
    },
    chooseProtocol: (name) => {
      if (windowId !== null) api.patchWindow(windowId, { color: null, protocol: name, provider: null, model: null, sendTo: null, saveDir: null }).catch(fail);
    },
    setSaveDir,
    size: (size: PanelSize) => { api.setPanelSize(label, size).catch(fail); },
    collapse: () => { api.setPanelCollapsed(label, true).catch(fail); },
    newThread: () => { if (windowId !== null) api.newThread(windowId).catch(fail); },
    copyAnswer: () => {
      const answer = latestAnswer();
      if (answer) api.copyText(answer.text).then(() => say('Copied'), fail);
    },
    sendTo: (target: SendTo) => {
      const answer = latestAnswer();
      if (answer) api.sendTo(answer.id, target).then((message) => say(message || 'Sent'), fail);
    },
    exportThread: () => {
      if (threadRef.current !== null) api.exportThread(threadRef.current).then((path) => say(path ? `Exported to ${path}` : 'Exported'), fail);
    },
    renameThread: (nextTitle: string) => {
      const id = threadRef.current;
      if (id === null) return;
      api.renameThread(id, nextTitle).then((clean) => {
        setThread((prev) => (prev && prev.id === id ? { ...prev, title: clean } : prev));
        say(`Renamed thread to "${clean}"`);
      }, fail);
    },
    copyThreadId: () => {
      const id = threadRef.current;
      if (id !== null) api.copyText(String(id)).then(() => say(`Copied thread ID ${id}`), fail);
    },
    close: () => { api.closePanel(label).catch(fail); },
  };

  // ── Esc ladder (PRD §5.6). The listener only hears keys while this window has focus. ──────
  const ladder = useRef(() => {});
  ladder.current = () => {
    if (menu) setMenu(null);
    else if (enlarged) setEnlarged(null);
    else if (generating) stop();
    else if (composer.current?.hasText()) composer.current.clear();
    else closeEverything();
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      e.preventDefault();
      ladder.current();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, []);

  // ── Follow the stream unless the user has scrolled up ─────────────────────────────────────
  const toEnd = useCallback(() => {
    const el = scroller.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, []);
  const onScroll = () => {
    const el = scroller.current;
    if (!el) return;
    const atEnd = el.scrollHeight - el.scrollTop - el.clientHeight <= FOLLOW_SLOP;
    following.current = atEnd;
    setShowJump(!atEnd);
  };
  const compact = panel.collapsed || panel.size === 'tiny';
  useLayoutEffect(() => {
    if (following.current) toEnd();
  }, [turns, compact, toEnd]);
  useEffect(() => {
    const inner = content.current;
    if (!inner || typeof ResizeObserver === 'undefined') return;
    const grow = new ResizeObserver(() => {
      if (following.current) toEnd();
      else onScroll();
    });
    grow.observe(inner);
    return () => grow.disconnect();
  }, [compact, settings === null, toEnd]);
  const jump = () => {
    following.current = true;
    setShowJump(false);
    toEnd();
  };

  if (!settings) return null;

  const color = win?.color ?? thread?.color ?? 'var(--accent)';
  const title = windowId !== null ? (win?.threadTitle || `Window ${windowId}`) : thread?.title || 'Thread';
  const surface = { '--panel-alpha': String(settings.chat.panelOpacity) } as CSSProperties;
  const recording = win?.status === 'recording';

  if (panel.collapsed) {
    return (
      <button type="button" className="island chat-tab" style={surface} aria-label={`Expand ${title}`} onClick={() => run(api.setPanelCollapsed(label, false))}>
        <span className="chat-dot" style={{ background: color }} />
        <Preview chat={chat} turns={turns} generating={generating} recording={recording} />
      </button>
    );
  }

  if (panel.size === 'tiny') {
    const expandTo: PanelSize = settings.chat.defaultSize === 'tiny' || settings.chat.defaultSize === 'free' ? 'mid' : settings.chat.defaultSize;
    return (
      <div className="island chat-pill" style={surface} data-tauri-drag-region>
        <span className="chat-dot" style={{ background: color }} data-tauri-drag-region />
        <Preview chat={chat} turns={turns} generating={generating} recording={recording} />
        <IconButton size="sm" tip="Expand panel" tipSide="left" onClick={() => run(api.setPanelSize(label, expandTo))}>
          <Maximize2 size={16} strokeWidth={1.75} />
        </IconButton>
      </div>
    );
  }

  const provider = windowId !== null ? win?.provider : choice?.provider ?? thread?.provider;
  const model = windowId !== null ? win?.model : choice?.model ?? thread?.model;
  const hotkey = win?.hotkey;
  const linkedCard = linkedTurnId !== null ? cards.find((c) => c.key === linkedTurnId) ?? null : null;

  return (
    <div className={embedded ? 'chat chat--embedded' : 'island chat'} style={surface} data-size={panel.size}>
      <Header
        title={title} threadId={threadId} color={color} generating={generating} live={win} settings={settings} panelSize={panel.size}
        provider={provider ?? settings.providers.defaultProvider} model={model ?? ''} protocol={win?.protocol ?? thread?.protocol ?? ''}
        hasAnswer={hasAnswer} menu={menu} setMenu={setMenu} actions={actions}
      />
      {win && (
        <div className="chat-prefs" aria-label="Window preferences">
          <button type="button" className="chat-pref" onClick={() => setMenu(menu === 'model' ? null : 'model')}>
            <span className="meta">Model</span>
            <span className="mono truncate">{model || 'Default'}</span>
          </button>
          <button type="button" className="chat-pref" onClick={() => setMenu(menu === 'protocol' ? null : 'protocol')}>
            <span className="meta">Protocol</span>
            <span className="truncate">{win.protocol}</span>
          </button>
          <button type="button" className="chat-pref" onClick={() => setMenu(menu === 'folder' ? null : 'folder')}>
            <span className="meta">Folder</span>
            <span className="mono truncate">{win.saveDir ? win.saveDir.split(/[\\/]/).filter(Boolean).pop() : 'None'}</span>
          </button>
        </div>
      )}
      <div className="chat-body">
        <div className="chat-thread" ref={scroller} onScroll={onScroll}>
          <div className="chat-thread__inner" ref={content}>
            {cards.map((card) => (
              <CaptureCard
                key={card.key}
                card={card}
                chat={chat}
                hidden={isHidden(card.key)}
                linked={linkedTurnId === card.key}
                onToggle={toggleCard}
                onLink={(c) => setLinkedTurnId((prev) => (prev === c.key ? null : c.key))}
                onStop={stopCard}
                onDelete={deleteCard}
                onReveal={revealFile}
                onEnlarge={setEnlarged}
                onRetry={retry}
              />
            ))}
            {cards.length === 0 && (
              <p className="chat-empty">
                {loadError
                  ? loadError
                  : threadId !== null && thread === null
                    ? <Spinner label="Loading thread" />
                    : windowId !== null
                      ? hotkey
                        ? `Configure preferences above, or press the camera on Window ${windowId} (${hotkey}) to capture.`
                        : `Configure preferences above, or press the camera on Window ${windowId} to capture.`
                      : 'This thread has no captures yet.'}
              </p>
            )}
          </div>
        </div>
        {showJump && (
          <button type="button" className="btn btn--sm chat-jump" onClick={jump}>
            <ArrowDown size={14} strokeWidth={1.75} />
            Jump to latest
          </button>
        )}
      </div>
      {notice && <p className="chat-notice" data-tone={notice.tone} role="status">{notice.text}</p>}
      <Composer
        ref={composer}
        generating={generating}
        disabled={threadId === null}
        linkedCard={linkedCard}
        saveDir={win?.saveDir ?? null}
        onUnlink={() => setLinkedTurnId(null)}
        onSetSaveDir={win ? setSaveDir : undefined}
        onSend={send}
        onStop={stop}
      />
      {enlarged && (
        <div className="lightbox" role="dialog" aria-label="Capture" onClick={() => setEnlarged(null)}>
          <img src={mediaUrl(enlarged.path)} alt="Capture at full size" draggable={false} />
          <IconButton size="sm" tip="Close capture" tipSide="left" className="lightbox__close" onClick={() => setEnlarged(null)}>
            <X size={16} strokeWidth={1.75} />
          </IconButton>
        </div>
      )}
      {!embedded && <ResizeEdges onResizeStart={() => run(api.setPanelSize(label, 'free'))} />}
    </div>
  );
}
