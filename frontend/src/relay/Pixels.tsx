import { memo, useId } from "react";
import {
  SPRITE_HEIGHT,
  SPRITE_WIDTH,
  VALLEY_HEIGHT,
  VALLEY_WIDTH,
  spriteShapes,
  valleyShapes,
  type Shape,
} from "./pixelArt";

/** Draws `pixelArt.ts`'s shapes. Paints go through `style`, which resolves a
 *  `var(--…)` in every engine (a presentation attribute may not). */
function Shapes({ shapes }: { shapes: Shape[] }) {
  return (
    <>
      {shapes.map((s, i) => {
        switch (s.kind) {
          case "path":
            return <path key={i} d={s.d} transform={s.transform} className={s.className} style={{ fill: s.paint }} />;
          case "stroke":
            return (
              <path key={i} d={s.d} style={{ fill: "none", stroke: s.paint, strokeWidth: s.width ?? 1 }} />
            );
          case "circle":
            return <circle key={i} cx={s.cx} cy={s.cy} r={s.r} style={{ fill: s.paint }} />;
          case "group":
            return (
              <g key={i} transform={s.transform} className={s.className}>
                <Shapes shapes={s.children} />
              </g>
            );
        }
      })}
    </>
  );
}

const VALLEY = valleyShapes();

/** The landscape behind the Desk's headline: sky, ridges, lookout, mist. */
export const Valley = memo(function Valley() {
  const id = useId().replace(/:/g, "");
  return (
    <svg
      className="rl-valley"
      aria-hidden="true"
      viewBox={`0 0 ${VALLEY_WIDTH} ${VALLEY_HEIGHT}`}
      preserveAspectRatio="none"
      shapeRendering="crispEdges"
    >
      <defs>
        <linearGradient id={`${id}air`} x2="0" y2="1">
          <stop style={{ stopColor: "var(--sky)" }} />
          <stop offset=".58" style={{ stopColor: "var(--dusk)" }} />
          <stop offset="1" style={{ stopColor: "var(--horizon)" }} />
        </linearGradient>
        <linearGradient id={`${id}mist`}>
          <stop style={{ stopColor: "var(--vista)" }} />
          <stop offset=".40" style={{ stopColor: "var(--vista)", stopOpacity: 0.99 }} />
          <stop offset=".55" style={{ stopColor: "var(--vista)", stopOpacity: 0.75 }} />
          <stop offset=".63" style={{ stopColor: "var(--vista)", stopOpacity: 0 }} />
        </linearGradient>
      </defs>
      <rect width={VALLEY_WIDTH} height={VALLEY_HEIGHT} style={{ fill: `url(#${id}air)` }} />
      <Shapes shapes={VALLEY} />
      <rect width={VALLEY_WIDTH} height={VALLEY_HEIGHT} style={{ fill: `url(#${id}mist)` }} />
    </svg>
  );
});

/** A radio sprite; `shell` picks its colours and head (wrapped). */
export function Sprite({ shell, className }: { shell: number; className?: string }) {
  return (
    <svg
      className={className ?? "rl-sprite"}
      aria-hidden="true"
      viewBox={`0 0 ${SPRITE_WIDTH} ${SPRITE_HEIGHT}`}
      shapeRendering="crispEdges"
    >
      <Shapes shapes={spriteShapes(shell)} />
    </svg>
  );
}

const ICON_PATHS = {
  desk: "M3 3h7v7H3z M14 3h7v7h-7z M3 14h7v7H3z M14 14h7v7h-7z",
  queue: "M3 13l4-9h10l4 9v7H3z M3 13h5l2 3h4l2-3h5",
  tune: "M3 6h3m4 0h11M3 12h11m4 0h3M3 18h5m4 0h9M6 4v4h4V4zM14 10v4h4v-4zM8 16v4h4v-4z",
  signal: "M5 20v-3m5 3v-7m5 7V9m5 11V4",
  arrow: "M4 12h15m-6-6 6 6-6 6",
  talk: "M4 4h16v13H9l-5 4z M8 9h8m-8 4h5",
  back: "M20 12H5m6-6-6 6 6 6",
  calm: "M3 12h4l2-4 3 8 2-4h7",
  list: "M8 6h12M8 12h12M8 18h12M4 6h.5M4 12h.5M4 18h.5",
  plan: "M4 4h16v16H4z M4 9h16 M9 9v11",
  book: "M5 4h11a3 3 0 0 1 3 3v13H8a3 3 0 0 1-3-3z M5 17a3 3 0 0 1 3-3h11",
  plug: "M9 3v5m6-5v5M6 8h12v4a6 6 0 0 1-12 0z M12 18v3",
  keys: "M3 6h18v12H3z M7 10h1m3 0h1m3 0h1m-9 4h8",
  agents: "M8 4h8v7H8z M4 20v-3a4 4 0 0 1 4-4h8a4 4 0 0 1 4 4v3 M10 7h.5m3 0h.5",
  day: "M12 8a4 4 0 1 0 0 8a4 4 0 1 0 0-8z M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5",
  records: "M3 4h18v5H3z M5 9v11h14V9 M10 13h4",
} as const;

export type IconName = keyof typeof ICON_PATHS;

/** A line icon of the design's set. */
export function Icon({ name }: { name: IconName }) {
  return (
    <svg
      className="rl-icon"
      aria-hidden="true"
      viewBox="0 0 24 24"
      stroke="currentColor"
      strokeWidth="1.9"
      fill="none"
      strokeLinejoin="round"
      strokeLinecap="round"
    >
      <path d={ICON_PATHS[name]} />
    </svg>
  );
}
