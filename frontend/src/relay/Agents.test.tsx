import { cleanup, act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import RelayApp from "./RelayApp";
import { useActivityStore } from "../stores/activity";
import { forgetLists } from "./useKeptScroll";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
const session = (id: string, title: string) => ({
  id,
  title,
  archived: false,
  closed_at: null,
  created_at: "2026-12-21T10:00:00Z",
  last_message: null,
  last_author: null,
});
const live = (session_id: string, activity: string, pause_detail: string | null = null) => ({
  session_id,
  activity,
  slot0_busy: activity === "busy",
  slot1_busy: false,
  busy_slots: [],
  pause_detail,
  slot0_health: null,
  slot1_health: null,
  attention: null,
});

let runtimeFails = false;
let busyDone = false;
let cards: unknown[];
let haltDriver: unknown = null;
let haltWakes: string | null = null;
/** The project's Driver, as the registry names it. Another session can hold control too. */
let registered = "s-drv";
let haltReason: string;
let openDocs = 0;
let moreTasks: unknown[] = [];
/** The Driver's runtime and its newest own row. */
let driverRun: object;
let driverLast: object;

beforeEach(() => {
  forgetLists();
  driverRun = live("s-drv", "idle");
  driverLast = { id: 5, session_id: "s-drv", author: "driver", kind: "text", content: "Installed and checked.", created_at: "2026-12-21T10:00:00Z" };
  openDocs = 0;
  moreTasks = [];
  cards = [];
  haltDriver = null;
  haltWakes = null;
  registered = "s-drv";
  haltReason = "pick one";
  runtimeFails = false;
  busyDone = false;
  useActivityStore.setState({ bySession: {}, busyBySession: {}, pauseDetailBySession: {} });
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    switch (command) {
      case "list_sessions":
        return [
          session("s-drv", "alpha driver"),
          session("s-busy", "fix the parser"),
          session("s-halt", "review the cache"),
          session("s-rest", "a paused one"),
          session("s-off", "a dormant one"),
        ];
      case "get_session_runtime":
        if (runtimeFails) throw { kind: "DbError", message: "unreadable" };
        return [driverRun, live("s-busy", busyDone ? "idle" : "busy"), live("s-halt", "idle"), live("s-rest", "paused", "at_rest")];
      case "list_session_halts":
        return [{ session_id: "s-halt", declared_by: "hands", reason: haltReason, declared_at: "2026-12-21T10:00:00Z", wake_at: haltWakes, driver: haltDriver }];
      case "list_pending_tray":
        return cards;
      case "get_session_project_info":
        return { project: "alpha", provenance: "explicit" };
      case "list_controller_sessions":
        return [
          {
            session_id: "s-drv",
            slugs: ["driver"],
            last: [driverLast],
          },
        ];
      case "get_session_pause":
        return { paused_by: "user", controller_session: null, paused_at: "2026-12-21T09:00:00Z" };
      case "list_projects":
        return [{ name: "alpha", display_name: "alpha", working_repo_path: "/repo/alpha", registered: true, driver_session_id: registered, driver_worked: true }];
      case "list_roles":
        return [{ id: 1, slug: "hands", display_name: "HANDS", capabilities: ["edit_files"], default_model_id: null }];
      case "get_app_setting":
        return a["key"] === "worktree_default" ? "0" : null;
      case "create_session":
        return session(a["id"] as string, a["title"] as string);
      case "list_task_drivers":
        return [{ project: "alpha", task: 31, driver: "s-drv" }];
      case "native_projects":
        return [{ project: "alpha" }];
      case "native_tasks":
        return a["project"] === "alpha"
          ? {
              project: { project: "alpha" },
              tasks: [
                { id: 31, number: 3, title: "the planner task", status: "running", hold: true, archived_at: null, run: { session: "x", sight: "working", refused: [] } },
                { id: 33, number: 5, title: "a finished one", status: "done", hold: false, archived_at: null, run: null },
                { id: 34, number: 6, title: "a finished, held one", status: "done", hold: true, archived_at: null, run: { session: "y", sight: "working", refused: [] } },
                { id: 32, number: 4, title: "an archived one", status: "done", hold: false, archived_at: "2026-12-20T10:00:00Z", run: null },
                ...moreTasks,
              ],
            }
          : null;
    }
    if (command === "list_action_items") return { items: [], next: null, open_count: openDocs, done_count: 0 };
    if (command.startsWith("list_")) return [];
    return null;
  });
  vi.mocked(listen).mockReset();
  vi.mocked(listen).mockImplementation(async () => () => {});
});

function renderAgents() {
  const router = createMemoryRouter(
    [
      {
        path: "relay/*",
        element: (
          <RelayApp
            classicPages={[
              { path: "sessions/:id", element: <p>a hosted session</p> },
              { path: "projects/:project/tasks/:task", element: <p>a hosted task</p> },
            ]}
          />
        ),
      },
    ],
    { initialEntries: ["/relay/projects/alpha/agents"] },
  );
  render(
    <Providers>
      <RouterProvider router={router} />
    </Providers>,
  );
  return router;
}

const main = () => within(screen.getByRole("main"));

describe("Agents", () => {
  const driver = { session_id: "s-drv", held: false, cannot_be_woken: null };

  it("puts a halted session under its Driver's move while a Driver directs it", async () => {
    haltDriver = driver;
    renderAgents();
    const held = within(await main().findByRole("region", { name: "Its Driver's move" }));
    expect(held.getByText("review the cache")).toBeInTheDocument();
    // Whose move it is stands in the heading alone; its halt's own words come last.
    expect(held.getByText(/^halted \d+[mhd] ago — pick one$/)).toBeInTheDocument();
    expect(main().queryByRole("region", { name: "Your move" })).toBeNull();
  });

  it("says of a halt that wakes by itself since when it stands and why", async () => {
    haltWakes = new Date(Date.now() + 3_600_000).toISOString();
    renderAgents();
    const row = (await main().findByText("review the cache")).closest<HTMLElement>("a, li")!;
    expect(main().getByRole("heading", { name: /^Halted, wakes by itself/ })).toBeInTheDocument();
    expect(row).toHaveTextContent(/at \d\d:\d\d, halted \d+\w ago — pick one/);
  });

  it("says that a working Driver's halt words are from before the turn that runs", async () => {
    registered = "s-other";
    driverRun = { ...live("s-drv", "busy"), busy_slots: [0], busy_turns: [{ slot: 0, started_at: "2026-12-21T10:40:00Z" }] };
    driverLast = {
      id: 5, session_id: "s-drv", author: "driver", kind: "tool_use", created_at: "2026-12-21T10:00:00Z",
      content: JSON.stringify({ input: { reason: "The install is asked for." }, name: "mcp__bot-hq-signaling__halt", tool_use_id: "t5" }),
    };
    renderAgents();
    const working = within(await main().findByRole("region", { name: "Working" }));
    expect((await working.findByText(/ago/)).parentElement).toHaveTextContent(/ago · before this turn: The install is asked for\.$/);
  });

  it("shortens a commit's hash in a session's row, and has it whole on hover", async () => {
    const hash = "0123456789abcdef0123456789abcdef01234567";
    haltReason = `READY at ${hash}.`;
    registered = "s-other";
    // Longer than a commit's: another number, left as it is.
    const sum = `${hash}${hash.slice(0, 24)}`;
    driverLast = { ...driverLast, content: `Installed ${hash}, image ${sum}.` };
    renderAgents();
    const note = async (title: string) => (await main().findByText(title)).closest("li")!.querySelector(".rl-anote")!;
    expect(await note("review the cache")).toHaveTextContent(/ago — READY at 01234567\.$/);
    expect(await note("review the cache")).toHaveAttribute("title", expect.stringContaining(`READY at ${hash}.`));
    expect(await note("alpha driver")).toHaveTextContent(`Installed 01234567, image ${sum}.`);
    expect(await note("alpha driver")).toHaveAttribute("title", expect.stringContaining(`Installed ${hash}, image ${sum}.`));
  });

  it("keeps a halted session with an open card under the user's move", async () => {
    haltDriver = driver;
    cards = [
      { id: 1, session_id: "s-halt", choice_id: "c", agent: "hands", kind: "choice", prompt: "p", options: ["A"], status: "pending", asked_at: "2026-12-21T10:00:00Z" },
    ];
    renderAgents();
    const mine = within(await main().findByRole("region", { name: "Your move" }));
    expect(mine.getByText("1 question · halted")).toBeInTheDocument();
    expect(await main().findByRole("link", { name: /^Queue ?1$/ })).toBeInTheDocument();
  });

  it("says on a session's row how many of its cards are the user's alone", async () => {
    const card = (id: number, session_id: string, over: object = {}) => ({
      id, session_id, choice_id: `c-${id}`, agent: "hands", kind: "choice", prompt: "p", options: ["A"], status: "pending", asked_at: "2026-12-21T10:00:00Z", ...over,
    });
    const marked = { user_only_reason: "it spends money" };
    cards = [card(1, "s-halt", marked), card(2, "s-busy", marked), card(3, "s-busy"), card(4, "s-rest")];
    renderAgents();
    const mine = within(await main().findByRole("region", { name: "Your move" }));
    // The row's words start with the mark; what the row waits on follows it.
    const note = (title: string) => mine.getByText(title).closest("li")?.querySelector(".rl-anote");
    expect(note("review the cache")).toHaveTextContent(/^only you · 1 question · halted/);
    expect(note("review the cache")).toHaveAttribute("title", expect.stringMatching(/^only you · 1 question/));
    expect(note("fix the parser")).toHaveTextContent(/^1 only you · 2 questions/);
    // A card anyone may answer is not marked.
    expect(note("a paused one")).toHaveTextContent(/^1 question/);
  });

  it("lists every open session of the project under its state, its own Driver left out and another one marked", async () => {
    registered = "s-other";
    renderAgents();
    const group = async (name: string) => within(await main().findByRole("region", { name }));
    expect((await group("Your move")).getByText("review the cache")).toBeInTheDocument();
    expect((await group("Your move")).getByText(/^halted \d+[mhd] ago — pick one$/)).toBeInTheDocument();
    expect((await group("Working")).getByText("fix the parser")).toBeInTheDocument();
    expect((await group("Paused")).getByText("a paused one")).toBeInTheDocument();
    expect(await (await group("Paused")).findByText(/^by you since /)).toBeInTheDocument();
    expect((await group("Not running")).getByText("a dormant one")).toBeInTheDocument();
    const idle = await group("At rest");
    expect(idle.getByText("alpha driver")).toBeInTheDocument();
    expect(idle.getByText("Driver")).toBeInTheDocument();
    // At rest: when it last spoke, and its line.
    expect(idle.getByRole("link").querySelector(".rl-anote")).toHaveTextContent(/ago · Installed and checked\.$/);
    cleanup();
    registered = "s-drv";
    renderAgents();
    await main().findByText("fix the parser");
    await waitFor(() => expect(main().queryByText("alpha driver")).toBeNull());
  });

  it("opens a session's classic page, hosted", async () => {
    const router = renderAgents();
    const link = await main().findByRole("link", { name: /fix the parser/ });
    expect(link).toHaveAttribute("href", "/relay/sessions/s-busy");
    link.click();
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/sessions/s-busy"));
  });

  it("lists the planner's tasks by status with their run, archived ones left out", async () => {
    renderAgents();
    const tasks = within(await main().findByRole("region", { name: "Tasks of alpha" }));
    const link = tasks.getByRole("link", { name: /the planner task/ });
    expect(link).toHaveAttribute("href", "/relay/tasks/alpha/31");
    expect(within(link).getByText("Held")).toBeInTheDocument();
    expect(await within(link).findByText(/^Working · directed by alpha driver$/)).toBeInTheDocument();
    expect(tasks.queryByText("an archived one")).not.toBeInTheDocument();
  });

  it("keeps the rows of one issue and of one pull request together, and the two of one number apart", async () => {
    const titles = ["PR 7 the first part", "sort the shelf", "#7 the report", "pull request #7 its tests", "fix #7 again"];
    moreTasks = titles.map((title, i) => ({ id: 50 + i, number: 20 + i, title, status: "running", hold: false, archived_at: null, run: null }));
    renderAgents();
    const tasks = within(await main().findByRole("region", { name: "Tasks of alpha" }));
    const rows = tasks.getAllByRole("link").filter((row) => /^Task 2\d/.test(row.textContent!));
    expect(rows.map((row) => row.querySelector(".rl-atitle")!.textContent)).toEqual([
      "PR 7 PR 7 the first part",
      "PR 7 pull request #7 its tests",
      " sort the shelf",
      "#7 #7 the report",
      "#7 fix #7 again",
    ]);
    // Each is still a row of its own, with its own way.
    expect(new Set(rows.map((row) => row.getAttribute("href"))).size).toBe(5);
  });

  it("shows finished tasks as a count, their rows once opened", async () => {
    renderAgents();
    const done = within(await main().findByRole("region", { name: "Done in alpha" }));
    const head = done.getByRole("button", { name: "Done 2 tasks · 1 still working · 1 held" });
    expect(done.queryByRole("link")).toBeNull();
    fireEvent.click(head);
    expect(done.getByRole("link", { name: /a finished one/ })).toHaveAttribute("href", "/relay/tasks/alpha/33");
  });

  it("counts a finished task whose run waits for the user, and folds it away in no count", async () => {
    const run = { session: "z", sight: "waiting", refused: [], waiting_for: "a permission" };
    moreTasks = [{ id: 35, number: 7, title: "a finished one that asks", status: "done", hold: false, archived_at: null, run }];
    renderAgents();
    const tasks = within(await main().findByRole("region", { name: "Tasks of alpha" }));
    expect(tasks.getByRole("heading", { name: "Done, waits for you 1" })).toBeInTheDocument();
    expect(tasks.getByRole("link", { name: /a finished one that asks/ })).toHaveAttribute("href", "/relay/tasks/alpha/35");
    expect(tasks.getByRole("button", { name: "Done 2 tasks · 1 still working · 1 held" })).toBeInTheDocument();
  });

  it("draws no state from a runtime read that failed", async () => {
    runtimeFails = true;
    renderAgents();
    // Providers retries a failed read once (about a second) before it fails.
    expect(await main().findByRole("alert", {}, { timeout: 4000 })).toHaveTextContent("Could not read the runtimes");
    expect(main().queryByText("a dormant one")).not.toBeInTheDocument();
  });

  it("opens the classic New session dialog from \"+ Session\" over the page, which stays when it is cancelled", async () => {
    const router = renderAgents();
    fireEvent.click(await main().findByRole("button", { name: "+ Session" }));
    const dialog = within(await screen.findByRole("dialog", { name: "New session" }));
    expect(router.state.location.pathname).toBe("/relay/projects/alpha/agents");
    // The dialog alone: no second list of the sessions under it.
    expect(screen.queryByRole("button", { name: "+ New session" })).toBeNull();
    // Its keys are its own: a page-wide key leads nowhere while it is open.
    fireEvent.keyDown(dialog.getByRole("button", { name: "Cancel" }), { key: "h" });
    expect(router.state.location.pathname).toBe("/relay/projects/alpha/agents");
    fireEvent.click(dialog.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(router.state.location.pathname).toBe("/relay/projects/alpha/agents");
  });

  it("starts a new session with the project that is open, and calls the role's default by one name", async () => {
    renderAgents();
    await main().findByText("fix the parser");
    fireEvent.click(main().getByRole("button", { name: "+ Session" }));
    const dialog = within(await screen.findByRole("dialog", { name: "New session" }));
    const project = dialog.getByRole("combobox", { name: /^Project/ });
    await waitFor(() => expect(project).toHaveValue("alpha"));
    const unset = (name: string) => dialog.getByRole<HTMLSelectElement>("combobox", { name }).options[0].text;
    expect([unset("Participant 1 model"), unset("Participant 1 effort")]).toEqual(["Role default", "Role default"]);
    expect(dialog.getByText(/this session only — Role default uses the role's configured effort/)).toBeInTheDocument();
    await dialog.findByRole("option", { name: "HANDS" });
    fireEvent.change(dialog.getByRole("combobox", { name: "Participant 1 role" }), { target: { value: "1" } });
    expect(unset("Participant 1 effort")).toBe("Role default (medium)");
    // The user's to change, to none as well.
    fireEvent.change(project, { target: { value: "" } });
    expect(project).toHaveValue("");
  });

  it("opens the page of a session it created", async () => {
    const router = renderAgents();
    fireEvent.click(await main().findByRole("button", { name: "+ Session" }));
    const dialog = within(await screen.findByRole("dialog", { name: "New session" }));
    fireEvent.change(dialog.getByRole("textbox", { name: "Title" }), { target: { value: "a new one" } });
    await dialog.findByRole("option", { name: "HANDS" });
    fireEvent.change(dialog.getByRole("combobox", { name: "Participant 1 role" }), { target: { value: "1" } });
    // The user's own default for a worktree, though the dialog opened before it was read.
    fireEvent.change(dialog.getByRole("combobox", { name: /^Project/ }), { target: { value: "alpha" } });
    expect(dialog.getByRole("checkbox", { name: /Isolated git worktree/ })).not.toBeChecked();
    fireEvent.click(dialog.getByRole("button", { name: "Create session" }));
    await waitFor(() => expect(router.state.location.pathname).toMatch(/^\/relay\/sessions\/s-/));
    const made = mockInvoke.mock.calls.find(([c]) => c === "create_session")?.[1] as { id: string; title: string };
    expect(made.title).toBe("a new one");
    expect(router.state.location.pathname).toBe(`/relay/sessions/${made.id}`);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("takes the state from the runtime snapshot, re-read on a live event, never from an older store entry", async () => {
    renderAgents();
    const group = async (name: string) => within(await main().findByRole("region", { name }));
    expect((await group("Working")).getByText("fix the parser")).toBeInTheDocument();
    // An event (here, one that says something stale) makes Agents re-read; the
    // fresh snapshot says the turn ended, and that is what is shown.
    busyDone = true;
    act(() => useActivityStore.getState().setActivity("s-busy", "busy"));
    await waitFor(() => expect(main().queryByRole("region", { name: "Working" })).not.toBeInTheDocument());
    expect((await group("At rest")).getByText("fix the parser")).toBeInTheDocument();
  });
});
