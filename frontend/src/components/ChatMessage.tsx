import { memo } from "react";
import { InlineCode, Markdown } from "./Markdown";
import { authorColorClass } from "./authorColor";
import { cn } from "../lib/cn";
import { RelativeTime } from "./RelativeTime";
import { UNKNOWN_PARTICIPANT } from "../lib/participants";
import type { AgentMessage } from "../lib/bindings";
import { WarnIcon } from "./icons";

/** A notice's own leading warning glyph (with or without the emoji variant
 *  selector), which the row's icon replaces. */
const LEADING_WARNING = /^\s*\u26A0\uFE0F?\s*/;

/** The signs a notice that warns begins with: a warning, an alarm, a stop.
 *  Yellow is for these; every other notice is calm (the twelfth look's X5). */
const WARNS = /^\s*(?:\u26A0|\u{1F6A8}|\u26D4)/u;

interface ChatMessageProps {
  message: AgentMessage;
  /** Hide the author header (consecutive messages from the same author). */
  groupedWithPrev?: boolean;
  /** What to PRINT for `message.author`. rc3 D10: the stored author is a
   *  participant slug and is never shown; the header renders this instead. */
  authorLabel?: string;
  /** Roster slot -> hue (rc3 D20). */
  authorHues?: Record<string, string>;
  /** What to draw of a notice in place of its whole text. Whether it warns is
   *  read from the text itself. */
  shown?: string | null;
  /** Relay's pages: a notice has its time, as a message does, and what stands
   *  between backticks in `shown` is drawn as code. */
  dressed?: boolean;
}

/** What `shown` holds as code: a pair of backticks, or one whose other half was
 *  cut off with the end of the line. */
const CODE = /(`[^`\n]+(?:`|…$))/;
const withCode = (text: string) =>
  text.split(CODE).map((part, i) => (i % 2 === 1 ? <InlineCode key={i}>{part.replace(/^`|`$/g, "")}</InlineCode> : part));

/**
 * Author + relative-timestamp header, shared by the message rows and the tool
 * bursts (`ToolBurst`) so the two cannot drift.
 *
 * `label` is what the user reads AND what picks the colour (rc3 D10). The
 * stored `message.author` slug reaches neither: printing it was the fallback
 * that put "brian" back on screen for every legacy row, and colouring by it
 * went neutral for every role-derived slug. No label at all means no roster was
 * consulted, which is what `UNKNOWN_PARTICIPANT` says.
 */
export function MessageHeader({
  label,
  createdAt,
  hues,
}: {
  label?: string;
  createdAt: string;
  /** Roster slot -> hue (rc3 D20). Absent falls back to the label hash. */
  hues?: Record<string, string>;
}) {
  const shown = label || UNKNOWN_PARTICIPANT;
  return (
    <header className="mb-1 flex items-center gap-2">
      <span className={cn("font-label-caps text-label-caps", authorColorClass(shown, hues))}>{shown}</span>
      {/* Metadata, so the muted slate (DESIGN.md amendment 3), at the
          byline's own size so the two read as one line. */}
      <RelativeTime iso={createdAt} className="font-label-caps text-label-caps font-normal text-muted" />
    </header>
  );
}

/**
 * One rendered chat message. Markdown via react-markdown + GFM (tables,
 * task lists, autolinks). Code blocks get a contained scroll. Phase-change
 * messages render as centered muted-italic lines per the Industrial Terminal look.
 * Tool rows never come here: `chatRows` folds them into bursts (`ToolBurst`).
 *
 * `groupedWithPrev` collapses the author header when the previous row was
 * from the same author — keeps long runs of agent output legible.
 */
export const ChatMessage = memo(function ChatMessage({
  message,
  groupedWithPrev,
  authorLabel,
  authorHues,
  shown,
  dressed = false,
}: ChatMessageProps) {
  if (message.kind === "phase_change") {
    return (
      <div className="my-4 text-center font-code-sm text-code-sm italic text-on-surface-variant">
        — {message.content} —
      </div>
    );
  }

  if (message.kind === "system_notice" || message.kind === "system_prompt") {
    // Host-emitted notice (e.g. the idle-unflagged watchdog). Centered like a
    // phase change — it is persisted with synthetic author=user, so it must
    // NOT fall through to the prose render and read as the user's words.
    // Upright, not italic (the visual pass, S3): a limit or a compaction is
    // read, not skimmed, and mono italic is the hardest face here to read.
    // bot-hq writes many notices with their own leading "⚠ "; the icon is
    // the mark, so the glyph is dropped rather than shown twice.
    const warns = WARNS.test(message.content);
    const text = (shown ?? message.content).replace(LEADING_WARNING, "");
    return (
      <div
        className={cn(
          "mx-auto my-4 max-w-[90%] break-words text-center font-code-sm text-code-sm",
          warns ? "text-warning" : "text-muted",
        )}
      >
        {dressed && (
          <>
            <RelativeTime iso={message.created_at} className="mr-1 font-label-caps text-label-caps font-normal text-muted" />{" "}
          </>
        )}
        {warns && <WarnIcon className="mr-1 inline-block size-3 align-middle" />}
        {dressed && shown != null ? withCode(text) : text}
      </div>
    );
  }

  // The user's own messages sit on the right in their blue, the agents' on
  // the left under their hue's byline — DESIGN.md's "Chat Chronology", so a
  // turn back to the user is visible at a glance down a long thread.
  const mine = message.author === "user";
  return (
    <article className={cn("mb-2", groupedWithPrev ? "mt-0" : "mt-3", mine && "flex flex-col items-end")}>
      {!groupedWithPrev && (
        <MessageHeader label={authorLabel} createdAt={message.created_at} hues={authorHues} />
      )}
      {mine ? (
        <div className="max-w-[85%] rounded border border-tertiary/30 bg-tertiary/10 px-3 py-2">
          <Markdown>{message.content}</Markdown>
        </div>
      ) : (
        <Markdown>{message.content}</Markdown>
      )}
    </article>
  );
});
