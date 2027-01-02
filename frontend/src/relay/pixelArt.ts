/**
 * Relay's pixel art, as pure data: the sprites of the Drivers. Ported from the
 * design source (Astra 6.3's candidate, dark version).
 *
 * Every paint is a `var(--…)` of `relay.css`'s palette — no colour value is
 * spelled here (the colour sweep reads this file). Same-coloured cells are
 * folded into one path.
 */

/** One drawn shape. `paint` is a CSS colour expression (`var(--rim)`). */
export interface Shape {
  d: string;
  paint: string;
}

const v = (name: string) => `var(--${name})`;

/** A filled cell as path data: `M x y h w v h h -w z`. */
const cell = (x: number, y: number, w: number, h: number) => `M${x} ${y}h${w}v${h}h${-w}z`;

/** How many sprite shells the palette carries. */
export const SPRITE_SHELLS = 3;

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
 * A sprite for shell `n` (0-based, wrapped onto the palette's shells),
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
  return Object.entries(paths).map(([c, d]) => ({ d, paint: paints[c] }));
}
