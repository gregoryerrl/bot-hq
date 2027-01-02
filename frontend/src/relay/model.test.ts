import { describe, expect, it } from "vitest";
import type { NeedsYou } from "../lib/attention";
import type { HaltDriver, TaskView } from "../lib/bindings";
import { filterItems, newestHaltFirst, onDesk, parseRef, rowWords, sessionMember, taskGroups, taskMember, waitsForUser, workItems, type Member } from "./model";

const NOW = Date.parse("2026-12-21T12:00:00Z");
const none: NeedsYou = { questions: 0, approvals: 0, urgent: 0, halt: null, held: null, wakesAt: null };
const sess = (id: string, title: string, extra: Partial<{ last_message: string; last_author: string; last_message_at: string }> = {}) => ({
  id,
  title,
  last_message: extra.last_message ?? null,
  last_author: extra.last_author ?? null,
  last_message_at: extra.last_message_at ?? null,
  created_at: "2026-12-21T10:00:00Z",
});
type TaskOver = Partial<Omit<TaskView, "run">> & { run?: Partial<NonNullable<TaskView["run"]>> | null };
const task = (number: number, title: string, over: TaskOver = {}) =>
  ({
    number,
    title,
    status: "running",
    hold: false,
    archived_at: null,
    ...over,
    run: over.run === null ? null : { sight: "working", asking: null, last_line: null, ...(over.run ?? {}) },
  }) as unknown as TaskView;

describe("parseRef", () => {
  it("reads issue and pull-request numbers in their usual forms", () => {
    expect(parseRef("fix the parser #1578")).toEqual({ kind: "issue", n: 1578 });
    expect(parseRef("#12 first")).toEqual({ kind: "issue", n: 12 });
    expect(parseRef("review PR 388")).toEqual({ kind: "pr", n: 388 });
    expect(parseRef("review PR #388")).toEqual({ kind: "pr", n: 388 });
    expect(parseRef("land pull request 41")).toEqual({ kind: "pr", n: 41 });
  });

  it("takes the first of several, and ignores what only looks like one", () => {
    expect(parseRef("PR 9 closes #4")).toEqual({ kind: "pr", n: 9 });
    expect(parseRef("C# tooling")).toBeNull();
    expect(parseRef("abc#12")).toBeNull();
    expect(parseRef("##5")).toBeNull();
    expect(parseRef("Printing 3 pages")).toBeNull();
    expect(parseRef("no number here")).toBeNull();
  });
});

describe("a session's move", () => {
  it("is yours for a card, named by kind, or an ordinary halt, told by its reason's first line", () => {
    const gate = sessionMember(sess("s-1", "t"), "p", { ...none, approvals: 1 }, null, NOW);
    expect(gate).toMatchObject({ move: "yours", reason: "approval waiting", cards: 1 });
    const halted = (over: object) =>
      sessionMember(sess("s-1", "t"), "p", { ...none, halt: { reason: "**Built.** Which way next?\nmore", declaredBy: "hands", driver: null, ...over } }, null, NOW);
    expect(halted({})).toMatchObject({ move: "yours", reason: "Built. Which way next?", stopped: "halted" });
    expect(halted({ overdue: true }).reason).toBe("halted — your move (its wake time has passed) — Built. Which way next?");
    expect(halted({ reason: "" }).reason).toBe("halted — your move");
  });

  it("reads a session that holds control by a controller's rules, where it is not its project's Driver", () => {
    const needs: NeedsYou = { ...none, halt: { reason: "All is done.", declaredBy: "hands", driver: null, atRest: true } as NeedsYou["halt"] };
    expect(sessionMember(sess("s-1", "t"), "p", needs, null, NOW).move).toBe("yours");
    expect(sessionMember(sess("s-1", "t"), "p", needs, null, NOW, {}, null, true).move).not.toBe("yours");
  });

  it("says since when: its oldest card, its halt or its latest line, and leaves a Pause to its own words", () => {
    const s = sess("s-1", "t #7", { last_message: "ran it", last_message_at: "2026-12-21T11:00:00Z" });
    const times = { asked: "2026-12-21T09:00:00Z", halted: "2026-12-21T10:00:00Z" };
    const halt = { reason: "r", declaredBy: "hands", driver: null };
    const since = (needs: NeedsYou | undefined, paused: string | null = null) =>
      workItems([sessionMember(s, "p", needs, paused, NOW, times)])[0].since;
    expect(since({ ...none, halt, approvals: 1 })).toBe(times.asked);
    expect(since({ ...none, halt })).toBe(times.halted);
    expect(since({ ...none, held: { reason: "r" } })).toBe(times.halted);
    expect(since(undefined)).toBe("2026-12-21T11:00:00Z");
    expect(since(undefined, "paused by you since 09:00")).toBeNull();
    // An item's time is that of the member its move comes from.
    const other = sessionMember(sess("s-2", "u #7", { last_message: "x", last_message_at: "2026-12-21T11:30:00Z" }), "p", undefined, null, NOW);
    expect(workItems([other, sessionMember(s, "p", { ...none, halt }, null, NOW, times)])[0]).toMatchObject({ move: "yours", since: times.halted });
  });

  const drv = { session_id: "d", held: false, cannot_be_woken: null };
  const halted = (driver: HaltDriver | null): NeedsYou => ({ ...none, halt: { reason: "r", declaredBy: "hands", driver } });
  const held: NeedsYou = { ...none, held: { reason: "r" } };

  it("is its Driver's when it is halted with no card and a Driver directs or holds it", () => {
    const m = sessionMember(sess("s-1", "t"), "p", halted(drv), null, NOW);
    expect(m).toMatchObject({ move: "parked", reason: "halted · its Driver's move — r", stopped: "halted" });
    expect(sessionMember(sess("s-1", "t"), "p", held, null, NOW)).toMatchObject({
      move: "parked",
      reason: "held at rest by its Driver — r",
      stopped: "at rest",
    });
    // A Pause is said first, as for any parked session.
    expect(sessionMember(sess("s-1", "t"), "p", halted(drv), "paused by you since 09:00", NOW)).toMatchObject({ move: "parked", reason: "paused by you since 09:00" });
  });

  it("tells its newest line, not the ring's words, when it stopped by itself under a Driver", () => {
    const rest: NeedsYou = { ...none, halt: { reason: "Every participant passed a full lap.", declaredBy: "system", driver: drv, atRest: true } };
    const of = (last: object, needs: NeedsYou | undefined = rest) => sessionMember(sess("s-1", "t", last), "p", needs, null, NOW);
    expect(of({ last_message: "The suite is green.", last_author: "hands" })).toMatchObject({
      move: "parked",
      stopped: "at rest",
      reason: "at rest · its Driver's move — The suite is green.",
    });
    expect(of({}).reason).toBe("at rest · its Driver's move — nothing said yet");
    // The same where it is his move: no Driver directs it, or none can be woken.
    const mine = (driver: HaltDriver | null) => of({ last_message: "All green.", last_author: "hands" }, { ...rest, halt: { ...rest.halt!, driver } });
    expect(mine(null)).toMatchObject({ move: "yours", stopped: "at rest", reason: "at rest — All green." });
    expect(mine({ ...drv, cannot_be_woken: "paused" })).toMatchObject({
      move: "yours",
      reason: "at rest — its Driver cannot be woken: paused — All green.",
    });
    // His own answer is not the session's line, at rest or at work.
    const his = { last_message: "Tray answer 1234 — Q: Which?\nPicked: A", last_author: "user", last_message_at: "2026-12-21T11:00:00Z" };
    expect(of(his).reason).toBe("at rest · its Driver's move — nothing said since it was last written to");
    expect(of(his, none)).toMatchObject({ move: "watching", reason: "nothing said since it was last written to", since: his.last_message_at });
  });

  it("tells a row at a station how old a halt is, which a tile says at its top", () => {
    const at = "2026-12-21T11:57:00Z";
    const last = { last_message: "All green.", last_author: "hands", last_message_at: "2026-12-21T11:50:00Z" };
    const row = (needs: NeedsYou, paused: string | null = null, halted: string | undefined = at) => {
      const m = sessionMember(sess("s-1", "t", last), "p", needs, paused, NOW, { halted });
      expect(rowWords(workItems([m])[0], NOW)).toBe(rowWords(m as never, NOW));
      return rowWords(m as never, NOW);
    };
    expect(row(halted(drv))).toBe("halted 3m ago · its Driver's move — r");
    expect(row(halted(null))).toBe("halted 3m ago — r");
    expect(row({ ...none, halt: { reason: "", declaredBy: "hands", driver: null } })).toBe("halted 3m ago — your move");
    expect(row(halted({ ...drv, cannot_be_woken: "paused" }))).toBe("halted 3m ago — its Driver cannot be woken: paused — r");
    expect(row({ ...none, wakesAt: "2026-12-21T12:30:00Z" })).toMatch(/^halted 3m ago, wakes by itself at \d\d:\d\d$/);
    // The needs keep no reason of a halt that wakes by itself: it comes with its time.
    const timed = (needs: NeedsYou, reason = "The **build** runs.") =>
      sessionMember(sess("s-1", "t"), "p", needs, null, NOW, { halted: at, reason });
    const waking: NeedsYou = { ...none, wakesAt: "2026-12-21T12:30:00Z" };
    expect(rowWords(timed(waking) as never, NOW)).toMatch(/^halted 3m ago, wakes by itself at \d\d:\d\d — The build runs\.$/);
    expect(rowWords(timed({ ...waking, questions: 1 }) as never, NOW)).toMatch(/^1 question · halted, wakes by itself at \d\d:\d\d$/);
    expect(timed(waking).reason).toMatch(/^halted, wakes by itself at \d\d:\d\d$/); // the Desk's tile, as before
    // Its reason can begin with the word too: that one is no state.
    expect(row({ ...none, halt: { reason: "halted the build", declaredBy: "hands", driver: null } })).toBe("halted 3m ago — halted the build");
    // Nobody declared it: the line that is told has the age, as in Agents.
    const rest: NeedsYou = { ...none, halt: { reason: "A full lap.", declaredBy: "system", driver: drv, atRest: true } };
    expect(row(rest)).toBe("at rest · its Driver's move — 10m ago · All green.");
    expect(row(held)).toBe("held at rest by its Driver — r");
    // Beside a card, under a Pause and with no time on record it stays as it was.
    expect(row({ ...halted(drv), questions: 1 })).toBe("1 question · halted");
    expect(row(halted(drv), "paused by you since 09:00")).toBe("paused by you since 09:00");
    expect(rowWords(sessionMember(sess("s-1", "t"), "p", halted(drv), null, NOW) as never, NOW)).toBe("halted · its Driver's move — r");
  });

  it("stands the newest halt first at a station, under what holds a card, and leaves the rest as it stood", () => {
    const of = (id: string, needs: NeedsYou | undefined, halted?: string) => sessionMember(sess(id, id), "p", needs, null, NOW, { halted });
    const rows = [
      of("old", halted(drv), "2026-12-21T09:00:00Z"),
      of("untimed", halted(drv)),
      of("new", halted(drv), "2026-12-21T11:00:00Z"),
      of("works", undefined),
      of("mine", halted(null), "2026-12-21T10:00:00Z"),
      of("asks", { ...none, questions: 1 }),
      of("works too", undefined),
    ];
    const order = ["asks", "mine", "works", "works too", "new", "old", "untimed"];
    expect([...rows].sort(newestHaltFirst as never).map((m) => m.title)).toEqual(order);
    expect(workItems(rows).sort(newestHaltFirst).map((i) => i.title)).toEqual(order);
    // The Desk keeps its own order.
    expect(workItems(rows).map((i) => i.title)).toEqual(["mine", "asks", "works", "works too", "old", "untimed", "new"]);
  });

  it("is yours again, with the reason, while its Driver cannot be woken", () => {
    const stuck = { ...drv, cannot_be_woken: "paused" };
    expect(sessionMember(sess("s-1", "t"), "p", halted(stuck), null, NOW)).toMatchObject({
      move: "yours",
      reason: "halted — its Driver cannot be woken: paused — r",
    });
  });

  it("stays yours for a card whoever directs it, and the halt beside it is not called yours", () => {
    const both = { ...halted(drv), questions: 1 };
    expect(sessionMember(sess("s-1", "t"), "p", both, null, NOW)).toMatchObject({ move: "yours", reason: "1 question · halted" });
    expect(sessionMember(sess("s-1", "t"), "p", { ...held, approvals: 1 }, null, NOW)).toMatchObject({
      move: "yours",
      reason: "approval waiting · held at rest",
    });
    expect(sessionMember(sess("s-1", "t"), "p", { ...halted(null), questions: 1 }, null, NOW)).toMatchObject({
      reason: "1 question · halted — your move",
    });
  });

  it("is parked while paused or before a temporary halt's wake", () => {
    expect(sessionMember(sess("s-1", "t"), "p", undefined, "paused by you since 09:00", NOW)).toMatchObject({ move: "parked", reason: "paused by you since 09:00", stopped: "paused" });
    // Halted under its Driver as well: the word of its line.
    expect(sessionMember(sess("s-1", "t"), "p", halted(drv), "paused by you since 09:00", NOW)).toMatchObject({ reason: "paused by you since 09:00", stopped: "paused" });
    const wake = sessionMember(sess("s-1", "t"), "p", { ...none, wakesAt: "2026-12-21T12:30:00Z" }, null, NOW);
    expect(wake.move).toBe("parked");
    expect(wake.reason).toMatch(/^halted, wakes by itself at /);
  });

  it("is yours even when paused, if something waits on the user", () => {
    expect(sessionMember(sess("s-1", "t"), "p", { ...none, questions: 2 }, "paused by you since 09:00", NOW)).toMatchObject({
      move: "yours",
      reason: "2 questions",
    });
  });

  it("is watched otherwise, with its latest line", () => {
    const m = sessionMember(sess("s-1", "t", { last_message: "\n  ran the suite\nmore", last_author: "hands" }), null, undefined, null, NOW);
    // The line alone: the author is a slug, which stays off the screen.
    expect(m).toMatchObject({ move: "watching", reason: "ran the suite", project: null });
    expect(sessionMember(sess("s-1", "t"), null, undefined, null, NOW).reason).toBe("nothing said yet");
    // A bare number says what it is.
    const bare = sessionMember(sess("s-1", "t", { last_message: "42" }), null, undefined, null, NOW);
    expect(bare.reason).toBe("its last line: 42");
  });

  it("says whether its latest line is of the turn that runs", () => {
    const at = "2026-12-21T11:00:00Z";
    const [early, late] = [Date.parse("2026-12-21T10:59:00Z"), Date.parse("2026-12-21T11:01:00Z")];
    const spoken = (turn: Record<number, number> | null, over: Parameters<typeof sess>[2] = {}) => {
      const m = sessionMember(sess("s-1", "t", { last_message: "ran the suite", last_author: "hands", last_message_at: at, ...over }), null, undefined, null, NOW, {}, turn);
      return m.kind === "session" ? m.spoken : undefined;
    };
    expect(spoken({ 0: early })).toBe("now");
    expect(spoken({ 0: late })).toBe("before");
    // One of two turns can have said it.
    expect(spoken({ 0: late, 1: early })).toBe("now");
    // A start that is not known proves neither.
    expect(spoken({})).toBeNull();
    // Nothing runs, or no participant said it.
    expect(spoken(null)).toBeNull();
    expect(spoken({ 0: early }, { last_author: "user" })).toBeNull();
  });

  it("gives its work item the line's turn with the line", () => {
    const at = "2026-12-21T11:00:00Z";
    const m = sessionMember(sess("s-1", "t", { last_message: "ran the suite", last_author: "hands", last_message_at: at }), null, undefined, null, NOW, {}, { 0: Date.parse("2026-12-21T11:01:00Z") });
    expect(workItems([m])[0]).toMatchObject({ reason: "ran the suite", since: at, spoken: "before" });
  });
});

describe("a task", () => {
  it("is on the Desk with a run while running or held, not archived", () => {
    expect(onDesk(task(1, "a"))).toBe(true);
    expect(onDesk(task(1, "a", { status: "done", hold: true }))).toBe(true);
    expect(onDesk(task(1, "a", { status: "done" }))).toBe(false);
    expect(onDesk(task(1, "a", { run: null }))).toBe(false);
    expect(onDesk(task(1, "a", { archived_at: "2026-12-20T00:00:00Z" }))).toBe(false);
  });

  it("is on the Desk while its run waits for the user, whatever its status, and not for a question of a run that ended", () => {
    const asking = JSON.stringify({ asked: [{ question: "Which branch?", options: [] }] });
    const run = (sight: string, over = {}) => ({ session: "x", refused: [], sight, asking: null, ...over }) as never;
    for (const status of ["agreed", "done", "dropped"]) {
      expect(onDesk(task(1, "a", { status, run: run("waiting") }))).toBe(true);
      expect(waitsForUser(task(1, "a", { status, run: run("idle", { asking }) }))).toBe(true);
      expect(onDesk(task(1, "a", { status, run: run("working") }))).toBe(false);
      expect(onDesk(task(1, "a", { status, run: run("retired", { asking }) }))).toBe(false);
    }
    // Nor when a hold keeps the finished one on the Desk.
    const kept = task(1, "a", { status: "done", hold: true, run: run("retired", { asking }) });
    expect([onDesk(kept), waitsForUser(kept)]).toEqual([true, false]);
    expect(taskMember("p", kept)).toMatchObject({ move: "parked", reason: "done · held" });
    // One in progress still waits for its answer while its session sleeps.
    expect(waitsForUser(task(1, "a", { run: run("no_process", { asking }) }))).toBe(true);
    expect(waitsForUser(task(1, "a", { archived_at: "2026-12-20T00:00:00Z", run: run("waiting") }))).toBe(false);
  });

  it("is parked, not watched, when no process works on it, with its last line kept", () => {
    const run = (over: Record<string, unknown>) => task(3, "t", { run: { session: "x", refused: [], ...over } as never });
    expect(taskMember("p", run({ sight: "no_process" }))).toMatchObject({ move: "parked", reason: "Asleep" });
    expect(taskMember("p", run({ sight: "no_process", last_line: "built it" })).reason).toBe("Asleep · built it");
    expect(taskMember("p", run({ sight: "gone" }))).toMatchObject({ move: "parked", reason: "Gone" });
    expect(taskMember("p", run({ sight: "unknown", unknown_because: null }))).toMatchObject({ move: "parked", reason: "Not known" });
    // A start that has not been seen to arrive is still on its way.
    expect(taskMember("p", run({ session: null, sight: "unknown" }))).toMatchObject({ move: "watching", reason: "No session yet" });
    expect(taskMember("p", run({ sight: "idle" }))).toMatchObject({ move: "watching", reason: "Idle" });
  });

  it("is yours while its session stands at a prompt; a Codex thread's wait is its own", () => {
    const run = (over: Record<string, unknown>) => task(3, "t", { run: { session: "x", sight: "waiting", refused: [], ...over } as never });
    expect(taskMember("p", run({ waiting_for: "permission to run a command" }))).toMatchObject({
      move: "yours",
      reason: "waits for you: permission to run a command",
    });
    expect(taskMember("p", run({ codex: { thread: "th" } }))).toMatchObject({ move: "watching", reason: "Waiting" });
  });

  it("stands apart from what is in progress once nothing runs for it", () => {
    const groups = taskGroups([
      task(1, "live", { run: { session: "x", sight: "working" } as never }),
      task(2, "asleep", { run: { session: "x", sight: "no_process" } as never }),
      task(3, "no run", { run: null }),
      task(4, "an idea", { status: "idea", run: null }),
    ]);
    expect(groups.map((g) => [g.heading, g.tasks.map((t) => t.number)])).toEqual([
      ["In progress", [1]],
      ["Started, nothing running now", [2, 3]],
      ["Ideas", [4]],
    ]);
  });

  it("is yours when its run asks, parked when held, watched otherwise", () => {
    const asking = JSON.stringify({ asked: [{ question: "Which branch?", options: ["a", "b"] }] });
    expect(taskMember("p", task(3, "t", { run: { asking } }))).toMatchObject({ move: "yours", reason: "asks: Which branch?" });
    expect(taskMember("p", task(3, "t", { hold: true }))).toMatchObject({ move: "parked", reason: "held" });
    // A finished one says that it is finished.
    expect(taskMember("p", task(3, "t", { hold: true, status: "done" })).reason).toBe("done · held");
    expect(taskMember("p", task(3, "t", { run: { last_line: "built it" } }))).toMatchObject({ move: "watching", reason: "built it" });
    expect(taskMember("p", task(3, "t")).reason).toBe("Working");
  });
});

describe("work items", () => {
  const m = (over: Partial<Member> & { title: string; project: string | null | undefined }, kind: "session" | "task" = "session"): Member =>
    kind === "session"
      ? ({ kind, id: over.title, move: "watching", reason: "w", cards: 0, stopped: null, ...over } as Member)
      : ({ kind, number: 1, move: "watching", reason: "w", held: false, ...over, project: over.project ?? "p" } as Member);

  it("fold a project's members by their number, keeping projects apart", () => {
    const items = workItems([
      m({ title: "fix #7 in parser", project: "a" }),
      m({ title: "review PR 9", project: "a" }),
      m({ title: "#7 follow-up", project: "a", move: "yours", reason: "1 question", cards: 1 }),
      m({ title: "#7 elsewhere", project: "b" }),
      m({ title: "tidy the docs", project: "a" }),
      m({ title: "tidy the docs", project: "a", number: 2 } as Partial<Member> & { title: string; project: string }, "task"),
    ]);
    expect(items.map((i) => [i.key, i.move, i.members.length])).toEqual([
      ["a|issue:7", "yours", 2],
      ["a|pr:9", "watching", 1],
      ["b|issue:7", "watching", 1],
      ["s:tidy the docs", "watching", 1],
      ["t:a:2", "watching", 1],
    ]);
    // The item reads as the member its move comes from.
    expect(items[0]).toMatchObject({ title: "#7 follow-up", reason: "1 question", cards: 1 });
  });

  it("tell one member where several stand at the same move: a card's, then the newest halt's", () => {
    const halted = (title: string, at: string | undefined, over = {}) => {
      const halt = { how: "halted", tells: title, saidAt: null, at };
      return m({ title, project: "a", move: "parked", reason: `halted — ${title}`, since: at, halt, ...over } as never);
    };
    const old = halted("#7 old", "2026-12-21T09:00:00Z");
    const fresh = halted("#7 fresh", "2026-12-21T11:00:00Z");
    const told = (...of: Member[]) => {
      const [item, ...others] = workItems(of);
      expect(others).toEqual([]);
      const { title, reason, since, halt } = item.lead as Extract<Member, { kind: "session" }>;
      expect(item).toMatchObject({ title, reason, move: item.lead.move });
      expect([item.since ?? null, item.halt]).toEqual([since ?? null, halt]);
      // They stand as they were given: only what the row tells changes.
      expect(item.members).toEqual(of);
      return item.title;
    };
    expect(told(old, fresh)).toBe("#7 fresh");
    expect(told(fresh, old)).toBe("#7 fresh");
    expect(told(halted("#7 untimed", undefined), old, fresh)).toBe("#7 fresh");
    // A move that comes first still tells it, and so does an open card.
    const works = m({ title: "#7 works", project: "a" });
    expect(told(old, works, fresh)).toBe("#7 works");
    const asks = m({ title: "#7 asks", project: "a", move: "yours", reason: "1 question", cards: 1 });
    const his = halted("#7 his", "2026-12-21T11:00:00Z", { move: "yours" });
    expect(told(his, asks)).toBe("#7 asks");
    expect(told(asks, his)).toBe("#7 asks");
    // Without a halt or a card between them, the first one given.
    expect(told(works, m({ title: "#7 works too", project: "a" }))).toBe("#7 works");
  });

  it("merge a number only once the backend has named the project", () => {
    const items = workItems([
      m({ title: "fix #7", project: undefined }),
      m({ title: "#7 tests", project: undefined, id: "b" } as Partial<Member> & { title: string; project: undefined }),
      m({ title: "fix #8", project: null }),
      m({ title: "#8 tests", project: null, id: "d" } as Partial<Member> & { title: string; project: null }),
    ]);
    expect(items.map((i) => i.members.length)).toEqual([1, 1, 1, 1]);
    expect(items.map((i) => i.ref)).toEqual([
      { kind: "issue", n: 7 },
      { kind: "issue", n: 7 },
      { kind: "issue", n: 8 },
      { kind: "issue", n: 8 },
    ]);
  });

  it("put the user's move first, then what is worked, then what is parked", () => {
    const items = workItems([
      m({ title: "x", project: null, move: "parked" }),
      m({ title: "y", project: null, move: "watching" }),
      m({ title: "z", project: null, move: "yours" }),
    ]);
    expect(items.map((i) => i.title)).toEqual(["z", "y", "x"]);
    const none = () => false;
    expect(filterItems(items, { kind: "yours" }, none).map((i) => i.title)).toEqual(["z"]);
    expect(filterItems(items, { kind: "project", project: null }, none)).toHaveLength(3);
    expect(filterItems(items, { kind: "project", project: "a" }, none)).toHaveLength(0);
    // One with a document for the user is found under their move, and keeps its own.
    const found = filterItems(items, { kind: "yours" }, (i) => i.title === "x");
    expect(found.map((i) => [i.title, i.move])).toEqual([["z", "yours"], ["x", "parked"]]);
  });
});
