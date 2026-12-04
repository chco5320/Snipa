import { act } from '@testing-library/react';
import { mockState, mockTurn } from '../../../src/lib/mock';
import type { Thread, Turn } from '../../../src/lib/types';

/** Point the jsdom window at one view's URL, as the backend does for each webview window. */
export function openView(query: string): void {
  window.history.replaceState({}, '', `/?${query}`);
}

/** Arguments of every call made to one command, in order. */
export function callsTo(cmd: string): Array<Record<string, unknown>> {
  return mockState.calls.filter(([name]) => name === cmd).map(([, args]) => args);
}

/** Let pending promise callbacks (mock command replies) run and React settle. */
export async function settle(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

export function seedThread(turns: Turn[], patch: Partial<Thread> = {}): Thread {
  const thread: Thread = {
    id: 1, windowId: 1, title: 'Window 1', color: '#9ccbf2', protocol: 'fast-answer', provider: 'gemini',
    model: 'gemini-flash-lite-latest', createdAt: 0, updatedAt: 0, turns, ...patch,
  };
  mockState.threads.set(thread.id, thread);
  return thread;
}

export const PIXEL = 'data:image/png;base64,iVBORw0KGgo=';

export const capture = (id: number, text = '') =>
  mockTurn({ id, role: 'user', kind: 'capture', text, media: [{ path: PIXEL, mime: 'image/png', width: 640, height: 400, tMs: null }] });

export const answer = (id: number, text: string, patch: Partial<Turn> = {}) =>
  mockTurn({ id, role: 'assistant', kind: 'answer', text, model: 'gemini-flash-lite-latest', ...patch });
