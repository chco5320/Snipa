/**
 * The Quick-Context box (PRD §5.4): a pill that counts down after a capture. Ignored, it fades
 * and lets the first request finish; engaged by a click or the focus hotkey, it takes typed
 * context for the capture.
 */
import { type KeyboardEvent as ReactKeyboardEvent, type PointerEvent as ReactPointerEvent, useEffect, useMemo, useRef, useState } from 'react';
import { api, on, viewParams } from '../lib/ipc';
import type { QuickContextEvent } from '../lib/types';
import { Kbd } from '../ui/kit';
import { run, useSession } from './island/useSession';
import './quick-context/quick-context.css';

/** Mirrors `--duration-fast`: how long the box takes to fade before it reports the dismissal. */
export const FADE_MS = 150;
const RING_RADIUS = 10;
const RING_LENGTH = 2 * Math.PI * RING_RADIUS;

type Phase = 'hidden' | 'counting' | 'engaged' | 'leaving';
interface Shown { seconds: number; hint: string; color: string }

export default function QuickContext() {
  const id = useMemo(() => viewParams().id ?? 0, []);
  useSession();

  const [phase, setPhaseState] = useState<Phase>('hidden');
  const [shown, setShown] = useState<Shown | null>(null);
  /** The second half of the countdown: the shortcut has given way to the prompt. */
  const [late, setLate] = useState(false);
  const [text, setText] = useState('');

  const phaseRef = useRef<Phase>('hidden');
  const input = useRef<HTMLInputElement>(null);
  const arc = useRef<SVGCircleElement>(null);
  const timers = useRef<number[]>([]);
  const frame = useRef(0);
  const actions = useRef({ engage: (_fromPointer: boolean) => {}, close: () => {} });

  useEffect(() => {
    const setPhase = (next: Phase) => {
      phaseRef.current = next;
      setPhaseState(next);
    };
    const stopClock = () => {
      timers.current.forEach((t) => window.clearTimeout(t));
      timers.current = [];
      cancelAnimationFrame(frame.current);
    };

    const start = (ev: Extract<QuickContextEvent, { type: 'show' }>) => {
      stopClock();
      const total = Math.max(0, ev.seconds) * 1000;
      const began = performance.now();
      setShown({ seconds: ev.seconds, hint: ev.hint, color: ev.color });
      setText('');
      setLate(ev.hint === '');
      setPhase('counting');

      // Timers decide the two moments that matter, so they still happen if the window is not
      // being painted; each one re-arms itself when it fires before its time on the real clock.
      const at = (ms: number, fn: () => void) => {
        const arm = () => {
          const left = ms - (performance.now() - began);
          if (left <= 0.5) fn();
          else timers.current.push(window.setTimeout(arm, left));
        };
        arm();
      };
      if (ev.hint !== '') at(total / 2, () => setLate(true));
      at(total, () => {
        stopClock();
        setPhase('leaving');
        timers.current.push(window.setTimeout(() => {
          setPhase('hidden');
          run(api.qcDismiss(id));
        }, FADE_MS));
      });

      const paint = () => {
        const gone = total > 0 ? Math.min(1, (performance.now() - began) / total) : 1;
        if (arc.current) arc.current.style.strokeDashoffset = String(RING_LENGTH * gone);
        if (gone < 1) frame.current = requestAnimationFrame(paint);
      };
      frame.current = requestAnimationFrame(paint);
    };

    const engage = (fromPointer: boolean) => {
      const now = phaseRef.current;
      if (now === 'hidden') return;
      if (now === 'leaving' && fromPointer) return;
      if (now !== 'engaged') {
        stopClock();
        setPhase('engaged');
        // The hotkey path was started by the backend, which already knows.
        if (fromPointer) run(api.qcEngage(id));
      }
      input.current?.focus();
    };

    const fadeOut = () => {
      stopClock();
      if (phaseRef.current === 'hidden') return;
      setPhase('leaving');
      timers.current.push(window.setTimeout(() => {
        setPhase('hidden');
        setText('');
      }, FADE_MS));
    };

    const close = () => {
      stopClock();
      setPhase('hidden');
      setText('');
    };

    const handle = (ev: QuickContextEvent) => {
      if (ev.windowId !== id) return;
      if (ev.type === 'show') start(ev);
      else if (ev.type === 'focus') engage(false);
      else fadeOut();
    };

    actions.current = { engage, close };

    let sawEvent = false;
    let alive = true;
    const off = on('snipa://quick-context', (ev) => {
      if (ev.windowId === id) sawEvent = true;
      handle(ev);
    });
    // A countdown may have started before this window finished loading.
    api.getQuickContext(id).then(
      (ev) => { if (alive && ev && !sawEvent) handle(ev); },
      (e) => console.error('Quick context lookup failed', e),
    );

    return () => {
      alive = false;
      off();
      stopClock();
    };
  }, [id]);

  if (phase === 'hidden' || !shown) return null;

  const onPointerDown = (e: ReactPointerEvent) => {
    if (e.button !== 0) return;
    // Keep the press from moving focus off the input we are about to focus.
    if (e.target !== input.current) e.preventDefault();
    actions.current.engage(true);
  };

  const onKeyDown = (e: ReactKeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      actions.current.close();
      run(api.qcDismiss(id));
    } else if (e.key === 'Enter' && !e.nativeEvent.isComposing) {
      e.preventDefault();
      const typed = text.trim();
      actions.current.close();
      run(typed ? api.qcSubmit(id, typed) : api.qcDismiss(id));
    }
  };

  const counting = phase === 'counting' || phase === 'leaving';
  const showShortcut = counting && !late;

  return (
    <div className="island qc" data-phase={phase} onPointerDown={onPointerDown} onKeyDown={onKeyDown}>
      <span className="qc-ring" aria-hidden="true">
        {counting && (
          <svg viewBox="0 0 24 24" width="24" height="24">
            <circle className="qc-ring__track" cx="12" cy="12" r={RING_RADIUS} />
            <circle ref={arc} className="qc-ring__arc" cx="12" cy="12" r={RING_RADIUS} strokeDasharray={RING_LENGTH} />
          </svg>
        )}
        <span className="qc-dot" style={{ background: shown.color }} />
      </span>
      <div className="qc-field">
        <input
          ref={input} className="qc-input" type="text" aria-label="Add context" autoComplete="off" spellCheck={false}
          value={text} onChange={(e) => setText(e.target.value)}
        />
        {text === '' && (
          <div className="qc-hint" aria-hidden="true">
            <span className="qc-hint__item" data-hint="shortcut" data-active={showShortcut}>
              <Kbd>{shown.hint}</Kbd>
            </span>
            <span className="qc-hint__item" data-hint="prompt" data-active={!showShortcut}>Add context...</span>
          </div>
        )}
      </div>
      {phase === 'engaged' && <Kbd>Enter</Kbd>}
    </div>
  );
}
