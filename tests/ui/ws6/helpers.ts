import { vi } from 'vitest';
import { mockState } from '../../../src/lib/mock';
import type { Snip } from '../../../src/lib/types';
import type { DocState, EditorDoc } from '../../../src/windows/editor/model';
import type { Chrome, EditorRenderer, LoadedImage } from '../../../src/windows/editor/render';

/** Point the current "window" at a view, the way the backend opens `index.html?view=...`. */
export function openView(query: string): void {
  window.history.replaceState({}, '', `/?${query}`);
}

export function seedSnip(id: number, patch: Partial<Snip> = {}): Snip {
  const snip: Snip = { id, path: `media/snips/${id}.png`, width: 400, height: 300, mode: 'rect', savedPath: null, ocrText: null, createdAt: Date.UTC(2026, 11, 4, 14, 32), ...patch };
  mockState.snips.set(id, snip);
  return snip;
}

/** Every call to one mock command, as its argument objects. */
export function callsTo(cmd: string): Array<Record<string, unknown>> {
  return mockState.calls.filter(([name]) => name === cmd).map(([, args]) => args);
}

/** A stand-in for the PNG a real flatten would return. */
export const FAKE_PNG = 'iVBORw0KGgoAAAANSUhEUg==';

/** jsdom has no canvas, so the editor is driven through a renderer that only records what it was asked to paint. */
export function stubRenderer(width = 400, height = 300) {
  const renderer = {
    loadImage: vi.fn(async () => ({ source: null, width, height })),
    drawScene: vi.fn(),
    drawLive: vi.fn(),
    drawChrome: vi.fn(),
    flatten: vi.fn(async (_image: LoadedImage, _doc: EditorDoc) => FAKE_PNG),
  } satisfies EditorRenderer;
  return {
    renderer,
    /** The document state most recently painted. */
    scene: () => renderer.drawScene.mock.calls.at(-1)?.[2] as DocState,
    /** Operation ids hidden in the most recent paint (the eraser's live preview). */
    hidden: () => renderer.drawScene.mock.calls.at(-1)?.[5] as ReadonlySet<number> | undefined,
    chrome: () => renderer.drawChrome.mock.calls.at(-1)?.[1] as Chrome,
    /** The document handed to the most recent flatten. */
    flattened: () => renderer.flatten.mock.calls.at(-1)?.[1] as EditorDoc,
  };
}

/** The `Settings` object of the most recent `set_settings` call. */
export function lastSettings<T = Record<string, never>>(): T {
  const calls = callsTo('set_settings');
  return calls[calls.length - 1]?.settings as T;
}

/** `resetMock` leaves protocols alone, so tests that edit them start from the five built-ins. */
export function seedProtocols(): void {
  const names = ['fast-answer', 'explain', 'extract-table', 'fix-error', 'translate'];
  mockState.protocols = names.map((name) => ({ name, title: name.split('-').map((w) => w[0].toUpperCase() + w.slice(1)).join(' '), builtin: true, modifiedAt: 0 }));
  mockState.protocolText = new Map(mockState.protocols.map((p) => [p.name, `# ${p.title}\n\nAnswer first, in one to three lines.\n`]));
}
