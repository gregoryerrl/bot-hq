/**
 * The one reading of what Relay's frame, its Desk, its projects and Day stand
 * on: the registered projects with what belongs to each, what waits on the
 * user, and what gave no answer. Read once for the whole window, so that no two
 * of its surfaces can count apart, and a halt is noted wherever the user is.
 */
import { createContext, useContext, useEffect, useRef, type ReactNode } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useNow } from "../hooks/useNow";
import { isLocked, useActivityStore } from "../stores/activity";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionProjectInfo } from "../lib/bindings";
import { runtimeFor } from "../stores/runtime";
import { driverState, type DriverState } from "./driverWords";
import type { Member } from "./model";
import { keptPlaces, places, stillOwned, type Place } from "./places";
import { ownerOf, useRegistry } from "./projectContract";
import type { Undriven } from "./stations";
import { useCritical, useDesk, useOpenItems, useRuntimes, useStuckDrivers, type CriticalRead, type Desk, type ItemsRead } from "./useRelayData";
import { noteHalts, useDriverWakes } from "./useDriverWakes";

export interface Workspace {
  desk: Desk;
  critical: CriticalRead;
  docs: ItemsRead;
  registry: ReturnType<typeof useRegistry>;
  /** What was read at least once, so that there are places to draw. */
  stood: boolean;
  /** One for each registered project, in the registry's order. Before the
   *  reads have answered, only its name and its Driver are known. */
  list: Place[];
  /** What belongs to no registered project. */
  rest: Undriven | null;
  /** Sessions whose project could not be read: they stand in no place. */
  unread: Member[];
  /** The reads that gave no answer, by name: while there is one, nothing is
   *  said to be quiet, ready or none. */
  missing: string[];
  /** A read that has not answered yet. */
  reading: boolean;
  /** Asks again for everything that failed. */
  retry: () => void;
  working: (sessionId: string) => boolean;
  /** How a project's Driver stands, in a few words. */
  stateOf: (place: Place) => DriverState;
  /** Whether something that could say that a project is not well gave no
   *  answer: a read that is about all of them, or a Driver of its own. */
  unsure: (project: string | null) => boolean;
  /** The project that owns a session: `null` is no registered one, `undefined`
   *  is not read. */
  owner: (sessionId: string) => string | null | undefined;
  now: number;
}

const WorkspaceContext = createContext<Workspace | null>(null);

export function useWorkspace(): Workspace {
  const read = useContext(WorkspaceContext);
  if (!read) throw new Error("no workspace around this page");
  return read;
}

/** Whether everything a count rests on has answered. */
export const isWhole = (w: Pick<Workspace, "missing" | "reading" | "stood">) => w.stood && !w.reading && w.missing.length === 0;

/** Whether a Driver can be said to be well: also what stops one was read. What
 *  gave no answer of one Driver alone is its own project's (`unsure`). */
const sawAll = (w: Pick<Workspace, "missing" | "reading" | "stood" | "critical">) =>
  isWhole(w) && !w.critical.pending && !w.critical.failed;

/**
 * The project that owns a session, open or closed: a closed one is in no list
 * here, so it is asked for. `failed`: it could not be read.
 */
export function useOwner(sessionId: string | undefined) {
  const { owner: known, registry } = useWorkspace();
  const { projects, read: list } = registry;
  const open = sessionId === undefined ? undefined : known(sessionId);
  const info = useTauriQuery<SessionProjectInfo>(
    "get_session_project_info",
    { sessionId },
    { enabled: sessionId !== undefined && open === undefined && list.data !== undefined },
  );
  const asked = sessionId !== undefined && list.data && info.data ? ownerOf(projects, sessionId, info.data.project) : undefined;
  return {
    owner: open === undefined ? asked : open,
    failed: list.data ? open === undefined && info.isError : list.isError,
    retry: () => void (list.data ? info.refetch() : list.refetch()),
  };
}

/** Draws `children` over one {@link Workspace}. */
export function WorkspaceProvider({ children }: { children: ReactNode }) {
  return <WorkspaceContext.Provider value={useReadWorkspace()}>{children}</WorkspaceContext.Provider>;
}

function useReadWorkspace(): Workspace {
  const client = useQueryClient();
  const registry = useRegistry();
  const desk = useDesk(registry.projects);
  const stuck = useStuckDrivers();
  const critical = useCritical(desk, stuck);
  const docs = useOpenItems();
  const activity = useActivityStore((s) => s.bySession);
  const busy = useActivityStore((s) => s.busyBySession);
  const starts = useActivityStore((s) => s.startedBySession);
  const now = useNow(30_000);
  const wakes = useDriverWakes({ ...desk, now });
  const working = (id: string) => isLocked(activity[id], busy[id]);
  const runtimes = useRuntimes();
  useEffect(() => noteHalts(desk.halts), [desk.halts]);

  const reads = [["the projects", registry.read] as const, ...desk.allReads, ["the documents for you", docs] as const];
  const missing = [...new Set(reads.filter(([, r]) => r.isError).map(([name]) => name))];
  const reading = reads.some(([, r]) => r.isPending);
  // Nothing is placed from a read that is under way: what belongs to a session
  // that has just come would pass through "no project". What stood stays.
  const stands = useRef<Pick<Workspace, "list" | "rest" | "unread"> | null>(null);
  // One that never answered leaves nothing to draw, or draws a count that is
  // none; one that answered before is drawn as it was, and named.
  const drawable = !reading && registry.read.data !== undefined && !desk.waitReads.some(([, r]) => r.isError);
  if (drawable) {
    stands.current = places({
      projects: registry.projects,
      sessions: desk.sessions,
      controllers: desk.controllers,
      halts: desk.halts,
      needs: desk.needs,
      cards: desk.cards,
      docs: docs.items ?? [],
      paused: (id) => activity[id] === "paused",
      turn: (id) => (working(id) && starts[id]) || {},
      wakes,
      items: desk.items,
      now,
    });
  }
  const bare = () =>
    places({
      projects: registry.projects, sessions: [], controllers: [], halts: [], needs: {}, cards: [], docs: [],
      paused: () => false, turn: () => ({}), items: [], now,
    });
  // Without the registry no project is known, which is not "no project".
  const owner = (id: string) => (registry.read.data ? ownerOf(registry.projects, id, desk.projectOf[id]) : undefined);
  const standing = () => {
    if (!stands.current) return { ...bare(), rest: null };
    if (drawable) return stands.current;
    const { list, rest, unread } = stands.current;
    return { list: keptPlaces(list, bare().list, owner), rest: rest && stillOwned(rest, owner), unread };
  };
  const stood = stands.current !== null;
  const whole = sawAll({ stood, reading, missing, critical });
  const unreadAt = (project: string | null) => critical.unsure.some((id) => owner(id) === project);
  return {
    desk,
    critical,
    docs,
    registry,
    stood,
    ...standing(),
    missing,
    reading,
    retry: () => void client.refetchQueries({ type: "active", predicate: (q) => q.state.status === "error" }),
    working,
    stateOf: (place) => {
      const id = place.driverId ?? "";
      return driverState(place, {
        run: runtimeFor(runtimes, id),
        stuck: stuck.data?.find((s) => s.session_id === id),
        working: working(id),
        whole,
        unsure: unreadAt(place.project),
        now,
      });
    },
    unsure: (project) => !whole || unreadAt(project),
    owner,
    now,
  };
}
