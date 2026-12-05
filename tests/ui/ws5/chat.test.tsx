import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it } from 'vitest';
import { emitMock } from '../../../src/lib/ipc';
import { mockState, mockTurn, mockWindow, resetMock, setMockHandler } from '../../../src/lib/mock';
import type { StreamEvent, Turn } from '../../../src/lib/types';
import AgentChatPanel from '../../../src/windows/AgentChatPanel';
import { answer, callsTo, capture, openView, PIXEL, seedThread, settle } from './helpers';

const stream = (ev: StreamEvent) => act(() => emitMock('snipa://stream', ev));
const button = (name: string | RegExp) => screen.getByRole('button', { name });
const composer = () => screen.getByRole('textbox', { name: 'Ask a follow up' }) as HTMLTextAreaElement;

/** Open the panel of live Window 1. */
async function openLive(turns: Turn[], windowPatch: Parameters<typeof mockWindow>[1] = {}) {
  openView('view=chat&id=1&label=chat-1');
  mockState.windows = [mockWindow(1, windowPatch)];
  seedThread(turns);
  const view = render(<AgentChatPanel />);
  await screen.findByRole('heading', { name: 'Window 1' });
  await settle();
  return view;
}

/** Open the panel of saved thread 7 (no live Window). */
async function openSaved(turns: Turn[]) {
  openView('view=chat&thread=7&label=chat-t7');
  seedThread(turns.map((t) => ({ ...t, threadId: 7 })), { id: 7, windowId: null, title: 'Stack trace from Tuesday' });
  const view = render(<AgentChatPanel />);
  await screen.findByRole('heading', { name: 'Stack trace from Tuesday' });
  await settle();
  return view;
}

const LONG = ['**42** is the answer.', 'It follows from line two.', 'And from line three.', 'A fourth line that is not part of the summary.', '', 'A later paragraph.', '', '```js', 'const a = 1;', 'console.log(a);', '```', '', 'Read the [docs](https://example.com/guide).'].join('\n');

beforeEach(() => {
  resetMock();
});

describe('Chat thread', () => {
  it('renders capture cards with thumbnail, typed context and Markdown answer', async () => {
    const { container } = await openLive([
      capture(1, 'Why does this fail?'),
      answer(2, 'It fails because of **types**.\n\n| A | B |\n| - | - |\n| 1 | 2 |'),
      mockTurn({ id: 3, role: 'user', kind: 'text', text: 'And the fix?' }),
      answer(4, 'Convert the id once.'),
    ]);
    const cards = container.querySelectorAll('article.card');
    expect(cards).toHaveLength(2);
    const first = within(cards[0] as HTMLElement);
    expect(first.getByText('Why does this fail?')).toBeInTheDocument();
    expect(first.getByRole('button', { name: 'Enlarge capture' }).querySelector('img')).toHaveAttribute('src', PIXEL);
    expect(first.getByText('types').tagName).toBe('STRONG');
    expect(first.getByRole('table')).toBeInTheDocument();
    expect(first.getByText('gemini-flash-lite-latest')).toBeInTheDocument();
    expect(within(cards[1] as HTMLElement).getByText('And the fix?')).toBeInTheDocument();
    expect(within(cards[1] as HTMLElement).getByText('Convert the id once.')).toBeInTheDocument();
    expect(callsTo('get_thread')).toContainEqual({ threadId: 1 });
  });

  it('enlarges a capture inside the panel', async () => {
    await openLive([capture(1), answer(2, 'Done.')]);
    fireEvent.click(button('Enlarge capture'));
    const lightbox = screen.getByRole('dialog', { name: 'Capture' });
    expect(within(lightbox).getByRole('img')).toHaveAttribute('src', PIXEL);
    fireEvent.click(button('Close capture'));
    expect(screen.queryByRole('dialog', { name: 'Capture' })).toBeNull();
  });

  it('shows a recording as storyboard frames with timestamps and its clip', async () => {
    const frames = [0, 1500, 65_000].map((tMs) => ({ path: PIXEL, mime: 'image/png', width: 640, height: 400, tMs }));
    const { container } = await openLive([
      mockTurn({ id: 1, role: 'user', kind: 'recording', media: frames, clipPath: 'media/clips/one.mp4' }),
      answer(2, 'The dialog opens, then closes.'),
    ]);
    const board = screen.getByRole('list', { name: 'Storyboard' });
    expect(within(board).getAllByRole('listitem').map((li) => li.textContent)).toEqual(['0:00', '0:02', '1:05']);
    expect(container.querySelector('video')).toHaveAttribute('src', '/media/clips/one.mp4');
  });

  it('tells the user how to capture when the Window has none yet', async () => {
    await openLive([]);
    expect(screen.getByText(/press the camera on Window 1 \(Ctrl\+Alt\+1\) to capture\./i)).toBeInTheDocument();
  });

  it('marks the Window read on open', async () => {
    await openLive([capture(1), answer(2, 'Done.')]);
    expect(callsTo('mark_read')).toContainEqual({ windowId: 1 });
  });

  it('follows the Window to its new thread', async () => {
    await openLive([capture(1), answer(2, 'Old thread answer.')]);
    mockState.threads.set(2, { ...mockState.threads.get(1)!, id: 2, turns: [] });
    act(() => emitMock('snipa://windows', [mockWindow(1, { threadId: 2 })]));
    await waitFor(() => expect(screen.queryByText('Old thread answer.')).toBeNull());
    expect(callsTo('get_thread')).toContainEqual({ threadId: 2 });
  });
});

describe('Eye toggle', () => {
  it('hides and shows the answer of its card only', async () => {
    await openLive([capture(1), answer(2, 'First answer.'), capture(3), answer(4, 'Second answer.')]);
    const [firstEye] = screen.getAllByRole('button', { name: 'Hide answer' });
    fireEvent.click(firstEye);
    expect(screen.queryByText('First answer.')).toBeNull();
    expect(screen.getByText('Answer hidden')).toBeInTheDocument();
    expect(screen.getByText('Second answer.')).toBeInTheDocument();
    fireEvent.click(button('Show answer'));
    expect(screen.getByText('First answer.')).toBeInTheDocument();
  });

  it('starts answers hidden when the setting is on', async () => {
    mockState.settings.chat.startAnswersHidden = true;
    await openLive([capture(1), answer(2, 'First answer.'), capture(3), answer(4, 'Second answer.')]);
    expect(screen.queryByText('First answer.')).toBeNull();
    expect(screen.queryByText('Second answer.')).toBeNull();
    expect(screen.getAllByText('Answer hidden')).toHaveLength(2);
    fireEvent.click(screen.getAllByRole('button', { name: 'Show answer' })[1]);
    expect(screen.getByText('Second answer.')).toBeInTheDocument();
    expect(screen.queryByText('First answer.')).toBeNull();
  });

  it('applies the setting to new cards and leaves existing cards alone', async () => {
    await openLive([capture(1), answer(2, 'First answer.')]);
    act(() => emitMock('snipa://settings', { ...mockState.settings, chat: { ...mockState.settings.chat, startAnswersHidden: true } }));
    expect(screen.getByText('First answer.')).toBeInTheDocument();
    seedThread([capture(1), answer(2, 'First answer.'), capture(3), answer(4, 'Second answer.')]);
    act(() => emitMock('snipa://thread', { threadId: 1, windowId: 1 }));
    await screen.findByText('Answer hidden');
    expect(screen.getByText('First answer.')).toBeInTheDocument();
    expect(screen.queryByText('Second answer.')).toBeNull();
  });
});

describe('Streaming', () => {
  it('appends deltas to the right turn and finalises on end', async () => {
    await openLive([capture(1), answer(2, '', { status: 'pending' })]);
    stream({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    expect(button('Stop')).toBeInTheDocument();
    expect(screen.getAllByRole('status', { name: 'Generating' }).length).toBeGreaterThan(0);

    stream({ type: 'delta', threadId: 1, turnId: 2, text: 'Hello ' });
    stream({ type: 'delta', threadId: 1, turnId: 2, text: 'wor' });
    stream({ type: 'delta', threadId: 1, turnId: 2, text: 'ld' });
    // A delta for some other thread is not ours.
    stream({ type: 'delta', threadId: 99, turnId: 2, text: ' INTRUDER' });
    expect(await screen.findByText('Hello world')).toBeInTheDocument();
    expect(document.querySelector('.md--streaming')).not.toBeNull();
    expect(screen.queryByRole('button', { name: 'Copy answer' })).toBeNull();

    const fetchesBefore = callsTo('get_thread').length;
    seedThread([capture(1), answer(2, 'Hello world, finished.')]);
    stream({ type: 'end', threadId: 1, turnId: 2, status: 'done', error: null });
    expect(await screen.findByText('Hello world, finished.')).toBeInTheDocument();
    expect(callsTo('get_thread').length).toBeGreaterThan(fetchesBefore);
    expect(document.querySelector('.md--streaming')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();
    expect(button('Send')).toBeInTheDocument();
    expect(button('Copy answer')).toBeInTheDocument();
  });

  it('keeps the streamed text when the thread cannot be fetched after end', async () => {
    await openLive([capture(1), answer(2, '', { status: 'pending' })]);
    stream({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    stream({ type: 'delta', threadId: 1, turnId: 2, text: 'Kept text' });
    setMockHandler('get_thread', () => Promise.reject({ code: 'io', message: 'Database is busy' }));
    stream({ type: 'end', threadId: 1, turnId: 2, status: 'done', error: null });
    expect(await screen.findByText('Kept text')).toBeInTheDocument();
    await settle();
    expect(screen.queryByRole('button', { name: 'Stop' })).toBeNull();
  });

  it('joins a stream part way through without repeating fetched text', async () => {
    await openLive([capture(1), answer(2, 'Already written. ', { status: 'streaming' })]);
    expect(screen.getByText('Already written.')).toBeInTheDocument();
    expect(button('Stop')).toBeInTheDocument();
    stream({ type: 'delta', threadId: 1, turnId: 2, text: 'And more.' });
    expect(await screen.findByText('Already written. And more.')).toBeInTheDocument();
  });

  it('renders a long streamed answer block by block', async () => {
    await openLive([capture(1), answer(2, '', { status: 'pending' })]);
    stream({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    for (const piece of ['# Title\n\nFirst para', 'graph.\n\n```js\nconst a', ' = 1;\n\nconst b = 2;\n```\n\n- one\n', '- two\n\nLast.']) {
      stream({ type: 'delta', threadId: 1, turnId: 2, text: piece });
    }
    expect(await screen.findByText('Last.')).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Title' })).toBeInTheDocument();
    expect(screen.getByText('First paragraph.')).toBeInTheDocument();
    // The blank line inside the fence did not split the code block.
    expect(document.querySelectorAll('.md-code')).toHaveLength(1);
    expect(document.querySelector('.md-code pre')!.textContent).toBe('const a = 1;\n\nconst b = 2;\n');
    expect(screen.getAllByRole('listitem').map((li) => li.textContent)).toEqual(['one', 'two']);
  });

  it('drops stream state for a turn the thread no longer holds', async () => {
    await openLive([capture(1), answer(2, '', { status: 'pending' })]);
    stream({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    stream({ type: 'delta', threadId: 1, turnId: 2, text: 'Off target partial' });
    expect(await screen.findByText('Off target partial')).toBeInTheDocument();

    // Quick-Context re-send: the cancelled answer turn is deleted and a new one takes its place.
    seedThread([capture(1, 'only the red line'), answer(3, '', { status: 'pending' })]);
    stream({ type: 'end', threadId: 1, turnId: 2, status: 'cancelled', error: null });
    act(() => emitMock('snipa://thread', { threadId: 1, windowId: 1 }));
    await waitFor(() => expect(screen.queryByText('Off target partial')).toBeNull());
    expect(screen.queryByText('Stopped')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
    expect(screen.getByText('only the red line')).toBeInTheDocument();

    stream({ type: 'start', threadId: 1, turnId: 3, windowId: 1 });
    stream({ type: 'delta', threadId: 1, turnId: 3, text: 'On target answer' });
    expect(await screen.findByText('On target answer')).toBeInTheDocument();
  });

  it('Stop calls stopGeneration for the thread', async () => {
    await openLive([capture(1), answer(2, 'Partial', { status: 'streaming' })]);
    fireEvent.click(button('Stop'));
    expect(callsTo('stop_generation')).toEqual([{ threadId: 1 }]);
  });

  it('shows error and cancelled answers with Retry', async () => {
    await openLive([
      capture(1), answer(2, '', { status: 'error', error: 'The provider returned 429' }),
      capture(3), answer(4, 'Half an ans', { status: 'cancelled' }),
    ]);
    expect(screen.getByRole('alert')).toHaveTextContent('The provider returned 429');
    expect(screen.getByText('Stopped')).toBeInTheDocument();
    expect(screen.getByText('Half an ans')).toBeInTheDocument();
    const retries = screen.getAllByRole('button', { name: 'Retry' });
    fireEvent.click(retries[0]);
    fireEvent.click(retries[1]);
    expect(callsTo('retry_turn')).toEqual([{ turnId: 2 }, { turnId: 4 }]);
  });

  it('shows the stream error state as soon as end arrives', async () => {
    await openLive([capture(1), answer(2, '', { status: 'pending' })]);
    setMockHandler('get_thread', () => new Promise(() => {}));
    stream({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    stream({ type: 'end', threadId: 1, turnId: 2, status: 'error', error: 'No API key' });
    expect(await screen.findByRole('alert')).toHaveTextContent('No API key');
    fireEvent.click(button('Retry'));
    expect(callsTo('retry_turn')).toEqual([{ turnId: 2 }]);
  });

  it('shows Jump to latest once the user scrolls up, and follows again after it', async () => {
    await openLive([capture(1), answer(2, 'Text')]);
    const scroller = document.querySelector<HTMLElement>('.chat-thread')!;
    Object.defineProperty(scroller, 'scrollHeight', { configurable: true, value: 2000 });
    Object.defineProperty(scroller, 'clientHeight', { configurable: true, value: 500 });
    scroller.scrollTop = 300;
    fireEvent.scroll(scroller);
    fireEvent.click(button('Jump to latest'));
    expect(scroller.scrollTop).toBe(2000);
    expect(screen.queryByRole('button', { name: 'Jump to latest' })).toBeNull();
    scroller.scrollTop = 1480;
    fireEvent.scroll(scroller);
    expect(screen.queryByRole('button', { name: 'Jump to latest' })).toBeNull();
  });
});

describe('Answer text', () => {
  it('copies a code block, the short answer and the full answer', async () => {
    await openLive([capture(1), answer(2, LONG)]);
    fireEvent.click(button('Copy code'));
    fireEvent.click(button('Copy short answer'));
    fireEvent.click(button('Copy answer'));
    await settle();
    expect(callsTo('copy_text')).toEqual([
      { text: 'const a = 1;\nconsole.log(a);' },
      { text: '**42** is the answer.\nIt follows from line two.\nAnd from line three.' },
      { text: LONG },
    ]);
    expect(screen.getAllByRole('button', { name: 'Copied' }).length).toBe(3);
  });

  it('highlights fenced code and labels its language', async () => {
    await openLive([capture(1), answer(2, LONG)]);
    const block = document.querySelector('.md-code')!;
    expect(block.querySelector('.md-code__lang')).toHaveTextContent('js');
    expect(block.querySelector('.hljs-keyword')).toHaveTextContent('const');
  });

  it('opens links through the backend and never navigates the webview', async () => {
    await openLive([capture(1), answer(2, LONG + '\n\n[local](file:///C:/secret.txt) ![chart](https://example.com/chart.png)')]);
    const before = window.location.href;
    const link = screen.getByRole('link', { name: 'docs' });
    expect(fireEvent.click(link)).toBe(false);
    expect(callsTo('open_url')).toEqual([{ url: 'https://example.com/guide' }]);
    // Only http(s) leaves the app, and an image is offered as a link instead of being fetched.
    fireEvent.click(screen.getByText('local'));
    expect(callsTo('open_url')).toHaveLength(1);
    expect(document.querySelector('.md img')).toBeNull();
    fireEvent.click(screen.getByRole('link', { name: 'chart' }));
    expect(callsTo('open_url').at(-1)).toEqual({ url: 'https://example.com/chart.png' });
    expect(window.location.href).toBe(before);
  });

  it('does not render raw HTML from an answer', async () => {
    await openLive([capture(1), answer(2, 'Safe text <b>bold</b> <img src="x" onerror="alert(1)"> <script>alert(2)</script>')]);
    const md = document.querySelector('.md')!;
    expect(md.querySelector('b, img, script')).toBeNull();
    expect(md.textContent).toContain('Safe text');
  });
});

describe('Composer', () => {
  it('does not take focus on open and is disabled while empty', async () => {
    await openLive([capture(1), answer(2, 'Done.')]);
    expect(composer()).not.toHaveFocus();
    expect(button('Send')).toBeDisabled();
    fireEvent.keyDown(composer(), { key: 'Enter' });
    expect(callsTo('send_followup')).toHaveLength(0);
  });

  it('Shift+Enter adds a line and Enter sends', async () => {
    const user = userEvent.setup();
    await openLive([capture(1), answer(2, 'Done.')]);
    await user.click(composer());
    await user.keyboard('first line{Shift>}{Enter}{/Shift}second line');
    expect(composer()).toHaveValue('first line\nsecond line');
    expect(callsTo('send_followup')).toHaveLength(0);
    expect(button('Send')).toBeEnabled();
    await user.keyboard('{Enter}');
    expect(callsTo('send_followup')).toEqual([{ threadId: 1, text: 'first line\nsecond line', model: undefined, parentTurnId: null, attachments: undefined }]);
    await waitFor(() => expect(composer()).toHaveValue(''));
  });

  it('the Send button sends', async () => {
    const user = userEvent.setup();
    await openLive([capture(1), answer(2, 'Done.')]);
    await user.type(composer(), 'and then?');
    await user.click(button('Send'));
    expect(callsTo('send_followup')).toEqual([{ threadId: 1, text: 'and then?', model: undefined, parentTurnId: null, attachments: undefined }]);
  });

  it('gives the text back and says why when the send is refused', async () => {
    const user = userEvent.setup();
    await openLive([capture(1), answer(2, 'Done.')]);
    setMockHandler('send_followup', () => Promise.reject({ code: 'no_api_key', message: 'Add an API key in Settings' }));
    await user.type(composer(), 'and then?{Enter}');
    expect(await screen.findByText('Add an API key in Settings')).toBeInTheDocument();
    expect(composer()).toHaveValue('and then?');
  });
});

describe('Esc ladder', () => {
  it('stops a running generation first, then clears text, then closes the Window', async () => {
    const user = userEvent.setup();
    await openLive([capture(1), answer(2, 'Partial', { status: 'streaming' })]);
    await user.type(composer(), 'draft');
    await user.keyboard('{Escape}');
    expect(callsTo('stop_generation')).toEqual([{ threadId: 1 }]);
    expect(composer()).toHaveValue('draft');
    expect(callsTo('close_window')).toHaveLength(0);

    seedThread([capture(1), answer(2, 'Partial', { status: 'cancelled' })]);
    stream({ type: 'end', threadId: 1, turnId: 2, status: 'cancelled', error: null });
    await screen.findByText('Stopped');
    await user.keyboard('{Escape}');
    expect(composer()).toHaveValue('');
    expect(callsTo('stop_generation')).toHaveLength(1);
    expect(callsTo('close_window')).toHaveLength(0);

    await user.keyboard('{Escape}');
    expect(callsTo('close_window')).toEqual([{ id: 1 }]);
    expect(callsTo('close_panel')).toHaveLength(0);
  });

  it('closes an open menu before anything else', async () => {
    await openLive([capture(1), answer(2, 'Done.')]);
    fireEvent.click(button('Panel size'));
    expect(screen.getByRole('menu', { name: 'Panel size' })).toBeInTheDocument();
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByRole('menu')).toBeNull();
    expect(callsTo('close_window')).toHaveLength(0);
  });

  it('closes only the panel for a saved thread', async () => {
    await openSaved([capture(1), answer(2, 'Done.')]);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(callsTo('close_panel')).toEqual([{ label: 'chat-t7' }]);
    expect(callsTo('close_window')).toHaveLength(0);
  });
});

describe('Header', () => {
  it('runs the panel actions', async () => {
    await openLive([capture(1), answer(2, 'Done.')]);
    fireEvent.click(button('Capture again'));
    fireEvent.click(button('New thread'));
    fireEvent.click(button('Close panel'));
    // Last: the mock echoes the collapse, which swaps the panel for its tab.
    fireEvent.click(button('Collapse panel'));
    expect(callsTo('capture_window')).toEqual([{ id: 1 }]);
    expect(callsTo('new_thread')).toEqual([{ windowId: 1 }]);
    expect(callsTo('set_panel_collapsed')).toEqual([{ label: 'chat-1', collapsed: true }]);
    expect(callsTo('close_panel')).toEqual([{ label: 'chat-1' }]);
  });

  it('size presets call setPanelSize, and a menu closes on its own button', async () => {
    await openLive([capture(1), answer(2, 'Done.')]);
    fireEvent.click(button('Panel size'));
    const menu = screen.getByRole('menu', { name: 'Panel size' });
    expect(within(menu).getAllByRole('menuitemradio').map((i) => i.textContent)).toEqual(['Tiny', 'Mid', 'Full']);
    expect(within(menu).getByRole('menuitemradio', { name: 'Mid' })).toHaveAttribute('aria-checked', 'true');
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: 'Full' }));
    expect(callsTo('set_panel_size')).toEqual([{ label: 'chat-1', size: 'full' }]);
    expect(screen.queryByRole('menu')).toBeNull();

    fireEvent.click(button('Panel size'));
    expect(screen.getByRole('menu')).toBeInTheDocument();
    fireEvent.click(button('Panel size'));
    expect(screen.queryByRole('menu')).toBeNull();
  });

  it('dragging a window edge switches the panel to the free size', async () => {
    await openLive([capture(1), answer(2, 'Done.')]);
    fireEvent.pointerDown(document.querySelector('[data-resize="West"]')!, { button: 0 });
    expect(callsTo('set_panel_size')).toEqual([{ label: 'chat-1', size: 'free' }]);
  });

  it('the model picker patches the live Window', async () => {
    const user = userEvent.setup();
    await openLive([capture(1), answer(2, 'Done.')]);
    fireEvent.click(button('Choose model'));
    const gemini = await screen.findByRole('group', { name: 'Google Gemini' });
    expect(within(gemini).getByRole('menuitemradio', { name: /gemini-flash-lite-latest/ })).toHaveAttribute('aria-checked', 'true');

    // A provider that is not ready is listed, disabled, with its note.
    const claude = screen.getByRole('group', { name: 'Anthropic Claude' });
    expect(claude).toHaveTextContent('Add an API key');
    within(claude).getAllByRole('menuitemradio').forEach((item) => expect(item).toBeDisabled());

    fireEvent.click(within(gemini).getByRole('menuitemradio', { name: /gemini-flash-latest/ }));
    expect(callsTo('patch_window')).toEqual([{ id: 1, patch: { color: null, protocol: null, provider: 'gemini', model: 'gemini-flash-latest', sendTo: null, saveDir: null } }]);
    expect(screen.queryByRole('dialog', { name: 'Model' })).toBeNull();

    fireEvent.click(button('Choose model'));
    await user.type(await screen.findByLabelText('Custom model id'), 'gemini-experimental{Enter}');
    expect(callsTo('patch_window').at(-1)).toEqual({ id: 1, patch: { color: null, protocol: null, provider: 'gemini', model: 'gemini-experimental', sendTo: null, saveDir: null } });
  });

  it('shows the slower start note on the CLI bridge', async () => {
    mockState.providers = mockState.providers.map((p) => (p.id === 'cli_bridge' ? { ...p, ready: true, note: null } : p));
    mockState.settings.providers.cliBridge = { enabled: true, tool: 'claude', model: '' };
    await openLive([capture(1), answer(2, 'Done.')]);
    fireEvent.click(button('Choose model'));
    const cli = await screen.findByRole('group', { name: 'CLI bridge' });
    expect(cli).toHaveTextContent('Slower to start than an API key');
    fireEvent.click(within(cli).getByRole('menuitemradio', { name: 'CLI default' }));
    expect(callsTo('patch_window').at(-1)).toMatchObject({ id: 1, patch: { provider: 'cli_bridge', model: '' } });
  });

  it('for a saved thread the picked model rides on the next follow up', async () => {
    const user = userEvent.setup();
    await openSaved([capture(1), answer(2, 'Done.')]);
    expect(screen.queryByRole('button', { name: 'Capture again' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'New thread' })).toBeNull();
    fireEvent.click(button('Choose model'));
    fireEvent.click(await screen.findByRole('menuitemradio', { name: /gemini-flash-latest/ }));
    expect(callsTo('patch_window')).toHaveLength(0);
    await user.type(composer(), 'go deeper{Enter}');
    expect(callsTo('send_followup')).toEqual([{ threadId: 7, text: 'go deeper', model: { provider: 'gemini', model: 'gemini-flash-latest' }, parentTurnId: null, attachments: undefined }]);
  });

  it('the protocol picker patches the live Window and follows protocol changes', async () => {
    await openLive([capture(1), answer(2, 'Done.')]);
    fireEvent.click(button('Choose protocol'));
    const menu = screen.getByRole('menu', { name: 'Protocol' });
    expect(await within(menu).findByRole('menuitemradio', { name: 'Fast Answer' })).toHaveAttribute('aria-checked', 'true');
    act(() => emitMock('snipa://protocols', [...mockState.protocols, { name: 'my-notes', title: 'My notes', builtin: false, modifiedAt: 1 }]));
    expect(within(menu).getByRole('menuitemradio', { name: 'My notes' })).toBeInTheDocument();
    fireEvent.click(within(menu).getByRole('menuitemradio', { name: 'Explain' }));
    expect(callsTo('patch_window')).toEqual([{ id: 1, patch: { color: null, protocol: 'explain', provider: null, model: null, sendTo: null, saveDir: null } }]);
  });

  it('the send menu copies, sends and exports the latest answer', async () => {
    await openLive([capture(1), answer(2, 'First.'), capture(3), answer(4, 'Latest answer.')]);
    const choose = (name: string) => {
      fireEvent.click(button('Send or export'));
      fireEvent.click(screen.getByRole('menuitem', { name }));
    };
    choose('Copy answer');
    choose('Send to clipboard');
    choose('Send to file');
    choose('Send to Obsidian');
    choose('Send to webhook');
    choose('Export thread');
    expect(callsTo('copy_text')).toEqual([{ text: 'Latest answer.' }]);
    expect(callsTo('send_to')).toEqual(['clipboard', 'file', 'obsidian', 'webhook'].map((target) => ({ turnId: 4, target })));
    expect(callsTo('export_thread')).toEqual([{ threadId: 1 }]);
    expect(await screen.findByText(/^Exported to /)).toBeInTheDocument();
  });

  it('applies the panel opacity setting to the surface', async () => {
    mockState.settings.chat.panelOpacity = 0.6;
    await openLive([capture(1), answer(2, 'Done.')]);
    expect(document.querySelector<HTMLElement>('.chat')!.style.getPropertyValue('--panel-alpha')).toBe('0.6');
  });

  it('shows Folder Actions disabled first when no folder is assigned', async () => {
    await openLive([capture(1)], { saveDir: null });
    fireEvent.click(button('Set capture folder'));
    const items = screen.getAllByRole('menuitem');
    expect(items.length).toBeGreaterThanOrEqual(2);
    expect(items[0].textContent).toContain('Folder Actions');
    expect(items[0].textContent).toContain('Choose a folder first');
    expect((items[0] as HTMLButtonElement).disabled).toBe(true);
    expect(items[1].textContent).toContain('Choose folder');
  });

  it('orders Folder menu items and opens Settings on Folders when saveDir is set', async () => {
    const saveDir = 'C:\\Users\\you\\Documents\\Receipts';
    await openLive([capture(1)], { saveDir });
    fireEvent.click(button(/^Capture folder:/));
    const items = screen.getAllByRole('menuitem');
    expect(items.map((el) => el.textContent?.trim())).toEqual([
      'Folder Actions',
      'Change folder…',
      'Open in Explorer',
      'Clear folder',
    ]);
    expect((items[0] as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(items[0]);
    expect(callsTo('open_settings')).toEqual([{ tab: 'folders', folder: saveDir }]);
  });
});

describe('Tiny and collapsed', () => {
  const turns = () => [capture(1), answer(2, '## The **short** answer is `42`\n\nMore detail below.')];

  it('tiny shows status and the first line of the latest answer, and expands', async () => {
    mockState.panels.set('chat-1', { label: 'chat-1', size: 'tiny', collapsed: false });
    openView('view=chat&id=1&label=chat-1');
    mockState.windows = [mockWindow(1)];
    seedThread(turns());
    render(<AgentChatPanel />);
    expect(await screen.findByText('The short answer is 42')).toBeInTheDocument();
    expect(screen.getByText('Ready')).toBeInTheDocument();
    expect(screen.queryByRole('textbox')).toBeNull();
    fireEvent.click(button('Expand panel'));
    expect(callsTo('set_panel_size')).toEqual([{ label: 'chat-1', size: 'mid' }]);
    // The mock echoes the new state as `snipa://panel`.
    expect(await screen.findByRole('textbox', { name: 'Ask a follow up' })).toBeInTheDocument();
  });

  it('tiny follows the stream', async () => {
    mockState.panels.set('chat-1', { label: 'chat-1', size: 'tiny', collapsed: false });
    openView('view=chat&id=1&label=chat-1');
    mockState.windows = [mockWindow(1)];
    seedThread([capture(1), answer(2, '', { status: 'pending' })]);
    render(<AgentChatPanel />);
    expect(await screen.findByText('Generating')).toBeInTheDocument();
    stream({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    stream({ type: 'delta', threadId: 1, turnId: 2, text: 'Streaming first line\nsecond' });
    expect(await screen.findByText('Streaming first line')).toBeInTheDocument();
  });

  it('collapsed is a slim tab that expands on click', async () => {
    await openLive(turns());
    act(() => emitMock('snipa://panel', { label: 'chat-2', size: 'tiny', collapsed: true }));
    expect(composer()).toBeInTheDocument();
    act(() => emitMock('snipa://panel', { label: 'chat-1', size: 'mid', collapsed: true }));
    const tab = button('Expand Window 1');
    expect(tab).toHaveTextContent('Ready');
    expect(tab).toHaveTextContent('The short answer is 42');
    expect(screen.queryByRole('textbox')).toBeNull();
    fireEvent.click(tab);
    expect(callsTo('set_panel_collapsed')).toEqual([{ label: 'chat-1', collapsed: false }]);
    expect(await screen.findByRole('textbox', { name: 'Ask a follow up' })).toBeInTheDocument();
  });

  it('reads the panel state on open', async () => {
    mockState.panels.set('chat-1', { label: 'chat-1', size: 'full', collapsed: true });
    openView('view=chat&id=1&label=chat-1');
    mockState.windows = [mockWindow(1, { status: 'recording' })];
    seedThread(turns());
    render(<AgentChatPanel />);
    expect(await screen.findByRole('button', { name: 'Expand Window 1' })).toHaveTextContent('Recording');
    expect(callsTo('get_panel_state')).toContainEqual({ label: 'chat-1' });
  });
});
