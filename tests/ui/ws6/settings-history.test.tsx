import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { mockState, resetMock, setMockHandler } from '../../../src/lib/mock';
import type { HistoryItem, HistoryQuery } from '../../../src/lib/types';
import SettingsModal from '../../../src/windows/SettingsModal';
import { HISTORY_PAGE } from '../../../src/windows/settings/sections/History';
import { callsTo, openView } from './helpers';

const item = (kind: 'thread' | 'snip', id: number, title: string, preview = ''): HistoryItem => ({
  kind, id, title, preview, thumbPath: kind === 'snip' ? `media/snips/${id}.thumb.png` : null, color: kind === 'thread' ? '#9ccbf2' : null, createdAt: Date.UTC(2026, 10, id), updatedAt: Date.UTC(2026, 10, id),
});

/** A backend that really searches, filters and pages, like the SQLite one. */
function searchableHistory() {
  setMockHandler('list_history', ({ query }) => {
    const q = query as HistoryQuery;
    const text = q.text.toLowerCase();
    return mockState.history
      .filter((h) => (q.kind === null || h.kind === q.kind) && (text === '' || `${h.title} ${h.preview}`.toLowerCase().includes(text)))
      .slice(q.offset, q.offset + q.limit);
  });
}

async function open() {
  openView('view=settings&tab=history');
  render(<SettingsModal />);
  await waitFor(() => expect(callsTo('list_history').length).toBeGreaterThan(0));
  await waitFor(() => expect(screen.getByRole('list', { name: 'History items' })).toHaveAttribute('aria-busy', 'false'));
}

const cards = () => within(screen.getByRole('list', { name: 'History items' })).queryAllByRole('listitem');
const queries = () => callsTo('list_history').map((c) => c.query as HistoryQuery);

beforeEach(() => {
  resetMock();
  searchableHistory();
  mockState.history = [
    item('thread', 1, 'Tax form question', 'Box 12 is the code for retirement plans'),
    item('snip', 2, 'Snip of a chart', 'Revenue by quarter'),
    item('thread', 3, 'Stack trace', 'The null check is missing in parse()'),
    item('snip', 4, 'Receipt', 'Total 42.10'),
  ];
});

describe('Settings: History', () => {
  it('shows a card per item with thumbnail, title, preview and kind', async () => {
    await open();
    expect(queries()[0]).toEqual({ text: '', kind: null, limit: HISTORY_PAGE, offset: 0 });
    expect(cards()).toHaveLength(4);
    const chart = cards()[1];
    expect(within(chart).getByText('Snip of a chart')).toBeInTheDocument();
    expect(within(chart).getByText('Revenue by quarter')).toBeInTheDocument();
    expect(chart.querySelector('img')).toHaveAttribute('src', '/media/snips/2.thumb.png');
    expect(within(chart).getByText(/^Snip, /)).toBeInTheDocument();
    expect(cards()[0].querySelector('img')).toBeNull();
    expect(within(cards()[0]).getByText(/^Thread, /)).toBeInTheDocument();
  });

  it('searches as the typing settles', async () => {
    await open();
    const box = screen.getByRole('searchbox', { name: 'Search history' });
    fireEvent.change(box, { target: { value: 'nu' } });
    fireEvent.change(box, { target: { value: 'null check' } });
    await waitFor(() => expect(cards()).toHaveLength(1));
    expect(within(cards()[0]).getByText('Stack trace')).toBeInTheDocument();
    // One query for the settled text, none for the half typed one.
    expect(queries().map((q) => q.text)).toEqual(['', 'null check']);
  });

  it('filters by threads or snips', async () => {
    await open();
    fireEvent.click(screen.getByRole('radio', { name: 'Snips' }));
    await waitFor(() => expect(cards()).toHaveLength(2));
    expect(queries().at(-1)).toMatchObject({ kind: 'snip', offset: 0 });
    fireEvent.click(screen.getByRole('radio', { name: 'Threads' }));
    await waitFor(() => expect(queries().at(-1)).toMatchObject({ kind: 'thread' }));
    await waitFor(() => expect(within(cards()[0]).getByText('Tax form question')).toBeInTheDocument());
    fireEvent.click(screen.getByRole('radio', { name: 'All' }));
    await waitFor(() => expect(cards()).toHaveLength(4));
    expect(queries().at(-1)).toMatchObject({ kind: null });
  });

  it('opens a thread in a chat panel and a snip in the editor', async () => {
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Open thread: Stack trace' }));
    fireEvent.click(screen.getByRole('button', { name: 'Open snip: Receipt' }));
    await waitFor(() => expect(callsTo('open_editor')).toEqual([{ snipId: 4 }]));
    expect(callsTo('open_thread')).toEqual([{ threadId: 3 }]);
  });

  it('deletes one item', async () => {
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Delete snip: Receipt' }));
    await waitFor(() => expect(callsTo('delete_history_item')).toEqual([{ kind: 'snip', id: 4 }]));
    await waitFor(() => expect(cards()).toHaveLength(3));
    expect(screen.queryByText('Receipt')).toBeNull();
    expect(callsTo('open_editor')).toHaveLength(0);
  });

  it('pages with limit and offset', async () => {
    mockState.history = Array.from({ length: HISTORY_PAGE * 2 + 5 }, (_, i) => item('snip', i + 1, `Snip ${i + 1}`));
    await open();
    expect(cards()).toHaveLength(HISTORY_PAGE);
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }));
    await waitFor(() => expect(cards()).toHaveLength(HISTORY_PAGE * 2));
    expect(queries().at(-1)).toEqual({ text: '', kind: null, limit: HISTORY_PAGE, offset: HISTORY_PAGE });
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }));
    await waitFor(() => expect(cards()).toHaveLength(HISTORY_PAGE * 2 + 5));
    expect(queries().at(-1)).toMatchObject({ offset: HISTORY_PAGE * 2 });
    // The last page was short, so there is nothing more to ask for.
    expect(screen.queryByRole('button', { name: 'Show more' })).toBeNull();
    expect(new Set(cards().map((c) => c.textContent)).size).toBe(HISTORY_PAGE * 2 + 5);
  });

  it('does not loop or duplicate when a backend ignores the offset', async () => {
    setMockHandler('list_history', () => mockState.history);
    mockState.history = Array.from({ length: HISTORY_PAGE }, (_, i) => item('snip', i + 1, `Snip ${i + 1}`));
    await open();
    fireEvent.click(screen.getByRole('button', { name: 'Show more' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Show more' })).toBeNull());
    expect(cards()).toHaveLength(HISTORY_PAGE);
  });

  it('refreshes when the backend says history changed, keeping what was loaded', async () => {
    await open();
    mockState.history = [item('snip', 9, 'Brand new snip'), ...mockState.history];
    emitMock('snipa://history', null);
    expect(await screen.findByText('Brand new snip')).toBeInTheDocument();
    expect(cards()).toHaveLength(5);
  });

  it('has an empty state and a no results state', async () => {
    mockState.history = [];
    await open();
    expect(screen.getByText('Nothing saved yet')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Clear search' })).toBeNull();

    mockState.history = [item('snip', 2, 'Snip of a chart')];
    emitMock('snipa://history', null);
    await waitFor(() => expect(cards()).toHaveLength(1));
    fireEvent.change(screen.getByRole('searchbox', { name: 'Search history' }), { target: { value: 'zebra' } });
    expect(await screen.findByText('No matches')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
    await waitFor(() => expect(cards()).toHaveLength(1));
    expect(screen.getByRole('searchbox', { name: 'Search history' })).toHaveValue('');
  });

  it('shows the error when history cannot be read', async () => {
    setMockHandler('list_history', () => Promise.reject({ code: 'io', message: 'snipa.db is locked' }));
    openView('view=settings&tab=history');
    render(<SettingsModal />);
    expect(await screen.findByRole('alert')).toHaveTextContent('snipa.db is locked');
    expect(screen.queryByText('Nothing saved yet')).toBeNull();
  });
});
