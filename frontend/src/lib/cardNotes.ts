import type { CardNote } from "./bindings";
import { formatShort } from "./time";

/** A Driver's read on an open card (`app_control note`), as every surface says
 *  it: whose it is and when, then what it would pick and why. It is a read:
 *  nothing is picked by it. */
export function noteWords(n: CardNote, now = Date.now()): { who: string; says: string } {
  return {
    who: `${n.session_title || "A Driver"}’s read, ${formatShort(n.at, now)}${n.outdated ? ", before this card changed" : ""}:`,
    says: n.pick === null ? n.text : `would pick “${n.pick}” — ${n.text}`,
  };
}
