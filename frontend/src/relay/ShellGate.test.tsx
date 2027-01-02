import { render, screen, waitFor, fireEvent, act } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryRouter, Outlet, RouterProvider, useLocation, Link, type RouteObject } from "react-router-dom";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type EventCallback } from "@tauri-apps/api/event";
import { appRoutes } from "./relayRoutes";
import { RelayErrorBoundary } from "./RelayErrorBoundary";
import { ShellChoice } from "./ShellChoice";
import { Projects } from "../app/Projects";
import { Providers } from "../Providers";
import { PLAIN_CLASSIC_STATE } from "./shellSetting";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);
/** Every listener of each event: Providers and Relay's ticker both follow some. */
const handlers = new Map<string, ((payload: unknown) => void)[]>();
const fire = (event: string, payload: unknown) => handlers.get(event)?.forEach((h) => h(payload));

/** The setting as the backend holds it; `undefined` = the read fails. */
let setting: string | null | undefined;

function Where() {
  const loc = useLocation();
  return (
    <p data-testid="where">
      {loc.pathname}
      {loc.search}
      {loc.hash}|{JSON.stringify(loc.state)}
    </p>
  );
}

/** A stand-in for the classic table: its shell, a home, three pages. */
const classic: RouteObject[] = [
  {
    path: "/",
    element: (
      <div>
        <span>CLASSIC SHELL</span>
        <Outlet />
      </div>
    ),
    children: [
      { index: true, element: <p>classic home</p> },
      { path: "projects", element: <Projects /> },
      { path: "projects/:project", element: <Where /> },
      {
        path: "settings",
        element: (
          <>
            <p>classic settings</p>
            <Where />
            <Link to="/sessions/s-1?x=1#h" state={{ from: "settings" }}>
              a classic link
            </Link>
            <Link to="/cl" state={{ [PLAIN_CLASSIC_STATE]: true }}>
              plain classic
            </Link>
          </>
        ),
      },
      {
        path: "sessions/:id",
        element: (
          <>
            <p>classic session</p>
            <Where />
          </>
        ),
      },
      {
        path: "cl",
        element: (
          <>
            <p>classic library</p>
            <Where />
          </>
        ),
      },
    ],
  },
];

function answer(command: string, args: Record<string, unknown> | undefined): unknown {
  if (command === "get_app_setting" && args && args["key"] === "ui_shell") {
    if (setting === undefined) throw { kind: "DbError", message: "unreadable" };
    return setting;
  }
  if (command === "set_app_setting") {
    setting = String(args ? args["value"] : "");
    return null;
  }
  if (command === "get_session_runtime") return [];
  if (command === "list_action_items") return { items: [], next: null, open_count: 0, done_count: 0 };
  if (command.startsWith("list_") || command === "native_projects") return [];
  return null;
}

beforeEach(() => {
  handlers.clear();
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) =>
    answer(command, args as Record<string, unknown> | undefined),
  );
  mockListen.mockReset();
  mockListen.mockImplementation(async (event: string, cb: EventCallback<unknown>) => {
    const list = handlers.get(event) ?? [];
    list.push((payload) => cb({ event, id: 0, payload } as Event<unknown>));
    handlers.set(event, list);
    return () => {};
  });
});

function renderAt(
  entry: { pathname: string; search?: string; hash?: string; state?: unknown },
  withProviders = false,
) {
  const router = createMemoryRouter(appRoutes(classic), { initialEntries: [entry] });
  const tree = <RouterProvider router={router} />;
  if (withProviders) render(<Providers>{tree}</Providers>);
  else {
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(<QueryClientProvider client={qc}>{tree}</QueryClientProvider>);
  }
  return router;
}

describe("rollback layer 1 — an unset, classic, unknown or unreadable setting shows the classic shell", () => {
  for (const [label, value] of [
    ["unset", null],
    ["classic", "classic"],
    ["an unknown value", "dark"],
    ["a failed read", undefined],
  ] as const) {
    it(`renders the classic home for ${label}`, async () => {
      setting = value;
      const router = renderAt({ pathname: "/" });
      expect(await screen.findByText("classic home")).toBeInTheDocument();
      expect(screen.getByText("CLASSIC SHELL")).toBeInTheDocument();
      expect(router.state.location.pathname).toBe("/");
    });
  }

  it("keeps a classic page's search, hash and state as they were", async () => {
    setting = "classic";
    renderAt({ pathname: "/settings", search: "?tab=models", hash: "#top", state: { from: "x" } });
    expect(await screen.findByTestId("where")).toHaveTextContent('/settings?tab=models#top|{"from":"x"}');
  });

  it("sends a Relay address back to the classic UI", async () => {
    setting = "classic";
    const router = renderAt({ pathname: "/relay/classic/settings", search: "?tab=models" });
    expect(await screen.findByText("classic settings")).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/settings");
    expect(router.state.location.search).toBe("?tab=models");
  });
});

describe("under relay", () => {
  it("opens Relay instead of the classic home", async () => {
    setting = "relay";
    const router = renderAt({ pathname: "/" });
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay"));
    expect(screen.queryByText("CLASSIC SHELL")).toBeNull();
  });

  it("hosts a classic page inside Relay with its search, hash and navigation state", async () => {
    setting = "relay";
    const router = renderAt({ pathname: "/settings", search: "?tab=models", hash: "#top", state: { from: "x" } });
    // The first test to draw inside Relay waits for its lazy chunk; under a
    // whole parallel run that can pass the default second.
    expect(await screen.findByText("classic settings", {}, { timeout: 4000 })).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/classic/settings");
    expect(screen.getByTestId("where")).toHaveTextContent('/relay/classic/settings?tab=models#top|{"from":"x"}');
    expect(screen.queryByText("CLASSIC SHELL")).toBeNull();
  });

  it("opens a hosted project directly without remounting the frame", async () => {
    setting = "relay";
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === "native_health") return { standing: "ready" };
      if (cmd === "native_projects") return [{ project: "pilot", tasks: 0, running: 0, archived: 0 }];
      return answer(cmd, args as Record<string, unknown>);
    });
    renderAt({ pathname: "/relay/classic/projects" });
    const link = await screen.findByRole("link", { name: "pilot" }, { timeout: 4000 });
    const bar = document.querySelector(".rl-top");
    expect(link).toHaveAttribute("href", "/relay/classic/projects/pilot");
    fireEvent.click(link);
    expect(await screen.findByTestId("where")).toHaveTextContent("/relay/classic/projects/pilot");
    expect(bar).not.toBeNull();
    expect(document.querySelector(".rl-top")).toBe(bar);
  });

  it("follows a classic absolute link from a hosted page into its hosted twin, state included", async () => {
    setting = "relay";
    renderAt({ pathname: "/relay/classic/settings" });
    fireEvent.click(await screen.findByText("a classic link"));
    expect(await screen.findByText("classic session")).toBeInTheDocument();
    expect(screen.getByTestId("where")).toHaveTextContent('/relay/classic/sessions/s-1?x=1#h|{"from":"settings"}');
  });

  it("lets a plain-classic link render the classic page without looping back into Relay", async () => {
    setting = "relay";
    const router = renderAt({ pathname: "/relay/classic/settings" });
    fireEvent.click(await screen.findByText("plain classic"));
    expect(await screen.findByText("classic library")).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/cl");
    expect(screen.getByText("CLASSIC SHELL")).toBeInTheDocument();
    // The next ordinary navigation returns to Relay.
    await act(() => router.navigate("/settings"));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/classic/settings"));
  });
});

describe("rollback layer 2", () => {
  it("(a) the Interface choice in Relay's Settings writes classic and returns to the classic home", async () => {
    setting = "relay";
    const router = renderAt({ pathname: "/relay/settings", search: "?tab=interface" });
    await waitFor(() => expect(screen.getByRole("radio", { name: /^Relay.* in use$/ })).toBeChecked());
    fireEvent.click(screen.getByRole("radio", { name: /^Classic/ }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/"));
    expect(mockInvoke).toHaveBeenCalledWith("set_app_setting", { key: "ui_shell", value: "classic" });
    expect(await screen.findByText("classic home")).toBeInTheDocument();
  });

  it("(b) the error boundary's plain control writes classic without anything of Relay", async () => {
    const assign = vi.fn();
    const original = window.location;
    Object.defineProperty(window, "location", { configurable: true, value: { ...original, assign } });
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    function Broken(): never {
      throw new Error("a shape Relay did not expect");
    }
    try {
      render(
        <RelayErrorBoundary>
          <Broken />
        </RelayErrorBoundary>,
      );
      expect(screen.getByRole("alert")).toHaveTextContent("a shape Relay did not expect");
      fireEvent.click(screen.getByRole("button", { name: "Back to the classic UI" }));
      await waitFor(() => expect(assign).toHaveBeenCalledWith("/"));
      expect(mockInvoke).toHaveBeenCalledWith("set_app_setting", { key: "ui_shell", value: "classic" });
    } finally {
      spy.mockRestore();
      Object.defineProperty(window, "location", { configurable: true, value: original });
    }
  });

  it("(b) says how else to switch when the setting cannot be written", async () => {
    mockInvoke.mockRejectedValue({ kind: "DbError", message: "disk full" });
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    function Broken(): never {
      throw new Error("boom");
    }
    try {
      render(
        <RelayErrorBoundary>
          <Broken />
        </RelayErrorBoundary>,
      );
      fireEvent.click(screen.getByRole("button", { name: "Back to the classic UI" }));
      expect(await screen.findByText(/disk full/)).toHaveTextContent("app_control admin set_setting ui_shell classic");
    } finally {
      spy.mockRestore();
    }
  });

  for (const event of ["configuration:changed", "session:resync"]) {
    it(`(c) a controller's set_setting reaches an open Relay window through ${event}`, async () => {
      setting = "relay";
      const router = renderAt({ pathname: "/relay" }, true);
      await waitFor(() => expect(router.state.location.pathname).toBe("/relay"));
      setting = "classic"; // what `app_control admin set_setting ui_shell classic` wrote
      await waitFor(() => expect(handlers.has(event)).toBe(true));
      act(() => fire(event, null));
      await waitFor(() => expect(router.state.location.pathname).toBe("/"));
      expect(await screen.findByText("classic home")).toBeInTheDocument();
    });
  }
});

describe("the classic Settings control", () => {
  it("switches the window to Relay and shows which shell is chosen", async () => {
    setting = null;
    const router = createMemoryRouter(
      appRoutes([{ path: "/", element: <Outlet />, children: [{ index: true, element: <ShellChoice /> }] }]),
      { initialEntries: ["/"] },
    );
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={qc}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
    expect(await screen.findByRole("radio", { name: /^Classic.* in use$/ })).toBeChecked();
    expect(screen.getAllByText("in use")).toHaveLength(1);
    fireEvent.click(screen.getByRole("radio", { name: /Relay/ }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay"));
    expect(mockInvoke).toHaveBeenCalledWith("set_app_setting", { key: "ui_shell", value: "relay" });
  });
});
