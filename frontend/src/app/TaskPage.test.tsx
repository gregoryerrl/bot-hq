import { act, render, screen, fireEvent, waitFor, within } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Link, MemoryRouter, Route, Routes, useLocation } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { TaskPage } from "./TaskPage";
import { Providers } from "../Providers";
import type {
  ArchiveEventView,
  MessageView,
  NativeHealthView,
  OpView,
  RoomStopView,
  RunDetail,
  RunView,
  TaskPageView,
  TaskView,
  UnsettledView,
  ViewOpenView,
} from "../lib/bindings";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));
// The pane itself has its own tests. Here it stands in as what the page gives
// it, and shows nothing. Like the real one it asks for its opening once, a
// moment after it is mounted (the real one listens first), with the `open` it
// holds by then, and not at all when it is gone by then. A test can hold that
// moment back: `pane.listening`.
const pane = vi.hoisted(() => ({ listening: null as Promise<void> | null }));
vi.mock("../components/TerminalPane", async () => {
  const { useEffect, useRef } = await import("react");
  return {
    TerminalPane: ({ open, label }: { open: () => Promise<unknown>; label: string }) => {
      const openRef = useRef(open);
      openRef.current = open;
      useEffect(() => {
        let gone = false;
        void (pane.listening ?? Promise.resolve()).then(() => {
          if (!gone) openRef.current().catch(() => {});
        });
        return () => {
          gone = true;
        };
      }, []);
      return <div data-testid="terminal-pane" aria-label={label} />;
    },
  };
});
const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);

const ready: NativeHealthView = {
  standing: "ready",
  note: null,
  watcher: { looked_at: "2026-11-12T01:00:00Z", list_readable: true, trouble: null },
  library_push: null,
  late_end: null,
};

function run(over: Partial<RunView> = {}): RunView {
  return {
    id: 1,
    name: "bothq-pilot-1-a1b2",
    session: "2db186c2-0000-4000-8000-000000000001",
    short: "2db186c2",
    sight: "working",
    waiting_for: null,
    last_seen_at: "2026-11-12T01:00:00Z",
    unknown_because: null,
    identity_doubt: null,
    last_alive_sight: null,
    last_alive_at: null,
    refused: [],
    attached: false,
    last_line: "Reading the README.",
    asking: null,
    started_at: "2026-11-12T00:00:00Z",
    ended_at: null,
    worktree_path: "/c/.claude/worktrees/tidy",
    branch: "tidy",
    base_commit: null,
    waiting: 0,
    waits_because: null,
    on_their_way: 0,
    uncertain: 0,
    copies: 0,
    turn_ends: 0,
    told_turn_ends: 0,
    told_unsure: null,
    failed_turn: null,
    runtime: "claude_code",
    ...over,
  };
}

function task(over: Partial<TaskView> = {}): TaskView {
  return {
    id: 10,
    start_request: null,
    number: 1,
    title: "Tidy the README",
    file_path: "tasks/0001-tidy-the-readme.md",
    status: "running",
    status_by: "user",
    status_at: "2026-11-12T00:00:00Z",
    hold: false,
    problem: null,
    undecided: 0,
    unsettled: [],
    run: run(),
    archived_at: null,
    archived_by: null,
    ...over,
  };
}

function message(over: Partial<MessageView> = {}): MessageView {
  return {
    id: 1,
    tag: "bhq-fu-aaaa",
    text: "Also update the README.",
    from: "user",
    state: "queued",
    route: null,
    offers: 0,
    created_at: "2026-11-12T00:40:00Z",
    claimed_at: null,
    accepted_at: null,
    sent_again: false,
    ...over,
  };
}

const unsettled = (kind: string, state: string, of: number | null = 1, settlesRetired = false): UnsettledView => ({
  op: 5,
  kind,
  state,
  run: of,
  started_at: "2026-11-12T00:30:00Z",
  settles_retired: settlesRetired,
});

/** A task's page: the task, its runs (the task's own run first, when it has one), and its file. */
function page(
  t: TaskView,
  over: { runs?: RunDetail[]; ops?: OpView[]; archive?: ArchiveEventView[]; file?: TaskPageView["file"]; file_problem?: string | null } = {},
): TaskPageView {
  return {
    detail: {
      project: "pilot",
      task: t,
      start_requests: [],
      runs: over.runs ?? (t.run ? [{ run: t.run, messages: [], copies: [], requested: null }] : []),
      ops: over.ops ?? [],
      archive: over.archive ?? [],
    },
    file:
      over.file === undefined
        ? { path: t.file_path, source: "https://example.com/issue/7", brief: "Make the README **shorter**.", decisions: "", log: "- started" }
        : over.file,
    file_problem: over.file_problem ?? null,
  };
}

/** What each command answers with; a function is called with the command's arguments. */
function answers(table: Record<string, unknown>) {
  mockInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
    if (cmd === "native_health" && !("native_health" in table)) return ready;
    // What `Providers` reads once on mount, for the classic sessions' stores.
    if (cmd === "get_session_runtime") return [];
    if (!(cmd in table)) throw { kind: "Internal", message: `no answer for ${cmd}` };
    const answer = table[cmd];
    return typeof answer === "function" ? (answer as (a: unknown) => unknown)(args) : answer;
  });
}
const asked = (cmd: string) => mockInvoke.mock.calls.filter(([c]) => c === cmd).map(([, args]) => args);

/** An answer the test gives when it chooses to. */
function held<T>() {
  let give!: (value: T) => void;
  let refuse!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    give = res;
    refuse = rej;
  });
  return { promise, give, refuse };
}

/** What the page's place in the history carries. */
function Carried() {
  return <div data-testid="carried">{JSON.stringify(useLocation().state)}</div>;
}

let qc: QueryClient;
/** `kept`: what the window still holds of the task from an earlier look, with the app's own
 *  rule for how long such a reading is not asked for again. */
function renderPage(state?: unknown, pathname = "/projects/pilot/tasks/10", kept?: TaskPageView) {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false, ...(kept ? { staleTime: 5_000 } : {}) } } });
  if (kept) qc.setQueryData(["native_task_detail", { task: 10 }], { value: kept, issued: 0 });
  return render(
    <QueryClientProvider client={qc}>
      <MemoryRouter initialEntries={[{ pathname, state }]}>
        <Routes>
          <Route
            path="projects/:project/tasks/:task"
            element={
              <>
                <TaskPage />
                <Carried />
                <Link to="/projects/pilot/tasks/11">to task eleven</Link>
              </>
            }
          />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}
/** Read the task again, as a change said by the backend would. */
const readAgain = () => qc.invalidateQueries({ queryKey: ["native_task_detail"] });

const opened = (over: Partial<Extract<ViewOpenView, { outcome: "opened" }>> = {}): ViewOpenView => ({
  outcome: "opened",
  key: "native:run:1",
  run: 1,
  view: 3,
  snapshot_b64: "",
  end: 0,
  terminal: 4,
  cols: 120,
  rows: 30,
  wakes: false,
  ...over,
});

const report = (state: string, code: string, text: string, of: number | null = 1) => ({ op: 9, run: of, state, code, text });

/** Let what was just answered be taken, when nothing on the page is to change by it. */
const settle = () => act(async () => void (await new Promise((done) => setTimeout(done, 20))));

beforeEach(() => {
  mockInvoke.mockReset();
  mockListen.mockReset();
  mockListen.mockImplementation(async () => () => {});
  pane.listening = null;
});

describe("TaskPage — the task", () => {
  it("shows the task's file as it is now, and what its session was last seen doing", async () => {
    answers({ native_task_detail: page(task({ run: run({ sight: "waiting", waiting_for: "permission prompt" }) })) });
    renderPage();
    expect(await screen.findByRole("heading", { name: /#1 Tidy the README/ })).toBeTruthy();
    expect(screen.getByText("In progress")).toBeTruthy();
    expect(screen.getByText("Waiting for you")).toBeTruthy();
    expect(screen.getByText("Reading the README.")).toBeTruthy();
    // The file: where it comes from, its brief (as markdown), its log.
    expect(screen.getByText("From: https://example.com/issue/7")).toBeTruthy();
    expect(screen.getByText("shorter").tagName).toBe("STRONG");
    expect(screen.getByText("started")).toBeTruthy();
    expect(screen.getByText("None is noted.")).toBeTruthy();
    expect(asked("native_task_detail")).toEqual([{ task: 10 }]);
    // Where Deliver now is not refused, the message box says what it does.
    expect(screen.getByText(/otherwise the message waits, and Deliver now sends it\./)).toBeTruthy();
  });

  it("does not promise Deliver now in the message box of a task on hold or of a session open in a view", async () => {
    for (const over of [{ hold: true }, { run: run({ attached: true }) }]) {
      answers({ native_task_detail: page(task(over)) });
      const { unmount } = renderPage();
      const messages = within(await screen.findByRole("region", { name: "Messages" }));
      expect(messages.queryByText(/Deliver now sends it/)).toBeNull();
      expect(messages.getByText(/otherwise the message waits\.$/)).toBeTruthy();
      unmount();
    }
  });

  // The reproducer of 2026-11-23: a session last seen idle whose worker Claude Code retired, with a message waiting.
  it("shows a session not known now with what is missing, keeps its last sighting alive as history, and offers nothing bot-hq refuses", async () => {
    const why =
      "row_unclear: Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `blocked`, not `done` or `stopped`";
    const live = run({
      sight: "unknown",
      unknown_because: why,
      last_alive_sight: "idle",
      last_alive_at: "2026-11-12T00:30:00Z",
      refused: ["deliver_now", "stop", "open"],
      waiting: 1,
      waits_because: `${why}, so whether the session has a process cannot be told. The message is kept`,
    });
    answers({ native_task_detail: page(task({ run: live }), { runs: [{ run: live, messages: [message()], copies: [], requested: null }] }) });
    renderPage();
    const card = await screen.findByRole("region", { name: "The task's session" });
    expect(within(card).getByText("Not known")).toBeTruthy();
    expect(within(card).getByText(/What Claude Code's list shows of the session now is not known: .*its state is `blocked`/)).toBeTruthy();
    expect(within(card).getByText(/Last seen alive \(idle\)/)).toBeTruthy();
    expect(within(card).queryByText(/· seen /)).toBeNull();
    // Nothing bot-hq refuses on this evidence is offered: no Deliver now, no Stop, no new terminal.
    for (const refused of ["Deliver now", "Stop", "Open its terminal"]) expect(screen.queryByRole("button", { name: refused }), refused).toBeNull();
    expect(within(card).getByRole("button", { name: "Remove its session…" })).toBeTruthy();
    expect(screen.getByText(/^Its terminal cannot be opened now: .*its state is `blocked`/)).toBeTruthy();
    // A message can still be written: it is kept, and the box says what becomes of it, without
    // promising the Deliver now that is refused.
    expect(screen.getByRole("textbox", { name: "A message for the session" })).toBeTruthy();
    const messages = within(screen.getByRole("region", { name: "Messages" }));
    expect(messages.getByText(/A message is kept: it goes at the session's next turn end, if the session is alive and has one, or with a wake once the list shows it stopped/)).toBeTruthy();
    expect(messages.queryByText(/Deliver now sends it/)).toBeNull();
    expect(messages.getByText(/otherwise the message waits\.$/)).toBeTruthy();
  });

  it("says what is wrong with the task's file in the file's place, and still shows the rest", async () => {
    answers({
      native_task_detail: page(task({ problem: "tasks/0001-tidy-the-readme.md is not a task file" }), {
        file: null,
        file_problem: "tasks/0001-tidy-the-readme.md is not a task file: it has no front matter. Look at the project's task files again",
      }),
    });
    renderPage();
    expect(await screen.findByText(/it has no front matter/)).toBeTruthy();
    expect(screen.queryByText("Brief")).toBeNull();
    expect(screen.getByText("Working")).toBeTruthy();
  });

  // The address names a project and a task; the task says which project it is of.
  it("leads back to the project the task is of, whatever the address says", async () => {
    const elsewhere = page(task());
    elsewhere.detail.project = "other project";
    answers({ native_task_detail: elsewhere });
    renderPage(undefined, "/projects/pilot/tasks/10");
    await screen.findByRole("heading", { name: /#1 Tidy the README/ });
    const back = screen.getByRole("link", { name: "other project" });
    expect(back.getAttribute("href")).toBe("/projects/other%20project");
    expect(screen.queryByRole("link", { name: "pilot" })).toBeNull();
  });

  it("says so, and asks for nothing, when the address names no task", async () => {
    answers({});
    renderPage(undefined, "/projects/pilot/tasks/latest");
    expect(await screen.findByText("This address names no task.")).toBeTruthy();
    expect(asked("native_task_detail")).toEqual([]);
    expect(screen.getByRole("link", { name: "pilot" }).getAttribute("href")).toBe("/projects/pilot");
  });

  it("says so, and offers to try again, when the task cannot be read", async () => {
    let fail = true;
    answers({ native_task_detail: () => (fail ? Promise.reject({ kind: "Internal", message: "database is locked" }) : page(task())) });
    renderPage();
    expect(await screen.findByText("The task could not be read")).toBeTruthy();
    expect(screen.getByText("database is locked")).toBeTruthy();
    expect(asked("native_task_detail")).toHaveLength(1);
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("heading", { name: /#1 Tidy the README/ })).toBeTruthy();
  });

  // A status is somebody's word: one said by mistake is taken back without touching the session.
  it("lets a task that was marked done be reopened while its session remains", async () => {
    answers({
      native_task_detail: page(task({ status: "done" })),
      native_task_set_status: { status: "agreed", log: { written: true, account: "wrote tasks/0001.md", why_not: null, warning: null } },
    });
    renderPage();
    const status = await screen.findByRole("region", { name: "The task's status" });
    // Not back to an idea: its session is not over.
    expect(within(status).getAllByRole("button").map((b) => b.textContent)).toEqual(["Agree", "Drop", "Archive"]);
    fireEvent.click(within(status).getByRole("button", { name: "Agree" }));
    await waitFor(() => expect(asked("native_task_set_status")).toEqual([{ task: 10, status: "agreed" }]));
    expect(await screen.findByText("The task is agreed now")).toBeTruthy();
    // Nothing of the session was asked for.
    expect(mockInvoke.mock.calls.map(([c]) => c).filter((c) => /stop|remove|hold/.test(c))).toEqual([]);
  });

  // A task is replanned only when no session of it is going, however that session was last seen.
  it("offers no way back to an idea while the task's session is not over, and says why", async () => {
    answers({ native_task_detail: page(task({ status: "running", run: run({ sight: "no_process" }) })) });
    renderPage();
    const status = await screen.findByRole("region", { name: "The task's status" });
    expect(within(status).getAllByRole("button").map((b) => b.textContent)).toEqual(["Agree", "Done", "Drop"]);
    expect(within(status).getByText(/Back to an idea is offered once its session is over/)).toBeTruthy();
  });

  it("offers the way back to an idea once the task has no session that is not over", async () => {
    answers({
      native_task_detail: page(task({ status: "done", run: null })),
      native_task_set_status: { status: "idea", log: { written: true, account: "wrote tasks/0001.md", why_not: null, warning: null } },
    });
    renderPage();
    const status = await screen.findByRole("region", { name: "The task's status" });
    expect(within(status).getAllByRole("button").map((b) => b.textContent)).toEqual(["Back to an idea", "Agree", "Drop", "Archive"]);
    expect(within(status).queryByText(/Back to an idea is offered once/)).toBeNull();
    fireEvent.click(within(status).getByRole("button", { name: "Back to an idea" }));
    await waitFor(() => expect(asked("native_task_set_status")).toEqual([{ task: 10, status: "idea" }]));
  });

  // Archiving is organization only: asked of the project the page is under, and nothing of the session is asked for.
  it("archives a done task from its page, and says bot-hq's refusal for one a stale page showed as done", async () => {
    let reply: unknown = {
      task: 10, code: "archived", changed: true, number: 1, status: "done", archived_at: "2026-11-12T03:00:00Z", archived_by: "user",
      text: "task 1 is archived: the planner lists it under Archived. Its file, its runs, any session of it, its terminal and its worktree are left as they were.",
    };
    answers({ native_task_detail: page(task({ status: "done" })), native_task_archive: () => Promise.resolve(reply) });
    renderPage();
    const status = await screen.findByRole("region", { name: "The task's status" });
    expect(within(status).getByText(/Archiving only puts a done task away/)).toBeTruthy();
    fireEvent.click(within(status).getByRole("button", { name: "Archive" }));
    await waitFor(() => expect(asked("native_task_archive")).toEqual([{ project: "pilot", task: 10 }]));
    expect(await screen.findByText("The task is archived")).toBeTruthy();
    expect(screen.getByText(/left as they were/)).toBeTruthy();
    // The page was read while the task was done; it has been reopened since: bot-hq refuses, and says what it is.
    reply = { task: 10, code: "not_done", changed: false, number: 1, status: "agreed", archived_at: null, archived_by: null, text: "task 1 is agreed, and only a done task is archived: nothing was changed" };
    fireEvent.click(within(status).getByRole("button", { name: "Archive" }));
    expect(await screen.findByText("The task was not archived")).toBeTruthy();
    expect(screen.getByText(/only a done task is archived: nothing was changed/)).toBeTruthy();
    expect(mockInvoke.mock.calls.map(([c]) => c).filter((c) => /stop|remove|hold|release|view/.test(c))).toEqual([]);
  });

  // The address only says where the page was reached from: the archive is asked of the task's own project.
  it("archives under the task's own project, whatever project the address names", async () => {
    answers({
      native_task_detail: page(task({ status: "done" })),
      native_task_archive: { task: 10, code: "archived", changed: true, number: 1, status: "done", archived_at: "2026-11-12T03:00:00Z", archived_by: "user", text: "task 1 is archived" },
    });
    renderPage(undefined, "/projects/elsewhere/tasks/10");
    const status = await screen.findByRole("region", { name: "The task's status" });
    fireEvent.click(within(status).getByRole("button", { name: "Archive" }));
    await waitFor(() => expect(asked("native_task_archive")).toEqual([{ project: "pilot", task: 10 }]));
  });

  // An archived task is read whole by its address: its session, its history, and Restore.
  it("shows an archived task whole, with who archived it, its archive history, and Restore", async () => {
    const archived = task({ status: "done", archived_at: "2026-11-12T03:00:00Z", archived_by: "driver" });
    answers({
      native_task_detail: page(archived, {
        archive: [
          { id: 1, action: "archived", by: "user", status: "done", at: "2026-11-12T01:00:00Z" },
          { id: 2, action: "reopened", by: "driver", status: "agreed", at: "2026-11-12T02:00:00Z" },
          { id: 3, action: "archived", by: "driver", status: "done", at: "2026-11-12T03:00:00Z" },
        ],
      }),
      native_task_restore: {
        task: 10, code: "restored", changed: true, number: 1, status: "done", archived_at: null, archived_by: null,
        text: "task 1 is restored: it is among the planner's tasks again, as it was.",
      },
    });
    renderPage();
    expect(await screen.findByText("archived")).toBeTruthy();
    const status = screen.getByRole("region", { name: "The task's status" });
    expect(within(status).getByText(/by the Driver/)).toBeTruthy();
    // Not offered a second archive; its session is still shown as it is.
    expect(within(status).getAllByRole("button").map((b) => b.textContent)).toEqual(["Agree", "Drop", "Restore"]);
    expect(screen.getByRole("region", { name: "The task's session" })).toBeTruthy();
    const history = screen.getByRole("group", { name: "The task's archive history" });
    expect(within(history).getAllByRole("listitem").map((li) => li.textContent?.split(" · ").slice(0, 3).join(" · "))).toEqual([
      "Archived · by the Driver · done",
      "Taken out of the archive by a status · by the Driver · agreed",
      "Archived · by you · done",
    ]);
    fireEvent.click(within(status).getByRole("button", { name: "Restore" }));
    await waitFor(() => expect(asked("native_task_restore")).toEqual([{ project: "pilot", task: 10 }]));
    expect(await screen.findByText("The task is restored")).toBeTruthy();
  });

  // A page read before the session started still shows the button: bot-hq refuses, and the refusal is said.
  it("says bot-hq's refusal when a page from before the start asks for an idea", async () => {
    const refusal = "task 1 is not put back to an idea while its run bhq-pilot-t1-r1-a1b2 has not ended, whatever its session was last seen doing: nothing was changed.";
    answers({
      native_task_detail: page(task({ status: "agreed", run: null })),
      native_task_set_status: () => Promise.reject({ kind: "Internal", message: refusal }),
    });
    renderPage();
    const status = await screen.findByRole("region", { name: "The task's status" });
    fireEvent.click(within(status).getByRole("button", { name: "Back to an idea" }));
    expect(await screen.findByText("Mark: it could not be asked")).toBeTruthy();
    expect(screen.getByText(refusal)).toBeTruthy();
    expect(asked("native_task_set_status")).toEqual([{ task: 10, status: "idea" }]);
  });

  // An idea already, with a session that is not over (from before bot-hq refused that): put right by an
  // ordinary mark, and never started a second time from here.
  it("puts right a task that is an idea while its session is not over, by an ordinary mark", async () => {
    answers({
      native_task_detail: page(task({ status: "idea", run: run({ sight: "idle" }) })),
      native_task_set_status: { status: "agreed", log: { written: true, account: "wrote tasks/0001.md", why_not: null, warning: null } },
    });
    renderPage();
    const status = await screen.findByRole("region", { name: "The task's status" });
    expect(within(status).getAllByRole("button").map((b) => b.textContent)).toEqual(["Agree", "Done", "Drop"]);
    expect(within(status).getByText(/This task is an idea while its session is not over/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Start its session" })).toBeNull();
    fireEvent.click(within(status).getByRole("button", { name: "Agree" }));
    await waitFor(() => expect(asked("native_task_set_status")).toEqual([{ task: 10, status: "agreed" }]));
    expect(mockInvoke.mock.calls.map(([c]) => c).filter((c) => /start|stop|remove|hold|release/.test(c))).toEqual([]);
  });

  it("starts a task that has no session, and shows what the start answered", async () => {
    answers({
      native_task_detail: page(task({ status: "agreed", run: null })),
      native_task_start: { report: report("failed", "checkout_in_use", "task 2 is still in the project's checkout itself", null), log: null, left_over: null },
    });
    renderPage();
    expect(await screen.findByText("The task has no session that is not over.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Start its session" }));
    expect(await screen.findByText("Start: not done")).toBeTruthy();
    expect(screen.getByText("checkout_in_use")).toBeTruthy();
    expect(asked("native_task_start")).toEqual([{ task: 10 }]);
  });

  it("asks a start to wait for room, shows it waiting with its cancel, and lists every request with what came of it", async () => {
    const asked_for = { by: "user", model: null, effort: null, wait_text: null, checks: 0, next_check_at: null, request_op: null, claim_op: null, outcome: null, outcome_text: null, cancelled_by: null, claimed_at: null, ended_at: null, room_stops: [] as RoomStopView[] };
    const waiting = { ...asked_for, id: 7, task: 10, state: "pending", by: "driver", waits_because: "checkout_in_use", created_at: "2026-11-12T02:00:00Z" };
    const earlier = { ...asked_for, id: 3, task: 10, state: "settled", waits_because: null, outcome: "stale", outcome_text: "on_hold: task 1 was put on hold while its start waited", created_at: "2026-11-12T01:00:00Z" };
    const shown = page(task({ status: "agreed", run: null, start_request: waiting }));
    shown.detail.start_requests = [waiting, earlier];
    answers({
      native_task_detail: shown,
      native_start_request_cancel: { cancelled: true, state: "cancelled", text: "Start request 7 is cancelled: nothing was launched for it, and nothing will be." },
    });
    renderPage();
    expect(await screen.findByText(/Waiting to start \(request 7, asked for by the Driver\): another task's session is in the project's checkout itself\./)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Start its session" })).toBeNull();
    expect(screen.getByTestId("start-request-3").textContent).toContain("not started: the task changed while it waited");
    expect(screen.getByTestId("start-request-3").textContent).toContain("on_hold: task 1 was put on hold");
    expect(screen.getByTestId("start-request-7").textContent).toContain("waiting");
    fireEvent.click(screen.getByRole("button", { name: "Cancel the waiting start" }));
    expect(await screen.findByText("Cancel the waiting start: done")).toBeTruthy();
    expect(asked("native_start_request_cancel")).toEqual([{ project: "pilot", request: 7 }]);
    expect(asked("native_task_start")).toEqual([]);
  });

  it("shows, under a request, each stop made to make room for it: cancelled after its stop, and one not confirmed, said as they are", async () => {
    const asked_for = { by: "user", model: null, effort: null, wait_text: null, checks: 0, next_check_at: null, request_op: null, claim_op: null, outcome: null, outcome_text: null, claimed_at: null, ended_at: null };
    const stopped: RoomStopView = { op: 21, task: 1, number: 1, run: 1, state: "succeeded", outcome: "stopped: session 2db186c2 was stopped to make room for task 10 (start request 7, asked for by you)", sending: true, started_at: null, finished_at: null };
    const unconfirmed: RoomStopView = { ...stopped, op: 25, number: 4, state: "unknown", outcome: "stop_unconfirmed: session 5d1c0a2e was told to stop to make room, and its stopped state could not be confirmed: Claude Code's list of sessions could not be read" };
    const cancelled = { ...asked_for, id: 7, task: 10, state: "cancelled", cancelled_by: "user", waits_because: null, created_at: "2026-11-12T01:00:00Z", room_stops: [stopped] };
    const waiting = { ...asked_for, id: 9, task: 10, state: "pending", cancelled_by: null, waits_because: "at_capacity", created_at: "2026-11-12T02:00:00Z", room_stops: [unconfirmed] };
    const shown = page(task({ status: "agreed", run: null, start_request: waiting }));
    shown.detail.start_requests = [waiting, cancelled];
    answers({ native_task_detail: shown });
    renderPage();
    expect(await screen.findByTestId("room-stops-7")).toBeTruthy();
    const made = screen.getByTestId("room-stops-7").textContent ?? "";
    expect(made).toContain("Stop of task 1's idle session to make room (operation 21) · stopped");
    expect(screen.getByTestId("start-request-7").textContent).toContain("cancelled by you");
    const unsure = screen.getByTestId("room-stops-9").textContent ?? "";
    expect(unsure).toContain("Stop of task 4's idle session to make room (operation 25) · told to stop, stopped state not confirmed: not known whether it stopped");
    expect(unsure).toContain("Claude Code's list of sessions could not be read");
    expect(unsure).not.toContain("still shown with a process");
    // The waiting start's own note says the same, beside the request.
    expect(screen.getAllByText("Stop of task 4's idle session to make room (operation 25): told to stop, stopped state not confirmed: not known whether it stopped.").length).toBeGreaterThan(0);
  });

  it("starts with the ordinary Start, which waits for room when the project has none", async () => {
    answers({
      native_task_detail: page(task({ status: "agreed", run: null })),
      native_task_start: { report: report("waiting", "waiting_for_room", "Nothing was launched: the start waits for room as start request 4.", null), log: null, left_over: null, request: 4 },
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Start its session" }));
    expect(await screen.findByText("Start: waiting for room")).toBeTruthy();
    expect(asked("native_task_start")).toEqual([{ task: 10 }]);
  });
});

describe("TaskPage — where the planner stands", () => {
  it("says so, and reads nothing of the task, while the planner is not ready", async () => {
    answers({ native_health: { ...ready, standing: "unavailable", note: "this platform has no Unix sockets", watcher: null } });
    renderPage();
    expect(await screen.findByText("The planner is not available in this run of the app")).toBeTruthy();
    expect(screen.getByText("this platform has no Unix sockets")).toBeTruthy();
    expect(asked("native_task_detail")).toEqual([]);
  });
});

// The page asks for nothing again by itself: rendered inside the real
// `Providers`, so the wire from the event to this page's read is what is tested.
describe("TaskPage — `native:changed`", () => {
  it("reads the task again when the backend says something changed", async () => {
    const handlers = new Map<string, (payload: unknown) => void>();
    mockListen.mockImplementation(async (name, cb) => {
      handlers.set(name as string, (payload) => (cb as (e: { payload: unknown }) => void)({ payload }));
      return () => {};
    });
    let current = task({ run: run({ sight: "working" }) });
    answers({ native_task_detail: () => page(current) });
    render(
      <Providers>
        <MemoryRouter initialEntries={["/projects/pilot/tasks/10"]}>
          <Routes>
            <Route path="projects/:project/tasks/:task" element={<TaskPage />} />
          </Routes>
        </MemoryRouter>
      </Providers>,
    );
    expect(await screen.findByText("Working")).toBeTruthy();
    expect(asked("native_task_detail")).toHaveLength(1);
    current = task({ run: run({ sight: "no_process" }) });
    await waitFor(() => expect(handlers.has("native:changed")).toBe(true));
    handlers.get("native:changed")!({ project: "pilot" });
    expect(await screen.findByText("Asleep")).toBeTruthy();
    expect(asked("native_task_detail")).toHaveLength(2);
  });
});

describe("TaskPage — messages", () => {
  it("sends the session a message, empties the box, and says that it is saved", async () => {
    answers({
      native_task_detail: page(task()),
      native_task_follow_up: { tag: "bhq-fu-bbbb", report: report("nothing", "session_alive", "it goes at the session's next turn end") },
    });
    renderPage();
    const box = (await screen.findByLabelText("A message for the session")) as HTMLTextAreaElement;
    const send = screen.getByRole("button", { name: "Send" }) as HTMLButtonElement;
    expect(send.disabled).toBe(true);
    fireEvent.change(box, { target: { value: "Also update the README." } });
    fireEvent.click(send);
    await waitFor(() => expect(asked("native_task_follow_up")).toEqual([{ task: 10, run: 1, text: "Also update the README." }]));
    expect(await screen.findByText("The message is saved (bhq-fu-bbbb)")).toBeTruthy();
    await waitFor(() => expect(box.value).toBe(""));
  });

  // Finding 166f8e9f. What is typed while a message is on its way would be wiped with the box
  // when the answer comes, though it was never sent. So the box is locked for that while.
  it("locks the message box while its message is being sent, and empties only what was sent", async () => {
    const sending = held<unknown>();
    answers({ native_task_detail: page(task()), native_task_follow_up: () => sending.promise });
    renderPage();
    const box = (await screen.findByLabelText("A message for the session")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Also update the README." } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(box.disabled).toBe(true));
    expect(box.value).toBe("Also update the README.");
    sending.give({ tag: "bhq-fu-bbbb", report: report("nothing", "session_alive", "it goes at the next turn end") });
    await waitFor(() => expect(box.value).toBe(""));
    expect(box.disabled).toBe(false);
    expect(asked("native_task_follow_up")).toEqual([{ task: 10, run: 1, text: "Also update the README." }]);
  });

  // Finding d81540a3: while a message is on its way the box is locked, and so is every other
  // way of putting text into it. What was added then would go with the box at the answer.
  it("lets no text be put into the box while its message is being sent", async () => {
    const sending = held<unknown>();
    const t = task();
    const over = run({ id: 7, name: "bothq-pilot-1-0000", ended_at: "2026-11-11T20:00:00Z" });
    answers({
      native_task_detail: page(t, {
        runs: [
          { run: t.run as RunView, messages: [], copies: [], requested: null },
          { run: over, messages: [message({ tag: "never", text: "And spaces.", state: "queued" })], copies: [], requested: null },
        ],
      }),
      native_task_follow_up: () => sending.promise,
    });
    renderPage();
    const box = (await screen.findByLabelText("A message for the session")) as HTMLTextAreaElement;
    const use = () => within(screen.getByTestId("message-never")).getByRole("button", { name: "Use its text for a new message" }) as HTMLButtonElement;
    expect(use().disabled).toBe(false);
    fireEvent.change(box, { target: { value: "Use tabs." } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(box.disabled).toBe(true));
    expect(use().disabled).toBe(true);
    fireEvent.click(use());
    expect(box.value).toBe("Use tabs.");
    sending.give({ tag: "bhq-fu-bbbb", report: report("nothing", "session_alive", "it goes at the next turn end") });
    await waitFor(() => expect(box.value).toBe(""));
    // Once the message is saved, the text can be taken, and stays.
    await waitFor(() => expect(use().disabled).toBe(false));
    fireEvent.click(use());
    expect(box.value).toBe("And spaces.");
  });

  // A text that is handed back, or taken for a new message, is added to what the box holds.
  it("adds a text to the box without wiping what is being written there", async () => {
    const t = task({ undecided: 1 });
    const over = run({ id: 7, name: "bothq-pilot-1-0000", ended_at: "2026-11-11T20:00:00Z" });
    answers({
      native_task_detail: page(t, {
        runs: [
          { run: t.run as RunView, messages: [], copies: [], requested: null },
          { run: over, messages: [message({ tag: "old", text: "Use tabs.", state: "uncertain" }), message({ tag: "never", text: "And spaces.", state: "queued" })], copies: [], requested: null },
        ],
      }),
      native_follow_up_send_again: { outcome: "run_over", text: "Use tabs." },
    });
    renderPage();
    const box = (await screen.findByLabelText("A message for the session")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "A draft." } });
    fireEvent.click(within(screen.getByTestId("message-old")).getByRole("button", { name: "Send again…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Send again" }));
    await waitFor(() => expect(box.value).toBe("A draft.\n\nUse tabs."));
    fireEvent.click(within(screen.getByTestId("message-never")).getByRole("button", { name: "Use its text for a new message" }));
    expect(box.value).toBe("A draft.\n\nUse tabs.\n\nAnd spaces.");
  });

  it("keeps the words in the box when the message could not be asked for", async () => {
    answers({
      native_task_detail: page(task()),
      native_task_follow_up: () => Promise.reject({ kind: "Internal", message: "task 10 has no session to send a follow-up to" }),
    });
    renderPage();
    const box = (await screen.findByLabelText("A message for the session")) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: "Also update the README." } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(await screen.findByText("Message: it could not be asked")).toBeTruthy();
    expect(box.value).toBe("Also update the README.");
  });

  // A message is for a session: the runner takes none for a run that has none yet.
  it("offers a Codex worker's run its controls by its thread, and no terminal", async () => {
    const codex = { thread: "019a-thread", thread_status: "idle", dispatch: "accepted", rested_at: "2026-12-06T10:00:00Z", cleanup_doubt: null, observe_error: null, removal: null, daemon_lost: null, last_commit: null, context: null };
    const live = run({ session: null, short: null, sight: "working", runtime: "codex", codex, refused: ["open"], waiting: 1 });
    answers({ native_task_detail: page(task({ run: live }), { runs: [{ run: live, messages: [message()], copies: [], requested: null }] }) });
    renderPage();
    const card = await screen.findByRole("region", { name: "The task's session" });
    expect(within(card).getByText("Working")).toBeTruthy();
    expect(within(card).queryByText("No session yet")).toBeNull();
    for (const offered of ["Stop", "Deliver now"]) expect(screen.getByRole("button", { name: offered }), offered).toBeTruthy();
    expect(within(card).getByRole("button", { name: "Remove its session…" })).toBeTruthy();
    expect(screen.getByRole("textbox", { name: "A message for the session" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open its terminal" })).toBeNull();
    expect(screen.queryByRole("region", { name: "The session's terminal" })).toBeNull();
  });

  it("offers no message box to a task whose run has no session", async () => {
    answers({ native_task_detail: page(task({ run: run({ session: null, short: null, sight: "unknown" }) })) });
    renderPage();
    expect(await screen.findByText("A message is for a session: this task has none to send it to.")).toBeTruthy();
    expect(screen.queryByLabelText("A message for the session")).toBeNull();
  });

  it("lists a session's messages in the order they stand in line, each with where it stands", async () => {
    const t = task({ run: run({ waiting: 1, uncertain: 1 }), undecided: 1 });
    answers({
      native_task_detail: page(t, {
        runs: [
          {
            run: t.run as RunView,
            messages: [
              message({ tag: "m1", text: "First.", state: "accepted" }),
              message({ tag: "m2", text: "Second.", state: "uncertain", sent_again: true }),
              message({ tag: "m3", text: "Third.", state: "queued", from: "driver" }),
            ],
            copies: [],
            requested: null,
          },
        ],
      }),
    });
    renderPage();
    await screen.findByTestId("message-m1");
    expect(screen.getAllByTestId(/^message-/).map((m) => m.getAttribute("data-testid"))).toEqual(["message-m1", "message-m2", "message-m3"]);
    expect(within(screen.getByTestId("message-m1")).getByText("Arrived")).toBeTruthy();
    expect(within(screen.getByTestId("message-m1")).queryAllByRole("button")).toEqual([]);
    const second = screen.getByTestId("message-m2");
    expect(within(second).getByText("Never seen to arrive")).toBeTruthy();
    expect(within(second).getByText(/sent again/)).toBeTruthy();
    expect(within(second).getAllByRole("button").map((b) => b.textContent)).toEqual(["Send again…", "Drop…"]);
    const third = screen.getByTestId("message-m3");
    expect(within(third).getByText("Waits")).toBeTruthy();
    expect(within(third).getByText(/The Driver/)).toBeTruthy();
    expect(within(third).getAllByRole("button").map((b) => b.textContent)).toEqual(["Drop…"]);
  });

  it("asks before it sends a message again, and says that the session may be told twice", async () => {
    const t = task({ run: run({ uncertain: 1 }), undecided: 1 });
    answers({
      native_task_detail: page(t, { runs: [{ run: t.run as RunView, messages: [message({ tag: "m2", state: "uncertain" })], copies: [], requested: null }] }),
      native_follow_up_send_again: { outcome: "queued", tag: "bhq-fu-cccc", report: report("nothing", "session_alive", "it goes at the next turn end") },
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Send again…" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/the session may then be told the same thing twice/)).toBeTruthy();
    expect(within(dialog).getByText("Also update the README.")).toBeTruthy();
    expect(asked("native_follow_up_send_again")).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Send again" }));
    await waitFor(() => expect(asked("native_follow_up_send_again")).toEqual([{ tag: "m2" }]));
    expect(await screen.findByText("Sent again: it waits as bhq-fu-cccc, in the old message's place")).toBeTruthy();
    // The saved message's own warning stays on the page after the dialog.
    expect(screen.getByText(/A wake that carried the old message and was given up can still arrive/)).toBeTruthy();
  });

  // Finding e1a8eeef, the visible half: a message of a run that is over is
  // still the user's to decide, and nobody sends it on for that run.
  it("shows an earlier session's messages, and hands a message's text back when its run is over", async () => {
    const t = task({ undecided: 1 });
    const over = run({ id: 7, name: "bothq-pilot-1-0000", ended_at: "2026-11-11T20:00:00Z" });
    answers({
      native_task_detail: page(t, {
        runs: [
          { run: t.run as RunView, messages: [], copies: [], requested: null },
          { run: over, messages: [message({ tag: "old", text: "Use tabs.", state: "uncertain" })], copies: [], requested: null },
        ],
      }),
      native_follow_up_send_again: { outcome: "run_over", text: "Use tabs." },
    });
    renderPage();
    const old = await screen.findByTestId("message-old");
    expect(screen.getByText(/An earlier session/)).toBeTruthy();
    expect(within(old).getByText(/its run is over/)).toBeTruthy();
    fireEvent.click(within(old).getByRole("button", { name: "Send again…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Send again" }));
    expect(await screen.findByText("Not sent again: the run it was for is over")).toBeTruthy();
    // Its text is in the box, for a new message to the session the task has now. Nothing was sent.
    await waitFor(() => expect((screen.getByLabelText("A message for the session") as HTMLTextAreaElement).value).toBe("Use tabs."));
    expect(asked("native_task_follow_up")).toEqual([]);
  });

  // With no session there is no box to put a text into: the answer does not say there is.
  it("says that there is no session to write to when a message is handed back to a task without one", async () => {
    const over = run({ id: 7, name: "bothq-pilot-1-0000", ended_at: "2026-11-11T20:00:00Z" });
    const messages = [message({ tag: "old", text: "Use tabs.", state: "uncertain" }), message({ tag: "never", text: "And spaces.", state: "queued" })];
    let now = page(task({ run: null, undecided: 1 }), { runs: [{ run: over, messages, copies: [], requested: null }] });
    answers({ native_task_detail: () => now, native_follow_up_send_again: { outcome: "run_over", text: "Use tabs." } });
    renderPage();
    fireEvent.click(within(await screen.findByTestId("message-old")).getByRole("button", { name: "Send again…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Send again" }));
    expect(await screen.findByText("Not sent again: the run it was for is over")).toBeTruthy();
    expect(screen.getByText(/the task has no session now to write a new message to/)).toBeTruthy();
    expect(screen.queryByText(/Its text is in the message box/)).toBeNull();
    expect(within(screen.getByTestId("message-never")).queryByRole("button", { name: "Use its text for a new message" })).toBeNull();
    // The text was not kept for a box that is not there: a session that comes later finds its box empty.
    const live = run({ id: 8, name: "bothq-pilot-1-c3d4" });
    now = page(task({ run: live }), { runs: [{ run: live, messages: [], copies: [], requested: null }, { run: over, messages, copies: [], requested: null }] });
    await readAgain();
    expect(((await screen.findByLabelText("A message for the session")) as HTMLTextAreaElement).value).toBe("");
  });

  it("offers the text of a message that never left for a new one, and asks nothing of the backend for it", async () => {
    const t = task();
    const over = run({ id: 7, name: "bothq-pilot-1-0000", ended_at: "2026-11-11T20:00:00Z" });
    answers({
      native_task_detail: page(t, {
        runs: [
          { run: t.run as RunView, messages: [], copies: [], requested: null },
          { run: over, messages: [message({ tag: "old", text: "Use tabs.", state: "queued" })], copies: [], requested: null },
        ],
      }),
    });
    renderPage();
    const old = await screen.findByTestId("message-old");
    expect(within(old).getByText("Never left")).toBeTruthy();
    const before = mockInvoke.mock.calls.length;
    fireEvent.click(within(old).getByRole("button", { name: "Use its text for a new message" }));
    expect((screen.getByLabelText("A message for the session") as HTMLTextAreaElement).value).toBe("Use tabs.");
    expect(mockInvoke.mock.calls.length).toBe(before);
  });

  // A session beside the task's own may be doing the same work: it is shown with where it is,
  // what was written down of it, and whether bot-hq stopped it.
  it("shows a session that was found beside the task's own, with where it is and what was done to it", async () => {
    const t = task({ run: run({ copies: 2 }) });
    answers({
      native_task_detail: page(t, {
        runs: [
          {
            run: t.run as RunView,
            messages: [],
            copies: [
              { session: "9f8e7d6c-0000-4000-8000-00000000000a", cwd: "/c/.claude/worktrees/tidy", first_seen_at: "2026-11-12T00:50:00Z", stopped_at: null, note: "seen in Claude Code's list under the run's name" },
              { session: "1a2b3c4d-0000-4000-8000-00000000000b", cwd: null, first_seen_at: "2026-11-12T00:51:00Z", stopped_at: "2026-11-12T00:52:00Z", note: "a wake of 2db186c2 started this copy, which got bhq-fu-aaaa. It was stopped, and nothing of it was removed." },
            ],
            requested: null,
          },
        ],
      }),
    });
    renderPage();
    const first = await screen.findByTestId("copy-9f8e7d6c-0000-4000-8000-00000000000a");
    expect(first.textContent).toContain("9f8e7d6c-0000-4000-8000-00000000000a in /c/.claude/worktrees/tidy");
    expect(first.textContent).toContain("seen in Claude Code's list under the run's name");
    expect(first.textContent).toContain("bot-hq has not stopped it.");
    const second = screen.getByTestId("copy-1a2b3c4d-0000-4000-8000-00000000000b");
    expect(second.textContent).toContain("It was stopped, and nothing of it was removed.");
    expect(second.textContent).not.toContain("bot-hq has not stopped it.");
  });

  // What each run's start asked Claude Code for is shown as requested, never as what the session
  // runs with: the live one in its card, and every earlier one in its own line. A partial
  // selection stays partial, and a start that saved none says so. The note says what requested
  // and reported each are.
  it("shows the model and effort each run's start requested, labelled as requested", async () => {
    const t = task();
    const partial = run({ id: 7, name: "bothq-pilot-1-0007", ended_at: "2026-11-11T20:00:00Z" });
    const legacy = run({ id: 6, name: "bothq-pilot-1-0006", ended_at: "2026-11-10T20:00:00Z" });
    answers({
      native_task_detail: page(t, {
        runs: [
          { run: t.run as RunView, messages: [], copies: [], requested: { model: "opus", effort: "high" } },
          { run: partial, messages: [], copies: [], requested: { model: null, effort: "low" } },
          { run: legacy, messages: [], copies: [], requested: null },
        ],
      }),
    });
    renderPage();
    const session = within(await screen.findByRole("region", { name: "The task's session" }));
    const live = session.getByTestId("requested-1");
    expect(live.textContent).toContain("Requested at start: model opus · effort high");
    expect(session.getByText(/Requested at start: what its start asked Claude Code for\. Reported by its session: what the session's own record says its newest answered reply ran on, and when\./)).toBeTruthy();
    expect(session.getByTestId("requested-7").textContent).toContain("Requested at start: model none requested · effort low");
    expect(session.getByTestId("requested-6").textContent).toContain("Requested at start: model not recorded · effort not recorded");
    expect(session.getByTestId("earlier-6").textContent).toContain("bothq-pilot-1-0006");
    // Nothing is said to be in effect.
    expect(screen.queryByText(/running with|in effect|effective/i)).toBeNull();
  });

  // What each run's session reported running on stands beside what that run's start requested:
  // the live one in its card, every earlier one in its own line, each from its own run and with the
  // time of the reply that said so. A run whose record showed none says so.
  it("shows beside each run what its own session reported running on", async () => {
    const t = task({ run: run({ model_seen: "claude-haiku-5-5", effort_seen: "max", model_seen_at: "2026-12-02T10:01:00.000Z" }) });
    const earlier = run({ id: 7, name: "bothq-pilot-1-0007", ended_at: "2026-11-11T20:00:00Z", model_seen: "claude-sonnet-5-5", effort_seen: null, model_seen_at: "2026-11-11T19:00:00.000Z" });
    const silent = run({ id: 6, name: "bothq-pilot-1-0006", ended_at: "2026-11-10T20:00:00Z" });
    answers({
      native_task_detail: page(t, {
        runs: [
          { run: t.run as RunView, messages: [], copies: [], requested: { model: "opus", effort: "low" } },
          { run: earlier, messages: [], copies: [], requested: { model: "opus", effort: "high" } },
          { run: silent, messages: [], copies: [], requested: null },
        ],
      }),
    });
    renderPage();
    const session = within(await screen.findByRole("region", { name: "The task's session" }));
    const live = session.getByTestId("reported-1");
    expect(live.textContent).toContain("Reported by its session: model claude-haiku-5-5 · effort max");
    expect(live.querySelector("time")?.getAttribute("datetime")).toBe("2026-12-02T10:01:00.000Z");
    // Beside its own run's request.
    expect(live.parentElement).toBe(session.getByTestId("requested-1").parentElement);
    const seven = within(session.getByTestId("earlier-7")).getByTestId("reported-7");
    expect(seven.textContent).toContain("Reported by its session: model claude-sonnet-5-5 · effort none reported");
    expect(seven.querySelector("time")?.getAttribute("datetime")).toBe("2026-11-11T19:00:00.000Z");
    expect(within(session.getByTestId("earlier-7")).queryByText(/claude-haiku-5-5/)).toBeNull();
    expect(within(session.getByTestId("earlier-6")).getByTestId("reported-6").textContent).toContain("Reported by its session: none read from its record");
    // Nothing is said to be in effect, and nothing compares the two.
    expect(screen.queryByText(/running with|in effect|effective|mismatch/i)).toBeNull();
  });

  // A task whose only run was started before selections were saved is shown with nothing made up.
  it("shows no model or effort for a run whose start saved no selection", async () => {
    const t = task();
    answers({ native_task_detail: page(t) });
    renderPage();
    const session = within(await screen.findByRole("region", { name: "The task's session" }));
    expect(session.getByTestId("requested-1").textContent).toContain("Requested at start: model not recorded · effort not recorded");
    expect(session.getByTestId("reported-1").textContent).toContain("Reported by its session: not yet: read from its record once it has answered");
    expect(session.queryByText(/opus|sonnet|haiku|fable|xhigh|medium|max\b/i)).toBeNull();
    expect(session.queryByTestId(/^earlier-/)).toBeNull();
  });

  it("drops a message only after it was asked", async () => {
    const t = task({ run: run({ waiting: 1 }) });
    answers({
      native_task_detail: page(t, { runs: [{ run: t.run as RunView, messages: [message({ tag: "m3" })], copies: [], requested: null }] }),
      native_follow_up_cancel: true,
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Drop…" }));
    const dialog = await screen.findByRole("dialog");
    expect(asked("native_follow_up_cancel")).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(asked("native_follow_up_cancel")).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Drop…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Drop it" }));
    await waitFor(() => expect(asked("native_follow_up_cancel")).toEqual([{ tag: "m3" }]));
    expect(await screen.findByText("The message was dropped")).toBeTruthy();
  });
});

describe("TaskPage — the session's terminal while what the list shows of it is not known", () => {
  const RETIRED =
    "row_unclear: Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `blocked`, not `done` or `stopped`";
  const UNREAD = "registry_unreadable: Claude Code's list of sessions could not be read";
  const notKnown = (why: string, over: Partial<RunView> = {}) =>
    run({ sight: "unknown", unknown_because: why, refused: why === UNREAD ? ["deliver_now", "stop", "open", "remove"] : ["deliver_now", "stop", "open"], ...over });

  it("says what keeps a new terminal from opening, and when it can be, for a retired worker's row and for a list that cannot be read", async () => {
    let now = task({ run: notKnown(RETIRED) });
    answers({ native_task_detail: () => page(now), native_task_view_open: opened() });
    renderPage();
    const terminal = await screen.findByRole("region", { name: "The session's terminal" });
    expect(within(terminal).queryByRole("button", { name: /terminal/ })).toBeNull();
    expect(within(terminal).getByText(/^Its terminal cannot be opened now: .*its state is `blocked`, not `done` or `stopped`\. /)).toBeTruthy();
    expect(within(terminal).getByText(/It is offered again as soon as Claude Code's list shows the session alive or stopped .*; a terminal that is already open stays usable\.$/)).toBeTruthy();

    now = task({ run: notKnown(UNREAD) });
    await readAgain();
    expect(await within(terminal).findByText(/^Its terminal cannot be opened now: Claude Code's list of sessions could not be read\. /)).toBeTruthy();
    expect(within(terminal).queryByRole("button", { name: /terminal/ })).toBeNull();
    expect(asked("native_task_view_open")).toEqual([]);
  });

  it("says why a terminal whose client has ended is not offered again while the session is not known", async () => {
    let now = task({ run: run({ attached: false }) });
    answers({ native_task_detail: () => page(now), native_task_view_open: opened() });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByText(/This terminal's client has ended; what you see is its last screen/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open it again" })).toBeTruthy();
    // The list stops vouching for the session: no new terminal is offered, and the reason stands where its button was.
    now = task({ run: notKnown(RETIRED, { attached: false }) });
    await readAgain();
    await waitFor(() => expect(screen.queryByRole("button", { name: "Open it again" })).toBeNull());
    const terminal = screen.getByRole("region", { name: "The session's terminal" });
    expect(within(terminal).getByText(/^Its terminal cannot be opened now: .*its state is `blocked`/)).toBeTruthy();
    expect(within(terminal).getByRole("button", { name: "Hide" })).toBeTruthy();
  });

  it("keeps a terminal that is open usable while the session is not known", async () => {
    answers({ native_task_detail: page(task({ run: notKnown(RETIRED, { attached: true }) })), native_task_view_open: opened() });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Show its terminal" }));
    expect(await screen.findByTestId("terminal-pane")).toBeTruthy();
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(screen.queryByText(/^Open the terminal: /)).toBeNull();
  });

  // Hiding a button is no evidence that the terminal can be reached again: the button comes back
  // on fresh, certain evidence, and the terminal opens.
  it("offers the terminal again once the list shows the session stopped, and opens it", async () => {
    let now = task({ run: notKnown(RETIRED, { last_alive_sight: "idle", last_alive_at: "2026-11-12T00:30:00Z" }) });
    answers({ native_task_detail: () => page(now), native_task_view_open: opened({ wakes: true }) });
    renderPage();
    expect(await screen.findByText(/^Its terminal cannot be opened now: /)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open its terminal" })).toBeNull();

    now = task({ run: run({ sight: "no_process", last_alive_sight: "idle", last_alive_at: "2026-11-12T00:30:00Z" }) });
    await readAgain();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByTestId("terminal-pane")).toBeTruthy();
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Opening it woke the session.")).toBeTruthy();
    expect(screen.queryByText(/^Its terminal cannot be opened now: /)).toBeNull();
  });

  it("answers a click carried from the project's list, for a session not known by then, with bot-hq's own reason", async () => {
    const refused = report(
      "nothing",
      "row_unclear",
      `${RETIRED.slice("row_unclear: ".length)}, so whether the session has a process cannot be told; its terminal is not opened on a guess. ` +
        "It can be asked for again once the list shows the session alive or stopped (opening a stopped session wakes it, within the limits any wake keeps to)",
    );
    answers({ native_task_detail: page(task({ run: notKnown(RETIRED) })), native_task_view_open: { outcome: "refused", report: refused } });
    renderPage({ terminal: true, run: 1 });
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Open the terminal: nothing was done")).toBeTruthy();
    expect(screen.getByText(/its terminal is not opened on a guess\. It can be asked for again once the list shows the session alive or stopped/)).toBeTruthy();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
  });
});

// The follow-up of 2026-11-24: a session seen alive whose short id is in doubt is alive, and nothing that goes by
// that short id is offered; a terminal that is open stays usable; once the doubt goes, a new one is offered and opens.
describe("TaskPage — a session seen alive whose short id is in doubt", () => {
  const SHARED = "short_id_in_doubt: another session's row in Claude Code's list has the same short id `2db186c2`";
  const doubted = (over: Partial<RunView> = {}) =>
    run({
      sight: "idle",
      identity_doubt: SHARED,
      refused: ["deliver_now", "stop", "open", "remove"],
      waiting: 1,
      waits_because:
        "waits_for_the_turn_end: the session is idle, and nothing is known of its rest since something last happened to it; the message goes at its next turn end. " +
        "Deliver now stops the session by its short id, and is refused while that is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`",
      ...over,
    });

  it("shows it alive with what is in doubt, offers nothing that goes by the short id, and says why no new terminal opens", async () => {
    answers({ native_task_detail: page(task({ run: doubted() }), { runs: [{ run: doubted(), messages: [message()], copies: [], requested: null }] }), native_task_view_open: opened() });
    renderPage();
    const card = await screen.findByRole("region", { name: "The task's session" });
    expect(within(card).getByText("Idle")).toBeTruthy();
    expect(within(card).getByText(/shows the session idle, but which session its short id names is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`\./)).toBeTruthy();
    for (const refused of ["Deliver now", "Stop", "Open its terminal", "Remove its session…"]) expect(screen.queryByRole("button", { name: refused }), refused).toBeNull();
    const terminal = screen.getByRole("region", { name: "The session's terminal" });
    expect(within(terminal).queryByRole("button", { name: /terminal/ })).toBeNull();
    expect(within(terminal).getByText(/^A new terminal cannot be opened now: `claude attach` goes by the session's short id, and which session that names is in doubt: /)).toBeTruthy();
    expect(within(terminal).getByText(/It is offered again as soon as the short id is beyond doubt; a terminal that is already open stays usable\.$/)).toBeTruthy();
    // A message is still taken, and nothing promises the Deliver now that is refused, nor a delivery at rest.
    expect(screen.getByRole("textbox", { name: "A message for the session" })).toBeTruthy();
    const messages = within(screen.getByRole("region", { name: "Messages" }));
    expect(messages.queryByText(/Deliver now sends it/)).toBeNull();
    expect(messages.getByText(/when its last turn end named nothing still to come, but not while its short id is in doubt; otherwise the message waits\.$/)).toBeTruthy();
    expect(asked("native_task_view_open")).toEqual([]);
  });

  it("does not say that opening wakes an asleep session whose new terminal is refused, under a client that has ended", async () => {
    let now = task({ run: run({ sight: "no_process" }) });
    answers({ native_task_detail: () => page(now), native_task_view_open: opened({ wakes: true }) });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByText(/This terminal's client has ended; what you see is its last screen/)).toBeTruthy();
    expect(screen.getByText("The session is asleep: opening its terminal wakes it.")).toBeTruthy();
    // Its short id comes into doubt: no new terminal, so no word of what opening one would do.
    now = task({ run: run({ sight: "no_process", identity_doubt: SHARED, refused: ["open", "remove"] }) });
    await readAgain();
    await waitFor(() => expect(screen.queryByRole("button", { name: "Open it again" })).toBeNull());
    expect(screen.getByText(/^A new terminal cannot be opened now: `claude attach` goes by the session's short id/)).toBeTruthy();
    expect(screen.queryByText("The session is asleep: opening its terminal wakes it.")).toBeNull();
  });

  it("keeps a terminal that is open usable while the short id is in doubt", async () => {
    answers({ native_task_detail: page(task({ run: doubted({ attached: true }) })), native_task_view_open: opened() });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Show its terminal" }));
    expect(await screen.findByTestId("terminal-pane")).toBeTruthy();
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
  });

  it("offers a new terminal again once the doubt goes, and opens it", async () => {
    let now = task({ run: doubted() });
    answers({ native_task_detail: () => page(now), native_task_view_open: opened() });
    renderPage();
    expect(await screen.findByText(/^A new terminal cannot be opened now: /)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open its terminal" })).toBeNull();

    now = task({ run: run({ sight: "idle", waiting: 1 }) });
    await readAgain();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByTestId("terminal-pane")).toBeTruthy();
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(screen.queryByText(/^A new terminal cannot be opened now: /)).toBeNull();
    expect(screen.getByRole("button", { name: "Deliver now" })).toBeTruthy();
  });

  it("answers a click carried from the project's list, for a short id in doubt by then, with bot-hq's own reason", async () => {
    const refused = report(
      "nothing",
      "not_the_runs_own",
      "which session the run's short id names is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`. " +
        "A new terminal is not opened by a short id that could reach another session. It can be asked for again once the short id is beyond doubt",
    );
    answers({ native_task_detail: page(task({ run: doubted() })), native_task_view_open: { outcome: "refused", report: refused } });
    renderPage({ terminal: true, run: 1 });
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Open the terminal: nothing was done")).toBeTruthy();
    expect(screen.getByText(/A new terminal is not opened by a short id that could reach another session\. It can be asked for again once the short id is beyond doubt/)).toBeTruthy();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
  });
});

describe("TaskPage — the session's terminal", () => {
  it("opens the terminal only on a click, and says before that opening it wakes a session that sleeps", async () => {
    answers({ native_task_detail: page(task({ run: run({ sight: "no_process" }) })), native_task_view_open: opened({ wakes: true }) });
    renderPage();
    expect(await screen.findByText("The session is asleep: opening its terminal wakes it.")).toBeTruthy();
    expect(screen.queryByTestId("terminal-pane")).toBeNull();
    expect(asked("native_task_view_open")).toEqual([]);

    fireEvent.click(screen.getByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByTestId("terminal-pane")).toBeTruthy();
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Opening it woke the session.")).toBeTruthy();
    expect(screen.getByText(/Leaving this page does not close it/)).toBeTruthy();
  });

  it("opens the terminal for a click that was carried from the project's list, and only once", async () => {
    const opening = held<ViewOpenView>();
    answers({ native_task_detail: page(task()), native_task_view_open: () => opening.promise });
    renderPage({ terminal: true, run: 1 });
    expect(await screen.findByTestId("terminal-pane")).toBeTruthy();
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    // The page's first reading was asked for after the click: it is the one that counts.
    expect(asked("native_task_detail")).toHaveLength(1);
    opening.give(opened());
    // What carried the click is used up: coming back to this place in the history (Back, a
    // reload) finds nothing to open a terminal for.
    await waitFor(() => expect(screen.getByTestId("carried").textContent).toBe("null"));
    await readAgain();
    await waitFor(() => expect(asked("native_task_detail").length).toBeGreaterThanOrEqual(2));
    expect(asked("native_task_view_open")).toHaveLength(1);
  });

  it("opens no terminal for a page that was entered without that click", async () => {
    answers({ native_task_detail: page(task()), native_task_view_open: opened() });
    renderPage({ something: "else" });
    expect(await screen.findByRole("button", { name: "Open its terminal" })).toBeTruthy();
    expect(asked("native_task_view_open")).toEqual([]);
    expect(screen.getByTestId("carried").textContent).toBe('{"something":"else"}');
  });

  // Advisory 0a721892. An opening can wake a session, so it is asked for of the run that was
  // on the page at the click, and of no other: the backend refuses it when the task has
  // another run by then. The pane asks a moment after it is mounted, and the task can have
  // been read again in between: what is asked names the click's run all the same.
  it("asks for the terminal of the run that was on the page at the click, whatever is read before the pane asks", async () => {
    const listens = held<void>();
    pane.listening = listens.promise;
    let now = task();
    const refused = report("nothing", "run_changed", "this terminal was asked for of run 1, and the task has another run now (run 2). Nothing was opened", null);
    answers({ native_task_detail: () => page(now), native_task_view_open: { outcome: "refused", report: refused } });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByTestId("terminal-pane")).toBeTruthy();
    now = task({ run: run({ id: 2, name: "bothq-pilot-1-c3d4" }) });
    await readAgain();
    expect((await screen.findAllByText(/bothq-pilot-1-c3d4/)).length).toBeGreaterThan(0);
    expect(asked("native_task_view_open")).toEqual([]);

    listens.give();
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Open the terminal: nothing was done")).toBeTruthy();
    expect(screen.getByText(/the task has another run now \(run 2\)\. Nothing was opened/)).toBeTruthy();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
  });

  it("asks for a carried click's terminal of the run that was on the row, and shows the refusal when the task has another", async () => {
    const refused = report("nothing", "run_changed", "this terminal was asked for of run 1, and the task has another run now (run 2). Nothing was opened", null);
    answers({
      native_task_detail: page(task({ run: run({ id: 2, name: "bothq-pilot-1-c3d4" }) })),
      native_task_view_open: { outcome: "refused", report: refused },
    });
    renderPage({ terminal: true, run: 1 });
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Open the terminal: nothing was done")).toBeTruthy();
    expect(screen.getByText(/the task has another run now \(run 2\)\. Nothing was opened/)).toBeTruthy();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
    expect(screen.getByRole("button", { name: "Open its terminal" })).toBeTruthy();
    expect(screen.getByTestId("carried").textContent).toBe("null");
  });

  it("opens nothing for a carried click when the task has no session by then, and says so", async () => {
    answers({ native_task_detail: page(task({ status: "agreed", run: null })), native_task_view_open: opened() });
    renderPage({ terminal: true, run: 1 });
    expect(await screen.findByText("The terminal was not opened")).toBeTruthy();
    expect(screen.getByText(/The task has no session now/)).toBeTruthy();
    expect(asked("native_task_view_open")).toEqual([]);
  });

  it("opens nothing for a carried click that names no run", async () => {
    answers({ native_task_detail: page(task()), native_task_view_open: opened() });
    renderPage({ terminal: true });
    expect(await screen.findByRole("button", { name: "Open its terminal" })).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId("carried").textContent).toBe("null"));
    expect(asked("native_task_view_open")).toEqual([]);
    expect(screen.queryByTestId("planner-outcome")).toBeNull();
  });

  // The app keeps what it read of a task for a few seconds, and shows that first. A click that
  // was carried here is newer than it: what was read before the click decides nothing, and
  // the page asks for a reading of its own.
  it("decides a carried click from a reading that was asked for after it, never from what the window still held", async () => {
    answers({ native_task_detail: page(task()), native_task_view_open: opened() });
    renderPage({ terminal: true, run: 1 }, undefined, page(task({ status: "agreed", run: null })));
    expect(await screen.findByTestId("terminal-pane")).toBeTruthy();
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(screen.queryByText("The terminal was not opened")).toBeNull();
  });

  it("reads nothing for a carried click while the planner is not ready, whatever the window still held", async () => {
    answers({ native_health: { ...ready, standing: "unavailable", note: "this platform has no Unix sockets", watcher: null }, native_task_detail: page(task()) });
    renderPage({ terminal: true, run: 1 }, undefined, page(task()));
    expect(await screen.findByText("The planner is not available in this run of the app")).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId("carried").textContent).toBe("null"));
    await settle();
    expect(asked("native_task_detail")).toEqual([]);
    expect(asked("native_task_view_open")).toEqual([]);
  });

  // The one reading the page asks for by itself is one: when it fails, the page says what it
  // says of any reading that failed, and asks for no further one.
  it("asks for one reading of its own for a carried click, and for no more when that fails", async () => {
    // The reading takes a moment to fail, as a real one does: the page is shown reading, and then not.
    const fails = () => new Promise((_, refuse) => setTimeout(() => refuse({ kind: "Internal", message: "the database is locked" }), 5));
    answers({ native_task_detail: fails, native_task_view_open: opened() });
    renderPage({ terminal: true, run: 1 }, undefined, page(task()));
    await waitFor(() => expect(asked("native_task_detail")).toHaveLength(1));
    await settle();
    await settle();
    await settle();
    expect(asked("native_task_detail")).toHaveLength(1);
    expect(asked("native_task_view_open")).toEqual([]);
  });

  it("does not read the task again by itself for a carried click when it could not be read", async () => {
    answers({ native_task_detail: () => Promise.reject({ kind: "Internal", message: "the database is locked" }), native_task_view_open: opened() });
    renderPage({ terminal: true, run: 1 });
    expect(await screen.findByText(/the database is locked/)).toBeTruthy();
    await settle();
    expect(asked("native_task_detail")).toHaveLength(1);
    expect(asked("native_task_view_open")).toEqual([]);
  });

  // A terminal that was open when its session went is not the next session's: nothing opens
  // a terminal but a click, and that click was for the session that is gone.
  it("opens no terminal by itself for a session that comes after the one whose terminal was open", async () => {
    let now = task();
    answers({ native_task_detail: () => page(now), native_task_view_open: opened() });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(screen.getByTestId("terminal-pane")).toBeTruthy();
    // The session is removed: the task has none, and the terminal goes with it.
    now = task({ status: "agreed", run: null });
    await readAgain();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
    // The task is started again: its new session's terminal waits for a click of its own.
    now = task({ run: run({ id: 2, name: "bothq-pilot-1-c3d4", sight: "no_process" }) });
    await readAgain();
    expect(await screen.findByRole("button", { name: "Open its terminal" })).toBeTruthy();
    await waitFor(() => expect(qc.isFetching()).toBe(0));
    expect(screen.queryByTestId("terminal-pane")).toBeNull();
    expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]);
    fireEvent.click(screen.getByRole("button", { name: "Open its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }, { task: 10, run: 2 }]));
  });

  // An opening can take long: it waits its turn for the task, and by then its session can be
  // gone. What it answers is its own pane's: a terminal that was opened after it is not taken
  // away by its refusal, and does not take its answer for its own.
  it.each([
    ["refusal", { outcome: "refused", report: report("nothing", "run_changed", "this terminal was asked for of run 1, and the task has another run now (run 2). Nothing was opened", null) } as ViewOpenView],
    ["answer", opened({ run: 1, view: 3, wakes: true })],
  ])("does not let an earlier opening's late %s touch the terminal that was opened after it", async (_, late) => {
    const first = held<ViewOpenView>();
    const second = held<ViewOpenView>();
    let now = task();
    let openings = 0;
    answers({
      native_task_detail: () => page(now),
      native_task_view_open: () => (++openings === 1 ? first.promise : second.promise),
      native_task_view_close: true,
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    // While that opening waits, the session goes and another comes, whose terminal is asked for by a click of its own.
    now = task({ status: "agreed", run: null });
    await readAgain();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
    now = task({ run: run({ id: 2, name: "bothq-pilot-1-c3d4" }) });
    await readAgain();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }, { task: 10, run: 2 }]));

    first.give(late);
    await settle();
    expect(screen.getByTestId("terminal-pane")).toBeTruthy();
    expect(screen.getByText("Opening…")).toBeTruthy();
    expect((screen.getByRole("button", { name: "Close terminal" }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByText("Opening it woke the session.")).toBeNull();
    expect(screen.queryByTestId("planner-outcome")).toBeNull();

    // The second opening answers: that is this pane's, and its view is the one a close names.
    second.give(opened({ run: 2, view: 8 }));
    await waitFor(() => expect((screen.getByRole("button", { name: "Close terminal" }) as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "Close terminal" }));
    await waitFor(() => expect(asked("native_task_view_close")).toEqual([{ task: 10, view: 8 }]));
  });

  // A refusal that comes after its pane was put away, with no newer one asked for, is still said.
  it("says an opening's refusal when its terminal was put away meanwhile and no other was asked for", async () => {
    const opening = held<ViewOpenView>();
    let now = task();
    answers({ native_task_detail: () => page(now), native_task_view_open: () => opening.promise });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toHaveLength(1));
    now = task({ status: "agreed", run: null });
    await readAgain();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
    opening.give({ outcome: "refused", report: report("nothing", "run_changed", "this terminal was asked for of run 1, and the task has no run that is not over. Nothing was opened", null) });
    expect(await screen.findByText("Open the terminal: nothing was done")).toBeTruthy();
    expect(screen.getByText(/the task has no run that is not over/)).toBeTruthy();
  });

  // The task's session was replaced between two readings: the pane still shows the earlier
  // one's last screen. What the page offers then names the session it would open, and says
  // when that opening wakes it.
  it("says that the terminal it shows is an earlier session's, and opens the new session's only on a click that says so", async () => {
    let now = task({ run: run({ attached: true }) });
    answers({ native_task_detail: () => page(now), native_task_view_open: (args: unknown) => opened({ run: (args as { run: number }).run }) });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Show its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    await waitFor(() => expect((screen.getByRole("button", { name: "Close terminal" }) as HTMLButtonElement).disabled).toBe(false));
    expect(screen.queryByText(/what you see is/)).toBeNull();
    now = task({ run: run({ id: 2, name: "bothq-pilot-1-c3d4", sight: "no_process" }) });
    await readAgain();
    expect(await screen.findByText(/The task has another session now; what you see is the last screen of the earlier one's terminal/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open it again" })).toBeNull();
    expect(screen.getByText("The session is asleep: opening its terminal wakes it.")).toBeTruthy();
    expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]);
    fireEvent.click(screen.getByRole("button", { name: "Open the new session's terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }, { task: 10, run: 2 }]));
  });

  it("opens a terminal again for the session that is on the page at that click", async () => {
    answers({ native_task_detail: () => page(task({ run: run({ attached: false }) })), native_task_view_open: opened() });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    fireEvent.click(await screen.findByRole("button", { name: "Open it again" }));
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }, { task: 10, run: 1 }]));
    // A session that is awake is not said to be woken.
    expect(screen.queryByText("The session is asleep: opening its terminal wakes it.")).toBeNull();
  });

  it("shows the runner's refusal, and no terminal, when the opening is refused", async () => {
    answers({
      native_task_detail: page(task()),
      native_task_view_open: { outcome: "refused", report: report("nothing", "operation_unsettled", "a stop of the session is not settled. Its terminal is not opened meanwhile") },
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByText("Open the terminal: nothing was done")).toBeTruthy();
    expect(screen.getByText("operation_unsettled")).toBeTruthy();
    expect(screen.getByText(/Its terminal is not opened meanwhile/)).toBeTruthy();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
    expect(screen.getByRole("button", { name: "Open its terminal" })).toBeTruthy();
  });

  it("says so, and shows no terminal, when the opening could not be asked for", async () => {
    answers({ native_task_detail: page(task()), native_task_view_open: () => Promise.reject({ kind: "Internal", message: "the planner has gone away" }) });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByText("Open the terminal: it could not be asked")).toBeTruthy();
    expect(screen.getByText(/the planner has gone away/)).toBeTruthy();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
    expect(screen.getByRole("button", { name: "Open its terminal" })).toBeTruthy();
  });

  it("says that a terminal which is open in a view is shown again, and how it is closed", async () => {
    answers({ native_task_detail: page(task({ run: run({ attached: true }) })), native_task_view_open: opened() });
    renderPage();
    expect(await screen.findByRole("button", { name: "Show its terminal" })).toBeTruthy();
    expect(screen.getByText("Its terminal is open in a view: it is shown again, and closed from there.")).toBeTruthy();
  });

  // Advisory b36dd193. Whether the view this page opened has ended is told
  // from a reading that was ASKED FOR after the opening had answered. One
  // that was asked for before it, and comes back late, says nothing.
  it("says that its terminal has ended only from a reading that was asked for after the opening answered", async () => {
    const opening = held<ViewOpenView>();
    const late = held<TaskPageView>();
    let reads = 0;
    answers({
      native_task_detail: () => {
        reads += 1;
        if (reads === 1) return page(task());
        if (reads === 2) return late.promise;
        // The page's own read, asked for once the opening has answered: the view is open.
        if (reads === 3) return page(task({ run: run({ attached: true }) }));
        return page(task({ run: run({ attached: false }) }));
      },
      native_task_view_open: () => opening.promise,
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toHaveLength(1));
    // While the opening is on its way the page says so, and has nothing to close yet.
    expect(await screen.findByText("Opening…")).toBeTruthy();
    expect((screen.getByRole("button", { name: "Close terminal" }) as HTMLButtonElement).disabled).toBe(true);
    // A reading is asked for while the opening is on its way...
    void readAgain();
    await waitFor(() => expect(reads).toBe(2));
    // ...the opening answers...
    opening.give(opened());
    await waitFor(() => expect((screen.getByRole("button", { name: "Close terminal" }) as HTMLButtonElement).disabled).toBe(false));
    expect(screen.queryByText("Opening…")).toBeNull();
    // ...and the reading comes back afterwards, showing no open view: it is from before the opening.
    late.give(page(task({ run: run({ attached: false }) })));
    await waitFor(() => expect(qc.isFetching()).toBe(0));
    expect(screen.queryByText(/This terminal's client has ended/)).toBeNull();

    // A reading asked for now shows the same thing, and it counts: the client ended at once.
    await readAgain();
    expect(await screen.findByText(/This terminal's client has ended; what you see is its last screen/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open it again" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Hide" }));
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
  });

  // Advisory c7a2a6eb. Everything the backend says about an opening can be said before the
  // opening's own answer arrives, and what is read then does not count. So the page asks for
  // one reading itself once the answer is there: a client that ended at once is seen without
  // anything else having to happen.
  it("sees a client that ended at once without waiting for anything else to change", async () => {
    answers({ native_task_detail: () => page(task({ run: run({ attached: false }) })), native_task_view_open: opened() });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByText(/This terminal's client has ended; what you see is its last screen/)).toBeTruthy();
    expect(asked("native_task_detail")).toHaveLength(2);
  });

  it("does not say that its terminal has ended while a later reading shows it open", async () => {
    let attached = false;
    answers({
      native_task_detail: () => page(task({ run: run({ attached }) })),
      native_task_view_open: () => {
        attached = true;
        return opened();
      },
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toHaveLength(1));
    await readAgain();
    await waitFor(() => expect(screen.getAllByText("terminal open").length).toBeGreaterThan(0));
    expect(screen.queryByText(/This terminal's client has ended/)).toBeNull();
  });

  it("closes the terminal when asked, saying that it takes a moment", async () => {
    const closing = held<boolean>();
    answers({ native_task_detail: page(task()), native_task_view_open: opened({ view: 3 }), native_task_view_close: () => closing.promise });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    const close = await screen.findByRole("button", { name: "Close terminal" });
    await waitFor(() => expect((close as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(close);
    expect(await screen.findByRole("button", { name: "Closing… (this can take a few seconds)" })).toBeTruthy();
    expect(asked("native_task_view_close")).toEqual([{ task: 10, view: 3 }]);
    closing.give(true);
    expect(await screen.findByText("The terminal was closed")).toBeTruthy();
    await waitFor(() => expect(screen.queryByTestId("terminal-pane")).toBeNull());
  });

  it("keeps the terminal when it could not be closed, and says why", async () => {
    answers({
      native_task_detail: page(task()),
      native_task_view_open: opened(),
      native_task_view_close: () => Promise.reject({ kind: "Internal", message: "its client has not ended; the same close can be asked for again" }),
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    const close = await screen.findByRole("button", { name: "Close terminal" });
    await waitFor(() => expect((close as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(close);
    expect(await screen.findByText("Close the terminal: it could not be asked")).toBeTruthy();
    expect(screen.getByText(/its client has not ended/)).toBeTruthy();
    expect(screen.getByTestId("terminal-pane")).toBeTruthy();
  });
});

describe("TaskPage — stopping, removing, giving up", () => {
  const refusal =
    "kept 2db186c2 — its worktree is still at “/x/a-task”\n  1 unpushed commit on “a-task”. It exists on no remote, so deleting the worktree would lose it.\n  push it and run 'claude rm 2db186c2' again, or discard the worktree and its commits: claude rm 2db186c2 --discard-unpushed abc1234@a-task\n";

  it("asks before it stops a session or delivers now", async () => {
    answers({
      native_task_detail: page(task({ run: run({ waiting: 1 }) })),
      native_task_stop: report("succeeded", "stopped", "session 2db186c2 was stopped. The task is on hold."),
      native_task_deliver_now: report("failed", "still_running", "session 2db186c2 was told to stop and still shows a process"),
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Deliver now" }));
    const first = await screen.findByRole("dialog");
    expect(within(first).getByText(/This stops the session and wakes it with the message that waits\. If it is in the middle of a turn, that turn is cut off/)).toBeTruthy();
    expect(asked("native_task_deliver_now")).toEqual([]);
    fireEvent.click(within(first).getByRole("button", { name: "Deliver now" }));
    expect(await screen.findByText("Deliver now: not done")).toBeTruthy();
    expect(asked("native_task_deliver_now")).toEqual([{ task: 10, run: 1 }]);

    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    const second = await screen.findByRole("dialog");
    // What a stop means is said before it is asked for: the task is held, and its terminal closed.
    expect(within(second).getByText(/The task is put on hold first/)).toBeTruthy();
    expect(within(second).getByText(/Its terminal is closed with it/)).toBeTruthy();
    expect(asked("native_task_stop")).toEqual([]);
    fireEvent.click(within(second).getByRole("button", { name: "Stop" }));
    expect(await screen.findByText("Stop: done")).toBeTruthy();
    expect(asked("native_task_stop")).toEqual([{ task: 10, run: 1 }]);
  });

  it("asks before it removes a session, without the word that throws work away, and passes Claude Code's refusal on whole", async () => {
    answers({ native_task_detail: page(task()), native_task_remove: report("failed", "refused_by_claude", refusal) });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Remove its session…" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/Work that was not pushed is not thrown away by this/)).toBeTruthy();
    expect(asked("native_task_remove")).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(asked("native_task_remove")).toEqual([{ task: 10, run: 1, discard: null }]));
    const outcome = await screen.findByTestId("planner-outcome");
    expect(within(outcome).getByText("Remove: not done")).toBeTruthy();
    expect(within(outcome).getByText("refused_by_claude")).toBeTruthy();
    // Its own words, with their line breaks.
    expect(outcome.textContent).toContain("1 unpushed commit on “a-task”. It exists on no remote, so deleting the worktree would lose it.");
    expect(within(outcome).getByRole("button", { name: "Remove it and throw that work away…" })).toBeTruthy();
  });

  it("throws work away only on a second, explicit asking, with the word Claude Code printed", async () => {
    let removals = 0;
    answers({
      native_task_detail: page(task()),
      native_task_remove: () => {
        removals += 1;
        return removals === 1 ? report("failed", "refused_by_claude", refusal) : report("succeeded", "removed", "session 2db186c2 was removed.");
      },
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Remove its session…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Remove" }));
    fireEvent.click(await screen.findByRole("button", { name: "Remove it and throw that work away…" }));
    // The second asking shows what would be lost, in Claude Code's own words, and has sent nothing yet.
    const dialog = await screen.findByRole("dialog");
    expect(dialog.textContent).toContain("1 unpushed commit on “a-task”");
    expect(within(dialog).getByText(/It cannot be brought back/)).toBeTruthy();
    expect(asked("native_task_remove")).toHaveLength(1);
    fireEvent.click(within(dialog).getByRole("button", { name: "Throw it away and remove" }));
    await waitFor(() => expect(asked("native_task_remove")).toEqual([
        { task: 10, run: 1, discard: null },
        { task: 10, run: 1, discard: "abc1234@a-task" },
      ]),
    );
    expect(await screen.findByText("Remove, and throw the work away: done")).toBeTruthy();
    // The word is used up with the removal it was for.
    expect(screen.queryByRole("button", { name: "Remove it and throw that work away…" })).toBeNull();
  });

  it("offers no throwing away for a refusal that names no word", async () => {
    answers({
      native_task_detail: page(task()),
      native_task_remove: report("failed", "refused_by_claude", "kept 56898fcb — The worktree has uncommitted changes. Deleting it would lose them."),
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Remove its session…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Remove" }));
    expect(await screen.findByText("Remove: not done")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove it and throw that work away…" })).toBeNull();
  });

  // An error can quote the command, with the word in it. Only Claude Code's refusal offers it.
  it("offers no throwing away for an answer that is not Claude Code's refusal, though it names the word", async () => {
    answers({
      native_task_detail: page(task()),
      native_task_remove: report(
        "unknown",
        "outcome_unknown",
        "whether session 2db186c2 was removed is not known: it ended with an error that is no refusal known here (error: could not reach the service while running: claude rm 2db186c2 --discard-unpushed abc@def)",
      ),
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Remove its session…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Remove" }));
    expect(await screen.findByText("Remove: not known")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove it and throw that work away…" })).toBeNull();
  });

  // The word belongs to the session it was said of.
  it("forgets a refusal when the task's session is another one by then", async () => {
    let current = task();
    answers({ native_task_detail: () => page(current), native_task_remove: report("failed", "refused_by_claude", refusal) });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Remove its session…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Remove" }));
    expect(await screen.findByRole("button", { name: "Remove it and throw that work away…" })).toBeTruthy();
    current = task({ run: run({ id: 2, name: "bothq-pilot-1-ffff" }) });
    await readAgain();
    await waitFor(() => expect(screen.queryByRole("button", { name: "Remove it and throw that work away…" })).toBeNull());
  });

  // The offer to throw work away stands under Claude Code's own words about it, and under nothing else.
  it("forgets a refusal once something else was asked or answered", async () => {
    answers({
      native_task_detail: page(task()),
      native_task_remove: report("failed", "refused_by_claude", refusal),
      native_task_hold: null,
      native_task_view_open: { outcome: "refused", report: report("nothing", "operation_unsettled", "a removal of the session is not settled") },
    });
    renderPage();
    const refuse = async () => {
      fireEvent.click(await screen.findByRole("button", { name: "Remove its session…" }));
      fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Remove" }));
      expect(await screen.findByRole("button", { name: "Remove it and throw that work away…" })).toBeTruthy();
    };
    await refuse();
    fireEvent.click(screen.getByRole("button", { name: "Hold" }));
    expect(await screen.findByText("The task is on hold")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove it and throw that work away…" })).toBeNull();

    // Also under an answer that no button of the strip's own asked for: the terminal's opening.
    await refuse();
    fireEvent.click(screen.getByRole("button", { name: "Open its terminal" }));
    expect(await screen.findByText("Open the terminal: nothing was done")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Remove it and throw that work away…" })).toBeNull();

    // And it goes from sight with its words.
    await refuse();
    fireEvent.click(screen.getByRole("button", { name: "dismiss" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "Remove it and throw that work away…" })).toBeNull());
  });

  // Finding 3129c9dd. What is confirmed is confirmed about the session that was shown. When
  // the task's session is another one by then, the asking goes: its words were about a session
  // that is not there any more.
  it("takes back an asking when the task's session is another one by then", async () => {
    let current = task({ unsettled: [unsettled("resume", "unknown")] });
    answers({
      native_task_detail: () => page(current),
      native_task_release: report("succeeded", "released", "given up"),
      native_task_stop: report("succeeded", "stopped", "stopped"),
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Give it up" }));
    expect(await screen.findByRole("dialog")).toBeTruthy();
    // The session is removed and the task started again: run 2, with a wake of its own that is not known.
    current = task({ run: run({ id: 2, name: "bothq-pilot-1-ffff" }), unsettled: [unsettled("resume", "unknown", 2)] });
    await readAgain();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(await screen.findByText("Nothing was asked")).toBeTruthy();
    expect(screen.getByText(/The task's session is another one than the one you were asked about/)).toBeTruthy();
    expect(asked("native_task_release")).toEqual([]);

    // Asked again, about the session that is there now, it names that session.
    fireEvent.click(screen.getByRole("button", { name: "Give it up" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Give it up" }));
    await waitFor(() => expect(asked("native_task_release")).toEqual([{ task: 10, run: 2 }]));
  });

  it("takes back the asking to throw work away when the task's session is another one by then", async () => {
    let current = task();
    answers({ native_task_detail: () => page(current), native_task_remove: report("failed", "refused_by_claude", refusal) });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Remove its session…" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Remove" }));
    fireEvent.click(await screen.findByRole("button", { name: "Remove it and throw that work away…" }));
    // The second asking is open, with Claude Code's words about run 1.
    expect((await screen.findByRole("dialog")).textContent).toContain("1 unpushed commit on “a-task”");
    current = task({ run: run({ id: 2, name: "bothq-pilot-1-ffff" }) });
    await readAgain();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(asked("native_task_remove")).toEqual([{ task: 10, run: 1, discard: null }]);
    expect(screen.queryByRole("button", { name: "Remove it and throw that work away…" })).toBeNull();
  });

  // The page can be behind: then the request still names the session it was confirmed for,
  // and it is the backend that refuses it. Its answer is shown as it came.
  it("names the session a confirmation was given for, and shows the backend's refusal when that is not the task's", async () => {
    answers({
      native_task_detail: page(task()),
      native_task_stop: { op: 9, run: null, state: "failed", code: "run_changed", text: "this was asked of run 1, and the task has another run now (run 2). Nothing was done" },
    });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Stop" }));
    await waitFor(() => expect(asked("native_task_stop")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Stop: not done")).toBeTruthy();
    expect(screen.getByText("run_changed")).toBeTruthy();
    expect(screen.getByText(/the task has another run now \(run 2\)\. Nothing was done/)).toBeTruthy();
  });

  it("gives up what is not known of this session, after asking", async () => {
    answers({
      native_task_detail: page(task({ unsettled: [unsettled("resume", "unknown")] })),
      native_task_release: report("succeeded", "released", "what was begun for this session and not settled was given up."),
    });
    renderPage();
    expect(await screen.findByText(/A wake of its session was begun, and what became of it is not known/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Give it up" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/It is no proof/)).toBeTruthy();
    expect(asked("native_task_release")).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Give it up" }));
    await waitFor(() => expect(asked("native_task_release")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Give it up: done")).toBeTruthy();
  });

  // Something that is under way on record may have been cut off: it stays
  // under way for good, and giving it up on purpose is the way out.
  it("offers a deliberate way out of something that never ends", async () => {
    answers({
      native_task_detail: page(task({ unsettled: [unsettled("stop", "running")] })),
      native_task_release: report("failed", "nothing_to_release", "the task has nothing that was begun and is not settled"),
    });
    renderPage();
    expect(await screen.findByText("A stop is under way.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Give it up" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "It never ends? Give it up" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/It may simply be at work still: then this waits for it, and finds nothing to give up/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Give it up" }));
    await waitFor(() => expect(asked("native_task_release")).toEqual([{ task: 10, run: 1 }]));
    expect(await screen.findByText("Give it up: not done")).toBeTruthy();
  });

  // Finding c4783a84: giving up acts on this session; what an earlier one left is history.
  it("says that an earlier session left something unsettled, and offers no giving up for it", async () => {
    answers({
      native_task_detail: page(task({ run: run({ id: 2, attached: true }), unsettled: [unsettled("attach", "unknown", 1), unsettled("attach", "running", 2)] }), {
        ops: [{ id: 5, kind: "attach", by: "user", state: "unknown", outcome: null, trigger: null, run: 1, started_at: "2026-11-11T20:00:00Z", finished_at: null }],
      }),
    });
    renderPage();
    expect(await screen.findByText(/1 thing that was begun for an earlier session was never settled/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Give it up" })).toBeNull();
    expect(screen.queryByRole("button", { name: "It never ends? Give it up" })).toBeNull();
    // It is in the history, as it stands.
    expect(screen.getByText(/What was asked for this task \(1, the newest first\)/)).toBeTruthy();
  });

  // A delivery that bot-hq tried by itself is on record under the waiting message's sender. The
  // history tells it as bot-hq's own try for that message, beside what it came to: never as that
  // sender's asking.
  it("tells a delivery that bot-hq tried by itself as its own try, with what it came to", async () => {
    answers({
      native_task_detail: page(task({ run: run({ id: 2 }) }), {
        ops: [
          { id: 7, kind: "deliver_now", by: "driver", state: "failed", outcome: "not_attempted: the session is not shown idle any more", trigger: "at_rest", run: 2, started_at: null, finished_at: null },
          { id: 6, kind: "deliver_now", by: "user", state: "succeeded", outcome: "woke: session 2db186c2 was woken with fu-1", trigger: null, run: 2, started_at: null, finished_at: null },
        ],
      }),
    });
    renderPage();
    const history = (await screen.findByText(/What was asked for this task \(2, the newest first\)/)).closest("details")!;
    const rows = within(history).getAllByRole("listitem").map((row) => row.textContent ?? "");
    expect(rows[0]).toMatch(/^delivery at rest, tried by bot-hq itself · for the Driver's message · failed · run 2/);
    expect(rows[0]).toContain("not_attempted: the session is not shown idle any more");
    expect(rows[0]).not.toMatch(/The Driver ·|deliver_now/);
    expect(rows[1]).toMatch(/^deliver_now · You · succeeded · run 2/);
  });

  it("takes a hold off, and puts one on", async () => {
    let current = task({ hold: true });
    answers({ native_task_detail: () => page(current), native_task_hold: null });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Take the hold off" }));
    await waitFor(() => expect(asked("native_task_hold")).toEqual([{ task: 10, on: false }]));
    expect(await screen.findByText("The hold is off")).toBeTruthy();
    current = task({ hold: false });
    await readAgain();
    fireEvent.click(await screen.findByRole("button", { name: "Hold" }));
    await waitFor(() => expect(asked("native_task_hold")).toEqual([{ task: 10, on: false }, { task: 10, on: true }]));
  });
});

// Finding 6447225d. The router keeps one page for the route and only changes
// what the address names. Nothing of the task that was left may show, or act,
// under the task that is shown now.
describe("TaskPage — from one task to another", () => {
  const eleven = () => task({ id: 11, number: 2, title: "Another task", run: run({ id: 5, name: "bothq-pilot-2-0000" }) });
  const byTask = (args: unknown) => page((args as { task: number }).task === 11 ? eleven() : task());

  it("leaves an asking, a draft and an answer behind with the task they were about", async () => {
    answers({ native_task_detail: byTask, native_task_hold: null, native_task_stop: report("succeeded", "stopped", "stopped") });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Hold" }));
    expect(await screen.findByText("The task is on hold")).toBeTruthy();
    fireEvent.change(screen.getByLabelText("A message for the session"), { target: { value: "For task one only." } });
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(await screen.findByRole("dialog")).toBeTruthy();

    fireEvent.click(screen.getByRole("link", { name: "to task eleven" }));
    expect(await screen.findByRole("heading", { name: /#2 Another task/ })).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByTestId("planner-outcome")).toBeNull();
    expect((screen.getByLabelText("A message for the session") as HTMLTextAreaElement).value).toBe("");
    expect(asked("native_task_stop")).toEqual([]);
    // What is asked now is asked of the task that is shown.
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Stop" }));
    await waitFor(() => expect(asked("native_task_stop")).toEqual([{ task: 11, run: 5 }]));
  });

  it("shows no terminal, and nothing an opening answered, under another task than the one it was opened for", async () => {
    const opening = held<ViewOpenView>();
    answers({ native_task_detail: byTask, native_task_view_open: () => opening.promise });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Open its terminal" }));
    await waitFor(() => expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]));
    expect(screen.getByTestId("terminal-pane")).toBeTruthy();

    fireEvent.click(screen.getByRole("link", { name: "to task eleven" }));
    expect(await screen.findByRole("heading", { name: /#2 Another task/ })).toBeTruthy();
    // No terminal is open for this task, and none was opened for it: it has had no click of its own.
    expect(screen.queryByTestId("terminal-pane")).toBeNull();
    expect(screen.getByRole("button", { name: "Open its terminal" })).toBeTruthy();
    // The first task's opening answers now, with a session that it woke.
    opening.give(opened({ wakes: true }));
    await waitFor(() => expect(qc.isFetching()).toBe(0));
    expect(screen.queryByTestId("terminal-pane")).toBeNull();
    expect(screen.queryByText("Opening it woke the session.")).toBeNull();
    expect(asked("native_task_view_open")).toEqual([{ task: 10, run: 1 }]);
  });

  it("does not show an answer that comes back after its task was left", async () => {
    const stopping = held<ReturnType<typeof report>>();
    answers({ native_task_detail: byTask, native_task_stop: () => stopping.promise });
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Stop" }));
    await waitFor(() => expect(asked("native_task_stop")).toEqual([{ task: 10, run: 1 }]));
    fireEvent.click(screen.getByRole("link", { name: "to task eleven" }));
    expect(await screen.findByRole("heading", { name: /#2 Another task/ })).toBeTruthy();
    // The other task's page is not held back by what the first one still waits for.
    expect((screen.getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(false);
    stopping.give(report("succeeded", "stopped", "session 2db186c2 was stopped."));
    await waitFor(() => expect(qc.isFetching()).toBe(0));
    expect(screen.queryByText("Stop: done")).toBeNull();
  });
});
