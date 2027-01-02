import { describe, expect, it } from "vitest";
import type { OpenSessionHalt, StuckDriverView } from "../lib/bindings";
import type { SessionRuntime } from "../stores/runtime";
import { driverState, workingSince } from "./driverWords";
import type { Station } from "./stations";

const NOW = Date.parse("2027-01-02T12:00:00Z");
const RUN = { session_id: "d", activity: "idle", busy_turns: [], slot0_health: "alive", slot1_health: null } as unknown as SessionRuntime;
const HALT = {
  session_id: "d", declared_by: "driver", reason: "waiting", declared_at: "2027-01-02T11:00:00Z", wake_at: null, at_rest: false, driver: null,
} as OpenSessionHalt;
type Reads = Parameters<typeof driverState>[1];
const says = (driver: Partial<Station> | null, reads: Partial<Reads> = {}, { worked = true, id = "d" as string | null } = {}) =>
  driverState(
    {
      driverId: id,
      driver: driver && ({ state: "open", halt: null, haltWords: null, ...driver } as Station),
      worked,
    },
    { run: RUN, stuck: undefined, working: false, whole: true, unsure: false, now: NOW, ...reads },
  );
const stuck = (kind: StuckDriverView["kind"]) => ({ session_id: "d", kind, why: "" });

describe("how a project's Driver stands", () => {
  it("says Ready only of a healthy Driver that never worked, and only from whole reads", () => {
    expect(says({}, {}, { worked: false })).toEqual({ words: "Ready", tone: "plain" });
    expect(says({}).words).toBe("At rest");
    expect(says({}, { whole: false }, { worked: false }).words).toBe("Not fully read");
    expect(says({}, { run: undefined }, { worked: false }).words).toBe("Not fully read");
  });

  it("times work by the earliest turn that has a valid start, and says Working alone without one", () => {
    const at = (...starts: string[]) => ({ run: { ...RUN, busy_turns: starts.map((started_at, slot) => ({ slot, started_at })) }, working: true });
    expect(says({}, at("2027-01-02T11:57:00Z", "2027-01-02T11:59:00Z", "no time"))).toEqual({ words: "Working · 3 min", tone: "works" });
    expect(says({}, at("2027-01-02T09:55:00Z")).words).toBe("Working · 2 h 5 min");
    expect(says({}, at()).words).toBe("Working");
    // A clock that runs ahead gives no time rather than a negative one.
    expect(workingSince({ busy_turns: [{ slot: 0, started_at: "2027-01-02T12:30:00Z" }] }, NOW)).toBeNull();
  });

  it("says a pause, a refusal, a limit and a stopped Driver as such, each over what it last did", () => {
    expect(says({ state: "paused" }, { working: true }).words).toBe("Paused");
    expect(says({}, { run: { ...RUN, failing: [{ on: "refused" }] } as SessionRuntime, working: true })).toEqual({
      words: "Refused by its provider", tone: "bad",
    });
    // A Pause does not hide that it cannot go on.
    expect(says({ state: "paused" }, { run: { ...RUN, failing: [{ on: "refused" }] } as SessionRuntime }).words).toBe(
      "Paused, refused by its provider",
    );
    expect(says({ halt: { ...HALT, wake_at: "2027-01-03T06:00:00Z" }, resumesItself: true }, { stuck: stuck("provider_limit") }).words).toMatch(
      /^At its provider's limit, wakes at /,
    );
    expect(says({}, { run: { ...RUN, slot0_health: "dead" } as SessionRuntime })).toEqual({ words: "Stopped after errors", tone: "bad" });
    expect(says({}, { run: { ...RUN, failing: [{ on: "error" }] } as unknown as SessionRuntime }).words).toBe("Its turns fail");
  });

  it("says a halt with the wake that is still to come, else in the halt's own words", () => {
    expect(says({ halt: { ...HALT, wake_at: "2027-01-02T13:00:00Z" }, haltWords: "halted", resumesItself: true }).words).toMatch(/^Halted, wakes at /);
    // While nothing can wake it, a time is only what was set.
    expect(says({ halt: { ...HALT, wake_at: "2027-01-02T13:00:00Z" }, haltWords: "halted" }).words).toMatch(/^Halted, wake set for /);
    expect(says({ halt: { ...HALT, at_rest: true, wake_at: "2027-01-02T13:00:00Z" }, resumesItself: true }).words).toMatch(/^At rest, wakes at /);
    expect(says({ halt: { ...HALT, wake_at: "2027-01-02T11:30:00Z" }, haltWords: "halted" }).words).toBe("Halted");
  });

  it("says that it is not fully read where a Driver gave no answer, and what is known before it", () => {
    const unsure = { unsure: true };
    expect(says({}, unsure)).toEqual({ words: "Not fully read", tone: "plain" });
    expect(says({}, unsure, { worked: false }).words).toBe("Not fully read");
    const halted = { halt: { ...HALT, wake_at: "2027-01-02T13:00:00Z" }, haltWords: "halted", resumesItself: true };
    expect(says(halted, unsure).words).toMatch(/^Halted, wakes at .*, not fully read$/);
    expect(says({ haltWords: "halted" }, unsure).words).toBe("Halted, not fully read");
    expect(says({}, { ...unsure, working: true })).toEqual({ words: "Working, not fully read", tone: "works" });
  });

  it("tells a project without a Driver from one whose session is not open or not read", () => {
    expect(says(null, {}, { id: null }).words).toBe("No Driver yet");
    expect(says(null).words).toBe("Its Driver's session is not open");
    expect(says(null, { whole: false }).words).toBe("Not read");
  });
});
