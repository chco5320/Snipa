/** One capture card: what the user sent (capture, recording or typed follow-up) and the answer to it,
 *  plus any snip-linked follow-ups nested in a collapsible dropdown underneath. */
import { memo, useEffect, useState } from 'react';
import { useStore } from 'zustand';
import { ChevronDown, ChevronRight, Eye, EyeOff, FolderOpen, Link2, RotateCcw, Square, TextQuote, Trash2 } from 'lucide-react';
import { mediaUrl } from '../../lib/ipc';
import type { MediaRef, Turn, TurnStatus } from '../../lib/types';
import { Button, IconButton, Spinner } from '../../ui/kit';
import { CopyButton, Markdown } from './Markdown';
import type { ChatStore } from './store';
import { type Card, clipTime, clockTime, shortAnswer } from './text';

const isOpen = (status: TurnStatus) => status === 'pending' || status === 'streaming';

function isLocalPath(path: string | null | undefined): path is string {
  return Boolean(path && !path.startsWith('data:') && !path.startsWith('http://') && !path.startsWith('https://'));
}

function staticFileLabel(path: string | null): string | null {
  if (!isLocalPath(path)) return null;
  const name = path.replace(/[\\/]+$/, '').split(/[\\/]/).pop();
  return name ? `~/${name}` : null;
}

/** An answer turn as it reads right now: the stream wins over the fetched row while it runs. */
export function useAnswer(chat: ChatStore, turn: Turn): { text: string; status: TurnStatus; error: string | null } {
  const live = useStore(chat.store, (s) => s.live[turn.id]);
  return live ? { text: live.text, status: live.status, error: live.error } : { text: turn.text, status: turn.status, error: turn.error };
}

function Answer({ turn, chat, hidden, onRetry }: { turn: Turn; chat: ChatStore; hidden: boolean; onRetry: (turnId: number) => void }) {
  const { text, status, error } = useAnswer(chat, turn);
  const open = isOpen(status);

  if (hidden) {
    return (
      <div className="answer answer--hidden" data-status={status}>
        <span className="muted">Answer hidden</span>
        {open && <Spinner label="Generating" />}
      </div>
    );
  }

  const failed = status === 'error' || status === 'cancelled';
  return (
    <div className="answer" data-status={status}>
      {text ? <Markdown text={text} streaming={open} /> : null}
      {open && !text && (
        <div className="answer__waiting">
          <Spinner label="Generating" />
          <span className="muted">Waiting for the answer</span>
        </div>
      )}
      {failed && (
        <div className="answer__state" data-tone={status === 'error' ? 'alert' : 'muted'} role={status === 'error' ? 'alert' : undefined}>
          <span className="answer__state-text selectable">{status === 'error' ? error || 'The request failed' : 'Stopped'}</span>
          <Button size="sm" onClick={() => onRetry(turn.id)}>
            <RotateCcw size={14} strokeWidth={1.75} />
            Retry
          </Button>
        </div>
      )}
      {text && !open && (
        <div className="answer__foot">
          <span className="answer__model mono truncate">{turn.model ?? ''}</span>
          <CopyButton text={() => shortAnswer(text)} tip="Copy short answer">
            <TextQuote size={16} strokeWidth={1.75} />
          </CopyButton>
          <CopyButton text={() => text} tip="Copy answer" />
        </div>
      )}
    </div>
  );
}

function Thumb({ media, label, onEnlarge }: { media: MediaRef; label: string; onEnlarge: (media: MediaRef) => void }) {
  return (
    <button type="button" className="thumb" aria-label={label} onClick={() => onEnlarge(media)}>
      <img src={mediaUrl(media.path)} alt="" draggable={false} />
    </button>
  );
}

export const CaptureCard = memo(function CaptureCard({ card, chat, hidden, linked, onToggle, onLink, onStop, onDelete, onReveal, onEnlarge, onRetry }: {
  card: Card;
  chat: ChatStore;
  hidden: boolean;
  linked?: boolean;
  onToggle: (key: number) => void;
  onLink?: (card: Card) => void;
  onStop?: (turnIds: number[]) => void;
  onDelete?: (card: Card) => void;
  onReveal?: (path: string) => void;
  onEnlarge: (media: MediaRef) => void;
  onRetry: (turnId: number) => void;
}) {
  const user = card.user;
  // A first answer that Quick-Context cancelled before it said anything is not worth a row.
  const answers = card.answers.filter((a, i) => !(a.status === 'cancelled' && !a.text && i < card.answers.length - 1));
  const allAnswers = [...card.answers, ...card.replies.flatMap((r) => r.answers)];
  const activeKey = useStore(chat.store, (s) =>
    allAnswers
      .filter((a) => isOpen(s.live[a.id]?.status ?? a.status))
      .map((a) => a.id)
      .join(','),
  );
  const activeIds = activeKey ? activeKey.split(',').map(Number) : [];
  const thinking = activeIds.length > 0;
  const kind = user?.kind === 'capture'
    ? (card.captureIndex ? `Capture #${card.captureIndex}` : 'Capture')
    : user?.kind === 'recording'
      ? (card.captureIndex ? `Recording #${card.captureIndex}` : 'Recording')
      : null;
  const canLink = Boolean(onLink && user && (user.kind === 'capture' || user.kind === 'recording'));
  const revealPath = isLocalPath(user?.savedPath)
    ? user.savedPath
    : isLocalPath(user?.media[0]?.path)
      ? user.media[0].path
      : isLocalPath(user?.clipPath)
        ? user.clipPath
        : null;
  const fileLabel = staticFileLabel(revealPath);
  const replyCount = card.replies.length;
  const [repliesOpen, setRepliesOpen] = useState(true);

  useEffect(() => {
    if (replyCount > 0) setRepliesOpen(true);
  }, [replyCount]);

  return (
    <article className="card" data-kind={user?.kind ?? 'answer'} data-hidden={hidden} data-linked={linked || undefined}>
      <div className="card__head">
        {user?.kind === 'capture' && user.media[0] && <Thumb media={user.media[0]} label="Enlarge capture" onEnlarge={onEnlarge} />}
        {user?.kind === 'text' && user.media[0] && <Thumb media={user.media[0]} label="Enlarge attachment" onEnlarge={onEnlarge} />}
        <div className="card__what">
          {user?.text ? <p className="card__context selectable">{user.text}</p> : null}
          {user && (
            <p className="card__meta meta">
              {kind ? <span>{kind}</span> : null}
              <time dateTime={new Date(user.createdAt).toISOString()}>{clockTime(user.createdAt)}</time>
            </p>
          )}
          {fileLabel && (
            <p className="card__file mono truncate" title={revealPath ?? undefined}>{fileLabel}</p>
          )}
        </div>
        <div className="card__actions">
          {onStop && (answers.length > 0 || user?.kind === 'capture' || user?.kind === 'recording') && (
            <IconButton
              size="sm"
              className="card__stop"
              data-active={thinking ? 'true' : undefined}
              tip={thinking ? 'Stop generating' : 'Not generating'}
              disabled={!thinking}
              onClick={() => onStop(activeIds)}
            >
              <Square size={12} strokeWidth={1.75} fill="currentColor" />
            </IconButton>
          )}
          {revealPath && onReveal && (
            <IconButton size="sm" tip="Show in File Explorer" onClick={() => onReveal(revealPath)}>
              <FolderOpen size={16} strokeWidth={1.75} />
            </IconButton>
          )}
          {canLink && (
            <IconButton
              size="sm"
              tip={linked ? 'Unlink follow-up from this snip' : 'Link follow-up to this snip'}
              pressed={linked}
              onClick={() => onLink?.(card)}
            >
              <Link2 size={16} strokeWidth={1.75} />
            </IconButton>
          )}
          {answers.length > 0 && (
            <IconButton size="sm" tip={hidden ? 'Show answer' : 'Hide answer'} aria-expanded={!hidden} onClick={() => onToggle(card.key)}>
              {hidden ? <EyeOff size={16} strokeWidth={1.75} /> : <Eye size={16} strokeWidth={1.75} />}
            </IconButton>
          )}
          {onDelete && (
            <IconButton size="sm" variant="danger" tip="Delete snip" onClick={() => onDelete(card)}>
              <Trash2 size={16} strokeWidth={1.75} />
            </IconButton>
          )}
        </div>
      </div>
      {user?.kind === 'recording' && (user.media.length > 0 || user.clipPath) && (
        <div className="card__recording">
          {user.media.length > 0 && (
            <ul className="frames" aria-label="Storyboard">
              {user.media.map((m, i) => (
                <li key={`${m.path}-${i}`}>
                  <Thumb media={m} label={`Enlarge frame at ${clipTime(m.tMs ?? 0)}`} onEnlarge={onEnlarge} />
                  <span className="frames__time mono">{clipTime(m.tMs ?? 0)}</span>
                </li>
              ))}
            </ul>
          )}
          {user.clipPath && <video className="clip" controls preload="metadata" src={mediaUrl(user.clipPath)} aria-label="Recorded clip" />}
        </div>
      )}
      {answers.map((a) => (
        <Answer key={a.id} turn={a} chat={chat} hidden={hidden} onRetry={onRetry} />
      ))}
      {replyCount > 0 && (
        <div className="card-replies">
          <button
            type="button"
            className="card-replies__toggle"
            aria-expanded={repliesOpen}
            onClick={() => setRepliesOpen((v) => !v)}
          >
            {repliesOpen ? <ChevronDown size={14} strokeWidth={1.75} /> : <ChevronRight size={14} strokeWidth={1.75} />}
            <span>{replyCount} linked follow-up{replyCount === 1 ? '' : 's'}</span>
          </button>
          {repliesOpen && (
            <div className="card-replies__list">
              {card.replies.map((reply) => (
                <div key={reply.key} className="card-reply">
                  {reply.user && (
                    <div className="card-reply__q">
                      {reply.user.media[0] && <Thumb media={reply.user.media[0]} label="Enlarge attachment" onEnlarge={onEnlarge} />}
                      <div className="card__what">
                        {reply.user.text && <p className="card__context selectable">{reply.user.text}</p>}
                        <p className="card__meta meta">
                          <span>Linked follow-up</span>
                          <time dateTime={new Date(reply.user.createdAt).toISOString()}>{clockTime(reply.user.createdAt)}</time>
                        </p>
                      </div>
                    </div>
                  )}
                  {reply.answers.map((a) => (
                    <Answer key={a.id} turn={a} chat={chat} hidden={hidden} onRetry={onRetry} />
                  ))}
                </div>
              ))}
            </div>
          )}
        </div>
      )}
    </article>
  );
});
