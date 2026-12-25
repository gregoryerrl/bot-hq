import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { MemoryRouter } from "react-router-dom";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { ApprovalGate } from "./ApprovalGate";
import { DocumentPane } from "./DocumentPane";
import type { TrayRow } from "./HaltBanner";
import { ScheduledRuns } from "./ScheduledRuns";
import { useActivityStore } from "../stores/activity";
import { useTrayStaging } from "../stores/trayStaging";
import type { Card } from "../relay/cards";
import { QueueCard } from "../relay/QueueCard";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
// No event made in a test is trusted. `hand` says whether the next ones count
// as the user's own; false is what the window tools' presses are.
let hand: boolean;
vi.mock("../relay/byHand", () => ({ byHand: () => hand }));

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
let resolveReply: () => unknown;
beforeEach(() => {
  hand = false;
  tray = [];
  resolveReply = () => ({ kind: "resolved" });
  useActivityStore.setState({ bySession: {}, busyBySession: {}, pauseDetailBySession: {} });
  useTrayStaging.setState({ staged: {} });
  mockInvoke.mockReset();
  mockInvoke.mockImplementation(async (command: string) => {
    if (command === "resolve_choice") return resolveReply();
    if (command === "discard_choice") return true;
    if (command === "list_session_tray") return tray;
    if (command.startsWith("list_") || command === "session_doc_search") return [];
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
