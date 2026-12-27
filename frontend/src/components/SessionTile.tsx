import { memo } from "react";
import { useClassicNavigate } from "./ClassicLink";
import { cn } from "../lib/cn";
import { RelativeTime } from "./RelativeTime";
import {
  ATTENTION_IDLE_LABEL,
  ATTENTION_IDLE_TOOLTIP,
  ATTENTION_IDLE_UNFLAGGED,
  needsYou,
  needsYouParts,
  type NeedsYou,
} from "../lib/attention";
import { stationLine, wakesWords } from "../relay/stations";
import { wakingWords } from "../lib/standing";
import { parseUtcMs } from "../lib/time";
import type { OpenSessionHalt, SessionInfo } from "../lib/bindings";
import { haltAuthor } from "../lib/heldBy";
import { SessionPhaseChip, phaseTintClasses } from "./SessionPhaseChip";
import { useHealthStore, worstHealth } from "../stores/health";
import { HealthDot } from "./HealthDot";
import { authorColorClass } from "./authorColor";
import { WarnIcon } from "./icons";
import { authorLabel } from "../lib/participants";
import { plainLine } from "../lib/plainLine";
import { Chip } from "./ui/Chip";

interface SessionTileProps {
  session: SessionInfo;
  halt?: OpenSessionHalt | undefined;
  watchWake?: string | undefined;
  /** What this session is waiting on the user for, by kind — questions,
   *  approval gates, a halt (the user, 2026-09-25). The tile only INDICATES;
   *  the user answers inside the session. */
  needs?: NeedsYou;
  /** Inside Relay: what the session does while nothing waits on the user, in
   *  words ("working", "paused", "at rest", "halted · its Driver's move") —
   *  shown muted. Never set in the classic UI. */
  quiet?: string | null;
  /** Current IPAV phase (lowercase) from `get_session_phase`. Null when unknown. */
  phase?: string | null;
  /** Participant key → `ROLE · Model`, from the session's roster (rc3 D10).
   *  Empty is safe, but it is not free: an author with no row reads as
   *  "Unknown participant", so the roster is what makes the tag informative. */
  authorLabels?: Record<string, string>;
  /** Label → hue token, from the same roster (rc3 D20 — a user-picked
   *  participant colour). Absent falls back to the label hash. */
  authorHues?: Record<string, string>;
}

const NO_LABELS: Record<string, string> = {};

function SessionTileImpl({
  session,
  needs,
  quiet = null,
  halt,
  watchWake,
  phase = null,
  authorLabels = NO_LABELS,
  authorHues,
}: SessionTileProps) {
  const navigate = useClassicNavigate();
  const closed = session.closed_at !== null;
  const needsInput = needsYou(needs);
  // Feedback #52: an URGENT gate is the one state that paints the whole tile
  // red — the user has to find it from across the dashboard.
  const urgent = (needs?.urgent ?? 0) > 0;
  const tint = phaseTintClasses(phase, closed);
  // B2: session-level health dot (problem-only on the tile). Worst of the
  // session's agents.
  const health = useHealthStore((s) => s.bySession[session.id]);
  // Idle-unflagged watchdog: the session sat idle past grace with no question
  // or halt parked — it probably needs direction.
  const attention = useHealthStore((s) => s.attentionBySession[session.id]);
  // The hosted tile can omit a Driver's halt from needs. Compare against
  // the original record, independently of whose move it is.
  const messageAt = parseUtcMs(session.last_message_at ?? "");
  const haltAt = parseUtcMs(halt?.declared_at ?? "");
  const latest = halt && Number.isFinite(haltAt) && (!Number.isFinite(messageAt) || haltAt >= messageAt)
    ? halt : null;
  const at = latest?.declared_at ?? session.last_message_at;
  const now = Date.now();
  const waits = needs?.wakeWaits || quiet === "paused" || !!needs?.approvals;
  const quickview = latest
    ? stationLine(latest, false, null, now, 0, waits, watchWake).line
    : plainLine(session.last_message ?? "");
  // …and who wrote it, as `ROLE · Model` (rc3 D10), tinted with the roster
  // hues the Dashboard threads in (round 8) — so a user-picked participant
  // colour (D20) reads the same on this byline as inside the session view.
  const quickviewAuthor = authorLabel(session.last_author, authorLabels);

  const open = () => navigate(`/sessions/${session.id}`);
  const onTileKey = (e: React.KeyboardEvent) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      open();
    }
  };

  return (
    <div
      role="link"
      tabIndex={0}
      aria-label={session.title}
      onClick={open}
      onKeyDown={onTileKey}
      data-urgent={urgent ? "true" : undefined}
      className={cn(
        "group relative flex cursor-pointer flex-col overflow-hidden rounded-lg border bg-surface",
        "transition-colors duration-150",
        urgent
          ? "border-error hover:border-error"
          : needsInput
            ? "border-primary/60 hover:border-primary"
            : cn("border-outline-variant", tint?.hoverRing),
      )}
    >
      {/* Slot 1: top accent bar */}
      <div
        className={cn(
          "absolute left-0 right-0 top-0 h-1 transition-opacity",
          urgent
            ? "bg-error opacity-100"
            : needsInput
              ? "bg-primary opacity-100"
              : tint
                ? cn(tint.bar, "opacity-0 group-hover:opacity-100")
                : "opacity-0",
        )}
        aria-hidden
      />

      <div className={cn("flex-1 p-4", needsInput && "pb-3")}>
        {/* Slots 2-4: header row */}
        <div className="flex items-start justify-between gap-2">
          {/* Wraps at three columns: id + phase + NEEDS DIRECTION + SOLO run
              past ~330 px, and the tile is overflow-hidden. */}
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            {/* Whole, as typed: a controller names its sessions, and two of
                them can share the first eight characters. */}
            <code className="break-all font-code-sm text-code-sm text-muted">{session.id}</code>
            <SessionPhaseChip phase={phase} closed={closed} />
            {!closed && (
              <HealthDot
                health={worstHealth(health)}
                name="An agent"
                hideWhenHealthy
              />
            )}
            {!closed && attention === ATTENTION_IDLE_UNFLAGGED && (
              <Chip tone="warning" title={ATTENTION_IDLE_TOOLTIP}>
                {ATTENTION_IDLE_LABEL}
              </Chip>
            )}
            {!session.multi_participant && (
              <Chip tone="primary" title="One participant — this session runs a single agent">
                SOLO
              </Chip>
            )}
          </div>
          <RelativeTime
            opened
            iso={session.created_at}
            className="shrink-0 font-code-sm text-code-sm text-on-surface-variant"
          />
        </div>

        {/* Slot 5: title */}
        <h3 className="mt-2 font-headline-md text-headline-md text-on-surface line-clamp-2">
          {session.title}
        </h3>

        {/* Slot 6: description (synthesized) */}
        <p className="mt-1 line-clamp-2 font-code-sm text-code-sm text-muted">
          {describe(session)}
        </p>

        {/* Slot 7: what the session is waiting on the user for, one phrase
            per kind — questions, approval gates, a halt (the user, 2026-09-25:
            gates and halts showed nowhere on the dashboard). The tile only
            INDICATES; the user answers inside the session. */}
        {needsInput && needs && (
          // No [brackets] and no truncation (the visual pass, S5): the phrase
          // is WHAT the session waits on, so a narrow tile wraps it rather
          // than cutting "approval waiting · halted — your move" short.
          <div
            className="mt-3 inline-flex max-w-full items-start gap-1.5 rounded border border-error/30 bg-error-container/20 px-2 py-1 font-label-caps text-label-caps text-error"
            title={
              needs.halt
                ? `Halted by ${haltAuthor(needs.halt.declaredBy)}: ${needs.halt.reason}`
                : "Open the session to respond"
            }
            data-testid="needs-you"
          >
            <WarnIcon className="mt-px size-3.5 shrink-0" />
            <span className="min-w-0 break-words">Needs you · {needsYouParts(needs).join(" · ")}</span>
          </div>
        )}
        {/* A temporary halt still ahead of its wake time waits on something
            external, not on the user — shown muted, never as "needs you". */}
        {!latest && (needs?.wakesAt || watchWake) && (
          <div
            className="mt-3 inline-flex items-center rounded border border-outline-variant px-2 py-1 font-label-caps text-label-caps text-on-surface-variant"
            data-testid="wakes-at"
          >
            {needs?.wakesAt ? wakingWords(needs.wakesAt, now, waits) : wakesWords(watchWake!, now)}
          </div>
        )}
        {!needsInput && quiet && (
          <div
            className="mt-3 inline-flex items-center rounded border border-outline-variant px-2 py-1 font-label-caps text-label-caps text-on-surface-variant"
            data-testid="quiet-halt"
          >
            {quiet}
          </div>
        )}
        {/* Its Driver keeps it at rest, and can act: not the user's move. */}
        {!needsInput && needs?.held && (
          <div
            className="mt-3 inline-flex items-center rounded border border-outline-variant px-2 py-1 font-label-caps text-label-caps text-on-surface-variant"
            title={needs.held.reason}
            data-testid="held-at-rest"
          >
            held at rest by its Driver
          </div>
        )}
      </div>

      {/* Quickview dates the line separately from the opening age. */}
      <div className="border-t border-outline-variant/30 px-4 py-2">
        <div className="font-label-caps text-label-caps text-on-surface-variant">
          Quickview{quickview && at && <> · <RelativeTime iso={at} /></>}
        </div>
        {quickview ? (
          // Two lines: beside a long byline one line held a word or two.
          <div className="line-clamp-2 break-words font-code-sm text-code-sm text-on-surface">
            {!latest && <span
              className={cn(
                "mr-1.5 font-semibold",
                authorColorClass(quickviewAuthor, authorHues),
              )}
            >
              {quickviewAuthor}
            </span>}
            {quickview}
          </div>
        ) : (
          <div className="truncate font-code-sm text-code-sm italic text-on-surface-variant">
            {quickviewFor(phase, closed)}
          </div>
        )}
      </div>
    </div>
  );
}

// Memoized: the dashboard re-renders the whole tile grid on store/query churn;
// a tile only needs to re-render when its own props (session/needs/phase)
// change.
export const SessionTile = memo(SessionTileImpl);


// The age sits in the header row (once); this line is the repo.
function describe(session: SessionInfo): string {
  if (session.working_repo_path) {
    const basename =
      session.working_repo_path.split("/").filter(Boolean).pop() ?? "repo";
    const worktree = session.base_repo_path ? " · worktree" : "";
    return `${basename}${worktree}`;
  }
  return "no repo";
}

function quickviewFor(phase: string | null, closed: boolean): string {
  if (closed) return "Session closed";
  if (phase) {
    return `${phase.charAt(0).toUpperCase()}${phase.slice(1)} phase — open to view activity`;
  }
  return "Open session to view activity log";
}

