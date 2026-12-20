import type { SessionPause } from "./bindings";
import { formatTimestamp } from "./time";

/** A session's stored Pause (#199), as `get_session_pause` returns it. */
export type StoredPause = SessionPause;

/** Who took the Pause and when, for the Paused bar: "by you at …" or "by
 *  <controller> of <session> at …", and whether it outlived a relaunch.
 *  `null` when nothing is stored (an in-memory Pause, or none). */
export function pausedByLine(p: StoredPause | null | undefined): string | null {
  if (!p) return null;
  const who =
    p.paused_by === "controller"
      ? p.controller_slug && p.controller_session
        ? `${p.controller_slug} of ${p.controller_session}`
        : "a delegated controller"
      : "you";
  return `by ${who} at ${formatTimestamp(p.paused_at)}${p.carried ? ", kept across a relaunch" : ""}`;
}
