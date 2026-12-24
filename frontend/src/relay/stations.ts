/**
 * The Driver radio, as a pure function of the backend's reads. A station is
 * an open session that holds application control (`list_controller_sessions`),
 * named by its project (`get_session_project_info`). What a station says is
 * the session's record: its Pause, its halt as declared (a provider limit's
 * included, with its wake time), or its latest line. Its counts are the
 * Desk's moves over that project's work items.
 */
import { wakesLabel } from "../lib/attention";
import type { AgentMessage, ControllerSessionView, OpenSessionHalt, UserWordsView } from "../lib/bindings";
import { parseUtcMs } from "../lib/time";
import type { Card } from "./cards";
import type { Move, WorkItem } from "./model";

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
  counts: Counts;
}

const firstLine = (s: string) => s.split("\n").find((l) => l.trim())?.trim() ?? "";

/** Is a temporary halt still ahead of its wake? */
export const wakesLater = (h: Pick<OpenSessionHalt, "wake_at">, now: number) =>
  !!h.wake_at && parseUtcMs(h.wake_at) > now;

/** What a station says: a Pause first, then its halt (as declared, with its
 *  wake time while it is ahead, "at rest" when the ring stopped by itself),
 *  then its latest line. */
export function stationLine(
  halt: OpenSessionHalt | null,
  paused: boolean,
  lastMessage: string | null,
  now: number,
): { state: StationState; line: string } {
  const halted = halt
    ? wakesLater(halt, now)
      ? `Halted · ${wakesLabel(halt.wake_at!, now)} — ${firstLine(halt.reason)}`
      : `${halt.at_rest ? "At rest" : "Halted"} — ${firstLine(halt.reason)}`
    : null;
  if (paused) return { state: "paused", line: halted ? `Paused · ${halted}` : "Paused" };
  if (halt) return { state: wakesLater(halt, now) ? "waking" : halt.at_rest ? "resting" : "halted", line: halted! };
  return { state: "open", line: (lastMessage && firstLine(lastMessage)) || "nothing said yet" };
}

/** The moves of a project's work items. A project not yet named counts nothing. */
export function countsOf(items: WorkItem[], project: string | null | undefined): Counts {
  const counts: Counts = { yours: 0, watching: 0, parked: 0 };
  if (typeof project !== "string") return counts;
  for (const i of items) if (i.project === project) counts[i.move] += 1;
  return counts;
}

/** Stations in project order (named projects by name, then "No project",
 *  then those still being read), then by title. */
export function stations(input: {
  controllers: ControllerSessionView[];
  sessions: { id: string; title: string; last_message: string | null }[];
  projectOf: Record<string, string | null | undefined>;
  halts: OpenSessionHalt[];
  paused: (sessionId: string) => boolean;
  items: WorkItem[];
  now: number;
}): Station[] {
  const { controllers, sessions, projectOf, halts, paused, items, now } = input;
  const rank = (p: string | null | undefined) => (typeof p === "string" ? 0 : p === null ? 1 : 2);
  return controllers
    .flatMap((c): Station[] => {
      const s = sessions.find((x) => x.id === c.session_id);
      // A Driver read can name a session the session list has not caught up
      // with yet; it is tuned in on the next read, never guessed.
      if (!s) return [];
      const halt = halts.find((h) => h.session_id === c.session_id) ?? null;
      const project = projectOf[c.session_id];
      return [
        {
          sessionId: c.session_id,
          title: s.title,
          project,
          slugs: c.slugs,
          ...stationLine(halt, paused(c.session_id), s.last_message, now),
          halt,
          counts: countsOf(items, project),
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
export function stationSessions(station: Station, items: WorkItem[]): Set<string> {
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
