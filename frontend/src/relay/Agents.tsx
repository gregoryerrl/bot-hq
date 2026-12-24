import { useEffect } from "react";
import { Link } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import { wakesLabel } from "../lib/attention";
import type { SessionInfo, TaskView } from "../lib/bindings";
import { sightWords, statusWord, tasksByStatus } from "../lib/nativeTasks";
import { useActivityStore } from "../stores/activity";
import { useHealthStore } from "../stores/health";
import type { SessionRuntime } from "../stores/runtime";
import { AGENT_STATE_LABEL, agentGroups } from "./agentState";
import { relaySessionPath, relayTaskPath } from "./shellSetting";
import {
  drivenProjects,
  readState,
  useBatchRefresh,
  useControllers,
  useNativeBoards,
  useNeeds,
  useSessionProjects,
} from "./useRelayData";

/** How often Relay re-reads the runtime snapshot besides on every live
 *  activity or health event: a runtime that stops, or an event that was
 *  missed, sends nothing else. */
export const RUNTIME_REFRESH_MS = 15_000;

const sessionPath = relaySessionPath;
const taskPath = (project: string, task: TaskView) => relayTaskPath(project, task.id);

/**
 * Agents: every open session by state, and every planner task by status with
 * its run as last seen. Each row opens the classic page for it, hosted.
 */
export function Agents() {
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const runtimeRead = useTauriQuery<SessionRuntime[]>("get_session_runtime", {}, { refetchInterval: RUNTIME_REFRESH_MS });
  // The snapshot is the one source of state; a live activity, Pause or
  // health event only says when to re-read it (EYES, ae9a49bb).
  const activity = useActivityStore((s) => s.bySession);
  const pauseDetail = useActivityStore((s) => s.pauseDetailBySession);
  const health = useHealthStore((s) => s.bySession);
  const refetchRuntime = runtimeRead.refetch;
  useEffect(() => {
    void refetchRuntime();
  }, [activity, pauseDetail, health, refetchRuntime]);
  const needs = useNeeds();
  const { controllers, read: controllerRead } = useControllers();
  const native = useNativeBoards();
  useBatchRefresh(sessionRead.refetch);

  // Whose move a halted session is rests on its project having a Driver, so
  // only the halted sessions' projects and the Drivers' are read.
  const drivers = new Set(controllers.map((c) => c.session_id));
  const { projectOf, reads: projectReads } = useSessionProjects([
    ...new Set([...drivers, ...needs.halts.map((h) => h.session_id)]),
  ]);
  const covered = drivenProjects(controllers, projectOf);

  const sessionReads = readState([
    ["the sessions", sessionRead],
    ["the runtimes", runtimeRead],
    ["the Driver sessions", controllerRead],
    ...needs.reads,
  ]);
  // A project not read (yet) leaves a halted row at "Awaiting you", the
  // user's side; it never hides the list.
  const projectsFailed = readState(projectReads).state === "failed";
  const taskReads = readState(native.reads);
  const groups =
    sessionReads.state === "ready"
      ? agentGroups({
          sessions: sessionRead.data ?? [],
          runtime: runtimeRead.data ?? [],
          halts: needs.halts,
          now: needs.now,
          drivers,
          driven: (id) => covered.has(projectOf[id] ?? ""),
          cards: (id) => {
            const n = needs.bySession[id];
            return !!n && n.approvals + n.questions > 0;
          },
          wakes: (iso) => wakesLabel(iso, needs.now),
        })
      : [];
  const boards = native.boards
    .map((b) => ({ project: b.project.project, groups: tasksByStatus(b.tasks.filter((t) => !t.archived_at)) }))
    .filter((b) => b.groups.length > 0);

  return (
    <div className="rl-agents">
      <section aria-labelledby="rl-agents-sessions">
        <h2 id="rl-agents-sessions">Sessions</h2>
        {sessionReads.state === "failed" && (
          <p role="alert" className="rl-alert">
            Could not read {sessionReads.what.join(", ")}; no state is shown from a missing read.
          </p>
        )}
        {sessionReads.state === "loading" && <p className="rl-empty">Reading the sessions…</p>}
        {sessionReads.state === "ready" && projectsFailed && (
          <p role="alert" className="rl-alert">
            Could not read the project of every halted session and Driver; a halt whose Driver is not known is shown as awaiting you.
          </p>
        )}
        {sessionReads.state === "ready" && groups.length === 0 && <p className="rl-empty">No open sessions.</p>}
        {groups.map((g) => (
          <section key={g.state} className="rl-agroup" data-state={g.state} aria-label={AGENT_STATE_LABEL[g.state]}>
            <h3>
              {AGENT_STATE_LABEL[g.state]} <b>{g.rows.length}</b>
            </h3>
            <ul>
              {g.rows.map((r) => (
                <li key={r.session.id}>
                  <Link to={sessionPath(r.session.id)} className="rl-arow" data-rl-item>
                    <span className="rl-atitle">{r.session.title || "Untitled session"}</span>
                    {r.driver && <span className="rl-achip">Driver</span>}
                    {r.note && <span className="rl-anote">{r.note}</span>}
                  </Link>
                </li>
              ))}
            </ul>
          </section>
        ))}
      </section>
      <section aria-labelledby="rl-agents-tasks">
        <h2 id="rl-agents-tasks">Planner tasks</h2>
        {taskReads.state === "failed" && (
          <p role="alert" className="rl-alert">
            Could not read {taskReads.what.join(", ")}; those tasks are not shown.
          </p>
        )}
        {taskReads.state === "loading" && <p className="rl-empty">Reading the planner…</p>}
        {taskReads.state === "ready" && boards.length === 0 && <p className="rl-empty">No planner tasks.</p>}
        {boards.map((b) => (
          <section key={b.project} className="rl-aproject" aria-label={`Tasks of ${b.project}`}>
            <h3>{b.project}</h3>
            {b.groups.map((g) => (
              <div key={g.status} className="rl-agroup" data-state={g.status}>
                <h4>
                  {g.heading} <b>{g.tasks.length}</b>
                </h4>
                <ul>
                  {g.tasks.map((t) => {
                    const sight = t.run ? sightWords(t.run) : null;
                    return (
                      <li key={t.id}>
                        <Link to={taskPath(b.project, t)} className="rl-arow" data-rl-item>
                          <span className="rl-anum">#{t.number}</span>
                          <span className="rl-atitle">{t.title}</span>
                          <span className="rl-achip">{statusWord(t.status).label}</span>
                          {t.hold && <span className="rl-achip">Held</span>}
                          {sight && (
                            <span className="rl-anote">
                              {sight.label}
                              {sight.detail ? ` — ${sight.detail}` : ""}
                            </span>
                          )}
                        </Link>
                      </li>
                    );
                  })}
                </ul>
              </div>
            ))}
          </section>
        ))}
      </section>
    </div>
  );
}
