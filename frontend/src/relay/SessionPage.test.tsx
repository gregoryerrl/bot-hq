import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Providers } from "../Providers";
import { useActivityStore } from "../stores/activity";
import { useChatStore } from "../stores/chat";
import { useHealthStore } from "../stores/health";
import RelayApp from "./RelayApp";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));

const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);
const calls = (command: string) => mockInvoke.mock.calls.filter(([c]) => c === command);

const tray = (choice_id: string, kind: string, prompt: string, extra: Record<string, unknown> = {}) => ({
  id: 1,
  session_id: "s-1",
  choice_id,
  agent: "hands",
  kind,
  prompt,
  options: kind === "approval" ? ["Approve", "Reject"] : ["Yes", "No"],
  status: "pending",
  asked_at: new Date().toISOString(),
  command_text: kind === "approval" ? "git push" : null,
  review_state: "not_applicable",
  ...extra,
});

let closedAt: string | null;
let rows: unknown[];
let trayRead: "ok" | "pending" | "fail";
let staleOnce: boolean;
let phaseRefusal: string | null;
let phaseNow: string;
let docs: import("../lib/bindings").SessionDocumentView[];
let findings: unknown[];
let halts: unknown[];
const BODY_FILE_GATE = "gh issue comment 5 --body-file /tmp/x.md";

beforeEach(() => {
  useActivityStore.setState(useActivityStore.getInitialState());
  useHealthStore.setState(useHealthStore.getInitialState());
  useChatStore.setState(useChatStore.getInitialState());
  closedAt = null;
  rows = [];
  trayRead = "ok";
  staleOnce = false;
  phaseRefusal = null;
  phaseNow = "apply";
  docs = [];
  findings = [];
  halts = [];
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    switch (command) {
      case "get_session":
        return a["sessionId"] === "s-1" || a["sessionId"] === "s-2"
          ? {
              id: a["sessionId"],
              title: a["sessionId"] === "s-1" ? "fix the parser #7" : "fix the lexer #8",
              working_repo_path: null,
              base_repo_path: null,
              archived: closedAt !== null,
              created_at: "2026-12-21T10:00:00Z",
              closed_at: closedAt,
            }
          : null;
      case "get_session_project_info":
        return { project: "alpha", provenance: "explicit" };
      case "get_session_phase":
        return phaseNow;
      case "list_session_tray":
        if (trayRead === "pending") return new Promise(() => {});
        if (trayRead === "fail") throw { kind: "DbError", message: "unreadable" };
        return rows;
      case "read_workspace_file":
        return { path: a["path"], content: "the body to publish", truncated: false, bytes: 19 };
      case "list_pending_tray":
        return rows;
      case "list_session_participants":
        return [
          { id: 1, slug: "hands", role_display_name: "HANDS", model_display_name: "Model A", turn_position: 0, participation_mode: "active", enabled: true, color: null, label: null },
          { id: 2, slug: "eyes", role_display_name: "EYES", model_display_name: "Model B", turn_position: 1, participation_mode: "on_mention", enabled: true, color: null, label: null },
        ];
      case "session_doc_list":
        return docs.filter((d) => !/@\d+$/.test(d.slug)).map(({ body, ...d }) => ({ ...d, bytes: body.length }));
      case "session_doc_read":
        return docs.find((d) => d.slug === a["slug"]) ?? null;
      case "list_session_findings":
        return findings;
      case "get_session_halt":
        return halts[0] ?? null;
      case "list_session_halts":
        return halts;
      case "cl_index_search":
      case "get_session_messages":
        return [];
      case "advance_session_phase":
        if (phaseRefusal) throw { kind: "Conflict", message: phaseRefusal };
        return null;
      case "resolve_choice":
        if (staleOnce && !a["confirmStale"]) {
          return { kind: "needs_stale_confirm", command: BODY_FILE_GATE, asked_at: null };
        }
        return { kind: "resolved" };
    }
    if (command === "list_action_items") return { items: [], next: null, open_count: 0, done_count: 0 };
    if (command.startsWith("list_")) return [];
    return null;
  });
  mockListen.mockReset();
  mockListen.mockImplementation(async () => () => {});
});

function renderPage(path = "/relay/sessions/s-1") {
  const router = createMemoryRouter(
    [{ path: "relay/*", element: <RelayApp classicPages={[{ path: "sessions/:id", element: <p>a hosted session</p> }]} /> }],
    { initialEntries: [path] },
  );
  render(
    <Providers>
      <RouterProvider router={router} />
    </Providers>,
  );
  return router;
}

describe("Relay's session page", () => {
  it("draws the session's title, project, phase and roster, and links the classic page", async () => {
    renderPage();
    expect(await screen.findByRole("heading", { name: "fix the parser #7" })).toHaveAttribute("title", "fix the parser #7");
    expect(await screen.findByText("alpha")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Session phase" })).toHaveValue("apply"));
    const roster = await screen.findByRole("list", { name: "Who is in this session" });
    await waitFor(() => expect(within(roster).getByText("HANDS · Model A")).toBeInTheDocument());
    expect(within(roster).getByText("on mention")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "Open the classic page" })).toHaveAttribute(
      "href",
      "/relay/classic/sessions/s-1",
    );
    expect(screen.getByRole("button", { name: "Pause" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Close…" })).toBeInTheDocument();
    // What it waits on stands beside who is in it, not in a box of its own.
    expect(screen.getByText("No live activity read; it may not be running.")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Control" })).not.toBeInTheDocument();
  });

  it("names the phases in full and keeps the other documents in one menu, his own first", async () => {
    docs = [
      { id: 1, session_id: "s-1", slug: "apply", phase: "apply", kind: null, body: "what was applied", created_at: "2026-12-21T10:00:00Z", updated_at: "2026-12-21T10:00:00Z" },
      { id: 2, session_id: "s-1", slug: "notes", phase: null, kind: null, body: "some notes", created_at: "2026-12-21T10:01:00Z", updated_at: "2026-12-21T10:01:00Z" },
      { id: 3, session_id: "s-1", slug: "notes@1", phase: null, kind: null, body: "older notes", created_at: "2026-12-21T10:01:00Z", updated_at: "2026-12-21T10:01:00Z" },
      { id: 4, session_id: "s-1", slug: "letter", phase: null, kind: "user_action", body: "the letter to send", created_at: "2026-12-21T10:02:00Z", updated_at: "2026-12-21T10:02:00Z" },
    ];
    renderPage();
    const pane = await screen.findByRole("region", { name: "Documents" });
    expect(await within(pane).findByText("the letter to send")).toBeInTheDocument();
    for (const name of ["investigate", "plan", "apply", "verify"]) {
      expect(within(pane).getByRole("tab", { name })).toBeInTheDocument();
    }
    const menu = within(pane).getByRole("combobox", { name: "Other documents" });
    expect(within(menu).getAllByRole("option").map((o) => o.textContent)).toEqual([
      "Other documents (2) · 1 for you",
      "letter",
      "notes",
    ]);
    fireEvent.change(menu, { target: { value: "notes" } });
    expect(await within(pane).findByText("some notes")).toBeInTheDocument();
    expect(within(pane).getByRole("tab", { name: "apply" })).toHaveAttribute("aria-selected", "false");
    fireEvent.click(within(pane).getByRole("tab", { name: "apply" }));
    expect(await within(pane).findByText("what was applied")).toBeInTheDocument();
    expect(menu).toHaveValue("");
  });

  it("shows a linked document again when its link is followed again from another tab", async () => {
    docs = [
      { id: 1, session_id: "s-1", slug: "apply", phase: "apply", kind: null, body: "what was applied", created_at: "2026-12-21T10:00:00Z", updated_at: "2026-12-21T10:00:00Z" },
      { id: 2, session_id: "s-1", slug: "letter", phase: null, kind: "user_action", body: "the letter to send", created_at: "2026-12-21T10:02:00Z", updated_at: "2026-12-21T10:02:00Z" },
    ];
    const router = renderPage("/relay/sessions/s-1?doc=letter");
    const pane = await screen.findByRole("region", { name: "Documents" });
    expect(await within(pane).findByText("the letter to send")).toBeInTheDocument();
    fireEvent.click(within(pane).getByRole("tab", { name: "apply" }));
    expect(await within(pane).findByText("what was applied")).toBeInTheDocument();
    await act(() => router.navigate("/relay/sessions/s-1?doc=letter"));
    expect(await within(pane).findByText("the letter to send")).toBeInTheDocument();
  });

  it("says of a finding that stopped one card that it did, and counts it as no stop for commits", async () => {
    findings = [
      {
        id: 1, session_id: "s-1", finding_uid: "f-1", agent: "eyes", severity: "blocking", summary: "a wrong date",
        code_ref: null, status: "open", disposition_reason: null, disposed_by: null, raise_count: 1,
        reviewer_approved: false, created_at: "2026-12-21T10:00:00Z", updated_at: "2026-12-21T10:00:00Z",
        stopped_gate: "1a2b3c4d-0000-4000-8000-000000000000",
      },
    ];
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Stopped gate 1a2b3c4d" }));
    const item = await within(await screen.findByRole("dialog", { name: "Findings of this session" })).findByRole("listitem");
    expect(item).toHaveTextContent("Stopped gate 1a2b3c4d · open");
    expect(item).not.toHaveTextContent("Blocks the commit");
  });

  it("opens the findings behind their count, and answers none of them", async () => {
    const finding = (id: number, over: Record<string, unknown>) => ({
      id, session_id: "s-1", finding_uid: `f-${id}`, agent: "eyes", severity: "advisory", summary: `finding ${id}`,
      code_ref: null, status: "open", disposition_reason: null, disposed_by: null, raise_count: 1,
      reviewer_approved: false, created_at: "2026-12-21T10:00:00Z", updated_at: "2026-12-21T10:00:00Z", ...over,
    });
    findings = [
      finding(1, { status: "fixed", severity: "blocking", disposed_by: "hands", disposition_reason: "read once now" }),
      finding(2, { code_ref: "src/a.rs:8" }),
    ];
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "1 advisory open" }));
    const dialog = await screen.findByRole("dialog", { name: "Findings of this session" });
    const items = await within(dialog).findAllByRole("listitem");
    expect(items.map((li) => li.textContent)).toEqual([
      expect.stringContaining("finding 2"),
      expect.stringContaining("finding 1"),
    ]);
    expect(items[0]).toHaveTextContent("Advisory · open · EYES · Model B");
    expect(items[0]).toHaveTextContent("src/a.rs:8");
    expect(items[1]).toHaveTextContent("Blocks the commit · fixed");
    expect(items[1]).toHaveTextContent("HANDS · Model A answeredread once now");
    expect(within(dialog).getAllByRole("button")).toHaveLength(1);
    fireEvent.click(within(dialog).getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("opening it starts nothing: no respawn of the session", async () => {
    renderPage();
    await screen.findByRole("heading", { name: "fix the parser #7" });
    expect(calls("respawn_session")).toHaveLength(0);
  });

  it("sends the composer's message through broadcast_message", async () => {
    renderPage();
    const box = await screen.findByRole("textbox");
    fireEvent.change(box, { target: { value: "ship it" } });
    fireEvent.submit(box.closest("form")!);
    await waitFor(() =>
      expect(calls("broadcast_message")[0]?.[1]).toEqual({ sessionId: "s-1", text: "ship it" }),
    );
  });

  it("puts an approval in the composer's slot and answers it there", async () => {
    rows = [tray("c-a", "approval", "Push the branch?")];
    renderPage();
    const slot = await screen.findByLabelText("Approval");
    expect(screen.queryByPlaceholderText(/^Message/)).not.toBeInTheDocument();
    fireEvent.click(within(slot).getByRole("button", { name: /Approve/ }));
    await waitFor(() =>
      expect(calls("resolve_choice")[0]?.[1]).toEqual({ choiceId: "c-a", picked: "Approve", confirmStale: false }),
    );
  });

  it("shows a question as an open card beside the composer", async () => {
    rows = [tray("c-q", "choice", "Which slice next?")];
    renderPage();
    const cards = await screen.findByLabelText("Open cards");
    expect(within(cards).getByText("Which slice next?")).toBeInTheDocument();
    expect(await within(cards).findByText("HANDS · Model A")).toBeInTheDocument();
    expect(within(cards).queryByText(/fix the parser/)).toBeNull();
    // No line under it that only counts it.
    expect(screen.queryByText(/questions? in the tray/i)).toBeNull();
    // On its own page a card does not link back to the page.
    expect(within(cards).queryByRole("link", { name: "Open the session" })).not.toBeInTheDocument();
    expect(await screen.findByPlaceholderText(/^Message/)).toBeInTheDocument();
    // Drawn once: the documents pane does not open on the same card.
    expect(within(await screen.findByRole("region", { name: "Documents" })).getByRole("tab", { name: /Tray/ })).toHaveAttribute("aria-selected", "false");
  });

  it("says one answer to whose move it is: beside an open card a directed session's halt is only named", async () => {
    halts = [
      { session_id: "s-1", declared_by: "hands", reason: "r", declared_at: "2026-12-21T10:00:00Z", wake_at: null, driver: { session_id: "s-drv", held: false, cannot_be_woken: null } },
    ];
    rows = [tray("c-q", "choice", "Which slice next?")];
    renderPage();
    expect(await screen.findByText(/^1 open card waits for you\. Halted\./)).not.toHaveTextContent("its Driver's move");
    // Without the card it is its Driver's.
    rows = [];
    act(() => mockListen.mock.calls.filter(([e]) => e === "session:choice_resolved").forEach(([event, cb]) => cb({ event, id: 0, payload: { session_id: "s-1", choice_id: "c-q" } } as never)));
    expect(await screen.findByText(/^Halted · its Driver's move\./)).toBeInTheDocument();
  });

  it("draws one of several cards whole, and puts no other in its place when it is answered", async () => {
    rows = [tray("c-1", "choice", "Which slice next?"), tray("c-2", "choice", "Which colour?")];
    renderPage();
    const cards = within(await screen.findByLabelText("Open cards"));
    const first = cards.getByRole("region", { name: /^Question from/ });
    expect(first).toHaveTextContent("Which slice next?");
    expect(cards.getByRole("button", { name: /Which colour\?/ })).toBeInTheDocument();
    // What the reads after the answer say.
    rows = rows.slice(1);
    fireEvent.click(within(first).getByRole("button", { name: /Yes/ }));
    expect(await screen.findByText("Sent.")).toBeInTheDocument();
    expect(calls("send_user_response")).toHaveLength(1);
    expect(screen.queryByRole("region", { name: /^Question from/ })).toBeNull();
    // The next is the user's pick, and has the focus.
    fireEvent.click(screen.getByRole("button", { name: /Which colour\?/ }));
    expect(screen.getByRole("region", { name: /^Question from/ })).toHaveFocus();
    expect(screen.queryByText("Sent.")).toBeNull();
  });

  it("takes no click of a mouse that has not moved since what stands beside the card changed", async () => {
    rows = [tray("c-q", "choice", "Which slice next?"), tray("c-a", "approval", "Push the branch?")];
    renderPage();
    const question = await screen.findByRole("region", { name: /^Question from/ });
    const approval = await screen.findByRole("region", { name: /^Approval from/ });
    fireEvent.mouseMove(window, { clientX: 10, clientY: 10 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 700 });
    // The approval goes; the question comes down to where Approve was.
    rows = rows.slice(0, 1);
    fireEvent.click(within(approval).getByRole("button", { name: /^Approve/ }), { detail: 1, clientX: 300, clientY: 700 });
    await waitFor(() => expect(screen.queryByRole("region", { name: /^Approval from/ })).toBeNull());
    expect(calls("resolve_choice")).toHaveLength(1);
    const yes = within(question).getByRole("button", { name: /Yes/ });
    fireEvent.click(yes, { detail: 1, clientX: 300, clientY: 700 });
    fireEvent.mouseMove(window, { clientX: 303, clientY: 702 });
    fireEvent.click(yes, { detail: 1 });
    expect(calls("send_user_response")).toHaveLength(0);
    fireEvent.mouseMove(window, { clientX: 300, clientY: 730 });
    fireEvent.click(yes, { detail: 1 });
    await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
  });

  it("a closed session keeps its record, offers the classic Reopen and no composer or controls", async () => {
    closedAt = "2026-12-21T12:00:00Z";
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) => cmd === "get_session_runtime" ? Promise.resolve([]) : base(cmd, args));
    renderPage();
    const bar = await screen.findByRole("status", { name: "Session closed" });
    expect(screen.getByText("Phase: apply")).toBeInTheDocument();
    expect(screen.queryByText("not running")).toBeNull();
    expect(screen.queryByRole("combobox", { name: "Session phase" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Rename" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Pause" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Close…" })).not.toBeInTheDocument();
    expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
    fireEvent.click(within(bar).getByRole("button", { name: "Reopen" }));
    await waitFor(() => expect(calls("reopen_session")[0]?.[1]).toEqual({ sessionId: "s-1" }));
  });

  it("asks before it changes the phase, and says why when the change is refused", async () => {
    renderPage();
    const phase = await screen.findByRole("combobox", { name: "Session phase" });
    await waitFor(() => expect(phase).toHaveValue("apply"));
    const pick = () => fireEvent.change(phase, { target: { value: "verify" } });
    const ask = () => screen.getByRole("alertdialog", { name: "Change the phase" });

    pick();
    expect(phase).toHaveValue("apply");
    const stay = within(ask()).getByRole("button", { name: "Stay in apply" });
    expect(stay).toHaveFocus();
    fireEvent.click(stay);
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    expect(calls("advance_session_phase")).toHaveLength(0);

    pick();
    fireEvent.click(within(ask()).getByRole("button", { name: "Move it to verify" }));
    await waitFor(() => expect(calls("advance_session_phase")).toHaveLength(1));
    expect(calls("advance_session_phase")[0]?.[1]).toEqual({ sessionId: "s-1", target: "verify" });
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();

    phaseRefusal = "an approval gate is open";
    pick();
    fireEvent.click(within(ask()).getByRole("button", { name: "Move it to verify" }));
    expect(await screen.findByText("Phase not advanced: an approval gate is open")).toBeInTheDocument();
  });

  it("drops the phase question once a vote has moved the phase there", async () => {
    renderPage();
    const phase = await screen.findByRole("combobox", { name: "Session phase" });
    await waitFor(() => expect(phase).toHaveValue("apply"));
    fireEvent.change(phase, { target: { value: "verify" } });
    expect(screen.getByRole("alertdialog", { name: "Change the phase" })).toBeInTheDocument();
    const moveTo = async (value: string) => {
      phaseNow = value;
      const moved = mockListen.mock.calls.filter(([event]) => event === "session:phase_changed");
      act(() => moved.forEach(([event, cb]) => cb({ event, id: 0, payload: { session_id: "s-1" } } as never)));
      await waitFor(() => expect(phase).toHaveValue(value));
      expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    };
    await moveTo("verify");
    // The answered question does not come back with the next phase.
    await moveTo("plan");
  });

  it("shows an absent runtime on each enabled seat and follows its start", async () => {
    let reply = (_: unknown[]) => {};
    let runtimes: unknown[] | Promise<unknown[]> = new Promise(resolve => { reply = resolve; });
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) =>
      cmd === "get_session_runtime" ? Promise.resolve(runtimes) : base(cmd, args),
    );
    renderPage();
    const roster = within(await screen.findByRole("list", { name: "Who is in this session" }));
    expect(await roster.findByText("Turn unknown")).toBeInTheDocument();
    expect(roster.queryByText("not running")).toBeNull();
    act(() => {
      useHealthStore.setState({ bySession: { "s-1": { hands: "stalled" } } });
      reply([]);
    });
    await waitFor(() => expect(roster.getAllByText("not running")).toHaveLength(2));
    expect(roster.getByLabelText("HANDS · Model A not running")).toHaveClass("bg-muted");
    expect(roster.queryByText("Turn unknown")).toBeNull();
    expect(screen.queryByText(/No live activity read/)).toBeNull();
    runtimes = [{ session_id: "s-1", activity: "busy", slot0_busy: true }];
    act(() => {
      useHealthStore.setState({ bySession: {} });
      useActivityStore.getState().setActivity("s-1", "busy", { hands: true });
    });
    expect(await roster.findByText("working")).toBeInTheDocument();
    expect(roster.getByLabelText("HANDS · Model A running")).toHaveClass("bg-success");
    expect(roster.getByText("on mention")).toBeInTheDocument();
    expect(roster.queryByText("not running")).toBeNull();
  });

  it.each(["busy", "paused"])("uses a %s snapshot until a live activity event arrives", async activity => {
    let runtimes: unknown[] = [];
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) =>
      cmd === "get_session_runtime" ? Promise.resolve(runtimes) : base(cmd, args),
    );
    renderPage();
    const roster = within(await screen.findByRole("list", { name: "Who is in this session" }));
    await waitFor(() => expect(roster.getAllByText("not running")).toHaveLength(2));
    runtimes = [{ session_id: "s-1", activity, slot0_busy: activity === "busy" }];
    // Refresh the query alone, without seeding the activity store.
    act(() => useHealthStore.setState({ bySession: {} }));
    await waitFor(() => expect(roster.queryByText("not running")).toBeNull());
    expect(useActivityStore.getState().bySession["s-1"]).toBeUndefined();
    if (activity === "busy") expect(roster.getByText("working")).toBeInTheDocument();
    const head = within(document.querySelector<HTMLElement>(".rl-sesshead")!);
    expect(head.getByText(activity === "busy" ? "A turn is running." : "Paused.")).toBeInTheDocument();
    act(() => useActivityStore.getState().setActivity("s-1", "idle", { hands: false }));
    expect(await head.findByText("Idle.")).toBeInTheDocument();
  });

  it("shows the snapshot's working slot beside a question until live busy flags arrive", async () => {
    rows = [tray("pending", "choice", "Which view first?")];
    let runtimes: unknown[] = [];
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) =>
      cmd === "get_session_runtime" ? Promise.resolve(runtimes) : base(cmd, args),
    );
    renderPage();
    const roster = within(await screen.findByRole("list", { name: "Who is in this session" }));
    await waitFor(() => expect(roster.getAllByText("not running")).toHaveLength(2));
    runtimes = [{ session_id: "s-1", activity: "awaiting_user", busy_slots: [0] }];
    act(() => useHealthStore.setState({ bySession: {} }));
    expect(await roster.findByText("working")).toBeInTheDocument();
    const line = document.querySelector(".rl-sessstate");
    expect(line).toHaveTextContent("1 open card waits for you. A turn is running.");
    act(() => useActivityStore.getState().setActivity("s-1", "awaiting_user", {}));
    expect(line).toHaveTextContent(/^1 open card waits for you\.$/);
    expect(roster.queryByText("working")).toBeNull();
  });

  it("keeps the roster unknown on a failed read after a confirmed absence", async () => {
    let fail = false;
    const base = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) => cmd === "get_session_runtime"
      ? fail ? Promise.reject(new Error("unavailable")) : Promise.resolve([])
      : base(cmd, args));
    renderPage();
    const roster = within(await screen.findByRole("list", { name: "Who is in this session" }));
    await waitFor(() => expect(roster.getAllByText("not running")).toHaveLength(2));
    fail = true;
    act(() => useHealthStore.setState({ bySession: {} }));
    expect(await roster.findByText("Turn unknown", {}, { timeout: 4000 })).toBeInTheDocument();
    expect(roster.queryByText("not running")).toBeNull();
  });

  it("separates a timed halt, an inactive turn and a tool awaiting its result", async () => {
    const now = Date.now();
    halts = [{ session_id: "s-1", declared_by: "hands", reason: "Check again soon.",
      declared_at: new Date(now - 60000).toISOString(), wake_at: new Date(now + 600000).toISOString() }];
    renderPage();
    const roster = within(await screen.findByRole("list", { name: "Who is in this session" }));
    await screen.findByText(/Check again soon/);
    act(() => useActivityStore.getState().setActivity("s-1", "awaiting_user", { hands: false }));
    expect(await roster.findByText("No active turn")).toBeInTheDocument();
    const call = { id: 11, session_id: "s-1", author: "hands", kind: "tool_use",
      content: JSON.stringify({ name: "Read", tool_use_id: "lookup" }), created_at: new Date(now).toISOString() };
    act(() => useChatStore.getState().applyBatch([call]));
    expect(await roster.findByText(/Awaiting tool result/)).toBeInTheDocument();
    expect(screen.getByText(/Check again soon/)).toBeInTheDocument();
    act(() => useChatStore.getState().applyBatch([{ ...call, id: 12, kind: "tool_result" }]));
    expect(roster.queryByText(/Awaiting tool result/)).toBeNull();
    expect(roster.getByText("No active turn")).toBeInTheDocument();
  });

  it("says a participant's trouble in words, with since when once an event told it", async () => {
    const heard: [string, (e: unknown) => void][] = [];
    mockListen.mockImplementation(async (event, cb) => {
      heard.push([event as string, cb as (e: unknown) => void]);
      return () => {};
    });
    renderPage();
    const roster = within(await screen.findByRole("list", { name: "Who is in this session" }));
    const hands = () => roster.getAllByRole("listitem")[0]!;
    await waitFor(() => expect(hands()).toHaveTextContent("Turn unknown"));
    const tell = (payload: unknown) =>
      act(() => heard.filter(([e]) => e === "session:agent_health").forEach(([event, cb]) => cb({ event, id: 0, payload })));
    tell({ session_id: "s-1", agent: "hands", health: "stalled" });
    expect(hands()).toHaveTextContent(/silent, possibly stuck since \d/);
    tell({ session_id: "s-1", agent: "hands", health: "running" });
    expect(hands()).toHaveTextContent("Turn unknown");
  });

  it("has Pause once, among the page's tools, while a turn runs", async () => {
    renderPage();
    await screen.findByRole("button", { name: "Send to session" });
    act(() => useActivityStore.getState().setActivity("s-1", "busy", { hands: true }, null, { hands: Date.now() - 180_000 }));
    expect(await screen.findByRole("button", { name: "Stage" })).toBeInTheDocument();
    expect(screen.getByTestId("turn-age")).toHaveTextContent("· 3m · 0 tools");
    expect(within(document.querySelector<HTMLElement>(".rl-sess")!).getAllByRole("button", { name: "Pause" })).toHaveLength(1);
  });

  it("pauses and closes nothing for a mouse that has not moved, as in a project", async () => {
    fireEvent.mouseMove(window, { clientX: 10, clientY: 10 });
    renderPage();
    const head = within((await screen.findByRole("button", { name: "Pause" })).closest<HTMLElement>(".rl-sess")!);
    const pause = await head.findByRole("button", { name: "Pause" });
    fireEvent.mouseMove(window, { clientX: 10, clientY: 10 });
    fireEvent.click(pause, { detail: 1, clientX: 10, clientY: 10 });
    expect(screen.getByText("Move the mouse first")).toBeInTheDocument();
    expect(calls("cancel_session_turn")).toHaveLength(0);
    // What stands beside them does not wait.
    fireEvent.click(head.getByRole("button", { name: "Rename" }), { detail: 1 });
    fireEvent.keyDown(screen.getByRole("textbox", { name: "Session title" }), { key: "Escape" });
    // Moved, they act; and the question waits again after the click that asked it.
    fireEvent.mouseMove(window, { clientX: 10, clientY: 10 });
    fireEvent.mouseMove(window, { clientX: 200, clientY: 40 });
    fireEvent.click(head.getByRole("button", { name: "Close…" }), { detail: 1, clientX: 200, clientY: 40 });
    const close = within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Close it" });
    await act(() => new Promise((r) => setTimeout(r)));
    fireEvent.click(close, { detail: 1, clientX: 200, clientY: 40 });
    expect(calls("close_session")).toHaveLength(0);
    fireEvent.mouseMove(window, { clientX: 200, clientY: 40 });
    fireEvent.mouseMove(window, { clientX: 200, clientY: 90 });
    fireEvent.click(close, { detail: 1 });
    await waitFor(() => expect(calls("close_session")).toHaveLength(1));
  });

  it("lets Close's question wait from when it comes, though the mouse moved while it was read", async () => {
    let answer = (_: { dirty_count: number }) => {};
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((command, args) =>
      command === "check_session_dirty" ? new Promise((r) => (answer = r)) : others(command, args),
    );
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Close…" }));
    fireEvent.mouseMove(window, { clientX: 10, clientY: 10 });
    fireEvent.mouseMove(window, { clientX: 200, clientY: 40 });
    await act(async () => answer({ dirty_count: 0 }));
    const close = within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Close it" });
    fireEvent.click(close, { detail: 1 });
    expect(calls("close_session")).toHaveLength(0);
    fireEvent.mouseMove(window, { clientX: 200, clientY: 40 });
    fireEvent.mouseMove(window, { clientX: 200, clientY: 90 });
    fireEvent.click(close, { detail: 1 });
    await waitFor(() => expect(calls("close_session")).toHaveLength(1));
  });

  it("lets the question with a new list wait again, though the mouse moved before it came", async () => {
    const list = (name: string, digest: string) => ({
      has_repo: true,
      dirty_count: 0,
      worktree: { kept_whole: null, files: [{ name, size: "12 bytes" }], build: [], digest },
    });
    let answer = (_: unknown) => {};
    const others = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((command, args) =>
      command === "check_session_dirty"
        ? Promise.resolve(list("REPORT.md", "d1"))
        : command === "close_session"
          ? new Promise((r) => (answer = r))
          : others(command, args),
    );
    const words = () => calls("close_session").map(([, args]) => (args as { deleteShown?: string }).deleteShown);
    const move = (y: number) => {
      fireEvent.mouseMove(window, { clientX: 200, clientY: 10 });
      fireEvent.mouseMove(window, { clientX: 200, clientY: y });
    };
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Close…" }));
    const both = () => within(screen.getByRole("alertdialog")).getByRole("button", { name: "Close and delete these too" });
    await screen.findByText("REPORT.md (12 bytes)");
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual([]);
    move(40);
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual(["d1"]);
    // The wait that this click began is over before the answer comes.
    await act(() => new Promise((r) => setTimeout(r)));
    move(90);
    await act(async () => answer(list("late.log", "d2")));
    await waitFor(() => expect(both()).toBeEnabled());
    expect(screen.getByText("late.log (12 bytes)")).toBeInTheDocument();
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual(["d1"]);
    move(140);
    fireEvent.click(both(), { detail: 1 });
    expect(words()).toEqual(["d1", "d2"]);
    await act(async () => answer(null));
  });

  it("keeps an unsent message in its box when a card is answered while a turn runs", async () => {
    rows = [tray("c-1", "choice", "Which way?")];
    localStorage.setItem("bothq:draft:s-1", "half a thought");
    try {
      renderPage();
      const box = await screen.findByDisplayValue("half a thought");
      act(() => useActivityStore.getState().setActivity("s-1", "busy", { hands: true }, null, { hands: Date.now() }));
      const card = within(await screen.findByRole("region", { name: /^Question from/ }));
      const yes = card.getByRole("button", { name: /Yes/ });
      await waitFor(() => expect(yes).toBeEnabled());
      fireEvent.click(yes);
      expect(await card.findByText(/^Not staged: an unsent message stands in the session's own box/)).toBeInTheDocument();
      expect(box).toHaveValue("half a thought");
      expect(localStorage.getItem("bothq:draft:s-1")).toBe("half a thought");
      expect(calls("stage_user_response")).toHaveLength(0);
    } finally {
      localStorage.removeItem("bothq:draft:s-1");
    }
  });

  it("names on its Send button where the message goes, beside the Driver radio's own", async () => {
    renderPage();
    expect(await screen.findByRole("button", { name: "Send to session" })).toBeInTheDocument();
    expect(screen.getByPlaceholderText("Message every participant of this session…")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Send" })).not.toBeInTheDocument();
  });

  it("renames the session on Enter, and writes nothing for an unchanged title", async () => {
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Rename" }));
    const box = screen.getByRole("textbox", { name: "Session title" });
    fireEvent.keyDown(box, { key: "Enter" });
    expect(calls("rename_session")).toHaveLength(0);
    fireEvent.click(await screen.findByRole("button", { name: "Rename" }));
    const again = screen.getByRole("textbox", { name: "Session title" });
    fireEvent.change(again, { target: { value: "  fix the lexer #7 " } });
    fireEvent.keyDown(again, { key: "Enter" });
    await waitFor(() =>
      expect(calls("rename_session")[0]?.[1]).toEqual({ sessionId: "s-1", title: "fix the lexer #7" }),
    );
  });

  it("drops an open Close confirmation and a rename when it moves to another session", async () => {
    const router = renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Rename" }));
    fireEvent.click(screen.getByRole("button", { name: "Close…" }));
    await screen.findByRole("alertdialog", { name: "Close the session “fix the parser #7”" });
    await act(() => router.navigate("/relay/sessions/s-2"));
    expect(await screen.findByRole("heading", { name: "fix the lexer #8" })).toBeInTheDocument();
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    expect(screen.queryByRole("textbox", { name: "Session title" })).not.toBeInTheDocument();
    expect(calls("close_session")).toHaveLength(0);
  });

  it("opens the session's settings and the meeting as the classic dialogs", async () => {
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Session settings" }));
    expect(await screen.findByRole("dialog", { name: "Session settings" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close session settings" }));
    fireEvent.click(screen.getByRole("button", { name: "Meeting" }));
    expect(await screen.findByRole("dialog", { name: /Meeting/ })).toBeInTheDocument();
    expect(calls("meeting_start")).toHaveLength(0);
  });

  it("says when the session cannot be found", async () => {
    renderPage("/relay/sessions/s-none");
    expect(await screen.findByText("No session s-none.")).toBeInTheDocument();
  });

  it("lets a gate's body file be read before Approve, also at the stale second ask", async () => {
    staleOnce = true;
    rows = [tray("c-a", "approval", "Post the comment?", { command_text: BODY_FILE_GATE })];
    renderPage();
    const slot = await screen.findByLabelText("Approval");
    fireEvent.click(within(slot).getByRole("button", { name: "View x.md" }));
    await waitFor(() =>
      expect(calls("read_workspace_file")[0]?.[1]).toEqual({ sessionId: "s-1", path: "/tmp/x.md" }),
    );
    fireEvent.click(within(slot).getByRole("button", { name: /^Approve/ }));
    const ask = await within(slot).findByRole("alert");
    expect(within(ask).getByRole("button", { name: "View x.md" })).toBeInTheDocument();
    expect(within(ask).getByRole("button", { name: "Approve it as it stands" })).toBeInTheDocument();
  });

  it("offers no composer while the tray is being read", async () => {
    trayRead = "pending";
    renderPage();
    expect(await screen.findByText("Reading the session's cards…")).toBeInTheDocument();
    expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
  });

  it("offers no composer when the tray read fails, and reads again on request", async () => {
    trayRead = "fail";
    renderPage();
    const text = await screen.findByText(/cards could not be read/, {}, { timeout: 4000 });
    expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
    const box = text.closest("[role=alert]") as HTMLElement;
    expect(within(box).getByRole("link", { name: "Open the classic page" })).toHaveAttribute(
      "href",
      "/relay/classic/sessions/s-1",
    );
    trayRead = "ok";
    fireEvent.click(within(box).getByRole("button", { name: "Read again" }));
    expect(await screen.findByRole("textbox")).toBeInTheDocument();
  });
});
