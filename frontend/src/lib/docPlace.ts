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

/** Which of a drawn document's headings a place stands under: `down` is how far
 *  down the document each stands, from 0 to 1. Of several that read the same,
 *  the one nearest to where the part should stand. Null when none does. */
export function headingOf(place: DocPlace, headings: { text: string; down: number }[]): number | null {
  if (place.heading === null) return null;
  const wanted = reads(place.heading);
  const far = (i: number) => Math.abs(headings[i]!.down - downOf(place));
  return headings.reduce<number | null>((best, h, i) => (reads(h.text) === wanted && (best === null || far(i) < far(best)) ? i : best), null);
}

/** About how far down its document a part stands. */
export const downOf = (place: DocPlace) => (place.parts > 0 ? place.part / place.parts : 0);
