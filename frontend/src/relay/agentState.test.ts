import { describe, expect, it } from "vitest";
import type { SessionInfo } from "../lib/bindings";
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
const inputs = (over: Partial<AgentInputs> = {}): AgentInputs => ({
  sessions: [],
  runtime: [],
  activity: {},
  pauseDetail: {},
  health: {},
  halts: [],
  drivers: new Set(),
  wakes: (iso) => `wakes ${iso.slice(11, 16)}`,
  ...over,
});
const halt = (session_id: string, wake_at: string | null = null) => ({
  session_id,
  declared_by: "hands",
  reason: "r",
  declared_at: "2026-12-21T10:00:00Z",
  wake_at,
});

describe("agentRow", () => {
  it("reads a session the runtime read does not list as dormant", () => {
    expect(agentRow(session("a"), inputs()).state).toBe("dormant");
  });

  it("puts a dead runtime first, from the live store or the read's slot health", () => {
    const s = session("a");
    expect(agentRow(s, inputs({ runtime: [live("a", "busy")], health: { a: { hands: "dead" } } })).state).toBe("dead");
    expect(agentRow(s, inputs({ runtime: [live("a", "paused", { slot1_health: "dead" })] })).state).toBe("dead");
  });

  it("says how a Pause stands, from the live store before the read", () => {
    const s = session("a");
    const row = agentRow(s, inputs({ runtime: [live("a", "paused", { pause_detail: "at_rest" })], pauseDetail: { a: "turn_in_flight" } }));
    expect(row).toMatchObject({ state: "paused", note: "a turn is still stopping" });
  });

  it("prefers the live activity over the read", () => {
    const s = session("a");
    expect(agentRow(s, inputs({ runtime: [live("a", "idle")], activity: { a: "busy" } })).state).toBe("busy");
    expect(agentRow(s, inputs({ runtime: [live("a", "idle")], activity: { a: "cancelling" } })).note).toBe("its turn is being cancelled");
  });

  it("awaits the user on an ordinary halt, and keeps a temporary halt idle with its wake time", () => {
    const s = session("a");
    expect(agentRow(s, inputs({ runtime: [live("a", "idle")], halts: [halt("a")] }))).toMatchObject({ state: "awaiting", note: "halted — your move" });
    expect(agentRow(s, inputs({ runtime: [live("a", "awaiting_user")], halts: [halt("a", "2026-12-21T12:30:00Z")] }))).toMatchObject({
      state: "idle",
      note: "halted · wakes 12:30",
    });
    expect(agentRow(s, inputs({ runtime: [live("a", "awaiting_user")] })).state).toBe("awaiting");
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
