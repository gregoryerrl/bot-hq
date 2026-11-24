import { CheckoutTrust } from "../components/CheckoutTrust";
import { useEffect, useState } from "react";
import { Link, useNavigate, useParams, useSearchParams } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { useTauriQuery } from "../hooks/useInvoke";
import { usePlannerAction, usePlannerHealth } from "../hooks/usePlanner";
import type {
  Board,
  CreatedView,
  FollowUpView,
  LookView,
  MarkedView,
  ProjectPauseView,
  ProjectResumeView,
  ReportView,
  ShelvedView,
  StartCancelView,
  TaskStartedView,
  TaskView,
} from "../lib/bindings";
import {
  DELIVER_NOW_WORDS,
  GIVE_UP_WORDS,
  STOP_WORDS,
  actionsFor,
  archivedBy,
  askingWords,
  canArchive,
  describeCreated,
  describeFollowUp,
  describeHold,
  describeLook,
  describeMarked,
  describeReport,
  describeShelved,
  describeStartCancel,
  describeStarted,
  LIMIT_BOUNDS,
  lastSeenAlive,
  limitOf,
  messageNotes,
  pauseNote,
  describePause,
  describeResume,
  PAUSE_WORDS,
  projectCounts,
  shortIdInDoubt,
  sightNotes,
  shelfOf,
  START_WORDS,
  startRequestNotes,
  tasksByStatus,
  tasksOn,
  unsettledNotes,
  type Outcome,
  type Shelf,
  type TaskAction,
} from "../lib/nativeTasks";
import { failureOf, type Failure } from "../lib/nativeDriver";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { DriverChat } from "../components/DriverChat";
import { NoteLines, OutcomeStrip, SightChip } from "../components/PlannerParts";
import { RelativeTime } from "../components/RelativeTime";
import { Button } from "../components/ui/Button";
import { Chip } from "../components/ui/Chip";
import { Dialog } from "../components/ui/Dialog";
import { Input } from "../components/ui/Input";
import { Textarea } from "../components/ui/Textarea";

// ============================================================================
// ProjectPlanner — one project's tasks, by status. Each task is a file under
// `tasks/` in the project's library; its row here says what its session was
// last SEEN doing, which is not its status (somebody's word about the task).
//
// Every button asks the backend and shows the answer as it came: its state
// in a word, its code, its own words. Nothing is read again from here: the
// planner's reads refetch when the backend says something changed
// (`native:changed`, `Providers.tsx`).
//
// Archived tasks (done tasks put away) are left out of the list; the
// Archived view (`?view=archived`) lists them, each with Restore and a link to
// its page and history. Archiving is organization only: a session, terminal
// or worktree of the task is as it was, and still counts.
//
// Beside the tasks stands the project's Driver (`DriverChat`): to their right
// in a wide window, below them in a narrow one, always on screen with them.
// A request of Codex's to the user is drawn there, so it is before the user
// whenever this page is.
// ============================================================================

/** What is asked for before it is done. */
type Asking = { kind: "deliver_now" | "stop" | "give_up"; task: TaskView };

/** What a row offers: everything a task is offered but its session's removal,
 *  which is asked for on the task's page, where Claude Code's own words about
 *  it fit. */
type RowAction = Exclude<TaskAction, "remove">;

const taskPath = (project: string, task: number) => `/projects/${encodeURIComponent(project)}/tasks/${task}`;

/**
 * The planner of the project its address names. Keyed by the project: the
 * router keeps one page for this route, and an asking, a draft or an answer
 * of one project must not show, or act, under another (see `TaskPage`).
 */
export function ProjectPlanner() {
  const { project = "" } = useParams<{ project: string }>();
  return <ProjectPlannerOf key={project} />;
}

function ProjectPlannerOf() {
  const { project = "" } = useParams<{ project: string }>();
  const navigate = useNavigate();
  const [params, setParams] = useSearchParams();
  const shelf = shelfOf(params.get("view"));
  const showShelf = (to: Shelf) => setParams(to === "archived" ? { view: "archived" } : {}, { replace: true });
  const { ready, notice } = usePlannerHealth();
  const board = useTauriQuery<Board>("native_tasks", { project }, { enabled: ready && project !== "" });
  const action = usePlannerAction();
  const [creating, setCreating] = useState(false);
  const [messaging, setMessaging] = useState<TaskView | null>(null);
  const [asking, setAsking] = useState<Asking | null>(null);

  // What is asked about a session names its run: the one the row showed when it was asked.
  const report = (what: string, command: string, task: TaskView) =>
    action.run(what, () => invoke<ReportView>(command, { task: task.id, run: task.run?.id ?? null }), (r) => describeReport(what, r));

  const act = (task: TaskView, what: RowAction) => {
    switch (what) {
      case "start":
        return void action.run("Start", () => invoke<TaskStartedView>("native_task_start", task.trust_failure ? {task:task.id,failure:task.trust_failure} : { task: task.id }), describeStarted);
      case "cancel_start": {
        // The request the row showed, and no other the task may have by then.
        const request = task.start_request?.id;
        if (request === undefined) return;
        return void action.run("Cancel the waiting start", () => invoke<StartCancelView>("native_start_request_cancel", { project, request }), describeStartCancel);
      }
      case "open":
        // The click is carried to the task's page, which opens the terminal for it: of the
        // run this row showed, and of no other the task may have by then.
        return navigate(taskPath(project, task.id), { state: { terminal: true, run: task.run?.id ?? null } });
      case "message":
        // The dialog shows the answer to what is asked from it, and no earlier one.
        action.dismiss();
        return setMessaging(task);
      case "hold":
      case "unhold": {
        const on = what === "hold";
        return void action.run(
          on ? "Hold" : "Take the hold off",
          () => invoke<null>("native_task_hold", { task: task.id, on }),
          () => describeHold(on),
        );
      }
      case "deliver_now":
      case "stop":
      case "give_up":
        return setAsking({ kind: what, task });
    }
  };

  const confirmed = () => {
    if (!asking) return;
    const { kind, task } = asking;
    setAsking(null);
    if (kind === "deliver_now") void report("Deliver now", "native_task_deliver_now", task);
    else if (kind === "stop") void report("Stop", "native_task_stop", task);
    else void report("Give it up", "native_task_release", task);
  };

  const mark = (task: TaskView, status: string) =>
    action.run("Mark", () => invoke<MarkedView>("native_task_set_status", { task: task.id, status }), describeMarked);

  // The project is named with the task: the backend answers a task of another project as none.
  const shelve = (task: TaskView, restore: boolean) =>
    action.run(
      restore ? "Restore" : "Archive",
      () => invoke<ShelvedView>(restore ? "native_task_restore" : "native_task_archive", { project, task: task.id }),
      describeShelved,
    );

  const look = () =>
    action.run("Look at the task files", () => invoke<LookView>("native_project_look", { project }), describeLook);

  // An asking is about the session its row showed. When the task's session is another one by
  // then, the asking is taken back, and said.
  const { show } = action;
  const tasksNow = board.data?.tasks;
  useEffect(() => {
    if (!asking || !tasksNow) return;
    const now = tasksNow.find((one) => one.id === asking.task.id);
    if ((now?.run?.id ?? null) !== (asking.task.run?.id ?? null)) {
      setAsking(null);
      show({
        tone: "neutral",
        headline: "Nothing was asked",
        code: null,
        lines: ["The task's session is another one than the one you were asked about. Look at it as it is now."],
      });
    }
  }, [asking, tasksNow, show]);

  const allTasks = board.data?.tasks ?? [];
  const groups = tasksByStatus(tasksOn(allTasks, "current"));
  const archived = tasksOn(allTasks, "archived");
  // Archiving stops nothing: a session of an archived task that goes on is pointed to from the list.
  const archivedLive = archived.filter((task) => task.run != null).length;

  const tasks = (
    <div className="mx-auto h-full max-w-4xl overflow-y-auto overflow-x-hidden px-6 py-6">
      <header className="mb-4">
        <p className="font-code-sm text-code-sm text-on-surface-variant">
          <Link to="/projects" className="hover:underline">
            Projects
          </Link>{" "}
          / {project}
        </p>
        <div className="mt-1 flex flex-wrap items-center justify-between gap-3">
          <h2 className="min-w-0 break-words font-headline-lg text-headline-lg">{project}</h2>
          {board.data && (
            <div className="flex flex-wrap items-center gap-2">
              <Button size="sm" disabled={action.busy !== null} onClick={() => void look()}>
                Look at the task files again
              </Button>
              <Button
                size="sm"
                variant="primary"
                disabled={action.busy !== null}
                onClick={() => {
                  action.dismiss();
                  setCreating(true);
                }}
              >
                New task
              </Button>
            </div>
          )}
        </div>
        {board.data && <CheckoutTrust project={project} busy={action.busy !== null} />}
        {board.data && (
          <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">{projectCounts(board.data.project)}</p>
        )}
      </header>

      {notice && (
        <div className="mb-4">
          <OutcomeStrip outcome={notice} />
        </div>
      )}
      {action.outcome && !creating && !messaging && (
        <div className="mb-4">
          <OutcomeStrip outcome={action.outcome} onDismiss={action.dismiss} />
        </div>
      )}
      {ready && board.isError && (
        <div className="mb-4">
          <OutcomeStrip
            outcome={{ tone: "error", headline: "The project's tasks could not be read", code: null, lines: [board.error.message] }}
          >
            <Button size="sm" onClick={() => void board.refetch()}>
              Try again
            </Button>
          </OutcomeStrip>
        </div>
      )}

      {board.data && <PauseControl view={board.data.project} action={action} readAgain={() => void board.refetch()} />}
      {board.data && (
        <RunLimit project={project} limit={board.data.project.max_running} action={action} readAgain={() => void board.refetch()} />
      )}
      {board.data && <GitRule project={project} rule={board.data.project.git_rule} action={action} />}

      {board.data && (
        <div role="tablist" aria-label="Which tasks" className="mb-4 flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            role="tab"
            aria-selected={shelf === "current"}
            variant={shelf === "current" ? "primary" : "secondary"}
            onClick={() => showShelf("current")}
          >
            Tasks · {allTasks.length - archived.length}
          </Button>
          <Button
            size="sm"
            role="tab"
            aria-selected={shelf === "archived"}
            variant={shelf === "archived" ? "primary" : "secondary"}
            onClick={() => showShelf("archived")}
          >
            Archived · {archived.length}
          </Button>
        </div>
      )}

      {board.data && shelf === "current" && archivedLive > 0 && (
        <p className="mb-4 font-code-sm text-code-sm text-on-surface-variant">
          {archivedLive === 1 ? "1 archived task has" : `${archivedLive} archived tasks have`} a session that is not over: Archived shows
          what it was last seen doing.
        </p>
      )}

      {board.data && shelf === "current" && groups.length === 0 && (
        <p className="font-body-md text-body-md text-muted">
          {archived.length === 0
            ? "This project has no task yet. A task is a file under tasks/ in its library: make one here, or look again after adding one there."
            : "Every task of this project is archived. Archived shows them; make a new one here."}
        </p>
      )}

      {board.data && shelf === "archived" && (
        <section className="mb-6" aria-label="Archived">
          <p className="mb-2 font-code-sm text-code-sm text-muted">
            Done tasks put away. Archiving stops nothing: a session, terminal or worktree of a task is as it was, and still
            counts against the limit. Restore puts a task back among the tasks, done as it was.
          </p>
          {archived.length === 0 && <p className="font-body-md text-body-md text-muted">No task of this project is archived.</p>}
          <ul className="space-y-2">
            {archived.map((task) => (
              <ArchivedRow key={task.id} project={project} task={task} busy={action.busy !== null} onRestore={() => void shelve(task, true)} />
            ))}
          </ul>
        </section>
      )}

      {shelf === "current" && groups.map((group) => (
        <section key={group.status} className="mb-6" aria-label={group.heading}>
          <h3 className="mb-2 font-headline-md text-headline-md">
            {group.heading} <span className="text-on-surface-variant">· {group.tasks.length}</span>
          </h3>
          <ul className="space-y-2">
            {group.tasks.map((task) => (
              <TaskRow
                key={task.id}
                project={project}
                task={task}
                busy={action.busy !== null}
                onAct={(what) => act(task, what)}
                onAgree={() => void mark(task, "agreed")}
                onArchive={() => void shelve(task, false)}
              />
            ))}
          </ul>
        </section>
      ))}

      <ConfirmDialog
        open={asking !== null}
        title={
          asking?.kind === "deliver_now"
            ? "Deliver its message now?"
            : asking?.kind === "stop"
              ? "Stop the task's session?"
              : "Give up what is not settled?"
        }
        message={
          asking?.kind === "deliver_now"
            ? DELIVER_NOW_WORDS
            : asking?.kind === "stop"
              ? STOP_WORDS
              : GIVE_UP_WORDS
        }
        confirmLabel={asking?.kind === "deliver_now" ? "Deliver now" : asking?.kind === "stop" ? "Stop" : "Give it up"}
        confirmVariant={asking?.kind === "give_up" ? "primary" : "danger"}
        onConfirm={confirmed}
        onCancel={() => setAsking(null)}
      />

      {creating && <NewTask project={project} action={action} onClose={() => setCreating(false)} />}
      {messaging && <MessageDialog task={messaging} action={action} onClose={() => setMessaging(null)} />}
    </div>
  );

  // The tasks, and the project's Driver beside them: to their right in a wide window, below
  // them in a narrow one. Both are on screen whenever this page is.
  return (
    <div className="flex h-full min-h-0 flex-col lg:flex-row">
      <div className="min-h-0 min-w-0 flex-1">{tasks}</div>
      {board.data && (
        <div className="h-[45%] min-h-0 shrink-0 border-t border-outline-variant lg:h-full lg:w-[28rem] lg:border-l lg:border-t-0">
          <DriverChat project={project} ready={ready} />
        </div>
      )}
    </div>
  );
}

const ACTION_LABEL: Record<RowAction, string> = {
  start: "Start",
  cancel_start: "Cancel waiting start",
  open: "Terminal",
  message: "Message…",
  deliver_now: "Deliver now",
  hold: "Hold",
  unhold: "Take the hold off",
  stop: "Stop",
  give_up: "Give it up",
};

/** An archived task: where it is, when it was put away and by whom, what its
 *  session was last seen doing if it has one, and Restore. Its page holds its
 *  history whole. */
function ArchivedRow({ project, task, busy, onRestore }: { project: string; task: TaskView; busy: boolean; onRestore: () => void }) {
  return (
    <li className="rounded border border-outline-variant bg-surface px-3 py-2" data-testid={`archived-${task.number}`}>
      <div className="flex flex-wrap items-center gap-2">
        <Link
          to={taskPath(project, task.id)}
          className="min-w-0 break-words font-body-md text-body-md font-semibold text-on-surface hover:underline"
        >
          <span className="text-on-surface-variant">#{task.number}</span> {task.title}
        </Link>
        {task.run && <SightChip run={task.run} />}
        {task.run?.attached && (
          <Chip tone="tertiary" title="Its terminal is open in a view: close it from the task's page" className="cursor-default">
            terminal open
          </Chip>
        )}
      </div>
      <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">
        archived{" "}
        {task.archived_at && <RelativeTime iso={task.archived_at} fallback="at a time that cannot be read" />} by {archivedBy(task)}
      </p>
      {task.problem && <p className="mt-1 break-words font-code-sm text-code-sm text-error">{task.problem}</p>}
      <div className="mt-2 flex flex-wrap items-center gap-2">
        <Button size="sm" disabled={busy} onClick={onRestore}>
          Restore
        </Button>
        <Link to={taskPath(project, task.id)} className="font-code-sm text-code-sm text-on-surface-variant hover:underline">
          Its page and history
        </Link>
      </div>
    </li>
  );
}

function TaskRow({
  project,
  task,
  busy,
  onAct,
  onAgree,
  onArchive,
}: {
  project: string;
  task: TaskView;
  busy: boolean;
  onAct: (what: RowAction) => void;
  onAgree: () => void;
  onArchive: () => void;
}) {
  const run = task.run;
  const asked = askingWords(run?.asking ?? null);
  const unsettled = unsettledNotes(task);
  const actions = actionsFor(task).filter((a): a is RowAction => a !== "remove");
  // When the list last said something certain of the session is the time of what it shows now,
  // unless that is not known; when it was last seen alive is history, said as that.
  const seenAt = run && run.sight !== "unknown" ? run.last_seen_at : null;
  const alive = run ? lastSeenAlive(run) : null;
  return (
    <li className="rounded border border-outline-variant bg-surface px-3 py-2" data-testid={`task-${task.number}`}>
      <div className="flex flex-wrap items-center gap-2">
        <Link
          to={taskPath(project, task.id)}
          className="min-w-0 break-words font-body-md text-body-md font-semibold text-on-surface hover:underline"
        >
          <span className="text-on-surface-variant">#{task.number}</span> {task.title}
        </Link>
        {run && <SightChip run={run} />}
        {run?.attached && (
          <Chip tone="tertiary" title="Its terminal is open in a view: close it from the task's page" className="cursor-default">
            terminal open
          </Chip>
        )}
        {task.hold && (
          <Chip tone="warning" title="None of its messages is delivered until the hold is taken off" className="cursor-default">
            on hold
          </Chip>
        )}
        {task.start_request?.state === "pending" && (
          <Chip tone="tertiary" title="Its start waits for room in the project: nothing has been launched yet" className="cursor-default">
            waiting to start
          </Chip>
        )}
      </div>

      {task.trust_failure && actions.includes("start") && <CheckoutTrust key={task.trust_failure} project={project} task={task.id} failure={task.trust_failure} busy={busy} retry={()=>onAct("start")} />}
      {task.problem && <p className="mt-1 break-words font-code-sm text-code-sm text-error">{task.problem}</p>}

      {run && (run.last_line || seenAt || alive) && (
        <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">
          {run.last_line && <span className="line-clamp-2 break-words text-on-surface">{run.last_line}</span>}
          {seenAt && (
            <span className="text-muted">
              seen <RelativeTime iso={seenAt} fallback="at a time that cannot be read" />
            </span>
          )}
          {alive && (
            <span className="text-muted">
              {seenAt ? " · " : ""}last seen alive ({alive.word}) <RelativeTime iso={alive.at} fallback="at a time that cannot be read" />
            </span>
          )}
        </p>
      )}

      {asked.map((one, i) => (
        <p key={i} className="mt-1 break-words font-body-md text-body-md text-warning">
          It asks: {one.question}
          {one.options.length > 0 && <span className="text-on-surface-variant"> ({one.options.join(" · ")})</span>}
        </p>
      ))}

      <NoteLines notes={[...(run ? sightNotes(run) : []), ...startRequestNotes(task.start_request), ...messageNotes(task), ...unsettled.notes]} className="mt-1" />

      {(actions.length > 0 || task.status === "idea" || canArchive(task)) && (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          {task.status === "idea" && (
            <Button size="sm" variant="primary" disabled={busy} onClick={onAgree}>
              Agree
            </Button>
          )}
          {actions.filter(what => !(what === "start" && task.trust_failure)).map((what) => (
            <Button
              key={what}
              size="sm"
              variant={what === "start" ? "primary" : "secondary"}
              tone={what === "stop" || what === "deliver_now" || what === "cancel_start" ? "warning" : undefined}
              disabled={busy}
              title={what === "start" ? START_WORDS : undefined}
              onClick={() => onAct(what)}
            >
              {ACTION_LABEL[what]}
            </Button>
          ))}
          {canArchive(task) && (
            <Button size="sm" disabled={busy} onClick={onArchive} title="Put it away from the list. Its session, terminal and worktree stay as they are.">
              Archive
            </Button>
          )}
        </div>
      )}
    </li>
  );
}

type Action = ReturnType<typeof usePlannerAction>;

/**
 * The project's pause: what stands of it, and the button that makes it or
 * takes it off. A pause is confirmed first: it interrupts turns and ends
 * commands. What it came to is said task by task; the banner afterwards
 * says only what bot-hq's last look saw.
 */
function PauseControl({ view, action, readAgain }: { view: Board["project"]; action: Action; readAgain: () => void }) {
  const [asking, setAsking] = useState(false);
  const note = pauseNote(view);
  const paused = view.paused_at !== null;
  const pause = () => {
    setAsking(false);
    return action.run(
      "Pausing the project",
      async () => {
        try {
          return await invoke<ProjectPauseView>("native_project_pause", { project: view.project });
        } finally {
          readAgain();
        }
      },
      describePause,
    );
  };
  const resume = () =>
    action.run(
      "Resuming the project",
      async () => {
        try {
          return await invoke<ProjectResumeView>("native_project_resume", { project: view.project });
        } finally {
          readAgain();
        }
      },
      describeResume,
    );
  return (
    <div className="mb-2 rounded border border-outline-variant px-3 py-2" data-testid="project-pause">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="font-code-sm text-code-sm text-on-surface-variant">
          {paused ? "This project's tasks are paused" : "Pause this project's tasks (before a change of network, for one)"}
        </span>
        <div className="flex gap-2">
          {paused && (
            <Button size="sm" disabled={action.busy !== null} onClick={() => setAsking(true)}>
              Pause again
            </Button>
          )}
          {paused ? (
            <Button size="sm" variant="primary" disabled={action.busy !== null} onClick={() => void resume()}>
              {action.busy === "Resuming the project" ? "Resuming…" : "Resume"}
            </Button>
          ) : (
            <Button size="sm" disabled={action.busy !== null} onClick={() => setAsking(true)}>
              {action.busy === "Pausing the project" ? "Pausing…" : "Pause"}
            </Button>
          )}
        </div>
      </div>
      {note && <NoteLines notes={[note]} className="mt-1" />}
      <ConfirmDialog
        open={asking}
        title={paused ? "Pause what is still alive?" : "Pause this project's tasks?"}
        message={PAUSE_WORDS}
        confirmLabel="Pause"
        confirmVariant="danger"
        onConfirm={() => void pause()}
        onCancel={() => setAsking(false)}
      />
    </div>
  );
}

/**
 * How many of the project's tasks may run at a time.
 *
 * A save that fails is read for what it proves (`failureOf`). Only the
 * backend's own refusal says that nothing was changed. Anything else, an
 * answer that never came back above all, says nothing of what was written: it
 * is not called unsaved, and what is saved is read again (`readAgain`), so the
 * block's heading shows it. Saving the same number twice does no harm.
 */
function RunLimit({ project, limit, action, readAgain }: { project: string; limit: number; action: Action; readAgain: () => void }) {
  // Like the rule for git below: the box follows the saved limit for as long as nothing is
  // being written in it, and what is written is left alone by a change of the saved one.
  const saved = String(limit);
  const [draft, setDraft] = useState(saved);
  const [base, setBase] = useState(saved);
  if (saved !== base) {
    setBase(saved);
    if (draft === base) setDraft(saved);
  }
  const most = limitOf(draft);
  const save = () => {
    if (most === null) return;
    return action.run(
      "Save the limit",
      async (): Promise<Failure | null> => {
        try {
          await invoke<null>("native_project_set_max_running", { project, most });
          return null;
        } catch (e) {
          const failure = failureOf(e);
          if (!failure.sure) readAgain();
          return failure;
        }
      },
      (failed): Outcome => {
        if (failed === null) {
          return {
            tone: "success",
            headline: most === 1 ? "One of its tasks runs at a time now" : `At most ${most} of its tasks run at a time now`,
            code: null,
            lines: [
              "Lowering the limit stops nothing: a session that runs goes on. A task is started, and a sleeping session woken, only while fewer than this many run.",
            ],
          };
        }
        if (failed.sure) return { tone: "error", headline: "The limit was not saved", code: null, lines: [failed.words] };
        return {
          tone: "warning",
          headline: "Whether the limit was saved is not known",
          code: null,
          lines: [
            failed.words,
            "No answer came back that says whether it was. The project is being read again; once it has been, the number in this block's heading is the saved one. Saving the same number again does no harm.",
          ],
        };
      },
    );
  };
  return (
    <details className="mb-2 rounded border border-outline-variant px-3 py-2">
      <summary className="cursor-pointer font-code-sm text-code-sm text-on-surface-variant">
        How many of its tasks run at a time ({limit})
      </summary>
      <div className="mt-2 flex flex-wrap items-center gap-2">
        <div className="w-24">
          <Input
            aria-label="How many of its tasks run at a time"
            type="number"
            inputMode="numeric"
            min={LIMIT_BOUNDS.least}
            max={LIMIT_BOUNDS.most}
            step={1}
            value={draft}
            disabled={action.busy !== null}
            onChange={(e) => setDraft(e.target.value)}
          />
        </div>
        <Button size="sm" disabled={most === null || most === limit || action.busy !== null} onClick={() => void save()}>
          Save the limit
        </Button>
        <span className="font-code-sm text-code-sm text-muted">
          {most === null
            ? `A whole number from ${LIMIT_BOUNDS.least} to ${LIMIT_BOUNDS.most}.`
            : `From ${LIMIT_BOUNDS.least} to ${LIMIT_BOUNDS.most}: tasks in progress that bot-hq starts or wakes. A task marked done or dropped holds no place while its session is idle or asleep; a session you type into yourself counts while it works. Lowering it stops nothing.`}
        </span>
      </div>
    </details>
  );
}

/** What the project's tasks are told about git: nothing, when it is blank. */
function GitRule({ project, rule, action }: { project: string; rule: string | null; action: Action }) {
  // The box follows the saved rule for as long as nothing is being written in it. Once
  // something is, a change of the saved rule (a save from elsewhere, this save's own answer)
  // leaves the draft alone: what was typed and not saved is never wiped.
  const saved = rule ?? "";
  const [draft, setDraft] = useState(saved);
  const [base, setBase] = useState(saved);
  if (saved !== base) {
    setBase(saved);
    if (draft === base) setDraft(saved);
  }
  const changed = draft !== saved;
  const save = () =>
    action.run(
      "Save the rule for git",
      () => invoke<null>("native_project_set_git_rule", { project, rule: draft }),
      (): Outcome => ({
        tone: "success",
        headline: draft.trim() === "" ? "Its tasks are told nothing about git now" : "The rule for git is saved",
        code: null,
        lines: ["It is given to a task when its session is started: sessions that run already keep what they were told."],
      }),
    );
  return (
    <details className="mb-6 rounded border border-outline-variant px-3 py-2">
      <summary className="cursor-pointer font-code-sm text-code-sm text-on-surface-variant">
        What its tasks are told about git{rule ? "" : " (nothing)"}
      </summary>
      <Textarea
        aria-label="What its tasks are told about git"
        className="mt-2"
        rows={3}
        value={draft}
        disabled={action.busy !== null}
        onChange={(e) => setDraft(e.target.value)}
      />
      <div className="mt-2 flex items-center gap-2">
        <Button size="sm" disabled={!changed || action.busy !== null} onClick={() => void save()}>
          Save
        </Button>
        <span className="font-code-sm text-code-sm text-muted">Leave it blank to tell them nothing.</span>
      </div>
    </details>
  );
}

function NewTask({ project, action, onClose }: { project: string; action: Action; onClose: () => void }) {
  const [title, setTitle] = useState("");
  const [source, setSource] = useState("");
  const [brief, setBrief] = useState("");
  // What is typed while the answer is on its way was not sent, and would go with the dialog.
  const locked = action.busy !== null;
  const create = async () => {
    const made = await action.run(
      "New task",
      () => invoke<CreatedView>("native_task_create", { project, title, source: source.trim() === "" ? null : source, brief }),
      describeCreated,
    );
    if (made !== undefined) onClose();
  };
  return (
    <Dialog
      open
      onClose={onClose}
      title="New task"
      size="md"
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="primary" disabled={title.trim() === "" || action.busy !== null} onClick={() => void create()}>
            Make it
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        {action.outcome && <OutcomeStrip outcome={action.outcome} onDismiss={action.dismiss} />}
        <label className="block font-code-sm text-code-sm text-on-surface-variant">
          Title
          <Input className="mt-1" value={title} disabled={locked} onChange={(e) => setTitle(e.target.value)} autoFocus />
        </label>
        <label className="block font-code-sm text-code-sm text-on-surface-variant">
          Where it comes from (a link, an issue: optional)
          <Input className="mt-1" value={source} disabled={locked} onChange={(e) => setSource(e.target.value)} />
        </label>
        <label className="block font-code-sm text-code-sm text-on-surface-variant">
          Brief: what its session is started with
          <Textarea className="mt-1" rows={10} value={brief} disabled={locked} onChange={(e) => setBrief(e.target.value)} />
        </label>
        <p className="font-code-sm text-code-sm text-muted">
          It is made as an idea: a file under tasks/ in the project's library. It can be started once it is agreed and
          has a brief.
        </p>
      </div>
    </Dialog>
  );
}

function MessageDialog({ task, action, onClose }: { task: TaskView; action: Action; onClose: () => void }) {
  const [text, setText] = useState("");
  const send = async () => {
    const sent = await action.run(
      "Message",
      () => invoke<FollowUpView>("native_task_follow_up", { task: task.id, run: task.run?.id ?? null, text }),
      describeFollowUp,
    );
    if (sent !== undefined) onClose();
  };
  return (
    <Dialog
      open
      onClose={onClose}
      title={`A message for the session of #${task.number}`}
      size="md"
      footer={
        <>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="primary" disabled={text.trim() === "" || action.busy !== null} onClick={() => void send()}>
            Send
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        {action.outcome && <OutcomeStrip outcome={action.outcome} onDismiss={action.dismiss} />}
        <Textarea
          aria-label="The message"
          rows={6}
          value={text}
          disabled={action.busy !== null}
          onChange={(e) => setText(e.target.value)}
          autoFocus
        />
        <p className="font-code-sm text-code-sm text-muted">
          It is saved first. A session that is asleep is woken with it; one that is working gets it when its turn ends. One that is
          idle is stopped and woken with it when its last turn end named nothing still to come
          {shortIdInDoubt(task.run) ? ", but not while its short id is in doubt" : ""}; otherwise the
          {/* Deliver now is promised only where it could go: not refused on what the list showed, no hold, no open view. */}
          {task.run?.refused.includes("deliver_now") || task.hold || task.run?.attached ? " message waits." : " message waits, and Deliver now sends it."}
        </p>
        {/* What the session is seen doing now decides more than the words above: said here too. */}
        {task.run && <NoteLines notes={sightNotes(task.run)} />}
      </div>
    </Dialog>
  );
}
