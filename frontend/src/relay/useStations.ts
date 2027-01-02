import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef } from "react";
import type { OpenSessionHalt, WatchView } from "../lib/bindings";
import { useNow } from "../hooks/useNow";
import { HALT_REFRESH_MS } from "../hooks/useSessionHalts";
import { parseUtcMs } from "../lib/time";
import { isLocked, useActivityStore } from "../stores/activity";
import { parseCondition } from "./RadioWatches";
import { noDriver, stations, type Station, type Undriven } from "./stations";
import { readState, useRuntimes, useSessionProjects, useStationDocs, type Desk } from "./useRelayData";

/** How many of a session's halts are kept once they are released. */
const HALTS_KEPT = 20;

/** The halts this window has seen stand, by session, the oldest first. The
 *  backend's reads keep only the one that stands, and a halt that no Driver
 *  declared has no call in the chat: its words would go with the answer. */
export const haltsSeen = new Map<string, OpenSessionHalt[]>();

export function noteHalts(standing: OpenSessionHalt[]) {
  for (const h of standing) {
    const seen = (haltsSeen.get(h.session_id) ?? []).filter((s) => s.declared_at !== h.declared_at);
    haltsSeen.set(h.session_id, [...seen, h].slice(-HALTS_KEPT));
  }
}

/** The first set time ahead at which a watch wakes its Driver. */
function nextWake(watches: WatchView[], now: number): string | undefined {
  return watches
    .flatMap((w) => {
      const c = w.wake && !w.ended ? parseCondition(w) : null;
      return c?.kind === "time" && typeof c.at === "string" && parseUtcMs(c.at) > now ? [c.at] : [];
    })
    .sort((a, b) => parseUtcMs(a) - parseUtcMs(b))[0];
}

/** When a watch wakes each of these sessions, on the Watches pane's own read.
 *  No event tells that a watch changed, so it is read like the halts. A read
 *  that failed names no time, whatever an older one said. */
function useWakes(ids: string[], now: number): Record<string, string | undefined> {
  const results = useQueries({
    queries: ids.map((sessionId) => ({
      queryKey: ["list_session_watches", { sessionId }],
      queryFn: () => invoke<WatchView[]>("list_session_watches", { sessionId }),
      refetchInterval: HALT_REFRESH_MS,
    })),
  });
  return Object.fromEntries(
    ids.map((id, i) => {
      const read = results[i];
      return [id, read?.data && !read.isError ? nextWake(read.data, now) : undefined];
    }),
  );
}

/** Does its turn run: the message box's rule (`useWorking`). The one word for a
 *  session's state can say that it waits while its turn still runs. */
function useWorks() {
  const activity = useActivityStore((s) => s.bySession);
  const busy = useActivityStore((s) => s.busyBySession);
  return (id: string) => isLocked(activity[id], busy[id]);
}

/** When a watch of its own wakes each Driver at rest, for a station and for
 *  Agents: only where nothing holds the wake back, which a Pause, a Driver's
 *  hold or an open approval card does. One that does not run is started for it
 *  (`control_conditions.rs`). */
export function useDriverWakes(input: Pick<Desk, "controllers" | "halts" | "needs"> & { now: number }) {
  const runtime = useRuntimes();
  return useDriverWakesFrom(input, runtime);
}

export function useDriverWakesFrom(
  { controllers, halts, needs, now }: Pick<Desk, "controllers" | "halts" | "needs"> & { now: number },
  runtime: ReturnType<typeof useRuntimes>,
) {
  const activity = useActivityStore((s) => s.bySession);
  const working = useWorks();
  const wakeable = halts.filter((h) => {
    const run = runtime.data?.find((r) => r.session_id === h.session_id);
    return (
      h.at_rest &&
      !h.wake_at &&
      !h.driver?.held &&
      // It lists the stored Pauses too: unread, one could stand.
      runtime.isSuccess &&
      run?.activity !== "paused" &&
      activity[h.session_id] !== "paused" &&
      !working(h.session_id) &&
      !needs[h.session_id]?.approvals &&
      controllers.some((c) => c.session_id === h.session_id)
    );
  });
  return useWakes(wakeable.map((h) => h.session_id), now);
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
  const starts = useActivityStore((s) => s.startedBySession);
  const now = useNow(30_000);
  const working = useWorks();
  const wakes = useDriverWakes({ ...desk, now });
  const state = desk.reads.state !== "ready" ? desk.reads : readState(reads);
  useEffect(() => noteHalts(desk.halts), [desk.halts]);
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
      turn: (id) => (working(id) && starts[id]) || {},
      wakes,
      items: desk.items,
      driverOf: desk.driverOf,
      now,
    });
    stood.current = { list, rest: noDriver(desk.items, list, desk.driverOf, desk.cards, docs.items ?? []) };
  }
  const { list, rest } = stood.current ?? { list: [], rest: null };
  return { state, stood: stood.current !== null, list, rest, docs, working, now };
}
