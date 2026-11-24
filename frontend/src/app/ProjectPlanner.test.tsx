import { render, screen, fireEvent, waitFor, within } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Link, MemoryRouter, Route, Routes, useLocation } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { ProjectPlanner } from "./ProjectPlanner";
import { Providers } from "../Providers";
import { useDriverSend } from "../stores/driverSend";
import type { Board, NativeHealthView, RunView, TaskView } from "../lib/bindings";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));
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
    worktree_path: null,
    branch: null,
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
    status: "agreed",
    status_by: "user",
    status_at: "2026-11-12T00:00:00Z",
    hold: false,
    problem: null,
    undecided: 0,
    unsettled: [],
    run: null,
    archived_at: null,
    archived_by: null,
    ...over,
  };
}

const board = (tasks: TaskView[]): Board => ({
  project: {
    project: "pilot",
    user_repo: "/r",
    checkout_path: "/c",
    remote_url: "u",
    git_rule: "Never merge.",
    max_running: 2,
    tasks: tasks.length,
    running: tasks.filter((t) => t.run).length,
    archived: tasks.filter((t) => t.archived_at !== null).length,
    paused_at: null,
    paused_by: null,
    alive: 0,
    untold: 0,
    to_continue: 0,
  },
  tasks,
});

/** The project's Driver as the panel beside the tasks reads it, when a test says nothing else:
 *  not started, and nothing said. */
const noDriver: Record<string, unknown> = {
  native_driver_status: {
    conversation: null,
    standing: { kind: "absent", why: null, held_up: null, exit: null, under_it: null, thread: null },
    turn: null,
    waiting: 0,
    generation: 0,
    broken_work: 0,
    trouble: null,
    requests_trouble: null,
    activity: [],
    activity_dropped: 0,
    other_threads: 0,
    has_last_words: false,
    requests: [],
    records: [],
    records_problem: null,
    message_chars: 100_000,
  },
  native_driver_history: { turns: [], more: false },
};

/** What each command answers with; a function is called with the command's arguments. */
function answers(given: Record<string, unknown>) {
  const table = { ...noDriver, ...given };
  mockInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
    if (cmd === "get_session_runtime") return [];
    if (!(cmd in table)) throw { kind: "Internal", message: `no answer for ${cmd}` };
    const answer = table[cmd];
    return typeof answer === "function" ? (answer as (a: unknown) => unknown)(args) : answer;
  });
}
const asked = (cmd: string) => mockInvoke.mock.calls.filter(([c]) => c === cmd).map(([, args]) => args);

/** Where the router stands, and what a navigation carried. */
function Where() {
  const location = useLocation();
  return <div data-testid="where">{`${location.pathname} ${JSON.stringify(location.state)}`}</div>;
}

function renderPlanner() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const view = render(
    <QueryClientProvider client={qc}>
      <MemoryRouter initialEntries={["/projects/pilot"]}>
        <Routes>
          <Route
            path="projects/:project"
            element={
              <>
                <ProjectPlanner />
                <Link to="/projects/other">to the other project</Link>
              </>
            }
          />
          <Route path="projects/:project/tasks/:task" element={<Where />} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
  /** Read the project's tasks again, as a change said by the backend would. */
  return { ...view, again: () => qc.invalidateQueries({ queryKey: ["native_tasks"] }) };
}

beforeEach(() => {
  mockInvoke.mockReset();
  mockListen.mockReset();
  mockListen.mockImplementation(async () => () => {});
  // A message for a project's Driver outlives its page: not its test.
  useDriverSend.setState({ byProject: {} });
});

describe("ProjectPlanner", () => {
  it("lists the tasks by status, each with what its session was last seen doing", async () => {
    answers({
      native_health: ready,
      native_tasks: board([
        task({ id: 1, number: 1, title: "An idea", status: "idea" }),
        task({
          id: 2,
          number: 2,
          title: "Tidy the README",
          status: "running",
          run: run({ sight: "waiting", waiting_for: "permission prompt", waiting: 1, asking: JSON.stringify({ asked: [{ question: "Which name?", options: ["one", "two"] }] }) }),
        }),
        task({ id: 3, number: 3, title: "Agreed and waiting", status: "agreed" }),
      ]),
    });
    renderPlanner();
    const inProgress = await screen.findByRole("region", { name: "In progress" });
    expect(screen.getAllByRole("region").map((r) => r.getAttribute("aria-label"))).toEqual(["In progress", "Agreed", "Ideas"]);
    const row = within(inProgress).getByTestId("task-2");
    // Its status says "In progress"; what the session is doing is said beside it, from what was seen.
    expect(within(row).getByText("Waiting for you")).toBeTruthy();
    expect(within(row).getByText("Reading the README.")).toBeTruthy();
    expect(within(row).getByText(/It asks: Which name\?/)).toBeTruthy();
    expect(within(row).getByText("1 message waits")).toBeTruthy();
    expect(asked("native_tasks")).toEqual([{ project: "pilot" }]);
  });

  it("offers checkout preparation on an empty enabled project without creating a task", async () => {
    answers({ native_health:ready, native_tasks:board([]) });
    renderPlanner();
    expect(await screen.findByRole("button",{name:"Set up checkout"})).toBeTruthy();
    expect(asked("native_task_start")).toEqual([]);
    expect(asked("native_task_create")).toEqual([]);
  });

  it("surfaces checkout setup for both blocked tasks without treating either as running", async () => {
    answers({native_health:ready,native_tasks:board([task({id:7,number:1,trust_failure:71}),task({id:8,number:2,trust_failure:72})])});
    renderPlanner();
    expect(await screen.findAllByRole("button",{name:"Trust checkout"})).toHaveLength(2);
    expect(screen.queryByRole("button",{name:"Start"})).toBeNull();
    expect(asked("native_task_start")).toEqual([]);
  });

  it("offers each task what can be asked of it now", async () => {
    answers({
      native_health: ready,
      native_tasks: board([
        task({ id: 1, number: 1, status: "idea" }),
        task({ id: 2, number: 2, status: "agreed" }),
        task({ id: 3, number: 3, status: "running", run: run({ waiting: 1 }) }),
        task({ id: 4, number: 4, status: "running", hold: true, run: run({ id: 4, sight: "no_process", waiting: 1 }) }),
      ]),
    });
    renderPlanner();
    const buttons = async (n: number) =>
      within(await screen.findByTestId(`task-${n}`))
        .queryAllByRole("button")
        .map((b) => b.textContent);
    expect(await buttons(1)).toEqual(["Agree"]);
    expect(await buttons(2)).toEqual(["Start"]);
    expect(await buttons(3)).toEqual(["Terminal", "Message…", "Deliver now", "Hold", "Stop"]);
    // On hold and asleep: no "deliver now" (nothing is sent to it), no stop (nothing runs).
    expect(await buttons(4)).toEqual(["Terminal", "Message…", "Take the hold off"]);
    expect(within(screen.getByTestId("task-4")).getByText("on hold")).toBeTruthy();
  });

  // The reproducer of 2026-11-23: a session last seen idle whose worker Claude Code retired.
  it("shows a session not known now with what is missing, its last sighting alive as history, and no remedy bot-hq refuses", async () => {
    const why =
      "row_unclear: Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `blocked`, not `done` or `stopped`";
    answers({
      native_health: ready,
      native_tasks: board([
        task({
          id: 3,
          number: 3,
          status: "running",
          run: run({
            sight: "unknown",
            unknown_because: why,
            last_alive_sight: "idle",
            last_alive_at: "2026-11-12T00:30:00Z",
            refused: ["deliver_now", "stop", "open"],
            waiting: 1,
            waits_because: `${why}, so whether the session has a process cannot be told. The message is kept`,
          }),
        }),
      ]),
    });
    renderPlanner();
    const row = await screen.findByTestId("task-3");
    expect(within(row).getByText("Not known")).toBeTruthy();
    // No terminal, no Deliver now, no stop: bot-hq refuses each on this evidence. A message is still taken.
    expect(within(row).queryAllByRole("button").map((b) => b.textContent)).toEqual(["Message…", "Hold"]);
    expect(within(row).getByText(/its state is `blocked`, not `done` or `stopped`\. A message is kept: it goes at the session's next turn end, if the session is alive and has one/)).toBeTruthy();
    // When it was last seen idle is history, and the time of an earlier look is not shown as "seen".
    expect(within(row).getByText(/last seen alive \(idle\)/)).toBeTruthy();
    expect(within(row).queryByText(/^seen /)).toBeNull();
  });

  it("offers no terminal while the list cannot be read and says why, then offers it again on fresh evidence and carries the click to the task's page", async () => {
    const unread = "registry_unreadable: Claude Code's list of sessions could not be read";
    let tasks = [task({ id: 3, number: 3, status: "running", run: run({ sight: "unknown", unknown_because: unread, refused: ["deliver_now", "stop", "open", "remove"] }) })];
    answers({ native_health: ready, native_tasks: () => board(tasks) });
    const { again } = renderPlanner();
    const row = await screen.findByTestId("task-3");
    expect(within(row).queryAllByRole("button").map((b) => b.textContent)).toEqual(["Message…", "Hold"]);
    expect(within(row).getByText(/not known: Claude Code's list of sessions could not be read\. A message is kept/)).toBeTruthy();
    expect(within(row).getByText(/Each comes back, where it applies, once the list shows the session alive or stopped/)).toBeTruthy();

    // Fresh and certain: the session has no process. The terminal is offered again, and the click goes to the task's page.
    tasks = [task({ id: 3, number: 3, status: "running", run: run({ sight: "no_process" }) })];
    await again();
    fireEvent.click(await screen.findByRole("button", { name: "Terminal" }));
    expect((await screen.findByTestId("where")).textContent).toBe('/projects/pilot/tasks/3 {"terminal":true,"run":1}');
  });

  // The follow-up of 2026-11-24: seen alive, and which session its short id names is in doubt.
  it("shows a session seen alive with its short id in doubt as alive, offers nothing that goes by that short id, and offers it again once the doubt goes", async () => {
    const shared = "short_id_in_doubt: another session's row in Claude Code's list has the same short id `2db186c2`";
    const doubted = run({ sight: "idle", identity_doubt: shared, refused: ["deliver_now", "stop", "open", "remove"], waiting: 1 });
    let tasks = [task({ id: 3, number: 3, status: "running", run: doubted })];
    answers({ native_health: ready, native_tasks: () => board(tasks) });
    const { again } = renderPlanner();
    const row = await screen.findByTestId("task-3");
    expect(within(row).getByText("Idle")).toBeTruthy();
    // No terminal, no Deliver now, no stop: each goes by the short id, which is in doubt. A message is still taken.
    expect(within(row).queryAllByRole("button").map((b) => b.textContent)).toEqual(["Message…", "Hold"]);
    expect(within(row).getByText(/shows the session idle, but which session its short id names is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`\./)).toBeTruthy();
    // The message dialog says so too, and does not promise the Deliver now that is refused.
    fireEvent.click(within(row).getByRole("button", { name: "Message…" }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.getByText(/which session its short id names is in doubt/)).toBeTruthy();
    expect(dialog.queryByText(/Deliver now sends it/)).toBeNull();
    expect(dialog.getByText(/when its last turn end named nothing still to come, but not while its short id is in doubt; otherwise the message waits\.$/)).toBeTruthy();
    fireEvent.click(dialog.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    // A terminal that is open is kept, whatever a new one would be.
    tasks = [task({ id: 3, number: 3, status: "running", run: { ...doubted, attached: true } })];
    await again();
    await waitFor(() => expect(within(screen.getByTestId("task-3")).queryAllByRole("button").map((b) => b.textContent)).toEqual(["Terminal", "Message…", "Hold"]));

    // The doubt goes: everything that goes by the short id is offered again, and the terminal's click is carried to the task's page.
    tasks = [task({ id: 3, number: 3, status: "running", run: run({ sight: "idle", waiting: 1 }) })];
    await again();
    await waitFor(() => expect(within(screen.getByTestId("task-3")).queryByText(/is in doubt/)).toBeNull());
    expect(within(screen.getByTestId("task-3")).queryAllByRole("button").map((b) => b.textContent)).toEqual(["Terminal", "Message…", "Deliver now", "Hold", "Stop"]);
    fireEvent.click(screen.getByRole("button", { name: "Terminal" }));
    expect((await screen.findByTestId("where")).textContent).toBe('/projects/pilot/tasks/3 {"terminal":true,"run":1}');
  });

  it("promises Deliver now in the message dialog only where it could go", async () => {
    answers({
      native_health: ready,
      native_tasks: board([
        task({ id: 3, number: 3, status: "running", run: run() }),
        task({ id: 4, number: 4, status: "running", hold: true, run: run({ id: 4 }) }),
      ]),
    });
    renderPlanner();
    const dialogOf = async (n: number) => {
      fireEvent.click(within(await screen.findByTestId(`task-${n}`)).getByRole("button", { name: "Message…" }));
      return within(await screen.findByRole("dialog"));
    };
    const free = await dialogOf(3);
    expect(free.getByText(/otherwise the message waits, and Deliver now sends it\./)).toBeTruthy();
    fireEvent.click(free.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    // On hold: nothing is sent to it, so nothing is promised.
    const held = await dialogOf(4);
    expect(held.queryByText(/Deliver now sends it/)).toBeNull();
    expect(held.getByText(/otherwise the message waits\.$/)).toBeTruthy();
  });

  it("does not promise Deliver now in the message dialog of a session open in a view", async () => {
    answers({ native_health: ready, native_tasks: board([task({ id: 5, number: 5, status: "running", run: run({ id: 5, attached: true }) })]) });
    renderPlanner();
    fireEvent.click(within(await screen.findByTestId("task-5")).getByRole("button", { name: "Message…" }));
    const dialog = within(await screen.findByRole("dialog"));
    expect(dialog.queryByText(/Deliver now sends it/)).toBeNull();
    expect(dialog.getByText(/otherwise the message waits\.$/)).toBeTruthy();
  });

  it("explains, in the message's own dialog, why a message for a session not known now is kept", async () => {
    answers({
      native_health: ready,
      native_tasks: board([
        task({
          id: 3,
          number: 3,
          status: "running",
          run: run({ sight: "unknown", unknown_because: "registry_unreadable: Claude Code's list of sessions could not be read", refused: ["deliver_now", "stop", "open", "remove"] }),
        }),
      ]),
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Message…" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/What Claude Code's list shows of the session now is not known: Claude Code's list of sessions could not be read\. A message is kept/)).toBeTruthy();
    // Deliver now is refused on this evidence: the dialog does not promise it.
    expect(within(dialog).queryByText(/Deliver now sends it/)).toBeNull();
    expect(within(dialog).getByText(/otherwise the message waits\.$/)).toBeTruthy();
  });

  it("asks before it delivers now, and does nothing when the answer is no", async () => {
    answers({
      native_health: ready,
      native_tasks: board([task({ id: 3, number: 3, status: "running", run: run({ waiting: 1 }) })]),
      native_task_deliver_now: { op: 9, run: 1, state: "succeeded", code: "woke", text: "the session was woken with it." },
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Deliver now" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/This stops the session and wakes it with the message that waits\. If it is in the middle of a turn, that turn is cut off/)).toBeTruthy();
    expect(asked("native_task_deliver_now")).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(asked("native_task_deliver_now")).toEqual([]);

    fireEvent.click(screen.getByRole("button", { name: "Deliver now" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Deliver now" }));
    await waitFor(() => expect(asked("native_task_deliver_now")).toEqual([{ task: 3, run: 1 }]));
    // The answer is shown as it came: its state in a word, its code, its own words.
    const outcome = await screen.findByTestId("planner-outcome");
    expect(within(outcome).getByText("Deliver now: done")).toBeTruthy();
    expect(within(outcome).getByText("woke")).toBeTruthy();
    expect(within(outcome).getByText("the session was woken with it.")).toBeTruthy();
  });

  it("asks before it stops a session, and before it gives up what is not known", async () => {
    answers({
      native_health: ready,
      native_tasks: board([
        task({
          id: 3,
          number: 3,
          status: "running",
          run: run(),
          unsettled: [{ op: 5, kind: "resume", state: "unknown", run: 1, started_at: "2026-11-12T00:30:00Z" }],
        }),
      ]),
      native_task_stop: { op: 9, run: 1, state: "failed", code: "not_run", text: "the stop could not be run. The task is on hold." },
      native_task_release: { op: 10, run: 1, state: "succeeded", code: "released", text: "what was begun and not settled was given up." },
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    expect(asked("native_task_stop")).toEqual([]);
    expect(within(await screen.findByRole("dialog")).getByText(/The task is put on hold first/)).toBeTruthy();
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Stop" }));
    await waitFor(() => expect(asked("native_task_stop")).toEqual([{ task: 3, run: 1 }]));
    // A stop that failed promises nothing about what was left: its own words say it.
    expect(await screen.findByText("Stop: not done")).toBeTruthy();
    expect(screen.getByText("the stop could not be run. The task is on hold.")).toBeTruthy();

    expect(screen.getByText(/A wake of its session was begun, and what became of it is not known/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Give it up" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/It is no proof/)).toBeTruthy();
    expect(asked("native_task_release")).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Give it up" }));
    await waitFor(() => expect(asked("native_task_release")).toEqual([{ task: 3, run: 1 }]));
  });

  // Finding 3129c9dd: what is confirmed is confirmed about the session the row showed.
  it("takes back an asking when the task's session is another one by then", async () => {
    let tasks = [task({ id: 3, number: 3, status: "running", run: run() })];
    answers({ native_health: ready, native_tasks: () => board(tasks), native_task_stop: { op: 9, run: 2, state: "succeeded", code: "stopped", text: "stopped" } });
    const view = renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    expect(await screen.findByRole("dialog")).toBeTruthy();
    tasks = [task({ id: 3, number: 3, status: "running", run: run({ id: 2, name: "bothq-pilot-3-ffff" }) })];
    await view.again();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(await screen.findByText("Nothing was asked")).toBeTruthy();
    expect(asked("native_task_stop")).toEqual([]);
    // Asked again, it names the session that is there now.
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Stop" }));
    await waitFor(() => expect(asked("native_task_stop")).toEqual([{ task: 3, run: 2 }]));
  });

  it("starts with the ordinary Start, and says that a start that waits for room did not start", async () => {
    answers({
      native_health: ready,
      native_tasks: board([task({ id: 2, number: 2, status: "agreed" })]),
      native_task_start: {
        report: { op: 4, run: null, state: "waiting", code: "waiting_for_room", text: "1 tasks of `pilot` are running; its limit is 1. Nothing was launched: the start waits for room as start request 5." },
        log: null,
        left_over: null,
        request: 5,
      },
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Start" }));
    expect(await screen.findByText("Start: waiting for room")).toBeTruthy();
    expect(screen.getByText("waiting_for_room")).toBeTruthy();
    expect(asked("native_task_start")).toEqual([{ task: 2 }]);
    // No second question was asked of the user, and nothing more was asked of the backend.
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows a start that waits, why, and offers only its cancel, of the request the row showed", async () => {
    const waiting = {
      id: 5,
      task: 2,
      by: "driver",
      state: "pending",
      model: null,
      effort: null,
      waits_because: "at_capacity",
      wait_text: "1 tasks of `pilot` are running; its limit is 1",
      checks: 2,
      next_check_at: "2026-11-12T01:00:30Z",
      request_op: 4,
      claim_op: null,
      outcome: null,
      outcome_text: null,
      cancelled_by: null,
      created_at: "2026-11-12T01:00:00Z",
      claimed_at: null,
      ended_at: null,
      room_stops: [],
    };
    answers({
      native_health: ready,
      native_tasks: board([
        task({ id: 2, number: 2, status: "agreed", start_request: waiting }),
        task({ id: 3, number: 3, status: "agreed", start_request: { ...waiting, id: 6, task: 3, state: "claimed", claim_op: 9 } }),
      ]),
      native_start_request_cancel: { cancelled: true, state: "cancelled", text: "Start request 5 is cancelled: nothing was launched for it, and nothing will be." },
    });
    renderPlanner();
    const row = await screen.findByTestId("task-2");
    expect(within(row).getByText("waiting to start")).toBeTruthy();
    expect(within(row).getByText(/Waiting to start \(request 5, asked for by the Driver\): the project is running as many tasks as its limit allows\. Nothing has been launched yet\./)).toBeTruthy();
    expect(within(row).queryAllByRole("button").map((b) => b.textContent)).toEqual(["Cancel waiting start"]);
    // A claimed start is being launched: nothing to cancel, and no second start.
    const claimed = screen.getByTestId("task-3");
    expect(within(claimed).queryAllByRole("button")).toEqual([]);
    expect(within(claimed).getByText(/is being launched now\. It can no longer be cancelled\./)).toBeTruthy();

    fireEvent.click(within(row).getByRole("button", { name: "Cancel waiting start" }));
    expect(await screen.findByText("Cancel the waiting start: done")).toBeTruthy();
    expect(asked("native_start_request_cancel")).toEqual([{ project: "pilot", request: 5 }]);
    expect(asked("native_task_start")).toEqual([]);
  });

  it("says beside a start that waits what came of the stop made to make room for it, a process seen apart from a stop not confirmed", async () => {
    const stop = { op: 31, task: 1, number: 1, run: 1, sending: true, started_at: null, finished_at: null };
    const waiting = (id: number, task: number, state: string, outcome: string) => ({
      id, task, by: "user", state: "pending", model: null, effort: null, waits_because: "at_capacity", wait_text: null, checks: 1, next_check_at: null, request_op: 4,
      claim_op: null, outcome: null, outcome_text: null, cancelled_by: null, created_at: "2026-11-12T01:00:00Z", claimed_at: null, ended_at: null,
      room_stops: [{ ...stop, op: id * 10, state, outcome }],
    });
    answers({
      native_health: ready,
      native_tasks: board([
        task({ id: 2, number: 2, status: "agreed", start_request: waiting(5, 2, "unknown", "still_running: session 2db186c2 was told to stop to make room, and the list still shows it with a process (idle)") }),
        task({ id: 3, number: 3, status: "agreed", start_request: waiting(6, 3, "unknown", "stop_unconfirmed: session 2db186c2 was told to stop to make room, and its stopped state could not be confirmed") }),
      ]),
    });
    renderPlanner();
    const seen = await screen.findByTestId("task-2");
    expect(within(seen).getByText("Stop of task 1's idle session to make room (operation 50): told to stop, still shown with a process: not known whether it stops.")).toBeTruthy();
    const unconfirmed = screen.getByTestId("task-3");
    expect(within(unconfirmed).getByText("Stop of task 1's idle session to make room (operation 60): told to stop, stopped state not confirmed: not known whether it stopped.")).toBeTruthy();
    expect(within(unconfirmed).queryByText(/still shown with a process/)).toBeNull();
  });

  it("says when a cancel came too late, and undoes nothing", async () => {
    answers({
      native_health: ready,
      native_tasks: board([
        task({
          id: 2,
          number: 2,
          status: "agreed",
          start_request: { id: 5, task: 2, by: "user", state: "pending", model: null, effort: null, waits_because: "checkout_in_use", wait_text: null, checks: 0, next_check_at: null, request_op: null, claim_op: null, outcome: null, outcome_text: null, cancelled_by: null, created_at: "2026-11-12T01:00:00Z", claimed_at: null, ended_at: null, room_stops: [] },
        }),
      ]),
      native_start_request_cancel: { cancelled: false, state: "claimed", text: "Start request 5 was already claimed: its launch may be under way and is not undone. The task shows what came of it." },
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Cancel waiting start" }));
    expect(await screen.findByText("Cancel the waiting start: not done")).toBeTruthy();
    expect(screen.getByText(/already claimed: its launch may be under way and is not undone/)).toBeTruthy();
  });

  it("starts, agrees, holds and looks without asking twice, and shows each answer", async () => {
    answers({
      native_health: ready,
      native_tasks: board([
        task({ id: 1, number: 1, status: "idea" }),
        task({ id: 2, number: 2, status: "agreed" }),
        task({ id: 3, number: 3, status: "running", run: run() }),
      ]),
      native_task_set_status: { status: "agreed", log: { written: true, account: "wrote tasks/0001.md", why_not: null, warning: null } },
      native_task_start: {
        report: { op: 4, run: 2, state: "failed", code: "at_capacity", text: "2 tasks of `pilot` are running; its limit is 2" },
        log: null,
        left_over: null,
      },
      native_task_hold: null,
      native_project_look: { problems: [{ path: "tasks/0009-x.md", why: "it has no `## Brief`" }], complete: true },
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Agree" }));
    expect(await screen.findByText("The task is agreed now")).toBeTruthy();
    expect(asked("native_task_set_status")).toEqual([{ task: 1, status: "agreed" }]);

    fireEvent.click(screen.getByRole("button", { name: "Start" }));
    expect(await screen.findByText("Start: not done")).toBeTruthy();
    expect(screen.getByText("at_capacity")).toBeTruthy();
    expect(asked("native_task_start")).toEqual([{ task: 2 }]);

    fireEvent.click(screen.getByRole("button", { name: "Hold" }));
    expect(await screen.findByText("The task is on hold")).toBeTruthy();
    expect(asked("native_task_hold")).toEqual([{ task: 3, on: true }]);

    fireEvent.click(screen.getByRole("button", { name: "Look at the task files again" }));
    expect(await screen.findByText("tasks/0009-x.md: it has no `## Brief`")).toBeTruthy();
    expect(asked("native_project_look")).toEqual([{ project: "pilot" }]);
  });

  // Advisory 0a721892. The click is for the session this row showed: its run goes with it,
  // and the task's page asks for that run's terminal and no other's.
  it("carries a click on a task's terminal to the task's page, with the run the row showed", async () => {
    answers({ native_health: ready, native_tasks: board([task({ id: 3, number: 3, status: "running", run: run({ id: 41 }) })]) });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Terminal" }));
    expect((await screen.findByTestId("where")).textContent).toBe('/projects/pilot/tasks/3 {"terminal":true,"run":41}');
  });

  it("makes a task from a title, where it comes from and a brief", async () => {
    answers({
      native_health: ready,
      native_tasks: board([]),
      native_task_create: { task: 4, number: 7, path: "tasks/0007-x.md", account: "wrote tasks/0007-x.md (snapshot 9f8e7d6)", warning: null },
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "New task" }));
    const dialog = await screen.findByRole("dialog");
    const make = within(dialog).getByRole("button", { name: "Make it" }) as HTMLButtonElement;
    expect(make.disabled).toBe(true);
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Tidy the README" } });
    fireEvent.change(within(dialog).getByLabelText(/Brief/), { target: { value: "Make it shorter." } });
    fireEvent.click(make);
    await waitFor(() =>
      expect(asked("native_task_create")).toEqual([{ project: "pilot", title: "Tidy the README", source: null, brief: "Make it shorter." }]),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(await screen.findByText("Task 7 was made, as an idea")).toBeTruthy();
    expect(screen.getByText("wrote tasks/0007-x.md (snapshot 9f8e7d6)")).toBeTruthy();
  });

  // A dialog shows the answer to what is asked from it, and no earlier answer.
  it("opens its dialogs without an earlier answer in them", async () => {
    answers({
      native_health: ready,
      native_tasks: board([task({ id: 3, number: 3, status: "running", run: run() })]),
      native_task_hold: null,
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Hold" }));
    expect(await screen.findByText("The task is on hold")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "New task" }));
    expect(within(await screen.findByRole("dialog")).queryByTestId("planner-outcome")).toBeNull();
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    fireEvent.click(screen.getByRole("button", { name: "Hold" }));
    expect(await screen.findByText("The task is on hold")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Message…" }));
    expect(within(await screen.findByRole("dialog")).queryByTestId("planner-outcome")).toBeNull();
  });

  it("keeps the new task's words when it could not be made, and says why", async () => {
    answers({
      native_health: ready,
      native_tasks: board([]),
      native_task_create: () => Promise.reject({ kind: "Internal", message: "tasks/0003-x.md cannot be read: which numbers are taken cannot be told" }),
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "New task" }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Tidy the README" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Make it" }));
    expect(await within(dialog).findByText("New task: it could not be asked")).toBeTruthy();
    expect(within(dialog).getByText(/which numbers are taken cannot be told/)).toBeTruthy();
    expect((within(dialog).getByLabelText("Title") as HTMLInputElement).value).toBe("Tidy the README");
  });

  it("sends a session a message, and says that it is saved whatever became of sending it on", async () => {
    answers({
      native_health: ready,
      native_tasks: board([task({ id: 3, number: 3, status: "running", run: run() })]),
      native_task_follow_up: {
        tag: "bhq-fu-aaaa",
        report: { op: null, run: 1, state: "unknown", code: "saved_not_sent_on", text: "whether it was sent on is not known" },
      },
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Message…" }));
    const dialog = await screen.findByRole("dialog");
    fireEvent.change(within(dialog).getByLabelText("The message"), { target: { value: "Also update the README." } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Send" }));
    await waitFor(() => expect(asked("native_task_follow_up")).toEqual([{ task: 3, run: 1, text: "Also update the README." }]));
    expect(await screen.findByText("The message is saved (bhq-fu-aaaa)")).toBeTruthy();
    expect(screen.getByText("It is saved under that name: do not send it a second time.")).toBeTruthy();
  });

  // Finding 166f8e9f: what is typed while an answer is on its way was never sent, and would
  // be lost with the dialog or the draft when the answer comes. So the fields are locked.
  it("locks a dialog's fields while what was asked from it is on its way", async () => {
    let answer!: (v: unknown) => void;
    answers({
      native_health: ready,
      native_tasks: board([task({ id: 3, number: 3, status: "running", run: run() })]),
      native_task_create: () => new Promise((res) => (answer = res)),
      native_task_follow_up: () => new Promise((res) => (answer = res)),
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "New task" }));
    let dialog = await screen.findByRole("dialog");
    fireEvent.change(within(dialog).getByLabelText("Title"), { target: { value: "Tidy" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Make it" }));
    await waitFor(() => expect((within(dialog).getByLabelText("Title") as HTMLInputElement).disabled).toBe(true));
    expect((within(dialog).getByLabelText(/Brief/) as HTMLTextAreaElement).disabled).toBe(true);
    expect((within(dialog).getByLabelText(/Where it comes from/) as HTMLInputElement).disabled).toBe(true);
    answer({ task: 4, number: 7, path: "tasks/0007-x.md", account: "wrote it", warning: null });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    fireEvent.click(screen.getByRole("button", { name: "Message…" }));
    dialog = await screen.findByRole("dialog");
    fireEvent.change(within(dialog).getByLabelText("The message"), { target: { value: "Read this." } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Send" }));
    await waitFor(() => expect((within(dialog).getByLabelText("The message") as HTMLTextAreaElement).disabled).toBe(true));
    answer({ tag: "bhq-fu-aaaa", report: { op: null, run: 1, state: "nothing", code: "session_alive", text: "it waits" } });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("keeps a rule that is being written through a change of the saved one, and follows it when nothing is being written", async () => {
    let rule: string | null = "Never merge.";
    let saved!: (v: null) => void;
    answers({
      native_health: ready,
      native_tasks: () => ({ ...board([]), project: { ...board([]).project, git_rule: rule } }),
      native_project_set_git_rule: () => new Promise((res) => (saved = res)),
    });
    const view = renderPlanner();
    const box = (await screen.findByLabelText("What its tasks are told about git")) as HTMLTextAreaElement;
    // Nothing is being written: the box follows the saved rule.
    rule = "Never merge. Never push.";
    await view.again();
    await waitFor(() => expect(box.value).toBe("Never merge. Never push."));
    // Something is being written: a change of the saved rule leaves it alone.
    fireEvent.change(box, { target: { value: "My own rule" } });
    rule = "Changed elsewhere.";
    await view.again();
    await waitFor(() => expect(asked("native_tasks").length).toBeGreaterThanOrEqual(3));
    expect((screen.getByLabelText("What its tasks are told about git") as HTMLTextAreaElement).value).toBe("My own rule");
    // While it is being saved the box is locked; afterwards it holds what was saved.
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect((screen.getByLabelText("What its tasks are told about git") as HTMLTextAreaElement).disabled).toBe(true));
    rule = "My own rule";
    saved(null);
    await view.again();
    await waitFor(() => expect((screen.getByLabelText("What its tasks are told about git") as HTMLTextAreaElement).disabled).toBe(false));
    expect((screen.getByLabelText("What its tasks are told about git") as HTMLTextAreaElement).value).toBe("My own rule");
    expect(asked("native_project_set_git_rule")).toEqual([{ project: "pilot", rule: "My own rule" }]);
  });

  it("saves what the project's tasks are told about git", async () => {
    answers({ native_health: ready, native_tasks: board([]), native_project_set_git_rule: null });
    renderPlanner();
    const rule = (await screen.findByLabelText("What its tasks are told about git")) as HTMLTextAreaElement;
    expect(rule.value).toBe("Never merge.");
    const save = screen.getByRole("button", { name: "Save" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    fireEvent.change(rule, { target: { value: "" } });
    fireEvent.click(save);
    await waitFor(() => expect(asked("native_project_set_git_rule")).toEqual([{ project: "pilot", rule: "" }]));
    expect(await screen.findByText("Its tasks are told nothing about git now")).toBeTruthy();
  });

  it("saves how many of the project's tasks run at a time, and only a whole number from 1 to 12", async () => {
    answers({ native_health: ready, native_tasks: board([]), native_project_set_max_running: null });
    renderPlanner();
    const box = (await screen.findByLabelText("How many of its tasks run at a time")) as HTMLInputElement;
    expect(box.value).toBe("2");
    const save = screen.getByRole("button", { name: "Save the limit" }) as HTMLButtonElement;
    expect(save.disabled).toBe(true);
    for (const not of ["", "0", "13", "2.5", "-1"]) {
      fireEvent.change(box, { target: { value: not } });
      expect(save.disabled, JSON.stringify(not)).toBe(true);
      expect(screen.getByText("A whole number from 1 to 12.")).toBeTruthy();
    }
    fireEvent.change(box, { target: { value: "5" } });
    expect(screen.queryByText("A whole number from 1 to 12.")).toBeNull();
    expect(save.disabled).toBe(false);
    fireEvent.click(save);
    await waitFor(() => expect(asked("native_project_set_max_running")).toEqual([{ project: "pilot", most: 5 }]));
    expect(await screen.findByText("At most 5 of its tasks run at a time now")).toBeTruthy();
    expect(screen.getByText(/Lowering the limit stops nothing/)).toBeTruthy();
  });

  it("keeps a limit that is being written through a change of the saved one, and says a save that was refused", async () => {
    let limit = 2;
    let refuse!: (why: unknown) => void;
    answers({
      native_health: ready,
      native_tasks: () => ({ ...board([]), project: { ...board([]).project, max_running: limit } }),
      native_project_set_max_running: () => new Promise((_, no) => (refuse = no)),
    });
    const view = renderPlanner();
    const box = () => screen.getByLabelText("How many of its tasks run at a time") as HTMLInputElement;
    await screen.findByLabelText("How many of its tasks run at a time");
    // Nothing is being written: the box follows the saved limit.
    limit = 4;
    await view.again();
    await waitFor(() => expect(box().value).toBe("4"));
    // Something is being written: a change of the saved limit leaves it alone.
    fireEvent.change(box(), { target: { value: "7" } });
    limit = 3;
    await view.again();
    expect(await screen.findByText(/at most 3 at a time/)).toBeTruthy();
    expect(box().value).toBe("7");
    // While it is being saved the box is locked. The backend's own refusal says that nothing
    // was changed: that is said, and what was written stays.
    fireEvent.click(screen.getByRole("button", { name: "Save the limit" }));
    await waitFor(() => expect(box().disabled).toBe(true));
    const read = asked("native_tasks").length;
    refuse({ kind: "Validation", message: "the project `pilot` is not enabled for native tasks. Nothing was changed." });
    await waitFor(() => expect(box().disabled).toBe(false));
    expect(screen.getByText("The limit was not saved")).toBeTruthy();
    expect(screen.getByText("the project `pilot` is not enabled for native tasks. Nothing was changed.")).toBeTruthy();
    expect(box().value).toBe("7");
    expect((screen.getByRole("button", { name: "Save the limit" }) as HTMLButtonElement).disabled).toBe(false);
    expect(asked("native_project_set_max_running")).toEqual([{ project: "pilot", most: 7 }]);
    expect(asked("native_tasks").length, "a refusal was followed by a reading it did not need").toBe(read);
  });

  // Advisory 782aaf17: an answer that never came says nothing of what was written.
  it("does not call a limit unsaved when no answer came back, and reads back what is saved", async () => {
    for (const lost of [{ kind: "Internal", message: "the native area is closing" }, "IPC connection closed"]) {
      let limit = 2;
      answers({
        native_health: ready,
        native_tasks: () => ({ ...board([]), project: { ...board([]).project, max_running: limit } }),
        // The write lands, and its answer is lost on the way back.
        native_project_set_max_running: (args: unknown) => {
          limit = (args as { most: number }).most;
          return Promise.reject(lost);
        },
      });
      const view = renderPlanner();
      const box = (await screen.findByLabelText("How many of its tasks run at a time")) as HTMLInputElement;
      fireEvent.change(box, { target: { value: "7" } });
      const read = asked("native_tasks").length;
      fireEvent.click(screen.getByRole("button", { name: "Save the limit" }));
      expect(await screen.findByText("Whether the limit was saved is not known")).toBeTruthy();
      expect(screen.getByText(typeof lost === "string" ? lost : lost.message)).toBeTruthy();
      expect(screen.queryByText(/could not be asked|was not saved/)).toBeNull();
      // What is saved is read again by itself, and shown: here it is what was written.
      await waitFor(() => expect(asked("native_tasks").length).toBeGreaterThan(read));
      expect(await screen.findByText("How many of its tasks run at a time (7)")).toBeTruthy();
      expect(box.value).toBe("7");
      expect((screen.getByRole("button", { name: "Save the limit" }) as HTMLButtonElement).disabled).toBe(true);
      view.unmount();
    }
  });

  // Finding 6447225d: nothing of the project that was left shows, or acts, under another.
  it("leaves an asking, a draft and an answer behind with the project they were about", async () => {
    const other: Board = { ...board([task({ id: 9, number: 1, title: "The other's task", status: "running", run: run({ id: 4 }) })]) };
    other.project = { ...other.project, project: "other", git_rule: null };
    answers({
      native_health: ready,
      native_tasks: (args: unknown) => ((args as { project: string }).project === "other" ? other : board([task({ id: 3, number: 3, status: "running", run: run() })])),
      native_task_hold: null,
      native_task_stop: { op: 9, run: 4, state: "succeeded", code: "stopped", text: "stopped" },
    });
    renderPlanner();
    fireEvent.click(await screen.findByRole("button", { name: "Hold" }));
    expect(await screen.findByText("The task is on hold")).toBeTruthy();
    fireEvent.change(screen.getByLabelText("What its tasks are told about git"), { target: { value: "A draft for pilot." } });
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(await screen.findByRole("dialog")).toBeTruthy();

    fireEvent.click(screen.getByRole("link", { name: "to the other project" }));
    expect(await screen.findByText("The other's task")).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByTestId("planner-outcome")).toBeNull();
    expect((screen.getByLabelText("What its tasks are told about git") as HTMLTextAreaElement).value).toBe("");
    expect(asked("native_task_stop")).toEqual([]);
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Stop" }));
    await waitFor(() => expect(asked("native_task_stop")).toEqual([{ task: 9, run: 4 }]));
  });

  it("says so, and reads nothing, while the planner is not ready", async () => {
    answers({ native_health: { ...ready, standing: "starting", watcher: null } });
    renderPlanner();
    expect(await screen.findByText("The planner is starting")).toBeTruthy();
    expect(asked("native_tasks")).toEqual([]);
  });
});

// The planner asks for nothing again by itself: it reads again when the
// backend says that something changed. Rendered inside the real `Providers`,
// so the wire from the event to this screen's read is what is tested.
describe("ProjectPlanner — `native:changed`", () => {
  it("reads the project's tasks again when the backend says something changed", async () => {
    const handlers = new Map<string, (payload: unknown) => void>();
    mockListen.mockImplementation(async (name, cb) => {
      handlers.set(name as string, (payload) => (cb as (e: { payload: unknown }) => void)({ payload }));
      return () => {};
    });
    let tasks = [task({ id: 2, number: 2, status: "agreed" })];
    answers({ native_health: ready, native_tasks: () => board(tasks) });
    render(
      <Providers>
        <MemoryRouter initialEntries={["/projects/pilot"]}>
          <Routes>
            <Route path="projects/:project" element={<ProjectPlanner />} />
          </Routes>
        </MemoryRouter>
      </Providers>,
    );
    expect(await screen.findByRole("region", { name: "Agreed" })).toBeTruthy();
    expect(asked("native_tasks")).toHaveLength(1);

    tasks = [task({ id: 2, number: 2, status: "running", run: run() })];
    await waitFor(() => expect(handlers.has("native:changed")).toBe(true));
    handlers.get("native:changed")!({ project: "pilot" });
    expect(await screen.findByRole("region", { name: "In progress" })).toBeTruthy();
    expect(asked("native_tasks")).toHaveLength(2);
    // Where the planner stands is read again too: a change of that is said the same way.
    expect(asked("native_health").length).toBeGreaterThanOrEqual(2);
  });
});

// The project's Driver stands beside its tasks, on the same page: a request of
// Codex's to the user is drawn there, so it is before the user whenever the
// planner is.
describe("ProjectPlanner — the project's Driver", () => {
  it("shows the Driver's panel beside the tasks, for this project", async () => {
    answers({ native_health: ready, native_tasks: board([task()]) });
    renderPlanner();
    const panel = await screen.findByTestId("driver-chat");
    await waitFor(() => expect(within(panel).getByTestId("driver-standing").textContent).toBe("Not started"));
    expect(asked("native_driver_status")).toEqual([{ project: "pilot" }]);
    expect(asked("native_driver_history")).toEqual([{ project: "pilot", before: null }]);
    // The tasks are still there, beside it.
    expect(screen.getByTestId("task-1")).toBeTruthy();
  });

  it("leaves a message that was being written, and the conversation it was for, with their project", async () => {
    const other: Board = { ...board([task({ id: 9, number: 1, title: "The other's task" })]) };
    other.project = { ...other.project, project: "other" };
    const absent = noDriver.native_driver_status as Record<string, unknown>;
    answers({
      native_health: ready,
      native_tasks: (args: unknown) => ((args as { project: string }).project === "other" ? other : board([task()])),
      // The pilot's Driver has a conversation under way; the other project's was never started.
      native_driver_status: (args: unknown) =>
        (args as { project: string }).project === "other" ? absent : { ...absent, conversation: "c-pilot", standing: { kind: "starting", why: null, held_up: null, exit: null, under_it: null, thread: null } },
      native_driver_send: { turn: 1, conversation: "c-other", delivery: "waiting", already: false },
    });
    renderPlanner();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Starting"));
    fireEvent.change(screen.getByLabelText("A message for the Driver"), { target: { value: "A draft for pilot." } });

    fireEvent.click(screen.getByRole("link", { name: "to the other project" }));
    expect(await screen.findByText("The other's task")).toBeTruthy();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Not started"));
    const box = screen.getByLabelText("A message for the Driver") as HTMLTextAreaElement;
    expect(box.value).toBe("");
    // What is written now is for the other project, and names nothing of the pilot's conversation.
    fireEvent.change(box, { target: { value: "Hello, other." } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(1));
    expect(asked("native_driver_send")[0]).toMatchObject({ project: "other", conversation: null, text: "Hello, other." });
  });

  it("shows no panel for a project whose tasks cannot be read", async () => {
    answers({
      native_health: ready,
      native_tasks: () => {
        throw { kind: "NotFound", message: "the project `pilot` is not enabled for native tasks" };
      },
    });
    renderPlanner();
    await waitFor(() => expect(screen.getByText(/not enabled for native tasks/)).toBeTruthy());
    expect(screen.queryByTestId("driver-chat")).toBeNull();
    expect(asked("native_driver_status")).toHaveLength(0);
  });

  // The default list leaves archived tasks out; the Archived view lists them with Restore and the way to their page.
  it("hides archived tasks by default, and lists them under Archived with Restore and their page", async () => {
    let tasks = [
      task({ id: 1, number: 1, title: "Still going", status: "agreed" }),
      task({ id: 2, number: 2, title: "Finished, kept in view", status: "done" }),
      task({ id: 3, number: 3, title: "Finished and put away", status: "done", archived_at: "2026-11-12T03:00:00Z", archived_by: "driver", run: run({ attached: true }) }),
    ];
    answers({
      native_health: ready,
      native_tasks: () => board(tasks),
      native_task_restore: (args: unknown) => {
        tasks = tasks.map((t) => (t.id === 3 ? { ...t, archived_at: null, archived_by: null } : t));
        return { task: (args as { task: number }).task, code: "restored", changed: true, number: 3, status: "done", archived_at: null, archived_by: null, text: "task 3 is restored: it is among the planner's tasks again, as it was." };
      },
    });
    const { again } = renderPlanner();
    expect(await screen.findByText("Still going")).toBeTruthy();
    expect(screen.queryByText("Finished and put away")).toBeNull();
    expect(screen.getByRole("tab", { name: "Tasks · 2" }).getAttribute("aria-selected")).toBe("true");
    expect(screen.getByText(/3 tasks \(1 archived\)/)).toBeTruthy();
    expect(screen.getByText(/1 archived task has a session that is not over/)).toBeTruthy();

    fireEvent.click(screen.getByRole("tab", { name: "Archived · 1" }));
    const shelf = await screen.findByRole("region", { name: "Archived" });
    expect(screen.queryByText("Still going")).toBeNull();
    const row = within(shelf).getByTestId("archived-3");
    expect(within(row).getByText(/by the Driver/)).toBeTruthy();
    // Its session and its open terminal are shown as they are: archiving stopped nothing.
    expect(within(row).getByText("terminal open")).toBeTruthy();
    expect(within(row).getByRole("link", { name: "Its page and history" }).getAttribute("href")).toBe("/projects/pilot/tasks/3");

    fireEvent.click(within(row).getByRole("button", { name: "Restore" }));
    await waitFor(() => expect(asked("native_task_restore")).toEqual([{ project: "pilot", task: 3 }]));
    expect(await screen.findByText("The task is restored")).toBeTruthy();
    await again();
    expect(await screen.findByText("No task of this project is archived.")).toBeTruthy();
    fireEvent.click(screen.getByRole("tab", { name: "Tasks · 3" }));
    expect(await screen.findByText("Finished and put away")).toBeTruthy();
    expect(mockInvoke.mock.calls.map(([c]) => c).filter((c) => /stop|remove|hold|release|view/.test(c))).toEqual([]);
  });

  // Only a done task that is not archived is offered Archive; the project goes with the task.
  it("offers Archive on a done task only, and says what bot-hq answered", async () => {
    answers({
      native_health: ready,
      native_tasks: board([
        task({ id: 1, number: 1, title: "Agreed one", status: "agreed" }),
        task({ id: 2, number: 2, title: "Done one", status: "done", run: run() }),
      ]),
      native_task_archive: { task: 2, code: "already_archived", changed: false, number: 2, status: "done", archived_at: "2026-11-12T03:00:00Z", archived_by: "user", text: "task 2 was archived already, at 2026-11-12T03:00:00Z by user: nothing was changed" },
    });
    renderPlanner();
    const agreed = await screen.findByTestId("task-1");
    expect(within(agreed).queryByRole("button", { name: "Archive" })).toBeNull();
    const done = screen.getByTestId("task-2");
    fireEvent.click(within(done).getByRole("button", { name: "Archive" }));
    await waitFor(() => expect(asked("native_task_archive")).toEqual([{ project: "pilot", task: 2 }]));
    expect(await screen.findByText("The task was archived already")).toBeTruthy();
    expect(screen.getByText(/nothing was changed/)).toBeTruthy();
  });

  // A pause is confirmed first, with what it costs; its answer is shown task by task, and the
  // banner afterwards says what the last look saw. Resume needs no confirmation.
  it("pauses the project after a confirmation and resumes it, saying what each came to", async () => {
    let paused = false;
    const shown = () => {
      const now = board([task({ id: 1, number: 1, status: "running", run: run() })]);
      if (paused) now.project = { ...now.project, paused_at: "2026-11-24T13:40:00.000Z", paused_by: "user", to_continue: 1 };
      return now;
    };
    answers({
      native_health: ready,
      native_tasks: shown,
      native_project_pause: () => {
        paused = true;
        return { project: "pilot", paused_at: "2026-11-24T13:40:00.000Z", paused_by: "user", newly: true, quiet: true, sessions: [{ task: 1, number: 1, outcome: "stopped", resumes: true, text: "stopped (it was working); it is continued when the project is resumed." }] };
      },
      native_project_resume: () => {
        paused = false;
        return { project: "pilot", resumed: true, why: null, continued: [1], kept: [] };
      },
    });
    renderPlanner();
    const control = await screen.findByTestId("project-pause");
    fireEvent.click(within(control).getByRole("button", { name: "Pause" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/That interrupts turns and ends commands the sessions have running/)).toBeTruthy();
    expect(asked("native_project_pause")).toEqual([]);
    fireEvent.click(within(dialog).getByRole("button", { name: "Pause" }));
    await waitFor(() => expect(asked("native_project_pause")).toEqual([{ project: "pilot" }]));
    expect(await screen.findByText("pilot is paused: every session of its tasks was seen stopped")).toBeTruthy();
    expect(screen.getByText("Task 1: stopped (it was working); it is continued when the project is resumed.")).toBeTruthy();
    expect(await within(control).findByText(/Paused since 2026-11-24T13:40:00.000Z by you: .* 1 interrupted session is continued when it is resumed\.$/)).toBeTruthy();
    fireEvent.click(within(control).getByRole("button", { name: "Resume" }));
    await waitFor(() => expect(asked("native_project_resume")).toEqual([{ project: "pilot" }]));
    expect(await screen.findByText("pilot is resumed")).toBeTruthy();
    expect(screen.getByText("Continued with a message of bot-hq's own: task 1.")).toBeTruthy();
    await waitFor(() => expect(within(control).queryByText(/Paused since/)).toBeNull());
  });
});
