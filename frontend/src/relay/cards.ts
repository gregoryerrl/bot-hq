/**
 * Relay's Queue, as pure functions of the tray rows the backend returns
 * (`list_pending_tray`, `list_session_tray`), and the two answer paths the
 * classic session view uses — nothing else decides a card.
 *
 * - A GATE (`approval`, `close`; `isApproval`) is answered with
 *   `resolve_choice(choiceId, picked, confirmStale)`: `Approve`, `Reject` or
 *   `Reject — <reason>`. An aged gate answers `needs_stale_confirm` first,
 *   and only a second, explicit call with `confirmStale` decides it.
 * - A QUESTION (`choice`, `request`; `isTrayItem`) is answered with
 *   `send_user_response(sessionId, note, [{choice_id, picked}])` — the
 *   classic Send with one pick. It starts a dormant session first and can
 *   release a Pause; the card says so before the click.
 */
import { invoke } from "@tauri-apps/api/core";
import { isApproval, isTrayItem } from "../components/HaltBanner";
import type { ResolveResult, SessionTrayView } from "../lib/bindings";
import { driverWords, earlierReadWords } from "../lib/cardNotes";
import { UNKNOWN_PARTICIPANT } from "../lib/participantNames";
import { plainLine } from "../lib/plainLine";
import { formatShort, parseUtcMs } from "../lib/time";

export type Card = SessionTrayView;

/** Is the row a card the Queue shows (a gate or a question; not a legacy
 *  halt row)? */
export const isCard = (r: Pick<Card, "kind" | "options">) => isApproval(r) || isTrayItem(r);

export type CardKind = "urgent" | "gate" | "close" | "request" | "question";

export function cardKind(c: Pick<Card, "kind" | "options" | "urgent_reason">): CardKind {
  if (c.kind === "close") return "close";
  if (isApproval(c)) return c.urgent_reason ? "urgent" : "gate";
  return c.kind === "request" ? "request" : "question";
}

export const KIND_LABEL: Record<CardKind, string> = {
  urgent: "Urgent approval",
  gate: "Approval",
  close: "Close session?",
  request: "Request",
  question: "Question",
};

const KIND_RANK: Record<CardKind, number> = { urgent: 0, gate: 1, close: 2, request: 3, question: 3 };

/** Open cards in the order the user should meet them: urgent gates, gates,
 *  close cards, then requests and questions; oldest first within each. */
export function queueOrder(rows: readonly Card[]): Card[] {
  return rows
    .filter((r) => r.status === "pending" && isCard(r))
    .map((r, i) => ({ r, i }))
    .sort(
      (a, b) =>
        KIND_RANK[cardKind(a.r)] - KIND_RANK[cardKind(b.r)] ||
        a.r.asked_at.localeCompare(b.r.asked_at) ||
        a.i - b.i,
    )
    .map(({ r }) => r);
}

/** How a line that counts a session's open cards marks those that only the user
 *  in person may answer (`user_only_reason`): "only you" when all of them are,
 *  "1 only you" when some are; `null` when none is. */
export function onlyYouWords(rows: readonly Card[], sessionId: string): string | null {
  const cards = queueOrder(rows).filter((c) => c.session_id === sessionId);
  const marked = cards.filter((c) => c.user_only_reason).length;
  return marked === 0 ? null : marked === cards.length ? "only you" : `${marked} only you`;
}

/** The host's own gate menu: one-click Approve / Reject. Anything else on a
 *  gate is shown as its own buttons. */
export const isCanonicalMenu = (options: readonly string[]) =>
  options.length === 0 || (options.length === 2 && options[0] === "Approve" && options[1] === "Reject");

/** What Reject sends: the reason rides after an em dash, as the classic gate
 *  sends it. */
export const rejectPick = (reason: string) => (reason.trim() ? `Reject — ${reason.trim()}` : "Reject");

/**
 * A gate's question without its command (the command is shown apart,
 * verbatim). The classic gate's own rule (`ApprovalGate.tsx` `gatePrompt`),
 * restated here so the classic component stays unchanged.
 */
export function gateQuestion(c: Pick<Card, "prompt" | "command_text">): string {
  // A push may carry a late rerun, but its question contains the full preview.
  if (!c.command_text || c.prompt.startsWith("Allow `git push`")) return c.prompt;
  const question = c.prompt.split("\n", 1)[0]?.trim() || "Run gated command in this session's repo?";
  const fenced = `\`${c.command_text}\``;
  const at = c.prompt.indexOf(fenced);
  const after = at >= 0 ? c.prompt.slice(at + fenced.length).trim() : "";
  return after ? `${question}\n${after}` : question;
}

/** A settled card's question for a surface that says the reviewer's read in the
 *  window's clock itself: without the line bot-hq wrote of that same read under
 *  the text, in UTC (`review_completed_note`). It is the last of its kind, and
 *  not always the last line: a warning can follow it, which stays. */
export const askedWithoutRead = (c: Pick<Card, "prompt" | "command_text" | "review_state">): string =>
  c.review_state === "reviewed"
    ? gateQuestion(c).replace(/\n+✅ Review completed[^\n]*(?![\s\S]*\n✅ Review completed)/, "")
    : gateQuestion(c);

/** What a card asks, on one line: its first line that says something, else its
 *  kind. The host asks the same thing over every gated command, so such a card
 *  is told by its command. */
export function cardLine(c: Pick<Card, "prompt" | "command_text" | "kind" | "options" | "urgent_reason">): string {
  const asked = plainLine(gateQuestion(c));
  const command = c.command_text?.trim().split("\n", 1)[0];
  if (command && /^Run gated command\b/.test(asked)) return `Run: ${command}`;
  return asked || KIND_LABEL[cardKind(c)];
}

/** A card as a row that opens it: what it is, with how many options a question
 *  offers, and its line, ending in "…" when the card says more. */
export function cardRow(c: Card): { what: string; line: string } {
  const kind = cardKind(c);
  const count = c.options.length;
  const offered = kind === "question" && count > 0 ? ` · ${count} option${count === 1 ? "" : "s"}` : "";
  const said = gateQuestion(c).split("\n").filter((l) => plainLine(l)).length;
  const more = said > 1 || /\n\s*\S/.test(c.command_text?.trim() ?? "");
  return { what: KIND_LABEL[kind] + offered, line: cardLine(c) + (more ? " …" : "") };
}

/** The reviewer's read, as the classic gate says it (`reviewLine`), from the
 *  row's structured state; `null` when there is nothing to say. */
export function reviewWords(
  c: Pick<Card, "review_state" | "reviewed_by" | "reviewed_at" | "earlier_read" | "command_text">,
  names: Record<string, string> = {},
): string | null {
  // A read records the slug, not which model was running at the time.
  const name = (slug: string) =>
    Object.hasOwn(names, slug) && names[slug] !== UNKNOWN_PARTICIPANT ? names[slug] : slug;
  switch (c.review_state) {
    case "reviewed": {
      const at = c.reviewed_at ? ` · ${formatShort(c.reviewed_at)}` : "";
      return c.reviewed_by ? `Reviewed by ${name(c.reviewed_by)}${at}` : `Reviewed${at} — reader not recorded`;
    }
    case "skipped":
      return "Review skipped — reached you without the reviewer's read (the request says why)";
    case "queued_for_review":
      return "Waiting for the reviewer's read";
    case "not_applicable":
      return c.command_text ? "No reviewer step (push gate) — it parks for you directly" : null;
    default:
      return earlierReadWords(c.earlier_read?.by ? { ...c.earlier_read, by: name(c.earlier_read.by) } : c.earlier_read);
  }
}

/** Approve stays locked until the reviewer has read the text as it stands
 *  (the brief's truth): a gate still queued for its read is not approvable
 *  here. */
export const approveLocked = (c: Pick<Card, "review_state">) => c.review_state === "queued_for_review";

/** A row's recorded decider in words, a controller with its session by title:
 *  the backend writes `the user`, or `<slug> of <session> (delegated
 *  controller)`. */
export function deciderWords(by: string, titleOf: (sessionId: string) => string): string {
  const controller = CONTROLLER.exec(by);
  if (controller) return driverWords(titleOf(controller[1]));
  return by === "the user" ? "you" : by;
}
const CONTROLLER = /^\S+ of (\S+) \(delegated controller\)$/;

/** Who answered a settled row: the user, a Driver, or nobody on record (it was
 *  withdrawn, replaced, settled by a rule, or its decider cannot be read). */
export function decidedBy(c: Pick<Card, "status" | "decided_by">): "you" | "driver" | null {
  if (c.status !== "answered" || c.decided_by === null) return null;
  return CONTROLLER.test(c.decided_by) ? "driver" : c.decided_by === "the user" ? "you" : null;
}

/** The sentence bot-hq stores of a withdrawal (`WITHDRAW` in `storage/tray.rs`):
 *  when, in UTC, by which slug, and why. */
const WITHDRAWN_AT = /^withdrawn at (\d{4}-\d\d-\d\dT[\d:.]+Z) by ([^:\n]+): ([\s\S]+)$/;

/** That sentence in the window's clock and by the participant's name (`nameOf`
 *  a slug); a tool's name is no reason and goes. `null` for any other form. */
export function withdrawalWords(stored: string, nameOf: (slug: string) => string): string | null {
  const [, at, who, why] = WITHDRAWN_AT.exec(stored) ?? [];
  if (!at || !who || !why || !Number.isFinite(parseUtcMs(at))) return null;
  // Its two writers that are no participants: the user's Discard and the host.
  const by = who === "the window" ? "with Discard" : `by ${who === "bot-hq" ? who : nameOf(who)}`;
  const reason = why === "Discard" || /^[a-z]+(_[a-z]+)+$/.test(why) ? "" : `: ${why}`;
  return `Withdrawn ${formatShort(at)} ${by}${reason}`;
}

/** How a settled row reads on the Answered ledger: who answered it stands
 *  first, before an answer that can run to lines. `titleOf` names a session,
 *  `nameOf` a participant of the card's own. */
export function ledgerWords(c: Card, titleOf: (sessionId: string) => string, nameOf: (slug: string) => string): string {
  switch (c.status) {
    case "answered": {
      const answer = (c.picked_option ? `: ${c.picked_option}` : "") + (c.run_refusal ? ` · not run: ${c.run_refusal}` : "");
      if (c.decided_by === null) {
        return `Answered${answer} — who answered is not recorded${c.decided_by_unknown ? ` (${c.decided_by_unknown})` : ""}`;
      }
      const who = deciderWords(c.decided_by, titleOf);
      return `${who.charAt(0).toUpperCase()}${who.slice(1)} answered${answer}`;
    }
    case "withdrawn": {
      if (c.picked_option?.startsWith("withdrawn at ")) {
        const told = withdrawalWords(c.picked_option, nameOf) ?? `Withdrawn${c.picked_option.slice("withdrawn".length)}`;
        return `${told} — nobody answered it`;
      }
      const why = c.picked_option?.replace(/^withdrawn\b[\s:—-]*/i, "").trim();
      // Older rows can have a reason but no attribution.
      return `${why ? `Withdrawn: ${why}` : "Withdrawn"} — nobody answered it; who withdrew it is not recorded`;
    }
    case "superseded":
      return "Replaced by a newer card — nobody answered it";
    case "auto_resolved":
      // Settled under an allow rule: refused before it ran (`run_refusal`),
      // or run with its exit code recorded — or neither known.
      return `${
        c.run_refusal
          ? `Allowed by a rule, refused before it ran: ${c.run_refusal}`
          : c.exit_code !== null
            ? `Ran under an allow rule, without a card (exit ${c.exit_code})`
            : "Settled under an allow rule, without a card; its result is not recorded"
      } — nobody was asked`;
    default:
      return c.status;
  }
}

/** What a settled row holds of its command beside the answer: the reviewer's
 *  read, and how the run ended. What it does not hold is `null` and is not
 *  said: a card can have been read without a record of it, and a run without an
 *  exit code has not begun, goes on, or is older than the codes. */
export function runFacts(
  c: Pick<Card, "status" | "review_state" | "reviewed_by" | "reviewed_at" | "command_text" | "exit_code">,
  names?: Record<string, string>,
): { read: string | null; ended: string | null; failed: boolean } {
  const read =
    c.review_state === "not_applicable"
      ? c.command_text && "No reviewer step (push gate)"
      : c.review_state === "queued_for_review"
        ? // A settled card waits for nobody.
          "No reviewer's read was recorded before it was settled"
        : reviewWords({ ...c, earlier_read: null }, names);
  // An allowed run's exit stands in `ledgerWords`.
  const code = c.status === "answered" ? c.exit_code : null;
  // 124 is bot-hq's own time limit, and what `timeout` gives for its.
  const how = code === 0 ? "It ran and ended well" : code === 124 ? "It ran out of time" : "It ran and ended with an error";
  return { read, ended: code === null ? null : `${how} (exit ${code})`, failed: !!code };
}

/** Settled for the ledger: answered, withdrawn, replaced or finished under
 *  an allow rule — not a pending card, and not an allowed command still
 *  running (`auto_running`). */
const SETTLED = new Set(["answered", "withdrawn", "superseded", "auto_resolved"]);

/** The ledger: settled rows across sessions, newest first. */
export function ledger(rows: readonly Card[]): Card[] {
  return rows
    .filter((r) => SETTLED.has(r.status) && isCard(r))
    .sort((a, b) => (b.answered_at ?? b.asked_at).localeCompare(a.answered_at ?? a.asked_at));
}

/** Answer a gate. */
export const resolveGate = (choiceId: string, picked: string, confirmStale: boolean) =>
  invoke<ResolveResult>("resolve_choice", { choiceId, picked, confirmStale });

/** How a card left by the user's own hand. */
export type Outcome = "sent" | "discarded";

/** Bin a card without answering it, as the classic tray's Discard. */
export async function discardCard(choiceId: string): Promise<void> {
  if (!(await invoke<boolean>("discard_choice", { choiceId }))) throw new Error("the card is not open any more");
}

/** Answer a question with one of its options or the user's own words, and nothing else: with empty
 *  text `send_user_response` records the answer and releases the session
 *  without a message, so nothing can arrive as a standalone instruction if
 *  the pick does not resolve (the backend sends text even then). */
export const answerQuestion = (sessionId: string, choiceId: string, picked: string) =>
  invoke<null>("send_user_response", { sessionId, text: "", picks: [{ choice_id: choiceId, picked }] });
