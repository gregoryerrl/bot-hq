import { useEffect } from "react";
import { Link } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionInfo, TaskView } from "../lib/bindings";
import { sightWords } from "../lib/nativeTasks";
import { waitingOf, waitingWords } from "../lib/standing";
import { useActivityStore } from "../stores/activity";
import { useHealthStore } from "../stores/health";
import type { SessionRuntime } from "../stores/runtime";
import { AGENT_STATE_LABEL, agentGroups } from "./agentState";
import { queueOrder } from "./cards";
import { Fold } from "./Fold";
import { taskGroups } from "./model";
import { relaySessionPath, relayTaskPath } from "./shellSetting";
import {
  askingIn,
  projectWords,
  readState,
  taskMembers,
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

/** The statuses of a task nobody works on any more. */
const FINISHED = new Set(["done", "dropped"]);

/** `55 tasks`, and how many of them are not at rest: held, or with a session
 *  that still works or stands at a prompt. */
function finishedWords(tasks: TaskView[]): string {
  const parts = [`${tasks.length} task${tasks.length === 1 ? "" : "s"}`];
  const say = (words: string, is: (t: TaskView) => boolean) => {
    const n = tasks.filter(is).length;
    if (n > 0) parts.push(`${n} ${words}`);
  };
  say("still working", (t) => t.run?.sight === "working");
  say("waiting", (t) => t.run?.sight === "waiting");
  say("held", (t) => t.hold);
  return parts.join(" · ");
}

function TaskRows({ project, tasks }: { project: string; tasks: TaskView[] }) {
  return (
    <ul>
      {tasks.map((t) => {
        const sight = t.run ? sightWords(t.run) : null;
        return (
          <li key={t.id}>
            <Link to={taskPath(project, t)} className="rl-arow rl-trow" data-rl-item>
              <span className="rl-anum">#{t.number}</span>
              <span className="rl-atitle">{t.title}</span>
              <span>{t.hold && <span className="rl-achip">Held</span>}</span>
              <span className="rl-anote">
                {sight?.label}
                {sight?.detail ? ` — ${sight.detail}` : ""}
              </span>
            </Link>
          </li>
        );
      })}
    </ul>
  );
}

/**
 * Agents: every open session by state, and every planner task by status with
 * its run as last seen; finished tasks are a count until opened. Each row
 * opens Relay's page for it.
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

  const drivers = new Set(controllers.map((c) => c.session_id));

  const sessionReads = readState([
    ["the sessions", sessionRead],
    ["the runtimes", runtimeRead],
    ["the Driver sessions", controllerRead],
    ...needs.reads,
  ]);
  // A row's project is said when its read lands; no row waits for it.
  const { projectOf } = useSessionProjects(
    (sessionRead.data ?? []).filter((s) => !s.closed_at && !s.archived).map((s) => s.id),
  );
  const taskReads = readState(native.reads);
  const groups =
    sessionReads.state === "ready"
      ? agentGroups({
          sessions: sessionRead.data ?? [],
          runtime: runtimeRead.data ?? [],
          needs: needs.bySession,
          now: needs.now,
          drivers,
        })
      : [];
  const boards = native.boards
    .map((b) => ({ project: b.project.project, groups: taskGroups(b.tasks.filter((t) => !t.archived_at)) }))
    .filter((b) => b.groups.length > 0);
  const waiting = waitingOf(
    needs.bySession,
    drivers,
    queueOrder(needs.pending).length,
    askingIn(taskMembers(native.boards)),
  );

  return (
    <div className="rl-agents">
      <section aria-labelledby="rl-agents-sessions">
        <h2 id="rl-agents-sessions">Sessions</h2>
        {sessionReads.state === "ready" && taskReads.state === "ready" && (
          <p className="rl-note">{waitingWords(waiting)}</p>
        )}
        {sessionReads.state === "failed" && (
          <p role="alert" className="rl-alert">
            Could not read {sessionReads.what.join(", ")}; no state is shown from a missing read.
          </p>
        )}
        {sessionReads.state === "loading" && <p className="rl-empty">Reading the sessions…</p>}
        {sessionReads.state === "ready" && groups.length === 0 && <p className="rl-empty">No open sessions.</p>}
        {groups.map((g) => (
          <section key={g.state} className="rl-agroup" data-state={g.state} aria-label={AGENT_STATE_LABEL[g.state]}>
            <h3>
              {AGENT_STATE_LABEL[g.state]} <b>{g.rows.length}</b>
            </h3>
            <ul>
              {g.rows.map((r) => (
                <li key={r.session.id}>
                  <Link to={sessionPath(r.session.id)} className="rl-arow rl-srow" data-rl-item>
                    <span className="rl-atitle">{r.session.title || "Untitled session"}</span>
                    <span className="rl-aproj">{projectWords(projectOf[r.session.id])}</span>
                    <span>{r.driver && <span className="rl-achip">Driver</span>}</span>
                    <span className="rl-anote" title={r.note ?? undefined}>{r.note}</span>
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
            {b.groups.map((g) =>
              FINISHED.has(g.status) ? (
                // Finished work is a count here, its rows one click away.
                <Fold
                  key={g.status}
                  name={g.heading}
                  holds={finishedWords(g.tasks)}
                  label={`${g.heading} in ${b.project}`}
                >
                  <TaskRows project={b.project} tasks={g.tasks} />
                </Fold>
              ) : (
                <div key={g.status} className="rl-agroup" data-state={g.status}>
                  <h4>
                    {g.heading} <b>{g.tasks.length}</b>
                  </h4>
                  <TaskRows project={b.project} tasks={g.tasks} />
                </div>
              ),
            )}
          </section>
        ))}
      </section>
    </div>
  );
}
