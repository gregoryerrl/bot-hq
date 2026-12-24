/** What the backend cuts a document's first line to, in UTF-8 bytes
 *  (`first_line`): a line this long may stop inside a word. */
const CUT_BYTES = 200;

/**
 * The first line of a text that says something, for a one-line preview:
 * Markdown's marks are taken off, its words stay as written. A code fence or
 * a rule is no line; `""` when there is none.
 */
export function plainLine(text: string): string {
  for (const raw of text.split("\n")) {
    if (/^\s*(```|~~~|([-*_]\s*){3,}$)/.test(raw)) continue;
    const line = raw
      .replace(/^\s*(>\s*)*(#{1,6}\s+|[-*+]\s+(\[[ xX]\]\s+)?)?/, "")
      .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
      .replace(/(\*\*|__|~~)(?=\S)(.*?\S)\1/g, "$2")
      .replace(/(^|[\s(])\*(?=\S)([^*]*\S)\*(?=$|[\s.,;:!?)])/g, "$1$2")
      // A mark whose other half was cut off with the rest of the line.
      .replace(/(^|\s)(\*\*|__)(?=\S)/g, "$1")
      .replace(/`/g, "")
      .trim();
    if (line) return line;
  }
  return "";
}

/** A document's first line as the backend sends it, cut back to a whole word
 *  where the backend cut it. */
export function docPreview(firstLine: string): string {
  const cut = new TextEncoder().encode(firstLine).length > CUT_BYTES - 4;
  const line = plainLine(cut ? firstLine.replace(/\s+\S*$/, "") : firstLine);
  return cut && line ? `${line}…` : line;
}
