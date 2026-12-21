import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useMemo } from "react";
import { useNow } from "../hooks/useNow";
import { useTauriQuery } from "../hooks/useInvoke";
import { needsYou, needsYouBySession, type NeedsYou } from "../lib/attention";
import type {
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
import { onDesk, sessionMember, taskMember, workItems, type Member, type WorkItem } from "./model";

/**
 * What waits on the user, per open session — the same derivation and the
 * same two reads (`list_pending_tray`, `list_session_halts`) as the classic
 * bell and dashboard, so both shells count alike. The query keys are the
 * classic ones, so `Providers`' tray and halt invalidations refresh Relay too.
 */
export function useNeeds() {
  const { data: pending } = useTauriQuery<SessionTrayView[]>("list_pending_tray", {});
  const { data: halts } = useTauriQuery<OpenSessionHalt[] | null>("list_session_halts", {});
  const now = useNow(30_000);
  return useMemo(() => {
    const rows = pending ?? [];
    const bySession: Record<string, NeedsYou> = needsYouBySession(rows, halts ?? [], now);
    const waiting = Object.keys(bySession).filter((sid) => needsYou(bySession[sid]));
    return { pending: rows, bySession, waiting, now };
  }, [pending, halts, now]);
}

/** The open sessions that hold application control (the Drivers). */
export function useControllers() {
  const { data } = useTauriQuery<ControllerSessionView[]>("list_controller_sessions", {});
  return data ?? [];
}

/** Each open session's project, one cached read per session. */
export function useSessionProjects(ids: string[]): Record<string, string | null> {
  const results = useQueries({
    queries: ids.map((sessionId) => ({
      queryKey: ["get_session_project_info", { sessionId }],
      queryFn: () => invoke<SessionProjectInfo>("get_session_project_info", { sessionId }),
      staleTime: 60_000,
    })),
  });
  const out: Record<string, string | null> = {};
  ids.forEach((id, i) => (out[id] = results[i]?.data?.project ?? null));
  return out;
}

/** Every planner project's tasks (`native_tasks` per `native_projects` row). */
export function useNativeBoards(): Board[] {
  const { data: projects } = useTauriQuery<NativeProjectView[]>("native_projects", {});
  const results = useQueries({
    queries: (projects ?? []).map((p) => ({
      queryKey: ["native_tasks", { project: p.project }],
      queryFn: () => invoke<Board>("native_tasks", { project: p.project }),
    })),
  });
  return results.flatMap((r) => (r.data ? [r.data] : []));
}

export interface Desk {
  items: WorkItem[];
  /** Project names in `list_projects` order, for colours and filters. */
  projects: string[];
  /** Driver sessions that need the user (they are stations, not Desk items). */
  offDesk: number;
  sessions: SessionInfo[];
  controllers: ControllerSessionView[];
}

/** The Desk: every open non-Driver session and every running or held task,
 *  folded into work items. */
export function useDesk(): Desk {
  const { data: sessionRows } = useTauriQuery<SessionInfo[]>("list_sessions");
  const { data: projectRows } = useTauriQuery<ProjectView[]>("list_projects");
  const controllers = useControllers();
  const { bySession, waiting, now } = useNeeds();
  const activity = useActivityStore((s) => s.bySession);
  const boards = useNativeBoards();

  // Cheap to derive on each render: a few dozen rows at most.
  const sessions = (sessionRows ?? []).filter((s) => !s.archived && !s.closed_at);
  const drivers = new Set(controllers.map((c) => c.session_id));
  const deskSessions = sessions.filter((s) => !drivers.has(s.id));
  const projectOf = useSessionProjects(deskSessions.map((s) => s.id));

  const members: Member[] = [
      ...deskSessions.map((s) =>
        sessionMember(s, projectOf[s.id] ?? null, bySession[s.id], activity[s.id] === "paused", now),
      ),
      ...boards.flatMap((b) => b.tasks.filter(onDesk).map((t) => taskMember(b.project.project, t))),
  ];
  return {
    items: workItems(members),
    projects: (projectRows ?? []).map((p) => p.name),
    offDesk: waiting.filter((sid) => drivers.has(sid)).length,
    sessions,
    controllers,
  };
}
