import { describe, expect, it } from "vitest";
import { wakesLabel, type NeedsYou } from "../lib/attention";
import type { FailingOn, TurnsFailing } from "../lib/bindings";
import { criticalHead, criticalRows, criticalWords, unreadDrivers, type CriticalInput, type CriticalRow } from "./critical";
import { silentSince, span } from "./silence";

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
    driverOf: { w: "d" },
    stuck: [],
    needs: {},
    restart: null,
    now: NOW,
    ...over,
  });
const said = (over: Partial<CriticalInput>) => read(over).map((r) => [r.key, r.counted, r.step?.kind ?? null]);

describe("what is critical", () => {
  it("lists an urgent approval, and no other card", () => {
    const card = (urgent_reason: string | null, user_only_reason: string | null = null) => [
      { choice_id: "c", session_id: "w", urgent_reason, user_only_reason },
    ];
    expect(read({ cards: card("prod is down", "his call") })[0].what).toBe("urgent approval, only you: prod is down");
    expect(read({ cards: card("prod is down") })).toEqual([
      { key: "w", title: "a worker", what: "urgent approval: prod is down", counted: true, step: { kind: "card", id: "c" }, of: ["w"] },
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

  it("lists a Driver at its limit, with when it goes on in the user's own time", () => {
    const stuck = [{ session_id: "d", kind: "provider_limit" as const, why: "provider limit until 2026-12-24T14:00:00Z" }];
    const wakesAt = "2026-12-24T14:00:00Z";
    expect(read({ stuck, needs: { d: { ...halt, halt: null, wakesAt } } })).toMatchObject([
      { what: `at its provider's limit, ${wakesLabel(wakesAt, NOW)}`, counted: true, step: { kind: "driver", id: "d" } },
    ]);
    expect(read({ stuck })).toMatchObject([{ what: "at its provider's limit, and bot-hq no longer resumes it by itself" }]);
    // The moment after the wake time, before the wake is read here.
    const overdue = { ...halt, halt: { ...halt.halt, overdue: true } } as unknown as NeedsYou;
    expect(read({ stuck, needs: { d: overdue } })).toMatchObject([{ what: "at its provider's limit, and its wake time has passed" }]);
  });

  it("lists a Driver nothing wakes only while a session's halt is its move", () => {
    const stuck = [{ session_id: "d", kind: "no_watch" as const, why: "halted" }];
    const directed = (session_id: string) =>
      ({ halt: { ...halt.halt, driver: { session_id, held: false, cannot_be_woken: "x" } } }) as unknown as NeedsYou;
    expect(said({ stuck })).toEqual([]);
    expect(said({ stuck, needs: { d: halt } })).toEqual([]);
    expect(said({ stuck, needs: { w: directed("d") } })).toEqual([["d", true, "driver"]]);
    // The user wrote to it last: its halt is the user's, and says so itself.
    expect(said({ stuck, needs: { w: halt } })).toEqual([]);
    expect(said({ stuck, needs: { w: directed("other") } })).toEqual([]);
  });

  describe("turns that fail", () => {
    const at = (hour: number) => new Date(2026, 11, 24, hour, 5).toISOString();
    const now = new Date(2026, 11, 24, 20).getTime();
    const fails = (on: FailingOn, over: Partial<TurnsFailing> = {}) => ({
      failing: [{ agent: "hands", since: at(9), on, line: "the CLI's line", account: "claude ~/.claude", row: null, ...over }],
    });
    const sessions = ["w2", "w1", "d2", "d1"].map((id) => ({ id, title: `title ${id}` }));
    /** Drivers `d1` (over `w1`) and `d2` (over `w2`); what is not named runs well. */
    const rows = (failing: Record<string, object>, over: Partial<CriticalInput> = {}) =>
      read({
        sessions,
        drivers: new Set(["d1", "d2"]),
        driverOf: { w1: "d1", w2: "d2" },
        runtime: sessions.map(({ id }) => run(id, failing[id])),
        now,
        ...over,
      });
    const short = (r: CriticalRow[]) => r.map((x) => [x.key, x.counted, x.step?.id]);

    it("names a refused account once for all its sessions, with what the user can do", () => {
      const refused = fails("refused", { account: "claude ~/.claude-2" });
      const later = fails("refused", { account: "claude ~/.claude-2", since: at(11) });
      expect(rows({ w1: later, w2: refused, d2: refused })).toEqual([
        {
          key: "account claude ~/.claude-2",
          title: null,
          what:
            "claude ~/.claude-2 is refused by its provider since 09:05: pay, renew or sign in there, or pick a model of another account, then write to its 3 sessions",
          counted: true,
          step: { kind: "driver", id: "d2" },
          of: ["d2", "w1", "w2"],
        },
      ]);
      // Two accounts are two lines, and a session under a Driver counts here.
      const other = rows({ w1: refused, w2: fails("refused", { account: "codex ~/.codex" }) });
      expect(short(other)).toEqual([
        ["account claude ~/.claude-2", true, "w1"],
        ["account codex ~/.codex", true, "w2"],
      ]);
      expect(other[1].what).toContain("sign in there again, or pick a model of another account, then write to its session");
      expect(rows({ w1: fails("refused", { account: "gateway some-model" }) })[0].what).toContain("check the key and the balance");
      // Two model rows with a key of their own are two, also under one name.
      // A row that got another name in between stays one.
      const key = (row: string, account = "gateway a row") => fails("refused", { account, row });
      expect(short(rows({ w1: key("r2"), w2: key("r1"), d1: key("r2", "gateway its new name") }))).toEqual([
        ["account r1", true, "w2"],
        ["account r2", true, "d1"],
      ]);
      expect(rows({ w1: key("r2") })[0].what).toContain("gateway a row is refused by its provider since 09:05: check the key");
      // Its limit halt adds no second line.
      expect(short(rows({ d1: refused }, { stuck: [{ session_id: "d1", kind: "provider_limit", why: "x" }] }))).toHaveLength(1);
    });

    it("names a network that several sessions fail on once, and leads to a Driver", () => {
      const cut = fails("network");
      const all = rows({ w1: fails("network", { since: at(7) }), w2: cut, d1: cut, d2: cut });
      expect(all).toEqual([
        { key: "network", title: null, what: "4 sessions fail on the network since 07:05: a message tries again", counted: true, step: { kind: "driver", id: "d1" }, of: ["d1", "d2", "w1", "w2"] },
      ]);
      // Under Drivers that can act it is only named; a Driver among them, or
      // one that cannot act, makes it count.
      expect(short(rows({ w1: cut, w2: cut }))).toEqual([["network", false, "w1"]]);
      expect(short(rows({ w1: cut, d2: cut }))).toEqual([["network", true, "d2"]]);
      expect(short(rows({ w1: cut, w2: cut }, { driverOf: { w1: "d1" } }))).toEqual([["network", true, "w1"]]);
      expect(short(rows({ w1: cut, w2: cut }, { drivers: new Set(["w2"]) }))).toEqual([["network", true, "w2"]]);
      // One that is refused is in its account's line, whatever else fails there.
      const both = { failing: [...fails("refused").failing, ...cut.failing] };
      expect(short(rows({ w1: cut, w2: both }))).toEqual([["account claude ~/.claude", true, "w2"], ["w1", false, "w1"]]);
    });

    it("counts a Driver whose turns fail and leads to its chat", () => {
      expect(rows({ d1: fails("network") }, { stuck: [{ session_id: "d1", kind: "failing", why: "x" }] })).toEqual([
        {
          key: "d1",
          title: "title d1",
          what: "its turns fail on the network since 09:05, a message tries again: the CLI's line",
          counted: true,
          step: { kind: "driver", id: "d1" },
          of: ["d1"],
        },
      ]);
      expect(rows({ d1: fails("provider") })[0].what).toContain("its turns fail at the provider since");
      expect(rows({ d1: fails("other") })[0].what).toContain("its turns fail since");
    });

    it("counts a session only without a Driver that can act", () => {
      const failing = { w1: fails("other") };
      const counted = (over: Partial<CriticalInput> = {}, more: object = {}) =>
        rows({ ...failing, ...more }, over).find((r) => r.key === "w1")?.counted;
      expect(counted()).toBe(false);
      expect(counted({ driverOf: {} })).toBe(true);
      expect(counted({ driverOf: { w1: "gone" } })).toBe(true);
      expect(counted({ stuck: [{ session_id: "d1", kind: "no_watch", why: "x" }] })).toBe(true);
      expect(counted({}, { d1: { activity: "paused" } })).toBe(true);
      expect(counted({}, { d1: { slot0_health: "dead" } })).toBe(true);
      expect(counted({}, { d1: fails("other") })).toBe(true);
      expect(counted({}, { d1: { activity: "busy" } })).toBe(false);
      // Nothing is claimed while it is not read who directs it; a Driver is one.
      expect(counted({ driverOf: undefined })).toBe(false);
      expect(short(rows({ w1: fails("network"), w2: fails("network") }, { driverOf: undefined }))).toEqual([["network", false, "w1"]]);
      expect(short(rows({ d1: fails("other") }, { driverOf: undefined }))).toEqual([["d1", true, "d1"]]);
    });

    it("says nothing where none runs, under a Pause and while a turn tries again", () => {
      const refused = fails("refused");
      expect(rows({}, { runtime: [run("d1")] })).toEqual([]);
      for (const activity of ["paused", "busy", "cancelling"]) expect(rows({ w1: { ...refused, activity } })).toEqual([]);
    });

    it("comes after an urgent approval and a dead participant, which say more", () => {
      const cards = [{ choice_id: "c", session_id: "w1", urgent_reason: "now", user_only_reason: null }];
      const all = rows({ w1: fails("refused"), w2: { ...fails("refused"), slot1_health: "dead" }, d1: fails("refused") }, { cards });
      expect(short(all)).toEqual([["w2", true, "w2"], ["w1", true, "c"], ["account claude ~/.claude", true, "d1"]]);
      expect(all[2].what).toContain("then write to its session");
    });
  });

  it("hears of every participant, not only the first two", () => {
    expect(said({ runtime: [run("w", { rest_health: ["running", "dead"] })] })).toEqual([["w", true, "session"]]);
    expect(said({ runtime: [run("w", { rest_health: ["stalled"], no_visible_work_ms: 660_000 })] })).toEqual([["w", false, "session"]]);
  });

  it("says in one line how many, what is missing and the first, and always says something", () => {
    const rows = read({ runtime: [run("w", { slot0_health: "dead" })] });
    expect(criticalHead({ rows, unread: [], pending: false })).toEqual({
      words: "1 critical",
      first: "a participant stopped after errors — a worker",
    });
    expect(criticalHead({ rows, unread: ["the tray"], pending: true }).words).toBe("1 critical · not everything could be read");
    expect(criticalHead({ rows: [], unread: ["the tray"], pending: true }).words).toBe("Not everything could be read");
    expect(criticalHead({ rows: [], unread: [], pending: true }).words).toBe("Reading what is critical…");
    expect(criticalHead({ rows: [], unread: [], pending: false })).toEqual({ words: "Nothing critical", first: null });
    const sessions = [{ id: "d", title: "a driver" }];
    expect(unreadDrivers({ sessions, stuck: [{ session_id: "d", kind: "unread", why: "unknown" }] })).toEqual(["whether “a driver” can go on"]);
    expect(unreadDrivers({ sessions, stuck: [{ session_id: "d", kind: "other", why: "paused" }] })).toEqual([]);
  });

  it("names a silent runtime and an idle session after the others, without counting them", () => {
    const rows = read({
      runtime: [run("d", { slot0_health: "stalled", no_visible_work_ms: 660_000 }), run("w", { attention: "idle_unflagged" })],
      cards: [{ choice_id: "c", session_id: "w", urgent_reason: "now", user_only_reason: null }],
    });
    expect(rows.map((r) => [r.key, r.counted])).toEqual([["w", true], ["d", false]]);
    expect(criticalWords(rows)).toBe("1 critical · 1 to look at");
    expect(said({ runtime: [run("w", { attention: "idle_unflagged" })] })).toEqual([["w", false, "session"]]);
  });

  it("uses the watchdog's ten minutes without visible work even while the runtime signals", () => {
    const silent = (no_visible_work_ms: number | null, over: object = {}) =>
      read({ runtime: [run("w", { activity: "busy", no_visible_work_ms, ...over })] }).map((r) => r.what);
    expect(silent(90_000)).toEqual([]);
    expect(silent(10 * 60_000 - 1)).toEqual([]);
    expect(silent(null)).toEqual([]);
    expect(silent(10 * 60_000)).toEqual(["no text and no tool call for 10 minutes"]);
    expect(silent(10 * 60_000, { activity: "paused" })).toEqual([]);
    expect(silent(null, { slot0_health: "stalled" })).toEqual([]);
    // A dead one is critical at once.
    expect(silent(0, { slot1_health: "dead" })).toEqual(["a participant stopped after errors"]);
  });

  it("knows a silence from what an event told: 90 seconds after it began", () => {
    const since = { a: { hands: NOW, eyes: NOW - 5000 }, b: { hands: NOW } };
    expect(silentSince({ a: { hands: "stalled", eyes: "stalled" }, b: { hands: "running" }, c: { "slot:0": "stalled" } }, since)).toEqual({
      a: NOW - 95_000,
    });
    expect([40_000, 12 * 60_000, 3 * 3_600_000, 11 * 86_400_000].map(span)).toEqual(["40s", "12m", "3h", "11d"]);
  });

  it("counts a restart that left bot-hq short of something, and names another for a day", () => {
    const restart = (needs_you: boolean, at: string) => ({ needs_you, at, what: "it went wrong" });
    expect(said({ restart: restart(true, "2026-12-01T00:00:00Z") })).toEqual([["restart", true, null]]);
    expect(said({ restart: restart(false, "2026-12-24T00:00:00Z") })).toEqual([["restart", false, null]]);
    expect(said({ restart: restart(false, "2026-12-23T00:00:00Z") })).toEqual([]);
    expect(criticalWords([])).toBeNull();
  });
});
