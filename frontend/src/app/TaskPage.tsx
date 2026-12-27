import { CheckoutTrust } from "../components/CheckoutTrust";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { useLocation, useNavigate, useParams } from "react-router-dom";
import { ClassicLink } from "../components/ClassicLink";
import { invoke } from "@tauri-apps/api/core";
import { errorMessage } from "../hooks/useInvoke";
import { usePlannerAction, usePlannerHealth, useStampedQuery } from "../hooks/usePlanner";
import type {
  ArchiveEventView,
  FollowUpView,
  MarkedView,
  MessageView,
  OpView,
  ReportView,
  RequestedView,
  RunDetail,
  RunView,
  SentAgainView,
  ShelvedView,
  StartCancelView,
  StartRequestView,
  TaskPageView,
  TaskStartedView,
  TaskView,
  ViewOpenView,
} from "../lib/bindings";
import {
  DELIVER_NOW_WORDS,
  deliverNowWords,
  GIVE_UP_UNDER_WAY_WORDS,
  GIVE_UP_WORDS,
  MARK_LABEL,
  REQUESTED_NOTE,
  SEND_AGAIN_WORDS,
  START_WORDS,
  STOP_WORDS,
  actionsFor,
  archiveEventWords,
  archivedBy,
  askingWords,
  canArchive,
  describeCancel,
  describeFollowUp,
  describeHold,
  ideaNote,
  describeMarked,
  describeReport,
  describeSentAgain,
  describeShelved,
  describeStartCancel,
  describeStarted,
  describeViewClose,
  discardWord,
  fromWord,
  opWords,
  marksFor,
  requestedWords,
  reportedWords,
  notReportedWords,
  removeWords,
  lastSeenAlive,
  messageNotes,
  shortIdInDoubt,
  sightNotes,
  terminalNote,
  startRequestNotes,
  startRequestWords,
  roomStopWords,
  messageWords,
  statusWord,
  tick,
  unsettledNotes,
  viewHasEnded,
  type Outcome,
} from "../lib/nativeTasks";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { Markdown } from "../components/Markdown";
import { NoteLines, OutcomeStrip, SightChip } from "../components/PlannerParts";
import { RelativeTime } from "../components/RelativeTime";
import { TerminalPane, type TerminalOpening } from "../components/TerminalPane";
import { Button } from "../components/ui/Button";
import { Chip } from "../components/ui/Chip";
import { Textarea } from "../components/ui/Textarea";

// ============================================================================
// TaskPage — one task: its file as it is in the library now, its session as
// it was last seen, its messages in the order they stand in line, its
// session's own terminal, and what was asked for it.
//
// What is shown is read; what a session is started from is the task's file at
// the moment of the start, which can be newer than what is on this page.
//
// **The terminal.** Nothing opens it but a click: opening can start the
// session's client, and that can wake a session that sleeps. So an opening is
// asked for of the run that was on the page (or on the project's row) at the
// click, and the backend opens no other run's; and a pane goes when the task
// has no session, so that none is left to open a later session's terminal by
// itself. Leaving the page does not close a terminal (its client stays, and
// the task's row says "terminal open"); "Close terminal" does, and can take a
// few seconds. Whether the view this page opened has ended is told from a
// reading that was ASKED FOR after the opening had answered, never from how
// much time has passed (`viewHasEnded`).
// ============================================================================

/** The view this page opened: the run it is of, its number, and the tick at
 *  which the opening's answer was taken. */
interface Opened {
  run: number;
  view: number;
  at: number;
  wakes: boolean;
}

/** The pane that is mounted. Each opening mounts a new one, with a number no
 *  other pane of the page has (`n`), and is asked for of the run that was on
 *  the page at its click (`run`). `opened` is what that opening answered, once
 *  it has: an answer is its own pane's, and no other's. */
interface Pane {
  n: number;
  run: number;
  opened: Opened | null;
}

/**
 * What is asked for before it is done. What is asked about a session names
 * that session's run: the answer is given about the session that was shown,
 * so the request carries its run, the backend refuses it for any other, and
 * the asking itself goes when the task's session is another one by then.
 */
type Asking =
  | { kind: "deliver_now" | "stop" | "give_up" | "give_up_under_way" | "remove"; run: number }
  | { kind: "discard"; run: number; word: string; said: string }
  | { kind: "send_again" | "drop"; message: MessageView };

/**
 * The page of the task its address names.
 *
 * The router keeps one page for this route and only changes what the address
 * names, and React would keep the page's state with it: an asking, a draft,
 * an open terminal and the answer to what was asked would all pass from one
 * task to the next. So the page is keyed by its address: another task is
 * another page, which starts with nothing. What the task that was left still
 * waits for is answered to a page that is gone, and changes nothing here.
 */
/** What another frame draws in place of the page's own header (Relay's task
 *  page): the task as read, or null before it is; and its project. Such a
 *  frame has the page put content first: the session with what it last said,
 *  the status buttons in one row (their help on hover), then the task's file,
 *  before the terminal and the messages; and the scrollbar at the frame's edge. */
export type TaskPageHeader = (row: TaskView | null, project: string) => ReactNode;

export function TaskPage({ header }: { header?: TaskPageHeader } = {}) {
  const { project = "", task = "" } = useParams<{ project: string; task: string }>();
  return <TaskPageOf key={`${project}/${task}`} header={header} />;
}

function TaskPageOf({ header }: { header?: TaskPageHeader }) {
  const { project = "", task: taskParam = "" } = useParams<{ project: string; task: string }>();
  const task = Number(taskParam);
  const location = useLocation();
  const navigate = useNavigate();
  const { ready, notice } = usePlannerHealth();
  const readable = ready && Number.isInteger(task);
  const read = useStampedQuery<TaskPageView>("native_task_detail", { task }, { enabled: readable });
  const action = usePlannerAction();
  const [asking, setAsking] = useState<Asking | null>(null);
  const [text, setText] = useState("");
  // The pane that is mounted, with what its opening answered; and how many panes this page has had.
  const [pane, setPane] = useState<Pane | null>(null);
  const opened = pane?.opened ?? null;
  const panes = useRef(0);
  // A click on the task's "Terminal" button in the project's list, carried here: the run that
  // was on that row. And the tick at which this page was entered.
  const [carried, setCarried] = useState<number | null>(null);
  const [entered] = useState(tick);
  // Claude Code's refusal to remove a session whose work would be lost, with the word it asks for.
  const [refusal, setRefusal] = useState<{ run: number; word: string; said: string } | null>(null);

  const readAgain = useRef(read.refetch);
  readAgain.current = read.refetch;
  const page = read.data?.value ?? null;
  const detail = page?.detail ?? null;
  const row: TaskView | null = detail?.task ?? null;
  const live = row?.run ?? null;
  // When its session was last seen alive, while that is history and not now.
  const alive = live ? lastSeenAlive(live) : null;
  // Why the task is not offered its way back to an idea now, if it is not.
  const idea = row ? ideaNote(row) : null;

  // The offer to throw work away stands under Claude Code's own words about
  // it, and under nothing else: whatever is asked or shown next takes it away.
  // (It is drawn inside the strip that shows those words, so it goes from
  // sight with them when they are dismissed.)
  const { run: runAction, show: showOutcome } = action;
  const run = useCallback(
    <T,>(what: string, call: () => Promise<T>, describe: (answer: T) => Outcome) => {
      setRefusal(null);
      return runAction(what, call, describe);
    },
    [runAction],
  );
  const show = useCallback(
    (outcome: Outcome) => {
      setRefusal(null);
      showOutcome(outcome);
    },
    [showOutcome],
  );
  /**
   * Ask for the terminal of pane `of`: of the session of its run. The request names that run,
   * and the backend opens no other run's (an opening can wake a session).
   *
   * An opening can take long: it waits its turn for the task. What it answers is its own
   * pane's. A pane that was opened after it is neither taken away by its refusal nor given
   * its answer, and a refusal that is behind a newer asking is not put in front of the user.
   */
  const openView = useCallback(
    async (of: { n: number; run: number }): Promise<TerminalOpening> => {
      const behind = () => panes.current !== of.n;
      const putAway = () => setPane((now) => (now?.n === of.n ? null : now));
      let answer: ViewOpenView;
      try {
        answer = await invoke<ViewOpenView>("native_task_view_open", { task, run: of.run });
      } catch (e) {
        if (!behind()) show({ tone: "error", headline: "Open the terminal: it could not be asked", code: null, lines: [errorMessage(e)] });
        putAway();
        throw e;
      }
      if (answer.outcome === "refused") {
        if (!behind()) show(describeReport("Open the terminal", answer.report));
        putAway();
        throw { message: answer.report.text };
      }
      const answered: Opened = { run: answer.run, view: answer.view, at: tick(), wakes: answer.wakes };
      setPane((now) => (now?.n === of.n ? { ...now, opened: answered } : now));
      // Everything the backend says about this opening may have been said, and read, before
      // this answer came: such readings do not count. One is asked for now, so that a client
      // that ended at once is seen without anything else having to happen.
      void readAgain.current();
      return { key: answer.key, snapshot_b64: answer.snapshot_b64, end: answer.end, terminal: answer.terminal };
    },
    [task, show],
  );

  /** A click that opens a terminal: of the session of run `of`, the one on the page at the click. */
  const openTerminal = useCallback((of: number) => {
    panes.current += 1;
    setPane({ n: panes.current, run: of, opened: null });
  }, []);
  const hideTerminal = () => setPane(null);

  // A click on the task's "Terminal" button in the project's list is carried here, once, with
  // the run that was on that row. It is taken out of the history at once.
  useEffect(() => {
    const state = location.state as { terminal?: boolean; run?: unknown } | null;
    if (!state?.terminal) return;
    navigate(location.pathname, { replace: true, state: null });
    if (typeof state.run === "number") setCarried(state.run);
    // Only when the page is entered.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  // It is carried out on the first reading of the task that was asked for after this page was
  // entered. What the window still held from an earlier look is older than the click and
  // says nothing of now: then one reading is asked for, when none is on its way, and no
  // second one. (A task that is being read, or could not be read, is the page's to say, as
  // for any visit.) Then the terminal is asked for of the row's run, which the backend
  // refuses for any other; and not at all when the task has no session.
  const asksOnce = useRef(false);
  const reading = read.data;
  const fetching = read.isFetching;
  useEffect(() => {
    if (carried === null || !readable || reading === undefined) return;
    if (reading.issued <= entered) {
      if (!fetching && !asksOnce.current) {
        asksOnce.current = true;
        void readAgain.current();
      }
      return;
    }
    setCarried(null);
    if (live !== null && live.session !== null) return openTerminal(carried);
    show({ tone: "neutral", headline: "The terminal was not opened", code: null, lines: ["The task has no session now."] });
  }, [carried, readable, reading, fetching, entered, live, openTerminal, show]);

  // A terminal is its session's. When the task has no session to show one of, the pane goes
  // with it: one that stayed would be mounted again, and ask for its opening again, as soon
  // as the task has a session, and that would be a later one nobody clicked for.
  useEffect(() => {
    if (pane !== null && row !== null && (live === null || live.session === null)) setPane(null);
  }, [pane, row, live]);

  // A refusal belongs to the run it was said of.
  useEffect(() => {
    if (refusal && row && (row.run?.id ?? null) !== refusal.run) setRefusal(null);
  }, [refusal, row]);

  // And so does an asking: its words were about a session that is not the
  // task's any more, so it is taken back, and said. (A page that is behind
  // cannot know: then the request names the run, and the backend refuses it.)
  useEffect(() => {
    if (asking && "run" in asking && row && (row.run?.id ?? null) !== asking.run) {
      setAsking(null);
      show({
        tone: "neutral",
        headline: "Nothing was asked",
        code: null,
        lines: ["The task's session is another one than the one you were asked about. Look at it as it is now."],
      });
    }
  }, [asking, row, show]);

  const ended =
    opened !== null &&
    read.data !== undefined &&
    viewHasEnded(opened, { issued: read.data.issued, run: live?.id ?? null, attached: live?.attached ?? false });

  /** Ask something of the session of run `of`: the request names it, and is refused for another. */
  const report = (what: string, command: string, of: number, args: Record<string, unknown> = {}) =>
    run(what, () => invoke<ReportView>(command, { task, run: of, ...args }), (r) => describeReport(what, r));

  const hold = (on: boolean) =>
    run(on ? "Hold" : "Take the hold off", () => invoke<null>("native_task_hold", { task, on }), () => describeHold(on));

  // Named with the task's own project, as read with it (the address only says where the page was reached
  // from). The backend answers a task of another project as none.
  const shelve = (restore: boolean) =>
    run(
      restore ? "Restore" : "Archive",
      () => invoke<ShelvedView>(restore ? "native_task_restore" : "native_task_archive", { project: detail?.project ?? project, task }),
      describeShelved,
    );

  const closeTerminal = async () => {
    if (!opened) return;
    const closed = await run(
      "Close the terminal",
      () => invoke<boolean>("native_task_view_close", { task, view: opened.view }),
      describeViewClose,
    );
    // Closed, or no longer this page's to close: either way this pane has nothing more to show.
    // (Nothing can have opened another meanwhile: every button waits for this answer.)
    if (closed !== undefined) hideTerminal();
  };

  const remove = async (of: number, discard: string | null) => {
    const said = await report(discard === null ? "Remove" : "Remove, and throw the work away", "native_task_remove", of, { discard });
    const word = said && said.code === "refused_by_claude" ? discardWord(said.text) : null;
    // The word is Claude Code's about the session that was asked about, and offered for that one only.
    setRefusal(said && word ? { run: of, word, said: said.text } : null);
  };

  const confirmed = () => {
    const what = asking;
    setAsking(null);
    if (!what) return;
    switch (what.kind) {
      case "deliver_now":
        return void report("Deliver now", "native_task_deliver_now", what.run);
      case "stop":
        return void report("Stop", "native_task_stop", what.run);
      case "give_up":
      case "give_up_under_way":
        return void report("Give it up", "native_task_release", what.run);
      case "remove":
        return void remove(what.run, null);
      case "discard":
        return void remove(what.run, what.word);
      case "drop":
        return void run("Drop the message", () => invoke<boolean>("native_follow_up_cancel", { tag: what.message.tag }), describeCancel);
      case "send_again":
        return void run(
          "Send again",
          () => invoke<SentAgainView>("native_follow_up_send_again", { tag: what.message.tag }),
          (again) => describeSentAgain(again, canMessage),
        ).then((again) => {
          // The run it was for is over: its text is handed back, for a new message, when there
          // is a session to write one to.
          if (again?.outcome === "run_over" && canMessage) addToBox(again.text);
        });
    }
  };

  // A text for the box is added to what is being written there, never put in its place.
  const addToBox = (more: string) => setText((now) => (now.trim() === "" ? more : `${now}\n\n${more}`));

  const send = async () => {
    // Written for the session that is shown: the backend saves it for no other.
    const sent = await run(
      "Message",
      () => invoke<FollowUpView>("native_task_follow_up", { task, run: live?.id ?? null, text }),
      describeFollowUp,
    );
    if (sent !== undefined) setText("");
  };

  // The task says which project it is of; the address only says where the page was reached from.
  const itsProject = detail?.project ?? project;
  const back = `/projects/${encodeURIComponent(itsProject)}`;
  const actions = row ? actionsFor(row) : [];
  // Whether the task has a session a message can be written to: there is a box only then.
  const canMessage = actions.includes("message");
  const unsettled = row ? unsettledNotes(row) : null;
  const busy = action.busy !== null;
  const closing = action.busy === "Close the terminal";
  // The live run's own detail, for what its start requested; every other run is an earlier one.
  const liveDetail = live ? (detail?.runs.find((one) => one.run.id === live.id) ?? null) : null;
  const earlier = detail?.runs.filter((one) => one.run.id !== live?.id) ?? [];

  const contentFirst = header !== undefined;
  const statusHelp = "A status is somebody's word about the task. It starts and stops nothing: a session that runs keeps running.";
  const archiveHelp =
    "Archiving only puts a done task away from the planner's list: its session, terminal and worktree stay as they are. Marking it anything but done takes it out of the archive.";
  const archiving = row && (
    <>
      {canArchive(row) && (
        <Button size="sm" disabled={busy} title={contentFirst ? archiveHelp : undefined} onClick={() => void shelve(false)}>
          Archive
        </Button>
      )}
      {row.archived_at && (
        <>
          <span className="font-code-sm text-code-sm text-on-surface-variant">
            Archived <RelativeTime iso={row.archived_at} fallback="at a time that cannot be read" /> by {archivedBy(row)}.
          </span>
          <Button size="sm" disabled={busy} title={contentFirst ? archiveHelp : undefined} onClick={() => void shelve(true)}>
            Restore
          </Button>
        </>
      )}
    </>
  );
  const status = row && (
    <section className="mb-6" aria-label="The task's status">
      <div className="flex flex-wrap items-center gap-2">
        {row.trust_failure && actions.includes("start") && <CheckoutTrust key={row.trust_failure} project={itsProject} task={task} failure={row.trust_failure} busy={busy} retry={()=>void run("Start", () => invoke<TaskStartedView>("native_task_start", { task, failure:row.trust_failure }), describeStarted)} />}
        {!row.trust_failure && actions.includes("start") && (
          <Button
            size="sm"
            variant="primary"
            disabled={busy}
            title={START_WORDS}
            onClick={() => void run("Start", () => invoke<TaskStartedView>("native_task_start", { task }), describeStarted)}
          >
            Start its session
          </Button>
        )}
        {actions.includes("cancel_start") && row.start_request && (
          <Button
            size="sm"
            tone="warning"
            disabled={busy}
            onClick={() => {
              const request = row.start_request!.id;
              void run("Cancel the waiting start", () => invoke<StartCancelView>("native_start_request_cancel", { project: itsProject, request }), describeStartCancel);
            }}
          >
            Cancel the waiting start
          </Button>
        )}
        {marksFor(row).map((to) => (
          <Button
            key={to}
            size="sm"
            disabled={busy}
            title={contentFirst ? statusHelp : undefined}
            onClick={() => void run("Mark", () => invoke<MarkedView>("native_task_set_status", { task, status: to }), describeMarked)}
          >
            {MARK_LABEL[to] ?? to}
          </Button>
        ))}
        {contentFirst && archiving}
      </div>
      {!contentFirst && <p className="mt-1 font-code-sm text-code-sm text-muted">{statusHelp}</p>}
      {idea && <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">{idea}</p>}
      {!contentFirst && <div className="mt-2 flex flex-wrap items-center gap-2">{archiving}</div>}
      {!contentFirst && (canArchive(row) || row.archived_at) && (
        <p className="mt-1 font-code-sm text-code-sm text-muted">{archiveHelp}</p>
      )}
      <NoteLines notes={startRequestNotes(row.start_request)} className="mt-1" />
    </section>
  );
  const file = row && page && (
    <section className="mb-6" aria-label="The task's file">
      <h3 className="mb-2 font-headline-md text-headline-md">The task's file</h3>
      <p className="mb-2 break-words font-code-sm text-code-sm text-muted">
        {row.file_path} · read from the library just now. A session is started from the file as it is at that moment.
      </p>
      {page.file_problem && <p className="break-words font-body-md text-body-md text-error">{page.file_problem}</p>}
      {page.file && (
        <div className="space-y-3">
          {page.file.source && (
            <p className="break-words font-code-sm text-code-sm text-on-surface-variant">From: {page.file.source}</p>
          )}
          <FilePart heading="Brief" body={page.file.brief} empty="It has no brief yet: a session cannot be started with nothing to do." />
          <FilePart heading="Decisions" body={page.file.decisions} empty="None is noted." />
          <FilePart heading={contentFirst ? "Log, its times in UTC" : "Log"} body={page.file.log} empty="Nothing is noted yet." />
        </div>
      )}
    </section>
  );

  const body = (
    <>
      {header ? (
        header(row, itsProject)
      ) : (
      <header className="mb-4">
        <p className="font-code-sm text-code-sm text-on-surface-variant">
          <ClassicLink to="/projects" className="hover:underline">
            Projects
          </ClassicLink>{" "}
          /{" "}
          <ClassicLink to={back} className="hover:underline">
            {itsProject}
          </ClassicLink>
        </p>
        {row && (
          <div className="mt-1 flex flex-wrap items-center gap-2">
            <h2 className="min-w-0 break-words font-headline-lg text-headline-lg">
              <span className="text-on-surface-variant">#{row.number}</span> {row.title}
            </h2>
            <Chip tone={statusWord(row.status).tone} className="cursor-default">
              {statusWord(row.status).label}
            </Chip>
            {row.hold && (
              <Chip tone="warning" className="cursor-default">
                on hold
              </Chip>
            )}
            {row.archived_at && (
              <Chip tone="neutral" className="cursor-default" title="Put away from the planner's list. Its session, terminal and worktree are as they were.">
                archived
              </Chip>
            )}
          </div>
        )}
      </header>
      )}

      {!Number.isInteger(task) && (
        <p className="mb-4 font-body-md text-body-md text-muted">This address names no task.</p>
      )}
      {notice && (
        <div className="mb-4">
          <OutcomeStrip outcome={notice} />
        </div>
      )}
      {action.outcome && (
        <div className="mb-4">
          <OutcomeStrip outcome={action.outcome} onDismiss={action.dismiss}>
            {refusal && (
              <Button
                size="sm"
                variant="danger"
                disabled={busy}
                onClick={() => setAsking({ kind: "discard", ...refusal })}
              >
                Remove it and throw that work away…
              </Button>
            )}
          </OutcomeStrip>
        </div>
      )}
      {ready && read.isError && (
        <div className="mb-4">
          <OutcomeStrip outcome={{ tone: "error", headline: "The task could not be read", code: null, lines: [read.error.message] }}>
            <Button size="sm" onClick={() => void read.refetch()}>
              Try again
            </Button>
          </OutcomeStrip>
        </div>
      )}

      {row && page && detail && unsettled && (
        <>
          {row.problem && <p className="mb-4 break-words font-body-md text-body-md text-error">{row.problem}</p>}

          {!contentFirst && status}

          <section className="mb-6" aria-label="The task's session">
            <h3 className="mb-2 font-headline-md text-headline-md">Session</h3>
            {!live && <p className="font-body-md text-body-md text-muted">The task has no session that is not over.</p>}
            {live && (
              <div className="rounded border border-outline-variant bg-surface px-3 py-2">
                <div className="flex flex-wrap items-center gap-2">
                  <SightChip run={live} />
                  {live.attached && (
                    <Chip tone="tertiary" className="cursor-default">
                      terminal open
                    </Chip>
                  )}
                  <span className="font-code-sm text-code-sm text-on-surface-variant">
                    {live.name}
                    {live.short && ` · ${live.short}`}
                    {/* The time of what the list shows now: not shown for "not known", which no look saw, nor
                        for a session the list no longer shows ("Gone · seen just now"). */}
                    {live.last_seen_at && live.sight !== "unknown" && live.sight !== "gone" && (
                      <>
                        {" · seen "}
                        <RelativeTime iso={live.last_seen_at} fallback="at a time that cannot be read" />
                      </>
                    )}
                  </span>
                </div>
                {alive && (
                  <p className="mt-1 font-code-sm text-code-sm text-muted">
                    Last seen alive ({alive.word}) <RelativeTime iso={alive.at} fallback="at a time that cannot be read" />: what it
                    was doing then, not now.
                  </p>
                )}
                {live.waiting_for && live.sight !== "waiting" && (
                  <p className="mt-1 font-code-sm text-code-sm text-on-surface-variant">{live.waiting_for}</p>
                )}
                {live.last_line &&
                  (contentFirst ? (
                    <div className="mt-2" data-testid="last-said">
                      <Markdown>{live.last_line}</Markdown>
                    </div>
                  ) : (
                    <p className="mt-1 whitespace-pre-wrap break-words font-code-sm text-code-sm text-on-surface">{live.last_line}</p>
                  ))}
                {askingWords(live.asking).map((one, i) => (
                  <p key={i} className="mt-1 break-words font-body-md text-body-md text-warning">
                    It asks: {one.question}
                    {one.options.length > 0 && <span className="text-on-surface-variant"> ({one.options.join(" · ")})</span>}
                  </p>
                ))}
                {(live.worktree_path || live.branch) && (
                  <p className="mt-1 break-words font-code-sm text-code-sm text-muted">
                    {live.branch && `branch ${live.branch}`}
                    {live.branch && live.worktree_path && " · "}
                    {live.worktree_path}
                  </p>
                )}
                {liveDetail && <RequestedLine run={liveDetail.run.id} requested={liveDetail.requested} className="mt-1" />}
                {liveDetail && <ReportedLine run={liveDetail.run} />}
                <NoteLines notes={[...sightNotes(live), ...messageNotes(row), ...unsettled.notes]} className="mt-1" />
                <div className="mt-2 flex flex-wrap items-center gap-2">
                  {actions.includes("deliver_now") && (
                    <Button size="sm" tone="warning" disabled={busy} onClick={() => setAsking({ kind: "deliver_now", run: live.id })}>
                      Deliver now
                    </Button>
                  )}
                  {actions.includes("hold") && (
                    <Button size="sm" disabled={busy} onClick={() => void hold(true)}>
                      Hold
                    </Button>
                  )}
                  {actions.includes("stop") && (
                    <Button size="sm" tone="warning" disabled={busy} onClick={() => setAsking({ kind: "stop", run: live.id })}>
                      Stop
                    </Button>
                  )}
                  {actions.includes("remove") && (
                    <Button size="sm" tone="error" disabled={busy} onClick={() => setAsking({ kind: "remove", run: live.id })}>
                      Remove its session…
                    </Button>
                  )}
                  {actions.includes("give_up") && (
                    <Button size="sm" disabled={busy} onClick={() => setAsking({ kind: "give_up", run: live.id })}>
                      Give it up
                    </Button>
                  )}
                  {!actions.includes("give_up") && unsettled.underWay && (
                    <Button variant="link" className="font-code-sm text-code-sm" disabled={busy} onClick={() => setAsking({ kind: "give_up_under_way", run: live.id })}>
                      It never ends? Give it up
                    </Button>
                  )}
                </div>
              </div>
            )}
            {earlier.length > 0 && (
              <details className="mt-2 rounded border border-outline-variant px-3 py-2">
                <summary className="cursor-pointer font-code-sm text-code-sm text-on-surface-variant">
                  Earlier sessions ({earlier.length}, the newest first)
                </summary>
                <ul className="mt-2 space-y-2">
                  {earlier.map((one) => (
                    <li key={one.run.id} data-testid={`earlier-${one.run.id}`} className="break-words font-code-sm text-code-sm text-on-surface-variant">
                      {one.run.name}
                      {one.run.ended_at && (
                        <>
                          {" · over "}
                          <RelativeTime iso={one.run.ended_at} fallback="at a time that cannot be read" />
                        </>
                      )}
                      <RequestedLine run={one.run.id} requested={one.requested} />
                      <ReportedLine run={one.run} />
                    </li>
                  ))}
                </ul>
              </details>
            )}
            {(liveDetail || earlier.length > 0) && <p className="mt-1 font-code-sm text-code-sm text-muted">{REQUESTED_NOTE}</p>}
            {actions.includes("unhold") && (
              <div className="mt-2 flex flex-wrap items-center gap-2">
                <Button size="sm" disabled={busy} onClick={() => void hold(false)}>
                  Take the hold off
                </Button>
                <span className="font-code-sm text-code-sm text-muted">While the task is on hold none of its messages is delivered.</span>
              </div>
            )}
            {unsettled.earlier > 0 && (
              <p className="mt-2 font-code-sm text-code-sm text-on-surface-variant">
                {unsettled.earlier === 1 ? "1 thing that was begun for an earlier session was" : `${unsettled.earlier} things that were begun for an earlier session were`}{" "}
                never settled. Nothing can be done about that from here, and it keeps nothing of this session back: it is in the history below.
              </p>
            )}
          </section>

          {contentFirst && status}
          {contentFirst && file}

          {live && live.session !== null && (
            <section className="mb-6" aria-label="The session's terminal">
              <h3 className="mb-2 font-headline-md text-headline-md">Terminal</h3>
              {pane === null && !actions.includes("open") ? (
                // bot-hq refuses a new terminal on what the list showed at the last look: not offered,
                // and what keeps it back, and when it can be opened, is said instead.
                <p className="font-code-sm text-code-sm text-on-surface-variant">
                  {terminalNote(live) ?? "Its terminal cannot be opened now."}
                </p>
              ) : pane === null ? (
                <div className="flex flex-wrap items-center gap-2">
                  <Button size="sm" disabled={busy} onClick={() => openTerminal(live.id)}>
                    {live.attached ? "Show its terminal" : "Open its terminal"}
                  </Button>
                  <span className="font-code-sm text-code-sm text-muted">
                    {live.attached
                      ? "Its terminal is open in a view: it is shown again, and closed from there."
                      : live.sight === "no_process"
                        ? "The session is asleep: opening its terminal wakes it."
                        : "Its own terminal client, in a terminal of this app."}
                  </span>
                </div>
              ) : (
                <>
                  <div className="mb-2 flex flex-wrap items-center gap-2">
                    <Button size="sm" disabled={busy || opened === null} onClick={() => void closeTerminal()}>
                      {closing ? "Closing… (this can take a few seconds)" : "Close terminal"}
                    </Button>
                    {opened === null && <span className="font-code-sm text-code-sm text-on-surface-variant">Opening…</span>}
                    {opened?.wakes && <span className="font-code-sm text-code-sm text-warning">Opening it woke the session.</span>}
                    {ended && (
                      <>
                        {/* What is opened from here is the session on the page now, and the
                            words say so when that is not the one whose screen is shown. */}
                        <span className="font-code-sm text-code-sm text-warning">
                          {opened?.run === live.id
                            ? "This terminal's client has ended; what you see is its last screen. The session itself is not stopped by that."
                            : "The task has another session now; what you see is the last screen of the earlier one's terminal."}
                        </span>
                        {actions.includes("open") ? (
                          <Button size="sm" disabled={busy} onClick={() => openTerminal(live.id)}>
                            {opened?.run === live.id ? "Open it again" : "Open the new session's terminal"}
                          </Button>
                        ) : (
                          // A new terminal is refused on what the list showed: why stands where its button was.
                          <span className="font-code-sm text-code-sm text-on-surface-variant">{terminalNote(live) ?? "Its terminal cannot be opened now."}</span>
                        )}
                        {/* What opening would do is said only where a new terminal is offered. */}
                        {live.sight === "no_process" && actions.includes("open") && (
                          <span className="font-code-sm text-code-sm text-muted">The session is asleep: opening its terminal wakes it.</span>
                        )}
                        <Button size="sm" variant="ghost" onClick={hideTerminal}>
                          Hide
                        </Button>
                      </>
                    )}
                  </div>
                  <div className="h-96 overflow-hidden rounded border border-outline-variant">
                    <TerminalPane key={pane.n} open={() => openView(pane)} active label={`Terminal of task ${row.number}`} />
                  </div>
                  <p className="mt-1 font-code-sm text-code-sm text-muted">
                    Leaving this page does not close it. What you type here goes to the session as its user.
                  </p>
                </>
              )}
            </section>
          )}

          <section className="mb-6" aria-label="Messages">
            <h3 className="mb-2 font-headline-md text-headline-md">Messages</h3>
            {actions.includes("message") ? (
              <div>
                {/* Locked while its message is on its way: what is typed meanwhile was not sent, and
                    would be wiped with the box when the answer comes. */}
                <Textarea
                  aria-label="A message for the session"
                  placeholder={contentFirst ? "Message this task's session…" : undefined}
                  rows={3}
                  value={text}
                  disabled={action.busy === "Message"}
                  onChange={(e) => setText(e.target.value)}
                />
                <div className="mt-2 flex flex-wrap items-center gap-2">
                  <Button size="sm" variant="primary" disabled={busy || text.trim() === ""} onClick={() => void send()}>
                    Send
                  </Button>
                  <span className="font-code-sm text-code-sm text-muted">
                    It is saved first. A session that is asleep is woken with it; one that is working is given it when its turn ends.
                    One that is idle is stopped and woken with it when its last turn end named nothing still to come
                    {shortIdInDoubt(live) ? ", but not while its short id is in doubt" : ""}; otherwise the
                    {/* Deliver now is promised only where it could go: not refused on what the list showed, no hold, no open view. */}
                    {live?.refused.includes("deliver_now") || row?.hold || live?.attached ? " message waits." : " message waits, and Deliver now sends it."}
                  </span>
                </div>
                {/* What the session is seen doing now decides more than the words above: said here too. */}
                {live && <NoteLines notes={sightNotes(live)} className="mt-1" />}
              </div>
            ) : (
              <p className="font-body-md text-body-md text-muted">
                {live?.sight === "gone"
                  ? "Its session is gone, so there is nothing to send a message to."
                  : "A message is for a session: this task has none to send it to."}
              </p>
            )}
            {detail.runs.map((one) => (
              <RunMessages
                key={one.run.id}
                run={one}
                isLive={one.run.id === live?.id}
                canReuse={canMessage}
                drawn={contentFirst}
                busy={busy}
                onAsk={setAsking}
                onReuse={addToBox}
              />
            ))}
          </section>

          {!contentFirst && file}

          <ArchiveHistory events={detail.archive} />
          <StartRequests requests={detail.start_requests} />
          <History ops={detail.ops} />
        </>
      )}

      <ConfirmDialog
        open={asking !== null}
        title={asking ? ASKING[asking.kind].title : ""}
        message={
          asking?.kind === "discard" ? (
            <>
              <p className="mb-2">Claude Code kept the session, and said why:</p>
              <pre className="mb-2 whitespace-pre-wrap break-words rounded bg-surface-container-high px-2 py-1 font-code-sm text-code-sm">
                {asking.said}
              </pre>
              <p>Removing it now throws that work away. It cannot be brought back.</p>
            </>
          ) : asking?.kind === "send_again" || asking?.kind === "drop" ? (
            <>
              <p className="mb-2">{ASKING[asking.kind].words}</p>
              <pre className="whitespace-pre-wrap break-words rounded bg-surface-container-high px-2 py-1 font-code-sm text-code-sm">
                {asking.message.text}
              </pre>
            </>
          ) : asking?.kind === "deliver_now" ? (
            deliverNowWords(row)
          ) : asking?.kind === "remove" ? (
            live && removeWords(live)
          ) : asking ? (
            ASKING[asking.kind].words
          ) : (
            ""
          )
        }
        confirmLabel={asking ? ASKING[asking.kind].confirm : "Confirm"}
        confirmVariant={asking && ASKING[asking.kind].danger ? "danger" : "primary"}
        onConfirm={confirmed}
        onCancel={() => setAsking(null)}
      />
    </>
  );
  return contentFirst ? (
    <div className="h-full overflow-y-auto overflow-x-hidden">
      <div className="mx-auto max-w-4xl px-6 py-6">{body}</div>
    </div>
  ) : (
    <div className="mx-auto h-full max-w-4xl overflow-y-auto overflow-x-hidden px-6 py-6">{body}</div>
  );
}

const ASKING: Record<Asking["kind"], { title: string; words: string; confirm: string; danger: boolean }> = {
  deliver_now: { title: "Deliver its message now?", words: DELIVER_NOW_WORDS, confirm: "Deliver now", danger: true },
  stop: { title: "Stop the task's session?", words: STOP_WORDS, confirm: "Stop", danger: true },
  give_up: { title: "Give up what is not settled?", words: GIVE_UP_WORDS, confirm: "Give it up", danger: false },
  give_up_under_way: {
    title: "Give up what is under way?",
    words: `${GIVE_UP_UNDER_WAY_WORDS} ${GIVE_UP_WORDS}`,
    confirm: "Give it up",
    danger: false,
  },
  remove: {
    title: "Remove the task's session?",
    // Said of the run itself: `removeWords`.
    words: "",
    confirm: "Remove",
    danger: true,
  },
  discard: { title: "Remove it and throw the work away?", words: "", confirm: "Throw it away and remove", danger: true },
  send_again: { title: "Send this message again?", words: SEND_AGAIN_WORDS, confirm: "Send again", danger: false },
  drop: {
    title: "Drop this message?",
    words: "It is closed here and not sent. If it has left already and arrives after all, the session still reads it.",
    confirm: "Drop it",
    danger: true,
  },
};

/** A run's messages, in the order they stand in line. */
function RunMessages({
  run,
  isLive,
  canReuse,
  drawn,
  busy,
  onAsk,
  onReuse,
}: {
  run: RunDetail;
  isLive: boolean;
  /** Whether there is a message box a text could be put into. */
  canReuse: boolean;
  /** Drawn as the Markdown it is written in, not as plain text. */
  drawn: boolean;
  busy: boolean;
  onAsk: (asking: Asking) => void;
  onReuse: (text: string) => void;
}) {
  if (run.messages.length === 0 && run.copies.length === 0) return null;
  return (
    <div className="mt-3">
      <p className="font-code-sm text-code-sm text-on-surface-variant">
        {isLive ? "This session" : "An earlier session"} · {run.run.name}
        {!isLive && run.run.ended_at && (
          <>
            {" · over "}
            <RelativeTime iso={run.run.ended_at} fallback="at a time that cannot be read" />
          </>
        )}
      </p>
      <ol className="mt-1 space-y-1">
        {run.messages.map((message) => {
          const words = messageWords(message, !isLive);
          return (
            <li key={message.tag} className="rounded border border-outline-variant px-3 py-2" data-testid={`message-${message.tag}`}>
              <div className="flex flex-wrap items-center gap-2">
                <Chip tone={words.tone} className="cursor-default">
                  {words.label}
                </Chip>
                <span className="font-code-sm text-code-sm text-on-surface-variant">
                  {fromWord(message.from)} · <RelativeTime iso={message.created_at} fallback="at a time that cannot be read" />
                  {message.sent_again && " · sent again"}
                  {words.detail && ` · ${words.detail}`}
                </span>
              </div>
              {drawn ? (
                <Markdown className="mt-1">{message.text}</Markdown>
              ) : (
                <p className="mt-1 whitespace-pre-wrap break-words font-body-md text-body-md text-on-surface">{message.text}</p>
              )}
              {(words.sendAgain || words.drop || (words.reuse && canReuse)) && (
                <div className="mt-1 flex flex-wrap items-center gap-2">
                  {words.sendAgain && (
                    <Button size="sm" disabled={busy} onClick={() => onAsk({ kind: "send_again", message })}>
                      Send again…
                    </Button>
                  )}
                  {words.reuse && canReuse && (
                    <Button size="sm" disabled={busy} onClick={() => onReuse(message.text)}>
                      Use its text for a new message
                    </Button>
                  )}
                  {words.drop && (
                    <Button size="sm" variant="ghost" disabled={busy} onClick={() => onAsk({ kind: "drop", message })}>
                      Drop…
                    </Button>
                  )}
                </div>
              )}
            </li>
          );
        })}
      </ol>
      {/* A session beside the run's own may be doing the same work. What was written down of it
          is the backend's own words; nothing of a copy is ever removed by bot-hq. */}
      {run.copies.map((copy) => (
        <p
          key={copy.session}
          className="mt-1 break-words font-code-sm text-code-sm text-warning"
          data-testid={`copy-${copy.session}`}
        >
          Another session was found beside this one's own: {copy.session}
          {copy.cwd && ` in ${copy.cwd}`}.{copy.note && ` ${copy.note}`}
          {!copy.stopped_at && " bot-hq has not stopped it."}
        </p>
      ))}
    </div>
  );
}

/** The Claude model and effort a run's start requested, as that start saved them. Only what
 *  was asked: what the session reported running on is `ReportedLine`, beside it. */
function RequestedLine({ run, requested, className = "" }: { run: number; requested: RequestedView | null; className?: string }) {
  const words = requestedWords(requested);
  return (
    <span data-testid={`requested-${run}`} className={`block break-words font-code-sm text-code-sm text-on-surface-variant ${className}`}>
      Requested at start: model {words.model} · effort {words.effort}
      {!words.recorded && <span className="text-muted"> (its start saved no selection that can be read)</span>}
    </span>
  );
}

/** What a run's session reported running on, from its own record, with the time of the reply that
 *  said so: beside what its start requested, and never said to be in effect. */
function ReportedLine({ run, className = "" }: { run: RunView; className?: string }) {
  const words = reportedWords(run);
  return (
    <span data-testid={`reported-${run.id}`} className={`block break-words font-code-sm text-code-sm text-on-surface-variant ${className}`}>
      Reported by its session:{" "}
      {words ? (
        <>
          model {words.model} · effort {words.effort}
          {words.at && (
            <>
              {" ("}
              <RelativeTime iso={words.at} fallback="at a time that cannot be read" />
              {")"}
            </>
          )}
        </>
      ) : (
        notReportedWords(run)
      )}
    </span>
  );
}

function FilePart({ heading, body, empty }: { heading: string; body: string; empty: string }) {
  return (
    <div>
      <h4 className="mb-1 font-label-caps text-label-caps text-on-surface-variant">{heading}</h4>
      {body.trim() === "" ? (
        <p className="font-body-md text-body-md text-muted">{empty}</p>
      ) : (
        <div className="rounded border border-outline-variant bg-surface px-3 py-2">
          <Markdown>{body}</Markdown>
        </div>
      )}
    </div>
  );
}

/** The archive's history of the task, the newest first: who archived it,
 *  restored it, or took it out by marking it, and when. */
function ArchiveHistory({ events }: { events: ArchiveEventView[] }) {
  if (events.length === 0) return null;
  return (
    <details className="mb-2 rounded border border-outline-variant px-3 py-2" aria-label="The task's archive history">
      <summary className="cursor-pointer font-code-sm text-code-sm text-on-surface-variant">
        Its archive history ({events.length}, the newest first)
      </summary>
      <ul className="mt-2 space-y-1">
        {[...events].reverse().map((event) => (
          <li key={event.id} className="break-words font-code-sm text-code-sm text-on-surface-variant">
            <span className="text-on-surface">{archiveEventWords(event)}</span>
            {" · "}
            <RelativeTime iso={event.at} fallback="at a time that cannot be read" />
          </li>
        ))}
      </ul>
    </details>
  );
}

/** The task's starts that waited for room, the newest first, each with what came of it. */
function StartRequests({ requests }: { requests: StartRequestView[] }) {
  if (requests.length === 0) return null;
  return (
    <details className="mb-6 rounded border border-outline-variant px-3 py-2">
      <summary className="cursor-pointer font-code-sm text-code-sm text-on-surface-variant">
        Starts that waited for room ({requests.length}, the newest first)
      </summary>
      <ul className="mt-2 space-y-1">
        {requests.map((request) => {
          const words = startRequestWords(request);
          return (
            <li key={request.id} className="break-words font-code-sm text-code-sm text-on-surface-variant" data-testid={`start-request-${request.id}`}>
              <span className="text-on-surface">{words.what}</span> · {words.state.label}
              {request.claim_op !== null && ` · operation ${request.claim_op}`}
              {" · "}
              <RelativeTime iso={request.created_at} fallback="at a time that cannot be read" />
              {words.detail && <span className="block whitespace-pre-wrap text-muted">{words.detail}</span>}
              {request.room_stops.length > 0 && (
                <ul className="mt-1 space-y-1 border-l border-outline-variant pl-2" data-testid={`room-stops-${request.id}`}>
                  {request.room_stops.map((stop) => {
                    const said = roomStopWords(stop);
                    return (
                      <li key={stop.op}>
                        <span className="text-on-surface">{said.what}</span> · {said.state.label}
                        {said.detail && <span className="block whitespace-pre-wrap text-muted">{said.detail}</span>}
                      </li>
                    );
                  })}
                </ul>
              )}
            </li>
          );
        })}
      </ul>
    </details>
  );
}

/** What was asked for the task, the newest first, each with what became of it. */
function History({ ops }: { ops: OpView[] }) {
  if (ops.length === 0) return null;
  return (
    <details className="mb-6 rounded border border-outline-variant px-3 py-2">
      <summary className="cursor-pointer font-code-sm text-code-sm text-on-surface-variant">
        What was asked for this task ({ops.length}, the newest first)
      </summary>
      <ul className="mt-2 space-y-1">
        {ops.map((op) => (
          <li key={op.id} className="break-words font-code-sm text-code-sm text-on-surface-variant">
            <span className="text-on-surface">{opWords(op).what}</span> · {opWords(op).by} · {op.state}
            {op.run !== null && ` · run ${op.run}`}
            {op.started_at && (
              <>
                {" · "}
                <RelativeTime iso={op.started_at} fallback="at a time that cannot be read" />
              </>
            )}
            {op.outcome && <span className="block whitespace-pre-wrap text-muted">{op.outcome}</span>}
          </li>
        ))}
      </ul>
    </details>
  );
}
