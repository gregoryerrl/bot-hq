import { describe, expect, it } from "vitest";
import type { AgentMessage, OpenSessionHalt, UserWordsView } from "../lib/bindings";
import type { WorkItem } from "./model";
import { chatRows, countsOf, stationLine, stations, stationSessions, uncovered } from "./stations";

const NOW = Date.parse("2026-12-21T12:00:00Z");
const halt = (wake_at: string | null, reason = "waiting on CI\nmore"): OpenSessionHalt => ({
  session_id: "d",
  declared_by: "driver",
  reason,
  declared_at: "2026-12-21T11:00:00Z",
  wake_at,
  at_rest: false,
  driver: null,
});
const item = (project: string | null | undefined, move: WorkItem["move"], sessionId = "x"): WorkItem => ({
  key: `${project}|${sessionId}`,
  ref: null,
  project,
  title: sessionId,
  move,
  reason: "",
  members: [{ kind: "session", id: sessionId, title: sessionId, project, move, reason: "", cards: 0, halted: false }],
  cards: 0,
});
const word = (id: number): UserWordsView => ({ message_id: id, created_at: "t", text: `you ${id}` });
const row = (id: number, author = "driver"): AgentMessage => ({
  id,
  session_id: "d",
  author,
  kind: "text",
  content: `${author} ${id}`,
  created_at: "t",
});

describe("stationLine", () => {
  it("says a Pause first, then the halt as declared, then the latest line", () => {
    expect(stationLine(halt(null), true, "hi", NOW)).toEqual({ state: "paused", line: "Paused · Halted — waiting on CI" });
    expect(stationLine(null, true, "hi", NOW)).toEqual({ state: "paused", line: "Paused" });
    expect(stationLine(halt("2026-12-21T13:00:00Z"), false, "hi", NOW).state).toBe("waking");
    expect(stationLine(halt("2026-12-21T13:00:00Z"), false, "hi", NOW).line).toMatch(/^Halted · wakes .+ — waiting on CI$/);
    // A wake that has passed is an ordinary halt: the user's move.
    expect(stationLine(halt("2026-12-21T11:30:00Z"), false, "hi", NOW)).toEqual({
      state: "halted",
      line: "Halted — waiting on CI",
    });
    expect(stationLine(null, false, "\n  done\nmore", NOW)).toEqual({ state: "open", line: "done" });
    expect(stationLine(null, false, null, NOW).line).toBe("nothing said yet");
  });

  it("says a Driver whose ring stopped by itself is at rest, not halted", () => {
    const rest = { ...halt(null, "Every participant passed a full lap — nothing to add."), declared_by: "system", at_rest: true };
    expect(stationLine(rest, false, "hi", NOW)).toEqual({
      state: "resting",
      line: "At rest — Every participant passed a full lap — nothing to add.",
    });
    expect(stationLine(rest, true, "hi", NOW).line).toBe("Paused · At rest — Every participant passed a full lap — nothing to add.");
  });
});

describe("counts and coverage", () => {
  const items = [item("a", "yours", "s1"), item("a", "parked", "s2"), item("b", "watching", "s3"), item(null, "yours", "s4")];

  it("counts a named project's moves, and nothing for a project not yet named", () => {
    expect(countsOf(items, "a")).toEqual({ yours: 1, watching: 0, parked: 1 });
    expect(countsOf(items, null)).toEqual({ yours: 0, watching: 0, parked: 0 });
    expect(countsOf(items, undefined)).toEqual({ yours: 0, watching: 0, parked: 0 });
  });

  it("orders stations by project, skips a Driver the session list has not caught up with, and names uncovered projects", () => {
    const list = stations({
      controllers: [
        { session_id: "dn", slugs: ["driver"] },
        { session_id: "db", slugs: ["driver"] },
        { session_id: "ghost", slugs: ["driver"] },
        { session_id: "da", slugs: ["driver"] },
      ],
      sessions: [
        { id: "dn", title: "n", last_message: null },
        { id: "db", title: "b", last_message: null },
        { id: "da", title: "a", last_message: null },
      ],
      projectOf: { dn: null, db: "b", da: "a" },
      halts: [],
      paused: () => false,
      items,
      now: NOW,
    });
    expect(list.map((s) => s.sessionId)).toEqual(["da", "db", "dn"]);
    expect(uncovered(items, list.slice(1))).toEqual(["a"]);
    expect(uncovered(items, list)).toEqual([]);
    // While a station's project is unread it may cover anything: say nothing.
    expect(uncovered(items, [{ ...list[1], project: undefined }])).toEqual([]);
    expect([...stationSessions(list[0], items)].sort()).toEqual(["da", "s1", "s2"]);
    expect([...stationSessions(list[2], items)]).toEqual(["dn"]);
  });
});

describe("chatRows", () => {
  it("keeps the user's recorded words and the Driver's prose, in channel order", () => {
    const { rows, cut } = chatRows([word(2)], 10, [row(1), row(2, "user"), row(3, "eyes"), row(4)], 10, ["driver"]);
    expect(rows.map((r) => r.text)).toEqual(["driver 1", "you 2", "driver 4"]);
    expect(cut).toBe(false);
  });

  it("drops rows older than the oldest of a cut window, so a gap never reads as silence", () => {
    // The channel window was cut at id 50: the user's word at 10 has no
    // Driver rows around it to show.
    const messages = [row(50), row(51), row(52)];
    const { rows, cut } = chatRows([word(10), word(53)], 10, messages, 3, ["driver"]);
    expect(rows.map((r) => r.id)).toEqual([50, 51, 52, 53]);
    expect(cut).toBe(true);
    // And the other way round.
    const other = chatRows([word(40), word(60)], 2, [row(10), row(50)], 10, ["driver"]);
    expect(other.rows.map((r) => r.id)).toEqual([40, 50, 60]);
    expect(other.cut).toBe(true);
  });
});
