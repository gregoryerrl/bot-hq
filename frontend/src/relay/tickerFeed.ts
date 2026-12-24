import { create } from "zustand";

/**
 * The ticker's feed: the backend events Relay has seen since it opened, as
 * one plain line each. Nothing is stored beyond this window's memory, and
 * nothing is read back from the record — the ticker says what happened
 * while you looked, not the history (that is the Log station, a later slice).
 */

/** The events the ticker follows, and how each reads. */
export const TICKER_EVENTS: Readonly<Record<string, string>> = {
  "session:created": "session opened",
  "session:closed": "session closed",
  "session:pending_choice": "a card is waiting",
  // Answered, withdrawn and superseded cards all emit this event, and its
  // payload does not say which: the line says only that the card left.
  "session:choice_resolved": "a card left the queue",
  "session:awaiting_user": "halted",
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
