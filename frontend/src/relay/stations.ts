/**
 * How a project's Driver stands and what waits at its project, as pure
 * functions of the backend's reads. A Driver says its session's record: its
 * Pause, its halt as declared (a provider limit's included, with its wake
 * time), or its own last words, which come with the list of controllers and
 * are nobody else's in the session. What stands at a project is counted from
 * the items that `places.ts` puts there.
 */
import type { NeedsYou } from "../lib/attention";
import type {
  ActionItemView,
  AgentMessage,
  ControllerSessionView,
  DriverLinesView,
  OpenSessionHalt,
  UserWordsView,
} from "../lib/bindings";
import { chatRows as toolRows, isPassNotice } from "../lib/chatRows";
import { haltStanding, haltWords, openCards, waitingCount, wakingWords, type DocsCount, type Waiting } from "../lib/standing";
import { formatShort, parseUtcMs } from "../lib/time";
import type { TurnStarts } from "../stores/activity";
import type { Card } from "./cards";
import { beforeTurns, type Member, type Move, type WorkItem } from "./model";
import { plainLine } from "../lib/plainLine";

export type Counts = Record<Move, number>;

/** Where a Driver stands, from its record. `resting` is a halt nobody asked
 *  for: the ring stopped by itself (`at_rest`). */
export type StationState = "paused" | "halted" | "resting" | "waking" | "open";

export interface Station {
  sessionId: string;
  title: string;
  /** `undefined` while its project read has not answered. */
  project: string | null | undefined;
  /** The participants that hold application control in it. */
  slugs: string[];
  state: StationState;
  /** One line: the Pause, the halt as declared, or the Driver's last words. */
  line: string;
  /** When the Driver last said something itself: a text, or a halt's reason. */
  saidAt: string | null;
  /** The halt the backend records for it, if any. */
  halt: OpenSessionHalt | null;
  /** That halt as every Relay surface says it (`lib/standing.ts`), and when a
   *  watch of its own wakes it. */
  haltWords: string | null;
  /** A watch or timed halt can wake this Driver without a message. */
  resumesItself?: boolean;
  /** Keep the rest time in view above every pane. */
  restLine?: string;
  /** What stands under it. */
  items: WorkItem[];
  yours: StationYours;
  counts: Counts;
}

/** Is a temporary halt still ahead of its wake? */
export const wakesLater = (h: Pick<OpenSessionHalt, "wake_at">, now: number) =>
  !!h.wake_at && parseUtcMs(h.wake_at) > now;

/** When a watch of its own wakes a Driver at rest, in words. */
export const wakesWords = (at: string, now: number): string => `wakes at ${formatShort(at, now)}`;

const restLine = (halt: OpenSessionHalt, now: number, wakes?: string | null) =>
  `At rest since ${formatShort(halt.declared_at, now)}${wakes ? `, ${wakesWords(wakes, now)}` : ""}`;

/** What a Driver says: its open cards first, then a Pause, then its halt (as
 *  declared, with its wake time while it is ahead), then the Driver's own last
 *  words (`last`). A Driver whose ring stopped by itself says since when it is
 *  at rest, when a watch of its own wakes it (`wakes`, where one is known) and
 *  what it said last, never the ring's own words for stopping. */
export function stationLine(
  halt: OpenSessionHalt | null,
  paused: boolean,
  last: string | null,
  now: number,
  openCards = 0,
  wakeWaits = paused,
  wakes: string | null = null,
): { state: StationState; line: string } {
  const said = last ? plainLine(last) : "";
  const line = (...parts: (string | null)[]) => withCards(openCards, ...parts);
  const waking = !!halt && wakesLater(halt, now);
  const halted = !halt
    ? null
    : waking
      ? `H${wakingWords(halt.wake_at!, now, wakeWaits).slice(1)} — ${plainLine(halt.reason)}`
      : halt.at_rest
        ? `${restLine(halt, now, wakes)}${said ? ` — ${said}` : ""}`
        : `Halted — ${plainLine(halt.reason)}`;
  if (paused) return { state: "paused", line: line("Paused", halted) };
  if (halt) return { state: waking ? "waking" : halt.at_rest ? "resting" : "halted", line: line(halted) };
  return { state: "open", line: line(said || (openCards > 0 ? null : "nothing said yet")) };
}

const openWords = (open: number) => (open > 0 ? `${open} open card${open === 1 ? "" : "s"}` : "");

/** A Driver's line: its open cards first, then what else it says. */
const withCards = (open: number, ...parts: (string | null)[]) => [openWords(open), ...parts].filter(Boolean).join(" · ");

/** The open Driver session that last instructed each open session, by session id
 *  (`list_session_drivers`), and each planner task, by {@link taskKey}
 *  (`list_task_drivers`); what no open Driver instructed is not in it. */
export type DriverOf = Record<string, string | undefined>;

/** A task's key in {@link DriverOf}; no session id has a slash. */
export const taskKey = (project: string, id: number) => `${project}/${id}`;

/** The sessions a place answers for: itself, and those under it. */
const sessionsOf = (sessionId: string, items: WorkItem[]): Set<string> =>
  new Set([sessionId, ...items.flatMap((i) => i.members).flatMap((m) => (m.kind === "session" ? [m.id] : []))]);

/** The documents for the user that stand at a place, by the same rule as its
 *  cards. */
export function docsOf<D extends { session_id: string }>(place: Pick<Station, "sessionId" | "items">, docs: D[]): D[] {
  const sessions = sessionsOf(place.sessionId, place.items);
  return docs.filter((d) => sessions.has(d.session_id));
}

/** What a place's "Yours" stands for, counted as the headline counts it: its
 *  open cards, the sessions and tasks under it on the user's move that carry
 *  no card (each one, also beside another with a card in the same item), the
 *  Driver's own halt when that is the user's move and has no card, and the
 *  open documents for the user. */
export interface StationYours {
  cards: Card[];
  docs: ActionItemView[];
  members: Member[];
  ownHalt: boolean;
}

export function stationYours(input: {
  sessionId: string;
  needs: NeedsYou | undefined;
  /** Every open card, in the queue's order. */
  cards: Card[];
  /** Every open document for the user. */
  docs: ActionItemView[];
  /** What stands at its project. */
  items: WorkItem[];
}): StationYours {
  const { sessionId, needs } = input;
  const mine = input.items.flatMap((i) => i.members);
  const sessions = sessionsOf(sessionId, input.items);
  return {
    cards: input.cards.filter((c) => sessions.has(c.session_id)),
    docs: docsOf(input, input.docs),
    members: mine.filter((m) => m.move === "yours" && (m.kind === "task" || m.cards === 0)),
    ownHalt: openCards(needs) === 0 && haltStanding(needs, true) === "yours",
  };
}

/** A place's {@link stationYours} by its parts, to be counted and said as the
 *  headline is. `docs`: what the read of the documents says of their number. */
export const waitingAt = (yours: StationYours, docs: DocsCount = yours.docs.length): Waiting => ({
  cards: yours.cards.length,
  halted: yours.members.filter((m) => m.kind === "session").length + (yours.ownHalt ? 1 : 0),
  asking: yours.members.filter((m) => m.kind === "task").length,
  docs,
});

/** A place's counts: its {@link stationYours}, and the other items under it. */
export function countsOf(yours: StationYours, items: WorkItem[]): Counts {
  const counts: Counts = { yours: waitingCount(waitingAt(yours)), watching: 0, parked: 0 };
  for (const i of items) if (i.move !== "yours") counts[i.move] += 1;
  return counts;
}

/** The reads that say how a Driver stands. */
export interface StandingReads {
  halts: OpenSessionHalt[];
  /** What waits, per session (`needsYouBySession`). */
  needs: Record<string, NeedsYou>;
  /** Every open card, in the queue's order. */
  cards: Card[];
  /** Every open document for the user. */
  docs: ActionItemView[];
  paused: (sessionId: string) => boolean;
  /** The starts of the turns that run in it ({@link newestOwn}). */
  turn: (sessionId: string) => TurnStarts;
  /** When a watch of its own wakes a Driver at rest, where that is known. */
  wakes?: Record<string, string | undefined>;
  now: number;
}

/** One Driver, with the items that stand with it. */
export function stationOf(
  c: ControllerSessionView,
  title: string,
  project: string | null | undefined,
  items: WorkItem[],
  { halts, needs, cards, docs, paused, turn, wakes: wakesOf, now }: StandingReads,
): Station {
  const halt = halts.find((h) => h.session_id === c.session_id) ?? null;
  const need = needs[c.session_id];
  const yours = stationYours({ sessionId: c.session_id, needs: need, cards, docs, items });
  const said = newestOwn(c.last, c.slugs, turn(c.session_id));
  const wakes = wakesOf?.[c.session_id];
  const stands = haltWords(need, true, now);
  const timed = need?.wakesAt && !need.wakeWaits && !need.approvals && !halt?.driver?.held;
  return {
    sessionId: c.session_id,
    title,
    project,
    slugs: c.slugs,
    ...stationLine(halt, paused(c.session_id), said?.text ?? null, now, yours.cards.length, need?.wakeWaits, wakes),
    saidAt: said?.at ?? null,
    halt,
    restLine: halt?.at_rest && !wakesLater(halt, now) && !halt.driver?.held ? restLine(halt, now, wakes) : undefined,
    resumesItself: !paused(c.session_id) && !!(wakes || timed),
    haltWords: stands && wakes ? `${stands}, ${wakesWords(wakes, now)}` : stands,
    items,
    yours,
    counts: countsOf(yours, items),
  };
}

/** The id of a place without a Driver. No session can have it: one's id holds
 *  letters, digits, hyphens and underscores alone. */
export const NO_DRIVER = "no driver";

/** What stands at a place without a Driver. */
export type Undriven = Pick<Station, "sessionId" | "title" | "project" | "line" | "items" | "yours" | "counts">;

/** One line of a Driver's chat: the user's own recorded words, or a Driver's. */
export interface ChatRow {
  id: number;
  at: string;
  /** `null` for the user; the Driver participant's slug otherwise. */
  slug: string | null;
  text: string;
  /** The reason of a halt, a Driver's closing words: how many halts it
   *  declared right before this one, with nothing said in between. */
  halt?: { earlier: number };
}

/** The tools that declare a session's halt. */
const HALT_TOOLS = new Set(["mark_awaiting_user", "halt"]);

/** The halts a Driver declared, from its own calls: the words stand nowhere
 *  else once a halt is released (the backend keeps the one that stands). A
 *  refused call halted nothing, and one without a reason says nothing. */
function haltRows(messages: AgentMessage[], slugs: string[]): ChatRow[] {
  return toolRows(messages)
    .flatMap((r) => (r.kind === "burst" && slugs.includes(r.author) ? r.calls : []))
    .flatMap(({ tool, input, use, failed }) => {
      if (!use || failed || !HALT_TOOLS.has(tool)) return [];
      const text = haltReason(input);
      return text ? [{ id: use.id, at: use.created_at, slug: use.author, text, halt: { earlier: 0 } }] : [];
    });
}

/** The reason in a halt call's arguments, which one harness stores as text. */
function haltReason(input: unknown): string {
  let args = input;
  if (typeof input === "string") {
    try {
      args = JSON.parse(input);
    } catch {
      return "";
    }
  }
  const reason = (args as { reason?: unknown } | null)?.reason;
  return typeof reason === "string" ? reason.trim() : "";
}

/** What these participants said, in the order they said it: their prose rows
 *  but for a pass, which says nothing, and the reasons of their halts. */
export function ownRows(messages: AgentMessage[], slugs: string[]): ChatRow[] {
  return [
    ...messages
      .filter((m) => m.kind === "text" && slugs.includes(m.author) && !isPassNotice(m))
      .map((m) => ({ id: m.id, at: m.created_at, slug: m.author, text: m.content })),
    ...haltRows(messages, slugs),
  ].sort((a, b) => a.id - b.id);
}

/** The last of them, as a line repeats it. A halt's words are those of a halt
 *  that has ended once a later turn runs, and say so. `turn`: the starts of the
 *  turns that run, where they are known. */
export function newestOwn(messages: AgentMessage[], slugs: string[], turn: TurnStarts): ChatRow | undefined {
  const row = ownRows(messages, slugs).pop();
  if (!row?.halt || !beforeTurns(row.at, turn)) return row;
  return { ...row, text: `before this turn: ${plainLine(row.text)}` };
}

/** Can a new row change what {@link ownRows} gives, or the user's own words? A
 *  text can, a halt's call, and a failed result, which may be that halt's
 *  refusal; the rest of the tool traffic, most of the rows, cannot. */
export const saysSomething = (m: Pick<AgentMessage, "kind" | "content">): boolean =>
  m.kind === "text" ||
  (m.kind === "tool_use" && [...HALT_TOOLS].some((tool) => m.content.includes(`__${tool}"`))) ||
  (m.kind === "tool_result" && m.content.includes('"is_error":true'));

/**
 * A Driver's chat: the user's words FROM the backend's record of them (a
 * `user`-origin channel row is not always the user — host notices, plugin
 * sends and a gate's output post as `user` too, and a gate answer's row can
 * carry the command's output under the words), and the Driver's own
 * ({@link ownRows}), of a run of halts with nothing between them the last.
 * Everything else is the whole session's, one link away.
 *
 * Both reads are newest-first windows. The user's words are never left out for
 * the Driver's window: where that starts later, `gap` is the Driver's first row
 * in it, before which older ones are missing. Where the words were cut, the
 * Driver's rows older than the oldest of them go too. `cut` says that older
 * rows exist before the first one here.
 */
export function chatRows(
  words: UserWordsView[],
  wordsLimit: number,
  lines: DriverLinesView,
  slugs: string[],
): { rows: ChatRow[]; cut: boolean; gap: ChatRow | null } {
  const wordsCut = words.length >= wordsLimit;
  const from = wordsCut ? Math.min(...words.map((w) => w.message_id)) : -Infinity;
  const own = ownRows(lines.rows, slugs);
  const rows = foldHalts(
    [
      ...words.map((w) => ({ id: w.message_id, at: w.created_at, slug: null, text: w.text })),
      ...own.filter((r) => r.id >= from),
    ].sort((a, b) => a.id - b.id),
  );
  const first = rows.findIndex((r) => r.slug !== null);
  const missing = lines.more && !own.some((r) => r.id < from);
  const gap = missing && first > 0 ? rows[first] : null;
  return { rows, cut: wordsCut || (missing && !gap), gap };
}

/** Of halts with nothing said between them, the last, with their number. */
function foldHalts(rows: ChatRow[]): ChatRow[] {
  const out: ChatRow[] = [];
  for (const r of rows) {
    const before = out[out.length - 1];
    if (r.halt && before?.halt) out[out.length - 1] = { ...r, halt: { earlier: before.halt.earlier + 1 + r.halt.earlier } };
    else out.push(r);
  }
  return out;
}

/**
 * The chat with halts in it that are released and that none of its rows tells:
 * another's (a provider limit's, a peer's) has no call among the Driver's. Those
 * from before a chat whose older rows are missing (`cut`) stay out.
 */
export function withReleased(
  rows: ChatRow[],
  released: Pick<OpenSessionHalt, "declared_at" | "declared_by" | "reason">[],
  cut: boolean,
): ChatRow[] {
  const start = cut && rows[0] ? parseUtcMs(rows[0].at) : -Infinity;
  const own = released
    .filter((h) => parseUtcMs(h.declared_at) >= start)
    // Its number is no channel row's, and not that of the one that stands.
    .map((h, i): ChatRow => ({ id: -1 - i, at: h.declared_at, slug: h.declared_by, text: h.reason, halt: { earlier: 0 } }));
  if (own.length === 0) return rows;
  const out = [...rows];
  for (const h of own) {
    const later = out.findIndex((r) => parseUtcMs(r.at) > parseUtcMs(h.at));
    out.splice(later < 0 ? out.length : later, 0, h);
  }
  return foldHalts(out);
}

/**
 * The chat with the halt that stands in it, and which row that is. A halt the
 * Driver declared is among the rows already, the last of them with its words;
 * another's (a provider limit's, a peer's), or one whose call is not read yet,
 * is put where it was declared. A released one that was put in
 * (`withReleased`) is not it, whatever its words: a limit says the same twice.
 */
export function withHalt(
  rows: ChatRow[],
  halt: Pick<OpenSessionHalt, "declared_at" | "declared_by" | "reason"> | null,
): { rows: ChatRow[]; standing: ChatRow | null } {
  if (!halt) return { rows, standing: null };
  const last = [...rows].reverse().find((r) => r.halt);
  if (last && last.id > 0 && last.slug === halt.declared_by && last.text === halt.reason.trim()) return { rows, standing: last };
  const at = parseUtcMs(halt.declared_at);
  const later = rows.findIndex((r) => parseUtcMs(r.at) > at);
  const place = later < 0 ? rows.length : later;
  // Its number is no channel row's: none is below 1.
  const standing: ChatRow = { id: 0, at: halt.declared_at, slug: halt.declared_by, text: halt.reason, halt: { earlier: 0 } };
  return { rows: [...rows.slice(0, place), standing, ...rows.slice(place)], standing };
}
