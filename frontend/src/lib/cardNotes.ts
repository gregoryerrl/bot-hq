import type { CardNote, EarlierRead, SessionTrayView } from "./bindings";
import { formatShort } from "./time";

/** One name for the Driver of a recorded decision or settlement. */
export const driverWords = (title: string) => `the Driver “${title}”`;

/** The reason is the Driver's, separate from the pick sent to the asker. */
export function answerReason(row: SessionTrayView, by: string): string {
  const pick = row.picked_option;
  const verb = pick === "Approve" ? "Approved" : pick === "Reject" || pick?.startsWith("Reject — ") ? "Rejected" : "Answered";
  return `${verb} by ${by}: ${row.answer_why}`;
}

/** A Driver's read on an open card (`app_control note`), as every surface says
 *  it: that it is a Driver's, of which session and when, then what it would
 *  pick and why. It is a read: nothing is picked by it. */
export function noteWords(n: CardNote, now = Date.now()): { who: string; says: string } {
  return {
    who: `Driver’s read, ${n.session_title ? `“${n.session_title}”, ` : ""}${formatShort(n.at, now)}${n.outdated ? ", before this card changed" : ""}:`,
    says: n.pick === null ? n.text : `would pick “${n.pick}” — ${n.text}`,
  };
}

/** What a gate with no read of its own says of an earlier, identical one
 *  (feedback #256): that gate's read, and whether what it publishes has
 *  changed since. `null` when there was none. */
export function earlierReadWords(r: EarlierRead | null | undefined, now = Date.now()): string | null {
  if (!r) return null;
  const read = `${r.by ? `read by ${r.by}` : "which was read (by whom is not recorded)"}, ${formatShort(r.at, now)}`;
  const gate = r.gate_id.slice(0, 8);
  if (r.changed) return `Same command as gate ${gate}, ${read}. What it publishes, or the text it replaces, has changed since`;
  return r.live_uncompared
    ? `Same command and body as gate ${gate}, ${read}. Whether the text it replaces has changed since is not known`
    : `Identical to gate ${gate}, ${read}`;
}
