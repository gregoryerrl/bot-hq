import { describe, it, expect } from "vitest";
import { needsYou, needsYouBySession, needsYouParts, wakesLabel } from "./attention";

// The user, 2026-09-25: gates and halts showed on neither the dashboard cards
// nor the header bell. Each kind is named on its own — a blended count is what
// rc3 D35 removed them for.
describe("needsYouBySession", () => {
  const question = (sid: string) => ({ session_id: sid, kind: "choice", options: ["A", "B"] });
  const gate = (sid: string) => ({ session_id: sid, kind: "approval", options: ["Approve", "Reject"] });
  const halt = (sid: string, wake_at: string | null = null) => ({
    session_id: sid,
    declared_by: "hands",
    reason: "your move",
    wake_at,
  });
  const NOW = Date.parse("2026-09-25T05:00:00Z");

  it("counts questions and approval gates apart, per session", () => {
    const n = needsYouBySession([question("a"), question("a"), gate("a"), gate("b")], [], NOW);
    expect(n.a).toEqual({ questions: 2, approvals: 1, urgent: 0, halt: null, held: null, wakesAt: null });
    expect(n.b.approvals).toBe(1);
    expect(needsYouParts(n.a)).toEqual(["approval waiting", "2 questions"]);
  });

  // Feedback #52: an URGENT gate is named first and apart from the ordinary
  // ones — the tile turns red on it.
  it("counts an urgent gate apart and names it first", () => {
    const urgent = { ...gate("a"), urgent_reason: "prod budget overrun" };
    const n = needsYouBySession([urgent, gate("a"), question("a")], [], NOW);
    expect(n.a).toEqual({ questions: 1, approvals: 2, urgent: 1, halt: null, held: null, wakesAt: null });
    expect(needsYouParts(n.a)).toEqual(["URGENT approval", "approval waiting", "1 question"]);
    const two = needsYouBySession([urgent, urgent], [], NOW);
    expect(needsYouParts(two.a)).toEqual(["2 URGENT approvals"]);
    const plain = needsYouBySession([{ ...gate("a"), urgent_reason: null }], [], NOW);
    expect(plain.a.urgent).toBe(0);
  });

  it("names a halt as the user's move, with its reason", () => {
    const n = needsYouBySession([], [halt("a")], NOW);
    expect(n.a.halt).toEqual({ reason: "your move", declaredBy: "hands", driver: null });
    expect(needsYou(n.a)).toBe(true);
    expect(needsYouParts(n.a)).toEqual(["halted — your move"]);
  });

  it("leaves a hold to its Driver while the Driver can be woken, and says why it is the user's again", () => {
    const by = (held: boolean, cannot_be_woken: string | null) =>
      needsYouBySession([], [{ ...halt("a"), driver: { session_id: "d", held, cannot_be_woken } }], NOW).a;
    expect(by(true, null)).toMatchObject({ halt: null, held: { reason: "your move" } });
    expect(needsYou(by(true, null))).toBe(false);
    expect(needsYouParts(by(true, "paused"))).toEqual(["held at rest — its Driver cannot be woken: paused"]);
    // A participant's own halt stays the user's move here, whoever directs the session.
    expect(needsYouParts(by(false, null))).toEqual(["halted — your move"]);
    expect(needsYouParts(by(false, "paused"))).toEqual(["halted — its Driver cannot be woken: paused"]);
  });

  it("does not count a temporary halt still ahead of its wake time", () => {
    const n = needsYouBySession([], [halt("a", "2026-09-25T05:30:00Z")], NOW);
    expect(needsYou(n.a)).toBe(false);
    expect(n.a.wakesAt).toBe("2026-09-25T05:30:00Z");
  });

  it("counts a temporary halt whose wake time has passed (EYES Q1)", () => {
    // The wake is held while the session is paused, stopped or behind a gate —
    // past its time, the session is waiting on the user.
    const n = needsYouBySession([], [halt("a", "2026-09-25T04:30:00Z")], NOW);
    expect(needsYou(n.a)).toBe(true);
    expect(n.a.halt?.reason).toBe("your move");
    expect(n.a.wakesAt).toBeNull();
  });

  it("ignores a legacy halt tray row", () => {
    const n = needsYouBySession([{ session_id: "a", kind: "halt", options: [] }], [], NOW);
    expect(needsYou(n.a)).toBe(false);
  });

  it("formats a wake time on the local clock", () => {
    const at = new Date(2026, 8, 25, 14, 5).toISOString();
    const sameDay = new Date(2026, 8, 25, 9, 0).getTime();
    expect(wakesLabel(at, sameDay)).toBe("wakes 14:05");
  });

  // Feedback #53: a halt can run two days, so a wake that is not today names
  // the day — "tomorrow", then the date.
  it("names the day when the wake is not today", () => {
    const at = new Date(2026, 8, 26, 14, 5).toISOString();
    expect(wakesLabel(at, new Date(2026, 8, 25, 23, 50).getTime())).toBe("wakes tomorrow 14:05");
    expect(wakesLabel(at, new Date(2026, 8, 24, 9, 0).getTime())).toBe("wakes Sep 26 14:05");
    expect(wakesLabel(at, new Date(2026, 8, 26, 0, 1).getTime())).toBe("wakes 14:05");
  });
});
