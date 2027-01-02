import { useContext, useLayoutEffect, useRef } from "react";
import { Link, useLocation } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionInfo, TaskView } from "../lib/bindings";
import { sightWords } from "../lib/nativeTasks";
import { AGENT_STATE_LABEL, agentGroups } from "./agentState";
import { OnlyYouOf } from "./CardRow";
import { onlyYouWords } from "./cards";
import { Fold } from "./Fold";
import { NewSessionContext } from "./frame";
import { asLine, FINISHED, HELD, parseRef, refLabel, taskGroups, waitsForUser } from "./model";
import { pauseWords } from "./pauseWords";
import { ownerOf } from "./projectContract";
import { HOSTED_BASE, projectPath, relaySessionPath, relayTaskPath } from "./shellSetting";
import { newestOwn, wakesWords } from "./stations";
import {
  readState,
  useBatchRefresh,
  useControllers,
  useNativeBoards,
  useNeeds,
  usePauses,
  useRuntimes,
  useSessionProjects,
  useSilences,
  useTaskDrivers,
} from "./useRelayData";
import { useKept, useKeptScroll } from "./useKeptScroll";
import { useDriverWakes } from "./useDriverWakes";
import { When } from "./When";
import { isWhole, useWorkspace } from "./workspace";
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

/** Rows of one issue or one pull request stand together, where the first of them
 *  stands; the others keep their order. */
export function together<T>(rows: T[], titleOf: (row: T) => string): T[] {
  const key = (row: T) => {
    const ref = parseRef(titleOf(row));
    return ref && refLabel(ref);
  };
  return rows.flatMap((row, i) => {
    const ref = key(row);
    if (ref === null) return [row];
    return rows.findIndex((r) => key(r) === ref) === i ? rows.filter((r) => key(r) === ref) : [];
  });
}

/** The issue or the pull request that a title names. */
function RefOf({ title }: { title: string }) {
  const ref = parseRef(title);
  return ref && <span className="rl-achip rl-refof">{refLabel(ref)}</span>;
}

function TaskRows({ project, tasks }: { project: string; tasks: TaskView[] }) {
  const driverOf = useTaskDrivers();
  return (
    <ul>
      {together(tasks, (t) => t.title).map((t) => {
        const sight = t.run ? sightWords(t.run) : null;
        const driver = driverOf(project, t.id);
        return (
          <li key={t.id}>
            <Link to={taskPath(project, t)} className="rl-arow rl-trow" data-rl-item>
              <span className="rl-anum">Task {t.number}</span>
              <span className="rl-atitle"><RefOf title={t.title} /> {t.title}</span>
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
        <Fold name={heading} holds={finishedWords(rest)} label={`${heading} in ${project}`} keep={`${projectPath(project, "agents")} ${heading}`}>
          <TaskRows project={project} tasks={rest} />
        </Fold>
      )}
    </>
  );
}

/**
 * A project's sessions and agents: every open session of it by state but its
 * Driver, who stands in the heading, those no Driver directs too; the closed
 * ones behind their count; and every planner task by status with its run as
 * last seen. Each row opens Relay's page for it. `null`: what belongs to no
 * registered project.
 */
export function Agents({ project }: { project: string | null }) {
  const w = useWorkspace();
  const openNew = useContext(NewSessionContext);
  const scroll = useKeptScroll(projectPath(project, "agents"));
  const { hash } = useLocation();
  const driverId = w.list.find((p) => p.project === project)?.driverId;
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const runtimeRead = useRuntimes();
  const needs = useNeeds();
  const { controllers, read: controllerRead } = useControllers();
  const native = useNativeBoards();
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
  const taskReads = readState(native.reads);
  const pauses = usePauses((runtimeRead.data ?? []).filter((r) => r.activity === "paused").map((r) => r.session_id));
  const titleOf = (id: string) => sessionRead.data?.find((s) => s.id === id)?.title;
  const groups =
    sessionReads.state === "ready"
      ? agentGroups({
          sessions: (sessionRead.data ?? []).filter((s) => s.id !== driverId && w.owner(s.id) === project),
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
    .filter((b) => (w.registry.projects.some((p) => p.name === b.project.project) ? b.project.project : null) === project)
    .map((b) => ({ project: b.project.project, groups: taskGroups(b.tasks.filter((t) => !t.archived_at)) }))
    .filter((b) => b.groups.length > 0);

  // A link can name one of the groups: it is at the top once it is drawn.
  const sought = useRef<string | null>(null);
  useLayoutEffect(() => {
    if (sought.current === hash || groups.length === 0) return;
    sought.current = hash;
    const drawn = [...(scroll.ref.current?.querySelectorAll<HTMLElement>("[data-state]") ?? [])];
    drawn.find((el) => `#${el.dataset.state}` === hash)?.scrollIntoView({ block: "start" });
  });

  return (
    <div className="rl-rscroll" {...scroll}>
    <div className="rl-agents rl-ofproject">
      <section aria-labelledby="rl-agents-sessions" data-rl-list>
        <h2 id="rl-agents-sessions">Sessions</h2>
        <p>
          <button type="button" className="rl-soft" onClick={() => openNew(project)}>
            + Session
          </button>
        </p>
        {sessionReads.state === "failed" && (
          <p role="alert" className="rl-alert">
            Could not read {sessionReads.what.join(", ")}; no state is shown from a missing read.
          </p>
        )}
        {sessionReads.state === "loading" && <p className="rl-empty">Reading the sessions…</p>}
        {sessionReads.state === "ready" && groups.length === 0 && <p className="rl-empty">{isWhole(w) ? "No open sessions but its Driver." : "None that could be read."}</p>}
        {groups.map((g) => (
          <section key={g.state} className="rl-agroup" data-state={g.state} aria-label={AGENT_STATE_LABEL[g.state]}>
            <h3>
              {AGENT_STATE_LABEL[g.state]} <b>{g.rows.length}</b>
            </h3>
            <ul>
              {together(g.rows, (r) => r.session.title).map((r) => (
                <li key={r.session.id}>
                  <Link to={sessionPath(r.session.id)} className="rl-arow rl-srow" data-rl-item>
                    <span className="rl-atitle"><RefOf title={r.session.title} /> {r.session.title || "Untitled session"}</span>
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
        <ClosedSessions project={project} />
      </section>
      <section aria-labelledby="rl-agents-tasks" data-rl-list>
        <h2 id="rl-agents-tasks">Planner tasks</h2>
        {project !== null && (
          <p>
            <Link className="rl-backlink" to={`${HOSTED_BASE}/projects/${encodeURIComponent(project)}`}>Open its planner</Link>
          </p>
        )}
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
    </div>
  );
}

/** The project's closed and archived sessions, read once the fold is opened. */
function ClosedSessions({ project }: { project: string | null }) {
  return (
    <Fold name="Closed sessions" holds="ended or archived" label="Closed sessions" keep={`${projectPath(project, "agents")} closed`}>
      <ClosedRows project={project} />
    </Fold>
  );
}

/** How many closed sessions are looked through at a time: each asks once for
 *  its project. */
const CLOSED_STEP = 60;

function ClosedRows({ project }: { project: string | null }) {
  const { registry } = useWorkspace();
  const [through, setThrough] = useKept(`${projectPath(project, "agents")} looked through`, CLOSED_STEP);
  const read = useTauriQuery<SessionInfo[]>("list_closed_sessions");
  const closed = read.data ?? [];
  const ids = closed.slice(0, through).map((s) => s.id);
  const { projectOf, reads } = useSessionProjects(ids);
  const rows = closed.filter((s) => projectOf[s.id] !== undefined && ownerOf(registry.projects, s.id, projectOf[s.id]) === project);
  const state = readState([["the closed sessions", read], ...reads]);
  return (
    <>
      {state.state === "loading" && <p className="rl-empty">Reading the closed sessions…</p>}
      {state.state === "failed" && (
        <p role="alert" className="rl-alert">
          Not every closed session could be read; the list can be short.
        </p>
      )}
      {state.state === "ready" && rows.length === 0 && <p className="rl-empty">None.</p>}
      <ul>
        {rows.map((s) => (
          <li key={s.id}>
            <Link to={relaySessionPath(s.id)} className="rl-arow" data-rl-item>
              <span className="rl-atitle"><RefOf title={s.title} /> {s.title || "Untitled session"}</span>
              <span className="rl-anote">{s.closed_at ? <>closed <When at={s.closed_at} /></> : "archived"}</span>
            </Link>
          </li>
        ))}
      </ul>
      {closed.length > through && (
        <p className="rl-note">
          Looked through the newest {through} of {closed.length} closed sessions of every project.{" "}
          <button type="button" className="rl-soft" onClick={() => setThrough(through + CLOSED_STEP)}>
            Look further back
          </button>
        </p>
      )}
    </>
  );
}
