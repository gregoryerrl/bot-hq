import type { Element, ElementContent, Root } from "hast";

/** What `session_doc_write` puts between a document and a part appended to it
 *  (`src/signaling/bridge/session_docs.rs`). A plain `---` is the writer's own. */
const SEPARATOR = /\n\n---\n_appended (\d{4}-\d{2}-\d{2}T[\d:.]+Z)_\n\n/g;

/** Where in a session document the part appended to it last begins, and when
 *  that was; `null` when nothing was appended, or when a code block runs across
 *  the place. */
export function appendedPart(body: string): { from: number; at: string } | null {
  const last = [...body.matchAll(SEPARATOR)].pop();
  if (!last) return null;
  const before = body.slice(0, last.index);
  if ((before.match(/^\s*(```|~~~)/gm)?.length ?? 0) % 2 === 1) return null;
  return { from: last.index + 2, at: last[1] };
}

/** What is drawn from the source's `from` on, in a `<div data-part>` of its own:
 *  a rehype plugin for `components/Markdown.tsx`. The document is read as one
 *  text, so a link in one part finds its address in the other. */
export function rehypePartFrom(from: number) {
  return () => (tree: Root) => {
    const first = tree.children.findIndex((n) => (n.position?.start.offset ?? -1) >= from);
    if (first < 0) return;
    const part: Element = {
      type: "element",
      tagName: "div",
      properties: { dataPart: String(from) },
      children: tree.children.slice(first) as ElementContent[],
    };
    tree.children = [...tree.children.slice(0, first), part];
  };
}
