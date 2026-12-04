/**
 * Snip toast (PRD §8.1): the new snip's thumbnail with four quick actions. It leaves by itself
 * after a few seconds unless the pointer or keyboard focus is on it.
 */
import { useCallback, useEffect, useRef, useState } from 'react';
import { Pencil, Pin, ScanText, Sparkles, X } from 'lucide-react';
import { api, errorMessage, mediaUrl, on } from '../lib/ipc';
import type { ToastPayload } from '../lib/types';
import { IconButton, Tip } from '../ui/kit';
import { useBootstrapTheme } from './settings/windowing';
import './toast/toast.css';

/** How long an untouched toast stays. */
export const TOAST_MS = 6000;
/** After the pointer leaves, the toast stays at least this long so it never vanishes under the hand. */
export const TOAST_RESUME_MS = 2000;
/** How long a confirmation such as "Copied" is shown before the toast leaves. */
export const TOAST_NOTE_MS = 1100;

const wait = (ms: number) => new Promise<void>((resolve) => window.setTimeout(resolve, ms));

export default function SnipToast() {
  const boot = useBootstrapTheme();
  const [toast, setToast] = useState<ToastPayload | null>(null);
  const [cycle, setCycle] = useState(0);
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ text: string; error: boolean } | null>(null);
  const cycleRef = useRef(0);
  const remaining = useRef(TOAST_MS);

  const show = useCallback((payload: ToastPayload) => {
    // A newer snip replaces the old one and gets the full time.
    cycleRef.current += 1;
    remaining.current = TOAST_MS;
    setCycle(cycleRef.current);
    setNote(null);
    setToast(payload);
  }, []);

  const dismiss = useCallback(() => {
    setToast(null);
    setNote(null);
    void api.dismissToast().catch(() => undefined);
  }, []);

  useEffect(() => {
    let live = true;
    void api.getToast().then((t) => live && t && show(t)).catch(() => undefined);
    const off = on('snipa://toast', show);
    return () => {
      live = false;
      off();
    };
  }, [show]);

  const paused = hovered || focused || busy;
  useEffect(() => {
    if (!toast || paused) return;
    const mine = cycle;
    const started = Date.now();
    const timer = window.setTimeout(dismiss, remaining.current);
    return () => {
      window.clearTimeout(timer);
      // Paused, not replaced: remember how much time was left.
      if (cycleRef.current === mine) remaining.current = Math.max(TOAST_RESUME_MS, remaining.current - (Date.now() - started));
    };
  }, [toast, paused, cycle, dismiss]);

  if (!toast) return null;
  const { snip } = toast;

  /** Run an action, show its confirmation briefly, then leave. A failure stays so it can be read. */
  const act = async (work: () => Promise<string | void>) => {
    if (busy) return;
    setBusy(true);
    try {
      const said = await work();
      if (said) {
        setNote({ text: said, error: false });
        await wait(TOAST_NOTE_MS);
      }
      setBusy(false);
      dismiss();
    } catch (e) {
      setNote({ text: errorMessage(e), error: true });
      setBusy(false);
    }
  };

  const edit = () => act(() => api.openEditor(snip.id));
  const actions = [
    { label: 'Edit', icon: Pencil, run: edit },
    {
      label: 'Copy text', icon: ScanText, run: () => act(async () => {
        const text = (await api.ocrSnip(snip.id)).text.trim();
        if (!text) return 'No text found';
        await api.copyText(text);
        return 'Copied';
      }),
    },
    { label: 'Pin', icon: Pin, run: () => act(() => api.pinSnip(snip.id)) },
    { label: 'Ask AI', icon: Sparkles, run: () => act(() => api.askAiSnip(snip.id)) },
  ];

  const copied = boot?.settings.classic.autoCopy ?? false;
  const headline = copied && snip.savedPath ? 'Copied and saved' : copied ? 'Copied to clipboard' : snip.savedPath ? 'Snip saved' : 'Snip ready';

  return (
    <div
      className="island toast"
      role="group"
      aria-label="New snip"
      onPointerEnter={() => setHovered(true)}
      onPointerLeave={() => setHovered(false)}
      onFocus={() => setFocused(true)}
      onBlur={(e) => !e.currentTarget.contains(e.relatedTarget) && setFocused(false)}
    >
      <button type="button" className="toast-thumb" aria-label="Edit snip" disabled={busy} onClick={() => void edit()}>
        <img src={mediaUrl(snip.path)} alt="" draggable={false} />
      </button>
      <div className="toast-main">
        <div className="toast-head" data-tauri-drag-region>
          <span className={note?.error ? 'toast-note toast-note--error truncate' : 'toast-note truncate'} role="status" aria-live="polite" data-tauri-drag-region>
            {note?.text ?? headline}
          </span>
          {!note && <span className="meta faint toast-size" data-tauri-drag-region>{snip.width} × {snip.height}</span>}
          <IconButton tip="Dismiss" size="sm" tipSide="left" onClick={dismiss}><X size={14} /></IconButton>
        </div>
        <div className="toast-actions">
          {actions.map((a) => (
            <Tip key={a.label} text={a.label} side="top">
              <button type="button" className="btn btn--sm toast-act" aria-label={a.label} disabled={busy} onClick={() => void a.run()}>
                <a.icon size={14} aria-hidden="true" />
                <span>{a.label}</span>
              </button>
            </Tip>
          ))}
        </div>
      </div>
    </div>
  );
}
