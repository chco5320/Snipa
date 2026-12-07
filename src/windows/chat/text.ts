/** Pure helpers for the chat panel: thread grouping and the text shapes the panel copies or previews. */
import type { Turn } from '../../lib/types';
import { latexExpressionToText, stripMathForPreview } from './math';

/** One capture card: a user turn (capture, recording or typed follow-up), its answers,
 *  and any snip-linked follow-up exchanges nested underneath it. */
export interface Card {
  /** Stable key: the user turn id, or the first answer id for an answer with no user turn. */
  key: number;
  user: Turn | null;
  answers: Turn[];
  /** 1-based capture number for capture/recording cards (used to label linked follow-ups). */
  captureIndex?: number;
  /** Follow-up cards explicitly linked to this capture card via `parentTurnId`. */
  replies: Card[];
}

export function groupCards(turns: Turn[]): Card[] {
  const cards: Card[] = [];
  const byId = new Map<number, Card>();
  let capIndex = 0;

  for (const turn of turns) {
    const parent = turn.parentTurnId != null ? byId.get(turn.parentTurnId) : undefined;
    if (parent) {
      if (turn.role === 'user') {
        parent.replies.push({ key: turn.id, user: turn, answers: [], replies: [] });
      } else if (parent.replies.length) {
        parent.replies[parent.replies.length - 1].answers.push(turn);
      } else {
        parent.replies.push({ key: turn.id, user: null, answers: [turn], replies: [] });
      }
      continue;
    }
    if (turn.role === 'user') {
      const isCapture = turn.kind === 'capture' || turn.kind === 'recording';
      const card: Card = {
        key: turn.id,
        user: turn,
        answers: [],
        captureIndex: isCapture ? ++capIndex : undefined,
        replies: [],
      };
      cards.push(card);
      byId.set(turn.id, card);
    } else if (cards.length) {
      cards[cards.length - 1].answers.push(turn);
    } else {
      cards.push({ key: turn.id, user: null, answers: [turn], replies: [] });
    }
  }
  return cards;
}

/**
 * The short answer (PRD §7.2): the first block of the answer, at most its first three lines.
 * The Markdown is kept as written.
 */
export function shortAnswer(markdown: string): string {
  const lines = markdown.replace(/\r\n?/g, '\n').split('\n');
  let start = 0;
  while (start < lines.length && lines[start].trim() === '') start++;
  const block: string[] = [];
  for (let i = start; i < lines.length && block.length < 3; i++) {
    if (lines[i].trim() === '') break;
    block.push(lines[i].trimEnd());
  }
  return block.join('\n');
}

/** The first line of an answer as plain words, for the tiny pill and the collapsed tab. */
export function previewLine(markdown: string): string {
  const lines = markdown.split('\n');
  let inMathBlock = false;
  let first = '';
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed === '' || /^\s*(```|~~~)/.test(line)) continue;
    if (trimmed === '$$' || trimmed === '\\[') {
      inMathBlock = true;
      continue;
    }
    first = line;
    break;
  }
  if (!first) return '';
  if (inMathBlock) return latexExpressionToText(first);
  const stripped = first
    .replace(/^\s{0,3}(#{1,6}\s+|>\s?|[-*+]\s+|\d+[.)]\s+)/, '')
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1');
  return stripMathForPreview(stripped)
    .replace(/(\*\*|__|~~|`)/g, '')
    .replace(/(^|\s)[*_](\S[^*_]*?)[*_](?=\s|[.,;:!?]|$)/g, '$1$2')
    .trim();
}

const LIST_ITEM = /^(?:[-*+]|\d+[.)])\s/;
const FENCE = /^\s{0,3}(`{3,}|~{3,})/;

/**
 * Cut a streaming answer into top level blocks so only the last one is parsed again when a
 * token arrives. Cuts happen at blank lines outside code and display-math fences, never inside
 * a list, so each piece is valid Markdown on its own.
 */
export function splitBlocks(markdown: string): string[] {
  const lines = markdown.split('\n');
  const blocks: string[] = [];
  let current: string[] = [];
  let fence: string | null = null;
  let mathFence: '$$' | '\\[' | null = null;
  let blank = false;
  let inList = false;

  for (const line of lines) {
    const fenceMatch = FENCE.exec(line);
    if (fence) {
      current.push(line);
      if (fenceMatch && fenceMatch[1][0] === fence[0] && fenceMatch[1].length >= fence.length && line.trim() === fenceMatch[1]) fence = null;
      continue;
    }
    const trimmed = line.trim();
    if (mathFence) {
      current.push(line);
      if (trimmed === (mathFence === '$$' ? '$$' : '\\]')) mathFence = null;
      continue;
    }
    if (trimmed === '') {
      current.push(line);
      blank = current.some((l) => l.trim() !== '');
      continue;
    }
    const flush = blank && !/^\s/.test(line) && !(inList && LIST_ITEM.test(line));
    if (flush) {
      blocks.push(current.join('\n'));
      current = [];
      inList = false;
    }
    if (current.every((l) => l.trim() === '')) inList = LIST_ITEM.test(line);
    blank = false;
    current.push(line);
    if (fenceMatch) fence = fenceMatch[1];
    else if (trimmed === '$$') mathFence = '$$';
    else if (trimmed === '\\[') mathFence = '\\[';
  }
  if (current.some((l) => l.trim() !== '')) blocks.push(current.join('\n'));
  return blocks;
}

/** Clock time for a turn, in the user's locale. */
export function clockTime(ms: number): string {
  return new Date(ms).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
}

/** `m:ss` position inside a recording. */
export function clipTime(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, '0')}`;
}
