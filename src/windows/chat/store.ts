/**
 * Live answer text for one chat panel. Stream deltas land here, keyed by turn, so a token
 * re-renders only the answer it belongs to and never the thread around it.
 */
import { createStore, type StoreApi } from 'zustand/vanilla';
import type { StreamEvent, Thread, TurnStatus } from '../../lib/types';

export interface LiveTurn {
  turnId: number;
  threadId: number;
  /** What the answer reads right now. */
  text: string;
  status: TurnStatus;
  error: string | null;
  /** The `end` event has arrived; the next thread fetch replaces this entry. */
  ended: boolean;
}

interface Entry extends LiveTurn {
  /** Answer text from the last thread fetch. */
  base: string;
  /** Every delta received, joined in order. */
  seen: string;
  /** How much of `seen` the fetched `base` already contains. */
  skip: number;
  /** The fetch counter when `end` arrived; only a fetch issued after that is final. */
  endedAtFetch: number | null;
  /** The fetch counter when the entry was made; a later fetch that lacks the turn retires it. */
  bornAtFetch: number;
}

export interface ChatState {
  live: Record<number, LiveTurn>;
}

export interface ChatStore {
  store: StoreApi<ChatState>;
  /** Feed one `snipa://stream` event for this panel's thread. */
  apply: (ev: StreamEvent) => void;
  /** Number a thread fetch before issuing it; pass the number back to `reconcile`. */
  beginFetch: () => number;
  /** Fold a fetched thread in: finished turns take over from their live entries, deleted turns drop theirs. */
  reconcile: (thread: Thread, fetch: number) => void;
  /** Forget everything (the panel switched threads). */
  reset: () => void;
  /** Push buffered deltas into the store now. */
  flush: () => void;
}

/**
 * The longest run that ends `base` and also starts `seen`: the part of the stream a thread
 * fetch had already captured when the two were read at slightly different moments.
 */
export function overlap(base: string, seen: string): number {
  if (!base || !seen) return 0;
  if (seen.startsWith(base)) return base.length;
  for (let k = Math.min(base.length, seen.length); k > 0; k--) {
    if (base.charCodeAt(base.length - k) === seen.charCodeAt(0) && base.endsWith(seen.slice(0, k))) return k;
  }
  return 0;
}

const isOpen = (status: TurnStatus) => status === 'pending' || status === 'streaming';

export function createChatStore(): ChatStore {
  const store = createStore<ChatState>(() => ({ live: {} }));
  const entries = new Map<number, Entry>();
  /** Fetched text of answers still in flight, for a stream joined part way through. */
  const bases = new Map<number, string>();
  const dirty = new Set<number>();
  let fetches = 0;
  let frame = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let scheduled = false;

  const publish = () => {
    const live: Record<number, LiveTurn> = { ...store.getState().live };
    for (const id of dirty) {
      const e = entries.get(id);
      if (!e) delete live[id];
      else live[id] = { turnId: e.turnId, threadId: e.threadId, text: e.text, status: e.status, error: e.error, ended: e.ended };
    }
    dirty.clear();
    store.setState({ live });
  };

  const flush = () => {
    if (scheduled) {
      scheduled = false;
      if (typeof cancelAnimationFrame === 'function') cancelAnimationFrame(frame);
      clearTimeout(timer);
    }
    if (dirty.size) publish();
  };

  // Deltas are coalesced to one store update per painted frame. The timer covers a window
  // that is not being painted, where animation frames do not run.
  const schedule = () => {
    if (scheduled) return;
    scheduled = true;
    if (typeof requestAnimationFrame === 'function') frame = requestAnimationFrame(flush);
    timer = setTimeout(flush, 250);
  };

  const entry = (threadId: number, turnId: number): Entry => {
    let e = entries.get(turnId);
    if (!e) {
      const base = bases.get(turnId) ?? '';
      e = { turnId, threadId, base, seen: '', skip: 0, text: base, status: 'streaming', error: null, ended: false, endedAtFetch: null, bornAtFetch: fetches };
      entries.set(turnId, e);
    }
    return e;
  };

  return {
    store,
    flush,
    beginFetch: () => ++fetches,
    apply(ev) {
      if (ev.type === 'start') {
        // A fresh run of this turn (first answer or a retry): nothing from before applies.
        bases.delete(ev.turnId);
        entries.set(ev.turnId, { turnId: ev.turnId, threadId: ev.threadId, base: '', seen: '', skip: 0, text: '', status: 'pending', error: null, ended: false, endedAtFetch: null, bornAtFetch: fetches });
        dirty.add(ev.turnId);
        flush();
      } else if (ev.type === 'delta') {
        const e = entry(ev.threadId, ev.turnId);
        if (e.ended) return;
        e.seen += ev.text;
        e.text += ev.text;
        e.status = 'streaming';
        dirty.add(ev.turnId);
        schedule();
      } else {
        const e = entry(ev.threadId, ev.turnId);
        e.status = ev.status;
        e.error = ev.error;
        e.ended = true;
        e.endedAtFetch = fetches;
        dirty.add(ev.turnId);
        flush();
      }
    },
    reconcile(thread, fetch) {
      const known = new Set<number>();
      for (const turn of thread.turns) {
        if (turn.role !== 'assistant') continue;
        known.add(turn.id);
        const e = entries.get(turn.id);
        if (isOpen(turn.status)) bases.set(turn.id, turn.text);
        else bases.delete(turn.id);
        if (!e) continue;
        if (e.ended) {
          // Only a fetch issued after the stream ended carries the final row.
          if (e.endedAtFetch !== null && fetch > e.endedAtFetch) {
            entries.delete(turn.id);
            dirty.add(turn.id);
          }
        } else if (turn.text !== e.base) {
          e.base = turn.text;
          e.skip = overlap(e.base, e.seen);
          e.text = e.base + e.seen.slice(e.skip);
          dirty.add(turn.id);
        }
      }
      for (const id of bases.keys()) if (!known.has(id)) bases.delete(id);
      // A turn the thread no longer holds was deleted (Quick-Context re-send replaces the
      // cancelled answer with a new turn): its stream state goes with it.
      for (const [id, e] of entries) {
        if (!known.has(id) && fetch > e.bornAtFetch) {
          entries.delete(id);
          dirty.add(id);
        }
      }
      flush();
    },
    reset() {
      entries.clear();
      bases.clear();
      dirty.clear();
      flush();
      store.setState({ live: {} });
    },
  };
}
