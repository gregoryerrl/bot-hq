import { fireEvent, render, screen, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import { CLOSED_STEP, DATED_SHOWN, focusOutline } from "./Records";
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
let focusOfAlpha: string;
let journalCalls: Record<string, unknown>[];

beforeEach(() => {
  closedCount = 2;
  focusOfAlpha = FOCUS;
  journalCalls = [];
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    switch (command) {
      case "list_projects":
        return [
          // The library's root, which is no project.
          { name: "_globals", display_name: "_globals" },
          { name: "alpha", display_name: "alpha" },
          { name: "beta", display_name: "beta" },
          { name: "gamma", display_name: "gamma" },
        ];
      case "cl_read_file":
        if (a["project"] === "alpha")
          return { project: "alpha", file_path: "focus.md", content: focusOfAlpha, size_bytes: focusOfAlpha.length, truncated: false, binary: false };
        if (a["project"] === "beta") throw { kind: "NotFound", message: "file 'focus.md' not found" };
        throw { kind: "Internal", message: "unreadable" };
      case "list_closed_sessions":
        return Array.from({ length: closedCount }, (_, i) => closed(i));
      case "get_session_project_info":
        return { project: a["sessionId"] === "s-c0" ? "alpha" : null, provenance: "explicit" };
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
          events: [
            {
              id: a["beforeId"] ? 1 : 60,
              at: a["beforeId"] ? "2026-12-01T10:00:00Z" : "2026-12-07T10:00:00Z",
              session_id: "*",
              kind: a["beforeId"] ? "journal_restart" : "a_new_kind",
              agent: null,
              ref_id: null,
              detail: null,
              source_session: null,
              source_slug: null,
            },
          ],
          next_before_id: a["beforeId"] ? null : 11,
          truncated: true,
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
    expect(focusOutline(FOCUS)).toEqual({
      scopes: [
        { heading: "Build the parser", bounds: ["**⛔ Not this scope.** No schema change; nothing in client projects."] },
        { heading: "Watch the month end", bounds: [] },
      ],
      dated: [],
    });
    expect(focusOutline("⛔ before any scope\n## A").scopes).toEqual([
      { heading: null, bounds: ["⛔ before any scope"] },
      { heading: "A", bounds: [] },
    ]);
  });

  it("keeps dated entries apart, each with its own bounds, and reads no heading inside a fence", () => {
    const file = [
      "## Build the parser",
      "```",
      "## not a heading",
      "```",
      "## Slice 1 done (2026-12-03)",
      "⛔ said on that day",
      "## Update, December 4: tests",
      "## Marching orders 7",
    ].join("\n");
    expect(focusOutline(file)).toEqual({
      scopes: [
        { heading: "Build the parser", bounds: [] },
        { heading: "Marching orders 7", bounds: [] },
      ],
      dated: [
        { heading: "Slice 1 done (2026-12-03)", bounds: ["⛔ said on that day"] },
        { heading: "Update, December 4: tests", bounds: [] },
      ],
    });
  });

  it("puts a 'not this scope' section under the scope it bounds, with all it says", () => {
    const file = "## Build the parser\n## ⛔ Not this scope\n\n- the lexer\n- the printer\n## Next\nplain";
    expect(focusOutline(file).scopes).toEqual([
      { heading: "Build the parser", bounds: ["⛔ Not this scope", "- the lexer\n- the printer"] },
      { heading: "Next", bounds: [] },
    ]);
  });
});

describe("Records", () => {
  it("shows a project collapsed to its count, its scopes and ⛔ lines, their Markdown drawn, once opened", async () => {
    renderRecords();
    const alpha = within(await main().findByRole("region", { name: "Project alpha" }));
    expect(alpha.queryByText("Build the parser")).toBeNull();
    const head = alpha.getByRole("button", { name: "alpha 2 scopes" });
    expect(head).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(head);
    expect(head).toHaveAttribute("aria-expanded", "true");
    expect(alpha.getByText("Build the parser")).toBeInTheDocument();
    expect(alpha.getByText("⛔ Not this scope.").tagName).toBe("STRONG");
    expect(alpha.getByText(/No schema change; nothing in client projects\.$/)).toBeInTheDocument();
    expect(alpha.queryByText("Some truths, not shown.")).not.toBeInTheDocument();
    // No file is one line for all such projects; a failed read is its own alert.
    expect(await main().findByText("No focus.md, so no open scope on record: beta.")).toBeInTheDocument();
    expect(await main().findByRole("alert", {}, { timeout: 4000 })).toHaveTextContent("Could not read the focus.md of gamma");
    expect(main().getByRole("link", { name: "Context Library" })).toHaveAttribute("href", "/relay/classic/cl");
  });

  it("lists the dated entries under the scopes they can replace, the last of the file first", async () => {
    focusOfAlpha = [FOCUS, ...Array.from({ length: DATED_SHOWN + 2 }, (_, i) => `## Entry ${i} (2026-12-${10 + i})\n⛔ bound ${i}`)].join("\n");
    renderRecords();
    const alpha = within(await main().findByRole("region", { name: "Project alpha" }));
    fireEvent.click(alpha.getByRole("button", { name: `alpha 2 scopes · ${DATED_SHOWN + 2} dated entries` }));
    expect(alpha.getByText(`${DATED_SHOWN + 2} dated entries below can replace what is said here.`)).toBeInTheDocument();
    const rows = () => alpha.getAllByRole("listitem").map((r) => r.textContent);
    expect(rows().slice(1, 4)).toEqual(["Watch the month end", "Entry 11 (2026-12-21)⛔ bound 11", "Entry 10 (2026-12-20)⛔ bound 10"]);
    expect(rows()).toHaveLength(2 + DATED_SHOWN);
    fireEvent.click(alpha.getByRole("button", { name: "2 earlier" }));
    expect(rows().at(-1)).toBe("Entry 0 (2026-12-10)⛔ bound 0");
    expect(alpha.queryByRole("button", { name: /earlier/ })).toBeNull();
  });

  it("lists closed sessions with the archived marked, a step at a time", async () => {
    closedCount = CLOSED_STEP + 3;
    renderRecords();
    expect(await main().findByText("closed 0")).toBeInTheDocument();
    expect(main().getByRole("link", { name: /closed 0/ })).toHaveAttribute("href", "/relay/sessions/s-c0");
    expect(within(main().getByRole("link", { name: /closed 0/ })).getByText("Archived")).toBeInTheDocument();
    expect(main().getByText(/^Every session here is closed\./)).toBeInTheDocument();
    expect(await within(main().getByRole("link", { name: /closed 0/ })).findByText("alpha")).toBeInTheDocument();
    expect(await within(main().getByRole("link", { name: /closed 1 / })).findByText("No project")).toBeInTheDocument();
    // Only the drawn rows' projects are read.
    expect(mockInvoke.mock.calls.filter(([c]) => c === "get_session_project_info").length).toBe(CLOSED_STEP);
    expect(main().queryByText(`closed ${CLOSED_STEP}`)).not.toBeInTheDocument();
    fireEvent.click(main().getByRole("button", { name: "3 more" }));
    expect(main().getByText(`closed ${CLOSED_STEP + 2}`)).toBeInTheDocument();
  });

  it("lists every planner task, archived included, each on its page", async () => {
    renderRecords();
    const tasks = within(await main().findByRole("region", { name: "Tasks of alpha" }));
    expect(tasks.queryByRole("link", { name: /an archived task/ })).toBeNull();
    fireEvent.click(tasks.getByRole("button", { name: "alpha 2 tasks" }));
    const archived = tasks.getByRole("link", { name: /an archived task/ });
    expect(archived).toHaveAttribute("href", "/relay/tasks/alpha/41");
    expect(within(archived).getByText("Archived")).toBeInTheDocument();
    expect(tasks.getByRole("link", { name: /an idea/ })).toHaveAttribute("href", "/relay/tasks/alpha/42");
  });

  it("opens the whole journal at its newest rows and goes back a page at a time", async () => {
    renderRecords();
    const rows = within(await main().findByRole("list", { name: "The whole journal" }));
    expect(journalCalls).toEqual([{ sinceAt: null, beforeId: null, limit: 50 }]);
    expect(rows.getByText("a_new_kind")).toBeInTheDocument();
    expect(main().queryByText(/older rows are gone/)).toBeNull();
    fireEvent.click(main().getByRole("button", { name: "Older rows" }));
    expect(await rows.findByText("bot-hq started")).toBeInTheDocument();
    expect(journalCalls[1]).toEqual({ sinceAt: null, beforeId: 11, limit: 50 });
    expect(rows.getAllByRole("listitem")[0]).toHaveTextContent("a_new_kind");
    expect(main().queryByRole("button", { name: "Older rows" })).toBeNull();
    expect(main().getByText(/older rows are gone/)).toBeInTheDocument();
  });

  it("goes to a part of the page and puts the focus on its heading", async () => {
    const seen: string[] = [];
    Element.prototype.scrollIntoView = function () {
      seen.push(this.id);
    };
    renderRecords();
    const parts = within(await main().findByRole("navigation", { name: "Parts of this page" }));
    fireEvent.click(parts.getByRole("button", { name: "The journal" }));
    expect(seen).toEqual(["rl-rec-journal"]);
    expect(main().getByRole("heading", { name: "The journal" })).toHaveFocus();
  });
});
