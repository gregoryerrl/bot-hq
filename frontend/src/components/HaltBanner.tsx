import { useEffect, useState, type ReactNode } from "react";
import { clampOverflows, useMeasuredClampOverflow } from "../hooks/useClampOverflow";
import type { CardNote, EarlierRead, HaltDriver } from "../lib/bindings";
import { cn } from "../lib/cn";
import { haltAuthor, heldBy } from "../lib/heldBy";
import type { HaltStanding } from "../lib/standing";
import { parseUtcMs } from "../lib/time";
import { isApproval, isTrayItem } from "../lib/trayKinds";
import { authorColorClass } from "./authorColor";
import { CodeText } from "./CodeText";
import { PauseIcon } from "./icons";
import { Button } from "./ui/Button";

export { isApproval, isTrayItem };

/** One pending tray row, as `list_session_tray` returns it. */
export type TrayRow = {
  id: number;
  choice_id: string;
  agent: string;
  kind: string;
  prompt: string;
  options: string[];
  status: string;
  /** The user's answer on an answered row (`Approve`, or their words); absent
   *  on the fixtures that never answer. Read by the gate chips (feedback #61). */
  picked_option?: string | null;
  asked_at: string;
  /** The gated command awaiting approval; null for an ordinary question. This
   *  is the discriminator between "somebody is blocked on this RIGHT NOW" and
   *  "a question is waiting whenever you get to it". */
  command_text: string | null;
  /** Why the parking agent marked a gate URGENT (feedback #52); absent or
   *  null on an ordinary row. The card shows it in red. */
  urgent_reason?: string | null;
  /** Why only the user in person may answer this card; absent or null on one a
   *  Driver may answer too. */
  user_only_reason?: string | null;
  /** The run window (feedback #66a) and whether the approved command still
   *  waits for it to open — the scheduled strip shows those with a Cancel. */
  run_not_before?: string | null;
  run_not_after?: string | null;
  scheduled?: boolean;
  /** The gate it waits behind in its working folder, by the start of its id. */
  waits_behind?: string | null;
  /** How an approved gate's run ended (feedback #104): the exit code once it
   *  ran, or why the run was refused; both absent until then. */
  exit_code?: number | null;
  run_refusal?: string | null;
  /** The reviewer's read as data (feedback #143): `reviewed` (with who and
   *  when), `skipped`, `queued_for_review`, `not_applicable` (a push gate has
   *  no reviewer step; questions are not reviewed) or `unrecorded` — a row
   *  with no structured provenance, which the card does not call unreviewed. */
  review_state?: string;
  reviewed_by?: string | null;
  reviewed_at?: string | null;
  /** On an open gate with no read of its own: the read an earlier, identical
   *  gate had (feedback #256). `changed`: what it publishes changed since. */
  earlier_read?: EarlierRead | null;
  /** What Drivers would pick on the open card, for the user to read. */
  notes?: CardNote[];
};

/**
 * The clamp and its toggle live in `hooks/useClampOverflow` (the gate's close
 * card shows the same recap and clamps it the same way).
 */
export const recapOverflows = clampOverflows;

/**
 * **Why the session has stopped, above the box where you answer it.**
 *
 * A halt is the session saying it needs the user. Until now it said so in the
 * tray — a list you switch to, alongside every question ever asked and answered
 * — while the input box sat empty with no explanation. The whole arc that
 * produced this banner was the user asking "why is it stopped?" and the answer
 * requiring six queries across two tables and a log.
 *
 * Three properties, and each one is a bug this replaces:
 *
 * 1. **One slot.** Halts used to accumulate: answering a tray card released the
 *    ring but left its row pending (rc3 D28), so the bell stayed lit, the user
 *    answered again, and the agent parked another. Measured across the archive:
 *    52 occasions where a second row opened while the first was unanswered, the
 *    worst one row sitting under six more for 53 minutes. D28 fixed the cause;
 *    this makes a recurrence visible immediately, because a stale halt would be
 *    a sentence contradicting a session you can watch working.
 *
 * 2. **It says what it is waiting FOR.** The agent knows, at the moment it
 *    stops. That knowledge used to go nowhere the user would look.
 *
 * 3. **It is adjacent to the answer.** The user's own case: a halt asking for
 *    the output of `php tinker …`, and the paste that satisfies it typed one
 *    line below. Read and answer without switching context.
 *
 * The tray keeps structured picks — a multiple-choice question is a click, not
 * a sentence. The rule is: this banner is the session's STATE, always present
 * while halted; a tray choice is an optional pick attached to it.
 */

/** The session's declared halt — SESSION state, never a tray row (rc3 D35).
 *  One slot by construction: the schema holds exactly one, so "there can never
 *  be 2 halts" stopped being a display rule and became a fact. */
export type SessionHalt = {
  declared_by: string;
  reason: string;
  declared_at: string;
  /** A TEMPORARY halt's wake instant (RFC3339-Z; round 12). When set, the
   *  banner counts down to it and the session wakes the declarer at zero —
   *  the user's own words: "TEMPORARY HALT 00:03:57". Null/absent = an
   *  ordinary halt, until the user's next message. */
  wake_at?: string | null;
  /** The ring stopped by itself and nobody asked anything. */
  at_rest?: boolean;
  /** The Driver that holds or directs the session, when one does. */
  driver?: HaltDriver | null;
};

/** What the header says of a halt with no countdown. */
function haltHeader(
  { driver, at_rest }: Pick<SessionHalt, "driver" | "at_rest">,
  standing: HaltStanding | undefined,
): [title: string, words: string] {
  const stuck = driver?.cannot_be_woken ? `its Driver cannot be woken: ${driver.cannot_be_woken}` : null;
  if (driver?.held) return ["HELD AT REST", stuck ?? "by its Driver"];
  // The classic page, which passes no standing, has the one word.
  const title = at_rest && standing !== undefined ? "AT REST" : "HALT";
  if (standing === "driver") return [title, "its Driver's move"];
  if (standing === "resting") return ["AT REST", "nothing is asked of you"];
  return [title, stuck ? `the session is waiting on you — ${stuck}` : "the session is waiting on you"];
}

/** What an answer would do: the banner's last line, which must not ask for one
 *  under a header that says nothing waits on the user. */
function haltFoot(
  halt: SessionHalt,
  standing: HaltStanding | undefined,
  approval: boolean,
  hasQuestion: boolean,
): string {
  // An approval has TAKEN the input box (rc3 D33), so "answer here" would
  // point at a textarea that is not on screen. Both can be pending at once:
  // one participant can park an approval while another halts.
  if (approval) return "Answer the approval below first — something is blocked on it.";
  if (heldBy(halt.declared_by))
    return "Your message releases it and resumes the session. An answer in the tray is recorded and leaves it at rest.";
  if (!halt.wake_at && standing === "driver")
    return "Its Driver goes on with it. A message or an answer from you resumes it too.";
  if (!halt.wake_at && standing === "resting") return "A message from you starts it again.";
  if (hasQuestion) return "Answering — here or in the tray — clears this and resumes the session.";
  return halt.wake_at
    ? "It wakes by itself. A message from you resumes it sooner."
    : "A message from you clears this and resumes the session.";
}

/** A recap with its `inline code` drawn as code; the marks are dropped. */
function withInlineCode(text: string): ReactNode[] {
  return text.split(/`([^`\n]+)`/).map((part, i) =>
    i % 2 === 1 ? (
      <code key={i} className="font-code-sm text-code-sm">
        <CodeText text={part} />
      </code>
    ) : (
      part
    ),
  );
}

/** `mm:ss` (or `h:mm:ss` past an hour) until `wakeAtMs`, floored at zero. */
export function countdownLabel(wakeAtMs: number, nowMs: number): string {
  const total = Math.max(0, Math.floor((wakeAtMs - nowMs) / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const mm = String(m).padStart(2, "0");
  const ss = String(s).padStart(2, "0");
  return h > 0 ? `${h}:${mm}:${ss}` : `${mm}:${ss}`;
}

/** A one-second tick while a temporary halt is on screen, so the countdown
 *  moves without a store. Returns the current time in ms; `null` when there is
 *  nothing to count down to (no interval runs). */
function useCountdown(wakeAt: string | null | undefined): number | null {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!wakeAt) return;
    setNow(Date.now());
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [wakeAt]);
  return wakeAt ? now : null;
}

export function HaltBanner({
  halt,
  rows,
  label,
  hues,
  onOpenTray,
  standing,
}: {
  /** The session's halt slot, from `get_session_halt`. Null = not halted. */
  halt?: SessionHalt | null;
  /** Relay: whose move the halt is (`lib/standing.ts`) — a participant's halt
   *  in a session a Driver directs is that Driver's, and a Driver at rest asks
   *  nothing; the last line then agrees, and the recap's inline code is drawn.
   *  The classic page passes none and leaves every halt the user's. */
  standing?: HaltStanding;
  /** Every tray row for this session, for the questions pointer and resume instructions.
   *  Halts are not rows (rc3 D35); approvals belong to the gate. */
  rows: readonly TrayRow[];
  /** slug → what to print for it (rc3 D10/D20), so the banner names a
   *  participant exactly as the chat byline does. */
  label?: (agent: string) => string;
  /** Label → hue token (rc3 D20). Absent falls back to the label hash. */
  hues?: Record<string, string>;
  /** Jump to the tray, when a pick is waiting there too. */
  onOpenTray?: () => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const wakeAt = halt && typeof halt.reason === "string" ? (halt.wake_at ?? null) : null;
  const now = useCountdown(wakeAt);
  const reasonText = halt && typeof halt.reason === "string" ? halt.reason : "";
  const [reasonRef, measuredOverflow] = useMeasuredClampOverflow<HTMLSpanElement>(reasonText, expanded);
  // A NEW recap opens collapsed (EYES B3): nothing else resets `expanded`, so
  // a halt declared after the user expanded the previous one rendered
  // pre-expanded — and, since the measurement pauses while expanded, carried
  // the OLD recap's frozen toggle. One slot, fresh reading posture per halt.
  useEffect(() => {
    setExpanded(false);
  }, [reasonText]);
  const wakeAtMs = wakeAt ? parseUtcMs(wakeAt) : null;
  const pending = rows.filter((r) => r.status === "pending");
  const approvals = pending.filter(isApproval);
  const choices = pending.filter(isTrayItem);
  const hasQuestion = choices.length > 0;

  // **HALT is a claim about the SESSION, not about the tray** (rc3 D32).
  //
  // The first version of this banner said HALT whenever any row was pending —
  // so parking a question printed "HALT" over a session that was still working,
  // and the status line underneath correctly said two participants were mid-turn.
  // The user: "parking a question in tray toggles the halt (it should not), its
  // asynchronous."
  //
  // They are right, and it is the semantics rather than the wording:
  // `ask_user_choice` is non-blocking BY DESIGN — the agent parks a question and
  // carries on. Only `halt` / `mark_awaiting_user` is a participant saying it has
  // stopped. So a halt row is a halt; everything else is something waiting for
  // you while the session runs.
  // Normalized, not trusted: a malformed slot (or a test mock's generic []
  // fallback) must read as "not halted" rather than crash the banner.
  const activeHalt = halt && typeof halt.reason === "string" ? halt : null;
  const halted = !!activeHalt;
  // rc3 D35: an approval owns the INPUT SLOT (the gate replaces the box and
  // the session halts on it) — a banner narrating it on top would be the
  // second surface for one fact. With no halt and no questions, render
  // nothing: a banner that is always present stops being read.
  if (!halted && !hasQuestion) return null;

  // Questions only: ONE line (user, reviewing s-761704e8: "shorten the
  // message on top of the input box, a one line 'You have questions in the
  // tray' will do"). And their clarification, verbatim: "Questions in the
  // tray is not equal to Waiting for you. Tray is asynchronous. HALT =
  // waiting for you." — so nothing here may say "waiting": the tray line is
  // an FYI, not a demand, and only the HALT path below wears that language.
  if (!halted) {
    return (
      <div
        role="status"
        aria-label="Questions in the tray"
        className="border-b border-outline-variant bg-surface-container-low px-3 py-1.5"
      >
        <Button variant="link" onClick={onOpenTray} className="font-code-sm text-code-sm">
          {`◆ ${choices.length} question${choices.length > 1 ? "s" : ""} in the tray — the session keeps working →`}
        </Button>
      </div>
    );
  }

  // From here down the session is HALTED — the one state that genuinely
  // waits on the user, and the only surface allowed to say so. A hold waits
  // on the Driver that set it instead, and says that.
  const [title, words] = haltHeader(activeHalt, standing);
  const author = haltAuthor(activeHalt.declared_by, label);
  return (
    <div
      role="status"
      aria-label="Session halted"
      className="border-b border-outline-variant bg-surface-container-low px-3 py-2"
    >
      <div className="flex items-baseline gap-2">
        {wakeAtMs !== null && now !== null ? (
          <>
            {/* Round 12 — the user's words: "TEMPORARY HALT 00:03:57". The
                session ends this halt itself: at zero the declarer is dealt a
                turn. The user may still answer and cut it short. */}
            <span
              className="font-label-caps text-label-caps text-primary"
              data-testid="temporary-halt"
            >
              <PauseIcon className="mr-1 inline-block size-3 align-middle" />
              TEMPORARY HALT
            </span>
            <span className="font-code-sm text-code-sm text-muted">
              {wakeAtMs - now > 0
                ? `wakes in ${countdownLabel(wakeAtMs, now)} — the session resumes on its own${hasQuestion ? "; answer to cut it short" : ""}`
                : "waking…"}
            </span>
          </>
        ) : (
          <>
            <span className="font-label-caps text-label-caps text-primary">
              <PauseIcon className="mr-1 inline-block size-3 align-middle" />
              {title}
            </span>
            {/* rc3 D35 made "waiting on you" literal: a declared halt stops the
                ring where it stands — nobody keeps working under this header. */}
            <span className="font-code-sm text-code-sm text-muted">{words}</span>
          </>
        )}
      </div>
      {/* ONE halt line, because the session holds exactly one halt slot (rc3
          D35) — a later declaration replaces the earlier, so the freshest recap
          is always the one on screen. */}
      {activeHalt && (
        <div className="mt-1 font-body-md text-body-md text-on-surface">
          <span className={cn("font-semibold", authorColorClass(author, hues))}>{author}</span>
          <span className="text-on-surface-variant"> — </span>
          {/* Clamped, not truncated: the full text is in the DOM and one click
              away. A recap the user cannot finish reading is the same failure
              the banner was built to fix. EXPANDED, the reason scrolls inside
              its own capped block (issues.md 2026-08-24): rendered whole it
              collapsed ChatPane to zero and pushed the composer — and the
              "show less" toggle itself — off a region with no scroll. The
              toggle lives OUTSIDE the scroller, so it is reachable at any
              recap length. overflow-x-hidden rides along per the
              no-horizontal-scroll mandate. */}
          <span
            ref={reasonRef}
            className={cn(
              // `halt-recap`: Relay's page bounds it lower still (relay.css).
              "halt-recap whitespace-pre-wrap break-words",
              !expanded && "line-clamp-3",
              expanded && "block max-h-[45vh] overflow-y-auto overflow-x-hidden",
            )}
          >
            {standing === undefined ? activeHalt.reason : withInlineCode(activeHalt.reason)}
          </span>
          {(recapOverflows(activeHalt.reason) || measuredOverflow) && (
            <Button
              variant="link"
              onClick={() => setExpanded((v) => !v)}
              className="mt-0.5 font-code-sm text-code-sm"
            >
              {expanded ? "show less" : "show the full recap"}
            </Button>
          )}
        </div>
      )}
      {hasQuestion && (
        <Button variant="link" onClick={onOpenTray} className="mt-1 font-code-sm text-code-sm">
          {`${choices.length} question${choices.length > 1 ? "s" : ""} in the tray →`}
        </Button>
      )}
      <p className="mt-1 font-code-sm text-code-sm text-muted">
        {haltFoot(activeHalt, standing, approvals.length > 0, hasQuestion)}
      </p>
    </div>
  );
}
