import { describe, expect, it } from "vitest";
import type { HaltDriver, SessionInfo } from "../lib/bindings";
import type { SessionRuntime } from "../stores/runtime";
import { agentGroups, agentRow, type AgentInputs } from "./agentState";

const session = (id: string, created = "2026-12-21T10:00:00Z") =>
  ({ id, title: id, archived: false, closed_at: null, created_at: created }) as SessionInfo;
const live = (session_id: string, activity: string, extra: Partial<SessionRuntime> = {}): SessionRuntime => ({
  session_id,
  activity,
  slot0_busy: false,
  slot1_busy: false,
  busy_slots: [],
  pause_detail: null,
  slot0_health: null,
  slot1_health: null,
  attention: null,
  ...extra,
});
const NOW = Date.parse("2026-12-21T12:00:00Z");
const inputs = (over: Partial<AgentInputs> = {}): AgentInputs => ({
  sessions: [],
  runtime: [],
  halts: [],
  drivers: new Set(),
  cards: () => false,
  now: NOW,
  wakes: (iso) => `wakes ${iso.slice(11, 16)}`,
  ...over,
});
const halt = (session_id: string, wake_at: string | null = null) => ({
  session_id,
  declared_by: "hands",
  reason: "r",
  declared_at: "2026-12-21T10:00:00Z",
  wake_at,
  at_rest: false,
  driver: null as HaltDriver | null,
});
const LATER = "2026-12-21T12:30:00Z";
const EARLIER = "2026-12-21T11:30:00Z";

describe("agentRow", () => {
  it("reads a session the runtime read does not list as dormant", () => {
    expect(agentRow(session("a"), inputs()).state).toBe("dormant");
  });

  it("reads a dead runtime from the snapshot's slot health", () => {
    expect(agentRow(session("a"), inputs({ runtime: [live("a", "paused", { slot1_health: "dead" })] })).state).toBe("dead");
  });

  it("says how a Pause stands", () => {
    const row = agentRow(session("a"), inputs({ runtime: [live("a", "paused", { pause_detail: "turn_in_flight" })] }));
    expect(row).toMatchObject({ state: "paused", note: "a turn is still stopping" });
  });

  it("takes the activity from the snapshot only, so a fresh idle read wins over any older busy", () => {
    expect(agentRow(session("a"), inputs({ runtime: [live("a", "idle")] })).state).toBe("idle");
    expect(agentRow(session("a"), inputs({ runtime: [live("a", "cancelling")] })).note).toBe("its turn is being cancelled");
  });

  it("awaits the user on an ordinary halt and keeps a temporary halt ahead idle with its wake time", () => {
    const s = session("a");
    expect(agentRow(s, inputs({ runtime: [live("a", "idle")], halts: [halt("a")] }))).toMatchObject({ state: "awaiting", note: "halted — your move" });
    expect(agentRow(s, inputs({ runtime: [live("a", "awaiting_user")], halts: [halt("a", LATER)] }))).toMatchObject({
      state: "idle",
      note: "halted · wakes 12:30",
    });
    expect(agentRow(s, inputs({ runtime: [live("a", "awaiting_user")] })).state).toBe("awaiting");
  });

  it("awaits the user on a live temporary halt whose wake time has passed", () => {
    expect(agentRow(session("a"), inputs({ runtime: [live("a", "idle")], halts: [halt("a", EARLIER)] }))).toMatchObject({
      state: "awaiting",
      note: "halted — your move (its wake time has passed)",
    });
  });

  it("keeps a dormant session's recorded halt: ordinary and overdue await the user, one ahead keeps its wake time", () => {
    const s = session("a");
    expect(agentRow(s, inputs({ halts: [halt("a")] }))).toMatchObject({ state: "awaiting", note: "halted — your move; no runtime" });
    expect(agentRow(s, inputs({ halts: [halt("a", EARLIER)] }))).toMatchObject({
      state: "awaiting",
      note: "halted — your move (its wake time has passed); no runtime",
    });
    expect(agentRow(s, inputs({ halts: [halt("a", LATER)] }))).toMatchObject({ state: "dormant", note: "halted · wakes 12:30; no runtime" });
  });

  it("leaves a plain halt with no open card to its Driver, and a card to the user", () => {
    const s = session("a");
    const driver = { session_id: "d", held: false, cannot_be_woken: null as string | null };
    const row = (over: Partial<typeof driver>, input: Partial<AgentInputs> = {}, wake: string | null = null) =>
      agentRow(s, inputs({ runtime: [live("a", "awaiting_user")], halts: [{ ...halt("a", wake), driver: { ...driver, ...over } }], ...input }));
    expect(row({})).toMatchObject({ state: "held", note: "halted" });
    expect(row({ held: true })).toMatchObject({ state: "held", note: "held at rest" });
    expect(row({}, { runtime: [] }, EARLIER)).toMatchObject({ state: "held", note: "halted (its wake time has passed); no runtime" });
    expect(row({}, { cards: () => true })).toMatchObject({ state: "awaiting", note: "halted, with an open card" });
    expect(row({ held: true, cannot_be_woken: "paused" })).toMatchObject({
      state: "awaiting",
      note: "held at rest — its Driver cannot be woken: paused",
    });
  });

  it("rests a Driver whose ring stopped by itself, and still hands the user its card", () => {
    const s = session("a");
    const rest = { drivers: new Set(["a"]), halts: [{ ...halt("a"), at_rest: true }] };
    const running = [live("a", "awaiting_user")];
    expect(agentRow(s, inputs({ ...rest, runtime: running }))).toMatchObject({ state: "idle", note: "at rest" });
    expect(agentRow(s, inputs(rest))).toMatchObject({ state: "dormant", note: "at rest; no runtime" });
    expect(agentRow(s, inputs({ ...rest, runtime: running, cards: () => true }))).toMatchObject({
      state: "awaiting",
      note: "at rest, with an open card",
    });
    // Without a Driver's grant, and with no Driver directing it, the stop is the user's.
    expect(agentRow(s, inputs({ ...rest, drivers: new Set(), runtime: running }))).toMatchObject({
      state: "awaiting",
      note: "halted — your move",
    });
  });

  it("marks a Driver session", () => {
    expect(agentRow(session("a"), inputs({ drivers: new Set(["a"]) })).driver).toBe(true);
  });
});

describe("agentGroups", () => {
  it("groups in order, newest first, leaves out closed sessions and empty groups", () => {
    const groups = agentGroups(
      inputs({
        sessions: [
          session("old", "2026-12-20T10:00:00Z"),
          session("new", "2026-12-21T10:00:00Z"),
          { ...session("closed"), closed_at: "2026-12-21T11:00:00Z" },
          session("busy"),
        ],
        runtime: [live("busy", "busy")],
      }),
    );
    expect(groups.map((g) => [g.state, g.rows.map((r) => r.session.id)])).toEqual([
      ["busy", ["busy"]],
      ["dormant", ["new", "old"]],
    ]);
  });
});
