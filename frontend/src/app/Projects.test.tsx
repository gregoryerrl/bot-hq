import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Projects } from "./Projects";
import { Providers } from "../Providers";
import type { NativeHealthView, NativeProjectView, ProjectView } from "../lib/bindings";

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
const pilot: NativeProjectView = {
  project: "pilot",
  user_repo: "/Users/u/Projects/pilot",
  checkout_path: "/Users/u/.bot-hq/.local/native/checkouts/pilot",
  remote_url: "git@example.com:u/pilot.git",
  git_rule: null,
  max_running: 2,
  tasks: 3,
  running: 1,
  archived: 0,
};
const registered = (name: string, repo: string | null): ProjectView => ({
  name,
  display_name: name,
  working_repo_path: repo,
  description: null,
  cl_path: null,
});

/** What each command answers with; a function is called with the command's arguments. */
function answers(table: Record<string, unknown>) {
  mockInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
    // What `Providers` reads once on mount, for the classic sessions' stores.
    if (cmd === "get_session_runtime") return [];
    // The menu bar's preference has its own tests: here it is not offered, unless a test says otherwise.
    if (cmd === "menu_bar_get" && !("menu_bar_get" in table)) return { supported: false, wanted: "off", effective: false, trouble: null };
    if (!(cmd in table)) throw { kind: "Internal", message: `no answer for ${cmd}` };
    const answer = table[cmd];
    return typeof answer === "function" ? (answer as (a: unknown) => unknown)(args) : answer;
  });
}

function renderProjects() {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={qc}>
      <MemoryRouter>
        <Projects />
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

const asked = (cmd: string) => mockInvoke.mock.calls.filter(([c]) => c === cmd).map(([, args]) => args);

beforeEach(() => {
  mockInvoke.mockReset();
  mockListen.mockReset();
  mockListen.mockImplementation(async () => () => {});
});

describe("Projects", () => {
  it("says why the planner is not available, and reads nothing of it", async () => {
    answers({
      native_health: { ...ready, standing: "unavailable", note: "its database could not be opened", watcher: null },
      list_projects: [registered("pilot", "/r")],
    });
    renderProjects();
    expect(await screen.findByText("The planner is not available in this run of the app")).toBeTruthy();
    expect(screen.getByText("its database could not be opened")).toBeTruthy();
    expect(asked("native_projects")).toEqual([]);
    // Nothing is offered to be enabled while it could not be.
    expect(screen.queryByRole("button", { name: "Enable" })).toBeNull();
  });

  it("says so when where the planner stands cannot be read, and reads nothing of it", async () => {
    answers({
      native_health: () => Promise.reject({ kind: "Internal", message: "the window cannot reach the app" }),
      list_projects: [registered("pilot", "/r")],
    });
    renderProjects();
    expect(await screen.findByText("Where the planner stands could not be read")).toBeTruthy();
    expect(screen.getByText("the window cannot reach the app")).toBeTruthy();
    expect(asked("native_projects")).toEqual([]);
    expect(screen.queryByRole("button", { name: "Enable" })).toBeNull();
  });

  it("lists the enabled projects with what their numbers count, and offers the others", async () => {
    answers({
      native_health: ready,
      native_projects: [pilot],
      list_projects: [registered("pilot", "/r"), registered("other", "/Users/u/Projects/other"), registered("bare", null)],
    });
    renderProjects();
    const link = await screen.findByRole("link", { name: "pilot" });
    expect(link.getAttribute("href")).toBe("/projects/pilot");
    expect(screen.getByText("3 tasks · 1 with a session that is not over · at most 2 at a time")).toBeTruthy();
    // A registered project that is not enabled can be, when bot-hq keeps a repository for it.
    expect(screen.getByText("other")).toBeTruthy();
    expect(screen.getByText("It has no repository set, so it cannot be enabled.")).toBeTruthy();
    expect(screen.getAllByRole("button", { name: "Enable" })).toHaveLength(1);
  });

  it("enables a project when asked, and says what came of it", async () => {
    let enable!: (v: null) => void;
    answers({
      native_health: ready,
      native_projects: [],
      list_projects: [registered("other", "/Users/u/Projects/other")],
      native_project_enable: () => new Promise((res) => (enable = res)),
    });
    renderProjects();
    fireEvent.click(await screen.findByRole("button", { name: "Enable" }));
    // Making the checkout takes a while: the button says so, and cannot be pressed twice.
    const making = await screen.findByRole("button", { name: "Making its checkout…" });
    expect((making as HTMLButtonElement).disabled).toBe(true);
    expect(asked("native_project_enable")).toEqual([{ project: "other" }]);
    enable(null);
    expect(await screen.findByText("other is enabled")).toBeTruthy();
  });

  it("shows the error's own words when a project could not be enabled", async () => {
    answers({
      native_health: ready,
      native_projects: [],
      list_projects: [registered("other", "/Users/u/Projects/other")],
      native_project_enable: () => Promise.reject({ kind: "Internal", message: "the repository has no remote named origin" }),
    });
    renderProjects();
    fireEvent.click(await screen.findByRole("button", { name: "Enable" }));
    expect(await screen.findByText("Enabling other: it could not be asked")).toBeTruthy();
    expect(screen.getByText("the repository has no remote named origin")).toBeTruthy();
    await waitFor(() => expect(screen.getByRole("button", { name: "Enable" })).toBeTruthy());
  });

  it("says what the whole library's last push came to, and that none is not “all pushed”", async () => {
    answers({ native_health: ready, native_projects: [pilot], list_projects: [] });
    const first = renderProjects();
    expect(
      await screen.findByText("No push of the library has been tried in this run of the app. That does not say that everything is pushed."),
    ).toBeTruthy();
    first.unmount();

    answers({
      native_health: { ...ready, library_push: { at: "2026-11-12T01:10:00Z", kind: "refused", summary: "env/prod.env is tracked" } },
      native_projects: [pilot],
      list_projects: [],
    });
    renderProjects();
    expect(await screen.findByText("The library's last push was refused: a credential-shaped file is tracked in it.")).toBeTruthy();
    expect(screen.getByText(/env\/prod\.env is tracked/)).toBeTruthy();
    expect(screen.getByText("This is the whole library's last push, of any project's write. It says nothing about one file.")).toBeTruthy();
  });

  // An unreadable registry is not "no registered projects".
  it("says so, and offers to try again, when the registered projects cannot be read", async () => {
    let fail = true;
    answers({
      native_health: ready,
      native_projects: [],
      list_projects: () => (fail ? Promise.reject({ kind: "Internal", message: "the registry is locked" }) : [registered("other", "/r")]),
    });
    renderProjects();
    expect(await screen.findByText("The registered projects could not be read")).toBeTruthy();
    expect(screen.getByText("the registry is locked")).toBeTruthy();
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("button", { name: "Enable" })).toBeTruthy();
  });

  it("says so, and offers to try again, when the projects cannot be read", async () => {
    let fail = true;
    answers({
      native_health: ready,
      list_projects: [],
      native_projects: () => (fail ? Promise.reject({ kind: "Internal", message: "database is locked" }) : [pilot]),
    });
    renderProjects();
    expect(await screen.findByText("The projects could not be read")).toBeTruthy();
    expect(screen.getByText("database is locked")).toBeTruthy();
    // An error is announced as one.
    expect(screen.getByRole("alert").textContent).toContain("The projects could not be read");
    // It is not asked for again by itself.
    expect(asked("native_projects")).toHaveLength(1);
    fail = false;
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("link", { name: "pilot" })).toBeTruthy();
  });
});

// The planner asks for nothing again by itself: it reads again when the
// backend says that something changed. Rendered inside the real `Providers`,
// so the wire from the event to this screen's reads is what is tested.
describe("Projects — the menu bar's preference", () => {
  const offered = { supported: true, wanted: "off", effective: false, trouble: null };
  const name = "Keep bot-hq running in the menu bar when its window is closed";

  it("offers to keep bot-hq in the menu bar, on a system that has the icon", async () => {
    answers({ native_health: ready, native_projects: [pilot], list_projects: [], menu_bar_get: offered });
    renderProjects();
    expect(await screen.findByRole("checkbox", { name })).toBeTruthy();
  });

  // It is the app's preference, not the planner's: it is there whatever the planner's standing.
  it("offers it also when the planner is not available", async () => {
    answers({
      native_health: { ...ready, standing: "unavailable", note: "its database could not be opened", watcher: null },
      list_projects: [],
      menu_bar_get: offered,
    });
    renderProjects();
    expect(await screen.findByRole("checkbox", { name })).toBeTruthy();
    expect(screen.getByText("The planner is not available in this run of the app")).toBeTruthy();
  });

  it("offers nothing of it where the app says it is not supported", async () => {
    answers({ native_health: ready, native_projects: [pilot], list_projects: [] });
    renderProjects();
    expect(await screen.findByText("pilot")).toBeTruthy();
    await waitFor(() => expect(asked("menu_bar_get")).toHaveLength(1));
    expect(screen.queryByRole("checkbox", { name })).toBeNull();
  });
});

describe("Projects — `native:changed`", () => {
  it("reads where the planner stands and its projects again when the backend says something changed", async () => {
    const handlers = new Map<string, (payload: unknown) => void>();
    mockListen.mockImplementation(async (name, cb) => {
      handlers.set(name as string, (payload) => (cb as (e: { payload: unknown }) => void)({ payload }));
      return () => {};
    });
    let standing: NativeHealthView = { ...ready, standing: "starting", watcher: null };
    answers({ native_health: () => standing, native_projects: [pilot], list_projects: [] });
    render(
      <Providers>
        <MemoryRouter>
          <Projects />
        </MemoryRouter>
      </Providers>,
    );
    expect(await screen.findByText("The planner is starting")).toBeTruthy();
    expect(asked("native_projects")).toEqual([]);

    // The planner comes up: that is said as a change of no project in particular.
    standing = ready;
    await waitFor(() => expect(handlers.has("native:changed")).toBe(true));
    handlers.get("native:changed")!({ project: null });
    expect(await screen.findByRole("link", { name: "pilot" })).toBeTruthy();
    expect(screen.queryByText("The planner is starting")).toBeNull();

    // And a change of a project is read again too.
    const before = asked("native_projects").length;
    handlers.get("native:changed")!({ project: "pilot" });
    await waitFor(() => expect(asked("native_projects").length).toBe(before + 1));
  });
});
