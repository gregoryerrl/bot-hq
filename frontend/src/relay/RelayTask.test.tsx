import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import type { MessageView, NativeHealthView, RunView, TaskPageView, TaskView } from "../lib/bindings";
import { RelayTask } from "./RelayTask";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
// The terminal draws on a canvas jsdom does not have; nothing here opens one.
vi.mock("../components/TerminalPane", () => ({ TerminalPane: () => null }));

const mockInvoke = vi.mocked(invoke);
const asked = (cmd: string) => mockInvoke.mock.calls.filter(([c]) => c === cmd).map(([, args]) => args);

const ready: NativeHealthView = {
  standing: "ready",
  note: null,
  watcher: { looked_at: "2026-11-12T01:00:00Z", list_readable: true, trouble: null },
  library_push: null,
  late_end: null,
};

const run: RunView = {
  id: 1,
  name: "bothq-pilot-1-a1b2",
  session: "00000000-0000-4000-8000-000000000001",
  short: "00000000",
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
};

const task = (over: Partial<TaskView> = {}): TaskView => ({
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
  run,
  archived_at: null,
  archived_by: null,
  ...over,
});

const page = (t: TaskView): TaskPageView => ({
  detail: {
    project: "pilot",
    task: t,
    start_requests: [],
    runs: t.run ? [{ run: t.run, messages, copies: [], requested: null }] : [],
    ops: [],
    archive: [],
  },
  file: { path: t.file_path, source: null, brief: "Make the README shorter.", decisions: "", log: "" },
  file_problem: null,
});

let current: TaskView;
let messages: MessageView[];

beforeEach(() => {
  messages = [];
  current = task();
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (cmd: string) => {
    if (cmd === "native_health") return ready;
    if (cmd === "native_task_detail") return page(current);
    if (cmd === "native_task_hold") return null;
    if (cmd === "list_task_drivers") return [{ project: "pilot", task: 10, driver: "s-drv" }, { project: "other", task: 10, driver: "s-1" }];
    if (cmd === "list_sessions") return [{ id: "s-drv", title: "pilot driver" }];
    throw { kind: "Internal", message: `no answer for ${cmd}` };
  });
});

function renderTask() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={qc}>
      <MemoryRouter initialEntries={["/relay/tasks/pilot/10"]}>
        <Routes>
          <Route path="relay/tasks/:project/:task" element={<div className="relay"><RelayTask /></div>} />
        </Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

describe("Relay's task page", () => {
  it("draws Relay's header in place of the classic one, with the ways to the classic pages", async () => {
    renderTask();
    expect(await screen.findByRole("heading", { name: "#1 Tidy the README" })).toBeInTheDocument();
    const head = screen.getByRole("banner");
    expect(within(head).getByText("pilot")).toBeInTheDocument();
    expect(within(head).getByText("In progress")).toBeInTheDocument();
    expect(within(head).getByText(/^Its session: Working/)).toBeInTheDocument();
    expect(within(head).getByRole("link", { name: "Open the classic page" })).toHaveAttribute(
      "href",
      "/relay/classic/projects/pilot/tasks/10",
    );
    expect(within(head).getByRole("link", { name: "The project's planner" })).toHaveAttribute(
      "href",
      "/relay/classic/projects/pilot",
    );
    // The classic header's breadcrumb is not drawn.
    expect(screen.queryByRole("link", { name: "Projects" })).not.toBeInTheDocument();
  });

  it("names a hold and an archive in the header", async () => {
    current = task({ hold: true, archived_at: "2026-11-12T02:00:00Z" });
    renderTask();
    const head = await screen.findByRole("banner");
    // Agents' word for it.
    expect(await within(head).findByText("Held")).toBeInTheDocument();
    expect(within(head).getByText("Archived")).toBeInTheDocument();
  });

  it("names a task whose session is gone as Agents does, not in progress", async () => {
    current = task({ run: { ...run, sight: "no_process" } });
    renderTask();
    const head = await screen.findByRole("banner");
    expect(await within(head).findByText("Started, nothing running now")).toBeInTheDocument();
    expect(within(head).queryByText("In progress")).toBeNull();
  });

  it("puts the session, the status and the file before the terminal and the messages", async () => {
    renderTask();
    const session = await screen.findByRole("heading", { name: "Session" });
    const status = screen.getByRole("region", { name: "The task's status" });
    const file = screen.getByRole("heading", { name: "The task's file" });
    const terminal = screen.getByRole("heading", { name: "Terminal" });
    const messages = screen.getByRole("heading", { name: /messages/i });
    const follows = (a: Element, b: Element) =>
      expect(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    follows(session, status);
    follows(status, file);
    follows(file, terminal);
    follows(terminal, messages);
  });

  it("keeps the status buttons in one row, with their help on hover", async () => {
    current = task({ status: "done", run: { ...run, sight: "gone" } });
    renderTask();
    const status = await screen.findByRole("region", { name: "The task's status" });
    const archive = within(status).getByRole("button", { name: "Archive" });
    expect(archive.parentElement).toBe(within(status).getByRole("button", { name: "Drop" }).parentElement);
    expect(archive).toHaveAttribute("title", expect.stringMatching(/^Archiving only puts a done task away/));
    expect(within(status).getByRole("button", { name: "Drop" })).toHaveAttribute(
      "title",
      expect.stringMatching(/^A status is somebody's word/),
    );
    expect(screen.queryByText(/^A status is somebody's word/)).not.toBeInTheDocument();
    expect(screen.queryByText(/^Archiving only puts/)).not.toBeInTheDocument();
  });

  it("offers no message box for a session that is gone, and says so once", async () => {
    current = task({ run: { ...run, sight: "gone", last_seen_at: new Date().toISOString() } });
    renderTask();
    const messages = within(await screen.findByRole("region", { name: "Messages" }));
    expect(messages.getByText("Its session is gone, so there is nothing to send a message to.")).toBeInTheDocument();
    expect(messages.queryByRole("textbox")).toBeNull();
    expect(screen.getAllByText(/nothing reaches it/)).toHaveLength(1);
    expect(screen.queryByText(/· seen/)).toBeNull();
  });

  it("draws what the session last said as Markdown", async () => {
    current = task({ run: { ...run, last_line: "**Done.** Next:\n\n- read the report" } });
    renderTask();
    const said = await screen.findByTestId("last-said");
    expect(within(said).getByText("Done.").tagName).toBe("STRONG");
    expect(within(said).getByRole("listitem")).toHaveTextContent("read the report");
  });

  it("names the Driver that directs the task, and leads to its chat", async () => {
    renderTask();
    const head = await screen.findByRole("banner");
    expect(await within(head).findByRole("link", { name: "pilot driver" })).toHaveAttribute("href", "/relay?radio=s-drv&pane=chat");
    expect(within(head).getByText(/^Directed by/)).toBeInTheDocument();
  });

  it("says what the message field is for and in which time the log is, and draws a message's code", async () => {
    messages = [
      { id: 1, tag: "bhq-fu-1", text: "Run `npm test`\nthen stop.", from: "driver", state: "queued", route: null, offers: 0, created_at: "2026-11-12T00:40:00Z", claimed_at: null, accepted_at: null, sent_again: false },
    ];
    renderTask();
    expect(await screen.findByPlaceholderText("Message this task's session…")).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "Log, its times in UTC" })).toBeInTheDocument();
    expect(within(screen.getByTestId("message-bhq-fu-1")).getByText("npm test").tagName).toBe("CODE");
  });

  it("acts through the classic page's own controls and commands", async () => {
    renderTask();
    fireEvent.click(await screen.findByRole("button", { name: "Hold" }));
    await waitFor(() => expect(asked("native_task_hold")).toEqual([{ task: 10, on: true }]));
  });
});
