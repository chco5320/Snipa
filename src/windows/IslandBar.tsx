/**
 * The Stone Island control bar (PRD §4): a wrapping grid of square controls that the user can
 * move, resize into a vertical compact orientation, or collapse into the Snipa orb.
 */
import { type CSSProperties, type PointerEvent as ReactPointerEvent, type ReactNode, useEffect, useRef, useState } from 'react';
import { AppWindow, ChevronDown, ChevronsRightLeft, Lasso, Minus, Monitor, MousePointerClick, Plus, Scissors, Settings as SettingsIcon, SquareDashed, X } from 'lucide-react';
import { api } from '../lib/ipc';
import type { AiWindowInfo, ClassicMode, Settings } from '../lib/types';
import { IconButton, Segmented, Tip } from '../ui/kit';
import { ResizeEdges, startWindowDrag } from './island/chrome';
import { CaptureAllIcon, FullscreenIcon, GripIcon, SnipaMark } from './island/icons';
import { CELL, GAP, PADDING, SUBPIXEL_SLACK, columnsShown, islandMetrics, optionsHeight, optionsLayout, type OptionsLayout } from './island/metrics';
import { run, useSession } from './island/useSession';
import './island/island.css';

const MAX_WINDOWS = 5;
/** A press that travels less than this many px is a click, not a drag. */
const CLICK_SLOP = 4;
const ICON = { size: 18, strokeWidth: 1.75 } as const;
const SEGMENT_ICON = { size: 16, strokeWidth: 1.75 } as const;

const MODES: ReadonlyArray<{ value: ClassicMode; label: string; icon: ReactNode }> = [
  { value: 'rect', label: 'Rectangle', icon: <SquareDashed {...SEGMENT_ICON} /> },
  { value: 'freeform', label: 'Freeform', icon: <Lasso {...SEGMENT_ICON} /> },
  { value: 'window', label: 'Window', icon: <AppWindow {...SEGMENT_ICON} /> },
  { value: 'fullscreen', label: 'Full screen', icon: <Monitor {...SEGMENT_ICON} /> },
];
const DELAYS: ReadonlyArray<{ value: number; label: string; short: string; tip: string }> = [
  { value: 0, label: 'None', short: '0', tip: 'No delay' },
  { value: 3, label: '3 s', short: '3', tip: 'Wait 3 seconds' },
  { value: 5, label: '5 s', short: '5', tip: 'Wait 5 seconds' },
  { value: 10, label: '10 s', short: '10', tip: 'Wait 10 seconds' },
];

function useColumns(): number {
  const [columns, setColumns] = useState(() => columnsShown(window.innerWidth));
  useEffect(() => {
    const measure = () => setColumns(columnsShown(window.innerWidth));
    measure();
    window.addEventListener('resize', measure);
    return () => window.removeEventListener('resize', measure);
  }, []);
  return columns;
}

function statusWords(w: AiWindowInfo): string {
  const name = w.kind === 'fullscreen' ? 'Full screen' : `Window ${w.id}`;
  const state = w.status === 'generating' ? 'generating' : w.status === 'recording' ? 'recording' : 'ready';
  return `${name} ${state}`;
}

/** One dot per open Window in its pastel colour; pulses while generating, warn while recording.
 *  Clicking a dot opens that Window's chat panel / tab; clicking the cell opens the workspace. */
function WindowStatus({ windows, tipSide }: { windows: AiWindowInfo[]; tipSide: 'top' | 'bottom' | 'left' | 'right' }) {
  const ordered = [...windows].sort((a, b) => a.id - b.id);
  const summary = ordered.length ? ordered.map(statusWords).join(', ') : 'No Windows open';
  const tip = ordered.length ? `${summary} — click to open chat` : 'No Windows open — click to open workspace';
  return (
    <Tip text={tip} side={tipSide} protrude>
      <div
        className="island-status"
        role="status"
        aria-label={summary}
        onClick={(e) => {
          const dot = (e.target as HTMLElement).closest<HTMLElement>('[data-window]');
          if (dot) run(api.openPanel(Number(dot.dataset.window)));
          else run(api.openHarness(ordered[0]?.id));
        }}
      >
        {ordered.map((w) => (
          <span key={w.id} className="island-dot" data-window={w.id} data-status={w.status} style={{ '--dot': w.color } as CSSProperties} />
        ))}
      </div>
    </Tip>
  );
}

/** A radio group that shows words when there is room and icons or numerals when there is not. */
function OptionGroup<T extends string | number>({ label, value, options, layout, tipSide, onChange }: {
  label: string;
  value: T;
  options: ReadonlyArray<{ value: T; label: string; compact: ReactNode; tip: string }>;
  layout: OptionsLayout;
  tipSide: 'top' | 'bottom' | 'left' | 'right';
  onChange: (next: T) => void;
}) {
  if (layout === 'words') {
    return (
      <div className="island-option">
        <span className="island-option__label meta">{label}</span>
        <Segmented label={label} value={value} options={options} onChange={onChange} />
      </div>
    );
  }
  return (
    <div className="island-option">
      <div className="segmented island-segmented" role="radiogroup" aria-label={label}>
        {options.map((o) => (
          <Tip key={String(o.value)} text={o.tip} side={tipSide} protrude>
            <button type="button" role="radio" aria-label={o.label} aria-checked={o.value === value} onClick={() => onChange(o.value)}>
              {o.compact}
            </button>
          </Tip>
        ))}
      </div>
    </div>
  );
}

/** The collapsed island: drag moves it, a press that stays put expands the bar. */
function Orb({ onExpand }: { onExpand: () => void }) {
  const press = useRef<{ x: number; y: number; moved: boolean } | null>(null);
  const down = (e: ReactPointerEvent) => {
    if (e.button !== 0) return;
    press.current = { x: e.clientX, y: e.clientY, moved: false };
  };
  const move = (e: ReactPointerEvent) => {
    const p = press.current;
    if (!p || p.moved) return;
    if (Math.hypot(e.clientX - p.x, e.clientY - p.y) >= CLICK_SLOP) {
      p.moved = true;
      startWindowDrag();
    }
  };
  const click = () => {
    const moved = press.current?.moved ?? false;
    press.current = null;
    if (!moved) onExpand();
  };
  return (
    <button type="button" className="island island-orb" aria-label="Open Snipa bar" onPointerDown={down} onPointerMove={move} onPointerCancel={() => (press.current = null)} onClick={click}>
      <SnipaMark size={28} />
    </button>
  );
}

export default function IslandBar() {
  const { settings, windows, patchSettings } = useSession();
  const [optionsOpen, setOptionsOpen] = useState(false);
  const columns = useColumns();
  const latest = useRef<Settings | null>(null);
  latest.current = settings;

  const collapsed = settings?.island.collapsed ?? false;
  const layout = optionsLayout(columns);
  const extraHeight = optionsOpen && !collapsed ? optionsHeight(layout) : 0;

  const fullscreen = windows.some((w) => w.kind === 'fullscreen');
  const full = windows.length >= MAX_WINDOWS;
  const newBlocked = fullscreen ? 'Leave full screen to add a Window' : full ? 'Five Windows are open' : null;
  const noWindows = windows.length === 0;

  const save = (edit: (s: Settings) => Settings) => {
    if (latest.current) run(api.setSettings(edit(latest.current)));
  };
  const setCollapsed = (next: boolean) => {
    run(api.setIslandCollapsed(next).then(() => patchSettings((s) => ({ ...s, island: { ...s.island, collapsed: next } }))));
  };

  // Everything outside a control moves the window: the grip, the gaps, the padding.
  const dragFromEmpty = (e: ReactPointerEvent) => {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement).closest('button, input, [role="radiogroup"], .resize-edge')) return;
    startWindowDrag();
  };

  const hotkeys = settings?.hotkeys;
  const tipSide: 'top' | 'bottom' | 'left' | 'right' = columns <= 3 ? 'right' : 'bottom';

  const cells: Array<(tipSide: 'top' | 'bottom' | 'left' | 'right') => ReactNode> = [
    (tipSide) => (
      <Tip text="Drag to move" side={tipSide} protrude>
        <div className="island-grip" data-cell="grip"><GripIcon size={18} /></div>
      </Tip>
    ),
    (tipSide) => (
      <IconButton
        tip={newBlocked ?? 'New Window'} shortcut={newBlocked ? undefined : hotkeys?.newWindow || undefined} tipSide={tipSide} protrude
        aria-label="New Window" aria-disabled={newBlocked ? true : undefined} data-cell="new-window"
        onClick={() => { if (!newBlocked) run(api.startNewWindow()); }}
      >
        <Plus {...ICON} />
      </IconButton>
    ),
    (tipSide) => (
      <IconButton tip="Classic snip" shortcut={hotkeys?.classicSnip || undefined} tipSide={tipSide} protrude data-cell="classic-snip" onClick={() => run(api.startClassicSnip())}>
        <Scissors {...ICON} />
      </IconButton>
    ),
    (tipSide) => (
      <IconButton tip="Snip options" tipSide={tipSide} protrude className="island-caret" aria-expanded={optionsOpen} data-cell="snip-options" onClick={() => setOptionsOpen((v) => !v)}>
        <ChevronDown size={16} strokeWidth={1.75} />
      </IconButton>
    ),
    (tipSide) => (
      <IconButton
        tip={noWindows ? 'Open a Window first' : 'Capture all'} shortcut={noWindows ? undefined : hotkeys?.captureAll || undefined} tipSide={tipSide} protrude
        aria-label="Capture all" aria-disabled={noWindows ? true : undefined} data-cell="capture-all"
        onClick={() => { if (!noWindows) run(api.captureAll()); }}
      >
        <CaptureAllIcon size={18} />
      </IconButton>
    ),
    (tipSide) => (
      <IconButton tip={fullscreen ? 'Leave full screen' : 'Full screen'} aria-label="Full screen" pressed={fullscreen} tipSide={tipSide} protrude data-cell="fullscreen" onClick={() => run(api.toggleFullscreen())}>
        <FullscreenIcon size={18} />
      </IconButton>
    ),
    (tipSide) => (
      <IconButton
        tip="Click to capture" pressed={settings?.clickToCapture ?? false} tipSide={tipSide} protrude data-cell="click-to-capture"
        onClick={() => save((s) => ({ ...s, clickToCapture: !s.clickToCapture }))}
      >
        <MousePointerClick {...ICON} />
      </IconButton>
    ),
    (tipSide) => <WindowStatus windows={windows} tipSide={tipSide} />,
    (tipSide) => (
      <IconButton tip="Settings" tipSide={tipSide} protrude data-cell="settings" onClick={() => run(api.openSettings())}>
        <SettingsIcon {...ICON} />
      </IconButton>
    ),
    (tipSide) => (
      <IconButton tip="Collapse to orb" tipSide={tipSide} protrude data-cell="collapse" onClick={() => setCollapsed(true)}>
        <ChevronsRightLeft {...ICON} />
      </IconButton>
    ),
    (tipSide) => (
      <IconButton tip="Minimize" tipSide={tipSide} protrude data-cell="minimize" onClick={() => run(api.minimizeApp())}>
        <Minus {...ICON} />
      </IconButton>
    ),
    (tipSide) => (
      <IconButton tip="Close Snipa" variant="danger" tipSide={tipSide} protrude data-cell="close" onClick={() => run(api.quitApp())}>
        <X {...ICON} />
      </IconButton>
    ),
  ];
  const count = cells.length;

  // The backend sizes the window from this and refuses any resize that would clip an icon.
  useEffect(() => {
    run(api.setIslandMetrics(islandMetrics(count, extraHeight)));
  }, [count, extraHeight]);

  if (!settings) return null;
  if (collapsed) return <Orb onExpand={() => setCollapsed(false)} />;

  const geometry = { '--cell': `${CELL}px`, '--gap': `${GAP}px`, '--pad': `${PADDING}px`, '--slack': `${SUBPIXEL_SLACK}px` } as CSSProperties;
  const classic = settings.classic;

  return (
    <div className="island island-bar" style={geometry} data-columns={columns} onPointerDown={dragFromEmpty}>
      <div className="island-grid" role="toolbar" aria-label="Snipa" aria-orientation={columns === 1 ? 'vertical' : 'horizontal'}>
        {cells.map((cell, i) => (
          <div key={i} className="island-cell">{cell(tipSide)}</div>
        ))}
      </div>
      {optionsOpen && (
        <div className="island-options" data-layout={layout} role="group" aria-label="Snip options">
          <OptionGroup
            label="Mode" value={classic.mode} layout={layout} tipSide={columns <= 3 ? 'right' : 'top'}
            options={MODES.map((m) => ({ value: m.value, label: m.label, compact: m.icon, tip: m.label }))}
            onChange={(mode) => save((s) => ({ ...s, classic: { ...s.classic, mode } }))}
          />
          <OptionGroup
            label="Delay" value={classic.delayS} layout={layout} tipSide={columns <= 3 ? 'right' : 'top'}
            options={DELAYS.map((d) => ({ value: d.value, label: d.label, compact: d.short, tip: d.tip }))}
            onChange={(delayS) => save((s) => ({ ...s, classic: { ...s.classic, delayS } }))}
          />
        </div>
      )}
      <ResizeEdges />
    </div>
  );
}
