/** Follow-up box: a text area that grows with its text. Enter sends, Shift+Enter adds a line.
 *  Supports paperclip file/folder attachments and snip-linked follow-up pills. */
import { type KeyboardEvent as ReactKeyboardEvent, type Ref, useEffect, useImperativeHandle, useRef, useState } from 'react';
import { ArrowUp, FilePlus, Folder, FolderOpen, Link2, Paperclip, Square, X } from 'lucide-react';
import { api, mediaUrl } from '../../lib/ipc';
import { IconButton } from '../../ui/kit';
import { type Card, clockTime } from './text';

export interface ComposerHandle {
  hasText: () => boolean;
  clear: () => void;
}

function baseName(path: string): string {
  const parts = path.replace(/[\\/]+$/, '').split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

export function Composer({ ref, generating, disabled, linkedCard, saveDir, onUnlink, onSetSaveDir, onSend, onStop }: {
  ref?: Ref<ComposerHandle>;
  generating: boolean;
  /** No thread to send to yet. */
  disabled: boolean;
  /** Snip card currently linked for a targeted follow-up. */
  linkedCard?: Card | null;
  /** Capture / workspace folder attached to the active Window. */
  saveDir?: string | null;
  onUnlink?: () => void;
  onSetSaveDir?: (dir: string | null) => void;
  /** Resolves `true` when the follow-up was accepted; the text is kept otherwise. */
  onSend: (text: string, attachments?: string[]) => Promise<boolean>;
  onStop: () => void;
}) {
  const [text, setText] = useState('');
  const [attachments, setAttachments] = useState<string[]>([]);
  const [attachMenu, setAttachMenu] = useState(false);
  const sending = useRef(false);
  const latest = useRef(text);
  latest.current = text;
  const menuRef = useRef<HTMLDivElement>(null);

  useImperativeHandle(ref, () => ({
    hasText: () => latest.current !== '' || attachments.length > 0,
    clear: () => { setText(''); setAttachments([]); },
  }), [attachments.length]);

  useEffect(() => {
    if (!attachMenu) return;
    const onDown = (e: PointerEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) setAttachMenu(false);
    };
    document.addEventListener('pointerdown', onDown);
    return () => document.removeEventListener('pointerdown', onDown);
  }, [attachMenu]);

  const ready = (text.trim() !== '' || attachments.length > 0) && !generating && !disabled;
  const send = () => {
    if (!ready || sending.current) return;
    const sent = text;
    const sentFiles = attachments;
    sending.current = true;
    setText('');
    setAttachments([]);
    setAttachMenu(false);
    onSend(sent.trim(), sentFiles.length ? sentFiles : undefined).then(
      (ok) => {
        sending.current = false;
        // Give the words back if the send was refused and nothing new has been typed.
        if (!ok && latest.current === '') {
          setText(sent);
          setAttachments(sentFiles);
        }
      },
      () => { sending.current = false; },
    );
  };

  const onKeyDown = (e: ReactKeyboardEvent) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      send();
    }
  };

  const pickFiles = async () => {
    setAttachMenu(false);
    const picked = await api.pickFiles('Attach files to message').catch(() => []);
    if (picked.length) {
      setAttachments((prev) => Array.from(new Set([...prev, ...picked])));
    }
  };

  const pickFolder = async () => {
    setAttachMenu(false);
    const dir = await api.pickFolder('Point Window to folder').catch(() => null);
    if (dir) onSetSaveDir?.(dir);
  };

  const includeFolder = () => {
    setAttachMenu(false);
    if (saveDir) setAttachments((prev) => Array.from(new Set([...prev, saveDir])));
  };

  // Deliberately no autofocus: a panel that pops up on its own must not take the keyboard.
  return (
    <div className="composer-wrap">
      {linkedCard && (
        <div className="composer-link" role="status">
          <Link2 size={13} strokeWidth={1.75} />
          {linkedCard.user?.media[0] && (
            <img className="composer-link__thumb" src={mediaUrl(linkedCard.user.media[0].path)} alt="" draggable={false} />
          )}
          <span className="truncate">
            Linked to {linkedCard.captureIndex ? `Capture #${linkedCard.captureIndex}` : 'Capture'}
            {linkedCard.user ? ` · ${clockTime(linkedCard.user.createdAt)}` : ''}
          </span>
          <button type="button" className="composer-link__clear" aria-label="Unlink snip" onClick={onUnlink}>
            <X size={13} strokeWidth={1.75} />
          </button>
        </div>
      )}
      {attachments.length > 0 && (
        <div className="composer-chips" aria-label="Attached files">
          {attachments.map((p) => (
            <span key={p} className="composer-chip">
              <span className="truncate mono">{baseName(p)}</span>
              <button type="button" aria-label={`Remove ${baseName(p)}`} onClick={() => setAttachments((prev) => prev.filter((x) => x !== p))}>
                <X size={12} strokeWidth={1.75} />
              </button>
            </span>
          ))}
        </div>
      )}
      <div className="composer">
        <div className="composer-attach" ref={menuRef}>
          <IconButton size="sm" tip="Attach files or folder" tipSide="top" disabled={disabled} pressed={attachMenu} onClick={() => setAttachMenu((v) => !v)}>
            <Paperclip size={16} strokeWidth={1.75} />
          </IconButton>
          {attachMenu && (
            <div className="menu composer-menu" role="menu" aria-label="Attachments">
              <button type="button" className="menu-item" role="menuitem" onClick={() => void pickFiles()}>
                <span className="menu-item__icon"><FilePlus size={15} strokeWidth={1.75} /></span>
                <span className="menu-item__label">Attach files…</span>
              </button>
              {onSetSaveDir && (
                <button type="button" className="menu-item" role="menuitem" onClick={() => void pickFolder()}>
                  <span className="menu-item__icon"><Folder size={15} strokeWidth={1.75} /></span>
                  <span className="menu-item__label">{saveDir ? 'Change Window folder…' : 'Point Window to folder…'}</span>
                </button>
              )}
              {saveDir && (
                <>
                  <button type="button" className="menu-item" role="menuitem" onClick={includeFolder}>
                    <span className="menu-item__icon"><FolderOpen size={15} strokeWidth={1.75} /></span>
                    <span className="menu-item__label">Attach folder listing</span>
                    <span className="menu-item__hint mono">{baseName(saveDir)}</span>
                  </button>
                  <button type="button" className="menu-item" role="menuitem" onClick={() => { setAttachMenu(false); void api.openFolder(saveDir); }}>
                    <span className="menu-item__icon"><FolderOpen size={15} strokeWidth={1.75} /></span>
                    <span className="menu-item__label">Open folder in Explorer</span>
                  </button>
                </>
              )}
            </div>
          )}
        </div>
        <textarea
          className="composer__input" rows={1} aria-label="Ask a follow up"
          placeholder={linkedCard ? 'Ask about linked capture…' : 'Ask a follow up'}
          value={text} disabled={disabled} onChange={(e) => setText(e.target.value)} onKeyDown={onKeyDown}
        />
        {generating ? (
          <IconButton tip="Stop" shortcut="Esc" tipSide="top" onClick={onStop}>
            <Square size={14} strokeWidth={1.75} fill="currentColor" />
          </IconButton>
        ) : (
          <IconButton tip="Send" shortcut="Enter" tipSide="top" variant="primary" disabled={!ready} onClick={send}>
            <ArrowUp size={18} strokeWidth={2} />
          </IconButton>
        )}
      </div>
    </div>
  );
}
