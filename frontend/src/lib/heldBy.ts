import type { HaltDriver } from "./bindings";

/** Is a halt its Driver's move: the Driver holds or directs the session, and
 *  bot-hq can give it a turn? */
export const driverMoves = (driver: HaltDriver | null | undefined): boolean => !!driver && !driver.cannot_be_woken;

/** Who declared a halt, in words: a hold's declarer is no participant of the
 *  session, so `label` does not know it. */
export const haltAuthor = (declaredBy: string, label: (agent: string) => string = (agent) => agent): string =>
  heldBy(declaredBy) ? "its Driver" : label(declaredBy);

/**
 * The controller holding a session, when a halt's declarer is one:
 * `controller:<session>/<slug>` (`storage::session_direction::held_by`, the
 * same rule). `null` for a halt a participant or bot-hq declared.
 */
export function heldBy(declaredBy: string): { session: string; slug: string } | null {
  const held = /^controller:(.*)\/([^/]*)$/.exec(declaredBy);
  return held ? { session: held[1], slug: held[2] } : null;
}
