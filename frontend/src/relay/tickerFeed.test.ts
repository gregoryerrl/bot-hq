import { beforeEach, describe, expect, it } from "vitest";
import { TICKER_KEEP, sessionOf, useTicker } from "./tickerFeed";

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
    push("agent:messages:batch", { session_id: "s-a" }, 1001);
    const { events } = useTicker.getState();
    expect(events).toEqual([
      expect.objectContaining({ kind: "session:closed", label: "session closed", sessionId: "s-a", at: 1000 }),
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

  it(`keeps the last ${TICKER_KEEP} lines`, () => {
    const { push } = useTicker.getState();
    for (let k = 0; k < TICKER_KEEP + 5; k++) push("native:changed", null, k);
    const { events } = useTicker.getState();
    expect(events).toHaveLength(TICKER_KEEP);
    expect(events[0].at).toBe(5);
  });
});
