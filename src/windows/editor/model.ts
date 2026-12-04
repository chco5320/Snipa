/**
 * The classic editor's document model: pure data and pure functions, no DOM.
 *
 * A document is the base image size plus an ordered list of operations and an optional crop
 * rectangle. Every coordinate is in **base image pixels**, crop included, so cropping never
 * moves an operation: flattening simply shifts everything by the crop origin. Undo and redo
 * are snapshots of `{ ops, crop }`; snapshots share their operation objects, so they are cheap.
 */

export interface Pt { x: number; y: number }
export interface Rect { x: number; y: number; w: number; h: number }
export interface Line { a: Pt; b: Pt }

export type StrokeType = 'pen' | 'highlighter';
export type ShapeType = 'arrow' | 'rect' | 'ellipse';
export type Tool = StrokeType | ShapeType | 'eraser' | 'ruler' | 'crop';

export interface StrokeInput { type: StrokeType; color: string; size: number; points: Pt[] }
export interface ShapeInput { type: ShapeType; color: string; size: number; from: Pt; to: Pt }
export interface RedactInput { type: 'redact'; rect: Rect }
export type OpInput = StrokeInput | ShapeInput | RedactInput;
export type Op = OpInput & { id: number };

export interface DocState { readonly ops: readonly Op[]; readonly crop: Rect | null }

export interface EditorDoc {
  readonly width: number;
  readonly height: number;
  readonly past: readonly DocState[];
  readonly present: DocState;
  readonly future: readonly DocState[];
  readonly nextId: number;
}

export function createDoc(width: number, height: number): EditorDoc {
  return { width: Math.max(1, Math.round(width)), height: Math.max(1, Math.round(height)), past: [], present: { ops: [], crop: null }, future: [], nextId: 1 };
}

function commit(doc: EditorDoc, present: DocState, nextId = doc.nextId): EditorDoc {
  return { ...doc, past: [...doc.past, doc.present], present, future: [], nextId };
}

/** Append one operation as one undo step. */
export function addOp(doc: EditorDoc, input: OpInput): EditorDoc {
  return addOps(doc, [input]);
}

/** Append several operations as a single undo step (Quick redact). Empty input changes nothing. */
export function addOps(doc: EditorDoc, inputs: readonly OpInput[]): EditorDoc {
  if (inputs.length === 0) return doc;
  const ops = inputs.map((input, i) => ({ ...input, id: doc.nextId + i }) as Op);
  return commit(doc, { ...doc.present, ops: [...doc.present.ops, ...ops] }, doc.nextId + ops.length);
}

/** Remove whole operations (one eraser gesture) as a single undo step. */
export function removeOps(doc: EditorDoc, ids: Iterable<number>): EditorDoc {
  const gone = new Set(ids);
  const ops = doc.present.ops.filter((op) => !gone.has(op.id));
  if (ops.length === doc.present.ops.length) return doc;
  return commit(doc, { ...doc.present, ops });
}

/** Set the crop (clamped to the image, whole pixels). A crop covering the whole image clears it. */
export function setCrop(doc: EditorDoc, rect: Rect | null): EditorDoc {
  let next = rect ? clampRect(rect, fullRect(doc)) : null;
  if (next && next.x === 0 && next.y === 0 && next.w === doc.width && next.h === doc.height) next = null;
  if (sameRect(next, doc.present.crop)) return doc;
  return commit(doc, { ...doc.present, crop: next });
}

export const canUndo = (doc: EditorDoc): boolean => doc.past.length > 0;
export const canRedo = (doc: EditorDoc): boolean => doc.future.length > 0;

export function undo(doc: EditorDoc): EditorDoc {
  if (!canUndo(doc)) return doc;
  return { ...doc, past: doc.past.slice(0, -1), present: doc.past[doc.past.length - 1], future: [doc.present, ...doc.future] };
}

export function redo(doc: EditorDoc): EditorDoc {
  if (!canRedo(doc)) return doc;
  return { ...doc, past: [...doc.past, doc.present], present: doc.future[0], future: doc.future.slice(1) };
}

export const fullRect = (doc: Pick<EditorDoc, 'width' | 'height'>): Rect => ({ x: 0, y: 0, w: doc.width, h: doc.height });

/** The part of the base image that is kept: the crop, or everything. */
export function visibleRect(doc: EditorDoc): Rect {
  return doc.present.crop ?? fullRect(doc);
}

/** Pixel size of the exported image: always native resolution, never screen zoom. */
export function flattenSize(doc: EditorDoc): { width: number; height: number } {
  const r = visibleRect(doc);
  return { width: r.w, height: r.h };
}

/** Where a base image point lands in the flattened export. */
export function toFlattened(doc: EditorDoc, p: Pt): Pt {
  const r = visibleRect(doc);
  return { x: p.x - r.x, y: p.y - r.y };
}

// ── Geometry ────────────────────────────────────────────────────────────────────────────────

export function sameRect(a: Rect | null, b: Rect | null): boolean {
  if (a === null || b === null) return a === b;
  return a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;
}

export function normalizeRect(from: Pt, to: Pt): Rect {
  return { x: Math.min(from.x, to.x), y: Math.min(from.y, to.y), w: Math.abs(to.x - from.x), h: Math.abs(to.y - from.y) };
}

/** Intersect with `bounds` and snap to whole pixels, keeping at least one pixel. */
export function clampRect(rect: Rect, bounds: Rect): Rect {
  const x0 = Math.min(Math.max(Math.round(rect.x), bounds.x), bounds.x + bounds.w - 1);
  const y0 = Math.min(Math.max(Math.round(rect.y), bounds.y), bounds.y + bounds.h - 1);
  const x1 = Math.min(Math.max(Math.round(rect.x + rect.w), x0 + 1), bounds.x + bounds.w);
  const y1 = Math.min(Math.max(Math.round(rect.y + rect.h), y0 + 1), bounds.y + bounds.h);
  return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
}

export function distToSegment(p: Pt, a: Pt, b: Pt): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const len2 = dx * dx + dy * dy;
  const t = len2 === 0 ? 0 : Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / len2));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

function distToPolyline(p: Pt, points: readonly Pt[]): number {
  if (points.length === 0) return Infinity;
  if (points.length === 1) return Math.hypot(p.x - points[0].x, p.y - points[0].y);
  let best = Infinity;
  for (let i = 1; i < points.length; i++) best = Math.min(best, distToSegment(p, points[i - 1], points[i]));
  return best;
}

/** Distance from `p` to the outline of an axis-aligned rectangle (0 on the outline). */
function distToRectOutline(p: Pt, r: Rect): number {
  const dx = Math.max(r.x - p.x, 0, p.x - (r.x + r.w));
  const dy = Math.max(r.y - p.y, 0, p.y - (r.y + r.h));
  if (dx > 0 || dy > 0) return Math.hypot(dx, dy);
  return Math.min(p.x - r.x, r.x + r.w - p.x, p.y - r.y, r.y + r.h - p.y);
}

/** Radial distance from `p` to an ellipse outline: exact for circles, a close bound otherwise. */
function distToEllipseOutline(p: Pt, r: Rect): number {
  const rx = r.w / 2;
  const ry = r.h / 2;
  const c = { x: r.x + rx, y: r.y + ry };
  if (rx < 0.5 || ry < 0.5) return distToSegment(p, { x: r.x, y: r.y }, { x: r.x + r.w, y: r.y + r.h });
  const d = Math.hypot((p.x - c.x) / rx, (p.y - c.y) / ry);
  if (d === 0) return Math.min(rx, ry);
  return Math.hypot(p.x - c.x, p.y - c.y) * Math.abs(1 - 1 / d);
}

/** Does an eraser of `radius` centred on `p` touch this operation's ink? */
export function hitTestOp(op: OpInput, p: Pt, radius: number): boolean {
  switch (op.type) {
    case 'pen':
    case 'highlighter':
      return distToPolyline(p, op.points) <= radius + op.size / 2;
    case 'arrow':
      // The head is wider than the shaft, so the arrow is a little easier to hit.
      return distToSegment(p, op.from, op.to) <= radius + op.size * 1.5;
    case 'rect':
      return distToRectOutline(p, normalizeRect(op.from, op.to)) <= radius + op.size / 2;
    case 'ellipse':
      return distToEllipseOutline(p, normalizeRect(op.from, op.to)) <= radius + op.size / 2;
    case 'redact':
      return p.x >= op.rect.x - radius && p.x <= op.rect.x + op.rect.w + radius && p.y >= op.rect.y - radius && p.y <= op.rect.y + op.rect.h + radius;
  }
}

/** Ids of every operation the eraser touches at `p`. */
export function opsAt(state: DocState, p: Pt, radius: number): number[] {
  return state.ops.filter((op) => hitTestOp(op, p, radius)).map((op) => op.id);
}

/** Ids touched while the eraser moves from `a` to `b` (sampled so fast moves cannot skip thin ink). */
export function opsAlong(state: DocState, a: Pt, b: Pt, radius: number): number[] {
  const steps = Math.max(1, Math.ceil(Math.hypot(b.x - a.x, b.y - a.y) / Math.max(1, radius / 2)));
  const hit = new Set<number>();
  for (let i = 0; i <= steps; i++) {
    const t = i / steps;
    for (const id of opsAt(state, { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t }, radius)) hit.add(id);
  }
  return [...hit];
}

/** Shift held: squares and circles for boxes, 45 degree steps for arrows. */
export function constrainShape(type: ShapeType, from: Pt, to: Pt): Pt {
  const dx = to.x - from.x;
  const dy = to.y - from.y;
  if (type === 'arrow') {
    const step = Math.PI / 4;
    const angle = Math.round(Math.atan2(dy, dx) / step) * step;
    const len = Math.hypot(dx, dy);
    return { x: from.x + Math.cos(angle) * len, y: from.y + Math.sin(angle) * len };
  }
  const side = Math.max(Math.abs(dx), Math.abs(dy));
  return { x: from.x + (dx < 0 ? -side : side), y: from.y + (dy < 0 ? -side : side) };
}

// ── Crop handles ────────────────────────────────────────────────────────────────────────────

export type CropHandle = 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w' | 'move';

/** Which crop handle is under `p` (`tolerance` in image pixels), or null outside the rectangle. */
export function cropHandleAt(rect: Rect, p: Pt, tolerance: number): CropHandle | null {
  const left = Math.abs(p.x - rect.x) <= tolerance;
  const right = Math.abs(p.x - (rect.x + rect.w)) <= tolerance;
  const top = Math.abs(p.y - rect.y) <= tolerance;
  const bottom = Math.abs(p.y - (rect.y + rect.h)) <= tolerance;
  const inX = p.x >= rect.x - tolerance && p.x <= rect.x + rect.w + tolerance;
  const inY = p.y >= rect.y - tolerance && p.y <= rect.y + rect.h + tolerance;
  if (!inX || !inY) return null;
  if (top && left) return 'nw';
  if (top && right) return 'ne';
  if (bottom && left) return 'sw';
  if (bottom && right) return 'se';
  if (top) return 'n';
  if (bottom) return 's';
  if (left) return 'w';
  if (right) return 'e';
  return 'move';
}

/** Drag a crop handle to `p`. `start` is the rectangle when the drag began, `grab` where it began. */
export function dragCrop(start: Rect, handle: CropHandle, grab: Pt, p: Pt, bounds: Rect, minSize = 8): Rect {
  const min = Math.min(minSize, bounds.w, bounds.h);
  if (handle === 'move') {
    const x = Math.min(Math.max(start.x + p.x - grab.x, bounds.x), bounds.x + bounds.w - start.w);
    const y = Math.min(Math.max(start.y + p.y - grab.y, bounds.y), bounds.y + bounds.h - start.h);
    return { x: Math.round(x), y: Math.round(y), w: start.w, h: start.h };
  }
  let x0 = start.x;
  let y0 = start.y;
  let x1 = start.x + start.w;
  let y1 = start.y + start.h;
  const px = Math.min(Math.max(p.x, bounds.x), bounds.x + bounds.w);
  const py = Math.min(Math.max(p.y, bounds.y), bounds.y + bounds.h);
  if (handle.includes('w')) x0 = Math.min(px, x1 - min);
  if (handle.includes('e')) x1 = Math.max(px, x0 + min);
  if (handle.includes('n')) y0 = Math.min(py, y1 - min);
  if (handle.includes('s')) y1 = Math.max(py, y0 + min);
  return clampRect({ x: x0, y: y0, w: x1 - x0, h: y1 - y0 }, bounds);
}

// ── Ruler ───────────────────────────────────────────────────────────────────────────────────

/** The on-canvas ruler: a rotated bar. It is a drawing aid, not part of the document. */
export interface Ruler { cx: number; cy: number; angle: number; length: number; width: number }

export function defaultRuler(visible: Rect): Ruler {
  return {
    cx: visible.x + visible.w / 2,
    cy: visible.y + visible.h / 2,
    angle: 0,
    length: Math.max(visible.w, visible.h) * 0.8,
    width: Math.min(160, Math.max(36, Math.min(visible.w, visible.h) * 0.14)),
  };
}

/** `p` in the ruler's own frame: x along its length, y across it, origin at its centre. */
export function toRulerSpace(ruler: Ruler, p: Pt): Pt {
  const dx = p.x - ruler.cx;
  const dy = p.y - ruler.cy;
  const cos = Math.cos(ruler.angle);
  const sin = Math.sin(ruler.angle);
  return { x: dx * cos + dy * sin, y: -dx * sin + dy * cos };
}

export function fromRulerSpace(ruler: Ruler, p: Pt): Pt {
  const cos = Math.cos(ruler.angle);
  const sin = Math.sin(ruler.angle);
  return { x: ruler.cx + p.x * cos - p.y * sin, y: ruler.cy + p.x * sin + p.y * cos };
}

export function pointInRuler(ruler: Ruler, p: Pt): boolean {
  const l = toRulerSpace(ruler, p);
  return Math.abs(l.x) <= ruler.length / 2 && Math.abs(l.y) <= ruler.width / 2;
}

/** The two rotate grips, one at each end of the ruler. */
export function rulerGrips(ruler: Ruler): [Pt, Pt] {
  const inset = ruler.width / 2;
  return [fromRulerSpace(ruler, { x: -ruler.length / 2 + inset, y: 0 }), fromRulerSpace(ruler, { x: ruler.length / 2 - inset, y: 0 })];
}

/**
 * The straight line a stroke starting at `p` should follow, or null when `p` is not just outside
 * one of the ruler's long edges. The line sits `offset` away from the edge (half the stroke
 * width) so the ink hugs the ruler instead of running under it.
 */
export function rulerSnapLine(ruler: Ruler, p: Pt, threshold: number, offset = 0): Line | null {
  const l = toRulerSpace(ruler, p);
  const outside = Math.abs(l.y) - ruler.width / 2;
  if (outside < 0 || outside > threshold || Math.abs(l.x) > ruler.length / 2 + threshold) return null;
  const y = (l.y < 0 ? -1 : 1) * (ruler.width / 2 + offset);
  return { a: fromRulerSpace(ruler, { x: -ruler.length / 2, y }), b: fromRulerSpace(ruler, { x: ruler.length / 2, y }) };
}

/** Orthogonal projection of `p` onto the infinite line through `line`. */
export function projectOnLine(line: Line, p: Pt): Pt {
  const dx = line.b.x - line.a.x;
  const dy = line.b.y - line.a.y;
  const len2 = dx * dx + dy * dy;
  if (len2 === 0) return { ...line.a };
  const t = ((p.x - line.a.x) * dx + (p.y - line.a.y) * dy) / len2;
  return { x: line.a.x + t * dx, y: line.a.y + t * dy };
}

/** Points of a ruler-guided stroke: a straight segment from where it started to the pen now. */
export function snappedStroke(line: Line, start: Pt, current: Pt): Pt[] {
  return [projectOnLine(line, start), projectOnLine(line, current)];
}

// ── Redaction ───────────────────────────────────────────────────────────────────────────────

/**
 * Black boxes for detected PII. `rects` are in the pixel space of the image OCR ran on (the
 * snip as last saved); `savedOrigin` is where that image's top-left sits in the base image, so
 * boxes stay aligned after a crop has been saved. Boxes grow by `pad` to cover glyph edges.
 */
export function redactionOps(rects: readonly Rect[], savedOrigin: Pt, pad = 2): RedactInput[] {
  return rects.map((r) => {
    const x0 = Math.floor(r.x + savedOrigin.x - pad);
    const y0 = Math.floor(r.y + savedOrigin.y - pad);
    const x1 = Math.ceil(r.x + r.w + savedOrigin.x + pad);
    const y1 = Math.ceil(r.y + r.h + savedOrigin.y + pad);
    return { type: 'redact', rect: { x: x0, y: y0, w: x1 - x0, h: y1 - y0 } };
  });
}
