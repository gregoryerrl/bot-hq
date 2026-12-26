/** How long a model has said nothing when the backend tells of it (`STALL_THRESHOLD`
 *  of `src/core/watchdog.rs`). */
const TOLD_AFTER_MS = 90_000;

/** `40s`, `12m`, `3h`, `11d`: a length of time, short. */
export function span(ms: number): string {
  const min = Math.floor(ms / 60_000);
  if (min < 1) return `${Math.max(0, Math.floor(ms / 1000))}s`;
  if (min < 60) return `${min}m`;
  return min < 24 * 60 ? `${Math.floor(min / 60)}h` : `${Math.floor(min / (24 * 60))}d`;
}

/** Since when each session has a silent participant, in milliseconds, out of
 *  the health store. A silence that no event told to this window, only the
 *  snapshot at its start, has no time and is not in it. */
export function silentSince(
  health: Record<string, Record<string, string | undefined>>,
  since: Record<string, Record<string, number>>,
): Record<string, number> {
  const out: Record<string, number> = {};
  for (const [session, agents] of Object.entries(since)) {
    const told = Object.entries(agents).filter(([agent]) => health[session]?.[agent] === "stalled");
    if (told.length > 0) out[session] = Math.min(...told.map(([, at]) => at)) - TOLD_AFTER_MS;
  }
  return out;
}
