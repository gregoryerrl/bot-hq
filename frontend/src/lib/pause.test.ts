import { describe, expect, it } from "vitest";
import { pausedByLine, type StoredPause } from "./pause";
import { formatTimestamp } from "./time";

const row = (over: Partial<StoredPause> = {}): StoredPause => ({
  session_id: "s1",
  paused_at: "2026-12-20T01:02:03.000Z",
  paused_by: "user",
  controller_session: null,
  controller_slug: null,
  state: "at_rest",
  state_at: "2026-12-20T01:02:03.000Z",
  turn_participant_id: null,
  carried: false,
  ...over,
});

describe("pausedByLine (#199)", () => {
  const at = formatTimestamp("2026-12-20T01:02:03.000Z");
  it("names the user", () => {
    expect(pausedByLine(row())).toBe(`by you at ${at}`);
  });
  it("names the controller and its session", () => {
    expect(
      pausedByLine(row({ paused_by: "controller", controller_slug: "driver", controller_session: "s9" })),
    ).toBe(`by driver of s9 at ${at}`);
  });
  it("says a Pause outlived a relaunch", () => {
    expect(pausedByLine(row({ carried: true }))).toBe(`by you at ${at}, kept across a relaunch`);
  });
  it("is nothing without a stored Pause", () => {
    expect(pausedByLine(null)).toBeNull();
    expect(pausedByLine(undefined)).toBeNull();
  });
});
