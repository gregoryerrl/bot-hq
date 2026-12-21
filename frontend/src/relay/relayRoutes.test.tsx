import { render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryRouter, RouterProvider, type RouteObject } from "react-router-dom";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { appRoutes } from "./relayRoutes";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
// Relay's module fails as it is evaluated — the case the lazy import isolates.
vi.mock("./RelayApp", () => {
  throw new Error("Relay failed to initialise");
});

const mockInvoke = vi.mocked(invoke);
let setting: string | null = null;

const classic: RouteObject[] = [{ path: "/", children: [{ index: true, element: <p>classic home</p> }] }];

beforeEach(() => {
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string) => (command === "get_app_setting" ? setting : null));
});

function renderAt(path: string) {
  const router = createMemoryRouter(appRoutes(classic), { initialEntries: [path] });
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={qc}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return router;
}

describe("a Relay that cannot even load", () => {
  it("leaves the classic shell booting as before", async () => {
    setting = "classic";
    renderAt("/");
    expect(await screen.findByText("classic home")).toBeInTheDocument();
  });

  it("reaches the error boundary's way back, not a blank window", async () => {
    setting = "relay";
    const spy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      const router = renderAt("/");
      await waitFor(() => expect(router.state.location.pathname).toBe("/relay"));
      expect(await screen.findByRole("button", { name: "Back to the classic UI" })).toBeInTheDocument();
      expect(screen.getByRole("alert")).toHaveTextContent("Relay could not draw this screen");
    } finally {
      spy.mockRestore();
    }
  });
});

describe("the Relay folder", () => {
  it("has no two modules whose import paths differ only in case", () => {
    // `./Ticker` resolved to `ticker.ts` on macOS's case-insensitive disk; an
    // import path is the file name without its extension.
    const stems = Object.keys(import.meta.glob("./*.{ts,tsx}"))
      .filter((p) => !/\.test\.tsx?$/.test(p))
      .map((p) => p.replace(/\.tsx?$/, ""));
    const lower = stems.map((s) => s.toLowerCase());
    expect(stems.filter((s, i) => lower.indexOf(s.toLowerCase()) !== i)).toEqual([]);
    expect(stems.length).toBeGreaterThan(10);
  });
});
