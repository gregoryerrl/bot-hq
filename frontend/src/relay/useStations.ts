import { useEffect, useRef } from "react";
import type { OpenSessionHalt } from "../lib/bindings";
import { useNow } from "../hooks/useNow";
import { isLocked, useActivityStore } from "../stores/activity";
import { noDriver, stations, type Station, type Undriven } from "./stations";
import { readState, useSessionProjects, useStationDocs, type Desk } from "./useRelayData";

/** How many of a session's halts are kept once they are released. */
const HALTS_KEPT = 20;

/** The halts this window has seen stand, by session, the oldest first. The
 *  backend's reads keep only the one that stands, and a halt that no Driver
 *  declared has no call in the chat: its words would go with the answer. */
export const haltsSeen = new Map<string, OpenSessionHalt[]>();

function note(standing: OpenSessionHalt[]) {
  for (const h of standing) {
    const seen = (haltsSeen.get(h.session_id) ?? []).filter((s) => s.declared_at !== h.declared_at);
    haltsSeen.set(h.session_id, [...seen, h].slice(-HALTS_KEPT));
  }
}

/**
 * The stations over the Desk's reads, for the radio and for Day: one list, so
 * the two cannot count a Driver's cards apart.
 *
 * Nothing is drawn from partial reads: a station's counts rest on the Desk's
 * reads, its name on its project's. A read that starts later (a new session's
 * project) leaves the stations as they last stood (`stood`: they did), so what
 * is open and typed in the tuned one stays.
 */
export function useStations(desk: Desk) {
  const docs = useStationDocs();
  const { projectOf, reads } = useSessionProjects(desk.controllers.map((c) => c.session_id));
  const activity = useActivityStore((s) => s.bySession);
  const busyFlags = useActivityStore((s) => s.busyBySession);
  const starts = useActivityStore((s) => s.startedBySession);
  const now = useNow(30_000);
  // The message box's rule (`useWorking`): the one word for a session's state
  // can say that it waits while its turn still runs.
  const working = (id: string) => isLocked(activity[id], busyFlags[id]);
  const state = desk.reads.state !== "ready" ? desk.reads : readState(reads);
  useEffect(() => note(desk.halts), [desk.halts]);
  const stood = useRef<{ list: Station[]; rest: Undriven | null } | null>(null);
  if (state.state === "ready") {
    const list = stations({
      controllers: desk.controllers,
      sessions: desk.sessions,
      projectOf,
      halts: desk.halts,
      needs: desk.needs,
      cards: desk.cards,
      docs: docs.items ?? [],
      paused: (id) => activity[id] === "paused",
      turn: (id) => (working(id) ? (starts[id] ?? {}) : null),
      items: desk.items,
      driverOf: desk.driverOf,
      now,
    });
    stood.current = { list, rest: noDriver(desk.items, list, desk.driverOf, desk.cards, docs.items ?? []) };
  }
  const { list, rest } = stood.current ?? { list: [], rest: null };
  return { state, stood: stood.current !== null, list, rest, docs, working, now };
}
