import { type FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { Copy, ExternalLink, FileText, Image as ImageIcon, MessagesSquare, MoreVertical, Pencil, Search, Trash2 } from 'lucide-react';
import { api, errorMessage, mediaUrl, on } from '../../../lib/ipc';
import type { HistoryItem, HistoryKind } from '../../../lib/types';
import { Button, ContextMenu, type ContextMenuItem, IconButton, Segmented, Spinner } from '../../../ui/kit';
import { Page, Result } from '../parts';

export const HISTORY_PAGE = 24;
const SEARCH_DELAY_MS = 250;

type Filter = 'all' | HistoryKind;
const FILTERS: ReadonlyArray<{ value: Filter; label: string }> = [{ value: 'all', label: 'All' }, { value: 'thread', label: 'Threads' }, { value: 'snip', label: 'Snips' }];

const keyOf = (item: HistoryItem) => `${item.kind}:${item.id}`;

function when(ms: number): string {
  const d = new Date(ms);
  const today = new Date().toDateString() === d.toDateString();
  return today
    ? d.toLocaleTimeString(undefined, { hour: 'numeric', minute: '2-digit' })
    : d.toLocaleDateString(undefined, { month: 'short', day: 'numeric', year: d.getFullYear() === new Date().getFullYear() ? undefined : 'numeric' });
}

export function History() {
  const [search, setSearch] = useState('');
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<Filter>('all');
  const [items, setItems] = useState<HistoryItem[]>([]);
  const [more, setMore] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ item: HistoryItem; x: number; y: number } | null>(null);
  const [renamingKey, setRenamingKey] = useState<string | null>(null);
  const [draftTitle, setDraftTitle] = useState('');
  const renameInput = useRef<HTMLInputElement>(null);
  const noticeTimer = useRef<number | undefined>(undefined);
  const request = useRef(0);
  const itemsRef = useRef(items);
  itemsRef.current = items;

  const say = useCallback((msg: string) => {
    setError(null);
    setNotice(msg);
    window.clearTimeout(noticeTimer.current);
    noticeTimer.current = window.setTimeout(() => setNotice(null), 3500);
  }, []);
  useEffect(() => () => window.clearTimeout(noticeTimer.current), []);

  useEffect(() => {
    if (renamingKey) {
      renameInput.current?.focus();
      renameInput.current?.select();
    }
  }, [renamingKey]);

  // Typing settles before the search runs.
  useEffect(() => {
    const t = window.setTimeout(() => setQuery(search.trim()), SEARCH_DELAY_MS);
    return () => window.clearTimeout(t);
  }, [search]);

  /** `append` fetches the next page; otherwise the list is re-read from the top at its current length. */
  const load = useCallback(async (append: boolean) => {
    const id = ++request.current;
    const offset = append ? itemsRef.current.length : 0;
    const limit = append ? HISTORY_PAGE : Math.max(HISTORY_PAGE, itemsRef.current.length);
    setLoading(true);
    try {
      const page = await api.listHistory({ text: query, kind: filter === 'all' ? null : filter, limit, offset });
      if (id !== request.current) return;
      setError(null);
      const old = append ? itemsRef.current : [];
      const seen = new Set(old.map(keyOf));
      const fresh = page.filter((p) => !seen.has(keyOf(p)));
      setItems([...old, ...fresh]);
      // A backend that ignores `offset` hands back rows already shown: stop instead of looping.
      setMore(page.length >= limit && (!append || fresh.length > 0));
    } catch (e) {
      if (id === request.current) setError(errorMessage(e));
    } finally {
      if (id === request.current) setLoading(false);
    }
  }, [query, filter]);

  useEffect(() => {
    itemsRef.current = [];
    void load(false);
  }, [load]);
  useEffect(() => on('snipa://history', () => void load(false)), [load]);

  // Fetch the next page as the end of the grid scrolls into view.
  const sentinel = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!more || loading || typeof IntersectionObserver === 'undefined' || !sentinel.current) return;
    const io = new IntersectionObserver((entries) => entries.some((e) => e.isIntersecting) && void load(true));
    io.observe(sentinel.current);
    return () => io.disconnect();
  }, [more, loading, load]);

  const open = (item: HistoryItem) => void (item.kind === 'thread' ? api.openThread(item.id) : api.openEditor(item.id)).catch((e) => setError(errorMessage(e)));
  const remove = async (item: HistoryItem) => {
    try {
      await api.deleteHistoryItem(item.kind, item.id);
      setItems((old) => old.filter((o) => keyOf(o) !== keyOf(item)));
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  const copyId = async (item: HistoryItem) => {
    try {
      await api.copyText(String(item.id));
      say(`Copied ${item.kind === 'thread' ? 'thread' : 'snip'} ID ${item.id}`);
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  const exportThread = async (item: HistoryItem) => {
    try {
      const path = await api.exportThread(item.id);
      say(path ? `Exported to ${path}` : 'Exported thread');
    } catch (e) {
      setError(errorMessage(e));
    }
  };
  const startRename = (item: HistoryItem) => {
    setRenamingKey(keyOf(item));
    setDraftTitle(item.title || 'Thread');
  };
  const commitRename = async (item: HistoryItem) => {
    const trimmed = draftTitle.trim();
    setRenamingKey(null);
    if (!trimmed || trimmed === item.title) return;
    try {
      const clean = await api.renameThread(item.id, trimmed);
      setItems((old) => old.map((o) => (keyOf(o) === keyOf(item) ? { ...o, title: clean } : o)));
      say(`Renamed thread to "${clean}"`);
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  const menuItems = (item: HistoryItem): ContextMenuItem[] => {
    const kind = item.kind === 'thread' ? 'thread' : 'snip';
    const list: ContextMenuItem[] = [
      { id: 'open', label: 'Open', icon: <ExternalLink size={14} />, onSelect: () => open(item) },
    ];
    if (item.kind === 'thread') {
      list.push({ id: 'rename', label: 'Rename', icon: <Pencil size={14} />, onSelect: () => startRename(item) });
    }
    list.push({ id: 'copy-id', label: `Copy ${kind} ID`, hint: `#${item.id}`, icon: <Copy size={14} />, onSelect: () => void copyId(item) });
    if (item.kind === 'thread') {
      list.push({ id: 'export', label: 'Export thread', icon: <FileText size={14} />, onSelect: () => void exportThread(item) });
    }
    list.push({ id: 'delete', label: 'Delete', icon: <Trash2 size={14} />, danger: true, onSelect: () => void remove(item) });
    return list;
  };

  const filtered = query !== '' || filter !== 'all';
  return (
    <Page lead="Every thread and classic snip saved on this PC.">
      <div className="set-hist-bar">
        <label className="set-search">
          <Search size={16} aria-hidden="true" />
          <input className="field" type="search" aria-label="Search history" placeholder="Search titles, answers, text, or #id" value={search} onChange={(e) => setSearch(e.target.value)} />
        </label>
        <Segmented label="Show" value={filter} options={FILTERS} onChange={setFilter} />
      </div>

      {error && <Result ok={false}>{error}</Result>}
      {notice && !error && <Result ok={true}>{notice}</Result>}

      {items.length === 0 && !loading && !error && (
        <div className="set-hist-empty">
          <strong>{filtered ? 'No matches' : 'Nothing saved yet'}</strong>
          <span className="muted">{filtered ? 'Nothing in your history matches this search.' : 'Threads and snips show up here as you make them.'}</span>
          {filtered && <Button size="sm" onClick={() => { setSearch(''); setFilter('all'); }}>Clear search</Button>}
        </div>
      )}

      <ul className="set-hist-grid" aria-label="History items" aria-busy={loading}>
        {items.map((item) => {
          const k = keyOf(item);
          const kind = item.kind === 'thread' ? 'Thread' : 'Snip';
          const title = item.title || kind;
          const isRenaming = renamingKey === k;
          const menuOpen = menu ? keyOf(menu.item) === k : false;
          const cardBody = (
            <>
              <span className="set-hist-thumb">
                {item.thumbPath
                  ? <img src={mediaUrl(item.thumbPath)} alt="" loading="lazy" draggable={false} />
                  : item.kind === 'thread' ? <MessagesSquare size={22} aria-hidden="true" /> : <ImageIcon size={22} aria-hidden="true" />}
              </span>
              <span className="set-hist-text">
                {isRenaming ? (
                  <form
                    className="set-hist-rename"
                    onSubmit={(e: FormEvent) => {
                      e.preventDefault();
                      void commitRename(item);
                    }}
                  >
                    <input
                      ref={renameInput}
                      className="field set-hist-rename-input"
                      aria-label="Rename thread"
                      value={draftTitle}
                      onChange={(e) => setDraftTitle(e.target.value)}
                      onBlur={() => void commitRename(item)}
                      onKeyDown={(e) => {
                        if (e.key === 'Escape') {
                          e.preventDefault();
                          setRenamingKey(null);
                        }
                      }}
                    />
                  </form>
                ) : (
                  <span className="set-hist-title">
                    {item.color && <i style={{ background: item.color }} aria-hidden="true" />}
                    <span className="truncate">{title}</span>
                  </span>
                )}
                {item.preview && <span className="meta set-hist-preview">{item.preview}</span>}
                <span className="meta faint">{kind}, #{item.id} · {when(item.updatedAt || item.createdAt)}</span>
              </span>
            </>
          );

          return (
            <li
              key={k}
              className="set-hist-card"
              data-menu-open={menuOpen ? 'true' : undefined}
              onContextMenu={(e) => {
                e.preventDefault();
                setMenu({ item, x: e.clientX, y: e.clientY });
              }}
            >
              {isRenaming ? (
                <div className="set-hist-open">{cardBody}</div>
              ) : (
                <button type="button" className="set-hist-open" aria-label={`Open ${kind.toLowerCase()}: ${title}`} onClick={() => open(item)}>
                  {cardBody}
                </button>
              )}
              <IconButton
                tip="More actions"
                size="sm"
                className="set-hist-menu-btn"
                aria-label={`Actions for ${kind.toLowerCase()}: ${title}`}
                aria-haspopup="menu"
                aria-expanded={menuOpen}
                onClick={(e) => {
                  e.stopPropagation();
                  const r = e.currentTarget.getBoundingClientRect();
                  setMenu(menuOpen ? null : { item, x: r.right - 196, y: r.bottom + 4 });
                }}
              >
                <MoreVertical size={14} />
              </IconButton>
            </li>
          );
        })}
      </ul>

      <ContextMenu
        open={menu !== null}
        x={menu?.x ?? 0}
        y={menu?.y ?? 0}
        label={menu ? `${menu.item.kind === 'thread' ? 'Thread' : 'Snip'} actions` : 'History actions'}
        header={menu ? `${menu.item.kind === 'thread' ? 'Thread' : 'Snip'} ID: #${menu.item.id}` : undefined}
        items={menu ? menuItems(menu.item) : []}
        onClose={() => setMenu(null)}
      />

      <div ref={sentinel} className="set-hist-more">
        {loading && <Spinner label="Loading history" />}
        {more && !loading && <Button size="sm" onClick={() => void load(true)}>Show more</Button>}
      </div>
    </Page>
  );
}
