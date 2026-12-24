/**
 * The controller holding a session, when a halt's declarer is one:
 * `controller:<session>/<slug>` (`storage::session_direction::held_by`, the
 * same rule). `null` for a halt a participant or bot-hq declared.
 */
export function heldBy(declaredBy: string): { session: string; slug: string } | null {
  const held = /^controller:(.*)\/([^/]*)$/.exec(declaredBy);
  return held ? { session: held[1], slug: held[2] } : null;
}
