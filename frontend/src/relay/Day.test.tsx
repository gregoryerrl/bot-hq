import { fireEvent, render, screen, waitFor, within, renderHook } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { useSettlements } from "../components/TakenOff";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen, type Event, type EventCallback } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import { dayStart } from "./Day";
import { journalTarget } from "./Journal";
import RelayApp from "./RelayApp";
import { forgetLists } from "./useKeptScroll";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
let trusted = false;
vi.mock("./byHand", () => ({ byHand: () => trusted }));
let taken: unknown[];
const handlers = new Map<string, ((payload: unknown) => void)[]>();
const fire = (event: string, payload: unknown) => handlers.get(event)?.forEach((h) => h(payload));
const session = (id: string, title: string) => ({
  id,
  title,
  archived: false,
  closed_at: null,
  created_at: "2026-12-21T10:00:00Z",
  last_message: null,
  last_author: null,
});
const event = (id: number, kind: string, detail: string | null, session_id = "s-1") => ({
  id,
  at: "2026-12-21T11:00:00Z",
  session_id,
  kind,
  agent: "hands",
  ref_id: kind === "gate_parked" ? "g-1" : null,
  detail,
  source_session: null,
  source_slug: null,
});
const page = (over: Record<string, unknown>) => ({
  events: [],
  next_before_id: null,
  truncated: false,
  withheld: 0,
  ...over,
});
const doc = (id: number, slug: string) => ({
  id,
  session_id: "s-1",
  title: "fix the parser",
  slug,
  updated_at: "2026-12-21T12:00:00Z",
  done: false,
  first_line: `the first line of ${slug}`,
});

/** Where the first page of open documents ends. */
const CURSOR = { updated_at: "2026-12-21T12:00:00Z", id: 7 };

let last: unknown;
let journalCalls: Record<string, unknown>[];
let journalRows: unknown[] | null;
let itemCalls: Record<string, unknown>[];
const itemNames: Record<number, string> = { 3: "settled-doc", 9: "deploy-command" };
let doneIds: number[];
let doneFails: boolean;
const question = (session_id: string, choice_id: string, prompt: string) => ({
  id: 1,
  session_id,
  choice_id,
  agent: "driver",
  kind: "choice",
  prompt,
  options: ["A", "B"],
  status: "pending",
  asked_at: "2026-12-21T10:00:00Z",
  review_state: "not_applicable",
});
const project = (name: string, driver: string, worked: boolean) => ({
  name,
  registered: true,
  driver_session_id: driver,
  driver_worked: worked,
});
let tray: unknown[];
let opened: unknown[];
let titleOfOne: string;
let projects: unknown[];
let lost: string | null;

beforeEach(() => {
  forgetLists();
  trusted = false;
  taken = [];
  opened = [];
  titleOfOne = "fix the parser";
  projects = [project("alpha", "s-drv", true)];
  lost = null;
  tray = [question("s-drv", "c-drv", "Which slice next?")];
  doneIds = [];
  doneFails = false;
  last = { session_id: "s-1", at: "2026-12-21T10:30:00Z" };
  journalCalls = [];
  journalRows = null;
  itemCalls = [];
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    if (command === lost) throw { kind: "Unknown", message: "no answer" };
    switch (command) {
      case "list_settled_documents":
        return taken;
      case "put_document_back":
        taken = [];
        return null;
      case "list_sessions":
        return [session("s-drv", "alpha driver"), session("s-1", titleOfOne), ...opened];
      case "list_closed_sessions":
        return [{ ...session("s-old", "the closed one"), closed_at: "2026-12-21T11:30:00Z" }];
      case "list_session_participants":
        return [
          { id: 1, slug: "hands", role_display_name: "HANDS", model_display_name: "Test Model", turn_position: 0, participation_mode: "active", color: null, label: null, enabled: true },
        ];
      case "get_last_user_activity":
        return last;
      case "list_control_events":
        journalCalls.push(a);
        if (journalRows) return page({ events: journalRows });
        // The first page read a whole page but shows two rows: the rest were
        // watch rows, withheld. Older ones follow all the same.
        if (a["beforeId"] === 91)
          return page({
            events: [event(42, "journal_gap", "12 dropped", "*"), event(41, "native_turn_end", "run 3", "native:alpha")],
          });
        return page({
          events: [event(140, "turn_end", null), event(139, "gate_parked", "push the branch\nsecond line kept")],
          next_before_id: 91,
          withheld: 48,
        });
      case "list_action_items": {
        // Day's own pages; the radio reads its stations' in one go.
        if (a["limit"] === null) itemCalls.push(a);
        // `open_count` is of every page, whichever page or state was asked for.
        const counts = { next: null, open_count: doneIds.includes(9) ? 0 : 2, done_count: doneIds.length };
        if (a["done"]) return { ...counts, items: doneIds.map((id) => ({ ...doc(id, itemNames[id]), done: true })) };
        if (a["before"]) return { ...counts, items: [doc(5, "older-doc")] };
        return doneIds.includes(9)
          ? { ...counts, items: [] }
          : { ...counts, items: [doc(9, "deploy-command")], next: CURSOR };
      }
      case "read_action_item":
        return { updated_at: "2026-12-21T12:00:00Z", body: `the whole of document ${a["id"]}` };
      case "set_action_item_done":
        if (doneFails) throw { kind: "Unknown", message: "document 9 is no FOR YOU document any more" };
        doneIds = a["done"] ? [...doneIds, a["id"] as number] : doneIds.filter((id) => id !== a["id"]);
        return null;
      case "list_controller_sessions":
        return [{ session_id: "s-drv", slugs: ["driver"], last: [] }];
      case "get_session_project_info":
        if (a["sessionId"] === "s-new") return new Promise(() => {});
        return { project: a["sessionId"] === "s-loose" ? null : a["sessionId"] === "s-beta" ? "beta" : "alpha", provenance: "explicit" };
      case "list_projects":
        return projects;
      case "list_pending_tray":
        return tray;
      case "native_projects":
        return [];
      case "session_doc_list":
        return [];
    }
    if (command.startsWith("list_")) return [];
    return null;
  });
  handlers.clear();
  vi.mocked(listen).mockReset();
  vi.mocked(listen).mockImplementation(async (name: string, cb: EventCallback<unknown>) => {
    const list = handlers.get(name) ?? [];
    list.push((payload) => cb({ event: name, id: 0, payload } as Event<unknown>));
    handlers.set(name, list);
    return () => {};
  });
});

function renderDay() {
  const router = createMemoryRouter(
    [
      {
        path: "relay/*",
        element: <RelayApp classicPages={[{ path: "sessions/:id", element: <p>a hosted session</p> }]} />,
      },
    ],
    { initialEntries: ["/relay/day"] },
  );
  render(
    <Providers>
      <RouterProvider router={router} />
    </Providers>,
  );
  return router;
}

const main = () => within(screen.getByRole("main"));

describe("dayStart", () => {
  it("goes back to the last words, over the whole journal when none, or hours back from the pick", () => {
    expect(dayStart("words", { session_id: "s", at: "2026-12-21T10:30:00Z" }, 0)).toEqual({
      sinceAt: "2026-12-21T10:30:00Z",
    });
    expect(dayStart("words", null, 0)).toEqual({ sinceAt: null });
    const at = Date.parse("2026-12-22T04:00:00Z");
    expect(dayStart(4, null, at)).toEqual({ sinceAt: "2026-12-22T00:00:00.000Z" });
  });
});

describe("journalTarget", () => {
  const titleOf = (id: string) => (id === "s-1" ? "fix the parser" : undefined);
  it("links a session, a native project's planner, and nothing for the journal's markers", () => {
    expect(journalTarget("s-1", titleOf)).toEqual({ to: "/relay/sessions/s-1", text: "fix the parser" });
    expect(journalTarget("native:alpha", titleOf)).toEqual({ to: "/relay/classic/projects/alpha", text: "planner · alpha" });
    expect(journalTarget("*", titleOf)).toEqual({ to: null, text: "the journal" });
    expect(journalTarget("account:~/.claude-work", titleOf)).toEqual({ to: null, text: "account · ~/.claude-work" });
  });
});

const openJournal = async () =>
  fireEvent.click(await main().findByRole("button", { name: "Show what happened, row by row" }));

describe("Day", () => {
  it("keeps its own read of the taken-off documents, and not the one the panes share", async () => {
    const client = new QueryClient();
    const wrapper = ({ children }: { children: ReactNode }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>;
    renderHook(() => [useSettlements(), useSettlements(true)], { wrapper });
    const reads = client.getQueryCache().findAll({ queryKey: ["list_settled_documents"] });
    await waitFor(() => expect(reads.every((q) => q.state.status === "success")).toBe(true));
    expect(reads.map((q) => q.gcTime)).toEqual([5 * 60_000, Infinity]);
    client.clear();
  });

  it("releases Put Back after its own refresh while another session keeps writing", async () => {
    const row = { ...doc(4, "posted"), audit_id: 37, source_slug: "lead", source_session: "sample",
      at: new Date().toISOString(), expires_at: new Date(Date.now() + 60000).toISOString() };
    const remaining = { ...row, id: 5, slug: "another", audit_id: 38 };
    taken = [row, remaining];
    renderDay();
    fireEvent.click(await main().findByRole("button", { name: "Taken off · 2" }));
    const original = mockInvoke.getMockImplementation()!;
    let pass = 0;
    let release!: () => void;
    const pending = new Promise<void>((resolve) => { release = resolve; });
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd !== "list_settled_documents") return original(cmd, args);
      if (++pass === 1) fire("session:doc_changed", { session_id: "elsewhere" });
      else await pending;
      return [remaining];
    });
    trusted = true;
    fireEvent.click(main().getByRole("button", { name: "Put it back: posted" }));
    try {
      await waitFor(() => expect(pass).toBe(2));
      await waitFor(() => expect(main().getByRole("button", { name: "Put it back: another" })).toBeEnabled(),
        { timeout: 700 });
    } finally {
      release();
    }
  });

  it("keeps settlements apart from Done and requires an aimed human press to put one back", async () => {
    const row = { ...doc(4, "posted"), audit_id: 37, source_session: "s-drv", source_slug: "lead",
      why: "already sent.", at: new Date().toISOString(), expires_at: new Date(Date.now() + 60000).toISOString() };
    taken = [row, { ...row, id: 6, slug: "old", expires_at: new Date(0).toISOString() }];
    renderDay();
    const fold = await main().findByRole("button", { name: "Taken off · 1" });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    expect(main().getByRole("heading", { name: "For you · 2 open, the newest 1 shown" })).toBeInTheDocument();
    const done = main().getByRole("button", { name: "Done: deploy-command" });
    expect(fold.compareDocumentPosition(done) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    fireEvent.mouseMove(window, { clientX: 10, clientY: 10 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 100 });
    fireEvent.click(fold);
    expect(main().getByText(/Taken off by/).textContent).toBe("Taken off by the Driver “alpha driver” — already sent.");
    fireEvent.click(done, { detail: 1, clientX: 300, clientY: 100 });
    expect(mockInvoke).not.toHaveBeenCalledWith("set_action_item_done", expect.anything());
    fireEvent.mouseMove(window, { clientX: 300, clientY: 140 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 170 });
    fireEvent.click(fold);
    fireEvent.click(fold);
    const put = main().getByRole("button", { name: "Put it back: posted" });
    fireEvent.click(put);
    expect(mockInvoke).not.toHaveBeenCalledWith("put_document_back", expect.anything());
    trusted = true;
    fireEvent.click(put, { detail: 1, clientX: 300, clientY: 100 });
    expect(main().getByText("Move the mouse first")).toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith("put_document_back", expect.anything());
    fireEvent.mouseMove(window, { clientX: 300, clientY: 120 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 150 });
    fireEvent.click(put, { detail: 1, clientX: 300, clientY: 150 });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("put_document_back", { id: 4, auditId: 37 }));
    await waitFor(() => expect(fold).not.toBeInTheDocument());
  });

  it("puts the projects' cards and his list before the journal, and reads no journal until it is opened", async () => {
    renderDay();
    await main().findByRole("listitem", { name: "Project alpha" });
    await main().findByRole("heading", { name: "For you · 2 open, the newest 1 shown" });
    expect(main().getAllByRole("heading", { level: 3 }).map((h) => h.textContent)).toEqual([
      "Projects",
      "For you · 2 open, the newest 1 shown",
      "The journal",
    ]);
    expect(journalCalls).toEqual([]);
    await openJournal();
    await waitFor(() => expect(journalCalls).toHaveLength(1));
  });

  it("reads the journal since the last words and shows its rows whole", async () => {
    renderDay();
    await openJournal();
    expect(await main().findByText(/Shown: Since your last words, .* in fix the parser\./)).toBeInTheDocument();
    const rows = within(await main().findByRole("list", { name: "Journal rows" }));
    expect(rows.getByText(/push the branch\s+second line kept/)).toBeInTheDocument();
    // The raw kind and reference stand on the hover, not in the row.
    expect(rows.queryByText("g-1")).toBeNull();
    expect(rows.getByTitle("gate_parked · g-1")).toHaveTextContent("gate_parked");
    expect(journalCalls[0]).toEqual({ sinceAt: "2026-12-21T10:30:00Z", beforeId: null, limit: 50 });
    const kinds = within(main().getByRole("region", { name: "Journal rows: counts by kind" }));
    expect(kinds.getByText(/over the 2 rows read so far/)).toBeInTheDocument();
    expect(kinds.getByText(/48 watch rows withheld/)).toBeInTheDocument();
  });

  it("folds routine rows, and names a participant and a closed session as the rest of Relay does", async () => {
    journalRows = [
      event(150, "activity", "awaiting_user"),
      event(149, "message", "system_notice"),
      event(148, "halt_declared", "done with the slice", "s-old"),
      event(147, "for_driver", "READY, the first part"),
    ];
    renderDay();
    await openJournal();
    const rows = within(await main().findByRole("list", { name: "Journal rows" }));
    expect(await rows.findByRole("link", { name: "the closed one" })).toHaveAttribute("href", "/relay/sessions/s-old");
    // The halt and the line for the Driver, each by its writer.
    expect(await rows.findAllByText("by HANDS · Test Model")).toHaveLength(2);
    expect(rows.getByText("line for its Driver")).toBeInTheDocument();
    expect(rows.queryByText(/awaiting_user|system_notice/)).toBeNull();
    const fold = rows.getByRole("button", { name: "2 routine rows activity 1 · message 1" });
    expect(fold).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(fold);
    expect(rows.getByText("waiting at a halt or a card")).toBeInTheDocument();
    expect(rows.getByText("notice of bot-hq")).toBeInTheDocument();
    fireEvent.click(fold);
    expect(rows.queryByText("notice of bot-hq")).toBeNull();
  });

  it("offers older rows while the backend says there are some, whatever the page showed", async () => {
    renderDay();
    await openJournal();
    fireEvent.click(await main().findByRole("button", { name: "Older rows" }));
    expect(await main().findByText(/over the 4 rows read so far/)).toBeInTheDocument();
    expect(journalCalls[1]).toEqual({ sinceAt: "2026-12-21T10:30:00Z", beforeId: 91, limit: 50 });
    expect(main().queryByRole("button", { name: "Older rows" })).toBeNull();
    const rows = within(main().getByRole("list", { name: "Journal rows" }));
    expect(rows.getAllByRole("link", { name: "fix the parser" })[0]).toHaveAttribute("href", "/relay/sessions/s-1");
    expect(rows.getByRole("link", { name: "planner · alpha" })).toHaveAttribute("href", "/relay/classic/projects/alpha");
    expect(rows.getByText("the journal").closest("a")).toBeNull();
  });

  it("reads a fixed span back from the moment it is picked, and says so", async () => {
    renderDay();
    await openJournal();
    await main().findByRole("list", { name: "Journal rows" });
    const before = Date.now();
    fireEvent.click(main().getByRole("button", { name: "4 h" }));
    expect(await main().findByText(/Shown: The last 4 hours, since/)).toBeInTheDocument();
    await waitFor(() => expect(journalCalls.length).toBeGreaterThan(1));
    const at = Date.parse(journalCalls[journalCalls.length - 1]["sinceAt"] as string);
    expect(at).toBeGreaterThanOrEqual(before - 4 * 3_600_000);
    expect(at).toBeLessThanOrEqual(Date.now() - 4 * 3_600_000);
  });

  it("reads the whole journal when no words are on record", async () => {
    last = null;
    renderDay();
    await openJournal();
    expect(await main().findByText(/No words of yours on record/)).toBeInTheDocument();
    await waitFor(() => expect(journalCalls[0]).toEqual({ sinceAt: null, beforeId: null, limit: 50 }));
  });

  it("opens a document in place, whole, and leads to its session's page", async () => {
    const router = renderDay();
    const row = await main().findByRole("button", { name: /^deploy-command/, expanded: false });
    expect(row).toHaveTextContent("the first line of deploy-command");
    expect(row.querySelector(".rl-docname time")).toBeInTheDocument();
    expect(row.querySelector(".rl-source")).toHaveTextContent("fix the parser");
    fireEvent.click(row);
    const open = within(await main().findByRole("region", { name: "deploy-command" }));
    expect(await open.findByText("the whole of document 9")).toBeInTheDocument();
    expect(router.state.location.pathname).toBe("/relay/day");
    fireEvent.click(open.getByRole("link", { name: "its session's page" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/sessions/s-1"));
    expect(router.state.location.search).toBe("?doc=deploy-command");
  });

  it("says one number of open documents, on the tab, over the list and on the Desk", async () => {
    const router = renderDay();
    // The first page ends before the last one: the number of all stands there too.
    expect(await main().findByRole("heading", { name: "For you · 2 open, the newest 1 shown" })).toBeInTheDocument();
    const tab = within(screen.getByRole("navigation", { name: "Relay pages" }));
    expect(await tab.findByRole("link", { name: /^Waiting for you: .*2 documents$/ })).toBeInTheDocument();
    fireEvent.click(tab.getByRole("link", { name: "Desk" }));
    const line = within(await main().findByRole("navigation", { name: "What waits for you" }));
    expect(await line.findByRole("link", { name: "2 documents" })).toBeInTheDocument();
    fireEvent.click(tab.getByRole("link", { name: /^Day/ }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/day"));
    // None left: the number goes, and is not said as a zero on the tab.
    fireEvent.click(await main().findByRole("button", { name: "Done: deploy-command" }));
    expect(await main().findByRole("heading", { name: "For you · 0 open" })).toBeInTheDocument();
    await waitFor(() => expect(tab.queryByRole("link", { name: /document/ })).toBeNull());
  });

  it("pages the FOR YOU documents back from the last one read", async () => {
    renderDay();
    expect(await main().findByText("deploy-command")).toBeInTheDocument();
    fireEvent.click(main().getByRole("button", { name: "Older documents" }));
    expect(await main().findByText("older-doc")).toBeInTheDocument();
    expect(main().getByRole("heading", { name: "For you · 2 open" })).toBeInTheDocument();
    expect(itemCalls).toEqual([
      { before: null, done: false, limit: null },
      { before: CURSOR, done: false, limit: null },
    ]);
    expect(main().queryByRole("button", { name: "Older documents" })).not.toBeInTheDocument();
  });

  it("marks an item done, keeps the done ones behind their count, and takes one back", async () => {
    doneIds = [3];
    renderDay();
    fireEvent.click(await main().findByRole("button", { name: "Done: deploy-command" }));
    expect(await main().findByText("No open FOR YOU documents.")).toBeInTheDocument();
    expect(mockInvoke).toHaveBeenCalledWith("set_action_item_done", { id: 9, done: true, read: "2026-12-21T12:00:00Z" });
    // The done ones are not read until they are asked for.
    expect(itemCalls.every((c) => c["done"] === false)).toBe(true);
    const toggle = await main().findByRole("button", { name: "Done · 2" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    fireEvent.click(toggle);
    fireEvent.click(await main().findByRole("button", { name: "Not done: deploy-command" }));
    expect(await main().findByRole("button", { name: "Done: deploy-command" })).toBeInTheDocument();
    expect(mockInvoke).toHaveBeenCalledWith("set_action_item_done", { id: 9, done: false });
    expect(await main().findByRole("button", { name: "Done · 1" })).toHaveAttribute("aria-expanded", "true");
    expect(main().getByRole("button", { name: "Not done: settled-doc" })).toBeInTheDocument();
  });

  // The projects' cards stand above his documents: one that comes moves them.
  it("marks nothing done by a still mouse once a card above has come", async () => {
    renderDay();
    const done = await main().findByRole("button", { name: "Done: deploy-command" });
    let y = 100;
    const move = () => {
      fireEvent.mouseMove(window, { clientX: 300, clientY: (y += 50) });
      fireEvent.mouseMove(window, { clientX: 300, clientY: (y += 50) });
    };
    move();
    tray = [...tray, question("s-1", "c-1", "Which parser?")];
    fire("session:pending_choice", { session_id: "s-1", choice_id: "c-1", question: "A question." });
    await main().findByText("Which parser?");
    fireEvent.click(done, { detail: 1, clientX: 300, clientY: y });
    expect(main().getByText("Move the mouse first")).toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith("set_action_item_done", expect.anything());
    move();
    fireEvent.click(done, { detail: 1, clientX: 300, clientY: y });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("set_action_item_done", expect.objectContaining({ id: 9, done: true })));
  });

  it.each([
    ["a card above says more", () => {
      tray = tray.map((t) => ({ ...(t as object), prompt: "Which slice next, of all those that are left to do?" }));
      fire("session:pending_choice", { session_id: "s-drv", choice_id: "c-drv", question: "A question." });
      return waitFor(() => expect(main().getAllByText(/of all those that are left/).length).toBeGreaterThan(0));
    }],
    ["the session a card above names has another title", () => {
      titleOfOne = "a much longer title than it had";
      fire("session:list_changed", {});
      return main().findByText(/a much longer title/);
    }],
    ["the cards above are being read anew", () => {
      opened = [session("s-new", "a new one")];
      fire("session:created", { id: "s-new" });
      return waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("get_session_project_info", { sessionId: "s-new" }));
    }],
  ])("marks nothing done by a still mouse once %s", async (_, change) => {
    tray = [...tray, question("s-1", "c-1", "Which parser?")];
    renderDay();
    const done = await main().findByRole("button", { name: "Done: deploy-command" });
    await main().findByText("Which parser?");
    await main().findByRole("heading", { name: /^For you/ });
    const move = () => [50, 100, 150].forEach((y) => fireEvent.mouseMove(window, { clientX: 300, clientY: y }));
    move();
    await change();
    fireEvent.click(done, { detail: 1, clientX: 300, clientY: 150 });
    expect(main().getByText("Move the mouse first")).toBeInTheDocument();
    expect(mockInvoke).not.toHaveBeenCalledWith("set_action_item_done", expect.anything());
  });

  it("says so when an item could not be marked, and leaves it where it is", async () => {
    doneFails = true;
    renderDay();
    fireEvent.click(await main().findByRole("button", { name: "Done: deploy-command" }));
    expect(await main().findByRole("alert")).toHaveTextContent(
      "Could not mark deploy-command: document 9 is no FOR YOU document any more",
    );
    expect(main().getByRole("button", { name: "Done: deploy-command" })).toBeEnabled();
    expect(main().queryByRole("button", { name: /^Done · / })).toBeNull();
  });

  it("re-reads the FOR YOU documents when a document changes or a session closes", async () => {
    renderDay();
    expect(await main().findByText("deploy-command")).toBeInTheDocument();
    expect(itemCalls).toHaveLength(1);
    fire("session:doc_changed", { session_id: "s-1", slug: "deploy-command" });
    await waitFor(() => expect(itemCalls).toHaveLength(2));
    fire("session:closed", { session_id: "s-1" });
    await waitFor(() => expect(itemCalls).toHaveLength(3));
  });

  it("lists a project's open cards and leads to its Driver's Log", async () => {
    const router = renderDay();
    const driver = within(await main().findByRole("listitem", { name: "Project alpha" }));
    // The Driver's own card names no session: the project does.
    expect(await driver.findByRole("button", { name: /^Question · 2 options\s*Which slice next\?$/ })).toBeInTheDocument();
    fireEvent.click(driver.getByRole("link", { name: "Open its Log" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/projects/alpha/log"));
    fireEvent.click(await screen.findByRole("link", { name: "Back to Day" }));
    expect(await main().findByRole("listitem", { name: "Project alpha" })).toBeInTheDocument();
  });

  it("opens a card in its project's Queue", async () => {
    const router = renderDay();
    const driver = within(await main().findByRole("listitem", { name: "Project alpha" }));
    fireEvent.click(await driver.findByRole("button", { name: /Which slice next\?$/ }));
    expect(await screen.findByRole("region", { name: /^Question from/ })).toBeInTheDocument();
    expect(router.state.location).toMatchObject({ pathname: "/relay/projects/alpha/queue", search: "?card=c-drv" });
  });

  it("says on a card's row that only the user may answer it", async () => {
    tray = [{ ...question("s-1", "c-1", "Which slice next?"), user_only_reason: "it spends money" }];
    renderDay();
    const driver = within(await main().findByRole("listitem", { name: "Project alpha" }));
    expect(driver.getByRole("button", { name: /^Question · 2 options · only you · fix the parser\s*Which slice next\?$/ })).toBeInTheDocument();
  });

  it("counts the card of a session under a Driver, and names that session", async () => {
    tray = [question("s-1", "c-1", "Which slice next?")];
    renderDay();
    const driver = within(await main().findByRole("listitem", { name: "Project alpha" }));
    expect(driver.getByRole("button", { name: /^Question · 2 options · fix the parser\s*Which slice next\?$/ })).toBeInTheDocument();
    expect(driver.queryByText(/^No open cards/)).toBeNull();
    // One more session opens, its project not read yet: the list stands.
    opened = [session("s-new", "a new one")];
    fire("session:created", { id: "s-new" });
    await waitFor(() => expect(mockInvoke).toHaveBeenCalledWith("get_session_project_info", { sessionId: "s-new" }));
    expect(main().queryByText("Reading the projects…")).toBeNull();
    expect(main().getByRole("listitem", { name: "Project alpha" })).toBeInTheDocument();
  });

  it("leaves out a project whose Driver never worked until a card waits in it", async () => {
    projects = [project("alpha", "s-drv", true), project("beta", "s-beta", false)];
    opened = [session("s-beta", "beta driver")];
    renderDay();
    await main().findByText("Which slice next?");
    expect(main().queryByRole("listitem", { name: "Project beta" })).toBeNull();
    tray = [question("s-beta", "c-beta", "Which shape?")];
    fire("session:pending_choice", { session_id: "s-beta", choice_id: "c-beta", question: "A question." });
    const beta = within(await main().findByRole("listitem", { name: "Project beta" }));
    expect(beta.getByRole("button", { name: /Which shape\?$/ })).toBeInTheDocument();
    // The one that worked stays, with the way to its Log.
    const alpha = within(main().getByRole("listitem", { name: "Project alpha" }));
    expect(alpha.getByText("No open cards in this project.")).toBeInTheDocument();
    expect(alpha.getByRole("link", { name: "Open its Log" })).toBeInTheDocument();
    expect(main().getByText("Those whose Driver has worked, and those with an open card. Every project is on the Desk.")).toBeInTheDocument();
  });

  it("names the cards of sessions without a project, each opening where it can be answered", async () => {
    opened = [session("s-loose", "a loose one")];
    tray = [question("s-loose", "c-loose", "Which name?")];
    const router = renderDay();
    const none = within(await main().findByRole("listitem", { name: "No project" }));
    expect(none.queryByRole("link")).toBeNull();
    fireEvent.click(none.getByRole("button", { name: /a loose one\s*Which name\?$/ }));
    expect(await screen.findByRole("region", { name: /^Question from/ })).toBeInTheDocument();
    expect(router.state.location.search).toBe("?card=c-loose");
  });

  it("says what gave no answer, and calls no project free of cards on it", async () => {
    tray = [];
    renderDay();
    await main().findByText("No open cards in this project.");
    // The next read of the cards fails: what stood before is no proof of now.
    lost = "list_pending_tray";
    fire("session:pending_choice", { session_id: "s-1", choice_id: "c-1", question: "A question." });
    expect(await main().findByText(/^No answer from .*What is shown can be short or old\./)).toBeInTheDocument();
    expect(main().queryByText("No open cards in this project.")).toBeNull();
    expect(main().getByText("No open card that could be read.")).toBeInTheDocument();
  });

  it("says that a Driver asked for is not open rather than open another", async () => {
    const router = createMemoryRouter([{ path: "relay/*", element: <RelayApp classicPages={[]} /> }], {
      initialEntries: ["/relay?radio=s-gone&pane=log"],
    });
    render(
      <Providers>
        <RouterProvider router={router} />
      </Providers>,
    );
    // No project's Driver: its own page says what is on record of it.
    await waitFor(() => expect(router.state.location.pathname).toBe("/relay/sessions/s-gone"));
    expect(screen.queryByLabelText("Message this Driver")).toBeNull();
  });
});
