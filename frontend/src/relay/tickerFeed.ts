import { create } from "zustand";
import type { AgentMessage } from "../lib/bindings";

/**
 * The ticker's feed: the backend events Relay has seen since it opened, as
 * one plain line each. Nothing is stored beyond this window's memory, and
 * nothing is read back from the record — the ticker says what happened
 * while you looked, not the history (that is the Log station, a later slice).
 */

/** The event that carries the chats' new rows, several a second at times. */
export const MESSAGES = "agent:messages:batch";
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
  // A halt, or a ring that stopped by itself and reads "at rest" at its
  // station: the event does not say which.
  "session:awaiting_user": "stopped",
  // This event carries no session, so its line reads on its own.
  "session:halt_cleared": "a session's halt ended",
  "session:phase_changed": "moved to another phase",
  "session:findings_changed": "a review finding was filed or settled",
  "session:doc_changed": "a document was written",
  "session:participant_changed": "participants changed",
  "native:changed": "a planner task changed",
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

/** The project a payload names (`native:changed`). */
export function projectOf(payload: unknown): string | null {
  const project = payload && typeof payload === "object" ? (payload as Record<string, unknown>)["project"] : null;
  return typeof project === "string" && project ? project : null;
}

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

interface TickerStore {
  events: TickerEvent[];
  push: (kind: string, payload: unknown, at?: number) => void;
  reset: () => void;
}

let nextId = 1;

export const useTicker = create<TickerStore>((set) => ({
  events: [],
  push: (kind, payload, at = Date.now()) => {
    const label = TICKER_EVENTS[kind];
    if (!label) return;
    const e: TickerEvent = { id: nextId++, at, kind, label, sessionId: sessionOf(payload), project: projectOf(payload) };
    set((s) => ({ events: [...s.events, e].slice(-TICKER_KEEP) }));
  },
  reset: () => set({ events: [] }),
}));
