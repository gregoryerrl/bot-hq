import { beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentMessage, Board } from "../lib/bindings";
import { MESSAGE_GAP_MS, NAMED_WITHIN_MS, TICKER_KEEP, changedTasks, messageFeed, sessionOf, useTicker } from "./tickerFeed";

beforeEach(() => useTicker.getState().reset());

describe("sessionOf", () => {
  it("reads the session a payload names", () => {
    expect(sessionOf({ session_id: "s-a" })).toBe("s-a");
    expect(sessionOf({ sessionId: "s-b" })).toBe("s-b");
    expect(sessionOf("s-c")).toBe("s-c");
    expect(sessionOf(null)).toBeNull();
    expect(sessionOf({})).toBeNull();
    expect(sessionOf("not a session")).toBeNull();
    expect(sessionOf({ session_id: 7 })).toBeNull();
  });
});

describe("changedTasks", () => {
  const task = (id: number, over: object = {}) => ({ id, number: id, title: `t${id}`, status: "running", run: { sight: "idle", last_seen_at: "a" }, ...over });
  const board = (project: string, ...tasks: object[]) => ({ project: { project }, tasks }) as unknown as Board;
  const ids = (before: Board[], now: Board[]) => changedTasks(before, now).map((t) => t.id);

  it("finds the tasks whose own record differs, and a new one", () => {
    const before = [board("alpha", task(1), task(2), task(3))];
    expect(ids(before, before)).toEqual([]);
    expect(ids(before, [board("alpha", task(1), task(2), task(3))])).toEqual([]);
    const now = [board("alpha", task(1), task(2, { status: "done" }), task(3, { run: { sight: "working", last_seen_at: "b" } }), task(4))];
    expect(ids(before, now)).toEqual([2, 3, 4]);
  });

  it("takes no look at a run for a change, nor a project's first read", () => {
    const before = [board("alpha", task(1))];
    const looked = task(1, { run: { sight: "idle", last_seen_at: "b", last_alive_at: "b", last_alive_sight: "idle", model_seen_at: "b" } });
    expect(ids(before, [board("alpha", looked), board("beta", task(5))])).toEqual([]);
    // Nor a look at a start that waits for room; why it waits is a change.
    const start = (checks: number, waits_because = "at_capacity") =>
      [board("alpha", task(1, { run: null, start_request: { waits_because, checks, next_check_at: `t${checks}` } }))];
    expect(ids(start(1), start(2))).toEqual([]);
    expect(ids(start(1), start(2, "checkout_in_use"))).toEqual([1]);
  });
});

describe("the ticker store", () => {
  it("keeps the events it follows, labelled, and ignores the rest", () => {
    const { push } = useTicker.getState();
    push("session:closed", { session_id: "s-a" }, 1000);
    push("session:agent_health", { session_id: "s-a" }, 1001);
    const { events } = useTicker.getState();
    expect(events).toEqual([
      expect.objectContaining({ kind: "session:closed", label: "session closed", sessionId: "s-a", at: 1000 }),
    ]);
  });

  it("tells a halt from a ring that stopped by itself, and names whose halt ended", () => {
    const { push } = useTicker.getState();
    push("session:awaiting_user", { session_id: "s-a", at_rest: false });
    push("session:awaiting_user", { session_id: "s-a", at_rest: true });
    push("session:halt_cleared", { session_id: "s-a" });
    expect(useTicker.getState().events.map((e) => [e.label, e.sessionId])).toEqual([
      ["halted", "s-a"],
      ["at rest", "s-a"],
      ["halt ended", "s-a"],
    ]);
  });

  it("keeps the project a planner event names", () => {
    const { push } = useTicker.getState();
    push("native:changed", { project: "alpha" });
    push("native:changed", { project: null });
    expect(useTicker.getState().events.map((e) => [e.label, e.project])).toEqual([
      ["something in the planner changed", "alpha"],
      ["something in the planner changed", null],
    ]);
  });

  it("names the planner's tasks on the last event of their project alone, once, and not long after it", () => {
    const { push, nameTasks } = useTicker.getState();
    const lines = () => useTicker.getState().events.map((e) => [e.label, e.task]);
    const plain = ["something in the planner changed", null];
    push("native:changed", { project: "alpha" }, 1000);
    push("native:changed", { project: "alpha" }, 2000);
    // Of another project, and of none that is known: neither names a task of alpha.
    push("native:changed", { project: "beta" }, 2500);
    push("native:changed", { project: null }, 2600);
    push("session:closed", { session_id: "s-a" }, 3000);
    nameTasks("alpha", [], 3000);
    nameTasks("alpha", [{ number: 7, title: "late" }], 2001 + NAMED_WITHIN_MS);
    nameTasks("gamma", [{ number: 7, title: "elsewhere" }], 3000);
    const rest = [plain, plain, ["session closed", null]];
    expect(lines()).toEqual([plain, plain, ...rest]);
    nameTasks("alpha", [{ number: 7, title: "the export" }, { number: 9, title: "b" }, { number: 4, title: "c" }], 3000);
    nameTasks("alpha", [{ number: 9, title: "b" }], 3000);
    expect(lines()).toEqual([plain, ["planner task 7 and 2 more changed", "the export"], ...rest]);
  });

  it("follows what is written in the chats, the newest, once the line before has stood", () => {
    vi.useFakeTimers({ now: 1_000_000 });
    try {
      const { push } = useTicker.getState();
      const feed = messageFeed(push);
      const row = (session_id: string, kind = "text") => ({ session_id, kind }) as AgentMessage;
      const lines = () => useTicker.getState().events.map((e) => [e.label, e.sessionId]);
      push("session:created", { session_id: "s-a" });
      feed.take([row("s-a", "tool_use")]);
      feed.take([row("s-a")]);
      vi.advanceTimersByTime(MESSAGE_GAP_MS - 1);
      feed.take([row("s-b"), row("s-b", "tool_result")]);
      expect(lines()).toEqual([["session opened", "s-a"]]);
      vi.advanceTimersByTime(1);
      expect(lines().slice(1)).toEqual([["a new message", "s-b"]]);
      // An event that comes while a message waits stands its time too.
      feed.take([row("s-a")]);
      vi.advanceTimersByTime(MESSAGE_GAP_MS - 400);
      push("session:pending_choice", { session_id: "s-b" });
      vi.advanceTimersByTime(MESSAGE_GAP_MS - 1);
      expect(lines().at(-1)).toEqual(["a card is waiting", "s-b"]);
      vi.advanceTimersByTime(1);
      expect(lines().slice(2)).toEqual([["a card is waiting", "s-b"], ["a new message", "s-a"]]);
      // Nothing more was said; and nothing is said after it stops.
      vi.advanceTimersByTime(MESSAGE_GAP_MS * 2);
      feed.take([row("s-c")]);
      feed.stop();
      vi.advanceTimersByTime(MESSAGE_GAP_MS * 2);
      expect(lines()).toHaveLength(4);
    } finally {
      vi.useRealTimers();
    }
  });

  it(`keeps the last ${TICKER_KEEP} lines`, () => {
    const { push } = useTicker.getState();
    for (let k = 0; k < TICKER_KEEP + 5; k++) push("native:changed", null, k);
    const { events } = useTicker.getState();
    expect(events).toHaveLength(TICKER_KEEP);
    expect(events[0].at).toBe(5);
  });
});
