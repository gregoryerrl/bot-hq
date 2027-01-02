import { useInfiniteQuery, useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useMemo, useRef } from "react";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { useNow } from "../hooks/useNow";
import { HALT_REFRESH_MS, useSessionHalts } from "../hooks/useSessionHalts";
import { useTauriQuery } from "../hooks/useInvoke";
import { needsYouBySession, type NeedsYou } from "../lib/attention";
import { docsCount, haltStanding, haltWordsBeside, openCards, waitingOf, type DocsCount, type Waiting } from "../lib/standing";
import type {
  ActionItemView,
  ActionItemsCursor,
  ActionItemsPageView,
  AgentMessage,
  Board,
  ControllerSessionView,
  NativeProjectView,
  OpenSessionHalt,
  ProjectView,
  RestartTroubleView,
  SessionDriverView,
  SessionInfo,
  SessionPause,
  SessionProjectInfo,
  SessionTrayView,
  StuckDriverView,
  TaskDriverView,
} from "../lib/bindings";
import { isLocked, useActivityStore } from "../stores/activity";
import { useHealthStore } from "../stores/health";
import { runtimeFor, type SessionRuntime } from "../stores/runtime";
import { onlyYouWords, queueOrder, type Card } from "./cards";
import { criticalRows, unreadDrivers, type Critical } from "./critical";
import { onDesk, sessionMember, taskMember, workItems, type Member, type WorkItem } from "./model";
import { pauseWords } from "./pauseWords";
import type { Registered } from "./projectContract";
import { silentSince } from "./silence";
import { saysSomething, taskKey, type DriverOf } from "./stations";

/** Whether the reads a count rests on have answered. */
export type ReadState = { state: "loading" } | { state: "failed"; what: string[] } | { state: "ready" };

type Q = { isPending: boolean; isError: boolean };

/** Folds named reads into one state: failed if any failed, loading if any is
 *  still pending, ready only when every one answered. */
export function readState(reads: [string, Q][]): ReadState {
  const failed = reads.filter(([, q]) => q.isError).map(([name]) => name);
  if (failed.length) return { state: "failed", what: failed };
  if (reads.some(([, q]) => q.isPending)) return { state: "loading" };
  return { state: "ready" };
}

/**
 * What each open session waits on — the same two reads (`list_pending_tray`,
 * `list_session_halts`) and the same first derivation as the classic bell and
 * dashboard; whose move it is comes from `lib/standing.ts` on top. The query
 * keys are the classic ones, so `Providers`' invalidations refresh Relay too.
 * The runtime snapshot adds whether a wake time can fire (`wakeWaits`): until
 * it has answered, no wake is promised.
 */
export function useNeeds() {
  const runtimeRead = useRuntimes();
  const runtime = runtimeRead.data;
  const tray = useTauriQuery<SessionTrayView[]>("list_pending_tray", {});
  const haltRead = useSessionHalts();
  const pending = tray.data;
  const halts = haltRead.data;
  const now = useNow(30_000);
  const derived = useMemo(() => {
    const rows = pending ?? [];
    const bySession: Record<string, NeedsYou> = needsYouBySession(rows, halts ?? [], now);
    for (const [id, needs] of Object.entries(bySession)) {
      if (!needs.wakesAt) continue;
      const run = runtime?.find((r) => r.session_id === id);
      needs.wakeWaits = !run || run.activity === "paused";
    }
    return { pending: rows, halts: halts ?? [], bySession, now };
  }, [pending, halts, now, runtime]);
  return {
    ...derived,
    runtimeRead,
    reads: [
      ["the tray", tray],
      ["the halts", haltRead],
    ] as [string, Q][],
  };
}

/** How often Relay re-reads the runtime snapshot besides on every live
 *  activity or health event: a runtime that stops, or an event that was
 *  missed, sends nothing else. */
export const RUNTIME_REFRESH_MS = 15_000;

/** The runtime snapshot, the one source of what a runtime does; a live
 *  activity, Pause or health event only says when to re-read it (EYES,
 *  ae9a49bb). */
export function useRuntimes() {
  const read = useTauriQuery<SessionRuntime[]>("get_session_runtime", {}, { refetchInterval: RUNTIME_REFRESH_MS });
  const activity = useActivityStore((s) => s.bySession);
  const pauseDetail = useActivityStore((s) => s.pauseDetailBySession);
  const health = useHealthStore((s) => s.bySession);
  const attention = useHealthStore((s) => s.attentionBySession);
  const { refetch } = read;
  useEffect(() => {
    void refetch();
  }, [activity, pauseDetail, health, attention, refetch]);
  return read;
}

/** Since when each session's runtime is silent, as this window heard it. */
export function useSilences(): Record<string, number> {
  const health = useHealthStore((s) => s.bySession);
  const since = useHealthStore((s) => s.sinceBySession);
  return silentSince(health, since);
}

/** What is critical (`critical.ts`), and which of its reads gave no answer:
 *  while one did not, an empty list does not mean that nothing is. */
export function useCritical(desk: Desk): Critical {
  const runtimes = useRuntimes();
  const stuck = useTauriQuery<StuckDriverView[]>("list_stuck_drivers", {}, { refetchInterval: HALT_REFRESH_MS });
  const restart = useTauriQuery<RestartTroubleView | null>("get_restart_trouble", {}, { refetchInterval: HALT_REFRESH_MS });
  const now = useNow(30_000);
  const reads: [string, Q][] = [
    ...desk.waitReads,
    ["which Driver directs each session", desk.direction],
    ["the runtimes", runtimes],
    ["which Driver can go on", stuck],
    ["the last restart", restart],
  ];
  const input = {
    sessions: desk.sessions,
    cards: desk.cards,
    runtime: runtimes.data ?? [],
    drivers: new Set(desk.controllers.map((c) => c.session_id)),
    driverOf: desk.direction.known ? desk.driverOf : undefined,
    stuck: stuck.data ?? [],
    needs: desk.needs,
    restart: restart.data ?? null,
    now,
  };
  return {
    rows: criticalRows(input),
    unread: [...reads.filter(([, r]) => r.isError).map(([name]) => name), ...unreadDrivers(input)],
    pending: reads.some(([, r]) => r.isPending),
  };
}

/** The open sessions that hold application control (the Drivers). */
export function useControllers() {
  const read = useTauriQuery<ControllerSessionView[]>("list_controller_sessions", {});
  return { controllers: read.data ?? [], read };
}

/** The open or the done FOR YOU documents of the open sessions, last written
 *  first, a page at a time. */
export function useDocPages(done: boolean) {
  return useInfiniteQuery({
    queryKey: ["list_action_items", { done }],
    initialPageParam: null as ActionItemsCursor | null,
    queryFn: ({ pageParam }) => invoke<ActionItemsPageView>("list_action_items", { before: pageParam, done, limit: null }),
    getNextPageParam: (last) => last.next ?? undefined,
  });
}

/** How many of them wait on the user, on any page: the one number the Day
 *  tab, Day's heading and the Desk show; `said` as the headline takes it. A
 *  closed session's documents are not in it. */
export function useOpenDocs(): { count: number | undefined; failed: boolean; said: DocsCount } {
  const read = useDocPages(false);
  const count = read.data?.pages[0]?.open_count;
  return { count, failed: read.isError, said: docsCount(count, read.isError) };
}

/** How many open documents the stations look through; the backend's most. */
export const STATION_DOCS_MAX = 200;

/** Every open FOR YOU document in one read, for the stations: `items` is
 *  `undefined` until it answered, `cut` says that there are more. */
export interface StationDocsRead {
  items: ActionItemView[] | undefined;
  cut: boolean;
  failed: boolean;
}

export function useStationDocs(): StationDocsRead {
  const read = useTauriQuery<ActionItemsPageView>("list_action_items", { before: null, done: false, limit: STATION_DOCS_MAX });
  return { items: read.data?.items, cut: !!read.data?.next, failed: read.isError };
}

/** The most one page of them holds. */
const ITEMS_PAGE = 200;

/** Every open FOR YOU document, on however many pages. */
export interface ItemsRead {
  /** Those read so far; `undefined` before the first page. */
  items: ActionItemView[] | undefined;
  /** There are more, and they are not read: `items` is no total. */
  cut: boolean;
  isPending: boolean;
  isError: boolean;
}

export function useOpenItems(): ItemsRead {
  const read = useInfiniteQuery({
    queryKey: ["list_action_items", { every: true }],
    initialPageParam: null as ActionItemsCursor | null,
    queryFn: ({ pageParam }) => invoke<ActionItemsPageView>("list_action_items", { before: pageParam, done: false, limit: ITEMS_PAGE }),
    getNextPageParam: (last) => last.next ?? undefined,
  });
  const { hasNextPage, isFetching, isError, fetchNextPage } = read;
  useEffect(() => {
    if (hasNextPage && !isFetching && !isError) void fetchNextPage();
  }, [hasNextPage, isFetching, isError, fetchNextPage]);
  return {
    items: read.data?.pages.flatMap((p) => p.items),
    cut: hasNextPage,
    // A further page that is under way is not read yet either.
    isPending: read.isPending || (hasNextPage && !isError),
    isError,
  };
}

/** Which open Driver session last instructed each open session, and each planner
 *  task. A Driver's message, its answer and its closing change it, so the
 *  sessions' is read again with the Desk's latest lines, the tasks' with the
 *  planner's changes, and both on the halts' clock: for a grant taken away, and
 *  for a call written down after the change it made. */
function useDirection() {
  const read = useSessionDirection();
  const taskRead = useTaskDirection();
  const driverOf: DriverOf = Object.fromEntries([
    ...(read.data ?? []).map((d) => [d.session_id, d.driver]),
    ...(taskRead.data ?? []).map((d) => [taskKey(d.project, d.task), d.driver]),
  ]);
  const said = (read.data ?? []).filter((d) => d.said && d.said_at);
  return { driverOf, said, read, taskRead };
}

const useSessionDirection = () =>
  useTauriQuery<SessionDriverView[]>("list_session_drivers", {}, { refetchInterval: HALT_REFRESH_MS });

/** The open sessions that an open Driver directs, by their ids. */
export const useDirectedSessions = (): string[] => (useSessionDirection().data ?? []).map((d) => d.session_id);

const useTaskDirection = () =>
  useTauriQuery<TaskDriverView[]>("list_task_drivers", {}, { refetchInterval: HALT_REFRESH_MS });

/** The open Driver session that directs a planner task, by its title;
 *  `undefined` for a task no open Driver instructed, and until it is read. */
export function useTaskDrivers(): (project: string, task: number) => { id: string; title: string } | undefined {
  const drivers = useTaskDirection().data;
  const sessions = useTauriQuery<SessionInfo[]>("list_sessions").data;
  return (project, task) => {
    const id = drivers?.find((d) => d.project === project && d.task === task)?.driver;
    return id === undefined ? undefined : { id, title: sessions?.find((s) => s.id === id)?.title || id };
  };
}

/** Whose move one session is, by the derivation every Relay surface reads. */
export function useStanding(sessionId: string) {
  const { bySession, now, pending, runtimeRead } = useNeeds();
  const { controllers } = useControllers();
  const needs = bySession[sessionId];
  const isDriver = controllers.some((c) => c.session_id === sessionId);
  return {
    runtime: runtimeFor(runtimeRead, sessionId),
    standing: haltStanding(needs, isDriver),
    cards: openCards(needs),
    onlyYou: onlyYouWords(pending, sessionId),
    halt: haltWordsBeside(needs, isDriver, now),
  };
}

/** Each open session's project, one cached read per session; `undefined`
 *  while (or if) the read has not answered. */
export function useSessionProjects(ids: string[]): {
  projectOf: Record<string, string | null | undefined>;
  reads: [string, Q][];
} {
  const results = useQueries({
    queries: ids.map((sessionId) => ({
      queryKey: ["get_session_project_info", { sessionId }],
      queryFn: () => invoke<SessionProjectInfo>("get_session_project_info", { sessionId }),
      staleTime: 60_000,
    })),
  });
  const out: Record<string, string | null | undefined> = {};
  ids.forEach((id, i) => {
    const data = results[i]?.data;
    out[id] = data ? data.project : undefined;
  });
  // Items group by project, so the count waits for these reads too.
  return { projectOf: out, reads: results.map((r, i): [string, Q] => [`the project of ${ids[i]}`, r]) };
}

/** The Pause on record of each session in `ids`, which are paused; `undefined`
 *  while it is not read, `null` when none is stored yet. A Pause is stored a
 *  moment after it is taken: `session:pause_stored` has it read again. */
export function usePauses(ids: string[]): Map<string, SessionPause | null | undefined> {
  const results = useQueries({
    queries: ids.map((sessionId) => ({
      queryKey: ["get_session_pause", { sessionId }],
      queryFn: () => invoke<SessionPause | null>("get_session_pause", { sessionId }),
    })),
  });
  return new Map(ids.map((id, i) => [id, results[i]?.data]));
}

/** A row's project cell: its name, that it has none, or nothing before (or
 *  without) the read's answer. */
export const projectWords = (project: string | null | undefined) =>
  project === undefined ? "" : (project ?? "No project");

/** Every planner project's tasks (`native_tasks` per `native_projects` row). */
export function useNativeBoards(): { boards: Board[]; reads: [string, Q][] } {
  const projects = useTauriQuery<NativeProjectView[]>("native_projects", {});
  const results = useQueries({
    queries: (projects.data ?? []).map((p) => ({
      queryKey: ["native_tasks", { project: p.project }],
      queryFn: () => invoke<Board>("native_tasks", { project: p.project }),
    })),
  });
  return {
    boards: results.flatMap((r) => (r.data ? [r.data] : [])),
    reads: [
      ["the planner's projects", projects],
      ...results.map((r, i): [string, Q] => [`the tasks of ${projects.data?.[i]?.project ?? "a project"}`, r]),
    ],
  };
}

/** How often Relay re-reads while messages arrive (the classic dashboard's
 *  Quickview throttle). */
export const PREVIEW_REFRESH_MS = 2500;

/** Re-reads on `agent:messages:batch` — every batch, or those `matches`
 *  accepts — at most once per `PREVIEW_REFRESH_MS`, with a trailing read for
 *  the tail of a burst: the Desk's latest lines and a Driver's chat stay
 *  current, as the classic dashboard's do. */
export function useBatchRefresh(refetch: () => unknown, matches?: (batch: AgentMessage[]) => boolean) {
  const last = useRef(0);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const onBatch = useCallback((batch: AgentMessage[]) => {
    if (matches && !matches(batch)) return;
    const now = Date.now();
    const since = now - last.current;
    if (since >= PREVIEW_REFRESH_MS) {
      last.current = now;
      void refetch();
    } else if (timer.current === null) {
      timer.current = setTimeout(() => {
        timer.current = null;
        last.current = Date.now();
        void refetch();
      }, PREVIEW_REFRESH_MS - since);
    }
  }, [refetch, matches]);
  useTauriEvent<AgentMessage[]>("agent:messages:batch", onBatch, [onBatch]);
  useEffect(
    () => () => {
      if (timer.current !== null) clearTimeout(timer.current);
    },
    [],
  );
}

export interface Desk {
  items: WorkItem[];
  /** Project names in `list_projects` order, for colours and filters. */
  projects: string[];
  /** What waits on the user, Driver sessions included (they are stations, not
   *  Desk items). */
  waiting: Waiting;
  /** What waits, per session, as `lib/standing.ts` reads it. */
  needs: Record<string, NeedsYou>;
  sessions: SessionInfo[];
  controllers: ControllerSessionView[];
  /** Which open Driver last instructed each session. */
  driverOf: DriverOf;
  /** The read that says it, and whether its last one answered. */
  direction: Q & { known: boolean };
  /** What that Driver last wrote into each, where it wrote anything. */
  said: SessionDriverView[];
  /** Every open card, in queue order. */
  cards: Card[];
  /** Every open session's halt, as the backend records it. */
  halts: OpenSessionHalt[];
  /** Whether the reads the count rests on have all answered. */
  reads: ReadState;
  /** Those of them that say which sessions are open and what waits in each:
   *  with `direction`, all that the critical list needs of the Desk. */
  waitReads: [string, Q][];
  /** All of them, by name. */
  allReads: [string, Q][];
  /** The project read for each session that is no project's Driver. */
  projectOf: Record<string, string | null | undefined>;
}

/** The planner's tasks that stand on the Desk, with whose move each is. */
export const taskMembers = (boards: Board[]): Member[] =>
  boards.flatMap((b) => b.tasks.filter(onDesk).map((t) => taskMember(b.project.project, t)));

/** How many of them wait on the user. */
export const askingIn = (tasks: Member[]): number => tasks.filter((t) => t.move === "yours").length;

const someoneSpoke = (batch: AgentMessage[]) => batch.some(saysSomething);

/** The Desk: every open session but the projects' own Drivers, and every task
 *  that is running, held or waits for the user (`onDesk`), folded into work
 *  items. Without `projects`, every session that holds control is left out. */
export function useDesk(projects?: readonly Registered[]): Desk {
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const { data: projectRows } = useTauriQuery<ProjectView[]>("list_projects");
  const { controllers, read: controllerRead } = useControllers();
  const needs = useNeeds();
  const { bySession, now } = needs;
  const activity = useActivityStore((s) => s.bySession);
  const busy = useActivityStore((s) => s.busyBySession);
  const starts = useActivityStore((s) => s.startedBySession);
  const native = useNativeBoards();
  const docs = useOpenDocs();
  const { driverOf, said, read: directionRead, taskRead } = useDirection();
  const { refetch: readSessions } = sessionRead;
  const { refetch: readDrivers } = directionRead;
  useBatchRefresh(useCallback(() => Promise.all([readSessions(), readDrivers()]), [readSessions, readDrivers]));
  // The Drivers' own last lines come with their list.
  useBatchRefresh(controllerRead.refetch, someoneSpoke);

  // Cheap to derive on each render: a few dozen rows at most.
  const sessions = (sessionRead.data ?? []).filter((s) => !s.archived && !s.closed_at);
  const drivers = new Set(controllers.map((c) => c.session_id));
  const own = projects ? new Set(projects.map((p) => p.driverId)) : drivers;
  const deskSessions = sessions.filter((s) => !own.has(s.id));
  const { projectOf, reads: projectReads } = useSessionProjects(deskSessions.map((s) => s.id));
  const paused = usePauses(deskSessions.map((s) => s.id).filter((id) => activity[id] === "paused"));
  const titleOf = (id: string) => sessions.find((s) => s.id === id)?.title;

  const cards = queueOrder(needs.pending);
  const tasks = taskMembers(native.boards);
  const members: Member[] = [
    ...deskSessions.map((s) => {
      const halt = needs.halts.find((h) => h.session_id === s.id);
      return sessionMember(
        s,
        projectOf[s.id],
        bySession[s.id],
        paused.has(s.id) ? pauseWords(paused.get(s.id), titleOf, now) : null,
        now,
        {
          asked: cards.filter((c) => c.session_id === s.id).map((c) => c.asked_at).sort()[0],
          halted: halt?.declared_at,
          reason: halt?.reason,
        },
        isLocked(activity[s.id], busy[s.id]) ? (starts[s.id] ?? {}) : null,
        drivers.has(s.id),
      );
    }),
    ...tasks,
  ];
  const waitReads: [string, Q][] = [["the sessions", sessionRead], ["the Driver sessions", controllerRead], ...needs.reads];
  const allReads: [string, Q][] = [
    ...waitReads,
    ["which Driver directs each session", directionRead],
    ["which Driver directs each task", taskRead],
    ...native.reads,
    ...projectReads,
  ];
  return {
    items: workItems(members),
    projects: (projectRows ?? []).map((p) => p.name),
    waiting: waitingOf(bySession, drivers, cards.length, askingIn(tasks), docs.said),
    needs: bySession,
    sessions,
    controllers,
    driverOf,
    direction: { isPending: directionRead.isPending, isError: directionRead.isError, known: directionRead.isSuccess },
    said,
    cards,
    halts: needs.halts,
    reads: readState(allReads),
    waitReads,
    allReads,
    projectOf,
  };
}
