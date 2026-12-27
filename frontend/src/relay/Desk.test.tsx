import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type EventCallback } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import { useActivityStore } from "../stores/activity";
import { useDeskFilter } from "./Desk";
import RelayApp from "./RelayApp";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);
const handlers = new Map<string, ((payload: unknown) => void)[]>();
const fire = (event: string, payload: unknown) => handlers.get(event)?.forEach((h) => h(payload));

const session = (id: string, title: string) => ({
  id,
  title,
  archived: false,
  closed_at: null,
  created_at: id === "s-1" ? "2026-12-21T10:00:00Z" : "2026-12-20T10:00:00Z",
  last_message: lastLine,
  last_author: "hands",
});
const tray = (session_id: string, kind: string) => ({
  id: 1,
  session_id,
  choice_id: `c-${session_id}`,
  agent: "hands",
  kind,
  prompt: "p",
  options: kind === "approval" ? ["Approve", "Reject"] : ["Yes", "No"],
  status: "pending",
  asked_at: "2026-12-21T10:00:00Z",
});

let controllers: unknown[];
let trayFails = false;
let controllersFail = false;
let lastLine = "working on it";
let cards: unknown[];
let halts: unknown[];
let runtime: unknown[];
let drivers: unknown[];
let docs: unknown[];
const halt = (session_id: string, declared_by = "hands") => ({
  session_id,
  declared_by,
  reason: "done with this part",
  declared_at: "2026-12-21T10:00:00Z",
  wake_at: null,
  at_rest: false,
  driver: null as { session_id: string; held: boolean; cannot_be_woken: string | null } | null,
});

beforeEach(() => {
  useDeskFilter.getState().keep({ kind: "all" });
  handlers.clear();
  controllers = [{ session_id: "s-drv", slugs: ["driver"], last: [] }];
  trayFails = false;
  controllersFail = false;
  lastLine = "working on it";
  cards = [tray("s-1", "approval"), tray("s-drv", "choice")];
  halts = [];
  runtime = [];
  drivers = [];
  docs = [];
  useActivityStore.setState({ bySession: {}, busyBySession: {}, pauseDetailBySession: {} });
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    switch (command) {
      case "list_sessions":
        return [session("s-drv", "alpha driver"), session("s-1", "fix the parser #7"), session("s-2", "#7 tests")];
      case "list_controller_sessions":
        if (controllersFail) throw { kind: "DbError", message: "unreadable" };
        return controllers;
      case "get_session_project_info":
        return { project: "alpha", provenance: "explicit" };
      case "list_projects":
        return [{ name: "alpha" }];
      case "list_pending_tray":
        if (trayFails) throw { kind: "DbError", message: "unreadable" };
        return cards;
      case "list_session_halts":
        return halts;
      case "list_session_drivers":
        return drivers;
      case "list_task_drivers":
        return [{ project: "alpha", task: 30, driver: "s-drv" }];
      case "list_action_items":
        return { items: docs, next: null, open_count: docs.length, done_count: 0 };
      case "native_projects":
        return [{ project: "alpha" }];
      case "native_tasks":
        return a["project"] === "alpha"
          ? {
              project: { project: "alpha" },
              tasks: [
                { id: 30, number: 3, title: "#7 in the planner", status: "running", hold: false, archived_at: null, run: { sight: "working", asking: null, last_line: null } },
                { id: 40, number: 4, title: "an idea", status: "idea", hold: false, archived_at: null, run: null },
              ],
            }
          : null;
      case "get_session_runtime":
        return runtime;
      case "get_session_pause":
        return { session_id: a["sessionId"], paused_at: "2026-12-21T09:00:00Z", paused_by: "controller", controller_session: "s-drv", controller_slug: "driver" };
    }
    if (command.startsWith("list_")) return [];
    return null;
  });
  mockListen.mockReset();
  mockListen.mockImplementation(async (event: string, cb: EventCallback<unknown>) => {
    const list = handlers.get(event) ?? [];
    list.push((payload) => cb({ event, id: 0, payload } as Event<unknown>));
    handlers.set(event, list);
    return () => {};
  });
});

function renderDesk() {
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
    { initialEntries: ["/relay"] },
  );
  render(
    <Providers>
      <RouterProvider router={router} />
    </Providers>,
  );
  return router;
}

describe("the Desk", () => {
  it("folds a number's sessions and task into one item on the user's move", async () => {
    renderDesk();
    // The reads land one by one; the tile settles once the tray has.
    await waitFor(() =>
      expect(within(screen.getByRole("article", { name: "fix the parser #7" })).getByText("Your move")).toBeInTheDocument(),
    );
    const tile = screen.getByRole("article", { name: "fix the parser #7" });
    expect(within(tile).getByText("#7")).toBeInTheDocument();
    // What the card asks, its kind kept in the hover.
    expect(within(tile).getByText("p")).toHaveAttribute("title", "approval waiting: p");
    await waitFor(() => expect(within(tile).getByRole("button", { name: "Task 3" })).toBeInTheDocument());
    // Two sessions are told apart: numbered from the one opened first.
    expect(within(tile).queryByRole("button", { name: "Session" })).toBeNull();
    expect(within(tile).getByRole("button", { name: "Session 1" })).toHaveAttribute(
      "title",
      expect.stringMatching(/^#7 tests — .* \(opened .+\)$/),
    );
    expect(within(tile).getByRole("button", { name: "Session 2" })).toHaveAttribute(
      "title",
      expect.stringMatching(/^fix the parser #7 — /),
    );
    // A task is no session of a Driver's: whose it is, is said in words.
    expect(await within(tile).findByText("Its task is directed by alpha driver")).toBeInTheDocument();
    // The idea without a run is not on the Desk.
    expect(screen.queryByText("an idea")).toBeNull();
  });

  it("says what its Driver last wrote and the newest document for the user, which opens at the station", async () => {
    const doc = (id: number, slug: string, updated_at: string) => ({ id, session_id: "s-1", title: "t", slug, updated_at, done: false, first_line: "run this" });
    docs = [doc(9, "deploy-command", "2026-12-21T12:00:00Z"), doc(8, "older", "2026-12-21T11:00:00Z")];
    const told = (session_id: string, said: string | null, said_at: string | null) => ({ session_id, driver: "s-drv", said, said_at });
    drivers = [told("s-1", "**Fix** it first", "2026-12-21T09:00:00Z"), told("s-2", null, null)];
    renderDesk();
    const tile = within(await screen.findByRole("article", { name: "fix the parser #7" }));
    expect(await tile.findByTitle("Fix it first")).toHaveTextContent(/^Its Driver, .+ ago: Fix it first$/);
    // What the head cuts stands whole in its title.
    expect(tile.getByTitle("alpha")).toHaveTextContent(/^alpha$/);
    expect(tile.queryByText("older")).toBeNull();
    // The name and the count apart: only the name gives way, and stands whole in the title.
    expect(tile.getByText("and 1 more")).toBeInTheDocument();
    expect(tile.getByTitle(/^deploy-command: run this/)).toBeInTheDocument();
    fireEvent.click(tile.getByRole("button", { name: "Document for you: deploy-command and 1 more" }));
    const radio = within(screen.getByRole("complementary", { name: "Project Drivers" }));
    expect(await radio.findByRole("tab", { name: "Docs 2" })).toHaveAttribute("aria-selected", "true");
    const row = () => radio.getByRole("button", { name: /^deploy-command/ });
    expect(row()).toHaveAttribute("aria-expanded", "true");
    // Closed there, the same link opens it again.
    fireEvent.click(row());
    expect(row()).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(tile.getByRole("button", { name: "Document for you: deploy-command and 1 more" }));
    await waitFor(() => expect(row()).toHaveAttribute("aria-expanded", "true"));
  });

  it("keeps its filter while the user is elsewhere, and lets go of a project that left it", async () => {
    const router = renderDesk();
    const on = (name: string) => screen.findByRole("button", { name, pressed: true });
    await on("All");
    fireEvent.click(screen.getByRole("button", { name: "alpha" }));
    await act(() => router.navigate("/relay/day"));
    expect(screen.queryByRole("button", { name: "alpha", pressed: true })).toBeNull();
    await act(() => router.navigate("/relay"));
    await on("alpha");
    act(() => useDeskFilter.getState().keep({ kind: "project", project: "gone" }));
    await on("All");
    // For good: it does not come back by itself with the project's next item.
    expect(useDeskFilter.getState().kept).toEqual({ kind: "all" });
  });

  it("says on a paused session's tile who paused it and since when", async () => {
    cards = [];
    runtime = [{ session_id: "s-1", activity: "paused", pause_detail: "at_rest", slot0_busy: false, slot1_busy: false, busy_slots: [], slot0_health: null, slot1_health: null, attention: null }];
    renderDesk();
    // Its foot says it as well.
    await waitFor(() => expect(screen.getByRole("button", { name: "Session 2 · paused" })).toHaveAttribute("title", expect.stringMatching(/ — paused by the Driver “alpha driver” since /)));
  });

  it("opens a task's classic page by the task's id, which the route takes, not its number", async () => {
    const router = renderDesk();
    const tile = await screen.findByRole("article", { name: "fix the parser #7" });
    fireEvent.click(await within(tile).findByRole("button", { name: "Task 3" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/tasks/alpha/30"));
  });

  it("counts cards in the queue's own number and words, a Driver's included, and keeps the Driver off the Desk", async () => {
    renderDesk();
    expect(await screen.findByRole("heading", { name: "2 cards to answer" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Queue · 2 cards to answer" })).toBeInTheDocument();
    expect(screen.getByLabelText("2 cards to answer")).toHaveTextContent("2");
    expect(screen.queryByRole("article", { name: "alpha driver" })).toBeNull();
    // The sessions on the Desk and the Drivers beside them add up to every open one.
    expect(screen.getByText("2 sessions + 1 Driver · 1 task started or held")).toBeInTheDocument();
  });

  it("counts under a filter what the filter shows, out of all", async () => {
    cards = [];
    renderDesk();
    fireEvent.click(await screen.findByRole("button", { name: "alpha" }));
    expect(screen.getByText("Under this filter: 2 of 2 sessions · 1 of 1 task started or held")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Your move" }));
    expect(screen.getByText("Under this filter: 0 of 2 sessions · 0 of 1 task started or held")).toBeInTheDocument();
  });

  const driver = (over = {}) => ({ session_id: "s-drv", held: false, cannot_be_woken: null, ...over });

  it("leaves a halted session with no card to the Driver that directs it, out of the count", async () => {
    cards = [];
    halts = ["s-1", "s-2"].map((id) => ({ ...halt(id), driver: driver() }));
    renderDesk();
    expect(await screen.findByRole("heading", { name: "Nothing waits on you" })).toBeInTheDocument();
    expect(screen.getByTitle(/^fix the parser #7 — halted · its Driver's move — done with this part \(opened /)).toBeInTheDocument();
    expect(screen.queryByText(/your move$/)).toBeNull();
  });

  it("opens the session its tile tells of, where two of one item halted: the newer halt's", async () => {
    cards = [];
    halts = [halt("s-1"), { ...halt("s-2"), reason: "the tests are written", declared_at: "2026-12-21T11:00:00Z" }];
    const router = renderDesk();
    const tile = within(await screen.findByRole("article", { name: "#7 tests" }));
    expect(tile.getByText("the tests are written")).toBeInTheDocument();
    fireEvent.click(tile.getByRole("button", { name: "Open" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/sessions/s-2"));
  });

  it("says a session is held at rest, and hands it back when its Driver cannot be woken", async () => {
    cards = [];
    halts = ["s-1", "s-2"].map((id) => ({ ...halt(id, "controller:s-drv/hands"), driver: driver({ held: true }) }));
    renderDesk();
    expect(await screen.findByRole("heading", { name: "Nothing waits on you" })).toBeInTheDocument();
    expect(screen.getByTitle(/^fix the parser #7 — held at rest by its Driver — done with this part \(opened /)).toBeInTheDocument();
    cleanup();
    halts = [{ ...halt("s-1", "controller:s-drv/hands"), driver: driver({ held: true, cannot_be_woken: "no runtime" }) }];
    renderDesk();
    expect(await screen.findByRole("heading", { name: "1 halted" })).toBeInTheDocument();
    expect(
      screen.getByText("held at rest — its Driver cannot be woken: no runtime — done with this part"),
    ).toBeInTheDocument();
  });

  it("leaves a Driver at rest out of the count, and counts the halt it declared or a card", async () => {
    cards = [];
    halts = [{ ...halt("s-drv", "system"), at_rest: true }];
    renderDesk();
    expect(await screen.findByRole("heading", { name: "Nothing waits on you" })).toBeInTheDocument();
    cleanup();
    halts = [halt("s-drv", "driver")];
    renderDesk();
    expect(await screen.findByRole("heading", { name: "1 halted" })).toBeInTheDocument();
    cleanup();
    halts = [{ ...halt("s-drv", "system"), at_rest: true }];
    cards = [tray("s-drv", "choice")];
    renderDesk();
    expect(await screen.findByRole("heading", { name: "1 card to answer" })).toBeInTheDocument();
  });

  it("counts the same halt as the user's when no Driver directs the session, though its project has one", async () => {
    cards = [];
    halts = [halt("s-1")];
    renderDesk();
    expect(await screen.findByRole("heading", { name: "1 halted" })).toBeInTheDocument();
    // The tile says what the halt says; "Your move" is its mark.
    expect(screen.getByText("done with this part")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Queue · no open card" })).toBeInTheDocument();
  });

  it("puts a session back on the Desk when its controller leaves the roster", async () => {
    renderDesk();
    await screen.findByRole("heading", { name: "2 cards to answer" });
    await waitFor(() => expect(handlers.has("session:participant_changed")).toBe(true));
    controllers = [];
    act(() => fire("session:participant_changed", { session_id: "s-drv", agent: "driver" }));
    expect(await screen.findByRole("article", { name: "alpha driver" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { name: "2 cards to answer" })).toBeInTheDocument();
  });

  it("finds what has a document for the user under their move, where the headline counts it", async () => {
    const doc = (id: number, session_id: string, slug: string) => ({ id, session_id, title: "t", slug, updated_at: "2026-12-21T12:00:00Z", done: false, first_line: "run this" });
    cards = [];
    halts = [];
    docs = [doc(9, "s-2", "deploy-command"), doc(8, "s-drv", "a-draft"), doc(7, "s-drv", "an-older-one")];
    renderDesk();
    await screen.findByRole("heading", { name: "3 documents for you" });
    const mark = (tile: HTMLElement) => tile.querySelector(".rl-tmeta b")!.textContent;
    expect(screen.queryByRole("list", { name: "Documents of your Drivers" })).toBeNull();
    const move = mark((await screen.findByRole("button", { name: "Document for you: deploy-command" })).closest("article")!);
    expect(move).not.toMatch(/document|Your move/);
    fireEvent.click(screen.getByRole("button", { name: "Your move" }));
    // Its mark says why it is here; its Driver's own stand in a row below.
    const tiles = await screen.findAllByRole("article");
    expect(tiles).toHaveLength(1);
    expect(mark(tiles[0])).toBe("1 document");
    expect(within(tiles[0]).getByRole("button", { name: "Document for you: deploy-command" })).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "alpha driver · 2 documents for you a-draft" })).toHaveAttribute("href", "/relay?doc=8");
    expect(screen.queryByText(/documents written last/)).toBeNull();
  });

  it("puts no Driver's documents above a card or a halt, another Driver's or a work item's", async () => {
    controllers = [
      { session_id: "s-drv", slugs: ["driver"], last: [] },
      { session_id: "s-2", slugs: ["driver"], last: [] },
    ];
    cards = [tray("s-1", "approval"), tray("s-2", "choice")];
    docs = [{ id: 8, session_id: "s-drv", title: "t", slug: "a-draft", updated_at: "2026-12-21T12:00:00Z", done: false, first_line: "run this" }];
    renderDesk();
    await screen.findByRole("heading", { name: /^2 cards to answer/ });
    fireEvent.click(screen.getByRole("button", { name: "Your move" }));
    const asked = await screen.findByRole("list", { name: "Asked by your Drivers" });
    const tile = screen.getByRole("article");
    const documents = screen.getByRole("list", { name: "Documents of your Drivers" });
    expect(within(documents).getByRole("link", { name: "alpha driver · 1 document for you a-draft" })).toBeInTheDocument();
    expect(asked.compareDocumentPosition(tile) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(tile.compareDocumentPosition(documents) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("names Driver requests under All and Your move, where the headline counts them", async () => {
    cards = [tray("s-drv", "choice")];
    renderDesk();
    await screen.findByRole("heading", { name: "1 card to answer" });
    const all = within(screen.getByRole("list", { name: "Asked by your Drivers" }));
    expect(all.getByRole("link", { name: /^alpha driver · Question/ })).toHaveAttribute("href", "/relay?open=c-s-drv");
    fireEvent.click(screen.getByRole("button", { name: "alpha" }));
    expect(screen.queryByRole("list", { name: "Asked by your Drivers" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Your move" }));
    const asked = within(screen.getByRole("list", { name: "Asked by your Drivers" })).getByRole("link", { name: /^alpha driver · Question/ });
    expect(screen.queryByText("Nothing here under this filter.")).toBeNull();
    fireEvent.click(asked);
    const radio = within(screen.getByRole("complementary", { name: "Project Drivers" }));
    expect(await radio.findByRole("region", { name: /Question from/ })).toBeInTheDocument();
    cleanup();
    // Its halt, when no card stands; not a stop of its own ring.
    cards = [];
    halts = [halt("s-drv", "driver")];
    renderDesk();
    await screen.findByRole("heading", { name: "1 halted" });
    fireEvent.click(screen.getByRole("button", { name: "Your move" }));
    expect(screen.getByRole("link", { name: /^alpha driver · Halted/ })).toHaveAttribute("href", "/relay?radio=s-drv&pane=chat");
    cleanup();
    halts = [{ ...halt("s-drv", "system"), at_rest: true }];
    renderDesk();
    await screen.findByRole("heading", { name: "Nothing waits on you" });
    fireEvent.click(screen.getByRole("button", { name: "Your move" }));
    expect(screen.getByText("Nothing here under this filter.")).toBeInTheDocument();
  });

  it("says on each row that leads to it which card only the user may answer", async () => {
    const marked = { user_only_reason: "it spends money" };
    cards = [{ ...tray("s-1", "approval"), ...marked }, { ...tray("s-drv", "choice"), ...marked }];
    renderDesk();
    await screen.findByRole("heading", { name: "2 cards to answer" });
    const tile = () => screen.getByRole("article", { name: "fix the parser #7" });
    expect(within(tile()).getByTitle("approval waiting: p")).toHaveTextContent("only you · p");
    fireEvent.click(screen.getByRole("button", { name: "Your move" }));
    expect(screen.getByRole("link", { name: "alpha driver · Question · 2 options · only you p" })).toBeInTheDocument();
    cleanup();
    // A tile tells its first card; a marked one behind it is named too.
    cards = [tray("s-1", "approval"), { ...tray("s-1", "choice"), choice_id: "c-2", ...marked }];
    renderDesk();
    await screen.findByRole("heading", { name: "2 cards to answer" });
    expect(within(tile()).getByText("p")).toHaveTextContent(/^p$/);
    expect(within(tile()).getByText("Another of its cards:")).toHaveTextContent("Another of its cards: only you");
    cleanup();
    cards = [tray("s-1", "approval"), tray("s-drv", "choice")];
    renderDesk();
    await screen.findByRole("heading", { name: "2 cards to answer" });
    expect(screen.queryByText("only you")).toBeNull();
  });

  it("filters by the user's move, opens a member hosted inside Relay, and leads to the item's card", async () => {
    const router = renderDesk();
    await screen.findByRole("heading", { name: "2 cards to answer" });
    fireEvent.click(screen.getByRole("button", { name: "Your move" }));
    expect(screen.getAllByRole("article")).toHaveLength(1);
    // In place: the card opens in the radio, at the station it stands under.
    fireEvent.click(screen.getByRole("button", { name: "Answer" }));
    const radio = within(screen.getByRole("complementary", { name: "Project Drivers" }));
    expect(await radio.findByRole("region", { name: /Approval from/ })).toHaveFocus();
    expect(radio.getByRole("tab", { name: "Cards 2" })).toHaveAttribute("aria-selected", "true");
    expect(router.state.location.pathname).toBe("/relay");
    fireEvent.click((await screen.findAllByRole("button", { name: /^Session/ }))[0]);
    await waitFor(() => expect(router.state.location.pathname).toMatch(/^\/relay\/sessions\//));
  });

  it("says nothing is blocked only after the reads behind the count answer", async () => {
    trayFails = true;
    renderDesk();
    expect(screen.getByRole("heading", { name: "Reading what waits on you…" })).toBeInTheDocument();
    // Providers retries a failed read once (about a second) before it fails.
    expect(
      await screen.findByRole("heading", { name: "Could not read what waits on you" }, { timeout: 4000 }),
    ).toBeInTheDocument();
    // The radio says it too; this is the Desk's own.
    expect(within(screen.getByRole("main")).getByRole("alert")).toHaveTextContent("No answer from the tray");
    expect(screen.queryByRole("heading", { name: "Nothing waits on you" })).toBeNull();
    expect(screen.queryAllByRole("article")).toHaveLength(0);
  });

  it("draws no tiles or counts from a failed Driver read", async () => {
    controllersFail = true;
    renderDesk();
    expect(screen.getByText("Reading the desk…")).toBeInTheDocument();
    expect(
      await screen.findByText(/The desk is not shown while a read it needs has no answer/, {}, { timeout: 4000 }),
    ).toBeInTheDocument();
    expect(within(screen.getByRole("main")).getByRole("alert")).toHaveTextContent("the Driver sessions");
    // Without the read the Driver would have sat on the Desk as an item.
    expect(screen.queryByRole("article", { name: "alpha driver" })).toBeNull();
    expect(screen.queryAllByRole("article")).toHaveLength(0);
    expect(screen.queryByText(/Driver sessions?$/)).toBeNull();
    expect(screen.queryByText(/0 Driver session/)).toBeNull();
  });

  it("re-reads the sessions' latest lines as messages arrive", async () => {
    renderDesk();
    await screen.findByRole("heading", { name: "2 cards to answer" });
    expect(screen.getByTitle(/^#7 tests — working on it \(opened /)).toBeInTheDocument();
    await waitFor(() => expect(handlers.has("agent:messages:batch")).toBe(true));
    lastLine = "suite is green";
    act(() => fire("agent:messages:batch", [{ session_id: "s-2" }]));
    expect(await screen.findByTitle(/^#7 tests — suite is green \(opened /)).toBeInTheDocument();
  });
});
