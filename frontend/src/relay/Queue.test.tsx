import { useRelayDrafts, useCardDraft, pruneCardDrafts } from "../stores/relayDrafts";
import { act, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryRouter, RouterProvider } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { formatShort } from "../lib/time";
import type { StagedPick, StagedResponseView } from "../lib/bindings";
import type { Card } from "./cards";
import { useActivityStore } from "../stores/activity";
import { useTrayStaging } from "../stores/trayStaging";
import { LEDGER_STEP, ProjectQueue } from "./Queue";
import { useWorkspace, WorkspaceProvider } from "./workspace";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

const mockInvoke = vi.mocked(invoke);

const card = (over: Partial<Card> = {}): Card => ({
  id: 1,
  session_id: "s-1",
  choice_id: "c-1",
  agent: "hands",
  kind: "choice",
  prompt: "Which one?",
  options: ["Yes", "No"],
  status: "pending",
  picked_option: null,
  command_text: null,
  asked_at: "2026-12-21T10:00:00Z",
  answered_at: null,
  urgent_reason: null,
  user_only_reason: null,
  run_not_before: null,
  run_not_after: null,
  scheduled: false,
  waits_behind: null,
  stale: false,
  exit_code: null,
  run_refusal: null,
  review_state: "unrecorded",
  reviewed_by: null,
  reviewed_at: null,
  decided_by: null,
  decided_by_unknown: null,
  earlier_read: null,
  notes: [],
  ...over,
});

const gate = (over: Partial<Card> = {}) =>
  card({
    kind: "approval",
    options: ["Approve", "Reject"],
    prompt: "Run gated command in this session's repo?\n`git push origin feature`",
    command_text: "git push origin feature",
    review_state: "reviewed",
    reviewed_by: "eyes",
    reviewed_at: "2026-12-21T10:01:00Z",
    ...over,
  });

let pending: Card[];
let trayFails: boolean;
let settled: Card[];
let discarded: boolean;
/** The session's one staged slot, as the backend holds it. */
let slot: StagedResponseView | null;
let resolveReply: (args: Record<string, unknown>) => unknown;
let queryClient: QueryClient;

beforeEach(() => {
  useRelayDrafts.setState(useRelayDrafts.getInitialState());
  useActivityStore.setState({ bySession: {}, busyBySession: {}, pauseDetailBySession: {} });
  pending = [];
  settled = [];
  discarded = true;
  slot = null;
  useTrayStaging.setState({ staged: {} });
  trayFails = false;
  resolveReply = () => ({ kind: "resolved" });
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const a = (args ?? {}) as Record<string, unknown>;
    switch (command) {
      case "list_pending_tray":
        if (trayFails) throw { kind: "DbError", message: "unreadable" };
        return pending;
      case "list_session_halts":
        return [];
      case "list_sessions":
        return [
          { id: "s-1", title: "fix the parser #7", closed_at: null, archived: false },
          { id: "other", title: "another one", closed_at: null, archived: false },
        ];
      case "list_projects":
        return [{ name: "alpha", display_name: "alpha", registered: true, driver_session_id: null, driver_worked: false }];
      case "get_session_project_info":
        return { project: "alpha", provenance: "explicit" };
      case "list_action_items":
        return { items: [], next: null, open_count: 0, done_count: 0 };
      case "list_session_tray":
        return a["sessionId"] === "s-1" ? settled : [];
      case "list_session_participants":
        return [{ id: 1, slug: "hands", role_display_name: "HANDS", model_display_name: "Model A", turn_position: 0, participation_mode: "active", enabled: true, color: null, label: null }];
      case "resolve_choice":
        return resolveReply(a);
      case "send_user_response":
        return null;
      case "discard_choice":
        return discarded;
      case "get_staged_response":
        return slot;
      case "stage_user_response":
        slot = { text: a.text as string, picks: a.picks as StagedPick[] };
        return null;
      case "unstage_user_response":
        slot = null;
        return null;
    }
    if (command.startsWith("list_")) return [];
    return null;
  });
});

/** The one project's Queue, over the workspace that every page reads. */
function Page() {
  const w = useWorkspace();
  return w.stood ? <ProjectQueue project="alpha" place={w.list[0]!.at} above="" /> : null;
}

/** Opened with the first card in place, as a link to that card does. */
function renderQueue(entry = `/relay/queue${pending[0] ? `?card=${pending[0].choice_id}` : ""}`) {
  const router = createMemoryRouter(
    [
      { path: "/relay/queue", element: <WorkspaceProvider><Page /></WorkspaceProvider> },
      { path: "/relay/sessions/:id", element: <p>a session page</p> },
    ],
    { initialEntries: [entry] },
  );
  queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return router;
}

const calls = (command: string) => mockInvoke.mock.calls.filter(([c]) => c === command);

describe("a gate", () => {
  it("opens the body file its command names, to be read before Approve", async () => {
    pending = [gate({ command_text: "gh pr create --body-file /tmp/pr-body.md" })];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "View pr-body.md" }));
    await waitFor(() =>
      expect(calls("read_workspace_file")[0]?.[1]).toEqual({ sessionId: "s-1", path: "/tmp/pr-body.md" }),
    );
    expect(calls("resolve_choice")).toHaveLength(0);
  });

  it("shows the exact command verbatim, and one click sends exactly one answer", async () => {
    pending = [gate()];
    renderQueue();
    expect(await screen.findByLabelText("The exact command")).toHaveTextContent("git push origin feature");
    expect(screen.getByText(`Reviewed by eyes · ${formatShort("2026-12-21T10:01:00Z")}`)).toBeInTheDocument();
    const approve = screen.getByRole("button", { name: /Approve/ });
    fireEvent.click(approve);
    fireEvent.click(approve);
    fireEvent.doubleClick(approve);
    await waitFor(() => expect(calls("resolve_choice")).toHaveLength(1));
    expect(calls("resolve_choice")[0][1]).toEqual({ choiceId: "c-1", picked: "Approve", confirmStale: false });
  });

  it("says of a time slot that it bounds the start, not the end of the run", async () => {
    pending = [gate({ run_not_before: "2026-12-20T10:00:00Z", run_not_after: "2026-12-20T10:15:00Z" })];
    renderQueue();
    await screen.findByRole("button", { name: /Approve/ });
    expect(screen.getByText(/^Starts only/)).toHaveTextContent(
      /^Starts only from .*\d\d:\d\d until .*\d\d:\d\d; once started, it may finish after that$/,
    );
  });

  it("sends Reject with the typed reason", async () => {
    pending = [gate()];
    renderQueue();
    fireEvent.change(await screen.findByLabelText("Rejection reason"), { target: { value: "wrong remote" } });
    fireEvent.click(screen.getByRole("button", { name: /Reject/ }));
    await waitFor(() =>
      expect(calls("resolve_choice")[0][1]).toEqual({ choiceId: "c-1", picked: "Reject — wrong remote", confirmStale: false }),
    );
  });

  it("asks again with the exact command before deciding an aged gate", async () => {
    pending = [gate()];
    resolveReply = (a) =>
      a["confirmStale"] ? { kind: "resolved" } : { kind: "needs_stale_confirm", command: "git push origin feature", asked_at: "2026-12-20T10:00:00Z" };
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: /Approve/ }));
    const ask = await screen.findByRole("alert");
    expect(within(ask).getByText("git push origin feature")).toBeInTheDocument();
    expect(calls("resolve_choice")).toHaveLength(1);
    fireEvent.click(within(ask).getByRole("button", { name: "Approve it as it stands" }));
    await waitFor(() => expect(calls("resolve_choice")).toHaveLength(2));
    expect(calls("resolve_choice")[1][1]).toEqual({ choiceId: "c-1", picked: "Approve", confirmStale: true });
  });

  it("keeps Approve locked while the reviewer has not read the request", async () => {
    pending = [gate({ review_state: "queued_for_review", reviewed_by: null, reviewed_at: null })];
    renderQueue();
    const approve = await screen.findByRole("button", { name: /Approve/ });
    expect(approve).toBeDisabled();
    expect(screen.getByText("Waiting for the reviewer's read")).toBeInTheDocument();
    const cardEl = screen.getByRole("region", { name: /Approval from/ });
    cardEl.focus();
    fireEvent.keyDown(cardEl, { key: "a" });
    expect(calls("resolve_choice")).toHaveLength(0);
  });
});

describe("the keys", () => {
  it("act only on the card that holds the focus, never while typing, and stop after an answer", async () => {
    pending = [gate(), gate({ choice_id: "c-2", asked_at: "2026-12-21T11:00:00Z" })];
    renderQueue();
    const cardEl = await screen.findByRole("region", { name: /Approval from/ });
    // Not focused: nothing.
    fireEvent.keyDown(document.body, { key: "a" });
    // Typing in the reason: nothing.
    const reason = screen.getByLabelText("Rejection reason");
    reason.focus();
    fireEvent.keyDown(reason, { key: "a" });
    expect(calls("resolve_choice")).toHaveLength(0);
    // Focused: A approves this card.
    cardEl.focus();
    fireEvent.keyDown(cardEl, { key: "a" });
    await waitFor(() => expect(calls("resolve_choice")).toHaveLength(1));
    expect(calls("resolve_choice")[0][1]).toMatchObject({ choiceId: "c-1" });
    // The card left; the next one is not selected for the user, and A acts on nothing.
    pending = [pending[1]];
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    expect(await screen.findByText("Sent.")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: /Approval from/ })).toBeNull();
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "a" });
    expect(calls("resolve_choice")).toHaveLength(1);
  });

  it("are the card's own: a key on one of its controls decides nothing", async () => {
    pending = [gate()];
    renderQueue();
    const cardEl = await screen.findByRole("region", { name: /Approval from/ });
    const reject = within(cardEl).getByRole("button", { name: /Reject/ });
    reject.focus();
    fireEvent.keyDown(reject, { key: "a" });
    const link = within(cardEl).getByRole("link", { name: "Open the session" });
    link.focus();
    fireEvent.keyDown(link, { key: "a" });
    fireEvent.keyDown(link, { key: "x" });
    expect(calls("resolve_choice")).toHaveLength(0);
  });

  /** Lays out a pane 0 to 400 high with every button of the card at `top`;
   *  scrolling to one puts them into view. */
  const layOut = (top: number) => {
    let at = top;
    const box = (y: number, height: number) => ({ top: y, bottom: y + height, left: 0, right: 300, width: 300, height, x: 0, y }) as DOMRect;
    const rects = vi.spyOn(Element.prototype, "getBoundingClientRect").mockImplementation(function (this: Element) {
      return this.classList.contains("rl-rscroll") ? box(0, 400) : this.tagName === "BUTTON" ? box(at, 40) : box(0, 0);
    });
    const style = document.createElement("style");
    style.textContent = ".rl-rscroll { overflow-y: auto; }";
    document.head.append(style);
    const scrollTo = vi.fn(() => {
      at = 300;
    });
    Element.prototype.scrollIntoView = scrollTo;
    let now = 10_000;
    const clock = vi.spyOn(performance, "now").mockImplementation(() => now);
    return {
      scrollTo,
      later: () => (now += 1_000),
      undo: () => {
        rects.mockRestore();
        clock.mockRestore();
        style.remove();
        Reflect.deleteProperty(Element.prototype, "scrollIntoView");
      },
    };
  };

  it("answer nothing while the button they press is out of view: they bring it there, and the next press answers", async () => {
    pending = [gate()];
    const layout = layOut(380); // Half of it is below the pane's end.
    try {
      renderQueue();
      const cardEl = await screen.findByRole("region", { name: /Approval from/ });
      cardEl.focus();
      fireEvent.keyDown(cardEl, { key: "a" });
      expect(layout.scrollTo).toHaveBeenCalled();
      expect(within(cardEl).getByRole("button", { name: /Approve/ })).toHaveTextContent("press A again");
      expect(within(cardEl).getByRole("status")).toHaveTextContent("It was out of view: press A again to answer.");
      // A key held down, or pressed twice in a hurry, is no answer to what he has not seen yet.
      layout.later();
      fireEvent.keyDown(cardEl, { key: "a", repeat: true });
      expect(calls("resolve_choice")).toHaveLength(0);
      fireEvent.keyDown(cardEl, { key: "a" });
      await waitFor(() => expect(calls("resolve_choice").map(([, a]) => a)).toEqual([{ choiceId: "c-1", picked: "Approve", confirmStale: false }]));
    } finally {
      layout.undo();
    }
  });

  it("answer nothing at a second press in the same half second as the first", async () => {
    pending = [card({ prompt: "Which branch?", options: ["main", "next"] })];
    const layout = layOut(900);
    try {
      renderQueue();
      const cardEl = await screen.findByRole("region", { name: /Question from/ });
      await waitFor(() => expect(within(cardEl).getByRole("button", { name: /next/ })).toBeEnabled());
      cardEl.focus();
      fireEvent.keyDown(cardEl, { key: "2" });
      fireEvent.keyDown(cardEl, { key: "2" });
      expect(within(cardEl).getByRole("button", { name: /next/ })).toHaveTextContent("press 2 again");
      expect(calls("send_user_response")).toHaveLength(0);
      layout.later();
      fireEvent.keyDown(cardEl, { key: "2" });
      await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
      expect(calls("send_user_response")[0][1]).toMatchObject({ picks: [{ choice_id: "c-1", picked: "next" }] });
    } finally {
      layout.undo();
    }
  });
});

describe("a question", () => {
  it("says an option submits at once, and sends the pick alone, with no message", async () => {
    pending = [card({ prompt: "Which branch?", options: ["main", "next"] })];
    renderQueue();
    expect(await screen.findByText(/Picking an option sends it at once/)).toBeInTheDocument();
    // What stands in the card's own field stays there: an option sends the option.
    fireEvent.change(screen.getByRole("textbox", { name: "Your own answer" }), { target: { value: "neither" } });
    fireEvent.click(screen.getByRole("button", { name: /next/ }));
    await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
    expect(calls("send_user_response")[0][1]).toEqual({
      sessionId: "s-1",
      text: "",
      picks: [{ choice_id: "c-1", picked: "next" }],
    });
    expect(calls("resolve_choice")).toHaveLength(0);
  });

  it("sends the user's own words as the pick, by the button alone, also where no option is offered", async () => {
    pending = [card({ prompt: "Which branch?", options: [] })];
    renderQueue();
    const field = await screen.findByRole("textbox", { name: "Your own answer" });
    const button = screen.getByRole("button", { name: "Send answer" });
    fireEvent.change(field, { target: { value: "  " } });
    expect(button).toBeDisabled();
    fireEvent.change(field, { target: { value: " a new one:\nui/next " } });
    fireEvent.keyDown(field, { key: "Enter" });
    fireEvent.keyDown(field, { key: "1" });
    expect(calls("send_user_response")).toHaveLength(0);
    fireEvent.click(button);
    fireEvent.click(button);
    await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
    expect(calls("send_user_response")[0][1]).toEqual({
      sessionId: "s-1",
      text: "",
      picks: [{ choice_id: "c-1", picked: "a new one:\nui/next" }],
    });
  });

  it("shares a draft only with the same session and card revision", async () => {
    pending = [card()];
    renderQueue();
    const field = await screen.findByLabelText("Your own answer");
    fireEvent.change(field, { target: { value: "first answer" } });
    const replace = async (over: Partial<Card>) => {
      pending = [card(over)];
      await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    };
    await replace({ session_id: "other" });
    await waitFor(() => expect(screen.getByLabelText("Your own answer")).toHaveValue(""));
    await replace({ prompt: "A revised question?", options: ["First", "Second"] });
    await within(screen.getByRole("region", { name: /Question from/ })).findByText("A revised question?");
    expect(screen.getByLabelText("Your own answer")).toHaveValue("");
    await replace({});
    await waitFor(() => expect(screen.getByLabelText("Your own answer")).toHaveValue("first answer"));
    expect(screen.getByText(/Drafts are lost on restart/)).toBeInTheDocument();
    expect(calls("send_user_response")).toHaveLength(0);
  });

  it.each([true, false])("does not restore an empty draft after a missed settlement (read first %s)", async (readFirst) => {
    const { result } = renderHook(() => useCardDraft(card()));
    act(() => expect(result.current.begin("take back")).toBe(true));
    expect(useRelayDrafts.getState().drafts.size).toBe(0);
    let finish = () => {};
    mockInvoke.mockImplementation(async () => new Promise<never[]>((done) => (finish = () => done([]))));
    const check = pruneCardDrafts();
    const restore = () => act(() => {
      result.current.restore("withdrawn");
      result.current.end();
    });
    if (!readFirst) restore();
    await act(async () => { finish(); await check; });
    if (readFirst) restore();
    expect(result.current.text).toBe("");
  });

  it("keeps a confirmed answer while refreshing in the background", async () => {
    pending = [card()];
    slot = { text: "", picks: [{ choice_id: "c-1", picked: "Yes" }] };
    renderQueue();
    await screen.findByRole("button", { name: "Open · 1 (1 staged)" });
    let release = () => {};
    const original = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) => cmd === "get_staged_response"
      ? new Promise((done) => (release = () => done(slot))) : original(cmd, args));
    act(() => { void queryClient.invalidateQueries({ queryKey: ["get_staged_response"] }); });
    await act(async () => { await new Promise((done) => setTimeout(done, 30)); });
    expect(screen.getByRole("button", { name: "Open · 1 (1 staged)" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Take it back" })).toBeEnabled();
    await act(async () => release());
  });

  it("holds answers immediately but only shows Checking for a slow first read", async () => {
    pending = [card()];
    const original = mockInvoke.getMockImplementation()!;
    let release = () => {};
    mockInvoke.mockImplementation((cmd, args) => cmd === "get_staged_response"
      ? new Promise<null>((done) => (release = () => done(null))) : original(cmd, args));
    renderQueue();
    const yes = await screen.findByRole("button", { name: /Yes/ });
    expect(yes).toBeDisabled();
    expect(screen.queryByText(/^Checking/)).toBeNull();
    expect(await screen.findByText("Checking…")).toBeInTheDocument();
    await act(async () => release());
    await waitFor(() => expect(yes).toBeEnabled());
  });

  it("counts only backend picks on matching open cards and hides an uncertain subtotal", async () => {
    pending = [card(), card({ choice_id: "second" }), card({ choice_id: "third" }),
      card({ session_id: "other", choice_id: "fourth" })];
    const original = mockInvoke.getMockImplementation()!;
    let fail = false;
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd !== "get_staged_response") return original(cmd, args);
      if ((args as { sessionId: string }).sessionId === "other") {
        if (fail) throw new Error("offline");
        return null;
      }
      return { text: "message", picks: ["c-1", "second", "third", "fourth", "gone"].map((choice_id) => ({ choice_id, picked: "Yes" })) };
    });
    renderQueue();
    await screen.findByRole("button", { name: "Open · 4 (3 staged)" });
    const rows = () => screen.getAllByRole("button", { name: /Which one\?/ });
    const staged = () => rows().map((row) => /Staged · delivered when the turn ends/.test(row.textContent!));
    expect(staged()).toEqual([true, true, true, false]);
    fail = true;
    await act(() => queryClient.invalidateQueries({ queryKey: ["get_staged_response", { sessionId: "other" }] }));
    expect(await screen.findByRole("button", { name: "Open · 4" })).toBeInTheDocument();
    expect(staged()).toEqual([true, true, true, false]);
    expect(calls("send_user_response")).toHaveLength(0);
    expect(calls("stage_user_response")).toHaveLength(0);
  });

  it("stages the answer while the session is working, never over what is staged, and takes it back", async () => {
    useActivityStore.setState({ bySession: { "s-1": "busy" }, busyBySession: {}, pauseDetailBySession: {} });
    pending = [card({ options: ["main", "next"] })];
    renderQueue();
    const cardEl = await screen.findByRole("region", { name: /Question from/ });
    const before = "The session is working. If you answer now, your answer waits until its turn ends, so it cuts nothing.";
    await waitFor(() => expect(within(cardEl).getByRole("status")).toHaveTextContent(before));
    expect(within(cardEl).queryByRole("button", { name: "Take it back" })).toBeNull();
    const next = within(cardEl).getByRole("button", { name: /next/ });
    await waitFor(() => expect(next).toBeEnabled());
    cardEl.focus();
    fireEvent.keyDown(cardEl, { key: "2" });
    await waitFor(() =>
      expect(calls("stage_user_response").map(([, a]) => a)).toEqual([
        { sessionId: "s-1", text: "", picks: [{ choice_id: "c-1", picked: "next" }], read: { held: null } },
      ]),
    );
    expect(await within(cardEl).findByText("Answer: “next”")).toBeInTheDocument();
    expect(within(cardEl).getByRole("status")).toHaveTextContent("Staged: delivered when its turn ends.");
    expect(within(cardEl).queryByText(before)).toBeNull();
    expect(await screen.findByRole("button", { name: "Open · 1 (1 staged)" })).toBeInTheDocument();
    // The session's own page reads the same pick as staged.
    expect(useTrayStaging.getState().staged["s-1"]).toEqual({ "c-1": "next" });
    // One at a time, and no Discard under a staged answer.
    fireEvent.keyDown(cardEl, { key: "1" });
    expect(within(cardEl).getByRole("button", { name: /main/ })).toBeDisabled();
    expect(within(cardEl).getByRole("button", { name: "Discard" })).toBeDisabled();
    fireEvent.click(within(cardEl).getByRole("button", { name: "Take it back" }));
    await waitFor(() => expect(within(cardEl).getByRole("button", { name: /main/ })).toBeEnabled());
    await waitFor(() => expect(useTrayStaging.getState().staged["s-1"]).toEqual({}));
    expect(slot).toBeNull();
    expect(await screen.findByRole("button", { name: "Open · 1" })).toBeInTheDocument();
    expect(screen.queryByText(/Staged · delivered when the turn ends/)).toBeNull();
    expect(within(cardEl).getByRole("status")).toHaveTextContent(before);
    // Own words the same way; taken back, they stand in the field again.
    fireEvent.change(within(cardEl).getByRole("textbox"), { target: { value: "neither" } });
    fireEvent.click(within(cardEl).getByRole("button", { name: "Stage answer" }));
    fireEvent.click(await within(cardEl).findByRole("button", { name: "Take it back" }));
    await waitFor(() => expect(within(cardEl).getByRole("textbox")).toHaveValue("neither"));
    expect(calls("stage_user_response")).toHaveLength(2);
    expect(calls("send_user_response")).toHaveLength(0);
    // Once the turn stops, the card sends.
    act(() => useActivityStore.setState({ bySession: { "s-1": "idle" } }));
    fireEvent.click(await within(cardEl).findByRole("button", { name: "Send answer" }));
    await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
  });

  it("shows a Driver's read beside the card, and picks nothing by it", async () => {
    const note = { choice_id: "c-1", session_id: "s-drv", session_title: "alpha driver", slug: "driver", at: "2026-12-21T10:02:00Z", pick: "Yes", text: "it is the smaller change", outdated: false };
    pending = [gate({ notes: [{ ...note, pick: "Approve" }] })];
    renderQueue();
    const cardEl = await screen.findByRole("region", { name: /Approval from/ });
    expect(within(cardEl).getByText(/^Driver’s read, “alpha driver”/).closest("p")).toHaveTextContent(/: would pick “Approve” — it is the smaller change$/);
    expect(within(cardEl).getAllByRole("button", { name: /Approve/ })).toHaveLength(1);
    expect(within(cardEl).queryByRole("button", { pressed: true })).toBeNull();
    expect(calls("resolve_choice")).toHaveLength(0);
  });

  it("takes no click of a still mouse after a line came on the card or its session's turn began", async () => {
    pending = [card({ choice_id: "c-q", prompt: "Which way?" })];
    renderQueue();
    const cardEl = await screen.findByRole("region", { name: /Question from/ });
    const option = () => within(cardEl).getAllByRole("button", { name: /Yes/ })[0]!;
    fireEvent.mouseMove(window, { clientX: 10, clientY: 10 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 400 });
    // A Driver's note comes over the options, which move down.
    pending = [card({ choice_id: "c-q", prompt: "Which way, `main` or not?", notes: [{ choice_id: "c-q", session_id: "s-drv", session_title: "alpha driver", slug: "driver", at: "2026-12-21T10:02:00Z", pick: null, text: "read the plan first", outdated: false }] })];
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    await within(cardEl).findByText(/^Driver’s read, “alpha driver”/);
    // What an agent names in backticks is drawn as code.
    expect(within(cardEl).getByText("main").tagName).toBe("CODE");
    expect(within(cardEl).getByText("main").parentElement).toHaveTextContent("Which way, main or not?");
    fireEvent.click(option(), { detail: 1 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 401 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 460 });
    // Aimed again, and then a turn begins in its session, and ends.
    act(() => useActivityStore.setState({ bySession: { "s-1": "busy" } }));
    act(() => useActivityStore.setState({ bySession: { "s-1": "idle" } }));
    fireEvent.click(option(), { detail: 1 });
    expect(calls("send_user_response")).toHaveLength(0);
    fireEvent.mouseMove(window, { clientX: 300, clientY: 460 });
    fireEvent.mouseMove(window, { clientX: 300, clientY: 480 });
    fireEvent.click(option(), { detail: 1 });
    await waitFor(() => expect(calls("send_user_response")).toHaveLength(1));
  });

  it("withholds the subtotal when the remaining slot cannot be read after a take-back", async () => {
    pending = [card()];
    slot = { text: "keep this", picks: [{ choice_id: "c-1", picked: "Yes" }] };
    const original = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation(async (cmd, args) => {
      if (cmd === "get_staged_response" && !slot?.picks.length) throw new Error("offline");
      return original(cmd, args);
    });
    renderQueue();
    await screen.findByRole("button", { name: "Open · 1 (1 staged)" });
    fireEvent.click(await screen.findByRole("button", { name: "Take it back" }));
    await waitFor(() => expect(slot?.picks).toHaveLength(0));
    await waitFor(() => expect(screen.getByLabelText("Your own answer")).not.toHaveAttribute("readonly"));
    expect(screen.getByRole("button", { name: "Open · 1" })).toBeInTheDocument();
    expect(screen.queryByText(/Staged · delivered when the turn ends/)).toBeNull();
    expect(slot?.text).toBe("keep this");
    expect(screen.queryByRole("button", { name: "Take it back" })).toBeNull();
    expect(screen.queryByText("Answer: “Yes”")).toBeNull();
    expect(screen.getByText(/Could not check staged answers/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Yes/ })).toBeDisabled();
    fireEvent.change(screen.getByLabelText("Your own answer"), { target: { value: "another" } });
    expect(screen.getByRole("button", { name: "Send answer" })).toBeDisabled();
    mockInvoke.mockImplementation(original);
    slot = null;
    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Send answer" })).toBeEnabled());
    expect(calls("send_user_response")).toHaveLength(0);
  });

  it("adds each card's answer to what is staged, shows a card its own only, and takes back only that", async () => {
    useActivityStore.setState({ bySession: { "s-1": "busy" }, busyBySession: {}, pauseDetailBySession: {} });
    const first = { choice_id: "c-1", picked: "neither" };
    slot = { text: "after this, the docs", picks: [first] };
    pending = [card(), card({ id: 2, choice_id: "c-2", prompt: "Which colour?" })];
    renderQueue("/relay/queue?card=c-2");
    const cardEl = await screen.findByRole("region", { name: /Question from/ });
    expect(await within(cardEl).findByText(
      "The session is working. If you answer now, your answer goes out with what you staged for it already, when its turn ends.",
    )).toBeInTheDocument();
    expect(within(cardEl).queryByRole("button", { name: "Take it back" })).toBeNull();
    expect(within(cardEl).queryByText(/neither/)).toBeNull();
    fireEvent.click(within(cardEl).getByRole("button", { name: /Yes/ }));
    expect(await within(cardEl).findByText("Answer: “Yes”")).toBeInTheDocument();
    expect(slot).toEqual({ text: "after this, the docs", picks: [first, { choice_id: "c-2", picked: "Yes" }] });
    // The second click of the double click that staged it takes nothing back.
    fireEvent.click(within(cardEl).getByRole("button", { name: "Take it back" }), { detail: 2 });
    expect(within(cardEl).getByRole("button", { name: "Take it back" })).toBeEnabled();
    fireEvent.click(within(cardEl).getByRole("button", { name: "Take it back" }));
    await waitFor(() => expect(within(cardEl).getByRole("button", { name: /Yes/ })).toBeEnabled());
    expect(slot).toEqual({ text: "after this, the docs", picks: [first] });
    // After the turn, before the delivery, a send would overtake it.
    act(() => useActivityStore.setState({ bySession: { "s-1": "idle" } }));
    expect(within(cardEl).getByRole("button", { name: /Yes/ })).toBeDisabled();
    expect(within(cardEl).getByRole("status")).toHaveTextContent(/not delivered yet/);
    expect(calls("unstage_user_response")).toHaveLength(0);
  });

  it("sees that this card was answered elsewhere since the slot was read", async () => {
    useActivityStore.setState({ bySession: { "s-1": "busy" }, busyBySession: {}, pauseDetailBySession: {} });
    pending = [card()];
    renderQueue();
    const yes = await screen.findByRole("button", { name: /Yes/ });
    await waitFor(() => expect(yes).toBeEnabled());
    slot = { text: "", picks: [{ choice_id: "c-1", picked: "on the session's page" }] };
    fireEvent.click(yes);
    expect(await screen.findByText("Not staged: an answer to this card is staged already")).toBeInTheDocument();
    expect(screen.getByText("Answer: “on the session's page”")).toBeInTheDocument();
    expect(calls("stage_user_response")).toHaveLength(0);
  });

  it("decides nothing by the second click of a double click", async () => {
    pending = [gate({ choice_id: "g-1" }), card()];
    const router = renderQueue("/relay/queue?card=g-1");
    for (const name of [/^Approve/, /^Reject/]) {
      fireEvent.click(await screen.findByRole("button", { name }), { detail: 2 });
    }
    fireEvent.click(screen.getByRole("button", { name: "Discard" }));
    fireEvent.click(screen.getByRole("button", { name: "Discard it" }), { detail: 2 });
    await act(() => router.navigate("/relay/queue?card=c-1"));
    fireEvent.click(await screen.findByRole("button", { name: /Yes/ }), { detail: 2 });
    for (const command of ["resolve_choice", "discard_choice", "send_user_response"]) expect(calls(command)).toHaveLength(0);
  });

  it("draws what an option names between backticks as code, and sends the option as it was offered", async () => {
    const option = "Merge `feature-x` into `main` now";
    pending = [card({ options: [option, "No"] })];
    renderQueue();
    const button = (await screen.findByText(/^Merge/, { selector: ".rl-opt > span" })).parentElement!;
    expect(button).toHaveTextContent(/^1Merge feature-x into main now$/);
    expect(Array.from(button.querySelectorAll("code"), (c) => c.textContent)).toEqual(["feature-x", "main"]);
    // One item of the button's row, so that its words wrap as one sentence.
    expect(Array.from(button.children, (c) => c.tagName)).toEqual(["KBD", "SPAN"]);
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await waitFor(() => expect(calls("send_user_response")[0][1]).toMatchObject({ picks: [{ choice_id: "c-1", picked: option }] }));
  });

  it("picks by number on the focused card", async () => {
    pending = [card({ options: ["main", "next"] })];
    renderQueue();
    const cardEl = await screen.findByRole("region", { name: /Question from/ });
    await waitFor(() => expect(within(cardEl).getByRole("button", { name: /next/ })).toBeEnabled());
    cardEl.focus();
    fireEvent.keyDown(cardEl, { key: "2" });
    await waitFor(() => expect(calls("send_user_response")[0][1]).toMatchObject({ picks: [{ choice_id: "c-1", picked: "next" }] }));
  });
});

describe("Discard", () => {
  it("asks first, sends no answer, and says so", async () => {
    pending = [gate()];
    renderQueue();
    const cardEl = await screen.findByRole("region", { name: /Approval from/ });
    fireEvent.click(within(cardEl).getByRole("button", { name: "Discard" }));
    expect(within(cardEl).getByRole("alert")).toHaveTextContent(/nothing is sent to the agent.*counts as not approved/);
    // While it asks, the card's keys decide nothing; Keep it leaves all as it was.
    cardEl.focus();
    fireEvent.keyDown(cardEl, { key: "a" });
    fireEvent.click(within(cardEl).getByRole("button", { name: "Keep it" }));
    expect(within(cardEl).getByRole("button", { name: /Approve/ })).toBeEnabled();
    expect(calls("discard_choice")).toHaveLength(0);
    fireEvent.click(within(cardEl).getByRole("button", { name: "Discard" }));
    pending = [];
    fireEvent.click(within(cardEl).getByRole("button", { name: "Discard it" }));
    expect(await screen.findByText("Discarded.")).toBeInTheDocument();
    expect(calls("discard_choice").map(([, a]) => a)).toEqual([{ choiceId: "c-1" }]);
    expect(calls("resolve_choice")).toHaveLength(0);
    expect(calls("send_user_response")).toHaveLength(0);
  });

  it("says when the card was gone before it", async () => {
    discarded = false;
    pending = [card()];
    renderQueue();
    const discard = await screen.findByRole("button", { name: "Discard" });
    await waitFor(() => expect(discard).toBeEnabled());
    fireEvent.click(discard);
    fireEvent.click(screen.getByRole("button", { name: "Discard it" }));
    expect(await screen.findByText("Not discarded: the card is not open any more")).toBeInTheDocument();
  });
});

describe("the selection", () => {
  it("keeps the open card, and what was typed on it, when an urgent one comes ahead of it", async () => {
    pending = [gate({ prompt: "First gate?\n`git push`" })];
    const router = renderQueue();
    const reason = await screen.findByLabelText("Rejection reason");
    fireEvent.change(reason, { target: { value: "not yet" } });
    // An urgent card arrives ahead of it.
    pending = [gate({ choice_id: "c-u", urgent_reason: "prod is down", asked_at: "2026-12-21T09:00:00Z" }), ...pending];
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    await screen.findByRole("button", { name: /Urgent approval/ });
    expect(router.state.location.search).toBe("?card=c-1");
    expect(screen.getByLabelText("Rejection reason")).toHaveValue("not yet");
    expect(screen.queryByText("prod is down")).toBeNull();
  });

  it("keeps a rejection draft through a warning and locks the choice through a revision", async () => {
    let finish = () => {};
    resolveReply = () => new Promise((resolve) => (finish = () => resolve({ kind: "resolved" })));
    pending = [gate()];
    renderQueue();
    fireEvent.change(await screen.findByLabelText("Rejection reason"), { target: { value: "needs work" } });
    fireEvent.click(screen.getByRole("button", { name: /^Approve/ }));
    const update = async (extra: Partial<Card>) => {
      pending = [gate(extra)];
      await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    };
    await update({ prompt: gate().prompt + "\n\n⚠ Check again" });
    await screen.findAllByText(/Check again/);
    expect(screen.getByLabelText("Rejection reason")).toHaveValue("needs work");
    expect(screen.getByRole("button", { name: /^Approving/ })).toBeDisabled();
    await update({ asked_at: "2026-12-21T11:00:00Z" });
    await waitFor(() => expect(screen.getByLabelText("Rejection reason")).toHaveValue(""));
    const reject = screen.getByRole("button", { name: /^Reject/ });
    expect(reject).toBeDisabled();
    fireEvent.click(reject);
    expect(calls("resolve_choice")).toHaveLength(1);
    await act(async () => finish());
  });

  it("locks an empty option until its send completes", async () => {
    let finish = () => {};
    const original = mockInvoke.getMockImplementation()!;
    mockInvoke.mockImplementation((cmd, args) => cmd === "send_user_response"
      ? new Promise<void>((resolve) => (finish = resolve)) : original(cmd, args));
    pending = [card({ options: ["", "second"] })];
    renderQueue();
    const question = await screen.findByRole("region", { name: /Question from/ });
    await waitFor(() => expect(question.querySelector(".rl-opt")).toBeEnabled());
    fireEvent.click(question.querySelector(".rl-opt")!);
    const second = within(question).getByRole("button", { name: /second/ });
    expect(second).toBeDisabled();
    fireEvent.click(second);
    expect(calls("send_user_response")).toHaveLength(1);
    await act(async () => finish());
  });

  it("leaves a newer selection alone when an earlier answer settles", async () => {
    let settle: (v: unknown) => void = () => {};
    resolveReply = () => new Promise((r) => (settle = r));
    pending = [gate(), gate({ choice_id: "c-2", prompt: "Second gate?\n`git push`", asked_at: "2026-12-21T11:00:00Z" })];
    const router = renderQueue("/relay/queue?card=c-1");
    fireEvent.click(await screen.findByRole("button", { name: /^Approve/ }));
    await waitFor(() => expect(calls("resolve_choice")).toHaveLength(1));
    // While c-1's answer is in flight, the user picks c-2.
    fireEvent.click(screen.getByRole("button", { name: /Second gate\?/ }));
    await waitFor(() => expect(router.state.location.search).toBe("?card=c-2"));
    await act(async () => settle({ kind: "resolved" }));
    expect(router.state.location.search).toBe("?card=c-2");
    expect(screen.getByRole("region", { name: /Approval from/ })).toHaveTextContent("Second gate?");
  });

  it("stays on its card when a refetch brings a card ahead of it", async () => {
    pending = [card({ choice_id: "c-q", prompt: "Later question?" })];
    renderQueue("/relay/queue?card=c-q");
    expect(await screen.findByRole("region", { name: /Question from/ })).toBeInTheDocument();
    pending = [gate({ choice_id: "c-g" }), ...pending];
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    await screen.findByRole("button", { name: /Approval/ });
    expect(screen.getByRole("region", { name: /Question from/ })).toHaveTextContent("Later question?");
  });

  it("drops a stale confirmation when its card leaves the queue, instead of moving it", async () => {
    pending = [gate(), gate({ choice_id: "c-2", asked_at: "2026-12-21T11:00:00Z" })];
    resolveReply = () => ({ kind: "needs_stale_confirm", command: "git push origin feature", asked_at: null });
    renderQueue("/relay/queue?card=c-1");
    fireEvent.click(await screen.findByRole("button", { name: /Approve/ }));
    expect(await screen.findByRole("button", { name: "Approve it as it stands" })).toBeInTheDocument();
    pending = [pending[1]];
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    expect(await screen.findByText("This card is not open any more.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Approve it as it stands" })).toBeNull();
    expect(calls("resolve_choice")).toHaveLength(1);
  });

  it("says that an open card is gone, and opens none of the others", async () => {
    const others = ["c-2", "c-3"].map((choice_id) => gate({ choice_id, asked_at: "2026-12-21T11:00:00Z" }));
    pending = [gate(), ...others];
    renderQueue("/relay/queue?card=c-1");
    await screen.findByRole("region", { name: /Approval from/ });
    pending = others;
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    expect(await screen.findByText("This card is not open any more.")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: /Approval from/ })).toBeNull();
    expect(screen.getAllByRole("button", { expanded: false })).toHaveLength(2);
  });
});

describe("a card only the user may answer", () => {
  const marked = { user_only_reason: "it spends money" };

  it("is told from the others in the list, and on its receipt", async () => {
    pending = [gate(), gate({ choice_id: "c-2", asked_at: "2026-12-21T11:00:00Z", ...marked })];
    const answered = { status: "answered", picked_option: "Yes", decided_by: "the user", answered_at: "2026-12-21T10:00:00Z" };
    settled = [card({ choice_id: "a", prompt: "Mine?", ...answered, ...marked }), card({ choice_id: "b", prompt: "Any?", ...answered })];
    renderQueue();
    const rows = await screen.findAllByRole("button", { name: /^Approval.*Run: git push/ });
    expect(rows.map((row) => /^Approval · only you/.test(row.textContent!))).toEqual([false, true]);
    fireEvent.click(screen.getByRole("button", { name: "Answered" }));
    expect(await screen.findByRole("article", { name: "Mine?" })).toHaveTextContent("Question, marked only you · ");
    expect(screen.getByRole("article", { name: "Any?" })).not.toHaveTextContent("only you");
  });
});

describe("the queue's reads", () => {
  it("calls the Queue empty by no failed tray read", async () => {
    renderQueue();
    expect(await screen.findByText("No open cards.")).toBeInTheDocument();
    trayFails = true;
    await act(() => queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }));
    expect(await screen.findByText("Not fully read: there can be cards that are not shown.")).toBeInTheDocument();
    expect(screen.queryByText("No open cards.")).toBeNull();
  });

  it("lists answered cards with who decided them", async () => {
    settled = [
      card({ choice_id: "w", status: "withdrawn", answered_at: "2026-12-21T09:00:00Z" }),
      card({ choice_id: "r", kind: "approval", options: ["Approve", "Reject"], prompt: "still running", status: "auto_running" }),
      card({ choice_id: "a", status: "answered", picked_option: "Yes", decided_by: "the user", answered_at: "2026-12-21T10:00:00Z" }),
      card({ choice_id: "b", status: "answered", picked_option: "No", decided_by: null, decided_by_unknown: "actor unreadable", answered_at: "2026-12-21T11:00:00Z" }),
    ];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    expect(await screen.findByText("You answered: Yes")).toBeInTheDocument();
    expect(screen.getByText("Answered: No — who answered is not recorded (actor unreadable)")).toBeInTheDocument();
    expect(screen.getByText("Withdrawn — nobody answered it; who withdrew it is not recorded")).toBeInTheDocument();
    expect(screen.queryByText("still running")).toBeNull();
  });

  it("tells the user's own answers from the Drivers'", async () => {
    settled = [
      card({ choice_id: "a", prompt: "Mine?", status: "answered", picked_option: "Yes", decided_by: "the user", answered_at: "2026-12-21T10:00:00Z" }),
      card({ choice_id: "b", prompt: "Its?", status: "answered", picked_option: "No", decided_by: "driver of s-1 (delegated controller)", answered_at: "2026-12-21T11:00:00Z" }),
      card({ choice_id: "c", prompt: "Nobody's?", status: "withdrawn", answered_at: "2026-12-21T09:00:00Z" }),
    ];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    // "All" is not every card there ever was.
    expect(await screen.findByText(/^Only the cards of the open sessions; Find in record/)).toBeInTheDocument();
    const shown = () => screen.getAllByRole("article").map((a) => a.getAttribute("aria-label"));
    await waitFor(() => expect(shown()).toEqual(["Its?", "Mine?", "Nobody's?"]));
    fireEvent.click(screen.getByRole("button", { name: "Answered by you · 1" }));
    expect(shown()).toEqual(["Mine?"]);
    fireEvent.click(screen.getByRole("button", { name: "Answered by a Driver · 1" }));
    expect(shown()).toEqual(["Its?"]);
    fireEvent.click(screen.getByRole("button", { name: "The rest · 1" }));
    expect(shown()).toEqual(["Nobody's?"]);
    expect(screen.getByText(/^Withdrawn, replaced by a newer card, settled by a rule/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "All · 3" }));
    expect(shown()).toHaveLength(3);
    expect(screen.queryByText(/^Withdrawn, replaced by a newer card/)).toBeNull();
  });

  it("lists what else an answered question offered, once it is opened", async () => {
    const options = ["Merge `feature-x`", "Wait", "Drop it"];
    settled = [
      card({ choice_id: "a", prompt: "Now?", options, status: "answered", picked_option: options[0], decided_by: "the user", answered_at: "2026-12-21T12:00:00Z" }),
      card({ choice_id: "b", prompt: "Own words?", options, status: "answered", picked_option: "Ask me on Monday", decided_by: "the user", answered_at: "2026-12-21T11:00:00Z" }),
      gate({ choice_id: "g", status: "answered", picked_option: "Approve", decided_by: "the user", answered_at: "2026-12-21T10:00:00Z" }),
      card({ choice_id: "r", kind: "request", prompt: "May I?", options: ["Approve", "Reject"], status: "answered", picked_option: "Approve", decided_by: "the user", answered_at: "2026-12-21T09:00:00Z" }),
    ];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    const rows = await screen.findAllByRole("article");
    expect(screen.queryByRole("list")).toBeNull();
    for (const row of rows) fireEvent.click(within(row).getByRole("button"), { detail: 1 });
    const offered = (row: HTMLElement) => within(row).queryAllByRole("listitem").map((li) => li.textContent);
    // The answer reads as it was offered, its code as code.
    expect(rows[0]).toHaveTextContent("You answered: Merge feature-x");
    expect(offered(rows[0])).toEqual(["Wait", "Drop it"]);
    expect(within(rows[0]).getByText("Not picked")).toBeInTheDocument();
    expect(offered(rows[1])).toEqual(["Merge feature-x", "Wait", "Drop it"]);
    expect(within(rows[1]).getByText("What it offered")).toBeInTheDocument();
    // A gate's two say nothing its answer does not; a plain request's do.
    expect(offered(rows[2])).toEqual([]);
    expect(offered(rows[3])).toEqual(["Reject"]);
  });

  it("names a recorded reviewer without inferring a model, and preserves an unknown reader", async () => {
    pending = [gate({ reviewed_by: "hands" })];
    const answered = { status: "answered", picked_option: "Approve", answered_at: "2026-12-21T12:00:00Z" };
    settled = [gate({ ...answered, reviewed_by: "hands" }), gate({ ...answered, choice_id: "other", reviewed_by: "former" })];
    renderQueue();
    const label = /^Reviewed by HANDS · /;
    expect(await screen.findByText(label)).not.toHaveTextContent("Model A");
    fireEvent.click(screen.getByRole("button", { name: "Answered" }));
    expect(await screen.findByText(label)).not.toHaveTextContent("Model A");
    expect(screen.getByText(/^Reviewed by former · /)).toBeInTheDocument();
  });

  it("tells the reviewer's read once on an opened receipt, in the window's clock", async () => {
    const asked = "Run gated command in this session's repo?\n`git push origin feature`\n\nIt publishes the branch.";
    const hosts = "\n\n✅ Review completed by eyes at 10:01Z (Dec 21) — they received the whole text in a turn they completed, and filed nothing blocking.";
    const answered = { status: "answered", picked_option: "Approve", decided_by: "the user" } as const;
    settled = [
      gate({ choice_id: "a", ...answered, prompt: asked + hosts, answered_at: "2026-12-21T12:00:00Z" }),
      // With no read on the row, the host's line is all there is of it.
      gate({ choice_id: "b", ...answered, prompt: asked + hosts, review_state: "unrecorded", reviewed_by: null, reviewed_at: null, answered_at: "2026-12-21T11:00:00Z" }),
    ];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    const rows = await screen.findAllByRole("article");
    for (const row of rows) fireEvent.click(within(row).getByRole("button"), { detail: 1 });
    expect(rows[0]).toHaveTextContent("It publishes the branch.");
    expect(rows[0]).toHaveTextContent(/Reviewed by eyes · /);
    expect(rows[0]).not.toHaveTextContent(/Review completed|10:01Z/);
    expect(rows[1]).toHaveTextContent(/Review completed by eyes at 10:01Z/);
  });

  it("tells the read once also where bot-hq wrote a warning under it, and keeps the warning", async () => {
    const read = (at: string) => `\n\n✅ Review completed by eyes at ${at} — they received the whole text in a turn they completed, and filed nothing blocking.`;
    const warning = "⚠ the script `check.sh`, pinned when this parked, has changed (seen 10:05Z UTC). While that is so an Approve is refused and nothing runs.";
    // The agent's own words can hold such a line too: only bot-hq's, the last, goes.
    const asked = `Run gated command in this session's repo?\n\`sh check.sh\`\n\nIt checks the build.${read("09:00Z (its own words)")}`;
    settled = [
      gate({
        choice_id: "a",
        status: "answered",
        picked_option: "Reject",
        decided_by: "the user",
        answered_at: "2026-12-21T12:00:00Z",
        command_text: "sh check.sh",
        prompt: `${asked}${read("10:01Z (Dec 21)")}\n\n${warning}`,
      }),
    ];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    const row = await screen.findByRole("article");
    fireEvent.click(within(row).getByRole("button"), { detail: 1 });
    expect(row).toHaveTextContent(/It checks the build\..*its own words/);
    expect(row).toHaveTextContent(/pinned when this parked, has changed/);
    expect(row).toHaveTextContent(/Reviewed by eyes · /);
    expect(row).not.toHaveTextContent(/10:01Z/);
  });

  it("goes back a step at a time until every answered card is drawn", async () => {
    settled = Array.from({ length: LEDGER_STEP + 3 }, (_, i) =>
      card({ choice_id: `c${i}`, prompt: `Ask ${i}?`, status: "answered", picked_option: "Yes", decided_by: "the user", answered_at: new Date(Date.UTC(2026, 11, 21, 10, i)).toISOString() }),
    );
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    const older = await screen.findByRole("button", { name: "Older · 3 more" });
    expect(screen.getAllByRole("article")).toHaveLength(LEDGER_STEP);
    expect(screen.queryByText("Ask 0?")).toBeNull();
    fireEvent.click(older);
    expect(screen.getAllByRole("article")).toHaveLength(LEDGER_STEP + 3);
    expect(screen.getByText("Ask 0?")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^Older/ })).toBeNull();
  });

  it("says who withdrew a card by the name the page's head uses, and when in this clock", async () => {
    const at = "2026-12-21T05:13:07.383Z";
    settled = [card({ status: "withdrawn", picked_option: `withdrawn at ${at} by hands: withdraw_question`, answered_at: null })];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    expect(await screen.findByText(`Withdrawn ${formatShort(at)} by HANDS · Model A — nobody answered it`)).toBeInTheDocument();
  });

  it("shows the Driver's reason beside the answer and keeps the rejection intact", async () => {
    const by = { status: "answered", decided_by: "driver of s-1 (delegated controller)", answered_at: "2026-12-21T10:00:00Z" };
    settled = [
      gate({ ...by, choice_id: "yes", picked_option: "Approve", answer_why: "ready to ship" }),
      gate({ ...by, choice_id: "no", picked_option: "Reject — fix it", answer_why: "review missing" }),
    ];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    expect(await screen.findByText("Approved by the Driver “fix the parser #7”: ready to ship")).toBeInTheDocument();
    expect(screen.getByText("Rejected by the Driver “fix the parser #7”: review missing")).toBeInTheDocument();
    expect(screen.getByText(/answered: Reject — fix it/)).toBeInTheDocument();
  });

  it("gives an answered row its command, its session's link and a time", async () => {
    settled = [
      gate({ choice_id: "g", status: "answered", picked_option: "Approve", exit_code: 1, decided_by: "driver of s-1 (delegated controller)", answered_at: "2026-12-21T10:00:00Z" }),
      card({ choice_id: "w", prompt: "Which key?", status: "withdrawn", picked_option: "withdrawn", answered_at: null }),
    ];
    renderQueue();
    fireEvent.click(await screen.findByRole("button", { name: "Answered" }));
    const run = within(await screen.findByRole("article", { name: "Run: git push origin feature" }));
    expect(run.getByRole("link", { name: "fix the parser #7" })).toHaveAttribute("href", "/relay/sessions/s-1");
    expect(run.getByText("The Driver “fix the parser #7” answered: Approve")).toBeInTheDocument();
    // Who read it and when, and how it ended, without opening it.
    expect(run.getByText(`Reviewed by eyes · ${formatShort("2026-12-21T10:01:00Z")}`)).toBeInTheDocument();
    expect(run.getByText("It ran and ended with an error (exit 1)")).toBeInTheDocument();
    // Opened, it says all that was asked, the command with it.
    expect(run.queryByText("git push origin feature")).toBeNull();
    fireEvent.click(run.getByRole("button", { name: "Run: git push origin feature", expanded: false }), { detail: 1 });
    // The second click of a double click does not fold it again.
    fireEvent.click(run.getByRole("button", { expanded: true }), { detail: 2 });
    expect(run.getByText("git push origin feature").tagName).toBe("PRE");
    expect(run.getByRole("button", { expanded: true })).toHaveTextContent(/^Run gated command/);
    // A withdrawn row keeps no time of its own: when it was asked is said as that.
    const gone = within(screen.getByRole("article", { name: "Which key?" }));
    expect(gone.getByText(/^Question ·/)).toHaveTextContent(/· asked \S/);
    expect(gone.getByText(/^Withdrawn — nobody/)).toBeInTheDocument();
  });
});
