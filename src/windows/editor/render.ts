/**
 * The thin canvas layer under the classic editor. The component never touches a 2D context:
 * it hands state to an `EditorRenderer`, so tests can swap in a stub (jsdom has no canvas) and
 * the same drawing code paints the screen and the flattened export.
 */
import { type DocState, type EditorDoc, flattenSize, normalizeRect, type OpInput, type Pt, type Rect, type Ruler, rulerGrips, visibleRect } from './model';

export interface LoadedImage { source: CanvasImageSource | null; width: number; height: number }

/** Base image pixels to CSS pixels of the stage: `screen = image * scale + (tx, ty)`. */
export interface ViewTransform { scale: number; tx: number; ty: number }

/** Theme values the chrome layer needs; read from the tokens by the component. */
export interface ChromePalette { accent: string; text: string; muted: string; surface: string; scrim: string; alert: string; font: string }

export interface PiiBox { rect: Rect; active: boolean }

/** Everything drawn above the image that is not part of the document. */
export interface Chrome {
  visible: Rect;
  /** The crop being adjusted while the crop tool is active. */
  cropDraft: Rect | null;
  ruler: Ruler | null;
  pii: readonly PiiBox[];
  eraser: { at: Pt; radius: number } | null;
}

export interface EditorRenderer {
  loadImage(url: string): Promise<LoadedImage>;
  /** The image and every committed operation, clipped to `visible`. `hidden` ops are skipped. */
  drawScene(canvas: HTMLCanvasElement, image: LoadedImage, state: DocState, visible: Rect, view: ViewTransform, hidden?: ReadonlySet<number>): void;
  /** The stroke or shape in progress (null clears). `scene` lets blended ink preview exactly. */
  drawLive(canvas: HTMLCanvasElement, op: OpInput | null, visible: Rect, view: ViewTransform, scene?: HTMLCanvasElement | null): void;
  drawChrome(canvas: HTMLCanvasElement, chrome: Chrome, view: ViewTransform, palette: ChromePalette): void;
  /** The document at native resolution as base64 PNG (no `data:` prefix). */
  flatten(image: LoadedImage, doc: EditorDoc): Promise<string>;
}

/** Redaction boxes are opaque black whatever the theme: they are part of the exported image. */
export const REDACT_INK = '#000000';

function loadElement(url: string, cors: boolean): Promise<HTMLImageElement> {
  return new Promise((resolve, reject) => {
    const img = new Image();
    if (cors) img.crossOrigin = 'anonymous';
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error('The image could not be loaded'));
    img.src = url;
  });
}

/**
 * Load with CORS so the canvas stays exportable; if the server refuses, load plainly so the
 * image can at least be viewed (flattening then reports a clear error).
 */
async function loadImage(url: string): Promise<LoadedImage> {
  let img: HTMLImageElement;
  try {
    img = await loadElement(url, true);
  } catch {
    img = await loadElement(url, false);
  }
  return { source: img, width: img.naturalWidth, height: img.naturalHeight };
}

/** Match the backing store to the element's CSS size and return a context in device pixels. */
function prepare(canvas: HTMLCanvasElement): { ctx: CanvasRenderingContext2D; dpr: number } | null {
  const dpr = window.devicePixelRatio || 1;
  const w = Math.max(1, Math.round(canvas.clientWidth * dpr));
  const h = Math.max(1, Math.round(canvas.clientHeight * dpr));
  if (canvas.width !== w) canvas.width = w;
  if (canvas.height !== h) canvas.height = h;
  const ctx = canvas.getContext('2d');
  if (!ctx) return null;
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.clearRect(0, 0, w, h);
  return { ctx, dpr };
}

function imageSpace(ctx: CanvasRenderingContext2D, view: ViewTransform, dpr: number, clip: Rect): void {
  ctx.setTransform(dpr * view.scale, 0, 0, dpr * view.scale, dpr * view.tx, dpr * view.ty);
  ctx.beginPath();
  ctx.rect(clip.x, clip.y, clip.w, clip.h);
  ctx.clip();
}

function tracePath(ctx: CanvasRenderingContext2D, points: readonly Pt[]): void {
  ctx.beginPath();
  ctx.moveTo(points[0].x, points[0].y);
  if (points.length === 1) {
    // A tap leaves a dot: a zero-length line still paints its caps.
    ctx.lineTo(points[0].x + 0.01, points[0].y);
    return;
  }
  // Curve through the midpoints so fast, sparse samples still read as a smooth line.
  for (let i = 1; i < points.length - 1; i++) {
    const mid = { x: (points[i].x + points[i + 1].x) / 2, y: (points[i].y + points[i + 1].y) / 2 };
    ctx.quadraticCurveTo(points[i].x, points[i].y, mid.x, mid.y);
  }
  const last = points[points.length - 1];
  ctx.lineTo(last.x, last.y);
}

/** Paint one operation in image space. Used for the screen, the live preview and the export. */
export function drawOp(ctx: CanvasRenderingContext2D, op: OpInput): void {
  ctx.save();
  switch (op.type) {
    case 'pen': {
      ctx.strokeStyle = op.color;
      ctx.lineWidth = op.size;
      ctx.lineCap = 'round';
      ctx.lineJoin = 'round';
      tracePath(ctx, op.points);
      ctx.stroke();
      break;
    }
    case 'highlighter': {
      ctx.strokeStyle = op.color;
      ctx.lineWidth = op.size;
      ctx.lineCap = 'square';
      ctx.lineJoin = 'round';
      tracePath(ctx, op.points);
      // Multiply keeps dark text crisp under the ink; a light plain pass on top keeps the
      // mark visible on dark screenshots, where multiply alone would vanish.
      ctx.globalCompositeOperation = 'multiply';
      ctx.globalAlpha = 0.85;
      ctx.stroke();
      ctx.globalCompositeOperation = 'source-over';
      ctx.globalAlpha = 0.2;
      ctx.stroke();
      break;
    }
    case 'arrow': {
      const len = Math.hypot(op.to.x - op.from.x, op.to.y - op.from.y);
      if (len < 0.5) break;
      const ux = (op.to.x - op.from.x) / len;
      const uy = (op.to.y - op.from.y) / len;
      const head = Math.min(len, Math.max(10, op.size * 4));
      const half = head * 0.42;
      const neck = { x: op.to.x - ux * head, y: op.to.y - uy * head };
      ctx.strokeStyle = op.color;
      ctx.fillStyle = op.color;
      ctx.lineWidth = op.size;
      ctx.lineCap = 'round';
      ctx.beginPath();
      ctx.moveTo(op.from.x, op.from.y);
      // Stop the shaft inside the head so its round cap never pokes past the tip.
      ctx.lineTo(op.to.x - ux * head * 0.6, op.to.y - uy * head * 0.6);
      ctx.stroke();
      ctx.beginPath();
      ctx.moveTo(op.to.x, op.to.y);
      ctx.lineTo(neck.x - uy * half, neck.y + ux * half);
      ctx.lineTo(neck.x + uy * half, neck.y - ux * half);
      ctx.closePath();
      ctx.fill();
      break;
    }
    case 'rect': {
      const r = normalizeRect(op.from, op.to);
      ctx.strokeStyle = op.color;
      ctx.lineWidth = op.size;
      ctx.lineJoin = 'round';
      ctx.strokeRect(r.x, r.y, r.w, r.h);
      break;
    }
    case 'ellipse': {
      const r = normalizeRect(op.from, op.to);
      ctx.strokeStyle = op.color;
      ctx.lineWidth = op.size;
      ctx.beginPath();
      ctx.ellipse(r.x + r.w / 2, r.y + r.h / 2, r.w / 2, r.h / 2, 0, 0, Math.PI * 2);
      ctx.stroke();
      break;
    }
    case 'redact': {
      ctx.fillStyle = REDACT_INK;
      ctx.fillRect(op.rect.x, op.rect.y, op.rect.w, op.rect.h);
      break;
    }
  }
  ctx.restore();
}

function drawScene(canvas: HTMLCanvasElement, image: LoadedImage, state: DocState, visible: Rect, view: ViewTransform, hidden?: ReadonlySet<number>): void {
  const p = prepare(canvas);
  if (!p) return;
  const { ctx, dpr } = p;
  ctx.save();
  imageSpace(ctx, view, dpr, visible);
  // Smooth when shrinking, crisp pixels when zoomed past native size.
  ctx.imageSmoothingEnabled = view.scale * dpr < 2;
  ctx.imageSmoothingQuality = 'high';
  if (image.source) ctx.drawImage(image.source, 0, 0, image.width, image.height);
  for (const op of state.ops) if (!hidden?.has(op.id)) drawOp(ctx, op);
  ctx.restore();
}

function drawLive(canvas: HTMLCanvasElement, op: OpInput | null, visible: Rect, view: ViewTransform, scene?: HTMLCanvasElement | null): void {
  const p = prepare(canvas);
  if (!p || !op) return;
  const { ctx, dpr } = p;
  // Highlighter ink blends with what is under it, so preview it over a copy of the scene:
  // the stroke then looks the same before and after it is committed.
  if (op.type === 'highlighter' && scene && scene.width === canvas.width && scene.height === canvas.height) ctx.drawImage(scene, 0, 0);
  ctx.save();
  imageSpace(ctx, view, dpr, visible);
  drawOp(ctx, op);
  ctx.restore();
}

const TICK_STEPS = [1, 2, 5, 10, 20, 50, 100, 200, 500, 1000];

function drawRuler(ctx: CanvasRenderingContext2D, ruler: Ruler, view: ViewTransform, palette: ChromePalette): void {
  const s = view.scale;
  const len = ruler.length * s;
  const wid = ruler.width * s;
  ctx.save();
  ctx.translate(ruler.cx * s + view.tx, ruler.cy * s + view.ty);
  ctx.rotate(ruler.angle);
  ctx.globalAlpha = 0.86;
  ctx.fillStyle = palette.surface;
  ctx.beginPath();
  ctx.roundRect(-len / 2, -wid / 2, len, wid, Math.min(10, wid / 4));
  ctx.fill();
  ctx.globalAlpha = 1;
  ctx.strokeStyle = palette.muted;
  ctx.lineWidth = 1;
  ctx.stroke();

  // Ticks count image pixels from the left end; the step widens as the view shrinks.
  const step = TICK_STEPS.find((t) => t * s >= 6) ?? TICK_STEPS[TICK_STEPS.length - 1];
  ctx.fillStyle = palette.muted;
  ctx.font = `11px ${palette.font}`;
  ctx.textAlign = 'center';
  ctx.textBaseline = 'middle';
  ctx.beginPath();
  for (let i = 0, x = 0; x <= ruler.length; i++, x = i * step) {
    const sx = -len / 2 + x * s;
    const tick = i % 10 === 0 ? Math.min(12, wid * 0.3) : i % 5 === 0 ? Math.min(8, wid * 0.2) : Math.min(5, wid * 0.12);
    ctx.moveTo(sx, -wid / 2);
    ctx.lineTo(sx, -wid / 2 + tick);
    ctx.moveTo(sx, wid / 2);
    ctx.lineTo(sx, wid / 2 - tick);
  }
  ctx.stroke();

  const degrees = Math.round((((ruler.angle * 180) / Math.PI) % 360 + 360) % 360);
  ctx.fillStyle = palette.text;
  ctx.font = `600 12px ${palette.font}`;
  ctx.fillText(`${degrees}°`, 0, 0);
  ctx.restore();

  for (const grip of rulerGrips(ruler)) {
    ctx.beginPath();
    ctx.arc(grip.x * s + view.tx, grip.y * s + view.ty, Math.max(5, Math.min(9, wid * 0.22)), 0, Math.PI * 2);
    ctx.fillStyle = palette.accent;
    ctx.fill();
  }
}

function drawCrop(ctx: CanvasRenderingContext2D, visible: Rect, crop: Rect, view: ViewTransform, palette: ChromePalette): void {
  const s = view.scale;
  const X = (x: number) => x * s + view.tx;
  const Y = (y: number) => y * s + view.ty;
  ctx.save();
  ctx.globalAlpha = 0.6;
  ctx.fillStyle = palette.scrim;
  ctx.beginPath();
  ctx.rect(X(visible.x), Y(visible.y), visible.w * s, visible.h * s);
  ctx.rect(X(crop.x), Y(crop.y), crop.w * s, crop.h * s);
  ctx.fill('evenodd');
  ctx.globalAlpha = 1;
  ctx.strokeStyle = palette.text;
  ctx.lineWidth = 1.5;
  ctx.strokeRect(X(crop.x), Y(crop.y), crop.w * s, crop.h * s);
  // Thirds help line the crop up with the content.
  ctx.globalAlpha = 0.35;
  ctx.lineWidth = 1;
  ctx.beginPath();
  for (const t of [1 / 3, 2 / 3]) {
    ctx.moveTo(X(crop.x + crop.w * t), Y(crop.y));
    ctx.lineTo(X(crop.x + crop.w * t), Y(crop.y + crop.h));
    ctx.moveTo(X(crop.x), Y(crop.y + crop.h * t));
    ctx.lineTo(X(crop.x + crop.w), Y(crop.y + crop.h * t));
  }
  ctx.stroke();
  ctx.globalAlpha = 1;
  const k = 5;
  for (const fx of [0, 0.5, 1]) {
    for (const fy of [0, 0.5, 1]) {
      if (fx === 0.5 && fy === 0.5) continue;
      const hx = X(crop.x + crop.w * fx);
      const hy = Y(crop.y + crop.h * fy);
      ctx.fillStyle = palette.text;
      ctx.fillRect(hx - k, hy - k, k * 2, k * 2);
      ctx.strokeStyle = palette.scrim;
      ctx.strokeRect(hx - k, hy - k, k * 2, k * 2);
    }
  }
  ctx.restore();
}

function drawChrome(canvas: HTMLCanvasElement, chrome: Chrome, view: ViewTransform, palette: ChromePalette): void {
  const p = prepare(canvas);
  if (!p) return;
  const { ctx, dpr } = p;
  // Chrome is drawn in CSS pixels so line widths and labels stay the same size at any zoom.
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  const s = view.scale;
  if (chrome.cropDraft) drawCrop(ctx, chrome.visible, chrome.cropDraft, view, palette);
  for (const box of chrome.pii) {
    const x = box.rect.x * s + view.tx;
    const y = box.rect.y * s + view.ty;
    ctx.save();
    ctx.lineWidth = 2;
    if (box.active) {
      ctx.globalAlpha = 0.18;
      ctx.fillStyle = palette.alert;
      ctx.fillRect(x, y, box.rect.w * s, box.rect.h * s);
      ctx.globalAlpha = 1;
      ctx.strokeStyle = palette.alert;
    } else {
      ctx.setLineDash([4, 4]);
      ctx.strokeStyle = palette.muted;
    }
    ctx.strokeRect(x - 1, y - 1, box.rect.w * s + 2, box.rect.h * s + 2);
    ctx.restore();
  }
  if (chrome.ruler) drawRuler(ctx, chrome.ruler, view, palette);
  if (chrome.eraser) {
    ctx.beginPath();
    ctx.arc(chrome.eraser.at.x * s + view.tx, chrome.eraser.at.y * s + view.ty, Math.max(3, chrome.eraser.radius * s), 0, Math.PI * 2);
    ctx.lineWidth = 1.5;
    ctx.strokeStyle = palette.text;
    ctx.stroke();
    ctx.lineWidth = 0.75;
    ctx.strokeStyle = palette.scrim;
    ctx.stroke();
  }
}

function blobToBase64(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(',')[1] ?? '');
    reader.onerror = () => reject(new Error('The image could not be encoded'));
    reader.readAsDataURL(blob);
  });
}

async function flatten(image: LoadedImage, doc: EditorDoc): Promise<string> {
  const { width, height } = flattenSize(doc);
  const origin = visibleRect(doc);
  const canvas = document.createElement('canvas');
  canvas.width = width;
  canvas.height = height;
  const ctx = canvas.getContext('2d');
  if (!ctx) throw new Error('This image is too large to export');
  ctx.translate(-origin.x, -origin.y);
  if (image.source) ctx.drawImage(image.source, 0, 0, image.width, image.height);
  for (const op of doc.present.ops) drawOp(ctx, op);
  const blob = await new Promise<Blob | null>((resolve, reject) => {
    try {
      canvas.toBlob(resolve, 'image/png');
    } catch (e) {
      // A canvas tainted by an image loaded without CORS refuses to export.
      reject(e instanceof Error ? e : new Error(String(e)));
    }
  });
  if (!blob) throw new Error('The image could not be encoded');
  return blobToBase64(blob);
}

/** The real renderer, backed by 2D canvases. */
export const canvasRenderer: EditorRenderer = { loadImage, drawScene, drawLive, drawChrome, flatten };
