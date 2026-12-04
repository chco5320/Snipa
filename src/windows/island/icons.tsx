/** Icons the Island bar draws itself, on the same 24 px grid and stroke as the lucide set. */
import type { SVGProps } from 'react';

interface IconProps extends SVGProps<SVGSVGElement> {
  size?: number;
}

function frame({ size = 18, ...rest }: IconProps): SVGProps<SVGSVGElement> {
  return {
    width: size, height: size, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor',
    strokeWidth: 1.75, strokeLinecap: 'round', strokeLinejoin: 'round', 'aria-hidden': true, ...rest,
  };
}

/** Full screen (PRD §4.1): two double headed diagonal arrows crossed at 45 degrees. */
export function FullscreenIcon(props: IconProps) {
  return (
    <svg {...frame(props)} data-icon="fullscreen">
      <path d="M4.5 4.5 19.5 19.5" />
      <path d="M19.5 4.5 4.5 19.5" />
      <path d="M4.5 9.5v-5h5" />
      <path d="M14.5 4.5h5v5" />
      <path d="M19.5 14.5v5h-5" />
      <path d="M9.5 19.5h-5v-5" />
    </svg>
  );
}

/** Capture all: a camera with a second frame stacked behind it. */
export function CaptureAllIcon(props: IconProps) {
  return (
    <svg {...frame(props)} data-icon="capture-all">
      <path d="M6 5.5V5a2 2 0 0 1 2-2h12a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-.5" />
      <path d="M4 9h1.6l1.2-1.7h4.4L12.4 9H16a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2Z" />
      <circle cx="9" cy="14.4" r="2.6" />
    </svg>
  );
}

/** Six dot drag grip. */
export function GripIcon(props: IconProps) {
  return (
    <svg {...frame(props)} data-icon="grip" stroke="none" fill="currentColor">
      {[8.5, 15.5].map((x) => [6, 12, 18].map((y) => <circle key={`${x}-${y}`} cx={x} cy={y} r="1.4" />))}
    </svg>
  );
}

/**
 * The Snipa mark: a pastel rounded frame with four white corner handles, as on the app icon.
 * Colours come from the stylesheet (`.snipa-mark`).
 */
export function SnipaMark({ size = 28 }: { size?: number }) {
  return (
    <svg className="snipa-mark" width={size} height={size} viewBox="0 0 28 28" aria-hidden="true">
      <rect className="snipa-mark__frame" x="6" y="6" width="16" height="16" rx="1.5" />
      {[[6, 6], [22, 6], [6, 22], [22, 22]].map(([x, y]) => (
        <rect key={`${x}-${y}`} className="snipa-mark__handle" x={x - 3} y={y - 3} width="6" height="6" rx="1.2" />
      ))}
    </svg>
  );
}
