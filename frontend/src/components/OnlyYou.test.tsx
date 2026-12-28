import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { MemoryRouter } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { ApprovalGate } from "./ApprovalGate";
import { ChatInput } from "./ChatInput";
import { DocumentPane } from "./DocumentPane";
import type { TrayRow } from "./HaltBanner";
import { ScheduledRuns } from "./ScheduledRuns";
import { useSessionComposer } from "../hooks/useSessionComposer";
import { useActivityStore } from "../stores/activity";
import { useTrayStaging } from "../stores/trayStaging";
import type { Card } from "../relay/cards";
import { QueueCard } from "../relay/QueueCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
// No event made in a test is trusted. `hand` says whether the next ones count
// as the user's own; false is what the window tools' presses are.
let hand: boolean;
// `true`: each event is judged by its own `isTrusted`, as in the app.
let judged: boolean;
vi.mock("../relay/byHand", () => ({ byHand: (e: Event) => (judged ? e.isTrusted : hand) }));

const mockInvoke = vi.mocked(invoke);
const REASON = "it moves money";

const row = (over: Partial<Card> = {}): Card =>
  ({
    id: 1,
    session_id: "s-1",
    choice_id: "c-1",
    agent: "hands",
    kind: "choice",
    prompt: "Which one?",
    options: ["Yes", "No"],
    status: "pending",
    command_text: null,
    asked_at: "2026-12-21T10:00:00Z",
    urgent_reason: null,
    user_only_reason: REASON,
    stale: false,
    review_state: "not_applicable",
    notes: [],
    ...over,
  }) as Card;
const gate = (over: Partial<Card> = {}) =>
  row({
    kind: "approval",
    options: ["Approve", "Reject"],
    prompt: "Run gated command in this session's repo?\n`make deploy`",
    command_text: "make deploy",
    ...over,
  });

let tray: Card[];
let slot: { text: string; picks: unknown[] } | null;
/** The backend takes no change of the slot. */
let refused: boolean;
let resolveReply: () => unknown;
beforeEach(() => {
  refused = false;
  hand = false;
  judged = false;
  tray = [];
  slot = null;
  resolveReply = () => ({ kind: "resolved" });
  useActivityStore.setState({ bySession: {}, busyBySession: {}, pauseDetailBySession: {} });
  // A successful Stage in the previous composer test can leave a delivery mark.
  useTrayStaging.setState({ staged: {}, held: {}, stagedBox: {} });
  localStorage.clear();
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string, args?: unknown) => {
    const { text, picks } = (args ?? {}) as { text: string; picks: unknown[] };
    if (command === "get_staged_response") return slot;
    if (command === "stage_user_response") {
      // The backend refuses a change of what is not there as it was read.
      const { read } = args as { read?: { held: unknown } };
      if (refused || (read && JSON.stringify(read.held) !== JSON.stringify(slot))) throw new Error("not staged");
      if (!text.trim() && picks.length === 0) throw new Error("nothing to stage");
      slot = { text, picks };
    }
    if (command === "unstage_user_response") slot = null;
    if (command === "resolve_choice") return resolveReply();
    if (command === "discard_choice") return true;
    if (command === "list_session_tray") return tray;
    if (command.startsWith("list_") || ["session_doc_list", "session_doc_search", "cl_index_search"].includes(command)) return [];
    return null;
  });
});

const ANSWERS = ["resolve_choice", "send_user_response", "stage_user_response", "discard_choice"];
const sent = () => mockInvoke.mock.calls.filter(([c]) => ANSWERS.includes(c)).map(([c]) => c);
const inClient = (ui: ReactNode) =>
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <MemoryRouter>{ui}</MemoryRouter>
    </QueryClientProvider>,
  );
const press = (name: string | RegExp) => fireEvent.click(screen.getByRole("button", { name }));
const refusal = () => screen.queryByText(/^Not taken: only your own press answers this card/);

describe("a card for the user alone, in Relay", () => {
  const show = (card: Card) => {
    const onAnswered = vi.fn();
    inClient(<QueueCard card={card} sessionTitle="fix the parser" onAnswered={onAnswered} />);
    return onAnswered;
  };

  it("says why and where to answer it, and a card without the mark says nothing", () => {
    show(gate());
    expect(screen.getByText(/it moves money/)).toHaveTextContent("Only you: it moves money Answer at the Mac.");
    show(gate({ choice_id: "c-2", user_only_reason: null }));
    expect(screen.getAllByText(/Only you:/)).toHaveLength(1);
  });

  it.each<[string, Card, RegExp, string]>([
    ["Approve", gate(), /Approve/, "resolve_choice"],
    ["Reject", gate(), /Reject/, "resolve_choice"],
    ["an option of a question", row(), /Yes/, "send_user_response"],
    ["an option of the agent's own on a gate", gate({ options: ["Ship it", "Hold"] }), /Ship it/, "resolve_choice"],
  ])("takes %s from the user's own click alone", async (_, card, name, command) => {
    const onAnswered = show(card);
    // A question first checks the staged slot. Exercise the hand guard
    // once the control would otherwise accept the press.
    await waitFor(() => expect(screen.getByRole("button", { name })).toBeEnabled());
    press(name);
    expect(refusal()).toHaveAttribute("role", "alert");
    expect(sent()).toEqual([]);
    hand = true;
    press(name);
    await waitFor(() => expect(sent()).toEqual([command]));
    await waitFor(() => expect(onAnswered).toHaveBeenCalledWith("c-1", "sent"));
    expect(refusal()).toBeNull();
  });

  it.each<[string, Card, string, string]>([
    ["A", gate(), "a", "resolve_choice"],
    ["X", gate(), "x", "resolve_choice"],
    ["1", row(), "1", "send_user_response"],
  ])("takes the key %s from the user's own hand alone", async (_, card, key, command) => {
    show(card);
    const el = screen.getByRole("region");
    if (key === "1") await waitFor(() => expect(within(el).getByRole("button", { name: /Yes/ })).toBeEnabled());
    el.focus();
    fireEvent.keyDown(el, { key });
    expect(refusal()).toBeInTheDocument();
    expect(sent()).toEqual([]);
    hand = true;
    fireEvent.keyDown(el, { key });
    await waitFor(() => expect(sent()).toEqual([command]));
  });

  it("sends the words of its own field by the user's own click alone", async () => {
    show(row());
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "neither" } });
    await waitFor(() => expect(screen.getByRole("button", { name: /^Send answer/ })).toBeEnabled());
    press(/^Send answer/);
    expect(refusal()).toBeInTheDocument();
    expect(sent()).toEqual([]);
    hand = true;
    press(/^Send answer/);
    await waitFor(() => expect(sent()).toEqual(["send_user_response"]));
  });

  it("asks for the user's own click again at an aged gate, and to discard it", async () => {
    resolveReply = () => ({ kind: "needs_stale_confirm", command: "make deploy", asked_at: "2026-12-20T10:00:00Z" });
    show(gate());
    hand = true;
    press(/Approve/);
    await screen.findByRole("button", { name: "Approve it as it stands" });
    hand = false;
    press("Approve it as it stands");
    expect(refusal()).toBeInTheDocument();
    expect(sent()).toHaveLength(1);
    press("Not now");
    press(/^Discard/);
    press("Discard it");
    expect(refusal()).toBeInTheDocument();
    expect(sent()).toHaveLength(1);
    hand = true;
    press("Discard it");
    await waitFor(() => expect(sent()).toEqual(["resolve_choice", "discard_choice"]));
  });

  it("stages an answer for the end of the turn by the user's own click alone", async () => {
    useActivityStore.setState({ bySession: { "s-1": "busy" } });
    show(row());
    await waitFor(() => expect(screen.getByRole("button", { name: /Yes/ })).toBeEnabled());
    press(/Yes/);
    expect(refusal()).toBeInTheDocument();
    expect(sent()).toEqual([]);
    hand = true;
    press(/Yes/);
    await waitFor(() => expect(sent()).toEqual(["stage_user_response"]));
  });

  it("leaves a card without the mark as it was: a script's press answers it", async () => {
    show(gate({ user_only_reason: null }));
    press(/Approve/);
    await waitFor(() => expect(sent()).toEqual(["resolve_choice"]));
    expect(refusal()).toBeNull();
  });
});

describe("a card for the user alone, in the classic interface", () => {
  const showGate = (over: Partial<Card> = {}, reply: unknown = { kind: "resolved" }) => {
    const onResolve = vi.fn().mockResolvedValue(reply);
    render(<ApprovalGate rows={[gate(over) as TrayRow]} onResolve={onResolve} />);
    return onResolve;
  };

  it.each<[string, Partial<Card>, string]>([
    ["Approve", {}, "Approve"],
    ["Reject", {}, "Reject"],
    ["an option of the agent's own", { options: ["Ship it", "Hold"] }, "Ship it"],
  ])("says why, and takes %s from the user's own click alone", async (_, over, name) => {
    const onResolve = showGate(over);
    expect(screen.getByTestId("card-only-you")).toHaveTextContent("Only you: it moves money Answer at the Mac.");
    press(name);
    expect(refusal()).toHaveAttribute("role", "alert");
    expect(onResolve).not.toHaveBeenCalled();
    hand = true;
    press(name);
    await waitFor(() => expect(onResolve).toHaveBeenCalledTimes(1));
  });

  it("asks for the user's own click again at an aged gate", async () => {
    const onResolve = showGate({}, { kind: "needs_stale_confirm", command: "make deploy", asked_at: null });
    hand = true;
    press("Approve");
    await screen.findByRole("button", { name: "Run it anyway" });
    hand = false;
    press("Run it anyway");
    expect(refusal()).toBeInTheDocument();
    expect(onResolve).toHaveBeenCalledTimes(1);
    hand = true;
    press("Run it anyway");
    await waitFor(() => expect(onResolve).toHaveBeenCalledTimes(2));
  });

  it("leaves a gate without the mark as it was", async () => {
    const onResolve = showGate({ user_only_reason: null });
    expect(screen.queryByTestId("card-only-you")).toBeNull();
    press("Approve");
    await waitFor(() => expect(onResolve).toHaveBeenCalledTimes(1));
  });

  const openTray = async (card: Card) => {
    tray = [card];
    inClient(<DocumentPane sessionId="s-1" sessionPhase="apply" />);
    fireEvent.click(await screen.findByRole("tab", { name: /tray/i }));
    await screen.findByText("Which one?");
  };
  const type = (value: string) =>
    fireEvent.change(screen.getByPlaceholderText(/Other — type a custom/), { target: { value } });

  it.each<[string, () => void, RegExp]>([
    ["an option", () => press("Yes"), /staged: Yes/],
    ["the Other box", () => type("neither"), /staged: neither/],
    ["“Answered in chat”", () => press("Answered in chat"), /staged: \(answered in my chat message/],
  ])("stages %s by the user's own hand alone", async (_, answer, staged) => {
    await openTray(row());
    expect(screen.getByTestId("card-only-you")).toHaveTextContent(REASON);
    answer();
    expect(refusal()).toBeInTheDocument();
    expect(screen.queryByText(/staged:/)).toBeNull();
    hand = true;
    answer();
    expect(await screen.findByText(staged)).toBeInTheDocument();
    expect(refusal()).toBeNull();
  });

  it("asks before a discard only at the user's own click", async () => {
    await openTray(row());
    press(/discard this card without answering/i);
    expect(refusal()).toBeInTheDocument();
    expect(screen.queryByText(/discard this card\?/i)).toBeNull();
    hand = true;
    press(/discard this card without answering/i);
    expect(await screen.findByText(/discard this card\?/i)).toBeInTheDocument();
  });

  it("takes the approval of a scheduled run back only at the user's own click", () => {
    const runs = (card: Card) => <ScheduledRuns rows={[card as TrayRow]} onCancel={vi.fn()} />;
    const { rerender } = render(runs(gate({ status: "answered", scheduled: true })));
    press("Cancel run");
    expect(refusal()).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
    hand = true;
    press("Cancel run");
    expect(screen.getByRole("dialog", { name: "Cancel this scheduled run?" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Keep it scheduled" }));
    hand = false;
    rerender(runs(gate({ status: "answered", scheduled: true, user_only_reason: null })));
    press("Cancel run");
    expect(screen.getByRole("dialog", { name: "Cancel this scheduled run?" })).toBeInTheDocument();
  });

  it("leaves a question without the mark as it was", async () => {
    await openTray(row({ user_only_reason: null }));
    expect(screen.queryByTestId("card-only-you")).toBeNull();
    press("Yes");
    expect(await screen.findByText(/staged: Yes/)).toBeInTheDocument();
  });
});

/** What the user began with their own press ends with it too. */
describe("the last step on a card for the user alone, in both interfaces", () => {
  const scheduledRun = (over: Partial<Card> = {}) => {
    const onCancel = vi.fn().mockResolvedValue(undefined);
    render(<ScheduledRuns rows={[gate({ status: "answered", scheduled: true, ...over }) as TrayRow]} onCancel={onCancel} />);
    return () => onCancel.mock.calls.length;
  };
  const discard = async (over: Partial<Card> = {}) => {
    tray = [row(over)];
    inClient(<DocumentPane sessionId="s-1" sessionPhase="apply" />);
    fireEvent.click(await screen.findByRole("tab", { name: /tray/i }));
    await screen.findByText("Which one?");
    return () => sent().length;
  };
  const DIALOGS: [string, (over?: Partial<Card>) => Promise<() => number> | (() => number), RegExp, string, string][] = [
    ["cancels a scheduled run", scheduledRun, /^Cancel run$/, "Cancel this scheduled run?", "Cancel run"],
    ["discards a card", discard, /discard this card without answering/i, "Discard this card?", "Discard"],
  ];

  it.each(DIALOGS)("%s once the user's own press confirms it", async (_, open, begin, title, confirm) => {
    const done = await open();
    hand = true;
    press(begin);
    const dialog = within(screen.getByRole("dialog", { name: title }));
    hand = false;
    fireEvent.click(dialog.getByRole("button", { name: confirm }));
    expect(dialog.getByRole("alert")).toHaveTextContent(/^Not taken: only your own press answers this card/);
    expect(done()).toBe(0);
    // Asked anew, it says nothing of the press before.
    fireEvent.click(dialog.getAllByRole("button").find((b) => /^(Keep|Cancel$)/.test(b.textContent ?? ""))!);
    expect(screen.queryByRole("dialog")).toBeNull();
    hand = true;
    press(begin);
    const again = within(screen.getByRole("dialog", { name: title }));
    expect(again.queryByRole("alert")).toBeNull();
    fireEvent.click(again.getByRole("button", { name: confirm }));
    await waitFor(() => expect(done()).toBe(1));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it.each(DIALOGS)("without the mark, %s at a script's press as before", async (_, open, begin, title, confirm) => {
    const done = await open({ user_only_reason: null });
    press(begin);
    fireEvent.click(within(screen.getByRole("dialog", { name: title })).getByRole("button", { name: confirm }));
    await waitFor(() => expect(done()).toBe(1));
  });

  /** The composer of both session pages, over the store the tray stages in. */
  function Composer({ rows, working, sessionId = "s-1" }: { rows: Card[]; working: boolean; sessionId?: string }) {
    const { inputProps } = useSessionComposer(sessionId, rows as TrayRow[]);
    return <ChatInput {...inputProps} activity={working ? "busy" : "idle"} />;
  }
  const other = row({ id: 2, choice_id: "c-2", prompt: "And then?", user_only_reason: null });
  const compose = ({ rows = [row(), other], working = false }: { rows?: Card[]; working?: boolean } = {}) =>
    inClient(<Composer rows={rows} working={working} />);
  const stage = (choice: string, picked: string, held: boolean) => act(() => useTrayStaging.getState().stage("s-1", choice, picked, held));
  const box = () => screen.getByRole("textbox");
  const write = (value: string) => fireEvent.change(box(), { target: { value } });
  const calls = (command: string) => mockInvoke.mock.calls.filter(([c]) => c === command).map(([, a]) => a);
  const picks = (command: string) => calls(command).map((a) => (a as { picks: { choice_id: string }[] }).picks.map((p) => p.choice_id));

  const WAYS: [string, (label: string) => void][] = [
    ["the button", (label) => press(label)],
    ["Enter", () => fireEvent.keyDown(box(), { key: "Enter" })],
    ["Command-Enter", () => fireEvent.keyDown(box(), { key: "Enter", metaKey: true })],
  ];
  const STEPS: [string, boolean, string][] = [
    ["Send", false, "send_user_response"],
    ["Stage", true, "stage_user_response"],
  ];
  for (const [label, working, command] of STEPS) {
    it.each(WAYS)(`${label}s an answer at the user's own press on %s alone, and keeps it and the message until then`, async (_, go) => {
      compose({ working });
      stage("c-1", "Yes", true);
      write("and this");
      await waitFor(() => expect(screen.getByRole("button", { name: label })).toBeEnabled());
      go(label);
      expect(refusal()).toHaveAttribute("role", "alert");
      expect(sent()).toEqual([]);
      expect(box()).toHaveValue("and this");
      expect(screen.getByText("+1 answer")).toBeInTheDocument();
      hand = true;
      go(label);
      await waitFor(() => expect(calls(command)).toMatchObject([{ sessionId: "s-1", text: "and this", picks: [{ choice_id: "c-1", picked: "Yes" }] }]));
      expect(refusal()).toBeNull();
    });

    it(`${label}s an answer without a message at the user's own press alone`, async () => {
      compose({ working });
      stage("c-1", "Yes", true);
      await waitFor(() => expect(screen.getByRole("button", { name: label })).toBeEnabled());
      press(label);
      expect(refusal()).toBeInTheDocument();
      expect(sent()).toEqual([]);
      hand = true;
      press(label);
      await waitFor(() => expect(picks(command)).toEqual([["c-1"]]));
    });

    it(`${label}s at a script's press, as before, what holds no such answer`, async () => {
      compose({ working });
      stage("c-2", "No", false);
      write("and this");
      press(label);
      await waitFor(() => expect(picks(command)).toEqual([["c-2"]]));
      expect(refusal()).toBeNull();
    });
  }

  it("sends a plain message at a script's press, as before", async () => {
    compose();
    write("and this");
    fireEvent.keyDown(box(), { key: "Enter" });
    await waitFor(() => expect(calls("broadcast_message")).toHaveLength(1));
  });

  // Each with the submits that reach the form.
  it.each<[string, boolean[], () => void]>([
    ["a script's click on Send", [], () => screen.getByRole<HTMLButtonElement>("button", { name: "Send" }).click()],
    ["a submit a script asked for", [true], () => box().closest("form")!.requestSubmit()],
    ["one asked for in the button's name", [true], () => box().closest("form")!.requestSubmit(screen.getByRole("button", { name: "Send" }))],
  ])("does not take the browser's own submit for a press: %s", async (_, submits, go) => {
    judged = true;
    compose();
    stage("c-1", "Yes", true);
    // The browser trusts it, whoever began it.
    const trusted: boolean[] = [];
    box().closest("form")!.addEventListener("submit", (e) => trusted.push(e.isTrusted));
    act(go);
    expect(trusted).toEqual(submits);
    expect(refusal()).toBeInTheDocument();
    expect(sent()).toEqual([]);
  });

  describe("an answer that nobody pressed Send for", () => {
    const queue = () => {
      slot = { text: "later", picks: [] };
    };

    it("joins the staged message by the press that made it", async () => {
      queue();
      compose({ working: true });
      await screen.findByTestId("staged-caption");
      stage("c-1", "Yes", true);
      await waitFor(() => expect(picks("stage_user_response")).toEqual([["c-1"]]));
      // It is part of what is staged now, and stays with the next pick.
      stage("c-2", "No", false);
      await waitFor(() => expect(picks("stage_user_response")).toEqual([["c-1"], ["c-1", "c-2"]]));
    });

    /** What was staged is delivered, as the store hears of it. */
    const delivered = () => act(() => useTrayStaging.getState().clear("s-1"));
    const settled = () => act(() => new Promise((r) => setTimeout(r, 20)));

    it("stays where the staged message did not take it", async () => {
      queue();
      compose({ working: true });
      await screen.findByTestId("staged-caption");
      refused = true;
      stage("c-1", "Yes", true);
      await settled();
      expect(picks("stage_user_response")).toEqual([["c-1"], ["c-1"], ["c-1"]]);
      delivered();
      expect(useTrayStaging.getState().staged["s-1"]).toEqual({ "c-1": "Yes" });
    });

    it.each([
      ["read", "get_staged_response"],
      ["write", "stage_user_response"],
    ])("is not taken along by a later pick when its own %s failed", async (_, failing) => {
      queue();
      compose({ working: true });
      await screen.findByTestId("staged-caption");
      const answer = mockInvoke.getMockImplementation()!;
      // A read failure ends the run. Refuse every write of this press,
      // including both retries, then let the queued press through.
      const limit = failing === "stage_user_response" ? 3 : 1;
      let failed = 0;
      mockInvoke.mockImplementation(async (command, args) => {
        if (failed === limit || command !== failing) return answer(command, args);
        failed++;
        throw new Error("no answer");
      });
      stage("c-1", "Yes", true);
      // One that waits its turn meanwhile, and one made after it.
      stage("c-2", "No", false);
      await settled();
      expect(failed).toBe(limit);
      expect(slot).toEqual({ text: "later", picks: [{ choice_id: "c-2", picked: "No" }] });
      stage("c-2", "Yes", false);
      await settled();
      expect(slot).toEqual({ text: "later", picks: [{ choice_id: "c-2", picked: "Yes" }] });
      expect(useTrayStaging.getState()).toMatchObject({ staged: { "s-1": { "c-1": "Yes" } }, held: { "s-1": ["c-1"] } });
      // Picked again, it joins by that press.
      stage("c-1", "No", true);
      await settled();
      expect(slot).toMatchObject({ picks: [{ choice_id: "c-2" }, { choice_id: "c-1", picked: "No" }] });
    });

    it.each([
      ["before it is read again", "get_staged_response"],
      ["before it is written", "stage_user_response"],
    ])("does not stage a message anew that was delivered %s", async (_, at) => {
      queue();
      compose({ working: true });
      await screen.findByTestId("staged-caption");
      const answer = mockInvoke.getMockImplementation()!;
      mockInvoke.mockImplementation(async (command, args) => {
        if (command === at) slot = null;
        return answer(command, args);
      });
      stage("c-1", "Yes", true);
      await settled();
      expect(slot).toBeNull();
      delivered();
      expect(useTrayStaging.getState().staged["s-1"]).toEqual({ "c-1": "Yes" });
    });

    it("rides with a second pick made before the first is written, and leaves when it is undone", async () => {
      queue();
      compose({ working: true });
      await screen.findByTestId("staged-caption");
      stage("c-1", "Yes", true);
      stage("c-2", "No", false);
      await settled();
      expect(slot).toMatchObject({ text: "later", picks: [{ choice_id: "c-1" }, { choice_id: "c-2" }] });
      stage("c-1", "No", true);
      act(() => useTrayStaging.getState().unstage("s-1", "c-1"));
      await settled();
      expect(slot).toMatchObject({ text: "later", picks: [{ choice_id: "c-2" }] });
      delivered();
      expect(useTrayStaging.getState().staged["s-1"] ?? {}).toEqual({});
    });

    it("is not taken along by another pick, nor by the page opened again, and outlives the delivery", async () => {
      stage("c-1", "Yes", true);
      queue();
      const { unmount } = compose({ working: true });
      await screen.findByTestId("staged-caption");
      expect(sent()).toEqual([]);
      stage("c-2", "No", false);
      await waitFor(() => expect(picks("stage_user_response")).toEqual([["c-2"]]));
      unmount();
      compose({ working: true });
      await screen.findByTestId("staged-caption");
      stage("c-2", "Yes", false);
      await waitFor(() => expect(picks("stage_user_response")).toEqual([["c-2"], ["c-2"]]));
      act(() => useTrayStaging.getState().clear("s-1"));
      expect(useTrayStaging.getState().staged["s-1"]).toEqual({ "c-1": "Yes" });
    });

    it("does not join when the page comes to its session from another one", async () => {
      stage("c-1", "Yes", true);
      queue();
      // Read before: what is staged is known as the page comes.
      const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
      client.setQueryData(["get_staged_response", { sessionId: "s-1" }], slot);
      const at = (sessionId: string) => (
        <QueryClientProvider client={client}>
          <Composer rows={[row(), other]} working sessionId={sessionId} />
        </QueryClientProvider>
      );
      const { rerender } = render(at("s-2"));
      await settled();
      rerender(at("s-1"));
      await settled();
      stage("c-2", "No", false);
      await settled();
      expect(picks("stage_user_response")).toEqual([["c-2"]]);
      expect(useTrayStaging.getState().held["s-1"]).toEqual(["c-1"]);
    });

    it("waits for the user's press again once what they staged was taken back", async () => {
      compose({ working: true });
      // The slot has been read: empty.
      await act(() => new Promise((r) => setTimeout(r)));
      stage("c-1", "Yes", true);
      hand = true;
      press("Stage");
      await screen.findByTestId("staged-caption");
      expect(picks("stage_user_response")).toEqual([["c-1"]]);
      hand = false;
      press(/^Staged/);
      await waitFor(() => expect(calls("unstage_user_response")).toHaveLength(1));
      await waitFor(() => expect(screen.queryByTestId("staged-caption")).toBeNull());
      expect(useTrayStaging.getState().held["s-1"]).toEqual(["c-1"]);
      await waitFor(() => expect(screen.getByRole("button", { name: "Stage" })).toBeEnabled());
      press("Stage");
      expect(refusal()).toBeInTheDocument();
      expect(picks("stage_user_response")).toHaveLength(1);
    });
  });

  it("holds what the tray staged by the user's press until they send it", async () => {
    tray = [row()];
    hand = true;
    inClient(<DocumentPane sessionId="s-1" sessionPhase="apply" />);
    fireEvent.click(await screen.findByRole("tab", { name: /tray/i }));
    await screen.findByText("Which one?");
    press("Yes");
    expect(useTrayStaging.getState().held["s-1"]).toEqual(["c-1"]);
    press("undo");
    expect(useTrayStaging.getState().held["s-1"]).toEqual([]);
  });
});
