import { useState } from "react";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import { CardNotes } from "./CardNotes";
import { CodeText } from "./CodeText";
import { OnlyYou } from "./OnlyYou";
import { useOnlyYou } from "../relay/onlyYou";
import { errorMessage } from "../hooks/useInvoke";
import { earlierReadWords } from "../lib/cardNotes";
import { cn } from "../lib/cn";
import { authorColorClass } from "./authorColor";
import { formatRelative, formatTimestamp, parseUtcMs } from "../lib/time";
import type { TrayRow } from "./HaltBanner";
import { fileArgsInCommand } from "./FileViewerDialog";
import { clampOverflows, useMeasuredClampOverflow } from "../hooks/useClampOverflow";
import { ClockIcon, PauseIcon, WarnIcon } from "./icons";

/** How many View-file buttons a card renders before summarising the rest. */
const VIEW_FILE_BUTTON_CAP = 3;

/**
 * **An approval is not a question, and it must not be parkable (rc3 D33).**
 *
 * Something is synchronously blocked on the answer — a git hook holding a push
 * open, a gated command that has not run. The tray treated it as one more card
 * in a list, so it sat below three answered questions with a Send button of its
 * own, and the user's report was the predictable one: they answered a row, the
 * session did not move, and a second row appeared under the first.
 *
 * So the gate takes the input slot. Three properties, each deliberate:
 *
 * 1. **It replaces the box rather than sitting near it.** There is nothing else
 *    to do in that slot while a command is blocked, and under D33 the box is
 *    locked anyway whenever participants are working.
 * 2. **It is answered on the spot** — Approve / Reject, one click, no Send.
 * 3. **Pause stays reachable.** Pause is the only interrupt in the product, and
 *    a gate is exactly when a user might want it. A modal you cannot escape is
 *    how a harness loses a user's trust.
 *
 * Approvals queue rather than stack: one at a time, oldest first, with a count.
 * A user approving `git push` needs to read that push, not five commands at
 * once.
 */
/** The host's gate menu — one-click Approve/Reject, and the only menu whose
 *  literal `Approve` runs a parked command. Anything else is an agent's
 *  `request_approval` carrying its own labels, rendered as-is. */
function isCanonicalMenu(options: readonly string[]): boolean {
  return (
    options.length === 0 ||
    (options.length === 2 && options[0] === "Approve" && options[1] === "Reject")
  );
}

export function ApprovalGate({
  rows,
  label,
  hues,
  onResolve,
  onCancel,
  onViewFile,
  isActing,
}: {
  /** Pending approvals, oldest first. Never empty — the caller decides to
   *  render this at all. */
  rows: readonly TrayRow[];
  /** Is this participant (by slug) mid-turn right now? A close card whose
   *  declarer is still acting on the recap's detail says so (feedback #87 c):
   *  the user once approved the close before the executor had finished, and
   *  an advisory finding archived undispositioned. A marker, not a hold —
   *  the Approve stays live. */
  isActing?: (agent: string) => boolean;
  /** slug → what to print for it (rc3 D10/D20). */
  label?: (agent: string) => string;
  /** Label → hue token (rc3 D20). Absent falls back to the label hash. */
  hues?: Record<string, string>;
  /** Resolve one approval. `confirmStale` re-sends a pick the backend held
   *  back because the request had aged. */
  onResolve: (
    choiceId: string,
    picked: string,
    confirmStale?: boolean,
  ) => Promise<{ kind: string; command?: string; asked_at?: string | null }>;
  /** Pause the session — the one interrupt, kept reachable from here. */
  onCancel?: () => Promise<void>;
  /**
   * Open the file a gated command names (`--body-file /tmp/x.md`, a `.md` or
   * image argument) in the full-screen viewer. The tray card had this since
   * the viewer shipped; the gate lost it when rc3 D33 moved approvals into the
   * input slot, and the user approved `gh issue comment … --body-file` bodies
   * they could not see (seven of them on 2026-08-17). Optional only so the
   * component renders in isolation; SessionView always wires it.
   */
  onViewFile?: (path: string) => void;
}) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [rejectReason, setRejectReason] = useState("");
  const [showDetails, setShowDetails] = useState(false);
  const [stale, setStale] = useState<{
    picked: string;
    command: string;
    askedAt: string | null;
  } | null>(null);

  const row = rows[0];
  const { own, refused } = useOnlyYou(row);
  if (!row) return null;
  const who = label?.(row.agent) ?? row.agent;
  const more = rows.length - 1;

  const resolve = async (picked: string, confirmStale = false) => {
    if (busy) return;
    setBusy(picked);
    setError(null);
    try {
      const res = await onResolve(row.choice_id, picked, confirmStale);
      // The backend refuses a blind approve on an aged request: the repo may
      // have moved under it, and running the command anyway is the one
      // irreversible mistake this surface can make.
      if (res.kind === "needs_stale_confirm") {
        setStale({
          picked,
          command: res.command ?? row.command_text ?? "",
          askedAt: res.asked_at ?? row.asked_at,
        });
      } else {
        setStale(null);
      }
    } catch (e) {
      // Answering IS the action here. A silent failure would leave the gate up
      // with no signal, and the user pressing Approve again.
      // `errorMessage` — a Tauri rejection is a plain `AppError` object, not an
      // `Error`, and `String(e)` rendered it as "[object Object]" (round 9).
      setError(errorMessage(e));
    } finally {
      setBusy(null);
    }
  };

  const urgent = row.urgent_reason ?? null;
  // A close card is not a gated command: Approve closes and archives the
  // session, and the typed text goes to the agent as its next instruction.
  // The wire strings stay "Approve"/"Reject" (the backend keys on them); only
  // what the user reads changes.
  const isClose = row.kind === "close";

  return (
    <div
      role="group"
      aria-label={isClose ? "Close session?" : "Approval required"}
      className={cn(
        "border-t bg-surface-container-low p-3",
        urgent ? "border-error/70" : "border-primary/40",
      )}
    >
      {/* Wraps: the label, the name, the status, Details and the queue count
          share one line on a wide pane and stack on a narrow one instead of
          pushing Details out of the box. */}
      <div className="flex min-w-0 flex-wrap items-baseline gap-x-2 gap-y-0.5">
        {/* The set's icons, not emoji: 🚨 and ⛔ rendered in the font's colour
            and clashed with everything around them (the visual pass). */}
        <span
          className={cn(
            "inline-flex items-center gap-1 font-label-caps text-label-caps",
            urgent ? "text-error" : "text-primary",
          )}
        >
          {urgent ? (
            <WarnIcon className="size-3" />
          ) : isClose ? null : (
            <PauseIcon className="size-3" />
          )}
          {urgent ? "URGENT APPROVAL" : isClose ? "CLOSE SESSION?" : "APPROVAL"}
        </span>
        <span className={cn("font-body-md text-body-md font-semibold", authorColorClass(who, hues))}>
          {who}
        </span>
        <span className="font-code-sm text-code-sm text-muted">
          {isClose ? "says the work is done — the session waits for your answer" : "is blocked until you answer"}
        </span>
        <Button
          variant="link"
          onClick={() => setShowDetails(true)}
          className="ml-auto font-code-sm text-code-sm"
          title="Everything about this gate — the full request, the exact command, who asked and when"
        >
          Details
        </Button>
        {more > 0 && (
          <span className="font-code-sm text-code-sm text-muted">
            1 of {rows.length} · {more} more after this
          </span>
        )}
      </div>

      {/* Feedback #52: the parking agent's reason — why this one must not
          wait. The same line rides the OS notification. */}
      {urgent && (
        <p
          data-testid="gate-urgent-reason"
          className="mt-1.5 rounded border border-error/50 bg-error-container/30 px-2 py-1 font-body-md text-body-md font-medium text-on-surface"
        >
          <WarnIcon className="mr-1 inline-block size-3.5 align-middle text-error" />
          {urgent}
        </p>
      )}
      <OnlyYou reason={row.user_only_reason} refused={refused} />
      <ClampedPrompt key={row.choice_id} text={gatePrompt(row)} />
      {/* Feedback #143: the reviewer's read as data, beside the prose note in
          the prompt. A row with no recorded provenance names the read of an
          earlier, identical gate (#256), or nothing: an unrecorded read is
          not an unreviewed card. */}
      {reviewLine(row) && (
        <p
          data-testid="gate-review"
          className="mt-1.5 font-code-sm text-code-sm text-on-surface-variant"
        >
          {reviewLine(row)}
        </p>
      )}
      <CardNotes notes={row.notes} />
      {row.kind === "close" && isActing?.(row.agent) && (
        <p
          data-testid="close-still-acting"
          className="mt-1.5 rounded border border-tertiary/50 bg-tertiary-container/30 px-2 py-1 font-code-sm text-code-sm text-on-surface"
        >
          <ClockIcon className="mr-1 inline-block size-3 align-middle text-tertiary" />
          {who} is still acting on the recap's detail — approving now may close the
          session before it finishes.
        </p>
      )}

      {/* The command verbatim. Never truncated — approving something you were
          shown half of is not approval. It scrolls VERTICALLY; the page does
          not, and neither does this.

          `overflow-auto` was a horizontal scroller on the one surface where a
          half-read line is the whole risk: a long command ran off the right edge
          and the user approved what they could see. The house rule (no
          horizontal scrolling, ever) is the pair `overflow-y-auto
          overflow-x-hidden` — a bare `overflow-y-auto` is not enough, since CSS
          computes an unspecified `overflow-x` to `auto` when the other axis is
          non-visible — plus wrapping, so the long line goes DOWN into a box that
          already scrolls. It breaks between the command's words (`CodeText`):
          `break-all` parted `!=` and `&&`. A piece longer than the box still
          breaks inside. */}
      {row.command_text && (
        <pre className="mt-1.5 max-h-32 overflow-y-auto overflow-x-hidden whitespace-pre-wrap break-words rounded border border-outline-variant bg-surface-container px-2 py-1.5 font-code-sm text-code-sm text-on-surface">
          <CodeText text={row.command_text} />
        </pre>
      )}
      <ViewFileButton command={row.command_text} onViewFile={onViewFile} />

      {stale ? (
        <div className="mt-2 rounded border border-error/50 bg-error-container/30 p-2">
          <p className="font-code-sm text-code-sm text-on-surface">
            Requested {stale.askedAt ? formatRelative(stale.askedAt) : "earlier"}
            . The repo may have moved since — confirm you still want this to run.
          </p>
          <div className="mt-2 flex gap-2">
            <Button
              type="button"
              variant="danger"
              disabled={!!busy}
              onClick={own(() => void resolve(stale.picked, true))}
            >
              Run it anyway
            </Button>
            <Button
              type="button"
              variant="secondary"
              disabled={!!busy}
              onClick={() => setStale(null)}
            >
              Cancel
            </Button>
          </div>
        </div>
      ) : (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          {isCanonicalMenu(row.options) ? (
            <>
              <Button
                type="button"
                variant="primary"
                disabled={!!busy}
                onClick={own(() => void resolve("Approve"))}
              >
                {isClose
                  ? busy === "Approve" ? "Closing…" : "Close session"
                  : busy === "Approve" ? "Approving…" : "Approve"}
              </Button>
              <Button
                type="button"
                variant="secondary"
                disabled={!!busy}
                onClick={own(() =>
                  void resolve(
                    // A typed reason rides the pick (1.0.0 Batch 8 T2): the
                    // backend fail-closes ANY non-menu pick as a rejection
                    // whose words the agent is told to honor — a bare
                    // "rejected (Reject)" once cost two extra round-trips of
                    // the agent asking why. Empty reason = the plain menu
                    // Reject, exactly as before.
                    rejectReason.trim()
                      ? `Reject — ${rejectReason.trim()}`
                      : "Reject",
                  ))
                }
              >
                {isClose
                  ? busy?.startsWith("Reject") ? "Keeping open…" : "Keep open"
                  : busy?.startsWith("Reject") ? "Rejecting…" : "Reject"}
              </Button>
              <input
                type="text"
                value={rejectReason}
                onChange={(e) => setRejectReason(e.target.value)}
                // Short enough for the half-width chat pane at the 1024 px
                // minimum (the longer form was cut off in B3v's shots 04/07);
                // what the text is sent with stays on hover.
                placeholder={isClose ? "next instruction (optional)" : "why? (optional — sent with Reject)"}
                title={isClose ? "Sent to the session with Keep open" : "Sent with Reject"}
                aria-label={isClose ? "Next instruction" : "Rejection reason"}
                disabled={!!busy}
                className="min-w-40 flex-1 rounded border border-outline-variant bg-surface-container-lowest px-2 py-1 font-code-sm text-code-sm text-on-surface placeholder:text-on-surface-variant"
              />
            </>
          ) : (
            // An agent's `request_approval` with its OWN labels (round 11):
            // the buttons ARE those labels, and the pick goes back verbatim.
            // Only the host's canonical menu above resolves with the literal
            // "Approve" that runs a parked command — a custom row carries no
            // command, so nothing executes on this path.
            row.options.map((option, i) => (
              <Button
                key={option}
                type="button"
                variant={i === 0 ? "primary" : "secondary"}
                disabled={!!busy}
                onClick={own(() => void resolve(option))}
              >
                {busy === option ? "Sending…" : option}
              </Button>
            ))
          )}
          {onCancel && (
            <Button
              type="button"
              variant="danger"
              className="ml-auto"
              disabled={!!busy}
              onClick={() => void onCancel()}
              title="Pause the agents — the one interrupt. The gate stays until you answer it."
            >
              Pause
            </Button>
          )}
        </div>
      )}

      {error && (
        <p role="alert" className="mt-1.5 font-code-sm text-code-sm text-error">
          {error}
        </p>
      )}
      {showDetails && (
        <GateDetailsDialog
          row={row}
          who={who}
          hues={hues}
          onClose={() => setShowDetails(false)}
          // One overlay at a time: the viewer opened BEHIND this dialog (both
          // `z-50`, the viewer earlier in the DOM) and one Escape closed both.
          onViewFile={
            onViewFile &&
            ((path) => {
              setShowDetails(false);
              onViewFile(path);
            })
          }
        />
      )}
    </div>
  );
}

/**
 * Everything about the gate, in one place (vision.md: "Full transparency.
 * Every bit of information the agents see is visible to the user").
 *
 * The gate card shows the prompt's FIRST line and a height-capped command;
 * a `gh pr create --body '…'` approval carries its whole PR body inside
 * that command, cramped into a 8-rem scroll box. The old gate surfaced such
 * payloads as clickable files (view `pr-body.md`); this is that affordance
 * rebuilt for the new gate: the full request text, the exact command with
 * room to read it, and every recorded field — who asked, when, kind, id,
 * options — so nothing about what's being approved is off screen.
 */
function GateDetailsDialog({
  row,
  who,
  hues,
  onClose,
  onViewFile,
}: {
  row: TrayRow;
  /** The requester as `ROLE · Model` (rc3 D10) — never the stored slug. */
  who: string;
  hues?: Record<string, string>;
  onClose: () => void;
  onViewFile?: (path: string) => void;
}) {
  // The one Dialog (S2f), mounted only while Details is open: Escape, the
  // scrim and the title row's Close dismiss it, and its body scrolls on its
  // own. No footer Close beside the title row's: two buttons of one name in
  // one dialog is one too many for a screen reader.
  return (
    <Dialog open onClose={onClose} title="Approval details" size="md">
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 font-code-sm text-code-sm">
        <dt className="text-on-surface-variant">Requested by</dt>
        <dd className={cn("font-semibold", authorColorClass(who, hues))}>
          {who}
        </dd>
        <dt className="text-on-surface-variant">Asked</dt>
        <dd className="text-on-surface">
          {formatRelative(row.asked_at)}{" "}
          <span className="text-on-surface-variant" title={row.asked_at}>
            ({formatTimestamp(row.asked_at)})
          </span>
        </dd>
        <dt className="text-on-surface-variant">Kind</dt>
        <dd className="text-on-surface">
          {row.command_text ? "gated command (Tool Gate)" : row.kind}
        </dd>
        <dt className="text-on-surface-variant">Options</dt>
        <dd className="text-on-surface">{row.options.join(" / ")}</dd>
        <dt className="text-on-surface-variant">Gate id</dt>
        <dd className="font-code-sm text-on-surface-variant">{row.choice_id}</dd>
      </dl>

      <p className="mt-3 font-label-caps text-label-caps text-on-surface-variant">
        Full request
      </p>
      <p className="mt-1 whitespace-pre-wrap rounded border border-outline-variant bg-surface-container-low px-2 py-1.5 font-body-md text-body-md text-on-surface">
        {row.prompt}
      </p>

      {row.command_text && (
        <>
          <p className="mt-3 font-label-caps text-label-caps text-on-surface-variant">
            Exact command — runs verbatim on Approve
          </p>
          {/* Same pair as the Dialog's own body, and this one matters more:
              it is the stale-gate confirm, where the user is being asked to
              re-approve a command against a repo that may have moved. */}
          <pre className="mt-1 overflow-y-auto overflow-x-hidden whitespace-pre-wrap break-words rounded border border-outline-variant bg-surface-container-low px-2 py-1.5 font-code-sm text-code-sm text-on-surface">
            <CodeText text={row.command_text ?? ""} />
          </pre>
          <ViewFileButton command={row.command_text} onViewFile={onViewFile} />
        </>
      )}
    </Dialog>
  );
}

/**
 * What to print above the buttons.
 *
 * An action-gate row's prompt is the question ("Run gated command in this
 * session's repo?"), the command in a fenced block, then the lines that say
 * WHY it was gated ("matched Tool-Gate keyword `rm -r` at col 42") and whether
 * this exact command was rejected before. The command gets its own `<pre>`
 * here, so repeating it would show it twice — but the lines after it are what
 * the user decides on at a glance, so they stay on the card face (feedback
 * #29: a destructive keyword inside a grep pattern reads as one only when the
 * match is shown). A push gate has no command and its prompt IS the question
 * ("Allow `git push` to `staging` …"), so that one is printed as written.
 */
function gatePrompt(row: TrayRow): string {
  // A push may carry a late rerun, but its question contains the full preview.
  if (!row.command_text || row.prompt.startsWith("Allow `git push`")) return row.prompt;
  const question =
    row.prompt.split("\n", 1)[0]?.trim() || "Run gated command in this session's repo?";
  const fenced = `\`${row.command_text}\``;
  const at = row.prompt.indexOf(fenced);
  const after = at >= 0 ? row.prompt.slice(at + fenced.length).trim() : "";
  return after ? `${question}\n${after}` : question;
}

/**
 * The reviewer's read as one line (feedback #143), from the row's structured
 * state — never parsed out of the prompt. `null` when there is nothing to
 * say: a row whose provenance is unrecorded (older than the column, or never
 * through the review queue) is not called unreviewed, and a question has no
 * read. The time is UTC `HH:MMZ`, the way every host timestamp reads.
 */
function reviewLine(row: TrayRow): string | null {
  switch (row.review_state) {
    case "reviewed": {
      const ms = row.reviewed_at ? parseUtcMs(row.reviewed_at) : NaN;
      const at = Number.isFinite(ms) ? ` · ${new Date(ms).toISOString().slice(11, 16)}Z` : "";
      // A read from before readers were recorded names nobody: today's
      // reviewer is not evidence of who read it (EYES be5a457e).
      return row.reviewed_by ? `Reviewed by ${row.reviewed_by}${at}` : `Reviewed${at} — reader not recorded`;
    }
    case "skipped":
      return "Review skipped — reached you without the reviewer's read (the request says why)";
    case "queued_for_review":
      return "Waiting for the reviewer's read";
    case "not_applicable":
      return row.command_text ? "No reviewer step (push gate) — it parks for you directly" : null;
    default:
      return earlierReadWords(row.earlier_read);
  }
}

/**
 * The request, clamped like the halt banner's recap: a close card's prompt IS
 * the recap (up to ~1,200 characters), and rendered whole it squeezed the chat
 * to nothing above the input box. Clamped, not truncated — the full text is in
 * the DOM and one click away, and expanded it scrolls inside its own capped
 * block so the buttons below stay reachable. Keyed by the row in the caller,
 * so a new card opens collapsed.
 */
function ClampedPrompt({ text }: { text: string }) {
  const [expanded, setExpanded] = useState(false);
  const [ref, measuredOverflow] = useMeasuredClampOverflow<HTMLParagraphElement>(text, expanded);
  return (
    <>
      <p
        ref={ref}
        className={cn(
          "mt-1.5 whitespace-pre-wrap break-words font-body-md text-body-md text-on-surface",
          !expanded && "line-clamp-4",
          expanded && "max-h-[40vh] overflow-y-auto overflow-x-hidden",
        )}
      >
        {text}
      </p>
      {(clampOverflows(text, 4) || measuredOverflow) && (
        <Button
          variant="link"
          onClick={() => setExpanded((v) => !v)}
          className="mt-0.5 font-code-sm text-code-sm"
        >
          {expanded ? "show less" : "show the full request"}
        </Button>
      )}
    </>
  );
}

/**
 * "View <file>" for a gated command that names one. A gate that shows only a
 * PATH is a body approved unseen — the exact gap the tray card closed and the
 * D33 gate reopened. Renders nothing when the command names no file or no
 * viewer is wired.
 */
function ViewFileButton({
  command,
  onViewFile,
}: {
  command: string | null | undefined;
  onViewFile?: (path: string) => void;
}) {
  if (!command || !onViewFile) return null;
  const files = fileArgsInCommand(command);
  if (files.length === 0) return null;
  // Cap the buttons, but say what was dropped — a fourth file silently
  // missing is the incident this surface exists to prevent.
  const shown = files.slice(0, VIEW_FILE_BUTTON_CAP);
  const dropped = files.length - shown.length;
  return (
    <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
      {shown.map((file) => (
        <Button
          key={file}
          size="sm"
          variant="ghost"
          onClick={() => onViewFile(file)}
        >
          View {file.split("/").pop()}
        </Button>
      ))}
      {dropped > 0 && (
        <span className="font-code-sm text-code-sm text-muted">
          +{dropped} more file{dropped > 1 ? "s" : ""} in the command
        </span>
      )}
    </div>
  );
}
