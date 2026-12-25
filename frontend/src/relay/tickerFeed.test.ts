import { beforeEach, describe, expect, it, vi } from "vitest";
import type { AgentMessage } from "../lib/bindings";
import { MESSAGE_GAP_MS, TICKER_KEEP, messageFeed, sessionOf, useTicker } from "./tickerFeed";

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
      ["a planner task changed", "alpha"],
      ["a planner task changed", null],
    ]);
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
