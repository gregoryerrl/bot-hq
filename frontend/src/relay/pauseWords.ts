import type { SessionPause } from "../lib/bindings";
import { formatShort } from "../lib/time";

/** A Pause on one line: who took it and since when. `null` for the record: it
 *  is not read yet, or there is none (a Pause just taken). `titleOf` names a
 *  session it knows. */
export function pauseWords(
  p: SessionPause | null | undefined,
  titleOf: (sessionId: string) => string | undefined,
  now?: number,
): string {
  if (!p) return "paused";
  const by =
    p.paused_by !== "controller"
      ? "by you"
      : p.controller_session
        ? `by the Driver “${titleOf(p.controller_session) ?? p.controller_session}”`
        : "by a Driver";
  return `paused ${by} since ${formatShort(p.paused_at, now)}`;
}
