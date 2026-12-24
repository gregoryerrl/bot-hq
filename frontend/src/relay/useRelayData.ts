import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useMemo, useRef } from "react";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { useNow } from "../hooks/useNow";
import { useTauriQuery } from "../hooks/useInvoke";
import { needsYou, needsYouBySession, type NeedsYou } from "../lib/attention";
import type {
  AgentMessage,
  Board,
  ControllerSessionView,
  NativeProjectView,
  OpenSessionHalt,
  ProjectView,
  SessionInfo,
  SessionProjectInfo,
  SessionTrayView,
} from "../lib/bindings";
import { useActivityStore } from "../stores/activity";
import { queueOrder, type Card } from "./cards";
import { onDesk, sessionMember, taskMember, workItems, type Member, type WorkItem } from "./model";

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
 * What waits on the user, per open session — the same derivation and the
 * same two reads (`list_pending_tray`, `list_session_halts`) as the classic
 * bell and dashboard, so both shells count alike. The query keys are the
 * classic ones, so `Providers`' tray and halt invalidations refresh Relay too.
 */
export function useNeeds() {
  const tray = useTauriQuery<SessionTrayView[]>("list_pending_tray", {});
  const haltRead = useTauriQuery<OpenSessionHalt[] | null>("list_session_halts", {});
  const pending = tray.data;
  const halts = haltRead.data;
  const now = useNow(30_000);
  const derived = useMemo(() => {
    const rows = pending ?? [];
    const bySession: Record<string, NeedsYou> = needsYouBySession(rows, halts ?? [], now);
    const waiting = Object.keys(bySession).filter((sid) => needsYou(bySession[sid]));
    return { pending: rows, halts: halts ?? [], bySession, waiting, now };
  }, [pending, halts, now]);
  return {
    ...derived,
    reads: [
      ["the tray", tray],
      ["the halts", haltRead],
    ] as [string, Q][],
  };
}

/** The open sessions that hold application control (the Drivers). */
export function useControllers() {
  const read = useTauriQuery<ControllerSessionView[]>("list_controller_sessions", {});
  return { controllers: read.data ?? [], read };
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

/** The projects that have an open Driver session. A Driver whose project has
 *  not been read yet, or that has none, covers nothing. */
export function drivenProjects(
  controllers: ControllerSessionView[],
  projectOf: Record<string, string | null | undefined>,
): Set<string> {
  return new Set(controllers.flatMap((c) => projectOf[c.session_id] ?? []));
}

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
  /** Driver sessions that need the user (they are stations, not Desk items);
   *  one that is only at rest does not. */
  offDesk: number;
  sessions: SessionInfo[];
  controllers: ControllerSessionView[];
  /** Every open card, in queue order. */
  cards: Card[];
  /** Every open session's halt, as the backend records it. */
  halts: OpenSessionHalt[];
  /** Whether the reads the count rests on have all answered. */
  reads: ReadState;
}

/** The Desk: every open non-Driver session and every running or held task,
 *  folded into work items. */
export function useDesk(): Desk {
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const { data: projectRows } = useTauriQuery<ProjectView[]>("list_projects");
  const { controllers, read: controllerRead } = useControllers();
  const needs = useNeeds();
  const { bySession, waiting, now } = needs;
  const activity = useActivityStore((s) => s.bySession);
  const native = useNativeBoards();
  useBatchRefresh(sessionRead.refetch);

  // Cheap to derive on each render: a few dozen rows at most.
  const sessions = (sessionRead.data ?? []).filter((s) => !s.archived && !s.closed_at);
  const drivers = new Set(controllers.map((c) => c.session_id));
  const deskSessions = sessions.filter((s) => !drivers.has(s.id));
  // The Drivers' projects too: whose move a halted session is rests on them.
  const { projectOf, reads: projectReads } = useSessionProjects([...deskSessions.map((s) => s.id), ...drivers]);
  const driven = drivenProjects(controllers, projectOf);

  // A Driver whose ring stopped by itself asks nothing: only its cards count.
  const resting = new Set(needs.halts.filter((h) => h.at_rest).map((h) => h.session_id));
  const driverNeeds = (sid: string) =>
    drivers.has(sid) && needsYou(resting.has(sid) ? { ...bySession[sid], halt: null } : bySession[sid]);

  const members: Member[] = [
    ...deskSessions.map((s) => {
      const project = projectOf[s.id];
      const hasDriver = typeof project === "string" && driven.has(project);
      return sessionMember(s, project, bySession[s.id], activity[s.id] === "paused", now, hasDriver);
    }),
    ...native.boards.flatMap((b) => b.tasks.filter(onDesk).map((t) => taskMember(b.project.project, t))),
  ];
  return {
    items: workItems(members),
    projects: (projectRows ?? []).map((p) => p.name),
    offDesk: waiting.filter(driverNeeds).length,
    sessions,
    controllers,
    cards: queueOrder(needs.pending),
    halts: needs.halts,
    reads: readState([
      ["the sessions", sessionRead],
      ["the Driver sessions", controllerRead],
      ...needs.reads,
      ...native.reads,
      ...projectReads,
    ]),
  };
}
