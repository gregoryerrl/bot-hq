import { act, render, screen, fireEvent, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { MenuBarPreference } from "./MenuBarPreference";
import type { MenuBarView } from "../lib/bindings";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
const listeners = new Map<string, (e: { payload: unknown }) => void>();
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: (e: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return Promise.resolve(() => listeners.delete(name));
  }),
}));
const mockInvoke = vi.mocked(invoke);

const stands = (over: Partial<MenuBarView> = {}): MenuBarView => ({
  supported: true,
  wanted: "off",
  effective: false,
  trouble: null,
  ...over,
});

/** What each command answers with; a function is called with the command's arguments. */
function answers(table: Record<string, unknown>) {
  mockInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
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

function renderIt() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <MenuBarPreference />
    </QueryClientProvider>,
  );
}

const box = () => screen.getByRole("checkbox", { name: "Keep bot-hq running in the menu bar when its window is closed" }) as HTMLInputElement;

beforeEach(() => {
  mockInvoke.mockReset();
  listeners.clear();
});

describe("MenuBarPreference", () => {
  it("shows nothing on a system that has no menu bar icon for bot-hq", async () => {
    answers({ menu_bar_get: stands({ supported: false }) });
    const { container } = renderIt();
    await waitFor(() => expect(asked("menu_bar_get")).toHaveLength(1));
    await waitFor(() => expect(container.textContent).toBe(""));
    expect(screen.queryByRole("checkbox")).toBeNull();
  });

  it("is off unless it was switched on, and says what switching it on does", async () => {
    answers({ menu_bar_get: stands() });
    renderIt();
    await waitFor(() => expect(box().checked).toBe(false));
    // What changes, and what does not: the app goes on, a meeting does not, and Quit is where it is.
    expect(screen.getByText(/Closing the window then only hides it/)).toBeTruthy();
    expect(screen.getByText(/A voice meeting that is open in the window is paused before the window is hidden/)).toBeTruthy();
    expect(screen.getByText(/While this is off, closing the window ends bot-hq, as it always has/)).toBeTruthy();
    expect(asked("menu_bar_set")).toEqual([]);
  });

  it("switches it on when it is ticked, and takes no second click while that is on its way", async () => {
    const switching = held<MenuBarView>();
    answers({ menu_bar_get: stands(), menu_bar_set: () => switching.promise });
    renderIt();
    await waitFor(() => expect(box().disabled).toBe(false));
    fireEvent.click(box());
    await waitFor(() => expect(asked("menu_bar_set")).toEqual([{ on: true }]));
    expect(box().disabled).toBe(true);
    // Not said to be on before the app says so.
    expect(box().checked).toBe(false);
    switching.give(stands({ wanted: "on", effective: true }));
    await waitFor(() => expect(box().checked).toBe(true));
    expect(box().disabled).toBe(false);
    expect(screen.getByText(/It is on: bot-hq's icon is in the menu bar/)).toBeTruthy();
    // How it stands came with the answer: it is not read a second time.
    expect(asked("menu_bar_get")).toHaveLength(1);
  });

  it("switches it off when it is unticked", async () => {
    answers({ menu_bar_get: stands({ wanted: "on", effective: true }), menu_bar_set: stands() });
    renderIt();
    await waitFor(() => expect(box().checked).toBe(true));
    fireEvent.click(box());
    await waitFor(() => expect(asked("menu_bar_set")).toEqual([{ on: false }]));
    await waitFor(() => expect(box().checked).toBe(false));
    expect(screen.queryByText(/It is on:/)).toBeNull();
  });

  it("says why it could not be switched, and shows how it stands then", async () => {
    let now = stands({ wanted: "on", effective: true });
    answers({
      menu_bar_get: () => now,
      menu_bar_set: () => Promise.reject({ kind: "Internal", message: "The window could not be shown, so the menu bar's icon stays, and this stays switched on: the window is gone" }),
    });
    renderIt();
    await waitFor(() => expect(box().checked).toBe(true));
    now = stands({ wanted: "on", effective: true, trouble: null });
    fireEvent.click(box());
    const said = await screen.findByRole("alert");
    expect(said.textContent).toContain("The window could not be shown, so the menu bar's icon stays");
    // Read again after the refusal: it is still on.
    await waitFor(() => expect(asked("menu_bar_get")).toHaveLength(2));
    expect(box().checked).toBe(true);
    expect(box().disabled).toBe(false);
    // The next switching takes the refusal's words away.
    answers({ menu_bar_get: () => stands(), menu_bar_set: stands() });
    fireEvent.click(box());
    await waitFor(() => expect(box().checked).toBe(false));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("says when it is switched on but not in effect, and offers to try again", async () => {
    const trouble = "It is switched on, but its icon could not be made, so closing the window ends the app: no status bar";
    answers({ menu_bar_get: stands({ wanted: "on", effective: false, trouble }), menu_bar_set: stands({ wanted: "on", effective: true }) });
    renderIt();
    expect(await screen.findByText(trouble)).toBeTruthy();
    expect(box().checked).toBe(true);
    expect(screen.queryByText(/It is on:/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(asked("menu_bar_set")).toEqual([{ on: true }]));
    await waitFor(() => expect(screen.queryByText(trouble)).toBeNull());
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
    expect(screen.getByText(/It is on:/)).toBeTruthy();
  });

  it("says when what is saved could not be read, and shows it as off", async () => {
    const trouble = "Whether this is switched on could not be read, so it is treated as off: the database is locked";
    answers({ menu_bar_get: stands({ wanted: "unreadable", effective: false, trouble }) });
    renderIt();
    expect(await screen.findByText(trouble)).toBeTruthy();
    expect(box().checked).toBe(false);
    expect(screen.queryByRole("button", { name: "Try again" })).toBeNull();
  });

  // Advisory 8e43a190. What is read first can be from before the app had put a saved "on" into
  // effect, or had found out that it cannot. The app says when how it stands has changed.
  it("reads how it stands again when the app says that it has changed", async () => {
    let now = stands();
    answers({ menu_bar_get: () => now });
    renderIt();
    await waitFor(() => expect(box().checked).toBe(false));
    now = stands({ wanted: "on", effective: true });
    await waitFor(() => expect(listeners.has("menu-bar:changed")).toBe(true));
    act(() => listeners.get("menu-bar:changed")?.({ payload: null }));
    await waitFor(() => expect(box().checked).toBe(true));
    expect(screen.getByText(/It is on:/)).toBeTruthy();
    expect(asked("menu_bar_get")).toHaveLength(2);
  });

  // Advisory 0bc4f533. The first reading can be on its way while the app says that it has
  // changed. Asking again meanwhile is only handed the same reading: the change is counted,
  // and read for once that reading is back.
  it("reads again for a change that came while its first reading was on its way", async () => {
    const first = held<MenuBarView>();
    let reads = 0;
    answers({ menu_bar_get: () => (++reads === 1 ? first.promise : stands({ wanted: "on", effective: true })) });
    renderIt();
    await waitFor(() => expect(reads).toBe(1));
    act(() => listeners.get("menu-bar:changed")?.({ payload: null }));
    first.give(stands());
    await waitFor(() => expect(box().checked).toBe(true));
    expect(reads).toBe(2);
  });

  // And it listens before it reads, so that no change falls between the two.
  it("reads how it stands only once it is listening for changes", async () => {
    const listens = held<void>();
    vi.mocked(listen).mockImplementationOnce(((name: string, handler: (e: { payload: unknown }) => void) => {
      listeners.set(name, handler);
      return listens.promise.then(() => () => listeners.delete(name));
    }) as never);
    answers({ menu_bar_get: stands() });
    renderIt();
    await new Promise((r) => setTimeout(r, 20));
    expect(asked("menu_bar_get")).toEqual([]);
    await act(async () => listens.give());
    await waitFor(() => expect(asked("menu_bar_get")).toHaveLength(1));
    expect(box().checked).toBe(false);
  });

  // Advisory 3362e1d1. The app keeps what it has read for five seconds (`Providers`), and
  // what it keeps outlives this checkbox. A change that came while the checkbox was not on
  // the screen was heard by nobody, so on coming back it reads anew, however fresh what the
  // window still holds is.
  it("reads anew when it comes back to the screen, though what the window holds is still fresh", async () => {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 5_000 } } });
    const shown = () => (
      <QueryClientProvider client={qc}>
        <MenuBarPreference />
      </QueryClientProvider>
    );
    let now = stands();
    answers({ menu_bar_get: () => now });
    const first = render(shown());
    await waitFor(() => expect(box().checked).toBe(false));
    first.unmount();
    // A saved "on" comes into effect meanwhile. The app says so, and nobody is listening.
    expect(listeners.has("menu-bar:changed")).toBe(false);
    now = stands({ wanted: "on", effective: true });
    render(shown());
    await waitFor(() => expect(box().checked).toBe(true));
    expect(asked("menu_bar_get")).toHaveLength(2);
  });

  it("says so when how it stands cannot be asked", async () => {
    answers({ menu_bar_get: () => Promise.reject({ kind: "Internal", message: "the app is closing" }) });
    renderIt();
    expect(await screen.findByText(/Whether bot-hq is kept in the menu bar could not be asked: the app is closing/)).toBeTruthy();
    expect(screen.queryByRole("checkbox")).toBeNull();
  });
});
