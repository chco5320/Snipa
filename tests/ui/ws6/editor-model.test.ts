import { describe, expect, it } from 'vitest';
import {
  addOp, addOps, canRedo, canUndo, clampRect, constrainShape, createDoc, cropHandleAt, defaultRuler, dragCrop, flattenSize, hitTestOp,
  type OpInput, opsAlong, opsAt, pointInRuler, projectOnLine, redactionOps, redo, removeOps, rulerGrips, rulerSnapLine, setCrop,
  snappedStroke, toFlattened, undo, visibleRect,
} from '../../../src/windows/editor/model';

const INK = '#e5484d';
const SAMPLES: Record<string, OpInput> = {
  pen: { type: 'pen', color: INK, size: 4, points: [{ x: 10, y: 10 }, { x: 60, y: 10 }] },
  highlighter: { type: 'highlighter', color: INK, size: 24, points: [{ x: 10, y: 40 }, { x: 60, y: 40 }] },
  arrow: { type: 'arrow', color: INK, size: 4, from: { x: 10, y: 70 }, to: { x: 60, y: 90 } },
  rect: { type: 'rect', color: INK, size: 4, from: { x: 100, y: 10 }, to: { x: 160, y: 50 } },
  ellipse: { type: 'ellipse', color: INK, size: 4, from: { x: 100, y: 60 }, to: { x: 180, y: 100 } },
  redact: { type: 'redact', rect: { x: 200, y: 10, w: 40, h: 12 } },
};

describe('editor model: history', () => {
  it.each(Object.entries(SAMPLES))('adds, undoes and redoes a %s operation', (_name, input) => {
    const empty = createDoc(400, 300);
    const added = addOp(empty, input);
    expect(added.present.ops).toHaveLength(1);
    expect(added.present.ops[0]).toMatchObject(input);
    expect(added.present.ops[0].id).toBe(1);
    expect(canUndo(added)).toBe(true);

    const undone = undo(added);
    expect(undone.present.ops).toHaveLength(0);
    expect(canUndo(undone)).toBe(false);
    expect(canRedo(undone)).toBe(true);

    const redone = redo(undone);
    expect(redone.present.ops).toEqual(added.present.ops);
    expect(canRedo(redone)).toBe(false);
  });

  it('gives every operation its own id, in order', () => {
    let doc = createDoc(400, 300);
    for (const input of Object.values(SAMPLES)) doc = addOp(doc, input);
    expect(doc.present.ops.map((o) => o.id)).toEqual([1, 2, 3, 4, 5, 6]);
    expect(doc.present.ops.map((o) => o.type)).toEqual(['pen', 'highlighter', 'arrow', 'rect', 'ellipse', 'redact']);
  });

  it('drops the redo stack when a new operation is added after an undo', () => {
    const doc = addOp(undo(addOp(createDoc(100, 100), SAMPLES.pen)), SAMPLES.rect);
    expect(canRedo(doc)).toBe(false);
    expect(doc.present.ops.map((o) => o.type)).toEqual(['rect']);
  });

  it('undo and redo at the ends change nothing', () => {
    const doc = createDoc(100, 100);
    expect(undo(doc)).toBe(doc);
    expect(redo(doc)).toBe(doc);
  });

  it('returns the same snapshot object when undone back, so "unsaved" can be told by identity', () => {
    const doc = createDoc(100, 100);
    expect(undo(addOp(doc, SAMPLES.pen)).present).toBe(doc.present);
  });

  it('removes several operations as one undo step', () => {
    let doc = createDoc(400, 300);
    for (const input of [SAMPLES.pen, SAMPLES.rect, SAMPLES.redact]) doc = addOp(doc, input);
    const erased = removeOps(doc, [1, 3]);
    expect(erased.present.ops.map((o) => o.id)).toEqual([2]);
    expect(undo(erased).present.ops.map((o) => o.id)).toEqual([1, 2, 3]);
    expect(removeOps(doc, [99])).toBe(doc);
  });
});

describe('editor model: eraser hit testing', () => {
  it('hits a pen stroke only near its ink', () => {
    expect(hitTestOp(SAMPLES.pen, { x: 30, y: 13 }, 2)).toBe(true);
    expect(hitTestOp(SAMPLES.pen, { x: 30, y: 30 }, 2)).toBe(false);
    expect(hitTestOp(SAMPLES.pen, { x: 80, y: 10 }, 2)).toBe(false);
  });

  it('accounts for the stroke width', () => {
    // 11 px off the centre line: outside a 4 px pen, inside a 24 px highlighter.
    expect(hitTestOp({ ...SAMPLES.pen, points: [{ x: 10, y: 40 }, { x: 60, y: 40 }] } as OpInput, { x: 30, y: 51 }, 2)).toBe(false);
    expect(hitTestOp(SAMPLES.highlighter, { x: 30, y: 51 }, 2)).toBe(true);
  });

  it('hits a rectangle on its outline, not in its empty middle', () => {
    expect(hitTestOp(SAMPLES.rect, { x: 100, y: 30 }, 2)).toBe(true);
    expect(hitTestOp(SAMPLES.rect, { x: 130, y: 50 }, 2)).toBe(true);
    expect(hitTestOp(SAMPLES.rect, { x: 130, y: 30 }, 2)).toBe(false);
    expect(hitTestOp(SAMPLES.rect, { x: 200, y: 30 }, 2)).toBe(false);
  });

  it('hits an ellipse on its outline, not in its middle', () => {
    expect(hitTestOp(SAMPLES.ellipse, { x: 100, y: 80 }, 2)).toBe(true);
    expect(hitTestOp(SAMPLES.ellipse, { x: 140, y: 60 }, 2)).toBe(true);
    expect(hitTestOp(SAMPLES.ellipse, { x: 140, y: 80 }, 2)).toBe(false);
  });

  it('hits an arrow along its shaft and a redaction anywhere inside it', () => {
    expect(hitTestOp(SAMPLES.arrow, { x: 35, y: 80 }, 2)).toBe(true);
    expect(hitTestOp(SAMPLES.arrow, { x: 35, y: 120 }, 2)).toBe(false);
    expect(hitTestOp(SAMPLES.redact, { x: 220, y: 16 }, 2)).toBe(true);
    expect(hitTestOp(SAMPLES.redact, { x: 260, y: 16 }, 2)).toBe(false);
  });

  it('lists every operation under the eraser, and catches thin ink on a fast drag', () => {
    let doc = createDoc(400, 300);
    doc = addOp(doc, SAMPLES.pen);
    doc = addOp(doc, { type: 'pen', color: INK, size: 2, points: [{ x: 30, y: 0 }, { x: 30, y: 100 }] });
    expect(opsAt(doc.present, { x: 30, y: 10 }, 3).sort()).toEqual([1, 2]);
    expect(opsAt(doc.present, { x: 200, y: 200 }, 3)).toEqual([]);
    // Start and end are both far from the vertical line; only the path between crosses it.
    expect(opsAlong(doc.present, { x: 0, y: 60 }, { x: 300, y: 60 }, 3)).toEqual([2]);
  });
});

describe('editor model: crop', () => {
  it('keeps operations where they were and shifts them in the export', () => {
    let doc = addOp(createDoc(400, 300), SAMPLES.rect);
    const before = doc.present.ops[0];
    doc = setCrop(doc, { x: 80, y: 5, w: 200, h: 100 });
    // The operation itself is untouched: it still marks the same image pixels.
    expect(doc.present.ops[0]).toBe(before);
    expect(visibleRect(doc)).toEqual({ x: 80, y: 5, w: 200, h: 100 });
    expect(toFlattened(doc, { x: 100, y: 10 })).toEqual({ x: 20, y: 5 });
  });

  it('exports at the cropped native size, and at the full size without a crop', () => {
    const doc = createDoc(2560, 1440);
    expect(flattenSize(doc)).toEqual({ width: 2560, height: 1440 });
    expect(flattenSize(setCrop(doc, { x: 100, y: 50, w: 1200, h: 700 }))).toEqual({ width: 1200, height: 700 });
  });

  it('clamps a crop to the image and to whole pixels', () => {
    const doc = setCrop(createDoc(400, 300), { x: -20.4, y: 250.6, w: 500, h: 500 });
    expect(doc.present.crop).toEqual({ x: 0, y: 251, w: 400, h: 49 });
    expect(clampRect({ x: 399.9, y: 0, w: 0, h: 0 }, { x: 0, y: 0, w: 400, h: 300 })).toMatchObject({ w: 1, h: 1 });
  });

  it('is undoable, and a crop of the whole image is no crop', () => {
    const doc = createDoc(400, 300);
    const cropped = setCrop(doc, { x: 10, y: 10, w: 100, h: 100 });
    expect(undo(cropped).present.crop).toBeNull();
    expect(redo(undo(cropped)).present.crop).toEqual({ x: 10, y: 10, w: 100, h: 100 });
    expect(setCrop(doc, { x: 0, y: 0, w: 400, h: 300 })).toBe(doc);
    expect(setCrop(cropped, { x: 0, y: 0, w: 400, h: 300 }).present.crop).toBeNull();
    expect(setCrop(cropped, { x: 10, y: 10, w: 100, h: 100 })).toBe(cropped);
  });

  it('finds crop handles and drags them inside the image', () => {
    const rect = { x: 100, y: 100, w: 200, h: 100 };
    const bounds = { x: 0, y: 0, w: 400, h: 300 };
    expect(cropHandleAt(rect, { x: 101, y: 99 }, 6)).toBe('nw');
    expect(cropHandleAt(rect, { x: 300, y: 150 }, 6)).toBe('e');
    expect(cropHandleAt(rect, { x: 200, y: 200 }, 6)).toBe('s');
    expect(cropHandleAt(rect, { x: 200, y: 150 }, 6)).toBe('move');
    expect(cropHandleAt(rect, { x: 20, y: 20 }, 6)).toBeNull();

    expect(dragCrop(rect, 'se', { x: 300, y: 200 }, { x: 350, y: 250 }, bounds)).toEqual({ x: 100, y: 100, w: 250, h: 150 });
    expect(dragCrop(rect, 'nw', { x: 100, y: 100 }, { x: -50, y: -50 }, bounds)).toEqual({ x: 0, y: 0, w: 300, h: 200 });
    // A handle cannot cross its opposite edge: the rectangle keeps a minimum size.
    expect(dragCrop(rect, 'w', { x: 100, y: 150 }, { x: 390, y: 150 }, bounds)).toEqual({ x: 292, y: 100, w: 8, h: 100 });
    // Moving keeps the size and stops at the image edge.
    expect(dragCrop(rect, 'move', { x: 200, y: 150 }, { x: 900, y: 900 }, bounds)).toEqual({ x: 200, y: 200, w: 200, h: 100 });
  });
});

describe('editor model: shapes', () => {
  it('constrains boxes to squares and arrows to 45 degree steps', () => {
    expect(constrainShape('rect', { x: 10, y: 10 }, { x: 60, y: 30 })).toEqual({ x: 60, y: 60 });
    expect(constrainShape('ellipse', { x: 10, y: 10 }, { x: -20, y: 30 })).toEqual({ x: -20, y: 40 });
    const snapped = constrainShape('arrow', { x: 0, y: 0 }, { x: 100, y: 8 });
    expect(snapped.x).toBeCloseTo(Math.hypot(100, 8));
    expect(snapped.y).toBeCloseTo(0);
    const diagonal = constrainShape('arrow', { x: 0, y: 0 }, { x: 50, y: 44 });
    expect(diagonal.x).toBeCloseTo(diagonal.y);
  });
});

describe('editor model: ruler', () => {
  const ruler = { cx: 200, cy: 150, angle: 0, length: 300, width: 40 };

  it('starts centred on the visible image', () => {
    const r = defaultRuler({ x: 100, y: 50, w: 800, h: 400 });
    expect(r).toMatchObject({ cx: 500, cy: 250, angle: 0, length: 640 });
    expect(pointInRuler(r, { x: 500, y: 250 })).toBe(true);
  });

  it('knows its body and its rotate grips', () => {
    expect(pointInRuler(ruler, { x: 200, y: 165 })).toBe(true);
    expect(pointInRuler(ruler, { x: 200, y: 175 })).toBe(false);
    expect(rulerGrips(ruler)).toEqual([{ x: 70, y: 150 }, { x: 330, y: 150 }]);
  });

  it('snaps a stroke that starts just outside an edge, on the side it started', () => {
    const below = rulerSnapLine(ruler, { x: 180, y: 176 }, 10);
    expect(below).toEqual({ a: { x: 50, y: 170 }, b: { x: 350, y: 170 } });
    const above = rulerSnapLine(ruler, { x: 180, y: 124 }, 10);
    expect(above?.a.y).toBe(130);
  });

  it('does not snap far from the edge, past the ends, or on the ruler itself', () => {
    expect(rulerSnapLine(ruler, { x: 180, y: 200 }, 10)).toBeNull();
    expect(rulerSnapLine(ruler, { x: 420, y: 172 }, 10)).toBeNull();
    expect(rulerSnapLine(ruler, { x: 180, y: 150 }, 10)).toBeNull();
  });

  it('offsets the line by half the stroke width so ink hugs the edge', () => {
    expect(rulerSnapLine(ruler, { x: 180, y: 176 }, 10, 6)?.a.y).toBe(176);
  });

  it('turns a wobbly drag into a straight segment along the edge', () => {
    const line = rulerSnapLine(ruler, { x: 100, y: 174 }, 10)!;
    expect(snappedStroke(line, { x: 100, y: 174 }, { x: 260, y: 191 })).toEqual([{ x: 100, y: 170 }, { x: 260, y: 170 }]);
  });

  it('follows a rotated ruler', () => {
    const tilted = { ...ruler, angle: Math.PI / 2 };
    // Rotated a quarter turn the long edges are vertical, at x = 180 and x = 220.
    const line = rulerSnapLine(tilted, { x: 225, y: 160 }, 10)!;
    expect(line.a.x).toBeCloseTo(220);
    expect(line.b.x).toBeCloseTo(220);
    const [start, end] = snappedStroke(line, { x: 225, y: 160 }, { x: 240, y: 230 });
    expect(start.x).toBeCloseTo(220);
    expect(start.y).toBeCloseTo(160);
    expect(end.x).toBeCloseTo(220);
    expect(end.y).toBeCloseTo(230);
    const diagonal = { a: { x: 0, y: 0 }, b: { x: 10, y: 10 } };
    expect(projectOnLine(diagonal, { x: 10, y: 0 })).toEqual({ x: 5, y: 5 });
  });
});

describe('editor model: redaction', () => {
  const found = [{ x: 20, y: 30, w: 100, h: 14 }, { x: 20.4, y: 60.6, w: 80.2, h: 14 }];

  it('applies every box as one undo step', () => {
    const base = addOp(createDoc(400, 300), SAMPLES.pen);
    const redacted = addOps(base, redactionOps(found, { x: 0, y: 0 }));
    expect(redacted.present.ops.map((o) => o.type)).toEqual(['pen', 'redact', 'redact']);
    expect(redacted.past).toHaveLength(base.past.length + 1);
    const undone = undo(redacted);
    expect(undone.present.ops.map((o) => o.type)).toEqual(['pen']);
    expect(redo(undone).present.ops).toHaveLength(3);
  });

  it('pads boxes outward to whole pixels so glyph edges are covered', () => {
    const [a, b] = redactionOps(found, { x: 0, y: 0 });
    expect(a.rect).toEqual({ x: 18, y: 28, w: 104, h: 18 });
    expect(b.rect).toEqual({ x: 18, y: 58, w: 85, h: 19 });
  });

  it('moves boxes by the saved crop origin, so they land on the same pixels after a saved crop', () => {
    const [a] = redactionOps(found, { x: 300, y: 200 }, 0);
    expect(a.rect).toEqual({ x: 320, y: 230, w: 100, h: 14 });
  });

  it('adding no boxes is not an undo step', () => {
    const doc = createDoc(100, 100);
    expect(addOps(doc, [])).toBe(doc);
  });
});
