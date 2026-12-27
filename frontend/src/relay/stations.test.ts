import { describe, expect, it } from "vitest";
import type { NeedsYou } from "../lib/attention";
import type { ActionItemView, AgentMessage, OpenSessionHalt, UserWordsView } from "../lib/bindings";
import { PASS_NOTICE } from "../lib/chatRows";
import type { Card } from "./cards";
import type { Member, WorkItem } from "./model";
import { NO_DRIVER, chatRows, countsOf, docsOf, newestOwn, noDriver,saysSomething, stationItems, stationLine, stations, stationYours, waitingAt, withHalt, withReleased, type DriverOf, type Station } from "./stations";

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
const item = (project: string | null | undefined, move: WorkItem["move"], sessionId = "x"): WorkItem => {
  const lead: Member = { kind: "session", id: sessionId, title: sessionId, project, move, reason: "", cards: 0, stopped: null, openedAt: "t" };
  return { key: `${project}|${sessionId}`, ref: null, project, title: sessionId, move, reason: "", members: [lead], lead, cards: 0 };
};
const word = (id: number): UserWordsView => ({ message_id: id, created_at: "t", text: `you ${id}` });
const row = (id: number, author = "driver"): AgentMessage => ({
  id,
  session_id: "d",
  author,
  kind: "text",
  content: `${author} ${id}`,
  created_at: "t",
});
/** A call and its result as the pump stores them. */
const call = (id: number, tool: string, input: unknown, author = "driver") => ({
  ...row(id, author),
  kind: "tool_use",
  content: JSON.stringify({ input, name: `mcp__bot-hq-signaling__${tool}`, tool_use_id: `t${id}` }),
});
const refused = (id: number, of: number) => ({
  ...row(id),
  kind: "tool_result",
  content: JSON.stringify({ content: "refused", is_error: true, tool_use_id: `t${of}` }),
});

describe("stationLine", () => {
  it("says a Pause first, then the halt as declared, then the Driver's last words", () => {
    expect(stationLine(halt(null), true, "hi", NOW)).toEqual({ state: "paused", line: "Paused · Halted — waiting on CI" });
    expect(stationLine(null, true, "hi", NOW)).toEqual({ state: "paused", line: "Paused" });
    expect(stationLine(halt("2026-12-21T13:00:00Z"), false, "hi", NOW).state).toBe("waking");
    expect(stationLine(halt("2026-12-21T13:00:00Z"), false, "hi", NOW).line).toMatch(/^Halted, wakes by itself .+ — waiting on CI$/);
    // Under a Pause, or without a runtime, nothing wakes it.
    const waits = /Halted, its wake set for .+ — waiting on CI$/;
    expect(stationLine(halt("2026-12-21T13:00:00Z"), true, "hi", NOW).line).toMatch(new RegExp(`^Paused · ${waits.source}`));
    expect(stationLine(halt("2026-12-21T13:00:00Z"), false, "hi", NOW, 0, true).line).toMatch(new RegExp(`^${waits.source}`));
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
    const at = new Date("2026-12-21T11:00:00Z");
    const hm = `${String(at.getHours()).padStart(2, "0")}:${String(at.getMinutes()).padStart(2, "0")}`;
    // Since when, and what was last said — not the ring's words for stopping.
    expect(stationLine(rest, false, "\nThe suite is green.\nmore", NOW)).toEqual({
      state: "resting",
      line: `At rest since ${hm} — The suite is green.`,
    });
    expect(stationLine(rest, true, null, NOW).line).toBe(`Paused · At rest since ${hm}`);
    expect(stationLine(rest, false, null, NOW + 3 * 86_400_000).line).toMatch(/^At rest since Dec 2\d /);
  });

  it("names the open cards first, whatever else it says", () => {
    expect(stationLine(null, false, "done", NOW, 1).line).toBe("1 open card · done");
    expect(stationLine(null, false, null, NOW, 2).line).toBe("2 open cards");
    expect(stationLine(halt(null), true, "hi", NOW, 1).line).toBe("1 open card · Paused · Halted — waiting on CI");
  });
});

describe("counts and coverage", () => {
  const items = [item("a", "yours", "s1"), item("a", "parked", "s2"), item("b", "watching", "s3"), item(null, "yours", "s4")];

  const card = (session_id: string) => ({ choice_id: `c-${session_id}`, session_id }) as Card;
  const need = (over: Partial<NeedsYou>): NeedsYou => ({
    questions: 0, approvals: 0, urgent: 0, halt: null, held: null, wakesAt: null, ...over,
  });
  const counted = (
    project: string | null | undefined,
    over: { needs?: NeedsYou; cards?: Card[]; items?: WorkItem[]; driverOf?: DriverOf } = {},
  ) => {
    const under = stationItems({ sessionId: "d", project }, over.items ?? items, over.driverOf ?? {});
    const yours = stationYours({ sessionId: "d", needs: over.needs, cards: over.cards ?? [], docs: [], items: under });
    return countsOf(yours, under);
  };

  it("counts a named project's moves, and no items for a project not yet named", () => {
    expect(counted("a")).toEqual({ yours: 1, watching: 0, parked: 1 });
    expect(counted(null)).toEqual({ yours: 0, watching: 0, parked: 0 });
    expect(counted(undefined)).toEqual({ yours: 0, watching: 0, parked: 0 });
  });

  it("counts a session under the Driver that instructed it, whatever its project, and not under its project's", () => {
    // s3 of project b is d's; s1 of d's own project is another Driver's.
    const driverOf = { s3: "d", s1: "other" };
    expect(counted("a", { driverOf })).toEqual({ yours: 0, watching: 1, parked: 1 });
    // Its card goes with it, and a Driver without a project has it too.
    expect(counted("a", { driverOf, cards: [card("s1"), card("s3")] }).yours).toBe(1);
    expect(counted(null, { driverOf })).toEqual({ yours: 0, watching: 1, parked: 0 });
  });

  it("stands an item two Drivers work on under both, each by its own part", () => {
    const mine = { ...item("a", "yours", "s1").members[0], title: "fix #7" };
    const theirs = { ...item("a", "watching", "s2").members[0], title: "review #7" };
    const shared = [{ ...item("a", "yours", "s1"), members: [mine, theirs] }];
    const driverOf = { s2: "other" };
    const parts = (sessionId: string) =>
      stationItems({ sessionId, project: sessionId === "d" ? "a" : "b" }, shared, driverOf).map((i) => [i.title, i.move]);
    expect(parts("d")).toEqual([["fix #7", "yours"]]);
    expect(parts("other")).toEqual([["review #7", "watching"]]);
  });

  it("stands a planner task under the Driver that directed it last, else under its project's", () => {
    const task = { kind: "task", project: "a", id: 3, number: 1, title: "t", move: "parked", reason: "", held: true } as const;
    const withTask = [{ ...item("a", "parked"), members: [task] }];
    expect(counted("a", { items: withTask }).parked).toBe(1);
    expect(counted("b", { items: withTask }).parked).toBe(0);
    // By its id, not by the number it shows or another project's task.
    const under = (project: string, driverOf: DriverOf) => counted(project, { items: withTask, driverOf }).parked;
    expect([under("a", { "a/3": "other" }), under("b", { "a/3": "d" })]).toEqual([0, 1]);
    expect(under("a", { "a/1": "other", "b/3": "other" })).toBe(1);
  });

  it("counts a station's open cards in Yours, with no project too, and never one thing twice", () => {
    // The Driver's own card counts whether or not its session has a project.
    expect(counted(null, { needs: need({ questions: 1 }), cards: [card("d")] }).yours).toBe(1);
    expect(counted("a", { needs: need({ questions: 1 }), cards: [card("d")] }).yours).toBe(2);
    // An item that waits on a card is that card, not both.
    const asks = { ...items[0].members[0], cards: 1 } as WorkItem["members"][number];
    const carded = [{ ...items[0], cards: 1, members: [asks] }, items[1]];
    expect(counted("a", { items: carded, cards: [card("s1")] })).toEqual({ yours: 1, watching: 0, parked: 1 });
    // Beside it in the same item, a session halted for the user is one more.
    const on7 = [asks, item("a", "yours", "s5").members[0], item("a", "parked", "s6").members[0]].map((m) => ({ ...m, title: `${m.title} #7` }));
    const both = [{ ...carded[0], members: on7 }];
    expect(counted("a", { items: both, cards: [card("s1")] })).toEqual({ yours: 2, watching: 0, parked: 0 });
    // Another project's card is not this station's.
    expect(counted("a", { cards: [card("s3")] }).yours).toBe(1);
  });

  it("stands a document where its session's cards stand, and counts it in Yours there", () => {
    const items = stationItems({ sessionId: "d", project: "alpha" }, [item("alpha", "watching", "x"), item("beta", "yours", "y")], {});
    const docs = ["d", "x", "y"].map((session_id) => ({ session_id }) as ActionItemView);
    expect(docsOf({ sessionId: "d", items }, docs)).toEqual(docs.slice(0, 2));
    const yours = stationYours({ sessionId: "d", needs: undefined, cards: [], docs, items });
    expect(countsOf(yours, items)).toEqual({ yours: 2, watching: 1, parked: 0 });
    // The parts, as the headline names them, and what "Yours" adds up to.
    const all = { ...yours, cards: [card("s1")], members: [...items[0].members, { kind: "task" } as Member], ownHalt: true };
    expect(waitingAt(all)).toEqual({ cards: 1, halted: 2, asking: 1, docs: 2 });
    expect(countsOf(all, []).yours).toBe(6);
  });

  it("counts the Driver's own halt when it is the user's move, not one at rest or beside its card", () => {
    const own = { reason: "r", declaredBy: "driver", driver: null };
    expect(counted(null, { needs: need({ halt: own }) }).yours).toBe(1);
    expect(counted(null, { needs: need({ halt: { ...own, atRest: true } }) }).yours).toBe(0);
    expect(counted(null, { needs: need({ halt: own, questions: 1 }), cards: [card("d")] }).yours).toBe(1);
  });

  it("orders stations by project, skips a Driver the session list has not caught up with, and names uncovered projects", () => {
    const list = stations({
      controllers: [
        // One halted since it last wrote, and one was refused its halt.
        { session_id: "dn", slugs: ["driver"], last: [{ ...row(1), created_at: "2026-12-21T11:30:00Z" }, call(2, "halt", { reason: "Ready." })] },
        { session_id: "db", slugs: ["driver"], last: [row(1), call(2, "halt", { reason: "Waiting for a peer" }), refused(3, 2)] },
        { session_id: "ghost", slugs: ["driver"], last: [row(1)] },
        { session_id: "da", slugs: ["driver"], last: [] },
      ],
      sessions: [
        { id: "dn", title: "n" },
        { id: "db", title: "b" },
        { id: "da", title: "a" },
      ],
      projectOf: { dn: null, db: "b", da: "a" },
      halts: [],
      needs: {},
      cards: [],
      docs: [],
      paused: () => false,
      turn: () => ({}),
      items,
      driverOf: {},
      now: NOW,
    });
    expect(list.map((s) => s.sessionId)).toEqual(["da", "db", "dn"]);
    expect(list.map((s) => s.items.length)).toEqual([2, 1, 0]);
    // A halt is said, also one that has ended; a refused one is not.
    expect(list.map((s) => [s.line, s.saidAt])).toEqual([["nothing said yet", null], ["driver 1", "t"], ["Ready.", "t"]]);
    const says = (its: WorkItem[], under: Station[], driverOf: DriverOf) => noDriver(its, under, driverOf, [], [])?.line;
    expect(says(items, list.slice(1), {})).toBe("No Driver session open for a");
    // While a station's project is unread it may cover anything: say nothing.
    expect(noDriver(items, [{ ...list[1], project: undefined }], {}, [], [])).toBeNull();
    // What stands under none: never a session an open Driver instructed.
    const left = (under: Station[], driverOf: DriverOf) => noDriver(items, under, driverOf, [], [])?.items.map((i) => i.key);
    expect(left(list.slice(1), {})).toEqual(["s:s1", "s:s4", "s:s2"]);
    expect(left(list.slice(1), { s1: "db", s2: "ghost", s4: "dn" })).toBeUndefined();
    // One with no project is no station's, though a Driver has none either.
    expect(noDriver(items, list, {}, [card("s4")], [])).toMatchObject({
      line: "1 open card · No open Driver directs these",
      counts: { yours: 2, watching: 0, parked: 0 },
    });
    // A project whose every session an open Driver directs is not without one.
    expect(says(items, list.slice(1), { s1: "db" })).toBe("No Driver session open for a");
    expect(says(items, list.slice(1), { s1: "db", s2: "dn" })).toBe("No open Driver directs these");
    // Its tasks are counted: a Driver of another project can direct the others,
    // and the entry says nothing of all a project's tasks.
    const task = (id: number, project = "a") => ({ kind: "task", project, id, number: id, title: "t", move: "parked", reason: "", held: true }) as const;
    const tasks = { ...item("a", "parked"), members: [task(3), task(4), task(5), task(6, "c")] };
    expect(noDriver([tasks, items[0]], list.slice(1), { s1: "db", "a/3": "db" }, [], [])).toMatchObject({
      line: "3 tasks that no open Driver directs: a, c",
      counts: { yours: 0, watching: 0, parked: 3 },
    });
    expect(says([{ ...tasks, members: [task(3)] }, items[0]], list.slice(1), {})).toBe(
      "No Driver session open for a · 1 task that no open Driver directs: a",
    );
    // Not once a Driver of another project directed them.
    expect(says([{ ...tasks, members: [task(3)] }], list.slice(1), { "a/3": "db" })).toBeUndefined();
  });
});

describe("newestOwn", () => {
  const at = (time: string) => `2026-12-21T${time}Z`;
  const halted = { ...call(2, "halt", { reason: "**Ready.** The build is next.\nmore" }), created_at: at("10:00:00") };
  const text = (messages: AgentMessage[], turn: Record<string, number>) => newestOwn(messages, ["driver"], turn)?.text;

  it("says of a halt's words that they are from before the turn that runs", () => {
    expect(text([row(1), halted], { slot0: Date.parse(at("10:05:00")) })).toBe("before this turn: Ready. The build is next.");
    // Not while its own turn is still ending, nor where no turn's start is known.
    expect(text([row(1), halted], { slot0: Date.parse(at("09:50:00")) })).toMatch(/^\*\*Ready/);
    expect(text([row(1), halted], {})).toMatch(/^\*\*Ready/);
  });

  it("leaves what a Driver wrote as it is", () => {
    expect(text([halted, row(3)], { slot0: Date.parse(at("10:05:00")) })).toBe("driver 3");
    expect(text([], {})).toBeUndefined();
  });
});

it("gives what stands under no Driver an id that no session can have", () => {
  // What `create_session` takes.
  expect(NO_DRIVER).not.toMatch(/^[A-Za-z0-9_-]{1,128}$/);
});

describe("withReleased", () => {
  const rowAt = (id: number, time: string, over = {}) => ({ id, at: `2026-12-21T${time}Z`, slug: "driver", text: `row ${id}`, ...over });
  const haltAt = (time: string, reason: string) => ({ declared_at: `2026-12-21T${time}Z`, declared_by: "system", reason });
  const texts = (rows: { text: string }[]) => rows.map((r) => r.text);

  it("puts each where it was declared, and of halts with nothing between them the last", () => {
    const own = rowAt(3, "10:20:00", { halt: { earlier: 2 } });
    const rows = [rowAt(1, "10:00:00"), rowAt(2, "10:10:00"), own];
    expect(withReleased(rows, [], false)).toBe(rows);
    const placed = withReleased(rows, [haltAt("10:05:00", "limit 1"), haltAt("10:06:00", "limit 2"), haltAt("10:15:00", "limit 3")], false);
    expect(texts(placed)).toEqual(["row 1", "limit 2", "row 2", "row 3"]);
    expect(placed[1]!.halt).toEqual({ earlier: 1 });
    expect(placed[3]!.halt).toEqual({ earlier: 3 });
    expect(new Set(placed.map((r) => r.id)).size).toBe(4);
  });

  it("leaves out those from before a chat whose older rows are missing", () => {
    const rows = [rowAt(5, "10:00:00")];
    const early = [haltAt("09:00:00", "long ago"), haltAt("10:30:00", "since")];
    expect(texts(withReleased(rows, early, true))).toEqual(["row 5", "since"]);
    expect(texts(withReleased(rows, early, false))).toEqual(["long ago", "row 5", "since"]);
  });
});

describe("chatRows", () => {
  const all = (...rows: AgentMessage[]) => ({ rows, more: false });

  it("keeps the user's recorded words and the Driver's prose, in channel order", () => {
    const { rows, cut } = chatRows([word(2)], 10, all(row(1), row(2, "user"), row(3, "eyes"), row(4)), ["driver"]);
    expect(rows.map((r) => r.text)).toEqual(["driver 1", "you 2", "driver 4"]);
    expect(cut).toBe(false);
  });

  it("leaves a Driver's pass out", () => {
    const pass = { ...row(3), content: PASS_NOTICE };
    expect(chatRows([], 10, all(row(1), pass), ["driver"]).rows.map((r) => r.id)).toEqual([1]);
  });

  it("never leaves the user's words out for the Driver's window, and says where that starts", () => {
    const newest = { rows: [row(50), row(51)], more: true };
    const { rows, cut, gap } = chatRows([word(10), word(53)], 10, newest, ["driver"]);
    expect(rows.map((r) => r.id)).toEqual([10, 50, 51, 53]);
    expect([cut, gap?.id]).toEqual([false, 50]);
    // With no word before it, what is missing is before the first row.
    expect(chatRows([word(53)], 10, newest, ["driver"])).toMatchObject({ cut: true, gap: null });
    // Nothing of the Driver could be read: the words stand, and it is said.
    expect(chatRows([word(10)], 10, { rows: [], more: true }, ["driver"])).toMatchObject({ rows: [{ id: 10 }], cut: true, gap: null });
    // Where the words are cut, the Driver's rows before them go: no gap to say.
    const other = chatRows([word(40), word(60)], 2, { rows: [row(10), row(50)], more: true }, ["driver"]);
    expect(other.rows.map((r) => r.id)).toEqual([40, 50, 60]);
    expect([other.cut, other.gap]).toEqual([true, null]);
  });

  it("tells the rows that can change it from the rest of the tool traffic", () => {
    const ok = { ...refused(3, 2), content: JSON.stringify({ content: "x", is_error: false, tool_use_id: "t2" }) };
    const rows = [row(1), call(2, "halt", {}), call(2, "mark_awaiting_user", {}), refused(3, 2), ok, call(4, "session_doc_read", { slug: "halt" })];
    expect(rows.map(saysSomething)).toEqual([true, true, true, true, false, false]);
  });

  it("keeps a Driver's halts by their reasons, the last of a run, and no refused one", () => {
    const messages = [
      row(1),
      call(2, "mark_awaiting_user", { reason: "waiting on CI", wake_after_secs: 600 }),
      call(3, "session_doc_read", { slug: "plan" }),
      // One harness stores the arguments as text.
      call(4, "halt", '{"reason":"Still waiting."}'),
      call(5, "halt", {}),
      call(6, "halt", { reason: "a peer's" }, "eyes"),
      row(7),
      call(8, "mark_awaiting_user", { reason: "waiting on EYES" }),
      refused(9, 8),
    ];
    const { rows } = chatRows([word(10)], 10, all(...messages), ["driver"]);
    expect(rows.map((r) => [r.text, r.halt?.earlier])).toEqual([
      ["driver 1", undefined],
      ["Still waiting.", 1],
      ["driver 7", undefined],
      ["you 10", undefined],
    ]);
    // Said again after the user's answer: another run.
    const more = chatRows([word(10)], 10, all(...messages, call(11, "halt", { reason: "Done." })), ["driver"]);
    expect(more.rows[more.rows.length - 1]).toMatchObject({ text: "Done.", halt: { earlier: 0 } });
  });

  it("puts the halt that stands in the chat once", () => {
    const rows = chatRows([], 10, all(row(1), call(2, "halt", { reason: " Which one? " }), row(3)), ["driver"]).rows;
    const halt = { declared_by: "driver", reason: "Which one?", declared_at: rows[1].at };
    expect(withHalt(rows, null)).toEqual({ rows, standing: null });
    expect(withHalt(rows, halt)).toEqual({ rows, standing: rows[1] });
    // Another's is among them at its time: last here.
    const limit = { declared_by: "bot-hq", reason: "Provider limit reached.", declared_at: "2027-01-01T00:00:00Z" };
    const placed = withHalt(rows, limit);
    expect(placed.rows.map((r) => r.text)).toEqual(["driver 1", "Which one?", "driver 3", "Provider limit reached."]);
    expect(placed.standing).toBe(placed.rows[3]);
  });

  it("takes no released halt for the one that stands, though both say the same", () => {
    const rows = chatRows([], 10, all(row(1), row(3)), ["driver"]).rows;
    const limit = (declared_at: string) => ({ declared_by: "bot-hq", reason: "Provider limit reached.", declared_at });
    const [first, second] = [limit("2027-01-01T00:00:00Z"), limit("2027-01-01T05:00:00Z")];
    const placed = withHalt(withReleased(rows, [first], false), second);
    expect(placed.rows.map((r) => [r.text, r.at]).slice(2)).toEqual([
      ["Provider limit reached.", first.declared_at],
      ["Provider limit reached.", second.declared_at],
    ]);
    expect(placed.standing).toBe(placed.rows[3]);
  });
});
