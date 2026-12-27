import { Link } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionInfo, TaskView } from "../lib/bindings";
import { sightWords } from "../lib/nativeTasks";
import { waitingOf, waitingWords } from "../lib/standing";
import { AGENT_STATE_LABEL, agentGroups } from "./agentState";
import { OnlyYouOf } from "./CardRow";
import { onlyYouWords, queueOrder } from "./cards";
import { Fold } from "./Fold";
import { asLine, FINISHED, HELD, taskGroups, waitsForUser } from "./model";
import { pauseWords } from "./pauseWords";
import { relaySessionPath, relayTaskPath } from "./shellSetting";
import { newestOwn, wakesWords } from "./stations";
import {
  askingIn,
  projectWords,
  readState,
  taskMembers,
  useBatchRefresh,
  useControllers,
  useNativeBoards,
  useNeeds,
  useOpenDocs,
  usePauses,
  useRuntimes,
  useSessionProjects,
  useSilences,
  useTaskDrivers,
} from "./useRelayData";
import { useDriverWakes } from "./useStations";
import { When } from "./When";
import { startsBySlot } from "../stores/runtime";

const sessionPath = relaySessionPath;
const taskPath = (project: string, task: TaskView) => relayTaskPath(project, task.id);

/** A session's row is short and was cut just before a commit's 40 characters: it
 *  has the first eight, and the row's title the whole. */
const shortHashes = (text: string) => text.replace(/\b[0-9a-f]{40}\b/g, (hash) => hash.slice(0, 8));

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
  say(HELD.toLowerCase(), (t) => t.hold);
  return parts.join(" · ");
}

function TaskRows({ project, tasks }: { project: string; tasks: TaskView[] }) {
  const driverOf = useTaskDrivers();
  return (
    <ul>
      {tasks.map((t) => {
        const sight = t.run ? sightWords(t.run) : null;
        const driver = driverOf(project, t.id);
        return (
          <li key={t.id}>
            <Link to={taskPath(project, t)} className="rl-arow rl-trow" data-rl-item>
              <span className="rl-anum">#{t.number}</span>
              <span className="rl-atitle">{t.title}</span>
              <span>{t.hold && <span className="rl-achip">{HELD}</span>}</span>
              <span className="rl-anote">
                {sight?.label}
                {sight?.detail ? ` — ${sight.detail}` : ""}
                {sight && driver && " · "}
                {driver && `directed by ${driver.title}`}
              </span>
            </Link>
          </li>
        );
      })}
    </ul>
  );
}

/** Finished work: a count, its rows one click away. One whose run still waits
 *  for the user stands above it, in no fold. */
function Finished({ project, heading, tasks }: { project: string; heading: string; tasks: TaskView[] }) {
  const waiting = tasks.filter(waitsForUser);
  const rest = tasks.filter((t) => !waiting.includes(t));
  return (
    <>
      {waiting.length > 0 && (
        <div className="rl-agroup">
          <h4>
            {heading}, waits for you <b>{waiting.length}</b>
          </h4>
          <TaskRows project={project} tasks={waiting} />
        </div>
      )}
      {rest.length > 0 && (
        <Fold name={heading} holds={finishedWords(rest)} label={`${heading} in ${project}`}>
          <TaskRows project={project} tasks={rest} />
        </Fold>
      )}
    </>
  );
}

/**
 * Agents: every open session by state, and every planner task by status with
 * its run as last seen; finished tasks are a count until opened. Each row
 * opens Relay's page for it.
 */
export function Agents() {
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const runtimeRead = useRuntimes();
  const needs = useNeeds();
  const { controllers, read: controllerRead } = useControllers();
  const native = useNativeBoards();
  const docs = useOpenDocs();
  const silent = useSilences();
  const wakes = useDriverWakes({ controllers, halts: needs.halts, needs: needs.bySession, now: needs.now });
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
  const pauses = usePauses((runtimeRead.data ?? []).filter((r) => r.activity === "paused").map((r) => r.session_id));
  const titleOf = (id: string) => sessionRead.data?.find((s) => s.id === id)?.title;
  const groups =
    sessionReads.state === "ready"
      ? agentGroups({
          sessions: sessionRead.data ?? [],
          runtime: runtimeRead.data ?? [],
          needs: needs.bySession,
          now: needs.now,
          drivers,
          driverSaid: Object.fromEntries(
            controllers.map((c) => {
              const run = runtimeRead.data?.find((r) => r.session_id === c.session_id);
              const own = newestOwn(c.last, c.slugs, run?.activity === "busy" ? startsBySlot(run) : {});
              return [c.session_id, asLine(own?.text, own?.at)];
            }),
          ),
          haltedAt: Object.fromEntries(needs.halts.map((h) => [h.session_id, h.declared_at])),
          haltReason: Object.fromEntries(needs.halts.map((h) => [h.session_id, h.reason])),
          wakes: Object.fromEntries(Object.entries(wakes).map(([id, at]) => [id, at && wakesWords(at, needs.now)])),
          paused: Object.fromEntries([...pauses].map(([id, p]) => [id, pauseWords(p, titleOf, needs.now)])),
          silent,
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
    docs.said,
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
                    <span
                      className="rl-anote"
                      title={[onlyYouWords(needs.pending, r.session.id), r.note, r.said?.text].filter(Boolean).join(" · ") || undefined}
                    >
                      <OnlyYouOf rows={needs.pending} sessionId={r.session.id} />
                      {r.note && shortHashes(r.note)}
                      {r.note && r.said && " · "}
                      {r.said?.at && (
                        <>
                          <When at={r.said.at} age />
                          {" · "}
                        </>
                      )}
                      {r.said && shortHashes(r.said.text)}
                    </span>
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
                <Finished key={g.status} project={b.project} heading={g.heading} tasks={g.tasks} />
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
