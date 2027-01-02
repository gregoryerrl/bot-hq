import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import type { OpenSessionHalt, WatchView } from "../lib/bindings";
import { HALT_REFRESH_MS } from "../hooks/useSessionHalts";
import { parseUtcMs } from "../lib/time";
import { isLocked, useActivityStore } from "../stores/activity";
import { parseCondition } from "./RadioWatches";
import { useRuntimes, type Desk } from "./useRelayData";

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

/** When a watch of its own wakes each Driver at rest, for its project and
 *  for Agents: only where nothing holds the wake back, which a Pause, a Driver's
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
