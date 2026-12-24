import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider, useLocation } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import RelayApp from "./RelayApp";
import { useActivityStore } from "../stores/activity";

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

beforeEach(() => {
  cards = [];
  haltDriver = null;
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
        return [live("s-drv", "idle"), live("s-busy", busyDone ? "idle" : "busy"), live("s-halt", "idle"), live("s-rest", "paused", "at_rest")];
      case "list_session_halts":
        return [{ session_id: "s-halt", declared_by: "hands", reason: "pick one", declared_at: "2026-12-21T10:00:00Z", wake_at: null, driver: haltDriver }];
      case "list_pending_tray":
        return cards;
      case "get_session_project_info":
        return { project: "alpha", provenance: "explicit" };
      case "list_controller_sessions":
        return [{ session_id: "s-drv", slugs: ["driver"] }];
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
              ],
            }
          : null;
    }
    if (command.startsWith("list_")) return [];
    return null;
  });
  vi.mocked(listen).mockReset();
  vi.mocked(listen).mockImplementation(async () => () => {});
});

function HostedHome() {
  return <p>the hosted dashboard {useLocation().search}</p>;
}

function renderAgents() {
  const router = createMemoryRouter(
    [
      {
        path: "relay/*",
        element: (
          <RelayApp
            classicPages={[
              { index: true, element: <HostedHome /> },
              { path: "sessions/:id", element: <p>a hosted session</p> },
              { path: "projects/:project/tasks/:task", element: <p>a hosted task</p> },
            ]}
          />
        ),
      },
    ],
    { initialEntries: ["/relay/agents"] },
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
    expect(held.getByText("halted · its Driver's move")).toBeInTheDocument();
    expect(await main().findByText("Nothing waits on you")).toBeInTheDocument();
    expect(main().queryByRole("region", { name: "Your move" })).toBeNull();
  });

  it("keeps a halted session with an open card under the user's move", async () => {
    haltDriver = driver;
    cards = [
      { id: 1, session_id: "s-halt", choice_id: "c", agent: "hands", kind: "choice", prompt: "p", options: ["A"], status: "pending", asked_at: "2026-12-21T10:00:00Z" },
    ];
    renderAgents();
    const mine = within(await main().findByRole("region", { name: "Your move" }));
    expect(mine.getByText("1 question · halted")).toBeInTheDocument();
    // The Desk's and the Queue's words.
    expect(await main().findByText("1 card to answer")).toBeInTheDocument();
  });

  it("lists every open session under its state, the Driver marked", async () => {
    renderAgents();
    const group = async (name: string) => within(await main().findByRole("region", { name }));
    expect((await group("Your move")).getByText("review the cache")).toBeInTheDocument();
    expect((await group("Your move")).getByText("halted — your move")).toBeInTheDocument();
    expect((await group("Busy")).getByText("fix the parser")).toBeInTheDocument();
    expect((await group("Paused")).getByText("at rest")).toBeInTheDocument();
    expect((await group("Dormant")).getByText("a dormant one")).toBeInTheDocument();
    const idle = await group("Idle");
    expect(idle.getByText("alpha driver")).toBeInTheDocument();
    expect(idle.getByText("Driver")).toBeInTheDocument();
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
    expect(within(link).getByText(/^Working/)).toBeInTheDocument();
    expect(tasks.queryByText("an archived one")).not.toBeInTheDocument();
  });

  it("shows finished tasks as a count, their rows once opened", async () => {
    renderAgents();
    const done = within(await main().findByRole("region", { name: "Done in alpha" }));
    const head = done.getByRole("button", { name: "Done 2 tasks · 1 still working · 1 held" });
    expect(done.queryByRole("link")).toBeNull();
    fireEvent.click(head);
    expect(done.getByRole("link", { name: /a finished one/ })).toHaveAttribute("href", "/relay/tasks/alpha/33");
  });

  it("draws no state from a runtime read that failed", async () => {
    runtimeFails = true;
    renderAgents();
    // Providers retries a failed read once (about a second) before it fails.
    expect(await main().findByRole("alert", {}, { timeout: 4000 })).toHaveTextContent("Could not read the runtimes");
    expect(main().queryByText("a dormant one")).not.toBeInTheDocument();
  });

  it("opens the classic new-session dialog from \"+ Session\", on the hosted dashboard", async () => {
    const router = renderAgents();
    screen.getByRole("button", { name: "+ Session" }).click();
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/classic"));
    expect(router.state.location.search).toBe("?new=1");
    expect(await screen.findByText("the hosted dashboard ?new=1")).toBeInTheDocument();
  });

  it("takes the state from the runtime snapshot, re-read on a live event, never from an older store entry", async () => {
    renderAgents();
    const group = async (name: string) => within(await main().findByRole("region", { name }));
    expect((await group("Busy")).getByText("fix the parser")).toBeInTheDocument();
    // An event (here, one that says something stale) makes Agents re-read; the
    // fresh snapshot says the turn ended, and that is what is shown.
    busyDone = true;
    act(() => useActivityStore.getState().setActivity("s-busy", "busy"));
    await waitFor(() => expect(main().queryByRole("region", { name: "Busy" })).not.toBeInTheDocument());
    expect((await group("Idle")).getByText("fix the parser")).toBeInTheDocument();
  });
});
