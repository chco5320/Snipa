import { describe, expect, it } from 'vitest';
import { mockTurn } from '../../../src/lib/mock';
import type { Thread, Turn } from '../../../src/lib/types';
import { createChatStore, overlap } from '../../../src/windows/chat/store';
import { clipTime, groupCards, previewLine, shortAnswer, splitBlocks } from '../../../src/windows/chat/text';

const thread = (turns: Turn[]): Thread => ({
  id: 1, windowId: 1, title: 'Window 1', color: '#9ccbf2', protocol: 'fast-answer', provider: 'gemini', model: 'm', createdAt: 0, updatedAt: 0, turns,
});
const user = (id: number) => mockTurn({ id, role: 'user', kind: 'capture' });
const reply = (id: number, text: string, status: Turn['status'] = 'done') => mockTurn({ id, role: 'assistant', kind: 'answer', text, status });

describe('stream store', () => {
  it('finds how much of the stream a fetch already holds', () => {
    expect(overlap('', 'abc')).toBe(0);
    expect(overlap('Hello wor', 'world')).toBe(3);
    expect(overlap('Hello', 'Hello world')).toBe(5);
    expect(overlap('abc', 'xyz')).toBe(0);
    expect(overlap('The answer is', ' 42')).toBe(0);
  });

  it('accumulates deltas and finalises on end', () => {
    const chat = createChatStore();
    chat.apply({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    expect(chat.store.getState().live[2]).toMatchObject({ text: '', status: 'pending', ended: false });
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'Hel' });
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'lo' });
    chat.flush();
    expect(chat.store.getState().live[2]).toMatchObject({ text: 'Hello', status: 'streaming' });
    chat.apply({ type: 'end', threadId: 1, turnId: 2, status: 'error', error: 'Timed out' });
    expect(chat.store.getState().live[2]).toMatchObject({ text: 'Hello', status: 'error', error: 'Timed out', ended: true });
    // Late deltas after the end are not appended.
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: ' late' });
    chat.flush();
    expect(chat.store.getState().live[2].text).toBe('Hello');
  });

  it('coalesces deltas into one store update per flush', () => {
    const chat = createChatStore();
    chat.apply({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    let updates = 0;
    const off = chat.store.subscribe(() => { updates += 1; });
    for (let i = 0; i < 500; i++) chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'x' });
    expect(updates).toBe(0);
    chat.flush();
    expect(updates).toBe(1);
    expect(chat.store.getState().live[2].text).toHaveLength(500);
    off();
  });

  it('merges a fetch taken mid stream without repeating or losing text', () => {
    const chat = createChatStore();
    // Joined late: the first deltas were never seen here.
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'wor' });
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'ld' });
    const fetch = chat.beginFetch();
    chat.reconcile(thread([user(1), reply(2, 'Hello wor', 'streaming')]), fetch);
    expect(chat.store.getState().live[2].text).toBe('Hello world');
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: '!' });
    chat.flush();
    expect(chat.store.getState().live[2].text).toBe('Hello world!');
  });

  it('seeds a late joined stream from the fetched text', () => {
    const chat = createChatStore();
    chat.reconcile(thread([user(1), reply(2, 'Already here. ', 'streaming')]), chat.beginFetch());
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'More.' });
    chat.flush();
    expect(chat.store.getState().live[2].text).toBe('Already here. More.');
  });

  it('hands over to the fetched row only for a fetch issued after the end', () => {
    const chat = createChatStore();
    chat.apply({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    const early = chat.beginFetch();
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'Final text' });
    chat.apply({ type: 'end', threadId: 1, turnId: 2, status: 'done', error: null });
    // The early fetch was issued before the end: its row may be stale.
    chat.reconcile(thread([user(1), reply(2, 'Fin', 'streaming')]), early);
    expect(chat.store.getState().live[2]).toMatchObject({ text: 'Final text', status: 'done' });
    chat.reconcile(thread([user(1), reply(2, 'Final text')]), chat.beginFetch());
    expect(chat.store.getState().live[2]).toBeUndefined();
  });

  it('drops a turn the thread no longer holds, but not on a fetch older than the turn', () => {
    const chat = createChatStore();
    const stale = chat.beginFetch();
    chat.apply({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'partial' });
    chat.reconcile(thread([user(1)]), stale);
    expect(chat.store.getState().live[2]).toBeDefined();
    chat.apply({ type: 'end', threadId: 1, turnId: 2, status: 'cancelled', error: null });
    chat.reconcile(thread([user(1), reply(3, '', 'pending')]), chat.beginFetch());
    expect(chat.store.getState().live[2]).toBeUndefined();
  });

  it('a retry of the same turn starts from nothing', () => {
    const chat = createChatStore();
    chat.reconcile(thread([user(1), reply(2, 'Old failed text', 'error')]), chat.beginFetch());
    chat.apply({ type: 'start', threadId: 1, turnId: 2, windowId: 1 });
    chat.apply({ type: 'delta', threadId: 1, turnId: 2, text: 'New' });
    chat.flush();
    expect(chat.store.getState().live[2]).toMatchObject({ text: 'New', status: 'streaming' });
  });
});

describe('chat text helpers', () => {
  it('groups turns into capture cards', () => {
    const cards = groupCards([user(1), reply(2, 'a'), reply(3, 'b'), user(4), user(5), reply(6, 'c')]);
    expect(cards.map((c) => [c.key, c.answers.map((a) => a.id)])).toEqual([[1, [2, 3]], [4, []], [5, [6]]]);
    expect(groupCards([reply(9, 'orphan')])[0]).toMatchObject({ key: 9, user: null });
  });

  it('nests snip-linked follow-ups inside the linked capture card', () => {
    const linkedQ = mockTurn({ id: 10, role: 'user', kind: 'text', text: 'Explain line 2', parentTurnId: 1 });
    const linkedA = mockTurn({ id: 11, role: 'assistant', kind: 'answer', text: 'Line 2 assigns x.', parentTurnId: 1 });
    const normalQ = mockTurn({ id: 12, role: 'user', kind: 'text', text: 'General question' });
    const normalA = mockTurn({ id: 13, role: 'assistant', kind: 'answer', text: 'General answer.' });
    const cards = groupCards([user(1), reply(2, 'first'), user(4), reply(5, 'second'), linkedQ, linkedA, normalQ, normalA]);
    expect(cards.map((c) => c.key)).toEqual([1, 4, 12]);
    expect(cards[0].captureIndex).toBe(1);
    expect(cards[1].captureIndex).toBe(2);
    expect(cards[0].replies).toHaveLength(1);
    expect(cards[0].replies[0].user?.id).toBe(10);
    expect(cards[0].replies[0].answers.map((a) => a.id)).toEqual([11]);
    expect(cards[2].replies).toHaveLength(0);
  });

  it('takes the short answer from the first block, three lines at most', () => {
    expect(shortAnswer('One\nTwo\nThree\nFour\n\nLater')).toBe('One\nTwo\nThree');
    expect(shortAnswer('\n\nOnly line  \n\n- why')).toBe('Only line');
    expect(shortAnswer('A\r\nB\r\n\r\nC')).toBe('A\nB');
    expect(shortAnswer('')).toBe('');
  });

  it('makes a plain first line for the preview', () => {
    expect(previewLine('## The **short** answer is `42`\n\nMore')).toBe('The short answer is 42');
    expect(previewLine('\n- [Docs](https://example.com) say *yes*')).toBe('Docs say yes');
    expect(previewLine('```js\ncode\n```')).toBe('code');
    expect(previewLine('2 * 3 * 4 = 24')).toBe('2 * 3 * 4 = 24');
    expect(previewLine('')).toBe('');
  });

  it('splits streaming text into blocks that are whole on their own', () => {
    expect(splitBlocks('One\n\nTwo\nstill two\n\nThree')).toEqual(['One\n', 'Two\nstill two\n', 'Three']);
    // Blank lines inside a fence and between list items do not split.
    expect(splitBlocks('Intro\n\n```py\na = 1\n\nb = 2\n```\n\nAfter')).toEqual(['Intro\n', '```py\na = 1\n\nb = 2\n```\n', 'After']);
    expect(splitBlocks('- a\n\n- b\n\n  nested text\n\nPara')).toEqual(['- a\n\n- b\n\n  nested text\n', 'Para']);
    // An unclosed fence keeps everything after it together.
    expect(splitBlocks('Text\n\n```js\nconst a\n\nconst b')).toEqual(['Text\n', '```js\nconst a\n\nconst b']);
    expect(splitBlocks('')).toEqual([]);
  });

  it('formats positions inside a recording', () => {
    expect(clipTime(0)).toBe('0:00');
    expect(clipTime(1499)).toBe('0:01');
    expect(clipTime(65_000)).toBe('1:05');
  });
});
