/** What `session_doc_write` puts between a document and a part appended to it
 *  (`src/signaling/bridge/session_docs.rs`). A plain `---` is the writer's own. */
const SEPARATOR = /\n\n---\n_appended (\d{4}-\d{2}-\d{2}T[\d:.]+Z)_\n\n/g;

/** A session document cut before the part appended to it last, and when that
 *  was; `null` when nothing was appended, or when a code block runs across the
 *  cut and drawing the two apart would turn it inside out. */
export function appendedPart(body: string): { before: string; at: string; part: string } | null {
  const last = [...body.matchAll(SEPARATOR)].pop();
  if (!last) return null;
  const before = body.slice(0, last.index);
  if ((before.match(/^\s*(```|~~~)/gm)?.length ?? 0) % 2 === 1) return null;
  return { before, at: last[1], part: body.slice(last.index).trimStart() };
}
