import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import { CLOSED_STEP, DATED_SHOWN, firstPart, focusOutline } from "./Records";
import RelayApp from "./RelayApp";
import { NEWEST_CHARS } from "./RelayMarkdown";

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
  "Some measured truths.",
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
let drivers: unknown[];
let directed: unknown[];

beforeEach(() => {
  drivers = [];
  directed = [];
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
        return { project: a["sessionId"] === "s-c0" ? "alpha" : a["sessionId"] === "s-drv" ? "gamma" : null, provenance: "explicit" };
      case "list_controller_sessions":
        return drivers;
      case "list_session_drivers":
        return directed;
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
    if (command === "list_action_items") return { items: [], next: null, open_count: 0, done_count: 0 };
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
  it("gives each scope its whole text, verbatim, and counts its ⛔ lines", () => {
    expect(focusOutline(FOCUS)).toEqual({
      scopes: [
        { heading: null, text: "# FOCUS — alpha\n\nIntro text.", bounds: 0 },
        {
          heading: "Build the parser",
          text: "Some measured truths.\n**⛔ Not this scope.** No schema change; nothing in client projects.",
          bounds: 1,
        },
        { heading: "Watch the month end", text: "Nothing bounded here.", bounds: 0 },
      ],
      dated: [],
    });
    expect(focusOutline("\n## A\n\n    indented\n\n").scopes).toEqual([{ heading: "A", text: "    indented", bounds: 0 }]);
    expect(focusOutline("").scopes).toEqual([]);
  });

  it("takes the day a scope was opened on for no entry's date", () => {
    const headings = [
      "The parser (opened 2026-12-03, by the user)",
      "The printer (opened on December 4)",
      "The parser (opened 2026-12-03): done December 9",
      "The lexer, reopened 2026-12-05",
    ];
    const { scopes, dated } = focusOutline(headings.map((h) => `## ${h}`).join("\n"));
    expect(scopes.map((s) => s.heading)).toEqual(headings.slice(0, 2));
    expect(dated.map((s) => s.heading)).toEqual(headings.slice(2));
  });

  it("keeps dated entries apart, each with its own text, and reads no heading inside a fence", () => {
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
        { heading: "Build the parser", text: "```\n## not a heading\n```", bounds: 0 },
        { heading: "Marching orders 7", text: "", bounds: 0 },
      ],
      dated: [
        { heading: "Slice 1 done (2026-12-03)", text: "⛔ said on that day", bounds: 1 },
        { heading: "Update, December 4: tests", text: "", bounds: 0 },
      ],
    });
  });

  it("puts a 'not this scope' section under the scope it bounds, with all it says", () => {
    const file = "## Build the parser\n## ⛔ Not this scope\n\n- the lexer\n- the printer\n## Next\nplain";
    expect(focusOutline(file).scopes).toEqual([
      { heading: "Build the parser", text: "## ⛔ Not this scope\n\n- the lexer\n- the printer", bounds: 1 },
      { heading: "Next", text: "plain", bounds: 0 },
    ]);
  });
});

describe("firstPart", () => {
  it("cuts a long text at a paragraph or a line in its second half, else where it must", () => {
    expect(firstPart("short", 10)).toEqual({ text: "short", cut: false });
    expect(firstPart("aaaaaa\n\nbbbb", 10)).toEqual({ text: "aaaaaa", cut: true });
    expect(firstPart("aaaaaaa\nbbbb", 10)).toEqual({ text: "aaaaaaa", cut: true });
    expect(firstPart("a\n\nbbbbbbbbbbbb", 10)).toEqual({ text: "a\n\nbbbbbbb", cut: true });
  });
});

describe("Records", () => {
  it("opens a project to a row for each scope, and a scope to its whole text", async () => {
    focusOfAlpha = FOCUS.replace("## Watch the month end", "## Watch `month-end`");
    renderRecords();
    const alpha = within(await main().findByRole("region", { name: "Project alpha" }));
    expect(alpha.queryByText("Build the parser")).toBeNull();
    const head = alpha.getByRole("button", { name: "alpha 2 scopes" });
    expect(head).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(head);
    expect(head).toHaveAttribute("aria-expanded", "true");
    const scope = alpha.getByRole("button", { name: "Build the parser 1 ⛔ line" });
    expect(alpha.queryByText("⛔ Not this scope.")).toBeNull();
    fireEvent.click(scope);
    expect(alpha.getByText("⛔ Not this scope.").tagName).toBe("STRONG");
    expect(alpha.getByText(/No schema change; nothing in client projects\.$/)).toHaveTextContent("Some measured truths.");
    // Only the one he opened; a name between backticks is drawn as code.
    expect(alpha.queryByText("Nothing bounded here.")).toBeNull();
    // (By its text: jsdom puts spaces around a span when it makes a name.)
    const named = alpha.getByRole("button", { name: /^Watch/ });
    expect(named).toHaveTextContent(/^Watch month-end$/);
    expect(named.querySelector("code")).toHaveTextContent(/^month-end$/);
    fireEvent.click(alpha.getByRole("button", { name: "Before the first scope" }));
    expect(alpha.getByText("Intro text.")).toBeInTheDocument();
    // No file is one line for all such projects; a failed read is its own alert.
    expect(await main().findByText("No focus.md, so no open scope on record: beta.")).toBeInTheDocument();
    expect(await main().findByRole("alert", {}, { timeout: 4000 })).toHaveTextContent("Could not read the focus.md of gamma");
    expect(main().getByRole("link", { name: "Context Library" })).toHaveAttribute("href", "/relay/classic/cl");
  });

  it("lists the projects with an open Driver first, each part in the order it came", async () => {
    const order = async () => {
      const gamma = await main().findByRole("alert", {}, { timeout: 4000 });
      const alpha = await main().findByRole("region", { name: "Project alpha" });
      return alpha.compareDocumentPosition(gamma) & Node.DOCUMENT_POSITION_FOLLOWING ? "alpha, gamma" : "gamma, alpha";
    };
    renderRecords();
    expect(await order()).toBe("alpha, gamma");
    cleanup();
    drivers = [{ session_id: "s-drv", slugs: ["driver"], last: [] }];
    renderRecords();
    expect(await order()).toBe("gamma, alpha");
  });

  it("counts the project of a session that a Driver directs as one with an open Driver", async () => {
    // The Driver's own project is another.
    directed = [{ session_id: "s-drv", driver: "s-other", said: null, said_at: null }];
    renderRecords();
    const alpha = await main().findByRole("region", { name: "Project alpha" });
    const gamma = await main().findByRole("alert", {}, { timeout: 4000 });
    await waitFor(() => expect(gamma.compareDocumentPosition(alpha) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy());
  });

  it("lists the dated entries under the scopes they can replace, the last of the file first", async () => {
    focusOfAlpha = [FOCUS, ...Array.from({ length: DATED_SHOWN + 2 }, (_, i) => `## Entry ${i} (2026-12-${10 + i})\n⛔ bound ${i}`)].join("\n");
    renderRecords();
    const alpha = within(await main().findByRole("region", { name: "Project alpha" }));
    fireEvent.click(alpha.getByRole("button", { name: `alpha 2 scopes · ${DATED_SHOWN + 2} dated entries` }));
    expect(alpha.getByText(`${DATED_SHOWN + 2} dated entries below can replace what is said here.`)).toBeInTheDocument();
    const rows = () => alpha.getAllByRole("listitem").map((r) => r.textContent);
    // Its introduction, its two scopes, then the entries.
    expect(rows().slice(2, 5)).toEqual([
      "Watch the month end ",
      "Entry 11 (2026-12-21) 1 ⛔ line",
      "Entry 10 (2026-12-20) 1 ⛔ line",
    ]);
    expect(rows()).toHaveLength(3 + DATED_SHOWN);
    fireEvent.click(alpha.getByRole("button", { name: "2 earlier" }));
    expect(rows().at(-1)).toBe("Entry 0 (2026-12-10) 1 ⛔ line");
    expect(alpha.queryByRole("button", { name: /earlier/ })).toBeNull();
  });

  // Drivers append to the file all day, and two entries may share a heading.
  it("keeps the entry he has open when the file gains another", async () => {
    let changed = (_: unknown) => {};
    vi.mocked(listen).mockImplementation(async (name, cb) => {
      if (name === "cl:changed") changed = (payload) => cb({ event: name, id: 0, payload } as never);
      return () => {};
    });
    const entry = (text: string) => `\n## Entry (2026-12-10)\n${text}`;
    focusOfAlpha = FOCUS + entry("the first") + entry("the second");
    renderRecords();
    const alpha = within(await main().findByRole("region", { name: "Project alpha" }));
    fireEvent.click(alpha.getByRole("button", { name: "alpha 2 scopes · 2 dated entries" }));
    fireEvent.click(alpha.getAllByRole("button", { name: "Entry (2026-12-10)" })[0]!);
    expect(alpha.getByText("the second")).toBeInTheDocument();
    focusOfAlpha += entry("the third");
    changed({ project: "alpha" });
    expect(await alpha.findByRole("button", { name: "alpha 2 scopes · 3 dated entries" })).toBeInTheDocument();
    expect(alpha.getByText("the second")).toBeInTheDocument();
    expect(alpha.queryByText("the third")).toBeNull();
    expect(alpha.getAllByRole("button", { name: "Entry (2026-12-10)" }).map((b) => b.getAttribute("aria-expanded"))).toEqual(
      ["false", "true", "false"],
    );
  });

  it("draws the beginning of a very long scope, and the rest of it when asked", async () => {
    focusOfAlpha = `# FOCUS\n## Long\n${"word ".repeat(NEWEST_CHARS / 5)}\n\nIts last line.`;
    renderRecords();
    const alpha = within(await main().findByRole("region", { name: "Project alpha" }));
    fireEvent.click(alpha.getByRole("button", { name: "alpha 1 scope" }));
    fireEvent.click(alpha.getByRole("button", { name: "Long" }));
    expect(alpha.queryByText("Its last line.")).toBeNull();
    fireEvent.click(alpha.getByRole("button", { name: "Show the rest of it" }));
    expect(alpha.getByText("Its last line.")).toBeInTheDocument();
    expect(alpha.queryByRole("button", { name: "Show the rest of it" })).toBeNull();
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

  it("steps with J and K through one part of the page", async () => {
    renderRecords();
    const tasks = await within(await main().findByRole("region", { name: "Tasks of alpha" })).findByRole("button");
    const session = await main().findByRole("link", { name: /^closed 1/ });
    const key = (k: string) => fireEvent.keyDown(document.activeElement!, { key: k });
    tasks.focus();
    key("j");
    expect(tasks).toHaveFocus();
    session.focus();
    key("k");
    expect(document.activeElement).toHaveTextContent(/^closed 0/);
    key("k");
    expect(session).toHaveFocus();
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
