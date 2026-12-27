import { describe, expect, it } from "vitest";
import { needsYouBySession } from "../lib/attention";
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
/** The page's inputs, the needs read as the page reads them: from the halts
 *  and from the sessions that have one open question (`asked`). */
type Over = Partial<Omit<AgentInputs, "needs">> & { halts?: ReturnType<typeof halt>[]; asked?: string[] };
const inputs = ({ halts = [], asked = [], ...over }: Over = {}): AgentInputs => ({
  sessions: [],
  runtime: [],
  needs: needsYouBySession(
    asked.map((session_id) => ({ session_id, kind: "choice", options: ["x", "y"] })),
    halts,
    NOW,
  ),
  drivers: new Set(),
  now: NOW,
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
    expect(agentRow(session("a"), inputs({ runtime: [live("a", "idle", { rest_health: ["running", "dead"] })] })).state).toBe("dead");
  });

  it("says how a Pause stands", () => {
    const row = agentRow(session("a"), inputs({ runtime: [live("a", "paused", { pause_detail: "turn_in_flight" })] }));
    expect(row).toMatchObject({ state: "paused", note: "a turn is still stopping" });
    // "Paused" says a settled one whole.
    const settled = agentRow(session("a"), inputs({ runtime: [live("a", "paused", { pause_detail: "at_rest" })] }));
    expect(settled).toMatchObject({ state: "paused", note: null });
    const by = (detail: string) =>
      agentRow(session("a"), inputs({ runtime: [live("a", "paused", { pause_detail: detail })], paused: { a: "paused by you since 09:00" } })).note;
    expect(by("at_rest")).toBe("by you since 09:00");
    expect(by("turn_in_flight")).toBe("by you since 09:00; a turn is still stopping");
  });

  it("says a working session's newest line, without Markdown's marks", () => {
    const s = { ...session("a"), last_message: "\n**Reading** the `store`\nmore" };
    const busy = { runtime: [live("a", "busy")] };
    expect(agentRow(s, inputs(busy))).toMatchObject({ state: "busy", note: null, said: { text: "Reading the store", at: null } });
    // The user's own words are not the session's line, and a Driver's row has the Driver's.
    const his = { ...s, last_author: "user", last_message_at: "2026-12-21T11:00:00Z" };
    expect(agentRow(his, inputs(busy)).said).toEqual({ text: "nothing said since it was last written to", at: his.last_message_at });
    const own = { text: "It is mine.", at: "2026-12-21T11:30:00Z" };
    expect(agentRow(his, inputs({ ...busy, drivers: new Set(["a"]), driverSaid: { a: own } })).said).toEqual(own);
  });

  it("says a silence on the session's own row, with its length where that is known", () => {
    const quiet = { runtime: [live("a", "busy", { slot0_health: "stalled" })] };
    const note = (over: Over) => agentRow(session("a"), inputs({ ...quiet, ...over })).note;
    expect(note({ silent: { a: NOW - 3 * 60_000 } })).toBe("silent for 3m: thinking, or stuck");
    expect(note({})).toBe("silent for a while: thinking, or stuck");
    expect(note({ asked: ["a"], silent: { a: NOW - 3 * 60_000 } })).toBe("1 question; a turn is running, silent for 3m: thinking, or stuck");
  });

  it("takes the activity from the snapshot only, so a fresh idle read wins over any older busy", () => {
    expect(agentRow(session("a"), inputs({ runtime: [live("a", "idle")] })).state).toBe("idle");
    expect(agentRow(session("a"), inputs({ runtime: [live("a", "cancelling")] })).note).toBe("its turn is being cancelled");
  });

  it("is the user's move on an ordinary halt, and has a temporary halt ahead stand apart, with its wake time", () => {
    const s = session("a");
    expect(agentRow(s, inputs({ runtime: [live("a", "idle")], halts: [halt("a")] }))).toMatchObject({ state: "yours", note: "halted — r" });
    const ahead = agentRow(s, inputs({ runtime: [live("a", "awaiting_user")], halts: [halt("a", LATER)] }));
    // Neither at rest nor the user's move: the group says that it wakes by itself.
    expect(ahead.state).toBe("waking");
    expect(ahead.note).toMatch(/^at \d\d:\d\d$/);
    // While it works, it works; a Pause holds its wake.
    expect(agentRow(s, inputs({ runtime: [live("a", "busy")], halts: [halt("a", LATER)] })).state).toBe("busy");
    expect(agentRow(s, inputs({ runtime: [live("a", "paused")], halts: [halt("a", LATER)] })).state).toBe("paused");
    // Nothing on record to answer: said, and not counted as the user's move.
    expect(agentRow(s, inputs({ runtime: [live("a", "awaiting_user")] }))).toMatchObject({
      state: "idle",
      note: "it says it awaits you, with no card or halt on record",
    });
  });

  it("is the user's move on a live temporary halt whose wake time has passed", () => {
    expect(agentRow(session("a"), inputs({ runtime: [live("a", "idle")], halts: [halt("a", EARLIER)] }))).toMatchObject({
      state: "yours",
      note: "halted (its wake time has passed) — r",
    });
  });

  it("keeps a dormant session's recorded halt: ordinary and overdue are the user's, one ahead keeps its wake time", () => {
    const s = session("a");
    expect(agentRow(s, inputs({ halts: [halt("a")] }))).toMatchObject({ state: "yours", note: "halted; not running — r" });
    expect(agentRow(s, inputs({ halts: [halt("a", EARLIER)] }))).toMatchObject({
      state: "yours",
      note: "halted (its wake time has passed); not running — r",
    });
    const ahead = agentRow(s, inputs({ halts: [halt("a", LATER)] }));
    // Nothing wakes what does not run, so no wake is promised.
    expect(ahead.state).toBe("dormant");
    expect(ahead.note).toMatch(/^halted, its wake set for \d\d:\d\d$/);
    // With nothing recorded: what starts it.
    expect(agentRow(s, inputs())).toMatchObject({ state: "dormant", note: "a message starts it" });
  });

  it("begins a halted row with how long ago the halt was declared", () => {
    const s = session("a");
    const haltedAt = { a: "2026-12-18T10:00:00Z" };
    const note = (over: Over) => agentRow(s, inputs({ haltedAt, ...over })).note;
    expect(note({ halts: [halt("a")] })).toBe("halted 3d ago; not running — r");
    expect(note({ halts: [halt("a", EARLIER)] })).toBe("halted 3d ago (its wake time has passed); not running — r");
    const driver = { session_id: "d", held: false, cannot_be_woken: null };
    expect(note({ runtime: [live("a", "idle")], halts: [{ ...halt("a"), driver }] })).toBe("halted 3d ago — r");
    expect(note({ halts: [{ ...halt("a"), driver: { ...driver, cannot_be_woken: "paused" } }] })).toMatch(/^halted 3d ago — its Driver cannot be woken: paused; /);
    // One that wakes by itself says its time first, then since when and why.
    const waking = { halts: [halt("a", LATER)], haltReason: { a: "The **build** runs.\nmore" } };
    expect(note({ ...waking, runtime: [live("a", "idle")] })).toMatch(/^at \d\d:\d\d, halted 3d ago — The build runs\.$/);
    // Without a runtime nothing wakes it: that row stays as it is.
    expect(note(waking)).toMatch(/^halted, its wake set for \d\d:\d\d$/);
    // Beside a card the row is the card's, and at rest its newest line has an age.
    expect(note({ asked: ["a"], halts: [halt("a")] })).toMatch(/^1 question · halted/);
    expect(note({ halts: [{ ...halt("a"), at_rest: true }] })).toBe("at rest; not running");
  });

  it("keeps the user's move first whatever the runtime does, and says that beside it", () => {
    const s = session("a");
    const mine = (row: SessionRuntime, over: Over) => agentRow(s, inputs({ runtime: [row], ...over }));
    expect(mine(live("a", "busy"), { asked: ["a"] })).toMatchObject({ state: "yours", note: "1 question; a turn is running" });
    expect(mine(live("a", "paused"), { asked: ["a"] })).toMatchObject({ state: "yours", note: "1 question; paused" });
    expect(mine(live("a", "idle", { slot0_health: "dead" }), { halts: [halt("a")] })).toMatchObject({
      state: "yours",
      note: "halted; a participant stopped after errors — r",
    });
  });

  it("leaves a plain halt with no open card to its Driver, and a card to the user", () => {
    const s = session("a");
    const driver = { session_id: "d", held: false, cannot_be_woken: null as string | null };
    const row = (over: Partial<typeof driver>, input: Over = {}, wake: string | null = null) =>
      agentRow(s, inputs({ runtime: [live("a", "awaiting_user")], halts: [{ ...halt("a", wake), driver: { ...driver, ...over } }], ...input }));
    // Whose move it is stands in its group's name; every word about its state before the reason.
    expect(row({})).toMatchObject({ state: "held", note: "halted — r", said: null });
    expect(row({ held: true })).toMatchObject({ state: "held", note: "held at rest by its Driver — r" });
    expect(row({}, { runtime: [] }, EARLIER)).toMatchObject({
      state: "held",
      note: "halted (its wake time has passed); not running — r",
    });
    // Under another group the row says it.
    expect(row({}, { runtime: [live("a", "idle", { slot0_health: "dead" })] })).toMatchObject({ state: "dead", note: "halted · its Driver's move" });
    // A ring that stopped by itself is at rest, and tells its newest line.
    const under = (over: object, runtime = [live("a", "idle")]) =>
      agentRow({ ...s, last_message: "All green." }, inputs({ runtime, halts: [{ ...halt("a"), driver, ...over }] }));
    expect(under({ reason: "" })).toMatchObject({ state: "held", note: "halted" });
    expect(under({ at_rest: true })).toMatchObject({ state: "idle", note: "its Driver's move", said: { text: "All green." } });
    expect(under({ at_rest: true }, [])).toMatchObject({ state: "idle", note: "its Driver's move; not running", said: { text: "All green." } });
    expect(row({}, { asked: ["a"] })).toMatchObject({ state: "yours", note: "1 question · halted" });
    expect(row({ held: true, cannot_be_woken: "paused" })).toMatchObject({
      state: "yours",
      note: "held at rest — its Driver cannot be woken: paused — r",
    });
  });

  it("rests a Driver whose ring stopped by itself, and still hands the user its card", () => {
    const s = session("a");
    const rest = { drivers: new Set(["a"]), halts: [{ ...halt("a"), at_rest: true }] };
    const running = [live("a", "awaiting_user")];
    expect(agentRow(s, inputs({ ...rest, runtime: running }))).toMatchObject({ state: "idle", note: null, said: { text: "nothing said yet" } });
    expect(agentRow(s, inputs(rest))).toMatchObject({ state: "idle", note: "a message starts it", said: { text: "nothing said yet" } });
    // A watch of its own wakes it, and starts it where it does not run.
    const wakes = { a: "wakes at 14:05" };
    expect(agentRow(s, inputs({ ...rest, wakes, runtime: running })).note).toBe("wakes at 14:05");
    expect(agentRow(s, inputs({ ...rest, wakes })).note).toBe("wakes at 14:05, not running");
    expect(agentRow(s, inputs({ ...rest, runtime: running, asked: ["a"] }))).toMatchObject({
      state: "yours",
      note: "1 question · at rest",
    });
    // Without a Driver's grant, and with no Driver directing it, the stop is the user's.
    expect(agentRow(s, inputs({ ...rest, drivers: new Set(), runtime: running }))).toMatchObject({
      state: "yours",
      note: "at rest",
      said: { text: "nothing said yet" },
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

  it("puts the newest halt first under its Driver's move, and only there", () => {
    const driver = { session_id: "d", held: false, cannot_be_woken: null };
    const made = ["a", "b", "c", "d"].map((id, i) => session(id, `2026-12-2${i}T10:00:00Z`));
    const order = (halts: ReturnType<typeof halt>[]) =>
      agentGroups(
        inputs({
          sessions: made,
          runtime: made.map((s) => live(s.id, "idle")),
          halts,
          haltedAt: { a: "2026-12-21T11:00:00Z", b: "2026-12-21T11:30:00Z", c: "2026-12-21T11:15:00Z" },
        }),
      ).map((g) => [g.state, g.rows.map((r) => r.session.id)]);
    // The one whose time is not known comes last.
    expect(order(made.map((s) => ({ ...halt(s.id), driver })))).toEqual([["held", ["b", "c", "a", "d"]]]);
    expect(order(made.map((s) => halt(s.id)))).toEqual([["yours", ["d", "c", "b", "a"]]]);
  });
});
