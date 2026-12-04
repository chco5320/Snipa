/** Tool list, shortcuts and ink palettes for the classic editor. */
import type { PiiKind } from '../../lib/types';
import type { Tool } from './model';

export interface ToolDef { id: Tool; label: string; key: string }

/** Toolbar order. `key` is the single-key shortcut shown in the tooltip. */
export const TOOLS: readonly ToolDef[] = [
  { id: 'pen', label: 'Pen', key: 'P' },
  { id: 'highlighter', label: 'Highlighter', key: 'H' },
  { id: 'eraser', label: 'Eraser', key: 'E' },
  { id: 'arrow', label: 'Arrow', key: 'A' },
  { id: 'rect', label: 'Rectangle', key: 'R' },
  { id: 'ellipse', label: 'Ellipse', key: 'O' },
  { id: 'ruler', label: 'Ruler', key: 'L' },
  { id: 'crop', label: 'Crop', key: 'C' },
];

export interface Ink { name: string; value: string }

/* Ink colours are user data painted into the image, not theme colours. */
export const PEN_INKS: readonly Ink[] = [
  { name: 'Black', value: '#111111' },
  { name: 'White', value: '#ffffff' },
  { name: 'Red', value: '#e5484d' },
  { name: 'Orange', value: '#f08c00' },
  { name: 'Yellow', value: '#fcc419' },
  { name: 'Green', value: '#2f9e44' },
  { name: 'Blue', value: '#1c7ed6' },
  { name: 'Purple', value: '#7048e8' },
];

export const MARKER_INKS: readonly Ink[] = [
  { name: 'Yellow', value: '#ffe94d' },
  { name: 'Green', value: '#8ce99a' },
  { name: 'Pink', value: '#ffa8d0' },
  { name: 'Blue', value: '#8fd3ff' },
  { name: 'Orange', value: '#ffc078' },
];

export const PII_LABEL: Record<PiiKind, string> = { email: 'Email', phone: 'Phone number', credit_card: 'Card number' };
