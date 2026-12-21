import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type EventCallback } from "@tauri-apps/api/event";
import RelayApp from "./RelayApp";
import { useTicker } from "./tickerFeed";
import { needsHeadline } from "./Vista";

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
        element: <RelayApp classicPages={[{ path: "settings", element: <p>classic settings page</p> }]} />,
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
  it("says how many work items are the user's move", () => {
    expect(needsHeadline(0)).toBe("No items blocked on you");
    expect(needsHeadline(1)).toBe("1 item needs you");
    expect(needsHeadline(3)).toBe("3 items need you");
  });

  it("counts from the tray and the halts as the classic bell does", async () => {
    openSessions = ["s-a", "s-b", "s-c", "s-d"].map((id) => ({ id, title: `session ${id}` }));
    const future = new Date(Date.now() + 3_600_000).toISOString();
    pending = [tray("s-a", "approval"), tray("s-a", "choice"), tray("s-b", "choice")];
    halts = [
      { session_id: "s-c", declared_by: "hands", reason: "your move", declared_at: "2026-12-21T10:00:00Z", wake_at: null },
      // A temporary halt still ahead of its wake waits on something else.
      { session_id: "s-d", declared_by: "hands", reason: "CI", declared_at: "2026-12-21T10:00:00Z", wake_at: future },
    ];
    renderRelay();
    expect(await screen.findByRole("heading", { name: "3 items need you" })).toBeInTheDocument();
  });
});

describe("the frame", () => {
  it("names the latest event, with the session's title, since Relay opened", async () => {
    renderRelay();
    expect(await screen.findByText("No events since Relay opened")).toBeInTheDocument();
    await waitFor(() => expect(handlers.has("session:closed")).toBe(true));
    await screen.findByRole("heading", { name: "No items blocked on you" });
    // As in the app: the session leaves the open list, and the list refreshes.
    openSessions = [];
    act(() => handlers.get("session:closed")!({ session_id: "s-one" }));
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_sessions"] }));
    await waitFor(() => expect(mockInvoke.mock.calls.filter(([c]) => c === "list_sessions").length).toBeGreaterThan(1));
    expect(await screen.findByText("fix the parser · session closed")).toBeInTheDocument();
    expect(screen.getByText("1 event since Relay opened")).toBeInTheDocument();
  });

  it("does not call a withdrawn or superseded card answered", async () => {
    renderRelay();
    await waitFor(() => expect(handlers.has("session:choice_resolved")).toBe(true));
    // The event carries no session and no outcome a withdrawal could be told by.
    act(() => handlers.get("session:choice_resolved")!({ choice_id: "c-1", picked: "" }));
    expect(await screen.findByText("a card left the queue")).toBeInTheDocument();
    expect(screen.queryByText(/answered/)).toBeNull();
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

  it("opens the classic Settings page inside Relay", async () => {
    const router = renderRelay();
    fireEvent.click(await screen.findByRole("button", { name: "Settings" }));
    expect(await screen.findByText("classic settings page")).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/classic/settings");
    expect(screen.getByRole("button", { name: "Back to the classic UI" })).toBeInTheDocument();
  });
});
