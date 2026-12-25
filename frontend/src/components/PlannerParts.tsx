import type { ReactNode } from "react";
import { cn } from "../lib/cn";
import type { RunView } from "../lib/bindings";
import { modelWords, sightWords, type Note, type Outcome, type Tone } from "../lib/nativeTasks";
import { RelativeTime } from "./RelativeTime";
import { Button } from "./ui/Button";
import { Chip, chipTone } from "./ui/Chip";

// Small pieces the planner's screens share. They hold no rule: every word
// they show is made by `lib/nativeTasks.ts`, or is the backend's own.

/** A tone's text colour, for a line that is not a chip. */
const NOTE_TEXT: Record<Tone, string> = {
  neutral: "text-on-surface-variant",
  primary: "text-primary",
  secondary: "text-secondary",
  tertiary: "text-tertiary",
  success: "text-success",
  warning: "text-warning",
  error: "text-error",
};

/**
 * What a command answered with: its headline, its one fixed word when it has
 * one, and its own words, each line as it is (Claude Code's refusals come
 * with line breaks, which are kept). It stays until it is dismissed or the
 * next answer takes its place.
 */
export function OutcomeStrip({
  outcome,
  onDismiss,
  children,
}: {
  outcome: Outcome;
  onDismiss?: () => void;
  /** What can be done about it, when something can. */
  children?: ReactNode;
}) {
  return (
    <div
      role={outcome.tone === "error" ? "alert" : "status"}
      className={cn("rounded border px-3 py-2", chipTone(outcome.tone))}
      data-testid="planner-outcome"
    >
      <div className="flex flex-wrap items-baseline gap-2">
        <span className="font-body-md text-body-md font-semibold">{outcome.headline}</span>
        {outcome.code && (
          <code className="rounded bg-surface-container-high px-1 py-0.5 font-code-sm text-code-sm text-on-surface">
            {outcome.code}
          </code>
        )}
        {onDismiss && (
          <Button variant="link" tone="inherit" className="ml-auto font-code-sm text-code-sm" onClick={onDismiss}>
            dismiss
          </Button>
        )}
      </div>
      {outcome.lines.map((line, i) => (
        <p key={i} className="mt-1 whitespace-pre-wrap break-words font-body-md text-body-md text-on-surface">
          {line}
        </p>
      ))}
      {children && <div className="mt-2 flex flex-wrap items-center gap-2">{children}</div>}
    </div>
  );
}

/** Lines about a task, each as loud as it is. */
export function NoteLines({ notes, className }: { notes: Note[]; className?: string }) {
  if (notes.length === 0) return null;
  return (
    <ul className={cn("space-y-0.5", className)}>
      {notes.map((note, i) => (
        <li key={i} className={cn("break-words font-code-sm text-code-sm", NOTE_TEXT[note.tone])}>
          {note.text}
        </li>
      ))}
    </ul>
  );
}

/** What a run holds of its start's request beside what its session reported running on, in one
 *  muted line with the time of the reply that said so; nothing when the run holds neither. */
export function RunModel({
  run,
  className,
}: {
  run: Pick<RunView, "id" | "model_label" | "model_asked" | "effort_asked" | "model_seen" | "effort_seen" | "model_seen_at" | "ended_at"> &
    Partial<Pick<RunView, "codex">>;
  className?: string;
}) {
  const words = modelWords(run);
  if (words === null) return null;
  return (
    <p data-testid={`run-model-${run.id}`} className={cn("break-words font-code-sm text-code-sm text-muted", className)}>
      {words.requested && `Requested: ${words.requested} · `}
      Reported: {words.reported}
      {words.at && (
        <>
          {" ("}
          <RelativeTime iso={words.at} fallback="at a time that cannot be read" />
          {")"}
        </>
      )}
    </p>
  );
}

/** What the run's session is seen doing now, as a chip; the detail (what is missing, when it is
 *  not known) rides the tooltip. */
export function SightChip({ run }: { run: Pick<RunView, "session" | "sight" | "waiting_for" | "unknown_because" | "refused"> }) {
  const sight = sightWords(run);
  return (
    <Chip tone={sight.tone} title={sight.detail ?? undefined} className="cursor-default">
      {sight.label}
    </Chip>
  );
}
