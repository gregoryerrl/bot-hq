import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type EventCallback } from "@tauri-apps/api/event";
import RelayApp from "./RelayApp";
import { useTicker } from "./tickerFeed";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));

const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);
const handlers = new Map<string, (payload: unknown) => void>();

const tray = (session_id: string, kind: string) => ({
  id: 1,
  session_id,
  choice_id: `c-${session_id}-${kind}`,
  agent: "hands",
  kind,
  prompt: "p",
  options: kind === "approval" ? ["Approve", "Reject"] : ["Yes", "No"],
  status: "pending",
  picked_option: null,
  asked_at: "2026-12-21T10:00:00Z",
});

let pending: unknown[] = [];
let halts: unknown[] = [];
let openSessions: unknown[] = [];
let queryClient: QueryClient;

beforeEach(() => {
  useTicker.getState().reset();
  handlers.clear();
  pending = [];
  halts = [];
  openSessions = [{ id: "s-one", title: "fix the parser" }];
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string) => {
    if (command === "list_pending_tray") return pending;
    if (command === "list_session_halts") return halts;
    if (command === "list_sessions") return openSessions;
    if (command === "list_action_items") return { items: [], next: null, open_count: 0, done_count: 0 };
    if (command.startsWith("list_")) return [];
    return null;
  });
  mockListen.mockReset();
  mockListen.mockImplementation(async (event: string, cb: EventCallback<unknown>) => {
    handlers.set(event, (payload) => cb({ event, id: 0, payload } as Event<unknown>));
    return () => {};
  });
});

function renderRelay(path = "/relay") {
  const router = createMemoryRouter(
    [
      {
        path: "relay/*",
        element: (
          <RelayApp
            classicPages={[
              { index: true, element: <p>classic sessions page</p> },
              { path: "settings", element: <p>classic settings page</p> },
              { path: "projects", element: <p>classic planner page</p> },
              { path: "cl", element: <p>classic library page</p> },
              { path: "plugins", element: <p>classic plugins page</p> },
            ]}
          />
        ),
      },
      { path: "/", element: <p>classic home</p> },
    ],
    { initialEntries: [path] },
  );
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  queryClient = qc;
  render(
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return router;
}

describe("the headline", () => {
  it("counts from the tray and the halts, each by what it takes", async () => {
    openSessions = ["s-a", "s-b", "s-c", "s-d"].map((id) => ({ id, title: `session ${id}` }));
    const future = new Date(Date.now() + 3_600_000).toISOString();
    pending = [tray("s-a", "approval"), tray("s-a", "choice"), tray("s-b", "choice")];
    halts = [
      { session_id: "s-c", declared_by: "hands", reason: "your move", declared_at: "2026-12-21T10:00:00Z", wake_at: null },
      // A temporary halt still ahead of its wake waits on something else.
      { session_id: "s-d", declared_by: "hands", reason: "CI", declared_at: "2026-12-21T10:00:00Z", wake_at: future },
    ];
    renderRelay();
    // The file's first drawing, slow on a busy machine: it has the test's time.
    const headline = { name: "3 cards to answer · 1 halted" };
    expect(await screen.findByRole("heading", headline, { timeout: 4_000 })).toBeInTheDocument();
  });
});

describe("the frame", () => {
  it("names the latest event, with the session's title, since Relay opened", async () => {
    renderRelay();
    expect(await screen.findByText("Nothing has happened since Relay opened")).toBeInTheDocument();
    await waitFor(() => expect(handlers.has("session:closed")).toBe(true));
    await screen.findByRole("heading", { name: "Nothing waits on you" });
    // As in the app: the session leaves the open list, and the list refreshes.
    openSessions = [];
    act(() => handlers.get("session:closed")!({ session_id: "s-one" }));
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_sessions"] }));
    await waitFor(() => expect(mockInvoke.mock.calls.filter(([c]) => c === "list_sessions").length).toBeGreaterThan(1));
    expect(await screen.findByText("session closed · fix the parser")).toBeInTheDocument();
    // Plain words only: no event name, no running count.
    expect(screen.getByLabelText("Latest event").textContent).toMatch(/^\d\d:\d\dsession closed · fix the parser$/);
  });

  it("names the planner task that changed, by the boards read after the event", async () => {
    let status = "agreed";
    const plain = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (command, args) => {
      if (command === "native_projects") return [{ project: "sample" }];
      if (command === "native_tasks")
        return { project: { project: "sample" }, tasks: [{ id: 31, number: 7, title: "write the export", status, hold: false, archived_at: null, run: null, start_request: null }] };
      return plain(command, args);
    });
    renderRelay();
    await waitFor(() => expect(handlers.has("native:changed")).toBe(true));
    await waitFor(() => expect(mockInvoke.mock.calls.some(([c]) => c === "native_tasks")).toBe(true));
    await screen.findByRole("heading", { name: "Nothing waits on you" });
    const reread = () => act(() => queryClient.invalidateQueries({ queryKey: ["native_tasks"] }));
    act(() => handlers.get("native:changed")!({ project: "sample" }));
    await reread();
    expect(screen.getByText("something in the planner changed · sample")).toBeInTheDocument();
    status = "done";
    act(() => handlers.get("native:changed")!({ project: "sample" }));
    await reread();
    expect(await screen.findByText("planner task 7 changed · write the export")).toBeInTheDocument();
  });

  it("gives a project's changed task to that project's event alone, whichever board is read first", async () => {
    const status: Record<string, string> = { alpha: "agreed", beta: "agreed" };
    const task: Record<string, object> = { alpha: { id: 31, number: 7, title: "write the export" }, beta: { id: 32, number: 4, title: "trim the log" } };
    const plain = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (command, args) => {
      if (command === "native_projects") return [{ project: "alpha" }, { project: "beta" }];
      const project = (args as { project: string } | undefined)?.project ?? "";
      if (command === "native_tasks")
        return { project: { project }, tasks: [{ ...task[project], status: status[project], hold: false, archived_at: null, run: null, start_request: null }] };
      return plain(command, args);
    });
    renderRelay();
    await waitFor(() => expect(handlers.has("native:changed")).toBe(true));
    await waitFor(() => expect(mockInvoke.mock.calls.filter(([c]) => c === "native_tasks").length).toBeGreaterThan(1));
    await screen.findByRole("heading", { name: "Nothing waits on you" });
    const reread = (project: string) => act(() => queryClient.invalidateQueries({ queryKey: ["native_tasks", { project }] }));
    const line = () => screen.getByLabelText("Latest event").textContent?.replace(/^\d\d:\d\d/, "");
    status["alpha"] = status["beta"] = "done";
    act(() => handlers.get("native:changed")!({ project: "alpha" }));
    act(() => handlers.get("native:changed")!({ project: "beta" }));
    await reread("alpha");
    expect(line()).toBe("something in the planner changed · beta");
    await reread("beta");
    expect(line()).toBe("planner task 4 changed · trim the log");
    const said = useTicker.getState().events.map((e) => [e.project, e.task]);
    expect(said).toEqual([["alpha", "write the export"], ["beta", "trim the log"]]);
  });

  it("leads back from a session to the page it was opened from, and marks Settings", async () => {
    const router = renderRelay("/relay/agents");
    await screen.findByRole("navigation", { name: "Relay pages" });
    await act(() => router.navigate("/relay/tasks/sample/3"));
    fireEvent.click(await screen.findByRole("link", { name: "Back to Agents" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/agents"));
    const settings = screen.getByRole("button", { name: "Settings" });
    expect(settings).not.toHaveAttribute("aria-current");
    fireEvent.click(settings);
    await waitFor(() => expect(settings).toHaveAttribute("aria-current", "page"));
    // Settings is not a page to come back to.
    await act(() => router.navigate("/relay/tasks/sample/3"));
    expect(await screen.findByRole("link", { name: "Back to Agents" })).toBeInTheDocument();
  });

  it("does not call a withdrawn or superseded card answered", async () => {
    renderRelay();
    await waitFor(() => expect(handlers.has("session:choice_resolved")).toBe(true));
    // The event carries no session and no outcome a withdrawal could be told by.
    act(() => handlers.get("session:choice_resolved")!({ choice_id: "c-1", picked: "" }));
    expect(await screen.findByText("a card left the queue")).toBeInTheDocument();
    expect(screen.queryByText(/answered/)).toBeNull();
  });

  it("names whose card left, when the window had it", async () => {
    pending = [{ ...tray("s-one", "choice"), choice_id: "c-9" }];
    renderRelay();
    await screen.findByRole("heading", { name: "1 card to answer" });
    pending = [];
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    act(() => handlers.get("session:choice_resolved")!({ choice_id: "c-9", picked: "" }));
    expect(await screen.findByText("a card left the queue · fix the parser")).toBeInTheDocument();
  });

  it("calms the motion on request", async () => {
    renderRelay();
    const toggle = await screen.findByRole("button", { name: "Calm motion" });
    const root = toggle.closest(".relay")!;
    expect(root).not.toHaveClass("rl-calm");
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-pressed", "true");
    expect(root).toHaveClass("rl-calm");
  });

  it("opens Relay's Settings page, with the classic one a link away", async () => {
    const router = renderRelay();
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/settings"));
    const rail = await screen.findByRole("tablist", { name: "Settings tabs" });
    expect(rail).toHaveClass("rl-stabs");
    expect(within(rail).getByRole("tab", { name: "Roles" })).toHaveAttribute("aria-selected", "true");
    fireEvent.click(screen.getByRole("link", { name: "Open the classic page" }));
    expect(await screen.findByText("classic settings page")).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/classic/settings");
    // Relay's frame has no control that leaves it; Settings' Interface tab does.
    expect(within(screen.getByRole("banner")).queryByRole("button", { name: /classic ui/i })).toBeNull();
  });
});

describe("Relay's Settings page", () => {
  it("draws the classic panels under Relay's rail, deep links included", async () => {
    const router = createMemoryRouter(
      [{ path: "relay/*", element: <RelayApp classicPages={[]} /> }],
      { initialEntries: ["/relay/settings?tab=interface"] },
    );
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
    const tab = await screen.findByRole("tab", { name: "Interface" });
    expect(tab).toHaveAttribute("aria-selected", "true");
    fireEvent.click(await screen.findByRole("radio", { name: /^Relay/ }));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("set_app_setting", { key: "ui_shell", value: "relay" }),
    );
    fireEvent.click(screen.getByRole("tab", { name: "Tool Gate" }));
    expect(screen.getByRole("tab", { name: "Tool Gate" })).toHaveAttribute("aria-selected", "true");
  });

  it("keeps its tab in the address and opens it again from another page", async () => {
    const router = renderRelay("/relay/settings");
    fireEvent.click(await screen.findByRole("tab", { name: "Interface" }));
    await waitFor(() => expect(router.state.location.search).toBe("?tab=interface"));
    fireEvent.click(screen.getByRole("link", { name: /^Agents/ }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/agents"));
    fireEvent.click(screen.getByRole("button", { name: "Settings" }));
    expect(await screen.findByRole("tab", { name: "Interface" })).toHaveAttribute("aria-selected", "true");
  });
});

describe("the page scroller", () => {
  it("starts a page at its top, and stays put when only the address's query changes", async () => {
    const router = renderRelay();
    await screen.findByRole("heading", { name: "Nothing waits on you" });
    const scroller = document.querySelector(".rl-center > .rl-scroll")!;
    scroller.scrollTop = 300;
    fireEvent.click(screen.getByRole("link", { name: /^Agents/ }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/agents"));
    expect(scroller.scrollTop).toBe(0);
    scroller.scrollTop = 120;
    await act(() => router.navigate("/relay/agents?radio=s-none"));
    expect(scroller.scrollTop).toBe(120);
  });
});

describe("the keyboard", () => {
  const key = (k: string, over: Record<string, unknown> = {}) => fireEvent.keyDown(document.activeElement ?? document.body, { key: k, ...over });

  it("goes to the Queue and the Desk with Q and H, and not while typing", async () => {
    const router = renderRelay();
    await screen.findByRole("heading", { name: "Nothing waits on you" });
    key("q");
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/queue"));
    key("h");
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay"));
    const field = document.body.appendChild(document.createElement("input"));
    try {
      field.focus();
      fireEvent.keyDown(field, { key: "q" });
      expect(router.state.location.pathname).toBe("/relay");
    } finally {
      field.remove();
    }
  });

  it("opens the map with ? and closes it with Esc", async () => {
    renderRelay();
    await screen.findByRole("heading", { name: "Nothing waits on you" });
    key("?");
    const map = await screen.findByRole("dialog", { name: "Keyboard map" });
    expect(map).toHaveTextContent("Approve / reject the focused gate");
    key("Escape");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Keyboard map" })).toBeNull());
  });

  it("leaves a hosted page its own keys, and has none that switches the interface", async () => {
    const router = renderRelay("/relay/classic/settings");
    await screen.findByText("classic settings page");
    key("q");
    key("K", { ctrlKey: true, shiftKey: true });
    expect(router.state.location.pathname).toBe("/relay/classic/settings");
    expect(mockInvoke).not.toHaveBeenCalledWith("set_app_setting", expect.anything());
  });

  it("steps through the queue with J and K; Enter picks a card and hands it the focus", async () => {
    openSessions = [{ id: "s-a", title: "session a" }];
    pending = [
      { ...tray("s-a", "approval"), choice_id: "g-1", prompt: "First?", asked_at: "2026-12-21T10:00:00Z" },
      { ...tray("s-a", "approval"), choice_id: "g-2", prompt: "Second?", asked_at: "2026-12-21T11:00:00Z" },
    ];
    renderRelay("/relay/queue?card=g-1");
    const list = await screen.findByRole("navigation", { name: "Open cards" });
    const items = Array.from(list.querySelectorAll<HTMLElement>("[data-rl-item]"));
    expect(items).toHaveLength(2);
    key("j");
    expect(document.activeElement).toBe(items[0]);
    key("j");
    expect(document.activeElement).toBe(items[1]);
    key("k");
    key("k");
    expect(document.activeElement).toBe(items[1]);
    // Enter on a list button is its click: it picks the card and focuses it.
    fireEvent.click(items[1]);
    await waitFor(() => expect(document.activeElement).toHaveClass("rl-qcard"));
    expect(document.activeElement).toHaveTextContent("Second?");
    // A page key never decides it.
    expect(mockInvoke.mock.calls.filter(([c]) => c === "resolve_choice")).toHaveLength(0);
  });

  it("links the classic pages it hosts", async () => {
    const router = renderRelay();
    const nav = await screen.findByRole("navigation", { name: "Classic pages" });
    for (const [name, path, page] of [
      ["Sessions", "/relay/classic", "classic sessions page"],
      ["Planner", "/relay/classic/projects", "classic planner page"],
      ["Library", "/relay/classic/cl", "classic library page"],
      ["Plugins", "/relay/classic/plugins", "classic plugins page"],
    ]) {
      fireEvent.click(within(nav).getByRole("link", { name }));
      expect(await screen.findByText(page)).toBeInTheDocument();
      expect(router.state.location.pathname).toBe(path);
    }
  });
});

describe("the hosted classic Settings", () => {
  it("shows the same Interface tab inside Relay", async () => {
    const { Settings } = await import("../app/Settings");
    const router = createMemoryRouter(
      [{ path: "relay/*", element: <RelayApp classicPages={[{ path: "settings", element: <Settings /> }]} /> }],
      { initialEntries: ["/relay/classic/settings?tab=interface"] },
    );
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
    const tab = await screen.findByRole("tab", { name: /^interface$/i });
    expect(tab).toHaveAttribute("aria-selected", "true");
    fireEvent.click(await screen.findByRole("radio", { name: /^Relay/ }));
    await waitFor(() =>
      expect(mockInvoke).toHaveBeenCalledWith("set_app_setting", { key: "ui_shell", value: "relay" }),
    );
  });
});
