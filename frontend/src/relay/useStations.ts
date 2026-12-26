import { useRef } from "react";
import { useNow } from "../hooks/useNow";
import { isLocked, useActivityStore } from "../stores/activity";
import { noDriver, stations, type Station, type Undriven } from "./stations";
import { readState, useSessionProjects, useStationDocs, type Desk } from "./useRelayData";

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
  const now = useNow(30_000);
  const state = desk.reads.state !== "ready" ? desk.reads : readState(reads);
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
      items: desk.items,
      driverOf: desk.driverOf,
      now,
    });
    stood.current = { list, rest: noDriver(desk.items, list, desk.driverOf, desk.cards, docs.items ?? []) };
  }
  const { list, rest } = stood.current ?? { list: [], rest: null };
  // The message box's rule (`useWorking`): the one word for a session's state
  // can say that it waits while its turn still runs.
  const working = (id: string) => isLocked(activity[id], busyFlags[id]);
  return { state, stood: stood.current !== null, list, rest, docs, working, now };
}
