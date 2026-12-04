import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { resetMock } from '../../../src/lib/mock';
import PinWindow, { zoomedSize } from '../../../src/windows/PinWindow';
import { dragOwnWindow, resizeOwnWindow } from '../../../src/windows/settings/windowing';
import { callsTo, openView, seedSnip } from './helpers';

vi.mock('../../../src/windows/settings/windowing', async (original) => ({
  ...(await original<typeof import('../../../src/windows/settings/windowing')>()),
  dragOwnWindow: vi.fn(async () => undefined),
  resizeOwnWindow: vi.fn(async () => undefined),
}));

async function open() {
  render(<PinWindow />);
  const image = await screen.findByRole('img', { name: 'Pinned snip' });
  return { image, root: image.parentElement as HTMLElement };
}

beforeEach(() => {
  resetMock();
  vi.mocked(dragOwnWindow).mockClear();
  vi.mocked(resizeOwnWindow).mockClear();
  openView('view=pin&id=5&label=pin-5');
  seedSnip(5, { width: 800, height: 400 });
});

describe('PinWindow', () => {
  it('fills the window with the snip image', async () => {
    const { image } = await open();
    expect(callsTo('get_snip')).toEqual([{ snipId: 5 }]);
    expect(image).toHaveAttribute('src', '/media/snips/5.png');
    expect(image).toHaveStyle({ opacity: '1' });
  });

  it('Esc closes this pin by its window label', async () => {
    await open();
    fireEvent.keyDown(document.body, { key: 'Escape' });
    await waitFor(() => expect(callsTo('close_pin')).toEqual([{ label: 'pin-5' }]));
  });

  it('double click closes it', async () => {
    const { image } = await open();
    fireEvent.doubleClick(image);
    await waitFor(() => expect(callsTo('close_pin')).toEqual([{ label: 'pin-5' }]));
  });

  it('the close button closes it, and using the controls neither drags nor closes', async () => {
    await open();
    const slider = screen.getByRole('slider', { name: 'Pin opacity' });
    fireEvent.pointerDown(slider, { button: 0, clientX: 10, clientY: 10 });
    fireEvent.pointerMove(slider, { clientX: 40, clientY: 10 });
    fireEvent.doubleClick(slider);
    expect(dragOwnWindow).not.toHaveBeenCalled();
    expect(callsTo('close_pin')).toHaveLength(0);
    fireEvent.click(screen.getByRole('button', { name: 'Close pin' }));
    await waitFor(() => expect(callsTo('close_pin')).toHaveLength(1));
  });

  it('drags the window from anywhere once the pointer really moves', async () => {
    const { image } = await open();
    fireEvent.pointerDown(image, { button: 0, clientX: 100, clientY: 100 });
    fireEvent.pointerMove(image, { clientX: 101, clientY: 101 });
    // A press that barely moves is still a click, so double click keeps working.
    expect(dragOwnWindow).not.toHaveBeenCalled();
    fireEvent.pointerMove(image, { clientX: 110, clientY: 104 });
    expect(dragOwnWindow).toHaveBeenCalledTimes(1);
    fireEvent.pointerMove(image, { clientX: 150, clientY: 150 });
    expect(dragOwnWindow).toHaveBeenCalledTimes(1);
  });

  it('the opacity control fades the image', async () => {
    const { image } = await open();
    fireEvent.change(screen.getByRole('slider', { name: 'Pin opacity' }), { target: { value: '45' } });
    expect(image).toHaveStyle({ opacity: '0.45' });
    expect(screen.getByRole('slider', { name: 'Pin opacity' })).toHaveAttribute('min', '20');
  });

  it('the wheel resizes the window, keeping the image aspect', async () => {
    const { root } = await open();
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 400 });
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 200 });
    Object.defineProperty(window.screen, 'availWidth', { configurable: true, value: 1920 });
    Object.defineProperty(window.screen, 'availHeight', { configurable: true, value: 1160 });
    fireEvent.wheel(root, { deltaY: -100 });
    expect(resizeOwnWindow).toHaveBeenLastCalledWith(440, 220);
    fireEvent.wheel(root, { deltaY: 100 });
    expect(resizeOwnWindow).toHaveBeenLastCalledWith(364, 182);
    fireEvent.keyDown(document.body, { key: '+' });
    expect(resizeOwnWindow).toHaveBeenLastCalledWith(440, 220);
  });

  it('zoom keeps the aspect and stays between a usable minimum and the screen', () => {
    const screenSize = { w: 1920, h: 1160 };
    expect(zoomedSize({ w: 400, h: 200 }, 2, true, screenSize)).toEqual({ w: 440, h: 220 });
    expect(zoomedSize({ w: 200, h: 100 }, 2, false, screenSize)).toEqual({ w: 192, h: 96 });
    expect(zoomedSize({ w: 192, h: 96 }, 2, false, screenSize)).toEqual({ w: 192, h: 96 });
    expect(zoomedSize({ w: 1900, h: 950 }, 2, true, screenSize)).toEqual({ w: 1920, h: 960 });
    // A tall image is limited by the screen height, and its short edge is the width.
    expect(zoomedSize({ w: 570, h: 1140 }, 0.5, true, screenSize)).toEqual({ w: 580, h: 1160 });
    expect(zoomedSize({ w: 100, h: 200 }, 0.5, false, screenSize)).toEqual({ w: 96, h: 192 });
  });

  it('says so when the snip is missing', async () => {
    openView('view=pin&id=99&label=pin-99');
    render(<PinWindow />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Snip not found');
  });
});
