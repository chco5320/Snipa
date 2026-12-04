import { useCallback, useEffect, useRef, useState } from 'react';
import { Image as ImageIcon, MessagesSquare, Search, Trash2 } from 'lucide-react';
import { api, errorMessage, mediaUrl, on } from '../../../lib/ipc';
import type { HistoryItem, HistoryKind } from '../../../lib/types';
import { Button, IconButton, Segmented, Spinner } from '../../../ui/kit';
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
  const request = useRef(0);
  const itemsRef = useRef(items);
  itemsRef.current = items;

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

  const filtered = query !== '' || filter !== 'all';
  return (
    <Page lead="Every thread and classic snip saved on this PC.">
      <div className="set-hist-bar">
        <label className="set-search">
          <Search size={16} aria-hidden="true" />
          <input className="field" type="search" aria-label="Search history" placeholder="Search titles, answers and text in snips" value={search} onChange={(e) => setSearch(e.target.value)} />
        </label>
        <Segmented label="Show" value={filter} options={FILTERS} onChange={setFilter} />
      </div>

      {error && <Result ok={false}>{error}</Result>}

      {items.length === 0 && !loading && !error && (
        <div className="set-hist-empty">
          <strong>{filtered ? 'No matches' : 'Nothing saved yet'}</strong>
          <span className="muted">{filtered ? 'Nothing in your history matches this search.' : 'Threads and snips show up here as you make them.'}</span>
          {filtered && <Button size="sm" onClick={() => { setSearch(''); setFilter('all'); }}>Clear search</Button>}
        </div>
      )}

      <ul className="set-hist-grid" aria-label="History items" aria-busy={loading}>
        {items.map((item) => {
          const kind = item.kind === 'thread' ? 'Thread' : 'Snip';
          const title = item.title || kind;
          return (
            <li key={keyOf(item)} className="set-hist-card">
              <button type="button" className="set-hist-open" aria-label={`Open ${kind.toLowerCase()}: ${title}`} onClick={() => open(item)}>
                <span className="set-hist-thumb">
                  {item.thumbPath
                    ? <img src={mediaUrl(item.thumbPath)} alt="" loading="lazy" draggable={false} />
                    : item.kind === 'thread' ? <MessagesSquare size={22} aria-hidden="true" /> : <ImageIcon size={22} aria-hidden="true" />}
                </span>
                <span className="set-hist-text">
                  <span className="set-hist-title">
                    {item.color && <i style={{ background: item.color }} aria-hidden="true" />}
                    <span className="truncate">{title}</span>
                  </span>
                  {item.preview && <span className="meta set-hist-preview">{item.preview}</span>}
                  <span className="meta faint">{kind}, {when(item.updatedAt || item.createdAt)}</span>
                </span>
              </button>
              <IconButton tip="Delete" size="sm" variant="danger" className="set-hist-delete" aria-label={`Delete ${kind.toLowerCase()}: ${title}`} onClick={() => void remove(item)}><Trash2 size={14} /></IconButton>
            </li>
          );
        })}
      </ul>

      <div ref={sentinel} className="set-hist-more">
        {loading && <Spinner label="Loading history" />}
        {more && !loading && <Button size="sm" onClick={() => void load(true)}>Show more</Button>}
      </div>
    </Page>
  );
}
