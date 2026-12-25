import type { ReactNode } from "react";
import { useTauriQuery } from "../hooks/useInvoke";
import type { FindingView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { CheckIcon, WarnIcon } from "./icons";

/**
 * Inline header banner for the reviewer-sign-off gate — renders next to the
 * IPAV phase in the session header. The salience half of the gate (post-mortem
 * §5.2): the user sees unresolved findings at a glance.
 *
 *  - "⚠ N unresolved finding(s)" while blocking findings are OPEN (they must be
 *    fixed or rebutted before committing); bold + "(E re-raised)" when any are
 *    escalated (raise_count ≥ 2).
 *  - "Stopped gate 1a2b3c4d" while an open blocking finding has stopped the one
 *    card it names: that card is withdrawn, and commits go on.
 *  - "✓ M fixed — awaiting confirmation" once an escalated finding has been
 *    resolved but nobody has `approve_finding`'d it yet (the soft-confirm close
 *    loop).
 *
 * rc3 D10: it names findings, not participants. Who filed one and who has to
 * answer it is the roster's business, and the banner does not claim to know.
 *
 * Renders nothing when there's nothing to surface. Refetched live via the
 * `session:findings_changed` event (Providers GlobalEventSync → FINDINGS_KEYS).
 */
export function SessionFindingsBanner({
  sessionId,
  onOpen,
}: {
  sessionId: string;
  /** Makes the line a button that shows the findings themselves (Relay's
   *  session page); without it the line is text, as on the classic page. */
  onOpen?: () => void;
}) {
  const { data: findings } = useTauriQuery<FindingView[]>(
    "list_session_findings",
    { sessionId },
    { enabled: !!sessionId },
  );
  if (!findings || findings.length === 0) return null;

  const line = (className: string, title: string, children: ReactNode) =>
    onOpen ? (
      <button type="button" className={cn(className, "underline")} title={title} onClick={onOpen}>
        {children}
      </button>
    ) : (
      <span className={className} title={title}>
        {children}
      </span>
    );

  const openBlocking = findings.filter(
    (f) => f.status === "open" && f.severity === "blocking" && !f.stopped_gate,
  );
  if (openBlocking.length > 0) {
    const escalated = openBlocking.filter((f) => f.raise_count >= 2).length;
    return line(
      cn("text-secondary", escalated > 0 && "font-semibold"),
      escalated > 0
        ? `${escalated} re-raised and still undispositioned — needs your attention`
        : "Unresolved blocking findings — they must be fixed or rebutted before committing",
      <>
        <WarnIcon className="mr-1 inline-block size-3 align-middle" />
        {openBlocking.length} unresolved finding
        {openBlocking.length === 1 ? "" : "s"}
        {escalated > 0 ? ` (${escalated} re-raised)` : ""}
      </>,
    );
  }

  const stopped = findings.filter((f) => f.status === "open" && f.stopped_gate);
  if (stopped.length > 0) {
    return line(
      "text-on-surface-variant",
      "This does not stop commits. The same command stays refused until the finding is answered.",
      <>
        Stopped gate{stopped.length === 1 ? "" : "s"} {stopped.map((f) => f.stopped_gate?.slice(0, 8)).join(", ")}
      </>,
    );
  }

  // No open blocking left, but an escalated finding was resolved and still
  // awaits the reviewer's confirmation.
  const awaitingConfirm = findings.filter(
    (f) =>
      f.raise_count >= 2 &&
      !f.reviewer_approved &&
      f.status !== "open",
  );
  if (awaitingConfirm.length > 0) {
    return line(
      "text-secondary",
      "An escalated finding was resolved; awaiting confirmation (approve_finding)",
      <>
        <CheckIcon className="mr-1 inline-block size-3 align-middle" />
        {awaitingConfirm.length} fixed — awaiting confirmation
      </>,
    );
  }

  // WS3's visibility half (2026-08-27): open advisories, quiet but countable —
  // 92% of advisories (174/189 lifetime) died undispositioned with their
  // sessions before anything surfaced them. Low salience on purpose: they
  // block nothing; the count just stops them being invisible.
  const openAdvisories = findings.filter(
    (f) => f.status === "open" && f.severity === "advisory",
  );
  if (openAdvisories.length > 0) {
    return line(
      "text-on-surface-variant",
      "Open advisory findings — non-blocking; close_session lists them once before the session archives",
      <>
        {openAdvisories.length} advisor
        {openAdvisories.length === 1 ? "y" : "ies"} open
      </>,
    );
  }
  return null;
}
