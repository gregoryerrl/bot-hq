import { act, render, screen, fireEvent, waitFor, within } from "@testing-library/react";
import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { DriverChat } from "./DriverChat";
import { Providers } from "../Providers";
import { useDriverSend } from "../stores/driverSend";
import type {
  DriverActivityView,
  DriverHistoryView,
  DriverRequestRecordView,
  DriverRequestView,
  DriverStandingView,
  DriverStatusView,
  DriverTurnView,
} from "../lib/bindings";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-notification", () => ({
  isPermissionGranted: vi.fn(async () => true),
  requestPermission: vi.fn(async () => "granted"),
  sendNotification: vi.fn(),
}));
const mockInvoke = vi.mocked(invoke);
const mockListen = vi.mocked(listen);

const standing = (over: Partial<DriverStandingView> = {}): DriverStandingView => ({ kind: "absent", why: null, held_up: null, exit: null, under_it: null, thread: null, ...over });

const running = (): DriverStandingView =>
  standing({
    kind: "running",
    thread: { id: "thr_1", model: "gpt-6-astra", model_provider: "openai", approval_policy: "on-request", approvals_reviewer: null, sandbox: '{"type":"workspaceWrite"}', cwd: "/repo", reasoning_effort: null },
  });

const status = (over: Partial<DriverStatusView> = {}): DriverStatusView => ({
  conversation: null,
  standing: standing(),
  turn: null,
  waiting: 0,
  generation: 0,
  broken_work: 0,
  trouble: null,
  requests_trouble: null,
  activity: [],
  activity_dropped: 0,
  other_threads: 0,
  has_last_words: false,
  requests: [],
  records: [],
  records_problem: null,
  message_chars: 100_000,
  ...over,
});

const turn = (over: Partial<DriverTurnView> = {}): DriverTurnView => ({
  id: 1,
  at: "2026-11-13T04:00:00.000Z",
  from: "user",
  over: "chat",
  text: "What is open?",
  cut: false,
  conversation: "c-now",
  opened: true,
  turn_id: null,
  phase: null,
  delivery: "submitted",
  delivery_note: null,
  left: false,
  ...over,
});

const did = (over: Partial<DriverActivityView> = {}): DriverActivityView => ({
  seq: 1,
  at: "2026-11-13T04:00:01.000Z",
  kind: "tool",
  item: "item-1",
  over: true,
  after_turn: 1,
  title: "tasks_list",
  detail: "asked with: {}\nsuccess: true\nanswer: []",
  ...over,
});

const commandBody = { threadId: "thr_1", turnId: "t1", itemId: "item_9", startedAtMs: 1, command: "git push origin main", cwd: "/repo", reason: "it reaches the remote", availableDecisions: ["accept", "decline", "cancel"] };

const request = (over: Partial<DriverRequestView> = {}): DriverRequestView => ({ row: 11, method: "item/commandExecution/requestApproval", body_json: JSON.stringify(commandBody), shown: true, ...over });

const record = (over: Partial<DriverRequestRecordView> = {}): DriverRequestRecordView => ({
  row: 10,
  method: "item/commandExecution/requestApproval",
  body_json: JSON.stringify(commandBody),
  standing: "Answered by you; your answer was queued for Codex",
  answer_json: '{"decision":"accept"}',
  why: null,
  at: "2026-11-13T03:00:00.000Z",
  answered_at: "2026-11-13T03:00:05.000Z",
  ...over,
});

const page = (turns: DriverTurnView[], more = false): DriverHistoryView => ({ turns, more });

/** What each command answers with; a function is called with the command's arguments. */
function answers(table: Record<string, unknown>) {
  mockInvoke.mockImplementation(async (cmd: string, args?: unknown) => {
    if (cmd === "get_session_runtime") return [];
    if (!(cmd in table)) throw { kind: "Internal", message: `no answer for ${cmd}` };
    const answer = table[cmd];
    return typeof answer === "function" ? (answer as (a: unknown) => unknown)(args) : answer;
  });
}
const asked = (cmd: string) => mockInvoke.mock.calls.filter(([c]) => c === cmd).map(([, args]) => args);

function renderChat(project = "pilot") {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const view = render(
    <QueryClientProvider client={qc}>
      <DriverChat project={project} ready />
    </QueryClientProvider>,
  );
  /** Read the Driver again, as a `native:driver` event would make the window do. */
  const again = () => qc.invalidateQueries({ predicate: (query) => String(query.queryKey[0]).startsWith("native_driver_") });
  return { ...view, again };
}

const box = () => screen.getByLabelText("A message for the Driver") as HTMLTextAreaElement;
const type = (text: string) => fireEvent.change(box(), { target: { value: text } });
const send = () => fireEvent.click(screen.getByRole("button", { name: "Send" }));

let visibility: DocumentVisibilityState = "visible";

/** How much of something is in view, as the browser tells whoever watches it. */
type Seen = { target: Element; isIntersecting: boolean; intersectionRatio: number };

/** A stand-in for the browser's watcher of what is in view (jsdom has none). */
class FakeObserver {
  static all: FakeObserver[] = [];
  /** Whether whatever is watched counts as fully in view from the moment it is watched. */
  static auto = true;
  targets: Element[] = [];
  constructor(public tell: (entries: Seen[]) => void) {
    FakeObserver.all.push(this);
  }
  observe(target: Element) {
    this.targets.push(target);
    if (FakeObserver.auto) {
      setTimeout(() => {
        if (this.targets.includes(target)) act(() => this.tell([{ target, isIntersecting: true, intersectionRatio: 1 }]));
      }, 0);
    }
  }
  unobserve() {}
  disconnect() {
    this.targets = [];
  }
}

/** Say how much of the head of the request `row` is in view. */
const see = (row: number, ratio: number) => {
  const target = screen.getByTestId(`driver-request-head-${row}`);
  act(() => {
    for (const observer of FakeObserver.all) {
      if (observer.targets.includes(target)) observer.tell([{ target, isIntersecting: ratio > 0, intersectionRatio: ratio }]);
    }
  });
};

beforeEach(() => {
  mockInvoke.mockReset();
  visibility = "visible";
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => visibility });
  useDriverSend.setState({ byProject: {} });
  FakeObserver.all = [];
  FakeObserver.auto = true;
  vi.stubGlobal("IntersectionObserver", FakeObserver);
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("DriverChat — a message", () => {
  it("begins a conversation when none is there, under an id of its own, and clears the box once it is taken", async () => {
    answers({
      native_driver_status: status(),
      native_driver_history: page([]),
      native_driver_send: { turn: 1, conversation: "c-new", delivery: "waiting", already: false },
    });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Not started"));
    expect(screen.getByText(/begins a new conversation and starts the project's Driver/)).toBeTruthy();
    type("What is open?");
    send();
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(1));
    const sent = asked("native_driver_send")[0] as { project: string; request: string; conversation: string | null; text: string };
    expect(sent).toMatchObject({ project: "pilot", conversation: null, text: "What is open?" });
    expect(sent.request).toMatch(/^[A-Za-z0-9_-]{8,64}$/);
    await waitFor(() => expect(box().value).toBe(""));
  });

  it("names the conversation that is there", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running() }),
      native_driver_history: page([turn()]),
      native_driver_send: { turn: 2, conversation: "c-now", delivery: "waiting", already: false },
    });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Running"));
    type("And then?");
    send();
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(1));
    expect(asked("native_driver_send")[0]).toMatchObject({ project: "pilot", conversation: "c-now", text: "And then?" });
  });

  it("keeps a refused message in the box, and sends it again only as a new message", async () => {
    let refuse = true;
    answers({
      native_driver_status: status(),
      native_driver_history: page([]),
      native_driver_send: () => {
        if (refuse) throw { kind: "Conflict", message: "the message could not be saved: the database is busy" };
        return { turn: 1, conversation: "c-new", delivery: "waiting", already: false };
      },
    });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing")).toBeTruthy());
    type("Hello.");
    send();
    const refusal = await screen.findByRole("alert");
    expect(refusal.textContent).toMatch(/The message was not taken/);
    expect(refusal.textContent).toMatch(/could not be saved: the database is busy/);
    // What was written is still there. It was refused, so nothing of it is on record: sending
    // it again is a new message, under an id of its own.
    expect(box().value).toBe("Hello.");
    refuse = false;
    send();
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(2));
    const ids = (asked("native_driver_send") as { request: string }[]).map((call) => call.request);
    expect(ids[1]).not.toBe(ids[0]);
    await waitFor(() => expect(box().value).toBe(""));
  });

  // Finding 51363b42: a message is one attempt, whole. Its answer can get lost before or after
  // it was saved, and the conversation can be another one by the time it is sent again.
  it("asks again about the same message, for the conversation it was written for, when its answer was lost", async () => {
    let now = status({ conversation: "c-A", standing: running() });
    const replies: (() => unknown)[] = [
      () => {
        // Nothing was saved, and no answer says so.
        throw { kind: "Internal", message: "the answer was lost" };
      },
      () => {
        throw { kind: "Conflict", message: "that conversation has ended: the message was not saved or sent. Your next message begins a new conversation." };
      },
      () => ({ turn: 9, conversation: "c-B", delivery: "waiting", already: false }),
    ];
    answers({ native_driver_status: () => now, native_driver_history: page([]), native_driver_send: () => replies.shift()!() });
    const { again } = renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Running"));
    type("Go on.");
    send();
    // Not a refusal: whether it was taken is not known, and it is said so.
    await waitFor(() => expect(screen.getByText("Whether the message was taken could not be confirmed")).toBeTruthy());
    expect(screen.queryByText("The message was not taken")).toBeNull();
    expect(box().value).toBe("Go on.");
    // What is not known of it stays said until it is known: it cannot be put aside.
    expect(screen.queryByRole("button", { name: "dismiss" })).toBeNull();

    // Conversation A ends and B begins. The message is still the one it was: for A.
    now = status({ conversation: "c-B", standing: running() });
    await again();
    await waitFor(() => expect(screen.getByText(/not the one a new message would be for now/)).toBeTruthy());
    fireEvent.click(screen.getByRole("button", { name: "Send again" }));
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(2));
    const [first, second] = asked("native_driver_send") as { request: string; conversation: string | null }[];
    expect(second).toMatchObject({ request: first.request, conversation: "c-A", text: "Go on." });
    // bot-hq says what became of it: it was not saved. Only now is sending it a new message,
    // for the conversation that is there, and that takes another click.
    await waitFor(() => expect(screen.getByRole("alert").textContent).toMatch(/that conversation has ended: the message was not saved or sent/));
    expect(box().value).toBe("Go on.");
    send();
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(3));
    const third = asked("native_driver_send")[2] as { request: string; conversation: string | null };
    expect(third.request).not.toBe(first.request);
    expect(third.conversation).toBe("c-B");
  });

  it("finds a message that was saved though its answer was lost, also when another conversation is there by then", async () => {
    let now = status({ conversation: "c-A", standing: running() });
    let first = true;
    answers({
      native_driver_status: () => now,
      native_driver_history: page([]),
      native_driver_send: () => {
        if (first) {
          // It was saved for conversation A, and the answer never arrived.
          first = false;
          throw new Error("IPC channel closed");
        }
        return { turn: 5, conversation: "c-A", delivery: "submitted", already: true };
      },
    });
    const { again } = renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Running"));
    type("Go on.");
    send();
    await waitFor(() => expect(screen.getByText("Whether the message was taken could not be confirmed")).toBeTruthy());
    now = status({ conversation: "c-B", standing: running() });
    await again();
    fireEvent.click(await screen.findByRole("button", { name: "Send again" }));
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(2));
    const [one, two] = asked("native_driver_send") as { request: string; conversation: string | null }[];
    expect(two).toMatchObject({ request: one.request, conversation: "c-A" });
    // It was on record: nothing was sent a second time, and the box is free again.
    await waitFor(() => expect(screen.getByText(/was on record already/)).toBeTruthy());
    expect(box().value).toBe("");
    expect(screen.queryByText("Whether the message was taken could not be confirmed")).toBeNull();
  });

  it("makes another text a new message, for the conversation that is there, also after an unconfirmed one", async () => {
    let first = true;
    answers({
      native_driver_status: status({ conversation: "c-A", standing: running() }),
      native_driver_history: page([]),
      native_driver_send: () => {
        if (first) {
          first = false;
          throw { kind: "Internal", message: "the answer was lost" };
        }
        return { turn: 6, conversation: "c-A", delivery: "waiting", already: false };
      },
    });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Running"));
    type("Go on.");
    send();
    await screen.findByRole("button", { name: "Send again" });
    // Another text is not that message: the button is Send again, and the id is new.
    type("Go on, please.");
    expect(screen.queryByRole("button", { name: "Send again" })).toBeNull();
    send();
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(2));
    const [one, two] = asked("native_driver_send") as { request: string; text: string }[];
    expect(two.request).not.toBe(one.request);
    expect(two.text).toBe("Go on, please.");
  });

  it("keeps a message that is on its way while its page is away, and clears the box when it was taken", async () => {
    let release: (value: unknown) => void = () => {};
    answers({ native_driver_status: status(), native_driver_history: page([]), native_driver_send: () => new Promise((resolve) => (release = resolve)) });
    const first = renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing")).toBeTruthy());
    type("Hello.");
    send();
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(1));
    // The user leaves the page, and comes back while the message is still on its way.
    first.unmount();
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing")).toBeTruthy());
    expect(box().value).toBe("Hello.");
    expect(box().disabled).toBe(true);
    expect(asked("native_driver_send")).toHaveLength(1);
    release({ turn: 1, conversation: "c-new", delivery: "waiting", already: false });
    await waitFor(() => expect(box().value).toBe(""));
    expect(box().disabled).toBe(false);
  });

  it("keeps a message whose answer was lost while its page is away: it is the same message when the user is back", async () => {
    let first = true;
    answers({
      native_driver_status: status({ conversation: "c-A", standing: running() }),
      native_driver_history: page([]),
      native_driver_send: () => {
        if (first) {
          first = false;
          throw { kind: "Internal", message: "the answer was lost" };
        }
        return { turn: 5, conversation: "c-A", delivery: "submitted", already: true };
      },
    });
    const before = renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Running"));
    type("Go on.");
    send();
    await screen.findByRole("button", { name: "Send again" });
    before.unmount();
    renderChat();
    // Back on the page: what was written is in the box, with what is known of it, under the same id.
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Running"));
    expect(box().value).toBe("Go on.");
    expect(screen.getByText("Whether the message was taken could not be confirmed")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Send again" }));
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(2));
    const [one, two] = asked("native_driver_send") as { request: string; conversation: string | null }[];
    expect(two).toMatchObject({ request: one.request, conversation: "c-A" });
    await waitFor(() => expect(box().value).toBe(""));
  });

  it("sends on Enter, and not on Shift+Enter or while a word is being composed", async () => {
    answers({
      native_driver_status: status(),
      native_driver_history: page([]),
      native_driver_send: { turn: 1, conversation: "c-new", delivery: "waiting", already: false },
    });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing")).toBeTruthy());
    type("Hello.");
    fireEvent.keyDown(box(), { key: "Enter", shiftKey: true });
    fireEvent.keyDown(box(), { key: "Enter", isComposing: true });
    expect(asked("native_driver_send")).toHaveLength(0);
    fireEvent.keyDown(box(), { key: "Enter" });
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(1));
  });

  it("takes no message while the conversation is ending, and says why", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: standing({ kind: "ending", why: "you ended the conversation" }) }),
      native_driver_history: page([]),
    });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Ending"));
    expect(box().disabled).toBe(true);
    expect(screen.getByText(/A message can begin a new one once it has ended/)).toBeTruthy();
    expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("sends nothing for an empty box, and nothing twice while an answer is on its way", async () => {
    let release: (value: unknown) => void = () => {};
    answers({
      native_driver_status: status(),
      native_driver_history: page([]),
      native_driver_send: () => new Promise((resolve) => (release = resolve)),
    });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing")).toBeTruthy());
    type("   ");
    expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(true);
    type("Hello.");
    // Two clicks before the window has drawn that the first was taken: the button is still
    // enabled for the second, and the message goes out once all the same.
    const button = screen.getByRole("button", { name: "Send" });
    await act(async () => {
      button.click();
      button.click();
    });
    await waitFor(() => expect(asked("native_driver_send")).toHaveLength(1));
    expect(box().disabled).toBe(true);
    release({ turn: 1, conversation: "c-new", delivery: "waiting", already: false });
    await waitFor(() => expect(box().disabled).toBe(false));
    expect(asked("native_driver_send")).toHaveLength(1);
  });
});

describe("DriverChat — what was said and done", () => {
  it("shows the turns with who said each, what the Driver did between them, and what became of a message", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), turn: { id: "t1", since: "2026-11-13T04:00:00.000Z" }, waiting: 1, activity: [did({ seq: 1, after_turn: 1 }), did({ seq: 2, after_turn: 2, kind: "command", title: "git status", over: false, detail: "in: /repo" })] }),
      native_driver_history: page([
        turn({ id: 1 }),
        turn({ id: 2, from: "driver", text: "One task is **open**.", delivery: null, opened: false, phase: "final_answer" }),
        turn({ id: 3, text: "And then?", delivery: "handing", left: true, opened: false }),
        turn({ id: 4, from: "somebody", text: "Who am I?", delivery: null, opened: false }),
      ]),
    });
    renderChat();
    const conversation = await screen.findByTestId("driver-conversation");
    await waitFor(() => expect(within(conversation).getByTestId("driver-turn-4")).toBeTruthy());
    const order = Array.from(conversation.querySelectorAll("[data-testid^='driver-turn-'], [data-testid^='driver-activity-']")).map((node) => node.getAttribute("data-testid"));
    expect(order).toEqual(["driver-turn-1", "driver-activity-1", "driver-turn-2", "driver-activity-2", "driver-turn-3", "driver-turn-4"]);
    expect(within(screen.getByTestId("driver-turn-1")).getByText("You")).toBeTruthy();
    expect(within(screen.getByTestId("driver-turn-2")).getByText("Driver")).toBeTruthy();
    // The Driver's message is rendered as the markdown it is.
    expect(screen.getByTestId("driver-turn-2").querySelector("strong")?.textContent).toBe("open");
    // A message whose hand-over nobody holds is told as that; a sender that is not known is never "You".
    expect(within(screen.getByTestId("driver-turn-3")).getByText(/hand-over was begun.*not on record/)).toBeTruthy();
    expect(within(screen.getByTestId("driver-turn-4")).getByText("Unknown sender")).toBeTruthy();
    // What the Driver did: its kind, its title, and that one is still under way.
    expect(within(screen.getByTestId("driver-activity-1")).getByText("tasks_list")).toBeTruthy();
    expect(within(screen.getByTestId("driver-activity-2")).getByText("under way")).toBeTruthy();
    expect(screen.getByText(/A turn is running/)).toBeTruthy();
    expect(screen.getByText(/1 message of yours waits to be handed to Codex/)).toBeTruthy();
  });

  it("shows bot-hq's own message of a task's turn end as bot-hq's, with what became of it", async () => {
    const told = "[bot-hq, not the user] The session of task 3 (run 7) has ended a turn. What it last said and the task's brief are in the block <external_bot_hq_turn_end> that names the hand-over turn-end-7-0a1b2c3d4e5f.";
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running() }),
      native_driver_history: page([
        turn({ id: 1 }),
        turn({ id: 2, from: "automated", over: "automated", text: told, delivery: "submitted", opened: false }),
        turn({ id: 3, from: "driver", text: "Task 3 reports that all tests pass. Nothing sent.", delivery: null, opened: false, phase: "final_answer" }),
        turn({ id: 4, from: "automated", over: "automated", text: told, delivery: "not_sent", delivery_note: "it was not handed over: the session's turn end was no longer held open", opened: false }),
        turn({ id: 5, from: "user", over: "voice", text: "And by voice?", opened: false }),
      ]),
    });
    renderChat();
    const first = await screen.findByTestId("driver-turn-2");
    // bot-hq's, in its own words, and never "You"; nothing is said of a channel it has none of.
    expect(within(first).getByText("bot-hq")).toBeTruthy();
    expect(within(first).queryByText("You")).toBeNull();
    expect(within(first).getByText(told)).toBeTruthy();
    expect(first.textContent).not.toMatch(/by automated/);
    // Handed over: quiet. Not handed over: said, with why.
    expect(first.textContent).not.toMatch(/Not sent|not known/);
    expect(within(screen.getByTestId("driver-turn-4")).getByText("Not sent: it was not handed over: the session's turn end was no longer held open")).toBeTruthy();
    // Another channel of the user's own is still named.
    expect(within(screen.getByTestId("driver-turn-5")).getByText("by voice")).toBeTruthy();
  });

  it("reads older turns when asked, before the oldest one shown", async () => {
    answers({
      native_driver_status: status(),
      native_driver_history: (args: unknown) => ((args as { before: number | null }).before === null ? page([turn({ id: 61 }), turn({ id: 62, text: "newest" })], true) : page([turn({ id: 60, text: "older" })], false)),
    });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-turn-62")).toBeTruthy());
    fireEvent.click(screen.getByRole("button", { name: "Show older turns" }));
    await waitFor(() => expect(screen.getByTestId("driver-turn-60")).toBeTruthy());
    expect(asked("native_driver_history")).toContainEqual({ project: "pilot", before: 61 });
    const order = Array.from(screen.getByTestId("driver-conversation").querySelectorAll("[data-testid^='driver-turn-']")).map((node) => node.getAttribute("data-testid"));
    expect(order).toEqual(["driver-turn-60", "driver-turn-61", "driver-turn-62"]);
    // There are no older ones than those: nothing more is offered.
    expect(screen.queryByRole("button", { name: "Show older turns" })).toBeNull();
  });

  it("says what could not be written down, and what was left out", async () => {
    answers({
      native_driver_status: status({
        trouble: { count: 2, last: "a message of the Driver's could not be saved", at: "2026-11-13T04:00:00.000Z" },
        requests_trouble: { count: 1, last: "a request could not be written down", at: "2026-11-13T04:00:00.000Z" },
        broken_work: 1,
        other_threads: 3,
        activity_dropped: 4,
        records_problem: "the Driver's requests changed while their records were read",
      }),
      native_driver_history: page([]),
    });
    renderChat();
    await waitFor(() => expect(screen.getByText(/a message of the Driver's could not be saved/)).toBeTruthy());
    expect(screen.getByText(/a request could not be written down/)).toBeTruthy();
    expect(screen.getByText(/1 task of the Driver's host broke off/)).toBeTruthy();
    expect(screen.getByText(/3 notifications named another thread/)).toBeTruthy();
    expect(screen.getByText(/4 older entries of what the Driver did are no longer kept/)).toBeTruthy();
    expect(screen.getByText(/The records of earlier requests could not be read/)).toBeTruthy();
  });
});

describe("DriverChat — Codex's requests to the user", () => {
  // Finding 7bd316e4: a card that is drawn is not a card that is before the user.
  it("says a request is shown only once its own card is in view", async () => {
    FakeObserver.auto = false;
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request({ row: 11, shown: false }), request({ row: 12, shown: false })] }),
      native_driver_history: page([]),
      native_driver_request_shown: null,
    });
    renderChat();
    const first = await screen.findByTestId("driver-request-11");
    expect(within(first).getByText("git push origin main")).toBeTruthy();
    expect(screen.getByTestId("driver-request-12")).toBeTruthy();
    // Both are drawn, and neither is known to be in view: nothing is said, nothing can be clicked.
    expect(asked("native_driver_request_shown")).toHaveLength(0);
    expect((within(first).getByRole("button", { name: "Approve" }) as HTMLButtonElement).disabled).toBe(true);

    // The first one is in view; the second is scrolled out of the list.
    see(11, 1);
    see(12, 0);
    await waitFor(() => expect(asked("native_driver_request_shown")).toEqual([{ row: 11 }]));
    // A sliver of the second is not the second.
    see(12, 0.2);
    expect(asked("native_driver_request_shown")).toEqual([{ row: 11 }]);
    // Scrolled into view, it is said for it then.
    see(12, 0.8);
    await waitFor(() => expect(asked("native_driver_request_shown")).toEqual([{ row: 11 }, { row: 12 }]));
  });

  it("says nothing for a window that is not to be seen, and says it once when the window is", async () => {
    visibility = "hidden";
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request({ shown: false })] }),
      native_driver_history: page([]),
      native_driver_request_shown: null,
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-11");
    // In view as far as the page goes, in a window nobody sees.
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(asked("native_driver_request_shown")).toHaveLength(0);
    expect((within(card).getByRole("button", { name: "Approve" }) as HTMLButtonElement).disabled).toBe(true);

    visibility = "visible";
    act(() => void document.dispatchEvent(new Event("visibilitychange")));
    await waitFor(() => expect(asked("native_driver_request_shown")).toEqual([{ row: 11 }]));
    await waitFor(() => expect((within(card).getByRole("button", { name: "Approve" }) as HTMLButtonElement).disabled).toBe(false));
    // It was taken: it is not said again, however often the window is looked at.
    act(() => void document.dispatchEvent(new Event("visibilitychange")));
    expect(asked("native_driver_request_shown")).toHaveLength(1);
  });

  // Finding 08509a0c: it is bot-hq's own answer that makes a request shown here.
  it("lets a request be answered on bot-hq's own word that it is shown, with no event and no new reading", async () => {
    let taken: (value: unknown) => void = () => {};
    answers({
      // What is read never says that it was shown: no event comes, and nothing reads again.
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request({ shown: false })] }),
      native_driver_history: page([]),
      native_driver_request_shown: () => new Promise((resolve) => (taken = resolve)),
      native_driver_request_answer: null,
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-11");
    await waitFor(() => expect(asked("native_driver_request_shown")).toHaveLength(1));
    // The word is on its way: nothing can be answered before bot-hq has taken it.
    const approve = within(card).getByRole("button", { name: "Approve" }) as HTMLButtonElement;
    expect(approve.disabled).toBe(true);
    await act(async () => taken(null));
    await waitFor(() => expect(approve.disabled).toBe(false));
    expect(asked("native_driver_status")).toHaveLength(1);
    fireEvent.click(approve);
    await waitFor(() => expect(asked("native_driver_request_answer")).toEqual([{ row: 11, answerJson: '{"decision":"accept"}' }]));
  });

  it("says it again when the word did not arrive, for the same request, and never enables the card before it did", async () => {
    let calls = 0;
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request({ shown: false })] }),
      native_driver_history: page([]),
      native_driver_request_shown: () => {
        calls += 1;
        if (calls === 1) throw { kind: "Internal", message: "IPC channel closed" };
        return null;
      },
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-11");
    await waitFor(() => expect(within(card).getByRole("status").textContent).toMatch(/could not be told that this request is before you \(IPC channel closed\)/));
    const approve = within(card).getByRole("button", { name: "Approve" }) as HTMLButtonElement;
    expect(approve.disabled).toBe(true);
    // The same request, read no second time: the word is said again by itself.
    await waitFor(() => expect(asked("native_driver_request_shown")).toEqual([{ row: 11 }, { row: 11 }]), { timeout: 2000 });
    await waitFor(() => expect(approve.disabled).toBe(false));
    expect(asked("native_driver_status")).toHaveLength(1);
    expect(within(card).queryByRole("status")).toBeNull();
  });

  it("passes a refusal of the word on, reads what is there again, and does not say it again", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request({ shown: false })] }),
      native_driver_history: page([]),
      native_driver_request_shown: () => {
        throw { kind: "Conflict", message: "the time to show this request had run out: it was refused as unattended, and nothing was answered." };
      },
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-11");
    await waitFor(() => expect(within(card).getByRole("status").textContent).toMatch(/refused as unattended/));
    await waitFor(() => expect(asked("native_driver_status")).toHaveLength(2));
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(asked("native_driver_request_shown")).toHaveLength(1);
    expect((within(card).getByRole("button", { name: "Approve" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("does not say it for a card that has gone away meanwhile", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request({ shown: false })] }),
      native_driver_history: page([]),
      native_driver_request_shown: () => {
        throw { kind: "Internal", message: "IPC channel closed" };
      },
    });
    const view = renderChat();
    await waitFor(() => expect(asked("native_driver_request_shown")).toHaveLength(1));
    // The word is to be said again in a moment. The card goes away first: it is not said.
    view.unmount();
    await new Promise((resolve) => setTimeout(resolve, 450));
    expect(asked("native_driver_request_shown")).toHaveLength(1);
  });

  it("offers no answer where the window cannot tell what is in view", async () => {
    vi.stubGlobal("IntersectionObserver", undefined);
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request({ shown: false })] }),
      native_driver_history: page([]),
      native_driver_request_shown: null,
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-11");
    expect(within(card).getByText(/cannot tell whether this request is in view/)).toBeTruthy();
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(asked("native_driver_request_shown")).toHaveLength(0);
    expect((within(card).getByRole("button", { name: "Approve" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("sends the answer the user clicks, exactly as the request offers it, by the request's row", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request()], activity: [did({ seq: 5, item: "item_9", kind: "command", title: "git push origin main" })] }),
      native_driver_history: page([]),
      native_driver_request_answer: null,
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-11");
    expect(within(card).getByText("Codex asks to run a command")).toBeTruthy();
    expect(within(card).getByText("it reaches the remote")).toBeTruthy();
    // Exactly the decisions it offers, each with what it does.
    expect(within(card).getAllByRole("button").map((button) => button.textContent)).toEqual(["Approve", "Decline", "Decline and interrupt the turn"]);
    expect(within(card).getByText(/The command does not run\. The Driver goes on with its turn\./)).toBeTruthy();
    // It was shown already: the window does not say so again.
    expect(asked("native_driver_request_shown")).toHaveLength(0);
    fireEvent.click(within(card).getByRole("button", { name: "Decline" }));
    await waitFor(() => expect(asked("native_driver_request_answer")).toEqual([{ row: 11, answerJson: '{"decision":"decline"}' }]));
  });

  it("shows a refusal of an answer in the request's own card", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request()] }),
      native_driver_history: page([]),
      native_driver_request_answer: () => {
        throw { kind: "Conflict", message: "this request waits no more: it was answered, cleared by Codex, refused or ended meanwhile. Nothing was done." };
      },
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-11");
    fireEvent.click(within(card).getByRole("button", { name: "Approve" }));
    await waitFor(() => expect(within(card).getByRole("alert").textContent).toMatch(/waits no more/));
  });

  // Advisory 4ffc3189: the request to approve a change to files carries no patch, and the item
  // Codex reports for the change does.
  it("shows the change Codex reported with a request to change files, and says when it has reported none", async () => {
    const files = (item: string) => JSON.stringify({ threadId: "thr_1", turnId: "t1", itemId: item, startedAtMs: 1, reason: "outside the workspace", grantRoot: null });
    answers({
      native_driver_status: status({
        conversation: "c-now",
        standing: running(),
        requests: [request({ row: 31, method: "item/fileChange/requestApproval", body_json: files("patch-1") }), request({ row: 32, method: "item/fileChange/requestApproval", body_json: files("patch-unknown") })],
        activity: [did({ seq: 7, kind: "files", item: "patch-1", over: false, title: "a change to 1 file(s)", detail: "status: inProgress\n\nupdate /repo/a.rs\n@@ -1 +1 @@\n-old\n+new" })],
      }),
      native_driver_history: page([]),
    });
    renderChat();
    const known = await screen.findByTestId("driver-request-31");
    expect(within(known).getByText(/The change, as Codex reported it \(a change to 1 file\(s\)\)/)).toBeTruthy();
    expect(within(known).getByTestId("driver-request-patch-31").textContent).toBe("status: inProgress\n\nupdate /repo/a.rs\n@@ -1 +1 @@\n-old\n+new");
    // Nothing that names the other change's files has come: that is said, and nothing is made up.
    const unknown = screen.getByTestId("driver-request-32");
    expect(within(unknown).getByText(/Codex has not reported what this change is/)).toBeTruthy();
    expect(within(unknown).queryByTestId("driver-request-patch-32")).toBeNull();
    // The patch is not part of what has to be in view for the request to count as shown.
    expect(screen.getByTestId("driver-request-head-31").textContent).not.toMatch(/\+new/);
  });

  // Advisory 09c58a4b: a lost reply is no proof that nothing was done.
  it("says that an answer could not be confirmed when its reply was lost, and reads again", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request()] }),
      native_driver_history: page([]),
      native_driver_request_answer: () => {
        // bot-hq took the answer, and the reply never arrived.
        throw new Error("IPC channel closed");
      },
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-11");
    fireEvent.click(within(card).getByRole("button", { name: "Approve" }));
    const said = await within(card).findByRole("alert");
    expect(said.textContent).toMatch(/Whether your answer was taken could not be confirmed: IPC channel closed/);
    expect(said.textContent).not.toMatch(/nothing was (done|sent)/i);
    await waitFor(() => expect(asked("native_driver_status")).toHaveLength(2));
  });

  it("answers Codex's questions only when each has an answer", async () => {
    const questions = {
      threadId: "thr_1",
      turnId: "t1",
      itemId: "item_4",
      isBlocking: true,
      questions: [
        { id: "q1", header: "Branch", question: "Which branch?", isOther: false, isSecret: false, options: [{ label: "main", description: "the default branch" }, { label: "release", description: "the release branch" }] },
        { id: "q2", header: "Token", question: "Which token?", isSecret: true },
      ],
    };
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), requests: [request({ row: 12, method: "item/tool/requestUserInput", body_json: JSON.stringify(questions) })] }),
      native_driver_history: page([]),
      native_driver_request_answer: null,
    });
    renderChat();
    const card = await screen.findByTestId("driver-request-12");
    expect(within(card).getByText("Which branch?")).toBeTruthy();
    fireEvent.click(within(card).getByLabelText(/release/));
    fireEvent.click(within(card).getByRole("button", { name: "Answer" }));
    // The token has no answer: nothing is sent, and the question is named.
    await waitFor(() => expect(within(card).getByRole("alert").textContent).toMatch(/Token/));
    expect(asked("native_driver_request_answer")).toHaveLength(0);
    // A secret answer is typed into a box that does not show it.
    const secret = within(card).getByLabelText("Which token?") as HTMLInputElement;
    expect(secret.type).toBe("password");
    fireEvent.change(secret, { target: { value: "s3cret" } });
    fireEvent.click(within(card).getByRole("button", { name: "Answer" }));
    await waitFor(() => expect(asked("native_driver_request_answer")).toEqual([{ row: 12, answerJson: '{"answers":{"q1":{"answers":["release"]},"q2":{"answers":["s3cret"]}}}' }]));
  });

  it("keeps the options of two requests apart, though they ask under one question id", async () => {
    const asking = (header: string) => ({
      threadId: "thr_1",
      turnId: "t1",
      itemId: "item_4",
      isBlocking: true,
      questions: [{ id: "q1", header, question: `${header}?`, options: [{ label: "yes", description: "" }, { label: "no", description: "" }] }],
    });
    answers({
      native_driver_status: status({
        conversation: "c-now",
        standing: running(),
        requests: [
          request({ row: 21, method: "item/tool/requestUserInput", body_json: JSON.stringify(asking("First")) }),
          request({ row: 22, method: "item/tool/requestUserInput", body_json: JSON.stringify(asking("Second")) }),
        ],
      }),
      native_driver_history: page([]),
      native_driver_request_answer: null,
    });
    renderChat();
    const first = await screen.findByTestId("driver-request-21");
    const second = screen.getByTestId("driver-request-22");
    expect(screen.getByText(/Codex waits for your answer to 2 requests/)).toBeTruthy();
    fireEvent.click(within(first).getByLabelText("yes"));
    fireEvent.click(within(second).getByLabelText("no"));
    // Picking for the second took nothing from the first: each request's options are a group of
    // their own (the browser keeps one pick per group name, whatever the page's state says).
    expect((within(first).getByLabelText("yes") as HTMLInputElement).checked).toBe(true);
    expect((within(first).getByLabelText("yes") as HTMLInputElement).name).not.toBe((within(second).getByLabelText("yes") as HTMLInputElement).name);
    fireEvent.click(within(first).getByRole("button", { name: "Answer" }));
    await waitFor(() => expect(asked("native_driver_request_answer")).toEqual([{ row: 21, answerJson: '{"answers":{"q1":{"answers":["yes"]}}}' }]));
  });

  it("shows earlier requests as records, in their own standing's words, with nothing to click", async () => {
    answers({
      native_driver_status: status({
        records: [
          record(),
          record({ row: 9, standing: "Not on record: bot-hq has no word of what became of this request", answer_json: null }),
          record({ row: 8, standing: "Withdrawn", answer_json: null, why: "Codex cleared the request before it was answered" }),
        ],
      }),
      native_driver_history: page([]),
    });
    renderChat();
    const records = await screen.findByTestId("driver-records");
    expect(within(records).getByText(/Earlier requests \(3\)/)).toBeTruthy();
    expect(within(records).getByText("Answered by you; your answer was queued for Codex")).toBeTruthy();
    expect(within(records).getByText(/Your answer: Approve/)).toBeTruthy();
    expect(within(records).getByText("Not on record: bot-hq has no word of what became of this request")).toBeTruthy();
    expect(within(records).getByText(/Codex cleared the request before it was answered/)).toBeTruthy();
    expect(within(records).queryAllByRole("button")).toHaveLength(0);
    expect(records.textContent?.toLowerCase()).not.toMatch(/unanswered|still running/);
  });
});

describe("DriverChat — stopping it", () => {
  it("asks before it stops the turn, and names the conversation and the turn that were shown", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), turn: { id: "t1", since: "2026-11-13T04:00:00.000Z" } }),
      native_driver_history: page([]),
      native_driver_interrupt: null,
    });
    renderChat();
    fireEvent.click(await screen.findByRole("button", { name: "Stop turn" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/A command that the Driver's shell had started may run on/)).toBeTruthy();
    expect(asked("native_driver_interrupt")).toHaveLength(0);
    fireEvent.click(within(dialog).getByRole("button", { name: "Stop turn" }));
    await waitFor(() => expect(asked("native_driver_interrupt")).toEqual([{ project: "pilot", conversation: "c-now", turn: "t1" }]));
    await waitFor(() => expect(screen.getByText(/Codex was asked to interrupt the turn/)).toBeTruthy());
  });

  it("does not call a stop refused when its reply was lost", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running(), turn: { id: "t1", since: "2026-11-13T04:00:00.000Z" } }),
      native_driver_history: page([]),
      native_driver_interrupt: () => {
        throw { kind: "Internal", message: "the Driver's keeper went away before it answered. Whether this was done is not known" };
      },
    });
    renderChat();
    fireEvent.click(await screen.findByRole("button", { name: "Stop turn" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Stop turn" }));
    await waitFor(() => expect(screen.getByText("Whether Codex was asked to interrupt the turn could not be confirmed")).toBeTruthy());
    expect(screen.queryByText("The turn was not stopped")).toBeNull();
    expect(screen.getByText(/keeper went away before it answered/)).toBeTruthy();
  });

  it("takes an asking back when the turn it was about is no longer the one that runs", async () => {
    let now = status({ conversation: "c-now", standing: running(), turn: { id: "t1", since: "2026-11-13T04:00:00.000Z" } });
    answers({ native_driver_status: () => now, native_driver_history: page([]), native_driver_interrupt: null });
    const { again } = renderChat();
    fireEvent.click(await screen.findByRole("button", { name: "Stop turn" }));
    await screen.findByRole("dialog");
    now = status({ conversation: "c-now", standing: running(), turn: { id: "t2", since: "2026-11-13T04:01:00.000Z" } });
    await again();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.getByText(/Nothing was asked/)).toBeTruthy();
    expect(asked("native_driver_interrupt")).toHaveLength(0);
  });

  it("asks before it ends the conversation, and ends the one that was shown", async () => {
    answers({
      native_driver_status: status({ conversation: "c-now", standing: running() }),
      native_driver_history: page([]),
      native_driver_end: () => {
        throw { kind: "Conflict", message: "that conversation is no longer the Driver's: nothing was ended" };
      },
    });
    renderChat();
    // No turn runs: there is nothing to stop.
    await screen.findByRole("button", { name: "End conversation" });
    expect(screen.queryByRole("button", { name: "Stop turn" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "End conversation" }));
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText(/Its Codex process is told to end/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "End conversation" }));
    await waitFor(() => expect(asked("native_driver_end")).toEqual([{ project: "pilot", conversation: "c-now" }]));
    // A refusal is shown as that, in the keeper's own words.
    await waitFor(() => expect(screen.getByText(/nothing was ended/)).toBeTruthy());
    expect(screen.getByText("The conversation was not ended")).toBeTruthy();
  });

  it("offers neither for a Driver that is not running", async () => {
    answers({ native_driver_status: status({ conversation: "c-old", standing: standing({ kind: "ended", why: "you ended the conversation" }) }), native_driver_history: page([]) });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Ended"));
    expect(screen.queryByRole("button", { name: "Stop turn" })).toBeNull();
    expect(screen.queryByRole("button", { name: "End conversation" })).toBeNull();
  });
});

describe("DriverChat — what Codex last wrote to its error output", () => {
  it("is asked for only on a click, for the conversation that was shown", async () => {
    answers({
      native_driver_status: status({ conversation: "c-old", standing: standing({ kind: "ended", why: "Codex ended by itself", exit: "it exited with code 1", under_it: "it ended by itself: nothing under it was looked for" }), has_last_words: true }),
      native_driver_history: page([]),
      native_driver_last_words: "codex: a last line on its error output",
    });
    renderChat();
    const show = await screen.findByRole("button", { name: "Show what Codex last wrote to its error output" });
    expect(asked("native_driver_last_words")).toHaveLength(0);
    fireEvent.click(show);
    await waitFor(() => expect(screen.getByTestId("driver-last-words").textContent).toBe("codex: a last line on its error output"));
    expect(asked("native_driver_last_words")).toEqual([{ project: "pilot", conversation: "c-old" }]);
  });

  it("shows the words of one conversation under no other", async () => {
    let now = status({ conversation: "c-old", standing: standing({ kind: "ended", why: "Codex ended by itself" }), has_last_words: true });
    answers({ native_driver_status: () => now, native_driver_history: page([]), native_driver_last_words: "codex: a last line on its error output" });
    const { again } = renderChat();
    fireEvent.click(await screen.findByRole("button", { name: "Show what Codex last wrote to its error output" }));
    await waitFor(() => expect(screen.getByTestId("driver-last-words")).toBeTruthy());
    // A new conversation begins: what the earlier one's process wrote is not shown under it.
    now = status({ conversation: "c-new", standing: standing({ kind: "starting" }) });
    await again();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Starting"));
    expect(screen.queryByTestId("driver-last-words")).toBeNull();
  });

  it("is not offered when there is none", async () => {
    answers({ native_driver_status: status({ conversation: "c-old", standing: standing({ kind: "ended", why: "you ended the conversation" }) }), native_driver_history: page([]) });
    renderChat();
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Ended"));
    expect(screen.queryByRole("button", { name: /last wrote to its error output/ })).toBeNull();
  });
});

describe("DriverChat — when it cannot be read", () => {
  it("says why, offers to try again, and takes no message", async () => {
    answers({
      native_driver_status: () => {
        throw { kind: "Internal", message: "the projects' Drivers are not set up in this run of bot-hq" };
      },
      native_driver_history: page([]),
    });
    renderChat();
    await waitFor(() => expect(screen.getByText(/the projects' Drivers are not set up in this run of bot-hq/)).toBeTruthy());
    expect(screen.getByRole("button", { name: "Try again" })).toBeTruthy();
    expect(box().disabled).toBe(true);
  });

  it("reads nothing while the planner is not ready", async () => {
    answers({});
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={qc}>
        <DriverChat project="pilot" ready={false} />
      </QueryClientProvider>,
    );
    expect(mockInvoke).not.toHaveBeenCalled();
    expect(box().disabled).toBe(true);
  });
});

// The panel asks for nothing again by itself: it reads again when the backend
// says that something of a Driver changed. Rendered inside the real
// `Providers`, so the wire from the event to the panel's reads is what is
// tested.
describe("DriverChat — `native:driver`", () => {
  const listening = () => {
    const handlers = new Map<string, (payload: unknown) => void>();
    mockListen.mockImplementation(async (name, cb) => {
      handlers.set(name as string, (payload) => (cb as (e: { payload: unknown }) => void)({ payload }));
      return () => {};
    });
    return handlers;
  };

  it("reads the Driver again when the backend says something of it changed", async () => {
    const handlers = listening();
    let now = status();
    answers({ native_driver_status: () => now, native_driver_history: page([]) });
    render(
      <Providers>
        <DriverChat project="pilot" ready />
      </Providers>,
    );
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Not started"));
    now = status({ conversation: "c-now", standing: running() });
    await waitFor(() => expect(handlers.has("native:driver")).toBe(true));
    handlers.get("native:driver")!({ project: "pilot" });
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Running"));
    expect(asked("native_driver_status")).toHaveLength(2);
    expect(asked("native_driver_history")).toHaveLength(2);
  });

  it("reads once more, and only once, for changes that are said while a reading is under way", async () => {
    const handlers = listening();
    let now = status();
    const held: ((value: DriverStatusView) => void)[] = [];
    let hold = false;
    answers({
      native_driver_status: () => (hold ? new Promise<DriverStatusView>((resolve) => held.push(resolve)) : now),
      native_driver_history: page([]),
    });
    render(
      <Providers>
        <DriverChat project="pilot" ready />
      </Providers>,
    );
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Not started"));
    await waitFor(() => expect(handlers.has("native:driver")).toBe(true));

    // A reading is under way, and three more changes are said meanwhile.
    hold = true;
    handlers.get("native:driver")!({ project: "pilot" });
    await waitFor(() => expect(held).toHaveLength(1));
    for (let i = 0; i < 3; i++) handlers.get("native:driver")!({ project: null });
    expect(asked("native_driver_status")).toHaveLength(2);
    // The reading that was under way is kept, not given up for a newer one...
    now = status({ conversation: "c-now", standing: standing({ kind: "starting" }) });
    held[0](now);
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Starting"));
    // ...and one more reading follows it, for everything that was said meanwhile.
    await waitFor(() => expect(held).toHaveLength(2));
    now = status({ conversation: "c-now", standing: running() });
    hold = false;
    held[1](now);
    await waitFor(() => expect(screen.getByTestId("driver-standing").textContent).toBe("Running"));
    expect(asked("native_driver_status")).toHaveLength(3);
  });
});

