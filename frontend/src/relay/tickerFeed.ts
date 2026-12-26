import { create } from "zustand";
import type { AgentMessage, Board, TaskView } from "../lib/bindings";
import { stoppedWord } from "../lib/standing";

/**
 * The ticker's feed: the backend events Relay has seen since it opened, as
 * one plain line each. Nothing is stored beyond this window's memory, and
 * nothing is read back from the record — the ticker says what happened
 * while you looked, not the history (that is the Log station, a later slice).
 */

/** The event that carries the chats' new rows, several a second at times. */
export const MESSAGES = "agent:messages:batch";
/** The event that something of the planner is to be read again. */
export const PLANNER = "native:changed";
/** How long after it a difference in the tasks is still told as its own. */
export const NAMED_WITHIN_MS = 10_000;
/** The least time an event's line stands before a message's takes its place. */
export const MESSAGE_GAP_MS = 3_000;

/** The events the ticker follows, and how each reads. */
export const TICKER_EVENTS: Readonly<Record<string, string>> = {
  [MESSAGES]: "a new message",
  "session:created": "session opened",
  "session:closed": "session closed",
  "session:pending_choice": "a card is waiting",
  // Answered, withdrawn and superseded cards all emit this event, and its
  // payload does not say which: the line says only that the card left.
  "session:choice_resolved": "a card left the queue",
  // `at rest` where the ring stopped by itself (`labelOf`).
  "session:awaiting_user": stoppedWord(false),
  "session:halt_cleared": "halt ended",
  "session:phase_changed": "moved to another phase",
  "session:findings_changed": "a review finding was filed or settled",
  "session:doc_changed": "a document was written",
  "session:participant_changed": "participants changed",
  // It comes for more than tasks. One whose record differs after it is named
  // by the read that follows it (`nameTasks`).
  [PLANNER]: "something in the planner changed",
  "project:changed": "a project changed",
  "configuration:changed": "the settings changed",
};

export interface TickerEvent {
  id: number;
  /** Epoch ms, when Relay received it. */
  at: number;
  /** The event's name (`session:closed`). */
  kind: string;
  /** What it says, from `TICKER_EVENTS`. */
  label: string;
  /** The session the payload names, when it names one. */
  sessionId: string | null;
  /** The project a planner event names, when it names one; the event says
   *  nothing of the task. */
  project: string | null;
  /** The title of the planner task it turned out to be about. */
  task: string | null;
  /** The card it is about. The event of one that left names nothing else. */
  card: string | null;
}

/** How many lines the ticker keeps. */
export const TICKER_KEEP = 200;

/** The session a payload names: `session_id`, `sessionId`, or a bare id. */
export function sessionOf(payload: unknown): string | null {
  if (typeof payload === "string") return payload.startsWith("s-") ? payload : null;
  if (payload && typeof payload === "object") {
    const p = payload as Record<string, unknown>;
    for (const k of ["session_id", "sessionId"]) {
      if (typeof p[k] === "string" && p[k]) return p[k] as string;
    }
  }
  return null;
}

/** An event's line; `undefined` for one the ticker does not follow. */
const labelOf = (kind: string, payload: unknown): string | undefined =>
  kind === "session:awaiting_user" && (payload as { at_rest?: unknown } | null)?.at_rest === true
    ? stoppedWord(true)
    : TICKER_EVENTS[kind];

/** What a payload names under `key`. */
function named(payload: unknown, key: string): string | null {
  const value = payload && typeof payload === "object" ? (payload as Record<string, unknown>)[key] : null;
  return typeof value === "string" && value ? value : null;
}

/** The project a payload names (`native:changed`). */
export const projectOf = (payload: unknown): string | null => named(payload, "project");

/** The ticker's line for the chats' new rows: of what was written, never of a
 *  tool's traffic, the newest, once the line before has stood long enough. */
export function messageFeed(push: TickerStore["push"]) {
  let newest: AgentMessage | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  /** How long the newest line has still to stand. */
  const left = () => Math.max(0, MESSAGE_GAP_MS - (Date.now() - (useTicker.getState().events.at(-1)?.at ?? 0)));
  const say = () => {
    // An event came while this message waited: it stands its time too.
    if (left() > 0) {
      timer = setTimeout(say, left());
      return;
    }
    timer = null;
    if (newest) push(MESSAGES, { session_id: newest.session_id });
    newest = null;
  };
  return {
    take: (batch: AgentMessage[]) => {
      const said = batch.filter((m) => m.kind === "text").at(-1);
      if (!said) return;
      newest = said;
      if (timer === null) timer = setTimeout(say, left());
    },
    stop: () => {
      if (timer !== null) clearTimeout(timer);
    },
  };
}

/** When a run was looked at, and a start that waits for room: every look writes
 *  them, whatever it saw. */
const LOOKS = new Set(["last_seen_at", "last_alive_at", "last_alive_sight", "model_seen_at", "checks", "next_check_at"]);
const record = (t: TaskView) => JSON.stringify(t, (key, value: unknown) => (LOOKS.has(key) ? undefined : value));

/** The tasks of `now` whose record is not as `before` had it. A project that
 *  was not read before tells nothing; a task that is new in one is named. */
export function changedTasks(before: readonly Board[], now: readonly Board[]): TaskView[] {
  return now.flatMap((board) => {
    const was = before.find((b) => b.project.project === board.project.project);
    if (!was || was === board) return [];
    const old = new Map(was.tasks.map((t) => [t.id, t]));
    return board.tasks.filter((t) => {
      const o = old.get(t.id);
      return !o || (o !== t && record(o) !== record(t));
    });
  });
}

interface TickerStore {
  events: TickerEvent[];
  push: (kind: string, payload: unknown, at?: number) => void;
  /** Names the tasks of `project` whose records differ since the planner's last
   *  event of that project, on that event's line. */
  nameTasks: (project: string, changed: Pick<TaskView, "number" | "title">[], now?: number) => void;
  reset: () => void;
}

let nextId = 1;

export const useTicker = create<TickerStore>((set) => ({
  events: [],
  push: (kind, payload, at = Date.now()) => {
    const label = labelOf(kind, payload);
    if (!label) return;
    const e: TickerEvent = {
      id: nextId++,
      at,
      kind,
      label,
      sessionId: sessionOf(payload),
      project: projectOf(payload),
      task: null,
      card: named(payload, "choice_id"),
    };
    set((s) => ({ events: [...s.events, e].slice(-TICKER_KEEP) }));
  },
  nameTasks: (project, [first, ...more], now = Date.now()) =>
    set(({ events }) => {
      const last = events.filter((e) => e.kind === PLANNER && e.project === project).at(-1);
      if (!first || !last || last.task !== null || now - last.at > NAMED_WITHIN_MS) return {};
      const label = `planner task ${first.number}${more.length > 0 ? ` and ${more.length} more` : ""} changed`;
      return { events: events.map((e) => (e === last ? { ...e, label, task: first.title } : e)) };
    }),
  reset: () => set({ events: [] }),
}));
