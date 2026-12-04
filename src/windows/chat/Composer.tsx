/** Follow-up box: a text area that grows with its text. Enter sends, Shift+Enter adds a line. */
import { type KeyboardEvent as ReactKeyboardEvent, type Ref, useImperativeHandle, useRef, useState } from 'react';
import { ArrowUp, Square } from 'lucide-react';
import { IconButton } from '../../ui/kit';

export interface ComposerHandle {
  hasText: () => boolean;
  clear: () => void;
}

export function Composer({ ref, generating, disabled, onSend, onStop }: {
  ref?: Ref<ComposerHandle>;
  generating: boolean;
  /** No thread to send to yet. */
  disabled: boolean;
  /** Resolves `true` when the follow-up was accepted; the text is kept otherwise. */
  onSend: (text: string) => Promise<boolean>;
  onStop: () => void;
}) {
  const [text, setText] = useState('');
  const sending = useRef(false);
  const latest = useRef(text);
  latest.current = text;

  useImperativeHandle(ref, () => ({ hasText: () => latest.current !== '', clear: () => setText('') }), []);

  const ready = text.trim() !== '' && !generating && !disabled;
  const send = () => {
    if (!ready || sending.current) return;
    const sent = text;
    sending.current = true;
    setText('');
    onSend(sent.trim()).then(
      (ok) => {
        sending.current = false;
        // Give the words back if the send was refused and nothing new has been typed.
        if (!ok && latest.current === '') setText(sent);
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

  // Deliberately no autofocus: a panel that pops up on its own must not take the keyboard.
  return (
    <div className="composer">
      <textarea
        className="composer__input" rows={1} aria-label="Ask a follow up" placeholder="Ask a follow up"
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
  );
}
