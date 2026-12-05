/**
 * The Stone Island modal for one `DialogRequest` (Full Screen confirm, hardware permission,
 * MCP approval). The backend owns the wording and closes the window once it has an answer.
 */
import { useEffect, useRef, useState } from 'react';
import { api, on } from '../lib/ipc';
import type { DialogRequest } from '../lib/types';
import { Button } from '../ui/kit';
import { run, useSession } from './island/useSession';
import './dialog/dialog.css';

export default function DialogWindow() {
  useSession();
  const [request, setRequest] = useState<DialogRequest | null>(null);
  const current = useRef<DialogRequest | null>(null);
  const confirmBtn = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (request) {
      confirmBtn.current?.focus();
    }
  }, [request?.id]);

  const respond = (confirmed: boolean) => {
    const req = current.current;
    if (!req) return;
    // Cleared first so a second key press cannot answer the same request twice.
    current.current = null;
    setRequest(null);
    run(api.dialogRespond(req.id, confirmed));
  };
  const respondRef = useRef(respond);
  respondRef.current = respond;

  useEffect(() => {
    let alive = true;
    let sawEvent = false;
    const adopt = (req: DialogRequest | null) => {
      current.current = req;
      setRequest(req);
    };
    const off = on('snipa://dialog', (req) => {
      sawEvent = true;
      adopt(req);
    });
    api.getDialog().then(
      (req) => { if (alive && !sawEvent) adopt(req); },
      (e) => console.error('Dialog lookup failed', e),
    );

    const onKey = (e: KeyboardEvent) => {
      if (!current.current) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        respondRef.current(false);
      } else if (e.key === 'Enter' && !e.repeat) {
        // Enter on a focused button presses that button; anywhere else it confirms.
        if (document.activeElement instanceof HTMLButtonElement) return;
        e.preventDefault();
        respondRef.current(true);
      }
    };
    document.addEventListener('keydown', onKey);
    return () => {
      alive = false;
      off();
      document.removeEventListener('keydown', onKey);
    };
  }, []);

  if (!request) return null;

  return (
    <div className="island dialog" role="alertdialog" aria-modal="true" aria-labelledby="dialog-title" aria-describedby="dialog-body" data-kind={request.kind}>
      <div className="dialog__text" data-tauri-drag-region>
        <h1 id="dialog-title" className="dialog__title" data-tauri-drag-region>{request.title}</h1>
        <p id="dialog-body" className="dialog__body" data-tauri-drag-region>{request.body}</p>
      </div>
      <div className="dialog__actions">
        {/* Keyed so each new request puts focus, and with it Enter, back on the confirm button. */}
        <Button ref={confirmBtn} key={request.id} autoFocus variant="primary" onClick={() => respond(true)}>{request.confirmLabel}</Button>
        <Button onClick={() => respond(false)}>{request.cancelLabel}</Button>
      </div>
    </div>
  );
}
