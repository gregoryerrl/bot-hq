/**
 * Where a line of code may go on: at a space, or after one of `/ , = : ; &`
 * when what follows is a word again. A browser left to itself also breaks after
 * `-`, `!`, `|`, `?` and `}`, so `--repo` or `!=` stood in two halves, and the
 * reader could not tell what belonged together. A piece longer than its line
 * is still broken inside: nothing scrolls sideways.
 */

/** After one of these a line may go on, but not between two marks (`&&`, `=>`). */
const JOINT = /[/,=:;&]+/g;
/** What begins a word after them. */
const NEXT = /[\w"'`$.{[(<~@%+\\*#]/;

/** The run with a line feed at each joint. A path's first slash stays with the
 *  path: `--out=/tmp/a` goes on after `=`, `/tmp/a` after `/tmp/`. */
function withJoints(run: string): string {
  return run.replace(JOINT, (marks, at: number) => {
    const next = run[at + marks.length];
    if (next === undefined || !NEXT.test(next)) return marks;
    if (/^[^/]+\/$/.test(marks)) return `${marks.slice(0, -1)}\n/`;
    if (marks === "/" && !/[\w)\]}*]/.test(run[at - 1] ?? "")) return marks;
    return `${marks}\n`;
  });
}

/** A mark at which Chrome and WebKit break a word by themselves: the first ones
 *  before anything, the others before an opening bracket (measured, every pair
 *  of ASCII characters). */
const MARK = String.raw`[-!?|}/](?=\S)|["#%)*+.>\\\]~](?=[(<[{])`;
const BREAKS_BY_ITSELF = new RegExp(MARK);
/** The last two of a run of such marks, with the character after them: enough
 *  for `--repo` and `!=`. A rule of dashes held whole would leave its line. Not
 *  before anything beyond ASCII: it can be the rest of the same character (an
 *  accent, the second half of a flag), which WebKit then draws as two. */
const HOLD = new RegExp(String.raw`(?:${MARK}){1,2}(?!${MARK})\S(?![^\s!-~])`, "gu");
/** Held parts that touch (`-a-b-c`) are one to a browser: no more than this many. */
const MOST_TOUCHING = 4;

export interface CodePiece {
  text: string;
  /** Marks in it have to be held ({@link holds}): a browser would break there. */
  held: boolean;
  /** The line may go on after it. */
  joint: boolean;
}

/** A line, or a text of several, in pieces that stay whole; joined they are the
 *  text, character for character. */
export function codePieces(text: string): CodePiece[] {
  const out: CodePiece[] = [];
  const add = (piece: CodePiece) => {
    const last = out[out.length - 1];
    // Words and spaces that need nothing stand in one piece.
    if (last && !last.held && !last.joint && !piece.held) {
      last.text += piece.text;
      last.joint = piece.joint;
    } else out.push(piece);
  };
  for (const run of text.split(/(\s+)/)) {
    if (!run) continue;
    // A run without spaces has no line break either: it marks the joints.
    const parts = /^\s/.test(run) ? [run] : withJoints(run).split("\n");
    parts.forEach((part, i) => add({ text: part, held: BREAKS_BY_ITSELF.test(part), joint: i < parts.length - 1 }));
  }
  return out;
}

/** A held piece in its parts, joined the same text: no line may break inside
 *  one with `hold`. */
export function holds(text: string): { at: number; text: string; hold: boolean }[] {
  const out: { at: number; text: string; hold: boolean }[] = [];
  let from = 0;
  let touching = 0;
  for (const m of text.matchAll(HOLD)) {
    touching = m.index === from ? touching + 1 : 1;
    // Left as it is, the next one touches none: the line may break here.
    if (touching > MOST_TOUCHING) continue;
    if (m.index > from) out.push({ at: from, text: text.slice(from, m.index), hold: false });
    out.push({ at: m.index, text: m[0], hold: true });
    from = m.index + m[0].length;
  }
  if (from < text.length) out.push({ at: from, text: text.slice(from), hold: false });
  return out;
}
