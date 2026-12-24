/**
 * Relay's pixel art, as pure data: the valley under the Desk's headline and
 * the radio sprites. Ported from the design source (Astra 6.3's candidate,
 * dark version): the same seeded ridges, firs, clouds and lookout, so the
 * landscape keeps its shape between renders.
 *
 * Every paint is a `var(--…)` of `relay.css`'s palette — no colour value is
 * spelled here (the colour sweep reads this file). Same-coloured cells are
 * folded into one path, so the valley is a few dozen nodes, not a thousand
 * rects.
 */

/** One drawn shape. `paint` is a CSS colour expression (`var(--sky)`). */
export type Shape =
  | { kind: "path"; d: string; paint: string; transform?: string; className?: string }
  | { kind: "stroke"; d: string; paint: string; width?: number }
  | { kind: "circle"; cx: number; cy: number; r: number; paint: string }
  | { kind: "group"; transform: string; className?: string; children: Shape[] };

const v = (name: string) => `var(--${name})`;

/** The valley's view box: 480 × 86, stretched to the vista. */
export const VALLEY_WIDTH = 480;
export const VALLEY_HEIGHT = 86;

/** The seeded generator of the design (Park–Miller, seed 69). */
function seeded(seed: number) {
  let s = seed;
  return () => (s = (s * 16807) % 2147483647) / 2147483647;
}

/** A filled cell as path data: `M x y h w v h h -w z`. */
const cell = (x: number, y: number, w: number, h: number) => `M${x} ${y}h${w}v${h}h${-w}z`;

function ridge(
  rand: () => number,
  points: [number, number][],
  paint: string,
  light: string,
): Shape[] {
  let body = "";
  let lit = "";
  let n = 0;
  for (let x = 0; x < VALLEY_WIDTH; x += 2) {
    if (x >= points[n + 1][0]) n++;
    const [u, a] = points[n];
    const [r, t] = points[n + 1];
    const y = Math.round(a + ((t - a) * (x - u)) / (r - u) + rand() * 2);
    body += cell(x, y, 2, 100 - y);
    if (rand() > 0.68) lit += cell(x, y, 2, 1 + Math.floor(rand() * 3));
  }
  return [
    { kind: "path", d: body, paint },
    { kind: "path", d: lit, paint: light },
  ];
}

const FIR =
  "M0 0v-3h-5v-2h2v-2h1v-1h-2v-1h1v-2h2v-2h-1v-2h1v-2h1v-3h1v3h1v3h1v2H2v2h2v2h1v1H3v2h2v1h1v2H1v2Z";
const fir = (x: number, y: number, s: number, paint: string): Shape => ({
  kind: "path",
  d: FIR,
  paint,
  transform: `translate(${x} ${y}) scale(${s})`,
});

const CLOUD = "M0 0h45v-1h-6v-2h-5v-2h-4v-3h-3v-2h-8v2h-3v4h-6v2H4v1H0z";
const cloud = (x: number, y: number, s: number): Shape => ({
  kind: "path",
  d: CLOUD,
  paint: v("cloud"),
  transform: `translate(${x} ${y}) scale(${s})`,
});

/** The lookout on stilts: wires, the cable car, the tower, its lamp. */
function lookout(): Shape {
  const tower = v("tower");
  return {
    kind: "group",
    transform: "translate(382 0)",
    children: [
      {
        kind: "stroke",
        paint: tower,
        d: "M-164 26Q-82 70 0 38Q54 54 110 13M-164 28Q-82 72 0 40Q54 56 110 15",
      },
      {
        kind: "group",
        transform: "translate(-62 47)",
        className: "rl-car",
        children: [
          { kind: "path", paint: tower, d: "M-1 0h2v5h4v2h2v9H5v1H-5v-1h-2V7h2V5h4z" },
          { kind: "path", paint: v("paint"), d: "M-6 8H6v7H-6z" },
          { kind: "path", paint: v("window"), d: "M-5 8h4v4h-4zm6 0h4v4H1z" },
        ],
      },
      {
        kind: "stroke",
        paint: tower,
        width: 2,
        d: "M-8 42l-4 23m20-23 4 23M-9 42l19 18M9 42l-19 18M-11 54h22",
      },
      {
        kind: "path",
        paint: tower,
        d: "M-15 40h30v4h-30zM-11 28h22v13h-22zM-16 29v-2h4v-2h4v-2h4v-2h8v2h4v2h4v2h4v2zM-1 22V6h2v16z",
      },
      { kind: "path", paint: v("paint"), d: "M-9 26h8v-3h5v2h5v2H-9zM-10 35h20v4h-20zM1 9h8v2h4v4H8v-2H1z" },
      { kind: "path", paint: v("window"), d: "M-9 30h5v4h-5zm7 0h5v4h-5zm7 0h4v4H5z" },
      { kind: "path", paint: v("paint-shadow"), d: "M3 35h7v4H3z" },
      { kind: "path", paint: v("glint"), d: "M-1 5h2v3h-2z", className: "rl-lamp" },
      { kind: "path", paint: tower, d: "M-16 36h1v5h-1zm30 0h1v5h-1zm-30 0h31v1h-31z" },
    ],
  };
}

/**
 * The valley at dusk, back to front, without the sky gradient and the mist
 * (the component draws those, since they need element ids).
 */
export function valleyShapes(): Shape[] {
  const rand = seeded(69);
  const out: Shape[] = [
    { kind: "circle", cx: 327, cy: 36, r: 18, paint: v("halo") },
    { kind: "circle", cx: 327, cy: 36, r: 15, paint: v("moon") },
    cloud(204, 28, 1.2),
    cloud(284, 16, 0.7),
    cloud(333, 34, 0.72),
    cloud(429, 21, 1.25),
    { kind: "stroke", paint: v("wisp"), d: "M262 38h38m-22 3h40m22-2h35M198 30h75m132-6h50" },
    {
      kind: "path",
      paint: v("birds"),
      d: "M280 26h3v1h2v-1h3v1h-2v1h-3v-1h-3zM292 22h2v1h2v-1h2v1h-2v1h-2v-1h-2z",
    },
    ...ridge(
      rand,
      [[0, 80], [220, 42], [239, 49], [269, 31], [309, 53], [334, 46], [355, 51], [401, 25], [437, 45], [480, 31]],
      v("far"),
      v("far-light"),
    ),
    ...ridge(
      rand,
      [[0, 82], [198, 49], [245, 61], [259, 54], [302, 67], [327, 56], [346, 60], [369, 47], [396, 59], [480, 35]],
      v("mid"),
      v("mid-light"),
    ),
  ];
  for (let k = 0; k < 100; k++) out.push(fir(192 + Math.round(rand() * 288), 77, 0.35 + rand() * 0.5, v("woods")));
  out.push(
    ...ridge(rand, [[0, 89], [207, 59], [303, 80], [365, 63], [394, 56], [480, 69]], v("hill"), v("hill-light")),
  );
  out.push(lookout());
  for (let k = 0; k < 35; k++) {
    const x = k < 18 ? 212 + Math.floor(rand() * 67) : 411 + Math.floor(rand() * 69);
    out.push(fir(x, 81, 0.45 + rand() * 1.6, v("pines")));
  }
  out.push(
    ...ridge(
      rand,
      [[0, 94], [210, 77], [255, 70], [298, 88], [361, 65], [403, 61], [435, 73], [480, 52]],
      v("near"),
      v("near-light"),
    ),
    fir(455, 78, 2.6, v("firs")),
    fir(470, 71, 2.1, v("firs")),
    fir(235, 88, 2.15, v("pines")),
  );
  return out;
}

/** How many sprite shells and project colours the palette carries. */
export const SPRITE_SHELLS = 3;
export const PROJECT_TONES = 9;

const SPRITE_BODY = [
  ".......xx.......",
  "......xyyx......",
  ".......xx.......",
  "...xxxxxxxxxx...",
  "..xwhhhhhhaaax..",
  ".xwhaaaaaaaaabx.",
  ".xaavvvvvvvvabx.",
  "xxavvvvvvvvvvbxx",
  "xavvveevveevvvbx",
  "xbvvveevveevvvbx",
  ".xavvvvvvvvvvbx.",
  "..xaaaaaaaabbx..",
  "...xxxxxxxxxx...",
  "..xavhhaaaabvbx.",
  "..xxvabyyaabvxx.",
  "....xvvvvvvx....",
  "....xbbxxbbx....",
];
/** The three heads: an antenna, two ears, a hat — one per shell. */
const SPRITE_HEADS = [
  SPRITE_BODY.slice(0, 3),
  ["..xx........xx..", "..xax......xax..", "...xax....xax..."],
  ["......xxx.......", ".....xyyyx......", "....xxxxxxx....."],
];

/** The sprite's view box: 16 × 17 cells. */
export const SPRITE_WIDTH = 16;
export const SPRITE_HEIGHT = 17;

/**
 * A radio sprite for shell `n` (0-based, wrapped onto the palette's shells),
 * one path per colour.
 */
export function spriteShapes(n: number): Shape[] {
  const shell = (((n % SPRITE_SHELLS) + SPRITE_SHELLS) % SPRITE_SHELLS) + 1;
  const art = [...SPRITE_HEADS[shell - 1], ...SPRITE_BODY.slice(3)];
  const paints: Record<string, string> = {
    x: v("rim"),
    v: v("visor"),
    w: v("glint"),
    a: v(`shell-${shell}`),
    b: v(`shade-${shell}`),
    h: v(`light-${shell}`),
    y: v("window"),
    e: v("eyes"),
  };
  const paths: Record<string, string> = {};
  art.forEach((row, y) =>
    [...row].forEach((c, x) => {
      if (paints[c]) paths[c] = (paths[c] ?? "") + cell(x, y, 1, 1);
    }),
  );
  return Object.entries(paths).map(([c, d]) => ({ kind: "path", d, paint: paints[c] }));
}

/** The palette's project tone at `index`, wrapped. */
export function projectTone(index: number): string {
  const n = index < 0 ? 0 : index % PROJECT_TONES;
  return v(`p-${n + 1}`);
}

/**
 * The colours of the projects on the page. Each takes the tone of its place in
 * the whole list, so it keeps its colour as the page changes; where that tone
 * is taken by one listed before it, the next free one. Two share a tone only
 * when more projects are shown than the palette has tones.
 */
export function projectTones(listed: string[], shown: string[]): Record<string, string> {
  const place = (p: string) => Math.max(0, listed.indexOf(p));
  const taken = new Set<number>();
  const tones: Record<string, string> = {};
  for (const p of [...new Set(shown)].sort((a, b) => place(a) - place(b))) {
    let n = place(p) % PROJECT_TONES;
    if (taken.size < PROJECT_TONES) while (taken.has(n)) n = (n + 1) % PROJECT_TONES;
    taken.add(n);
    tones[p] = projectTone(n);
  }
  return tones;
}
