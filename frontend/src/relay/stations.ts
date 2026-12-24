/**
 * The Driver radio, as a pure function of the backend's reads. A station is
 * an open session that holds application control (`list_controller_sessions`),
 * named by its project (`get_session_project_info`). What a station says is
 * the session's record: its Pause, its halt as declared (a provider limit's
 * included, with its wake time), or its latest line. Its counts are its open
 * cards and the Desk's moves over that project's work items.
 */
import { wakesLabel, type NeedsYou } from "../lib/attention";
import type { AgentMessage, ControllerSessionView, OpenSessionHalt, UserWordsView } from "../lib/bindings";
import { haltStanding, haltWords, openCards } from "../lib/standing";
import { parseUtcMs } from "../lib/time";
import type { Card } from "./cards";
import type { Member, Move, WorkItem } from "./model";
import { plainLine } from "./plainLine";

export type Counts = Record<Move, number>;

/** Where a station stands, from its record. `resting` is a halt nobody asked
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
  /** One line: the Pause, the halt as declared, or the latest line. */
  line: string;
  /** The halt the backend records for it, if any. */
  halt: OpenSessionHalt | null;
  /** That halt as every Relay surface says it (`lib/standing.ts`). */
  haltWords: string | null;
  yours: StationYours;
  counts: Counts;
}

/** Is a temporary halt still ahead of its wake? */
export const wakesLater = (h: Pick<OpenSessionHalt, "wake_at">, now: number) =>
  !!h.wake_at && parseUtcMs(h.wake_at) > now;

/** `14:05`, or with its day when that is not today, on the user's clock. */
function clockLabel(iso: string, now: number): string {
  const t = new Date(parseUtcMs(iso));
  const hm = `${String(t.getHours()).padStart(2, "0")}:${String(t.getMinutes()).padStart(2, "0")}`;
  if (t.toDateString() === new Date(now).toDateString()) return hm;
  return `${t.toLocaleString("en-US", { month: "short" })} ${t.getDate()} ${hm}`;
}

/** What a station says: its open cards first, then a Pause, then its halt (as
 *  declared, with its wake time while it is ahead), then its latest line. A
 *  Driver whose ring stopped by itself says since when it is at rest and what
 *  was last said, never the ring's own words for stopping. */
export function stationLine(
  halt: OpenSessionHalt | null,
  paused: boolean,
  lastMessage: string | null,
  now: number,
  openCards = 0,
): { state: StationState; line: string } {
  const said = lastMessage ? plainLine(lastMessage) : "";
  const cards = openCards > 0 ? `${openCards} open card${openCards === 1 ? "" : "s"}` : null;
  const line = (...parts: (string | null)[]) => [cards, ...parts].filter(Boolean).join(" · ");
  const waking = !!halt && wakesLater(halt, now);
  const halted = !halt
    ? null
    : waking
      ? `Halted · ${wakesLabel(halt.wake_at!, now)} — ${plainLine(halt.reason)}`
      : halt.at_rest
        ? `At rest since ${clockLabel(halt.declared_at, now)}${said ? ` — ${said}` : ""}`
        : `Halted — ${plainLine(halt.reason)}`;
  if (paused) return { state: "paused", line: line("Paused", halted) };
  if (halt) return { state: waking ? "waking" : halt.at_rest ? "resting" : "halted", line: line(halted) };
  return { state: "open", line: line(said || (cards ? null : "nothing said yet")) };
}

/** What a station's "Yours" stands for, counted as the headline counts it: its
 *  open cards, its project's sessions and tasks on the user's move that carry
 *  no card (each one, also beside another with a card in the same item), and
 *  the Driver's own halt when that is the user's move and has no card. */
export interface StationYours {
  cards: Card[];
  members: Member[];
  ownHalt: boolean;
}

export function stationYours(input: {
  sessionId: string;
  project: string | null | undefined;
  needs: NeedsYou | undefined;
  cards: Card[];
  items: WorkItem[];
}): StationYours {
  const { sessionId, project, needs, items } = input;
  const mine = typeof project === "string" ? items.filter((i) => i.project === project).flatMap((i) => i.members) : [];
  return {
    cards: stationCards(input.cards, stationSessions({ sessionId, project }, items)),
    members: mine.filter((m) => m.move === "yours" && (m.kind === "task" || m.cards === 0)),
    ownHalt: openCards(needs) === 0 && haltStanding(needs, true) === "yours",
  };
}

/** A station's counts: its {@link stationYours}, and its project's other
 *  items. Without a named project there are no items, only its own cards. */
export function countsOf(yours: StationYours, items: WorkItem[], project: string | null | undefined): Counts {
  const counts: Counts = {
    yours: yours.cards.length + yours.members.length + (yours.ownHalt ? 1 : 0),
    watching: 0,
    parked: 0,
  };
  if (typeof project !== "string") return counts;
  for (const i of items) if (i.project === project && i.move !== "yours") counts[i.move] += 1;
  return counts;
}

/** Stations in project order (named projects by name, then "No project",
 *  then those still being read), then by title. */
export function stations(input: {
  controllers: ControllerSessionView[];
  sessions: { id: string; title: string; last_message: string | null }[];
  projectOf: Record<string, string | null | undefined>;
  halts: OpenSessionHalt[];
  /** What waits, per session (`needsYouBySession`). */
  needs: Record<string, NeedsYou>;
  /** Every open card, in the queue's order. */
  cards: Card[];
  paused: (sessionId: string) => boolean;
  items: WorkItem[];
  now: number;
}): Station[] {
  const { controllers, sessions, projectOf, halts, needs, cards, paused, items, now } = input;
  const rank = (p: string | null | undefined) => (typeof p === "string" ? 0 : p === null ? 1 : 2);
  return controllers
    .flatMap((c): Station[] => {
      const s = sessions.find((x) => x.id === c.session_id);
      // A Driver read can name a session the session list has not caught up
      // with yet; it is tuned in on the next read, never guessed.
      if (!s) return [];
      const halt = halts.find((h) => h.session_id === c.session_id) ?? null;
      const project = projectOf[c.session_id];
      const yours = stationYours({ sessionId: c.session_id, project, needs: needs[c.session_id], cards, items });
      return [
        {
          sessionId: c.session_id,
          title: s.title,
          project,
          slugs: c.slugs,
          ...stationLine(halt, paused(c.session_id), s.last_message, now, yours.cards.length),
          halt,
          haltWords: haltWords(needs[c.session_id], true, now),
          yours,
          counts: countsOf(yours, items, project),
        },
      ];
    })
    .sort(
      (a, b) =>
        rank(a.project) - rank(b.project) ||
        (a.project ?? "").localeCompare(b.project ?? "") ||
        a.title.localeCompare(b.title),
    );
}

/** Projects with work on the Desk and no Driver session open. Empty while a
 *  station's project is still being read (it may be one of them). */
export function uncovered(items: WorkItem[], list: Station[]): string[] {
  if (list.some((s) => s.project === undefined)) return [];
  const covered = new Set(list.map((s) => s.project));
  const out: string[] = [];
  for (const i of items) {
    if (typeof i.project === "string" && !covered.has(i.project) && !out.includes(i.project)) out.push(i.project);
  }
  return out;
}

/** The sessions a station answers for: itself, and the Desk sessions of its
 *  project once that project is named. */
export function stationSessions(station: Pick<Station, "sessionId" | "project">, items: WorkItem[]): Set<string> {
  const ids = new Set([station.sessionId]);
  if (typeof station.project !== "string") return ids;
  for (const i of items) {
    if (i.project !== station.project) continue;
    for (const m of i.members) if (m.kind === "session") ids.add(m.id);
  }
  return ids;
}

/** A station's open cards, in the queue's order. */
export const stationCards = (cards: Card[], sessions: Set<string>) => cards.filter((c) => sessions.has(c.session_id));

/** One line of a Driver's chat: the user's own recorded words, or a Driver's. */
export interface ChatRow {
  id: number;
  at: string;
  /** `null` for the user; the Driver participant's slug otherwise. */
  slug: string | null;
  text: string;
}

/**
 * The radio's chat: the user's words FROM the backend's record of them (a
 * `user`-origin channel row is not always the user — host notices, plugin
 * sends and a gate's output post as `user` too, and a gate answer's row can
 * carry the command's output under the words), and the Driver participants'
 * prose rows. Everything else is the whole session's, one link away.
 *
 * Both reads are newest-first windows; where one was cut, rows older than
 * its oldest are dropped from the other too, so a gap in one is never shown
 * as silence. `cut` says older rows exist.
 */
export function chatRows(
  words: UserWordsView[],
  wordsLimit: number,
  messages: AgentMessage[],
  messagesLimit: number,
  slugs: string[],
): { rows: ChatRow[]; cut: boolean } {
  const wordsCut = words.length >= wordsLimit;
  const messagesCut = messages.length >= messagesLimit;
  const minId = (ids: number[]) => (ids.length ? Math.min(...ids) : -Infinity);
  const from = Math.max(
    wordsCut ? minId(words.map((w) => w.message_id)) : -Infinity,
    messagesCut ? minId(messages.map((m) => m.id)) : -Infinity,
  );
  const rows: ChatRow[] = [
    ...words.map((w) => ({ id: w.message_id, at: w.created_at, slug: null, text: w.text })),
    ...messages
      .filter((m) => m.kind === "text" && slugs.includes(m.author))
      .map((m) => ({ id: m.id, at: m.created_at, slug: m.author, text: m.content })),
  ]
    .filter((r) => r.id >= from)
    .sort((a, b) => a.id - b.id);
  return { rows, cut: wordsCut || messagesCut };
}
