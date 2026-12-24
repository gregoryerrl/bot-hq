import { describe, expect, it } from "vitest";
import type { NeedsYou } from "../lib/attention";
import { criticalRows, criticalWords, type CriticalInput } from "./critical";

const NOW = Date.parse("2026-12-24T12:00:00Z");
const halt = { halt: { reason: "done", declaredBy: "hands", driver: null } } as unknown as NeedsYou;
const run = (session_id: string, over: object = {}) => ({
  session_id,
  activity: "idle",
  slot0_health: "running",
  slot1_health: null,
  attention: null,
  ...over,
});
/** A Driver `d` with the worker `w` under it, and nothing wrong. */
const read = (over: Partial<CriticalInput> = {}) =>
  criticalRows({
    sessions: [
      { id: "d", title: "a driver" },
      { id: "w", title: "a worker" },
    ],
    cards: [],
    runtime: [run("d"), run("w")],
    drivers: new Set(["d"]),
    stuck: [],
    needs: {},
    driverOf: { w: "d" },
    restart: null,
    now: NOW,
    ...over,
  });
const said = (over: Partial<CriticalInput>) => read(over).map((r) => [r.key, r.counted, r.step?.kind ?? null]);

describe("what is critical", () => {
  it("lists an urgent approval, and no other card", () => {
    const card = (urgent_reason: string | null) => [{ choice_id: "c", session_id: "w", urgent_reason }];
    expect(read({ cards: card("prod is down") })).toEqual([
      { key: "w", title: "a worker", what: "urgent approval: prod is down", counted: true, step: { kind: "card", id: "c" } },
    ]);
    expect(read({ cards: card(null) })).toEqual([]);
  });

  it("lists a runtime that stopped after errors, once beside its halt, and not under a Pause", () => {
    const dead = { slot1_health: "dead" };
    expect(said({ runtime: [run("w", dead)], needs: { w: halt } })).toEqual([["w", true, "session"]]);
    expect(said({ runtime: [run("d", dead)], stuck: [{ session_id: "d", kind: "dead", why: "x" }] })).toEqual([["d", true, "driver"]]);
    expect(said({ runtime: [run("w", { ...dead, activity: "paused" })] })).toEqual([]);
    expect(said({ runtime: [run("d", { ...dead, activity: "paused" })], stuck: [{ session_id: "d", kind: "dead", why: "x" }] })).toEqual([]);
  });

  it("does not list what a restart left with no runtime", () => {
    // The snapshot has no row for a session a start found dormant.
    expect(said({ runtime: [], stuck: [{ session_id: "d", kind: "other", why: "no runtime" }], needs: { w: halt } })).toEqual([]);
  });

  it("lists a Driver at its limit, and one nothing wakes while a session under it is halted", () => {
    expect(read({ stuck: [{ session_id: "d", kind: "provider_limit", why: "provider limit until x" }] })).toMatchObject([
      { what: "provider limit until x", counted: true, step: { kind: "driver", id: "d" } },
    ]);
    const stuck = [{ session_id: "d", kind: "no_watch" as const, why: "halted" }];
    expect(said({ stuck })).toEqual([]);
    expect(said({ stuck, needs: { d: halt } })).toEqual([]);
    expect(said({ stuck, needs: { w: halt } })).toEqual([["d", true, "driver"]]);
    expect(said({ stuck, needs: { w: halt }, driverOf: {} })).toEqual([]);
  });

  it("names a silent runtime and an idle session after the others, without counting them", () => {
    const rows = read({
      runtime: [run("d", { slot0_health: "stalled" }), run("w", { attention: "idle_unflagged" })],
      cards: [{ choice_id: "c", session_id: "w", urgent_reason: "now" }],
    });
    expect(rows.map((r) => [r.key, r.counted])).toEqual([["w", true], ["d", false]]);
    expect(criticalWords(rows)).toBe("1 critical · 1 to look at");
    expect(said({ runtime: [run("w", { attention: "idle_unflagged" })] })).toEqual([["w", false, "session"]]);
  });

  it("counts a restart that left bot-hq short of something, and names another for a day", () => {
    const restart = (needs_you: boolean, at: string) => ({ needs_you, at, what: "it went wrong" });
    expect(said({ restart: restart(true, "2026-12-01T00:00:00Z") })).toEqual([["restart", true, null]]);
    expect(said({ restart: restart(false, "2026-12-24T00:00:00Z") })).toEqual([["restart", false, null]]);
    expect(said({ restart: restart(false, "2026-12-23T00:00:00Z") })).toEqual([]);
    expect(criticalWords([])).toBeNull();
  });
});
