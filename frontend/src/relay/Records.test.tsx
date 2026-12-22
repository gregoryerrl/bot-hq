import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import { CLOSED_STEP, focusOutline } from "./Records";
import RelayApp from "./RelayApp";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
const FOCUS = [
  "# FOCUS — alpha",
  "",
  "Intro text.",
  "## Build the parser",
  "Some truths, not shown.",
  "**⛔ Not this scope.** No schema change; nothing in client projects.",
  "## Watch the month end",
  "Nothing bounded here.",
].join("\n");
const closed = (i: number) => ({
  id: `s-c${i}`,
  title: `closed ${i}`,
  archived: i === 0,
  closed_at: "2026-12-20T10:00:00Z",
  created_at: "2026-12-19T10:00:00Z",
  last_message: null,
  last_author: null,
});

let closedCount: number;
let journalCalls: Record<string, unknown>[];

beforeEach(() => {
  closedCount = 2;
  journalCalls = [];
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    switch (command) {
      case "list_projects":
        return [
          { name: "alpha", display_name: "alpha" },
          { name: "beta", display_name: "beta" },
          { name: "gamma", display_name: "gamma" },
        ];
      case "cl_read_file":
        if (a["project"] === "alpha")
          return { project: "alpha", file_path: "focus.md", content: FOCUS, size_bytes: FOCUS.length, truncated: false, binary: false };
        if (a["project"] === "beta") throw { kind: "NotFound", message: "file 'focus.md' not found" };
        throw { kind: "Internal", message: "unreadable" };
      case "list_closed_sessions":
        return Array.from({ length: closedCount }, (_, i) => closed(i));
      case "native_projects":
        return [{ project: "alpha" }];
      case "native_tasks":
        return {
          project: { project: "alpha" },
          tasks: [
            { id: 41, number: 4, title: "an archived task", status: "done", hold: false, archived_at: "2026-12-20T10:00:00Z", run: null },
            { id: 42, number: 5, title: "an idea", status: "idea", hold: false, archived_at: null, run: null },
          ],
        };
      case "list_control_events":
        journalCalls.push(a);
        return {
          mark: 0,
          events: [{ id: 1, at: "2026-12-01T10:00:00Z", session_id: "*", kind: "journal_restart", agent: null, ref_id: null, detail: null, source_session: null, source_slug: null }],
          scanned: 1,
          next_since_id: 1,
          truncated: true,
          markers: [],
          withheld: 0,
        };
    }
    if (command.startsWith("list_")) return [];
    return null;
  });
  vi.mocked(listen).mockReset();
  vi.mocked(listen).mockImplementation(async () => () => {});
});

function renderRecords() {
  const router = createMemoryRouter(
    [{ path: "relay/*", element: <RelayApp classicPages={[]} /> }],
    { initialEntries: ["/relay/records"] },
  );
  render(
    <Providers>
      <RouterProvider router={router} />
    </Providers>,
  );
  return router;
}

const main = () => within(screen.getByRole("main"));

describe("focusOutline", () => {
  it("keeps the scope headings and the ⛔ lines verbatim, nothing else", () => {
    expect(focusOutline(FOCUS)).toEqual([
      { heading: "Build the parser", bounds: ["**⛔ Not this scope.** No schema change; nothing in client projects."] },
      { heading: "Watch the month end", bounds: [] },
    ]);
    expect(focusOutline("⛔ before any scope\n## A")).toEqual([
      { heading: null, bounds: ["⛔ before any scope"] },
      { heading: "A", bounds: [] },
    ]);
  });
});

describe("Records", () => {
  it("shows each project's scopes and ⛔ lines as written, and says when there is no file or no read", async () => {
    renderRecords();
    const alpha = within(await main().findByRole("region", { name: "Project alpha" }));
    expect(await alpha.findByText("Build the parser")).toBeInTheDocument();
    expect(alpha.getByText("**⛔ Not this scope.** No schema change; nothing in client projects.")).toBeInTheDocument();
    expect(alpha.queryByText("Some truths, not shown.")).not.toBeInTheDocument();
    const beta = within(main().getByRole("region", { name: "Project beta" }));
    expect(await beta.findByText("No focus.md: no open scope is recorded.")).toBeInTheDocument();
    const gamma = within(main().getByRole("region", { name: "Project gamma" }));
    expect(await gamma.findByRole("alert", {}, { timeout: 4000 })).toHaveTextContent("Could not read its focus.md");
    expect(main().getByRole("link", { name: "Context Library" })).toHaveAttribute("href", "/relay/classic/cl");
  });

  it("lists closed sessions with the archived marked, a step at a time", async () => {
    closedCount = CLOSED_STEP + 3;
    renderRecords();
    expect(await main().findByText("closed 0")).toBeInTheDocument();
    expect(main().getByRole("link", { name: /closed 0/ })).toHaveAttribute("href", "/relay/classic/sessions/s-c0");
    expect(within(main().getByRole("link", { name: /closed 0/ })).getByText("Archived")).toBeInTheDocument();
    expect(main().queryByText(`closed ${CLOSED_STEP}`)).not.toBeInTheDocument();
    fireEvent.click(main().getByRole("button", { name: "3 more" }));
    expect(main().getByText(`closed ${CLOSED_STEP + 2}`)).toBeInTheDocument();
  });

  it("lists every planner task, archived included, each on its page", async () => {
    renderRecords();
    const tasks = within(await main().findByRole("region", { name: "Tasks of alpha" }));
    const archived = tasks.getByRole("link", { name: /an archived task/ });
    expect(archived).toHaveAttribute("href", "/relay/classic/projects/alpha/tasks/41");
    expect(within(archived).getByText("Archived")).toBeInTheDocument();
    expect(tasks.getByRole("link", { name: /an idea/ })).toHaveAttribute("href", "/relay/classic/projects/alpha/tasks/42");
  });

  it("reads the whole journal from its start", async () => {
    renderRecords();
    expect(await main().findByRole("list", { name: "The whole journal" })).toBeInTheDocument();
    await waitFor(() => expect(journalCalls[0]).toEqual({ sinceId: 0, sinceAt: null, limit: 50 }));
    expect(main().getByText(/swept from the journal/)).toBeInTheDocument();
  });
});
