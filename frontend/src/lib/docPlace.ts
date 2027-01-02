/**
 * A part of a document as Find in record names it: the heading it stands
 * under, and which of the document's parts it is, counted from 0.
 */
export interface DocPlace {
  heading: string | null;
  part: number;
  parts: number;
}

/** A heading as it reads, whether it is written in Markdown or drawn. */
const reads = (heading: string) =>
  heading
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/[*_`~\\]/g, "")
    .replace(/\s+/g, " ")
    .trim();

/** The most characters a part keeps of its heading; of a longer one it has these
 *  and "…" (`HEADING_MAX` in `record_index/parts.rs`). */
const HEADING_MAX = 200;

/** Which of a drawn document's headings a place stands under: `down` is how far
 *  down the document each stands, from 0 to 1. Of several that read the same,
 *  the one nearest to where the part should stand. Null when none does. */
export function headingOf(place: DocPlace, headings: { text: string; down: number }[]): number | null {
  if (place.heading === null) return null;
  const kept = [...place.heading];
  // A cut one is compared as far as it goes. A link the cut left open keeps its
  // words when they are whole. Brackets do not count: a cut just behind "]" does
  // not say whether an address followed.
  const cut = kept.length > HEADING_MAX;
  const begins = (heading: string) => reads(heading).replace(/[[\]]/g, "");
  const closed = (heading: string) => heading.replace(/\[([^\]]*)(\]\([^)]*)?$/, (_, words, address) => (address ? words : ""));
  const wanted = cut ? begins(closed(kept.slice(0, HEADING_MAX).join(""))) : reads(place.heading);
  if (cut && !wanted) return null;
  const same = (text: string) => (cut ? begins(text).startsWith(wanted) : reads(text) === wanted);
  const far = (i: number) => Math.abs(headings[i]!.down - downOf(place));
  return headings.reduce<number | null>((best, h, i) => (same(h.text) && (best === null || far(i) < far(best)) ? i : best), null);
}

/** About how far down its document a part stands. */
export const downOf = (place: DocPlace) => (place.parts > 0 ? place.part / place.parts : 0);

/** The part of a document that was opened from Find in record, carried by the
 *  navigation. */
export const docPlaceIn = (state: unknown): DocPlace | null => (state as { docPlace?: DocPlace } | null)?.docPlace ?? null;
