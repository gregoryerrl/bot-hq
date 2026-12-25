/**
 * Marks ranges of a Markdown source in what is drawn from it: a rehype plugin
 * for `components/Markdown.tsx`. The ranges are of the source, in UTF-16 units;
 * each text that was drawn from a marked place is wrapped in
 * `<mark data-mark="n">`, `n` being the range's number. One range can be drawn
 * in several pieces (a phrase with a bold word in it), and one that stands
 * where nothing is drawn (the address of a link) is not marked at all.
 */
import type { Element, ElementContent, Root } from "hast";

export interface MarkRange {
  from: number;
  to: number;
}

/** How far a drawn character may stand behind the one before it, for an escape
 *  or an entity (`\*`, `&amp;`) between them. */
const NEAR = 40;

/**
 * Where each character of `drawn` stands in `source`, or -1 where nobody can
 * say. The two differ where Markdown leaves something out: the fences of a
 * code block, the `> ` before a quoted line, a backslash.
 */
export function placesIn(drawn: string, source: string): number[] {
  const places = new Array<number>(drawn.length).fill(-1);
  // The line of an opening fence is not drawn.
  let next = /^\s*(```|~~~)/.test(source) && source.includes("\n") ? source.indexOf("\n") + 1 : 0;
  let start = 0;
  for (const line of drawn.split("\n")) {
    const whole = line === "" ? -1 : source.indexOf(line, next);
    if (whole >= 0) {
      for (let i = 0; i < line.length; i++) places[start + i] = whole + i;
      next = whole + line.length;
    } else {
      for (let i = 0; i < line.length; i++) {
        const at = source.slice(next, next + NEAR).indexOf(line[i]!);
        if (at < 0) continue;
        places[start + i] = next + at;
        next += at + 1;
      }
    }
    start += line.length + 1;
  }
  return places;
}

/** `text` in pieces, those inside a range as `<mark>`s. */
function marked(text: string, from: number, source: string, marks: readonly MarkRange[]): ElementContent[] {
  const places = placesIn(text, source);
  const out: ElementContent[] = [];
  let m = 0;
  let start = 0;
  let inside = -1;
  const close = (end: number) => {
    if (end === start) return;
    const piece = { type: "text" as const, value: text.slice(start, end) };
    out.push(inside < 0 ? piece : { type: "element", tagName: "mark", properties: { dataMark: inside }, children: [piece] });
    start = end;
  };
  for (let i = 0; i < text.length; i++) {
    let now = -1;
    if (places[i]! >= 0) {
      const at = from + places[i]!;
      while (m < marks.length && marks[m]!.to <= at) m++;
      if (m < marks.length && marks[m]!.from <= at) now = m;
    }
    if (now !== inside) {
      close(i);
      inside = now;
    }
  }
  close(text.length);
  return out;
}

/** `marks` in order, none over another. */
export function rehypeMarkRanges(source: string, marks: readonly MarkRange[]) {
  return () => (tree: Root) => {
    type Span = [from: number, to: number];
    const spanOf = (node: Root | ElementContent | Root["children"][number], outer: Span): Span => {
      const from = node.position?.start.offset;
      const to = node.position?.end.offset;
      // The text of a code block has no place of its own; its parent has one.
      return from === undefined || to === undefined ? outer : [from, to];
    };
    const walk = (node: Root | Element, outer: Span) => {
      const children: ElementContent[] = [];
      for (const child of node.children as ElementContent[]) {
        const span = spanOf(child, outer);
        if (child.type === "element") walk(child, span);
        if (child.type === "text" && marks.some((r) => r.from < span[1] && r.to > span[0]))
          children.push(...marked(child.value, span[0], source.slice(...span), marks));
        else children.push(child);
      }
      node.children = children;
    };
    walk(tree, [0, source.length]);
  };
}
