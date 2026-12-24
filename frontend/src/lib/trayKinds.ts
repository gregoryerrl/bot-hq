/**
 * Which kind a tray row is: an approval gate, or a question.
 *
 * A leaf module (see `participantNames.ts` for why that matters):
 * `lib/attention` counts by these two, and `components/HaltBanner` draws by
 * them and also reads `lib/standing`, which reads `lib/attention`. Kept in the
 * component they closed a circular import. `HaltBanner` re-exports both.
 */

/**
 * Is this row an approval — something synchronously blocked on a yes/no?
 *
 * **Keyed on the OPTIONS, not on `command_text`.** The first version of this
 * asked `command_text !== null`, which is set by `ask_user_choice_inner` for
 * ToolBlocklist (action-gate) rows *alone*. A parked `request_approval` — the
 * push gate, `Allow \`git push\` to \`staging\`?` — carries no command and was
 * therefore classified as an ordinary question. Counted across the archive:
 * **10 of 31 approvals**, every one of them a push gate, shown to the user as
 * something they could answer whenever they got to it while a pre-push hook
 * blocked on it.
 *
 * The host's gates ask exactly `Approve`/`Reject`; an `ask_user_choice` question
 * carries free-form options. Since round 8 the backend also says so at insert
 * (`kind = "approval"`, `storage::is_gate_row`), so the kind is the primary
 * signal here and the exact-menu check is the fallback for rows parked before
 * that (`kind = "choice"` with the gate menu). Since round 12 only the host's
 * gates are stamped `approval` — the marker that latches and lifts the ring; an
 * agent's `request_approval` parks as `kind = "request"`, a tray item that
 * latches nothing (round 11 briefly stamped those `approval` too). Measured on
 * the live DB on
 * 2026-08-17, before the kind existed: 95 rows carried the exact menu, all of
 * them gates (78 with a command, the rest push gates), and 0 command-carrying
 * rows had any other menu — the fallback catches every legacy gate and
 * false-positives on nothing. Retire it once no such rows remain.
 */
export function isApproval(r: {
  kind?: string;
  options: readonly string[];
}): boolean {
  // The menu fallback is for the LEGACY shape only (round 12): a row with no
  // kind, or the pre-round-8 `choice` + gate menu. An agent's `request`
  // (round 12 — "request_approval is tray parkable, approval_gates are
  // session blockers") may carry the canonical Approve/Reject pair and is
  // still a tray item; testing the menu independently of kind dragged it into
  // the gate slot as a gate that blocked nothing — the user's issue #1
  // inverted.
  if (r.kind === "approval") return true;
  // An agent's close card (0081): a gate — Approve closes the session,
  // Reject keeps it open — rendered in the gate slot like any approval.
  if (r.kind === "close") return true;
  if (r.kind !== undefined && r.kind !== "choice") return false;
  return (
    r.options.length === 2 &&
    r.options[0] === "Approve" &&
    r.options[1] === "Reject"
  );
}

/**
 * Is this row a TRAY item — an ordinary question? (rc3 D35)
 *
 * The user: *"halt is not on tray anymore, its a declared state."* A halt is
 * the banner; an approval is the gate; only a question lives in the tray. The
 * session's tray surfaces — the list and the pill badge — count through this,
 * so neither can claim "one item on tray" over a tray with nothing in it.
 *
 * The cross-session NOTIFIERS (the dashboard card, the header bell) show more
 * since 2026-09-25 — gates and halts too, at the user's word ("gates also
 * don't show on notification bell") — but name each kind separately through
 * `needsYouBySession` (lib/attention.ts), which uses this for the questions.
 */
export function isTrayItem(r: {
  kind: string;
  options: readonly string[];
}): boolean {
  // `"halt"` is legacy DATA: rows a `mark_awaiting_user` parked before rc3
  // D35 moved the halt to the session slot. Nothing writes it any more (the
  // backend enum lost the variant in round 11), but the archive still holds
  // such rows and they are not tray items.
  return r.kind !== "halt" && !isApproval(r);
}
