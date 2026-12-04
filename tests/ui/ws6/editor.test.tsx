import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { mockState, resetMock, setMockHandler } from '../../../src/lib/mock';
import ClassicEditor from '../../../src/windows/ClassicEditor';
import { flattenSize } from '../../../src/windows/editor/model';
import { closeOwnWindow } from '../../../src/windows/settings/windowing';
import { callsTo, FAKE_PNG, openView, seedSnip, stubRenderer } from './helpers';

vi.mock('../../../src/windows/settings/windowing', async (original) => ({
  ...(await original<typeof import('../../../src/windows/settings/windowing')>()),
  closeOwnWindow: vi.fn(async () => undefined),
}));

const SNIP = 7;

async function openEditor() {
  const stub = stubRenderer();
  render(<ClassicEditor renderer={stub.renderer} />);
  // Tools unlock once the snip and its image are in.
  await waitFor(() => expect(screen.getByRole('button', { name: 'Pen' })).toBeEnabled());
  return { ...stub, stage: screen.getByRole('application', { name: 'Snip canvas' }) };
}

/** A press, a move and a release on the canvas (the test stage maps one CSS pixel to one image pixel). */
function drag(stage: HTMLElement, from: [number, number], to: [number, number], init: { shiftKey?: boolean } = {}) {
  fireEvent.pointerDown(stage, { clientX: from[0], clientY: from[1], button: 0, pointerId: 1 });
  fireEvent.pointerMove(stage, { clientX: to[0], clientY: to[1], pointerId: 1, ...init });
  fireEvent.pointerUp(stage, { clientX: to[0], clientY: to[1], pointerId: 1, ...init });
}

const key = (k: string, init: KeyboardEventInit = {}) => fireEvent.keyDown(document.body, { key: k, ...init });
const pressed = (name: string) => screen.getByRole('button', { name }).getAttribute('aria-pressed');

beforeEach(() => {
  resetMock();
  vi.mocked(closeOwnWindow).mockClear();
  openView(`view=editor&id=${SNIP}`);
  seedSnip(SNIP);
});

describe('ClassicEditor: loading', () => {
  it('opens the snip named in the URL and loads its image through the renderer', async () => {
    const { renderer } = await openEditor();
    expect(callsTo('get_snip')[0]).toEqual({ snipId: SNIP });
    expect(renderer.loadImage).toHaveBeenCalledWith(`/media/snips/${SNIP}.png`);
    expect(screen.getByText('400 × 300')).toBeInTheDocument();
    expect(screen.queryByRole('img', { name: 'Unsaved changes' })).toBeNull();
  });

  it('says so when the snip cannot be opened', async () => {
    mockState.snips.clear();
    render(<ClassicEditor renderer={stubRenderer().renderer} />);
    expect(await screen.findByText('This snip could not be opened')).toBeInTheDocument();
    expect(screen.getByText('Snip not found')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
  });

  it('states that text recognition is local', async () => {
    await openEditor();
    expect(screen.getByText(/Text recognition runs on this PC/)).toBeInTheDocument();
  });
});

describe('ClassicEditor: tools', () => {
  it('starts on the pen and switches one tool at a time by click', async () => {
    await openEditor();
    expect(pressed('Pen')).toBe('true');
    fireEvent.click(screen.getByRole('button', { name: 'Highlighter' }));
    expect(pressed('Highlighter')).toBe('true');
    expect(pressed('Pen')).toBe('false');
    expect(screen.getByRole('radiogroup', { name: 'Highlighter colour' })).toBeInTheDocument();
  });

  it.each([['h', 'Highlighter'], ['e', 'Eraser'], ['a', 'Arrow'], ['r', 'Rectangle'], ['o', 'Ellipse'], ['l', 'Ruler'], ['c', 'Crop'], ['p', 'Pen']])('switches with the %s key to %s', async (k, name) => {
    await openEditor();
    if (name === 'Pen') key('e');
    key(k);
    expect(pressed(name)).toBe('true');
    expect(screen.getAllByRole('button', { pressed: true }).filter((b) => b.closest('.ed-tools'))).toHaveLength(1);
  });

  it('draws a pen stroke with the chosen ink, marks the snip unsaved, and undoes and redoes it', async () => {
    const { stage, scene } = await openEditor();
    fireEvent.click(screen.getByRole('radio', { name: 'Blue' }));
    drag(stage, [10, 10], [50, 40]);
    expect(scene().ops).toHaveLength(1);
    expect(scene().ops[0]).toMatchObject({ type: 'pen', color: '#1c7ed6', points: [{ x: 10, y: 10 }, { x: 50, y: 40 }] });
    expect(screen.getByRole('img', { name: 'Unsaved changes' })).toBeInTheDocument();

    key('z', { ctrlKey: true });
    expect(scene().ops).toHaveLength(0);
    expect(screen.queryByRole('img', { name: 'Unsaved changes' })).toBeNull();
    key('y', { ctrlKey: true });
    expect(scene().ops).toHaveLength(1);
    key('z', { ctrlKey: true });
    key('z', { ctrlKey: true, shiftKey: true });
    expect(scene().ops).toHaveLength(1);

    fireEvent.click(screen.getByRole('button', { name: 'Undo' }));
    expect(scene().ops).toHaveLength(0);
    expect(screen.getByRole('button', { name: 'Undo' })).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Redo' }));
    expect(scene().ops).toHaveLength(1);
  });

  it('draws shapes, and Shift constrains them', async () => {
    const { stage, scene } = await openEditor();
    key('r');
    drag(stage, [100, 100], [180, 130], { shiftKey: true });
    expect(scene().ops[0]).toMatchObject({ type: 'rect', from: { x: 100, y: 100 }, to: { x: 180, y: 180 } });
    key('o');
    drag(stage, [10, 10], [70, 40]);
    expect(scene().ops[1]).toMatchObject({ type: 'ellipse', to: { x: 70, y: 40 } });
    key('a');
    drag(stage, [200, 200], [260, 203], { shiftKey: true });
    expect(scene().ops[2]).toMatchObject({ type: 'arrow', from: { x: 200, y: 200 } });
    expect((scene().ops[2] as { to: { y: number } }).to.y).toBeCloseTo(200);
    // A click without a drag is not a shape.
    drag(stage, [300, 100], [300, 100]);
    expect(scene().ops).toHaveLength(3);
  });

  it('erases whole operations it touches as one undo step', async () => {
    const { stage, scene, hidden } = await openEditor();
    drag(stage, [10, 50], [200, 50]);
    drag(stage, [10, 90], [200, 90]);
    key('e');
    fireEvent.pointerDown(stage, { clientX: 100, clientY: 20, button: 0, pointerId: 1 });
    fireEvent.pointerMove(stage, { clientX: 100, clientY: 120, pointerId: 1 });
    // Before release the marks are only hidden, so the gesture can still be one step.
    expect(scene().ops).toHaveLength(2);
    expect([...(hidden() ?? [])].sort()).toEqual([1, 2]);
    fireEvent.pointerUp(stage, { clientX: 100, clientY: 120, pointerId: 1 });
    expect(scene().ops).toHaveLength(0);
    key('z', { ctrlKey: true });
    expect(scene().ops).toHaveLength(2);
  });

  it('snaps a pen stroke started beside the ruler to a straight line along it', async () => {
    const { stage, scene, chrome } = await openEditor();
    key('l');
    const ruler = chrome().ruler!;
    expect(ruler).toMatchObject({ cx: 200, cy: 150, angle: 0 });
    key('p');
    expect(chrome().ruler).not.toBeNull();
    const edge = ruler.cy + ruler.width / 2;
    fireEvent.pointerDown(stage, { clientX: 120, clientY: edge + 5, button: 0, pointerId: 1 });
    fireEvent.pointerMove(stage, { clientX: 180, clientY: edge + 22, pointerId: 1 });
    fireEvent.pointerMove(stage, { clientX: 260, clientY: edge - 9, pointerId: 1 });
    fireEvent.pointerUp(stage, { clientX: 260, clientY: edge - 9, pointerId: 1 });
    const op = scene().ops[0] as { type: string; size: number; points: Array<{ x: number; y: number }> };
    expect(op.type).toBe('pen');
    expect(op.points).toHaveLength(2);
    expect(op.points[0]).toEqual({ x: 120, y: edge + op.size / 2 });
    expect(op.points[1]).toEqual({ x: 260, y: edge + op.size / 2 });
  });

  it('moves the ruler when it is dragged by its body, and puts it away when the ruler key is pressed twice', async () => {
    const { stage, scene, chrome } = await openEditor();
    key('l');
    drag(stage, [200, 150], [230, 190]);
    expect(chrome().ruler).toMatchObject({ cx: 230, cy: 190 });
    expect(scene().ops).toHaveLength(0);
    key('l');
    expect(chrome().ruler).toBeNull();
    expect(pressed('Pen')).toBe('true');
  });

  it('crops with handles, exports at the cropped size, and cancels with Esc', async () => {
    const { stage, flattened, chrome } = await openEditor();
    key('c');
    expect(chrome().cropDraft).toEqual({ x: 0, y: 0, w: 400, h: 300 });
    drag(stage, [400, 300], [250, 200]);
    expect(chrome().cropDraft).toEqual({ x: 0, y: 0, w: 250, h: 200 });
    expect(screen.getByText('250 × 200', { selector: '.ed-options *' })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Apply crop' }));
    expect(pressed('Pen')).toBe('true');
    expect(screen.getByRole('img', { name: 'Unsaved changes' })).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(callsTo('save_snip_edit')).toHaveLength(1));
    expect(flattenSize(flattened())).toEqual({ width: 250, height: 200 });

    key('c');
    drag(stage, [250, 200], [100, 100]);
    key('Escape');
    expect(pressed('Crop')).toBe('false');
    key('z', { ctrlKey: true });
    key('y', { ctrlKey: true });
    fireEvent.click(screen.getByRole('button', { name: 'Copy image' }));
    await waitFor(() => expect(callsTo('copy_snip')).toHaveLength(1));
    expect(flattenSize(flattened())).toEqual({ width: 250, height: 200 });
  });
});

describe('ClassicEditor: export', () => {
  it('Save and Ctrl+S overwrite the snip with the flattened PNG and clear the unsaved mark', async () => {
    const { stage, renderer } = await openEditor();
    drag(stage, [10, 10], [50, 40]);
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(callsTo('save_snip_edit')).toEqual([{ snipId: SNIP, pngBase64: FAKE_PNG }]));
    await waitFor(() => expect(screen.queryByRole('img', { name: 'Unsaved changes' })).toBeNull());
    expect(await screen.findByText('Saved')).toBeInTheDocument();
    expect(renderer.flatten).toHaveBeenCalledTimes(1);

    key('s', { ctrlKey: true });
    await waitFor(() => expect(callsTo('save_snip_edit')).toHaveLength(2));
  });

  it('Copy and Ctrl+C send the flattened PNG to the clipboard command', async () => {
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Copy image' }));
    await waitFor(() => expect(callsTo('copy_snip')).toEqual([{ snipId: SNIP, pngBase64: FAKE_PNG }]));
    await screen.findByText('Image copied');
    key('c', { ctrlKey: true });
    await waitFor(() => expect(callsTo('copy_snip')).toHaveLength(2));
  });

  it.each([['PNG image', 'png'], ['JPG image', 'jpg'], ['GIF image', 'gif']])('Save as %s always sends the PNG and names the format', async (label, format) => {
    setMockHandler('export_snip', () => `C:\\Users\\you\\Pictures\\snip.${format}`);
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Save as' }));
    fireEvent.click(screen.getByRole('menuitem', { name: label }));
    await waitFor(() => expect(callsTo('export_snip')).toEqual([{ snipId: SNIP, format, pngBase64: FAKE_PNG }]));
    expect(await screen.findByText(`Saved to C:\\Users\\you\\Pictures\\snip.${format}`)).toBeInTheDocument();
    expect(screen.queryByRole('menu')).toBeNull();
  });

  it('the Save as menu closes when its own button is pressed again', async () => {
    await openEditor();
    const button = screen.getByRole('button', { name: 'Save as' });
    fireEvent.click(button);
    expect(screen.getByRole('menu')).toBeInTheDocument();
    fireEvent.click(button);
    expect(screen.queryByRole('menu')).toBeNull();
  });

  it.each([['Ask AI', 'ask_ai_snip'], ['Pin to screen', 'pin_snip'], ['Open with', 'open_with']])('%s saves unsaved edits first, then hands over the snip', async (name, cmd) => {
    const { stage } = await openEditor();
    drag(stage, [10, 10], [50, 40]);
    fireEvent.click(screen.getByRole('button', { name }));
    await waitFor(() => expect(callsTo(cmd)).toEqual([{ snipId: SNIP }]));
    const order = mockState.calls.map(([c]) => c).filter((c) => c === 'save_snip_edit' || c === cmd);
    expect(order).toEqual(['save_snip_edit', cmd]);
    expect(callsTo('save_snip_edit')[0]).toEqual({ snipId: SNIP, pngBase64: FAKE_PNG });
  });

  it('does not rewrite an unedited snip before handing it over', async () => {
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Pin to screen' }));
    await waitFor(() => expect(callsTo('pin_snip')).toHaveLength(1));
    expect(callsTo('save_snip_edit')).toHaveLength(0);
  });

  it('shows the error when a command fails', async () => {
    setMockHandler('copy_snip', () => Promise.reject({ code: 'io', message: 'The clipboard is busy' }));
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Copy image' }));
    expect(await screen.findByText('The clipboard is busy')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Copy image' })).toBeEnabled();
  });
});

describe('ClassicEditor: text actions', () => {
  it('Copy all text runs local OCR and copies the result', async () => {
    setMockHandler('ocr_snip', () => ({ text: 'Invoice 4471\nTotal 120.00\n', lines: [], language: 'en-US' }));
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Copy all text' }));
    await waitFor(() => expect(callsTo('copy_text')).toEqual([{ text: 'Invoice 4471\nTotal 120.00' }]));
    expect(callsTo('ocr_snip')).toEqual([{ snipId: SNIP }]);
    expect(await screen.findByText('Text copied')).toBeInTheDocument();
  });

  it('says when there is no text, and when OCR is unavailable', async () => {
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Copy all text' }));
    expect(await screen.findByText('No text found in this snip')).toBeInTheDocument();
    expect(callsTo('copy_text')).toHaveLength(0);

    setMockHandler('ocr_snip', () => Promise.reject({ code: 'internal', message: 'No OCR language pack is installed' }));
    fireEvent.click(screen.getByRole('button', { name: 'Copy all text' }));
    expect(await screen.findByText('Text recognition is unavailable. No OCR language pack is installed')).toBeInTheDocument();
  });

  const FOUND = [
    { kind: 'email', rect: { x: 20, y: 30, w: 120, h: 14 }, text: 'jane@example.com' },
    { kind: 'phone', rect: { x: 20, y: 60, w: 90, h: 14 }, text: '+1 555 010 2030' },
    { kind: 'credit_card', rect: { x: 20, y: 90, w: 150, h: 14 }, text: '4111 1111 1111 1111' },
  ];

  it('Quick redact lists what was found, outlines it, and blacks out the ticked items in one undo step', async () => {
    setMockHandler('detect_pii', () => FOUND);
    const { scene, chrome } = await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Quick redact' }));
    const panel = await screen.findByRole('complementary', { name: 'Quick redact' });
    expect(callsTo('detect_pii')).toEqual([{ snipId: SNIP }]);

    const boxes = await within(panel).findAllByRole('checkbox');
    expect(boxes).toHaveLength(3);
    expect(within(panel).getByText('Email')).toBeInTheDocument();
    expect(within(panel).getByText('jane@example.com')).toBeInTheDocument();
    expect(within(panel).getByText('Card number')).toBeInTheDocument();
    expect(chrome().pii.map((b) => b.active)).toEqual([true, true, true]);
    expect(chrome().pii[0].rect).toEqual(FOUND[0].rect);

    fireEvent.click(boxes[1]);
    expect(chrome().pii.map((b) => b.active)).toEqual([true, false, true]);
    fireEvent.click(within(panel).getByRole('button', { name: 'Redact 2 items' }));

    expect(scene().ops.map((o) => o.type)).toEqual(['redact', 'redact']);
    expect(scene().ops[0]).toMatchObject({ rect: { x: 18, y: 28, w: 124, h: 18 } });
    expect(scene().ops[1]).toMatchObject({ rect: { x: 18, y: 88, w: 154, h: 18 } });
    expect(screen.queryByRole('complementary', { name: 'Quick redact' })).toBeNull();
    expect(screen.getByText('Redacted 2 items')).toBeInTheDocument();

    key('z', { ctrlKey: true });
    expect(scene().ops).toHaveLength(0);
  });

  it('cannot apply with everything unticked', async () => {
    setMockHandler('detect_pii', () => FOUND.slice(0, 1));
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Quick redact' }));
    fireEvent.click(await screen.findByRole('checkbox'));
    expect(screen.getByRole('button', { name: 'Redact 0 items' })).toBeDisabled();
  });

  it('shows a clear empty state when nothing is found', async () => {
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Quick redact' }));
    expect(await screen.findByText('Nothing to redact')).toBeInTheDocument();
    expect(screen.getByText(/No emails, phone numbers or card numbers/)).toBeInTheDocument();
  });

  it('shows an error state when OCR is unavailable, and can retry', async () => {
    setMockHandler('detect_pii', () => Promise.reject({ code: 'internal', message: 'Windows OCR is not available on this PC' }));
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Quick redact' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Text recognition is unavailable');
    expect(alert).toHaveTextContent('Windows OCR is not available on this PC');

    setMockHandler('detect_pii', () => FOUND);
    fireEvent.click(within(alert).getByRole('button', { name: 'Try again' }));
    expect(await screen.findAllByRole('checkbox')).toHaveLength(3);
  });

  it('keeps redaction boxes on the same pixels after a crop has been saved', async () => {
    const { stage, scene } = await openEditor();
    key('c');
    drag(stage, [0, 0], [100, 50]);
    fireEvent.click(screen.getByRole('button', { name: 'Apply crop' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(callsTo('save_snip_edit')).toHaveLength(1));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Quick redact' })).toBeEnabled());
    // OCR now reads the cropped file, whose origin is (100, 50) in the original image.
    setMockHandler('detect_pii', () => [{ kind: 'email', rect: { x: 10, y: 10, w: 50, h: 10 }, text: 'a@b.co' }]);
    fireEvent.click(screen.getByRole('button', { name: 'Quick redact' }));
    fireEvent.click(await screen.findByRole('button', { name: 'Redact 1 item' }));
    expect(scene().ops[0]).toMatchObject({ type: 'redact', rect: { x: 108, y: 58, w: 54, h: 14 } });
  });
});

describe('ClassicEditor: closing', () => {
  it('closes at once when nothing is unsaved', async () => {
    await openEditor();
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(closeOwnWindow).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('alertdialog')).toBeNull();
  });

  it('asks first when there are unsaved edits, and can keep editing', async () => {
    const { stage } = await openEditor();
    drag(stage, [10, 10], [50, 40]);
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    const dialog = screen.getByRole('alertdialog', { name: 'Save your changes?' });
    expect(closeOwnWindow).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(within(dialog).getByRole('button', { name: 'Save and close' }));
    // Only one filled button is on screen while the dialog is open.
    expect(document.querySelectorAll('.btn--primary')).toHaveLength(1);
    fireEvent.click(within(dialog).getByRole('button', { name: 'Keep editing' }));
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(closeOwnWindow).not.toHaveBeenCalled();
  });

  it('Discard closes without saving', async () => {
    const { stage } = await openEditor();
    drag(stage, [10, 10], [50, 40]);
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    fireEvent.click(screen.getByRole('button', { name: 'Discard' }));
    expect(closeOwnWindow).toHaveBeenCalledTimes(1);
    expect(callsTo('save_snip_edit')).toHaveLength(0);
  });

  it('Save and close saves, then closes', async () => {
    const { stage } = await openEditor();
    drag(stage, [10, 10], [50, 40]);
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save and close' }));
    await waitFor(() => expect(closeOwnWindow).toHaveBeenCalledTimes(1));
    expect(callsTo('save_snip_edit')).toEqual([{ snipId: SNIP, pngBase64: FAKE_PNG }]);
  });

  it('stays open when the save fails', async () => {
    setMockHandler('save_snip_edit', () => Promise.reject({ code: 'io', message: 'The disk is full' }));
    const { stage } = await openEditor();
    drag(stage, [10, 10], [50, 40]);
    fireEvent.click(screen.getByRole('button', { name: 'Close' }));
    fireEvent.click(screen.getByRole('button', { name: 'Save and close' }));
    expect(await screen.findByText('The disk is full')).toBeInTheDocument();
    expect(closeOwnWindow).not.toHaveBeenCalled();
  });
});
