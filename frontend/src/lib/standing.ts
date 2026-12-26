/**
 * Whose move an open session is, in one place: the Desk, the Driver radio,
 * Agents, a session's state line and halt banner in Relay, and the hosted
 * Sessions page all read it here, so two of them cannot say two things about
 * one session. Pure, over the two reads every surface already shares (the
 * tray and the halts, `needsYouBySession`).
 *
 * The classic pages outside Relay keep their own rule (`needsYou`): every
 * halt that is not a hold is the user's there.
 */
import { needsYou, needsYouParts, wakesLabel, yourMoveWords, type NeedsYou } from "./attention";
import { driverMoves } from "./heldBy";
import type { SessionActivity } from "../stores/activity";

/**
 * What a session's halt asks, and of whom:
 *
 * - `yours` — it waits for the user;
 * - `driver` — a Driver directs the session and can be woken (#248), whether
 *   a halt was declared or the ring stopped by itself (`atRest`);
 * - `held` — its Driver holds it at rest and can be woken;
 * - `resting` — a Driver's own ring stopped by itself and asked nothing;
 * - `waking` — a temporary halt still ahead of its wake time;
 * - `none` — no halt.
 */
export type HaltStanding = "yours" | "driver" | "held" | "resting" | "waking" | "none";

/** `isDriver`: the session itself holds application control. */
export function haltStanding(n: NeedsYou | undefined, isDriver: boolean): HaltStanding {
  if (!n) return "none";
  if (n.wakesAt) return "waking";
  if (n.held) return "held";
  if (!n.halt) return "none";
  if (n.halt.atRest && isDriver) return "resting";
  return driverMoves(n.halt.driver) ? "driver" : "yours";
}

/** A session's open cards: its gates and its questions. */
export const openCards = (n: NeedsYou | undefined): number => (n ? n.approvals + n.questions : 0);

/** Is it the user's move: an open card, wherever it is, or a halt that is
 *  theirs. A Pause does not take the move away. */
export const usersMove = (n: NeedsYou | undefined, isDriver: boolean): boolean =>
  openCards(n) > 0 || haltStanding(n, isDriver) === "yours";

/** `at rest` for a ring that stopped by itself, nobody asking anything, and
 *  `halted` for a halt that was declared: one rule for both words, the
 *  backend's (`core::sequencer::halt_is_at_rest`). */
export const stoppedWord = (atRest: boolean | null | undefined): "at rest" | "halted" => (atRest ? "at rest" : "halted");

/** What follows the words of a temporary halt that did not wake in time. */
export const OVERDUE = " (its wake time has passed)";

/** When a temporary halt ends: `at 14:05`, `tomorrow at 14:05`, `Oct 14 at 14:05`. */
export const wakeTime = (wakeAt: string, now: number): string =>
  wakesLabel(wakeAt, now).replace(/^wakes (.+ )?(\S+)$/, (_, day = "", time) => `${day}at ${time}`);

/** A temporary halt, which is neither at rest nor anybody's move: the one way
 *  every Relay page says it. bot-hq wakes no session without a runtime and none
 *  that is paused: there (`waits`) the time is told and no wake is promised. */
export const wakingWords = (wakeAt: string, now: number, waits = false): string =>
  waits
    ? `halted, its wake set for ${wakeTime(wakeAt, now).replace(/^at /, "")}`
    : `halted, wakes by itself ${wakeTime(wakeAt, now)}`;

/** The halt in words; `null` without one. `now` is epoch ms. */
export function haltWords(n: NeedsYou | undefined, isDriver: boolean, now: number): string | null {
  const overdue = n?.halt?.overdue ? OVERDUE : "";
  switch (haltStanding(n, isDriver)) {
    case "yours":
      return yourMoveWords(n!.halt!.driver, stoppedWord(n!.halt!.atRest)) + overdue;
    case "driver":
      return `${stoppedWord(n!.halt!.atRest)} · its Driver's move${overdue}`;
    case "held":
      return "held at rest by its Driver";
    case "resting":
      return "at rest";
    case "waking":
      return wakingWords(n!.wakesAt!, now, n!.wakeWaits);
    case "none":
      return null;
  }
}

/** The halt in words where the session's cards are said with it. Beside a card,
 *  a halt that is not the user's is only named: "its Driver's move" next to
 *  "1 question" would say two things at once. */
export function haltWordsBeside(n: NeedsYou | undefined, isDriver: boolean, now: number): string | null {
  const named = { driver: stoppedWord(n?.halt?.atRest), held: "held at rest" } as Record<HaltStanding, string | undefined>;
  return (openCards(n) > 0 && named[haltStanding(n, isDriver)]) || haltWords(n, isDriver, now);
}

/** Everything a session waits on, in words: its cards by kind, then its halt. */
export function standingWords(n: NeedsYou | undefined, isDriver: boolean, now: number): string {
  if (!n) return "";
  const halt = haltWordsBeside(n, isDriver, now);
  return [...needsYouParts({ ...n, halt: null }), ...(halt ? [halt] : [])].join(" · ");
}

/** A session's needs as the classic tile takes them, and what it does while
 *  nothing waits on the user (`quiet`): a Pause, a halt that is not the user's
 *  move (taken out of the needs), or a turn at work. What the hosted Sessions
 *  page draws inside Relay. `activity` is undefined while none was heard. */
export function hostedTile(
  n: NeedsYou | undefined,
  isDriver: boolean,
  activity: SessionActivity | undefined,
  now: number,
): { needs: NeedsYou | undefined; quiet: string | null } {
  const standing = haltStanding(n, isDriver);
  const theirs = standing === "driver" || standing === "resting";
  const needs = theirs ? { ...n!, halt: null } : n;
  if (needsYou(needs)) return { needs, quiet: null };
  if (activity === "paused") return { needs, quiet: "paused" };
  if (theirs) return { needs, quiet: haltWords(n, isDriver, now) };
  // A hold and a wake time are drawn by the tile from the needs themselves.
  return { needs, quiet: standing === "none" && activity === "busy" ? "working" : null };
}

/** How many documents wait on the user, or that no read of them has answered
 *  yet or at all: neither is none. */
export type DocsCount = number | "reading" | "failed";

/** A count of documents as a read gives it: `undefined` before its answer, and
 *  an earlier answer's is no count of today's once the read failed. */
export const docsCount = (count: number | undefined, failed: boolean): DocsCount =>
  failed ? "failed" : (count ?? "reading");

/** What waits on the user, counted by what it takes: cards to answer, sessions
 *  whose halt alone is theirs, planner tasks that ask, documents for them. The
 *  Desk, Agents and a Driver's station all count and say it from here. */
export interface Waiting {
  cards: number;
  halted: number;
  asking: number;
  docs: DocsCount;
}

/** Every open session's part of the count. `cards` is the queue's own number. */
export function waitingOf(
  bySession: Record<string, NeedsYou>,
  drivers: ReadonlySet<string>,
  cards: number,
  asking: number,
  docs: DocsCount,
): Waiting {
  const halted = Object.entries(bySession).filter(
    ([id, n]) => openCards(n) === 0 && haltStanding(n, drivers.has(id)) === "yours",
  ).length;
  return { cards, halted, asking, docs };
}

/** All of it in one number; documents that are not read are not in it. */
export const waitingCount = (w: Waiting): number =>
  w.cards + w.halted + w.asking + (typeof w.docs === "number" ? w.docs : 0);

/** `1 card to answer`: the one way the queue's number is said. */
export const cardsWords = (n: number): string => `${n} card${n === 1 ? "" : "s"} to answer`;

/** `9 documents for you`: the one way the count of open FOR YOU documents is said. */
export const docsWords = (n: number): string => `${n} document${n === 1 ? "" : "s"} for you`;

/** `1 card to answer · 10 halted · 1 task asks · 9 documents for you`, or that
 *  nothing waits: said only when the documents are read too. `here`: of one
 *  place alone, which cannot say that nothing waits at all. */
export function waitingWords(w: Waiting, here = false): string {
  const parts = [
    ...(w.cards > 0 ? [cardsWords(w.cards)] : []),
    ...(w.halted > 0 ? [`${w.halted} halted`] : []),
    ...(w.asking > 0 ? [w.asking === 1 ? "1 task asks" : `${w.asking} tasks ask`] : []),
  ];
  if (typeof w.docs === "number") {
    if (w.docs > 0) parts.push(docsWords(w.docs));
    return parts.join(" · ") || (here ? "Nothing here." : "Nothing waits on you");
  }
  if (parts.length === 0) parts.push(here ? "No session or task here" : "No session or task waits on you");
  parts.push(w.docs === "failed" ? "the documents for you could not be read" : "reading the documents for you…");
  return parts.join(" · ");
}
