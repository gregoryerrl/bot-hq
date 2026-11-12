import { describe, expect, it } from "vitest";
import { step, type Cursor } from "./terminalStream";

const bytes = (text: string) => new TextEncoder().encode(text);
const text = (b: Uint8Array) => new TextDecoder().decode(b);

/** Where a window stands after it was shown `shown` of terminal 4. */
const after = (shown: string): Cursor => ({ terminal: 4, next: shown.length });

/** A piece of terminal 4's output that begins at `start`. */
const piece = (start: number, said: string, terminal = 4) => ({ terminal, start, bytes: bytes(said) });

/** What a step writes, and where the window stands after it. */
function written(cursor: Cursor, chunk: ReturnType<typeof piece>) {
  const next = step(cursor, chunk);
  return next.kind === "write" ? { wrote: text(next.bytes), cursor: next.cursor } : next;
}

describe("a piece of a terminal's output, for a window that stands at a place in it", () => {
  it("is written whole when it begins where the window stands", () => {
    expect(written(after("history"), piece(7, "live"))).toEqual({ wrote: "live", cursor: { terminal: 4, next: 11 } });
  });

  // Output is kept for a later showing before it is sent on, so a window that
  // opens while output flows is sent what its snapshot already holds.
  it("is passed over when the window was shown all of it already", () => {
    expect(step(after("history"), piece(0, "history"))).toEqual({ kind: "skip" });
    expect(step(after("history"), piece(2, "sto"))).toEqual({ kind: "skip" });
    expect(step(after("history"), piece(7, ""))).toEqual({ kind: "skip" });
  });

  // A piece that was waiting to be sent when the snapshot was taken can begin
  // before the snapshot's end and reach past it.
  it("is written from where the window stands when it begins before that", () => {
    expect(written(after("history"), piece(4, "oryNEW"))).toEqual({ wrote: "NEW", cursor: { terminal: 4, next: 10 } });
    expect(written(after("history"), piece(0, "history!"))).toEqual({ wrote: "!", cursor: { terminal: 4, next: 8 } });
  });

  // What lies between was never received: it cannot be written, and writing
  // on past it would show a terminal that never was.
  it("asks for the terminal to be read anew when a piece before it is missing", () => {
    expect(step(after("history"), piece(8, "late"))).toEqual({ kind: "resync" });
    expect(step(after("history"), piece(9000, "x"))).toEqual({ kind: "resync" });
  });

  it("follows on, piece after piece", () => {
    let cursor = after("");
    const shown: string[] = [];
    for (const chunk of [piece(0, "ab"), piece(0, "ab"), piece(1, "bcd"), piece(4, "e"), piece(2, "cde")]) {
      const next = step(cursor, chunk);
      if (next.kind === "write") {
        shown.push(text(next.bytes));
        cursor = next.cursor;
      }
    }
    expect(shown.join("")).toBe("abcde");
    expect(cursor).toEqual({ terminal: 4, next: 5 });
  });
});

describe("a piece of another terminal that is kept under the same key", () => {
  // A terminal that was replaced may still have a last piece on its way.
  it("is passed over when it is of a terminal that came before", () => {
    expect(step(after("history"), piece(7, "its last words", 3))).toEqual({ kind: "skip" });
    expect(step(after("history"), piece(0, "x", 1))).toEqual({ kind: "skip" });
  });

  // A shell that was started again, a task's terminal that was opened again:
  // its output is counted from 0 again, and from its first byte the window
  // simply goes on with it.
  it("is followed from its first byte when it is of a terminal that came after", () => {
    expect(written(after("history"), piece(0, "$ ", 5))).toEqual({ wrote: "$ ", cursor: { terminal: 5, next: 2 } });
  });

  it("asks for the terminal to be read anew when the later terminal's beginning was missed", () => {
    expect(step(after("history"), piece(3, "late", 5))).toEqual({ kind: "resync" });
    // Also where the old terminal stood: the count is the new terminal's own.
    expect(step(after("history"), piece(7, "late", 5))).toEqual({ kind: "resync" });
  });
});
