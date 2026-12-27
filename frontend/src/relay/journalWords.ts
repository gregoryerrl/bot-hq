/**
 * What a control-events journal row says, in the user's words. The journal is
 * written for a controller: states as bot-hq names them (`awaiting_user`), a
 * message as its number, and a sentence on which tool reads more. Nothing here
 * adds a fact to a row. The page keeps a row's raw kind and reference on its
 * hover title; the ids and the tool sentence are left out.
 */
import type { ControlEventView } from "../lib/bindings";
import { heldBy } from "../lib/heldBy";
import { stoppedWord } from "../lib/standing";
import { formatTimestamp } from "../lib/time";
import { HEALTH_WORDS } from "./agentState";

/** What a journal kind says happened. One not listed here is shown as the
 *  journal names it. */
const KIND_WORDS: Record<string, string> = {
  message: "message",
  decision_pending: "card opened",
  decision_resolved: "card settled",
  gate_urgent: "urgent approval",
  halt_declared: "halted",
  halt_cleared: "halt ended",
  session_closed: "session closed",
  health: "runtime health",
  activity: "activity",
  participant_changed: "participants changed",
  doc_changed: "document written",
  findings_changed: "review findings changed",
  phase_vote: "phase vote",
  user_action: "document for you",
  for_driver: "line for its Driver",
  paused_usage: "usage while paused",
  provider_limit: "provider limit",
  ring_recovered: "stuck turn released",
  watch_wake: "woken by a watch",
  watch_dropped: "watch dropped",
  condition_met: "condition met",
  condition_expired: "condition ran out of time",
  condition_failed: "condition ended without an answer",
  native_turn_end: "task turn ended",
  native_api_answers: "provider answers again",
  native_run_lost: "task run lost",
  native_review_done: "review done",
  journal_restart: "bot-hq started",
  journal_gap: "rows missing here",
};
export const kindWords = (kind: string): string => KIND_WORDS[kind] ?? kind;

/** A participant as the journal names it: a Driver that holds the session
 *  stands there as `controller:<session>/<slug>`, said by its session's title. */
export function holderWords(by: string, titleOf: (id: string) => string | undefined): string {
  const held = heldBy(by);
  return held ? `its Driver “${titleOf(held.session) ?? held.session}”` : by;
}

/** A row's text as journaled, but for the line bot-hq puts under an answer
 *  given while a Driver held the session (`answer_detail` in
 *  `storage::session_direction`): that one names the Driver in words. */
export function detailWords(
  e: Pick<ControlEventView, "kind" | "detail">,
  titleOf: (id: string) => string | undefined,
): string {
  const detail = e.detail ?? "";
  if (e.kind !== "decision_resolved") return detail;
  return detail.replace(/\n\(held by (controller:[^\n]*)\)$/, (_, by: string) => `\n(held by ${holderWords(by, titleOf)})`);
}

/** The states of an `activity` row (`SessionActivity::as_str`, and a Pause's
 *  detail behind a colon). */
const ACTIVITY_WORDS: Record<string, string> = {
  idle: "at rest",
  busy: "working",
  awaiting_user: "waiting at a halt or a card",
  cancelling: "stopping its turn",
  paused: "paused",
  "paused:turn_in_flight": "paused, its last turn still ending",
  "paused:exit_unconfirmed": "paused, but its process was not seen to stop",
};

/** Host rows of the chat that carry no words of anybody. */
const HOST_MESSAGE = new Set(["system_notice", "system_prompt", "boot"]);

/** Kinds that name neither what was written nor what changed, or that another
 *  row beside them says better (a halt and a card have rows of their own). */
const ROUTINE = new Set(["halt_cleared", "participant_changed", "doc_changed", "findings_changed", "phase_vote", "watch_wake"]);

export interface RowWords {
  /** What happened, in a word or a short sentence. */
  what: string;
  /** The row's own text, where it says something more. */
  text: string | null;
  /** The row tells the user nothing to act on or to know: the page folds it. */
  routine: boolean;
}

/** The sentence a native row ends with, on which `app_control` call reads
 *  more; the journal cuts a long row, so it can end anywhere. */
const TOOL_HINT = /\.\s+(app_control\b[\s\S]*|a(pp?(_[a-z]*)?)?)$/;

/** A native row's text without the ids and the tool hint made for a controller:
 *  `task 4 (task id 9, run 12) of `p` has ended a turn (its turn end 3); …`. */
function nativeWords(detail: string): string {
  return detail
    .replace(TOOL_HINT, "")
    .replace(/^(task \d+) \(task id \d+, run \d+\) of `[^`]*`/, "$1")
    .replace(/^(review \d+) of `[^`]*` \(request [^)]*\)/, "$1")
    .replace(/ \(its turn ends? [\d–]+\)/, "")
    .replace(/^[a-z]/, (c) => c.toUpperCase());
}

/** What happened to a FOR YOU document (the `user_action` row's
 *  sentences), without the hint on how a controller reads it. */
const DOC_CHANGE: Record<string, string> = {
  "was written": "document for you written",
  "was taken off the user's list": "document taken off your list",
  "was marked done": "document marked done",
  "was marked not done": "document marked not done",
  "was put back": "document put back on your list",
};

/**
 * One row in words. `asked` is the question of the card a `decision_resolved`
 * row settles, when its opening is among the rows read.
 */
export function rowWords(
  e: Pick<ControlEventView, "kind" | "detail" | "agent" | "ref_id" | "source_session" | "at_rest">,
  titleOf: (id: string) => string | undefined,
  asked?: string | null,
): RowWords {
  const detail = e.detail ?? "";
  const said = (what: string, text: string | null = null, routine = false): RowWords => ({ what, text, routine });
  switch (e.kind) {
    case "message":
      if (e.source_session || e.agent === "user") return said("message");
      if (detail === "phase_change") return said("moved to another phase");
      if (HOST_MESSAGE.has(detail)) return said("notice of bot-hq", null, true);
      // Who wrote, and nothing of what: the session's page has the words.
      return said("message", null, true);
    case "activity": {
      const paused = detail.startsWith("paused");
      return said(ACTIVITY_WORDS[detail] ?? detail, null, !paused && detail in ACTIVITY_WORDS);
    }
    case "health":
      if (detail === "running") return said("running again", null, true);
      // `storage::ENDED_BY_RESTART`: bot-hq's own stop, no failure.
      if (detail === "dead:restart") return said("stopped for the restart", null, true);
      // Silent and running again are one pair, folded together: either alone
      // would read as a trouble that never ended.
      return said(HEALTH_WORDS[detail as keyof typeof HEALTH_WORDS] ?? `${kindWords(e.kind)}: ${detail}`, null, detail === "stalled");
    case "halt_declared":
      return said(stoppedWord(e.at_rest), detail || null);
    // `<time> (<source>)`: when the usage was seen, and by what.
    case "paused_usage": {
      const [, at, source] = /^(\S+) \(([^)]*)\)$/.exec(detail) ?? [];
      if (!at) return said(kindWords(e.kind), detail || null);
      const time = formatTimestamp(at);
      return said(
        kindWords(e.kind),
        source === "arrival" ? `Its report arrived at ${time}; the call itself may be older than the Pause.` : `Seen at ${time} (${source}).`,
      );
    }
    case "phase_vote":
      return said(`voted to move to ${detail || "another phase"}`, null, true);
    case "user_action": {
      if (e.source_session && detail.startsWith("Taken off by ")) {
        return said("document taken off your list", [e.ref_id, detail].filter(Boolean).join(" · "));
      }
      const change = Object.keys(DOC_CHANGE).find((c) => detail.includes(`\` ${c} by `));
      return change ? said(DOC_CHANGE[change]!, e.ref_id) : said(kindWords(e.kind), detail || null);
    }
    case "decision_resolved": {
      const answer = detailWords(e, titleOf);
      return said(kindWords(e.kind), [asked ? `Asked: ${asked}` : "", answer].filter(Boolean).join("\n") || null);
    }
    case "journal_restart":
      return said(
        // `storage::PLANNED_RESTART`
        detail.startsWith("journal restarted by a planned restart") ? "bot-hq restarted, as planned" : kindWords(e.kind),
        "What happened just before may be missing here.",
      );
    case "journal_gap": {
      const n = /^\d+/.exec(detail)?.[0];
      return n ? said(kindWords(e.kind), `${n} event${n === "1" ? " was" : "s were"} not recorded.`) : said(kindWords(e.kind), detail || null);
    }
    case "native_turn_end":
    case "native_api_answers":
    case "native_run_lost":
    case "native_review_done":
      return said(kindWords(e.kind), nativeWords(detail) || null);
    default:
      return said(kindWords(e.kind), detail || null, ROUTINE.has(e.kind));
  }
}

/** Rows per kind among `events`, most first (ties by name). */
export function kindCounts(events: readonly Pick<ControlEventView, "kind">[]): [string, number][] {
  const by = new Map<string, number>();
  for (const e of events) by.set(e.kind, (by.get(e.kind) ?? 0) + 1);
  return [...by].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
}

export type JournalPart =
  | { event: ControlEventView; words: RowWords }
  /** Routine rows that follow each other, newest first. */
  | { routine: { event: ControlEventView; words: RowWords }[] };

/** The rows as the page draws them: each in words, and each run of routine
 *  rows as one part. No row is left out. */
export function journalParts(events: readonly ControlEventView[], titleOf: (id: string) => string | undefined): JournalPart[] {
  const asked = new Map(events.filter((e) => e.kind === "decision_pending" && e.ref_id).map((e) => [e.ref_id, e.detail]));
  const parts: JournalPart[] = [];
  for (const event of events) {
    const row = { event, words: rowWords(event, titleOf, asked.get(event.ref_id)) };
    if (!row.words.routine) {
      parts.push(row);
      continue;
    }
    const last = parts.at(-1);
    if (last && "routine" in last) last.routine.push(row);
    else parts.push({ routine: [row] });
  }
  return parts;
}
