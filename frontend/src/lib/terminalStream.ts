// How a terminal pane joins what it was shown on opening with the output that
// follows. Pure: the pane (`components/TerminalPane.tsx`) does what a step
// says, and `terminalStream.test.ts` pins every case.
//
// The backend keeps a terminal's output for a later showing BEFORE it sends
// it on (`core/terminal.rs`), so a pane that opens while output flows is sent
// bytes its snapshot already holds, and a piece can begin before the
// snapshot's end and reach past it. Both carry their place in one count of
// the terminal's bytes: a snapshot says where it ends, a piece where it
// begins. And both say which terminal they are of: one that takes another's
// place under the same key has a greater number, and counts from 0 again.

/** Where a pane stands: which terminal it shows, and the place of the first
 *  byte of that terminal's output it has not shown yet. */
export interface Cursor {
  terminal: number;
  next: number;
}

/** A piece of a terminal's output, as a `terminal:output` event carries it. */
export interface Chunk {
  terminal: number;
  start: number;
  bytes: Uint8Array;
}

export type Step =
  /** Nothing of it is new here: shown already, or of a terminal that was replaced. */
  | { kind: "skip" }
  /** Write `bytes`; the pane then stands at `cursor`. */
  | { kind: "write"; bytes: Uint8Array; cursor: Cursor }
  /** Bytes before it never came (or it is of a later terminal whose beginning
   *  was missed): read the terminal anew, and go on from that. */
  | { kind: "resync" };

/** What a pane that stands at `cursor` does with `chunk`. */
export function step(cursor: Cursor, chunk: Chunk): Step {
  // A terminal that was replaced may still have a last piece on its way.
  if (chunk.terminal < cursor.terminal) return { kind: "skip" };
  if (chunk.terminal > cursor.terminal) {
    // A later terminal under the same key. From its first byte the pane
    // simply goes on with it; anything else means its beginning was missed.
    if (chunk.start !== 0) return { kind: "resync" };
    return { kind: "write", bytes: chunk.bytes, cursor: { terminal: chunk.terminal, next: chunk.bytes.length } };
  }
  const end = chunk.start + chunk.bytes.length;
  if (end <= cursor.next) return { kind: "skip" };
  if (chunk.start > cursor.next) return { kind: "resync" };
  return {
    kind: "write",
    bytes: chunk.start < cursor.next ? chunk.bytes.subarray(cursor.next - chunk.start) : chunk.bytes,
    cursor: { terminal: cursor.terminal, next: end },
  };
}
