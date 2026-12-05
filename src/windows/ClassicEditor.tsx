/**
 * Classic snip markup editor (PRD §8.2). The document lives in `editor/model.ts`; pixels are
 * painted by an `EditorRenderer` (`editor/render.ts`). This file is the interaction layer:
 * pointer and keyboard handling, view transform, and the export / OCR actions.
 */
import { type PointerEvent as ReactPointerEvent, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  Circle, Copy, Crop, Eraser, ExternalLink, EyeOff, Highlighter, Maximize, MoveUpRight, Pen, Pin, Redo2, Ruler as RulerIcon,
  ScanText, Sparkles, Square, Undo2, X, ZoomIn, ZoomOut,
} from 'lucide-react';
import { api, errorMessage, mediaUrl, viewParams } from '../lib/ipc';
import type { ImageFormat, Snip } from '../lib/types';
import { Button, IconButton, Spinner } from '../ui/kit';
import {
  addOp, addOps, canRedo, canUndo, constrainShape, createDoc, type CropHandle, cropHandleAt, defaultRuler, type DocState, dragCrop,
  type EditorDoc, flattenSize, fullRect, type Line, normalizeRect, clampRect, type OpInput, opsAlong, pointInRuler, type Pt, type Rect,
  redactionOps, redo, removeOps, type Ruler, rulerGrips, rulerSnapLine, setCrop, type ShapeType, snappedStroke, type StrokeType,
  type Tool, undo, visibleRect,
} from './editor/model';
import { CloseGuard, type InkSetting, type PiiState, RedactPanel, SaveAsMenu, ToolOptions } from './editor/parts';
import { canvasRenderer, type ChromePalette, type EditorRenderer, type LoadedImage, type ViewTransform } from './editor/render';
import { MARKER_INKS, PEN_INKS, TOOLS } from './editor/tools';
import { closeOwnWindow, onOwnCloseRequest, useBootstrapTheme } from './settings/windowing';
import './editor/editor.css';

/** Breathing room around the image at fit zoom, and pointer tolerances, all in CSS pixels. */
const PAD = 24;
const ERASER_PX = 10;
const SNAP_PX = 16;
const HANDLE_PX = 12;
const MIN_SCALE = 0.02;
const MAX_ZOOM = 32;

const TOOL_ICON: Record<Tool, typeof Pen> = { pen: Pen, highlighter: Highlighter, eraser: Eraser, arrow: MoveUpRight, rect: Square, ellipse: Circle, ruler: RulerIcon, crop: Crop };

type Drag =
  | { kind: 'pan'; start: Pt; view: ViewTransform }
  | { kind: 'stroke'; type: StrokeType; color: string; size: number; points: Pt[]; snap: Line | null; start: Pt }
  | { kind: 'shape'; type: ShapeType; color: string; size: number; from: Pt; to: Pt }
  | { kind: 'erase'; last: Pt; ids: Set<number> }
  | { kind: 'crop'; handle: CropHandle | 'new'; grab: Pt; start: Rect }
  | { kind: 'ruler-move'; grab: Pt; start: Ruler }
  | { kind: 'ruler-rotate'; flip: boolean };

interface Status { tone: 'info' | 'ok' | 'error'; text: string }

function fitView(shown: Rect, w: number, h: number): ViewTransform {
  // No layout yet (or a headless test): map image pixels straight to stage pixels.
  if (w <= 0 || h <= 0) return { scale: 1, tx: -shown.x, ty: -shown.y };
  const dpr = window.devicePixelRatio || 1;
  // Never enlarge past native size: one image pixel is at most one device pixel at fit.
  const scale = Math.max(MIN_SCALE, Math.min((w - 2 * PAD) / shown.w, (h - 2 * PAD) / shown.h, 1 / dpr));
  return { scale, tx: (w - shown.w * scale) / 2 - shown.x * scale, ty: (h - shown.h * scale) / 2 - shown.y * scale };
}

function isFormControl(t: EventTarget | null): boolean {
  return t instanceof HTMLInputElement || t instanceof HTMLTextAreaElement || t instanceof HTMLSelectElement || (t instanceof HTMLElement && t.isContentEditable);
}

function isTextEntry(t: EventTarget | null): boolean {
  if (t instanceof HTMLInputElement) return !['checkbox', 'radio', 'range', 'button', 'color'].includes(t.type);
  return t instanceof HTMLTextAreaElement || (t instanceof HTMLElement && t.isContentEditable);
}

function readPalette(el: HTMLElement): ChromePalette {
  const cs = getComputedStyle(el);
  const token = (name: string) => cs.getPropertyValue(name).trim() || cs.color || 'gray';
  return { accent: token('--accent'), text: token('--text'), muted: token('--text-muted'), surface: token('--bg-overlay'), scrim: token('--bg-sunken'), alert: token('--alert'), font: cs.fontFamily || 'sans-serif' };
}

const ARROWS: Record<string, Pt> = { ArrowLeft: { x: -1, y: 0 }, ArrowRight: { x: 1, y: 0 }, ArrowUp: { x: 0, y: -1 }, ArrowDown: { x: 0, y: 1 } };

export default function ClassicEditor({ renderer = canvasRenderer }: { renderer?: EditorRenderer }) {
  const snipId = useMemo(() => viewParams().id, []);
  const boot = useBootstrapTheme();

  const [snip, setSnip] = useState<Snip | null>(null);
  const [image, setImage] = useState<LoadedImage | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [doc, setDoc] = useState<EditorDoc | null>(null);
  /** The snapshot that matches the file on disk, and where that file's origin sits in the base image. */
  const [saved, setSaved] = useState<DocState | null>(null);
  const [savedOrigin, setSavedOrigin] = useState<Pt>({ x: 0, y: 0 });

  const [tool, setTool] = useState<Tool>('pen');
  const [pen, setPen] = useState<InkSetting>({ color: PEN_INKS[2].value, size: 4 });
  const [marker, setMarker] = useState<InkSetting>({ color: MARKER_INKS[0].value, size: 24 });
  const [ruler, setRuler] = useState<Ruler | null>(null);
  const [cropDraft, setCropDraft] = useState<Rect | null>(null);

  const [view, setView] = useState<ViewTransform>({ scale: 1, tx: 0, ty: 0 });
  const [fit, setFit] = useState(true);
  const [size, setSize] = useState({ w: 0, h: 0 });

  const [erasing, setErasing] = useState<ReadonlySet<number> | null>(null);
  const [hover, setHover] = useState<Pt | null>(null);
  const [pii, setPii] = useState<PiiState | null>(null);
  const [piiOrigin, setPiiOrigin] = useState<Pt>({ x: 0, y: 0 });
  const [status, setStatus] = useState<Status | null>(null);
  const [busy, setBusy] = useState(false);
  const [guard, setGuard] = useState(false);

  const stageRef = useRef<HTMLDivElement>(null);
  const sceneRef = useRef<HTMLCanvasElement>(null);
  const liveRef = useRef<HTMLCanvasElement>(null);
  const chromeRef = useRef<HTMLCanvasElement>(null);
  const dragRef = useRef<Drag | null>(null);
  const rafRef = useRef(0);
  const spaceRef = useRef(false);
  const busyRef = useRef(false);
  const lastToolRef = useRef<Tool>('pen');
  const paletteRef = useRef<{ key: string; value: ChromePalette } | null>(null);

  const dirty = doc !== null && saved !== null && doc.present !== saved;
  const shownCrop = doc?.present.crop ?? null;
  const shown = useMemo<Rect | null>(() => {
    if (!doc) return null;
    // The crop tool shows the whole image so the crop can also be widened again.
    return tool === 'crop' ? fullRect(doc) : visibleRect(doc);
  }, [doc?.width, doc?.height, shownCrop, tool]);

  // ── Load ──────────────────────────────────────────────────────────────────────────────────
  useEffect(() => {
    if (snipId === null) {
      setLoadError('No snip was given to open.');
      return;
    }
    let live = true;
    void (async () => {
      try {
        const s = await api.getSnip(snipId);
        const img = await renderer.loadImage(mediaUrl(s.path));
        if (!live) return;
        const d = createDoc(img.width || s.width, img.height || s.height);
        const edge = Math.max(d.width, d.height);
        // Start with ink that reads at fit zoom on this image, small snip or 4K capture alike.
        setPen((p) => ({ ...p, size: Math.min(12, Math.max(3, Math.round(edge / 320))) }));
        setMarker((m) => ({ ...m, size: Math.min(48, Math.max(16, Math.round(edge / 50))) }));
        setSnip(s);
        setImage(img);
        setDoc(d);
        setSaved(d.present);
      } catch (e) {
        if (live) setLoadError(errorMessage(e));
      }
    })();
    return () => {
      live = false;
    };
  }, [snipId, renderer]);

  // ── View ──────────────────────────────────────────────────────────────────────────────────
  useLayoutEffect(() => {
    const el = stageRef.current;
    if (!el) return;
    const measure = () => setSize((s) => (s.w === el.clientWidth && s.h === el.clientHeight ? s : { w: el.clientWidth, h: el.clientHeight }));
    measure();
    if (typeof ResizeObserver === 'undefined') {
      window.addEventListener('resize', measure);
      return () => window.removeEventListener('resize', measure);
    }
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  useLayoutEffect(() => {
    if (fit && shown) setView(fitView(shown, size.w, size.h));
  }, [fit, shown, size.w, size.h]);

  const zoomBy = (factor: number, anchor?: Pt) => {
    setFit(false);
    setView((v) => {
      const dpr = window.devicePixelRatio || 1;
      const a = anchor ?? { x: size.w / 2, y: size.h / 2 };
      const scale = Math.min(MAX_ZOOM / dpr, Math.max(MIN_SCALE, v.scale * factor));
      const k = scale / v.scale;
      return { scale, tx: a.x - (a.x - v.tx) * k, ty: a.y - (a.y - v.ty) * k };
    });
  };
  const zoomTo100 = () => zoomBy(1 / ((window.devicePixelRatio || 1) * view.scale));
  const zoomPercent = Math.round(view.scale * (window.devicePixelRatio || 1) * 100);

  const cssPoint = (e: { clientX: number; clientY: number }): Pt => {
    const r = stageRef.current?.getBoundingClientRect();
    return { x: e.clientX - (r?.left ?? 0), y: e.clientY - (r?.top ?? 0) };
  };
  const toImage = (css: Pt, v: ViewTransform = view): Pt => ({ x: (css.x - v.tx) / v.scale, y: (css.y - v.ty) / v.scale });

  // ── Paint ─────────────────────────────────────────────────────────────────────────────────
  useLayoutEffect(() => {
    if (!doc || !image || !shown || !sceneRef.current || !liveRef.current) return;
    renderer.drawScene(sceneRef.current, image, doc.present, shown, view, erasing ?? undefined);
    // The committed stroke is now in the scene, so the live layer can let go of it.
    if (!dragRef.current) renderer.drawLive(liveRef.current, null, shown, view);
  }, [renderer, doc, image, shown, view, erasing, size]);

  const themeKey = `${boot?.settings.theme ?? ''}|${boot?.settings.accent ?? ''}|${boot?.systemDark ?? ''}`;
  useLayoutEffect(() => {
    const stage = stageRef.current;
    if (!shown || !stage || !chromeRef.current) return;
    if (paletteRef.current?.key !== themeKey) paletteRef.current = { key: themeKey, value: readPalette(stage) };
    const boxes = pii?.status === 'ready'
      ? pii.items.map((item, i) => ({ rect: { ...item.rect, x: item.rect.x + piiOrigin.x, y: item.rect.y + piiOrigin.y }, active: pii.picked[i] }))
      : [];
    renderer.drawChrome(chromeRef.current, {
      visible: shown,
      cropDraft: tool === 'crop' ? cropDraft : null,
      ruler,
      pii: boxes,
      eraser: tool === 'eraser' && hover ? { at: hover, radius: ERASER_PX / view.scale } : null,
    }, view, paletteRef.current.value);
  }, [renderer, shown, view, tool, cropDraft, ruler, pii, piiOrigin, hover, themeKey, size]);

  const liveOp = (d: Drag): OpInput | null => {
    if (d.kind === 'stroke') return { type: d.type, color: d.color, size: d.size, points: d.points };
    if (d.kind === 'shape') return { type: d.type, color: d.color, size: d.size, from: d.from, to: d.to };
    return null;
  };
  const paintLive = () => {
    if (rafRef.current) return;
    rafRef.current = requestAnimationFrame(() => {
      rafRef.current = 0;
      const d = dragRef.current;
      if (d && shown && liveRef.current) renderer.drawLive(liveRef.current, liveOp(d), shown, view, sceneRef.current);
    });
  };
  useEffect(() => () => cancelAnimationFrame(rafRef.current), []);

  // ── Tools ─────────────────────────────────────────────────────────────────────────────────
  const selectTool = (next: Tool) => {
    if (!doc || dragRef.current) return;
    if (next === 'ruler') {
      if (tool === 'ruler') {
        // Pressing the ruler again puts it away.
        setRuler(null);
        setTool(lastToolRef.current);
        return;
      }
      if (!ruler) setRuler(defaultRuler(visibleRect(doc)));
    }
    if (next === 'crop') setCropDraft(doc.present.crop ?? fullRect(doc));
    else setCropDraft(null);
    if (tool !== 'crop' && tool !== 'ruler') lastToolRef.current = tool;
    setTool(next);
  };
  const leaveTool = () => {
    setCropDraft(null);
    setTool(lastToolRef.current);
  };
  const applyCrop = () => {
    if (!doc || !cropDraft) return;
    setDoc(setCrop(doc, cropDraft));
    leaveTool();
  };
  const hideRuler = () => {
    setRuler(null);
    if (tool === 'ruler') setTool(lastToolRef.current);
  };
  const doUndo = () => {
    if (!dragRef.current) setDoc((d) => d && undo(d));
  };
  const doRedo = () => {
    if (!dragRef.current) setDoc((d) => d && redo(d));
  };

  // ── Pointer ───────────────────────────────────────────────────────────────────────────────
  const rulerDragAt = (p: Pt): Drag | null => {
    if (!ruler || (tool !== 'ruler' && tool !== 'pen' && tool !== 'highlighter')) return null;
    const reach = Math.max(HANDLE_PX / view.scale, ruler.width * 0.28);
    const grips = rulerGrips(ruler);
    const at = grips.findIndex((g) => Math.hypot(g.x - p.x, g.y - p.y) <= reach);
    if (at >= 0) return { kind: 'ruler-rotate', flip: at === 0 };
    if (pointInRuler(ruler, p)) return { kind: 'ruler-move', grab: p, start: ruler };
    return null;
  };

  const onPointerDown = (e: ReactPointerEvent<HTMLDivElement>) => {
    if (!doc || !image || !shown || busy || dragRef.current) return;
    const css = cssPoint(e);
    const p = toImage(css);
    let drag: Drag | null = null;
    if (e.button === 1 || (e.button === 0 && spaceRef.current)) {
      drag = { kind: 'pan', start: css, view };
    } else if (e.button !== 0) {
      return;
    } else if (tool === 'pen' || tool === 'highlighter') {
      const ink = tool === 'pen' ? pen : marker;
      const snap = ruler ? rulerSnapLine(ruler, p, SNAP_PX / view.scale, ink.size / 2) : null;
      drag = rulerDragAt(p) ?? { kind: 'stroke', type: tool, color: ink.color, size: ink.size, points: snap ? snappedStroke(snap, p, p) : [p], snap, start: p };
    } else if (tool === 'arrow' || tool === 'rect' || tool === 'ellipse') {
      drag = { kind: 'shape', type: tool, color: pen.color, size: pen.size, from: p, to: p };
    } else if (tool === 'eraser') {
      const ids = new Set(opsAlong(doc.present, p, p, ERASER_PX / view.scale));
      drag = { kind: 'erase', last: p, ids };
      if (ids.size) setErasing(new Set(ids));
    } else if (tool === 'ruler') {
      drag = rulerDragAt(p);
    } else if (tool === 'crop' && cropDraft) {
      const handle = cropHandleAt(cropDraft, p, HANDLE_PX / view.scale);
      drag = { kind: 'crop', handle: handle ?? 'new', grab: p, start: cropDraft };
    }
    if (!drag) return;
    e.preventDefault();
    dragRef.current = drag;
    stageRef.current?.focus({ preventScroll: true });
    stageRef.current?.setPointerCapture?.(e.pointerId);
    if (drag.kind === 'stroke') paintLive();
    if (drag.kind === 'pan' && stageRef.current) stageRef.current.dataset.pan = 'active';
  };

  const onPointerMove = (e: ReactPointerEvent<HTMLDivElement>) => {
    const d = dragRef.current;
    const css = cssPoint(e);
    const p = toImage(css);
    if (!d) {
      if (tool === 'eraser') setHover(p);
      if (tool === 'crop' && cropDraft && stageRef.current) {
        const handle = cropHandleAt(cropDraft, p, HANDLE_PX / view.scale);
        stageRef.current.dataset.handle = handle ?? '';
      }
      return;
    }
    if (!doc || !shown) return;
    switch (d.kind) {
      case 'pan':
        setFit(false);
        setView({ scale: d.view.scale, tx: d.view.tx + css.x - d.start.x, ty: d.view.ty + css.y - d.start.y });
        break;
      case 'stroke': {
        if (d.snap) {
          d.points = snappedStroke(d.snap, d.start, p);
        } else {
          // Coalesced events carry every sample the pointer produced since the last frame.
          const native = e.nativeEvent;
          const samples = typeof native.getCoalescedEvents === 'function' ? native.getCoalescedEvents() : [];
          const min = 0.5 / view.scale;
          for (const s of samples.length ? samples : [native]) {
            const q = toImage(cssPoint(s));
            const last = d.points[d.points.length - 1];
            if (Math.hypot(q.x - last.x, q.y - last.y) >= min) d.points.push(q);
          }
        }
        paintLive();
        break;
      }
      case 'shape':
        d.to = e.shiftKey ? constrainShape(d.type, d.from, p) : p;
        paintLive();
        break;
      case 'erase': {
        for (const id of opsAlong(doc.present, d.last, p, ERASER_PX / view.scale)) d.ids.add(id);
        d.last = p;
        setHover(p);
        if (d.ids.size !== (erasing?.size ?? 0)) setErasing(new Set(d.ids));
        break;
      }
      case 'crop': {
        const bounds = fullRect(doc);
        setCropDraft(d.handle === 'new' ? clampRect(normalizeRect(d.grab, p), bounds) : dragCrop(d.start, d.handle, d.grab, p, bounds));
        break;
      }
      case 'ruler-move':
        setRuler({ ...d.start, cx: d.start.cx + p.x - d.grab.x, cy: d.start.cy + p.y - d.grab.y });
        break;
      case 'ruler-rotate':
        setRuler((r) => {
          if (!r) return r;
          let angle = Math.atan2(p.y - r.cy, p.x - r.cx) + (d.flip ? Math.PI : 0);
          if (e.shiftKey) angle = Math.round(angle / (Math.PI / 12)) * (Math.PI / 12);
          return { ...r, angle };
        });
        break;
    }
  };

  const endDrag = (e: ReactPointerEvent<HTMLDivElement>, commitDrag: boolean) => {
    const d = dragRef.current;
    if (!d) return;
    dragRef.current = null;
    stageRef.current?.releasePointerCapture?.(e.pointerId);
    if (stageRef.current) stageRef.current.dataset.pan = spaceRef.current ? 'ready' : '';
    if (d.kind === 'erase') {
      if (commitDrag && d.ids.size) setDoc((cur) => cur && removeOps(cur, d.ids));
      setErasing(null);
      return;
    }
    const op = liveOp(d);
    if (!op) return;
    // A click without a drag leaves a dot for strokes, but a shape needs some size to exist.
    const tooSmall = d.kind === 'shape' && Math.hypot(d.to.x - d.from.x, d.to.y - d.from.y) * view.scale < 3;
    if (commitDrag && !tooSmall) setDoc((cur) => cur && addOp(cur, op));
    else if (shown && liveRef.current) renderer.drawLive(liveRef.current, null, shown, view);
  };

  // ── Actions ───────────────────────────────────────────────────────────────────────────────
  const run = async (work: () => Promise<Status | null>): Promise<boolean> => {
    if (busyRef.current) return false;
    busyRef.current = true;
    setBusy(true);
    try {
      const done = await work();
      if (done) setStatus(done);
      return true;
    } catch (e) {
      setStatus({ tone: 'error', text: errorMessage(e) });
      return false;
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  const flatten = (d: EditorDoc) => {
    if (!image) throw new Error('The image is still loading.');
    return renderer.flatten(image, d);
  };
  const writeSnip = async () => {
    if (!doc || snipId === null) return;
    const next = await api.saveSnipEdit(snipId, await flatten(doc));
    if (next) setSnip(next);
    const origin = visibleRect(doc);
    setSaved(doc.present);
    setSavedOrigin({ x: origin.x, y: origin.y });
  };
  /** Actions that hand the file to something else first make sure the file has the edits. */
  const writeIfDirty = async () => {
    if (dirty) await writeSnip();
  };

  const save = () => run(async () => {
    await writeSnip();
    return { tone: 'ok', text: 'Saved' };
  });
  const copyImage = () => run(async () => {
    if (!doc || snipId === null) return null;
    await api.copySnip(snipId, await flatten(doc));
    return { tone: 'ok', text: 'Image copied' };
  });
  const saveAs = (format: ImageFormat) => run(async () => {
    if (!doc || snipId === null) return null;
    const path = await api.exportSnip(snipId, format, await flatten(doc));
    return path ? { tone: 'ok', text: `Saved to ${path}` } : null;
  });
  const openWith = () => run(async () => {
    if (snipId === null) return null;
    await writeIfDirty();
    await api.openWith(snipId);
    return null;
  });
  const pin = () => run(async () => {
    if (snipId === null) return null;
    await writeIfDirty();
    await api.pinSnip(snipId);
    return { tone: 'ok', text: 'Pinned to screen' };
  });
  const askAi = () => run(async () => {
    if (snipId === null) return null;
    await writeIfDirty();
    await api.askAiSnip(snipId);
    return null;
  });
  const copyAllText = () => run(async () => {
    if (snipId === null) return null;
    let text: string;
    try {
      text = (await api.ocrSnip(snipId)).text.trim();
    } catch (e) {
      return { tone: 'error', text: `Text recognition is unavailable. ${errorMessage(e)}` };
    }
    if (!text) return { tone: 'info', text: 'No text found in this snip' };
    await api.copyText(text);
    return { tone: 'ok', text: 'Text copied' };
  });

  const detect = () => {
    if (snipId === null) return;
    setPii({ status: 'loading' });
    setPiiOrigin(savedOrigin);
    api.detectPii(snipId).then(
      (items) => setPii({ status: 'ready', items, picked: items.map(() => true) }),
      (e) => setPii({ status: 'error', message: errorMessage(e) }),
    );
  };
  const applyRedactions = () => {
    if (pii?.status !== 'ready' || !doc) return;
    const rects = pii.items.filter((_, i) => pii.picked[i]).map((item) => item.rect);
    setDoc(addOps(doc, redactionOps(rects, piiOrigin)));
    setPii(null);
    setStatus({ tone: 'ok', text: rects.length === 1 ? 'Redacted 1 item' : `Redacted ${rects.length} items` });
  };

  const requestClose = () => {
    if (dirty) setGuard(true);
    else void closeOwnWindow();
  };
  // Alt+F4 and the taskbar's Close go through the same unsaved-changes guard.
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  useEffect(() => onOwnCloseRequest(() => {
    if (dirtyRef.current) setGuard(true);
    return !dirtyRef.current;
  }), []);
  const saveAndClose = async () => {
    if (await run(async () => {
      await writeSnip();
      return null;
    })) await closeOwnWindow();
  };

  // ── Keyboard and wheel ────────────────────────────────────────────────────────────────────
  const onKeyDown = (e: KeyboardEvent) => {
    if (!doc || guard) return;
    const key = e.key.toLowerCase();
    if (e.ctrlKey || e.metaKey) {
      if (key === 'z') (e.shiftKey ? doRedo : doUndo)();
      else if (key === 'y') doRedo();
      else if (key === 's') void save();
      else if (key === 'c') {
        // Leave the normal copy alone when there is text to copy.
        if (isTextEntry(e.target) || window.getSelection()?.toString()) return;
        void copyImage();
      } else if (key === '0') setFit(true);
      else if (key === '1') zoomTo100();
      else if (key === '=' || key === '+') zoomBy(1.25);
      else if (key === '-') zoomBy(0.8);
      else return;
      e.preventDefault();
      return;
    }
    if (isTextEntry(e.target)) return;
    if (e.key === 'Escape') {
      if (tool === 'crop') leaveTool();
      else if (pii) setPii(null);
      return;
    }
    if (e.code === 'Space' && !(e.target instanceof HTMLButtonElement) && !isFormControl(e.target)) {
      e.preventDefault();
      spaceRef.current = true;
      if (stageRef.current && !dragRef.current) stageRef.current.dataset.pan = 'ready';
      return;
    }
    if (isFormControl(e.target)) return;
    const arrow = ARROWS[e.key];
    if (arrow && tool === 'crop' && cropDraft) {
      e.preventDefault();
      const step = e.altKey ? 1 : 10;
      const bounds = fullRect(doc);
      const corner = { x: cropDraft.x + cropDraft.w, y: cropDraft.y + cropDraft.h };
      setCropDraft(e.shiftKey
        ? dragCrop(cropDraft, 'se', corner, { x: corner.x + arrow.x * step, y: corner.y + arrow.y * step }, bounds)
        : dragCrop(cropDraft, 'move', { x: 0, y: 0 }, { x: arrow.x * step, y: arrow.y * step }, bounds));
      return;
    }
    if (arrow && tool === 'ruler' && ruler) {
      e.preventDefault();
      const step = e.altKey ? 1 : 10;
      setRuler({ ...ruler, cx: ruler.cx + arrow.x * step, cy: ruler.cy + arrow.y * step });
      return;
    }
    if ((e.key === '[' || e.key === ']') && ruler) {
      const turn = ((e.shiftKey ? 15 : 1) * Math.PI) / 180;
      setRuler({ ...ruler, angle: ruler.angle + (e.key === ']' ? turn : -turn) });
      return;
    }
    if (e.altKey) return;
    if (e.key === 'Enter' && tool === 'crop' && !(e.target instanceof HTMLButtonElement)) {
      applyCrop();
      return;
    }
    const match = TOOLS.find((t) => t.key.toLowerCase() === key);
    if (match) selectTool(match.id);
  };

  const onWheel = (e: WheelEvent) => {
    e.preventDefault();
    const css = cssPoint(e);
    if (e.ctrlKey) {
      zoomBy(Math.exp(-e.deltaY * 0.0015), css);
      return;
    }
    if (ruler && pointInRuler(ruler, toImage(css))) {
      const turn = (Math.sign(e.deltaY) * (e.shiftKey ? 5 : 1) * Math.PI) / 180;
      setRuler({ ...ruler, angle: ruler.angle + turn });
      return;
    }
    setFit(false);
    setView((v) => ({ ...v, tx: v.tx - (e.shiftKey ? e.deltaY : e.deltaX), ty: v.ty - (e.shiftKey ? 0 : e.deltaY) }));
  };

  // Window-level listeners read the newest handlers through a ref, so they are attached once.
  const handlers = useRef({ onKeyDown, onWheel });
  handlers.current = { onKeyDown, onWheel };
  useEffect(() => {
    const stage = stageRef.current;
    const down = (e: KeyboardEvent) => handlers.current.onKeyDown(e);
    const up = (e: KeyboardEvent) => {
      if (e.code !== 'Space') return;
      spaceRef.current = false;
      if (stage && dragRef.current?.kind !== 'pan') stage.dataset.pan = '';
    };
    // React's wheel listeners are passive; zooming has to cancel the browser's own Ctrl+wheel zoom.
    const wheel = (e: WheelEvent) => handlers.current.onWheel(e);
    window.addEventListener('keydown', down);
    window.addEventListener('keyup', up);
    stage?.addEventListener('wheel', wheel, { passive: false });
    return () => {
      window.removeEventListener('keydown', down);
      window.removeEventListener('keyup', up);
      stage?.removeEventListener('wheel', wheel);
    };
  }, []);

  // ── Render ────────────────────────────────────────────────────────────────────────────────
  const ready = doc !== null && image !== null;
  const outSize = doc ? flattenSize(doc) : null;
  const when = snip ? new Date(snip.createdAt).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }) : '';
  const off = !ready || busy;

  return (
    <div className="island ed">
      <header className="ed-head">
        <div className="ed-title" data-tauri-drag-region>
          <h1 data-tauri-drag-region>Edit snip</h1>
          {dirty && <span className="ed-dot" role="img" aria-label="Unsaved changes" />}
          {outSize && <span className="meta" data-tauri-drag-region>{outSize.width} × {outSize.height}</span>}
          {when && <span className="meta faint" data-tauri-drag-region>{when}</span>}
        </div>
        <div className="ed-actions">
          <IconButton tip="Copy all text" disabled={off} onClick={() => void copyAllText()}><ScanText size={18} /></IconButton>
          <IconButton tip="Quick redact" disabled={off} pressed={pii !== null} onClick={() => (pii ? setPii(null) : detect())}><EyeOff size={18} /></IconButton>
          <span className="ed-sep" aria-hidden="true" />
          <IconButton tip="Copy image" shortcut="Ctrl+C" disabled={off} onClick={() => void copyImage()}><Copy size={18} /></IconButton>
          <SaveAsMenu disabled={off} onPick={(format) => void saveAs(format)} />
          <IconButton tip="Open with" disabled={off} onClick={() => void openWith()}><ExternalLink size={18} /></IconButton>
          <IconButton tip="Pin to screen" disabled={off} onClick={() => void pin()}><Pin size={18} /></IconButton>
          <IconButton tip="Ask AI" disabled={off} onClick={() => void askAi()}><Sparkles size={18} /></IconButton>
          <Button variant={guard ? 'plain' : 'primary'} disabled={off} onClick={() => void save()}>Save</Button>
          <IconButton tip="Close" variant="danger" onClick={requestClose}><X size={18} /></IconButton>
        </div>
      </header>

      <div className="ed-bar" role="toolbar" aria-label="Markup tools">
        <div className="ed-tools">
          {TOOLS.map((t) => {
            const Icon = TOOL_ICON[t.id];
            return (
              <IconButton key={t.id} tip={t.label} shortcut={t.key} disabled={!ready} pressed={tool === t.id} className={t.id === 'ruler' && ruler ? 'ed-tool-on' : ''} onClick={() => selectTool(t.id)}>
                <Icon size={18} />
              </IconButton>
            );
          })}
          <span className="ed-sep" aria-hidden="true" />
          <IconButton tip="Undo" shortcut="Ctrl+Z" disabled={!doc || !canUndo(doc)} onClick={doUndo}><Undo2 size={18} /></IconButton>
          <IconButton tip="Redo" shortcut="Ctrl+Y" disabled={!doc || !canRedo(doc)} onClick={doRedo}><Redo2 size={18} /></IconButton>
        </div>
        <ToolOptions tool={tool} pen={pen} marker={marker} onPen={setPen} onMarker={setMarker} cropDraft={cropDraft} onApplyCrop={applyCrop} onCancelCrop={leaveTool} onHideRuler={hideRuler} />
        <div className="ed-zoom">
          <IconButton tip="Zoom out" shortcut="Ctrl+Minus" size="sm" disabled={!ready} onClick={() => zoomBy(0.8)}><ZoomOut size={16} /></IconButton>
          <button type="button" className="ed-zoom-value" disabled={!ready} aria-label={`Zoom ${zoomPercent} percent. Show actual size`} onClick={zoomTo100}>{zoomPercent}%</button>
          <IconButton tip="Zoom in" shortcut="Ctrl+Plus" size="sm" disabled={!ready} onClick={() => zoomBy(1.25)}><ZoomIn size={16} /></IconButton>
          <IconButton tip="Fit to window" shortcut="Ctrl+0" size="sm" disabled={!ready} pressed={fit} onClick={() => setFit(true)}><Maximize size={16} /></IconButton>
        </div>
      </div>

      <div className="ed-body">
        <div
          ref={stageRef}
          className="ed-stage"
          role="application"
          aria-label="Snip canvas"
          tabIndex={0}
          data-tool={tool}
          onPointerDown={onPointerDown}
          onPointerMove={onPointerMove}
          onPointerUp={(e) => endDrag(e, true)}
          onPointerCancel={(e) => endDrag(e, false)}
          onPointerLeave={() => setHover(null)}
          onAuxClick={(e) => e.preventDefault()}
        >
          <canvas ref={sceneRef} className="ed-canvas" />
          <canvas ref={liveRef} className="ed-canvas" />
          <canvas ref={chromeRef} className="ed-canvas" />
          {!ready && (
            <div className="ed-stage-state" role={loadError ? 'alert' : 'status'}>
              {loadError ? (
                <>
                  <strong>This snip could not be opened</strong>
                  <span className="muted selectable">{loadError}</span>
                </>
              ) : (
                <Spinner label="Opening snip" />
              )}
            </div>
          )}
        </div>
        {pii && (
          <RedactPanel
            state={pii}
            onToggle={(i) => setPii((s) => (s?.status === 'ready' ? { ...s, picked: s.picked.map((v, at) => (at === i ? !v : v)) } : s))}
            onApply={applyRedactions}
            onRetry={detect}
            onClose={() => setPii(null)}
          />
        )}
      </div>

      <footer className="ed-foot">
        <span className="meta ed-foot-hint">Text recognition runs on this PC. Nothing is uploaded.</span>
        <span className={`meta ed-status ed-status--${status?.tone ?? 'info'}`} role="status" aria-live="polite">
          {busy ? <Spinner label="Working" /> : null}
          <span className="truncate">{status?.text ?? ''}</span>
        </span>
      </footer>

      {guard && (
        <CloseGuard
          busy={busy}
          onSave={() => void saveAndClose()}
          onDiscard={() => void closeOwnWindow()}
          onCancel={() => setGuard(false)}
        />
      )}
    </div>
  );
}
