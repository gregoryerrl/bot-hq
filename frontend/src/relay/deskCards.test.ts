import { describe, expect, it } from "vitest";
import type { CriticalRow } from "./critical";
import { deskCards, heldOrder, orderOf, standsUnder, waitsOver, type DeskOrder } from "./deskCards";
import { workItems, type Member, type Move } from "./model";
import { places } from "./places";

const now = Date.parse("2027-01-02T10:00:00Z");
const projects = ["beta", "alpha", "gamma", "delta"].map((name) => ({ name, label: name, driverId: `d-${name}`, worked: true }));
const worker = (id: string, project: string | null | undefined, move: Move = "watching", cards = 0): Member => ({
  kind: "session", id, title: id, project, move, reason: "", cards, stopped: null, openedAt: "2027-01-01T10:00:00Z",
});
const task = (id: number, project: string, move: Move): Member => ({ kind: "task", id, number: id, title: `task ${id}`, project, move, reason: "", held: false });
const card = (choice_id: string, session_id: string, over = {}) => ({ choice_id, session_id, ...over }) as never;
const doc = (id: number, session_id: string) => ({ id, session_id, slug: "plan" }) as never;
const placed = (members: Member[], over: object = {}) =>
  places({
    projects,
    sessions: projects.map((p) => ({ id: p.driverId, title: p.name })),
    controllers: [],
    items: workItems(members),
    halts: [], needs: {}, cards: [], docs: [], paused: () => false, turn: () => ({}), now,
    ...over,
  });
const ownerOf = (members: Member[]) => (id: string) => {
  const m = members.find((x) => x.id === id);
  return m ? (m.project ?? null) : id.replace("d-", "");
};
const draw = (members: Member[], over: object = {}, critical: Partial<CriticalRow>[] = [], working: string[] = [], unread: string[] = []) => {
  const at = placed(members, over);
  return deskCards({
    ...at,
    critical: critical as CriticalRow[],
    owner: ownerOf(members),
    working: (id) => working.includes(id),
    unsure: (project) => unread.includes(project ?? ""),
    stateOf: (p) => ({ words: "At rest", tone: working.includes(p.driverId ?? "") ? "works" : "plain" }),
  });
};
const urgent = (id: string, counted = true) => ({ key: id, title: id, what: "x", counted, step: null, of: [id] });

describe("the cards of the Desk", () => {
  it("stands each under its highest need, by name within it", () => {
    const members = [worker("s-1", "beta", "yours"), worker("s-2", "delta", "yours"), worker("s-3", "gamma")];
    const cards = draw(members, {}, [urgent("s-1"), urgent("s-3", false)], ["s-3"]);
    expect(orderOf(cards)).toEqual([["critical", ["beta"]], ["waiting", ["delta"]], ["working", ["gamma"]], ["unknown", []], ["quiet", ["alpha"]]]);
    expect(orderOf(draw([]))[4]).toEqual(["quiet", ["alpha", "beta", "delta", "gamma"]]);
    expect(orderOf(draw([], {}, [], ["d-beta"]))[2]).toEqual(["working", ["beta"]]);
  });

  it("calls a project quiet only where everything of it was read, and what is known to wait as it is", () => {
    const cards = draw([worker("s-1", "beta", "yours")], {}, [], [], ["alpha", "beta"]);
    expect(orderOf(cards)).toEqual([["critical", []], ["waiting", ["beta"]], ["working", []], ["unknown", ["alpha"]], ["quiet", ["delta", "gamma"]]]);
  });

  it("names a critical row of several sessions in each of their projects", () => {
    const members = [worker("s-1", "beta"), worker("s-2", "delta")];
    const cards = draw(members, {}, [{ ...urgent("network"), of: ["s-1", "s-2"] }]);
    expect(cards.filter((c) => c.critical.length > 0).map((c) => c.id)).toEqual(["beta", "delta"]);
  });

  it("leads to the one that waits, or to the list of several", () => {
    const alpha = (members: Member[], over: object = {}) => draw(members, over).find((c) => c.id === "alpha")!.links.map((l) => [l.words, l.to]);
    const one = [worker("s-1", "alpha", "yours"), task(3, "alpha", "yours")];
    expect(alpha(one, { cards: [card("c-1", "d-alpha")], docs: [doc(9, "s-1")] })).toEqual([
      ["1 card", "/relay/projects/alpha/queue?card=c-1"],
      ["1 reply", "/relay/sessions/s-1"],
      ["1 task asks", "/relay/tasks/alpha/3"],
      ["1 document", "/relay/projects/alpha/documents?doc=9"],
    ]);
    const two = [...one, worker("s-2", "alpha", "yours"), task(4, "alpha", "yours")];
    expect(alpha(two, { cards: [card("c-1", "s-1"), card("c-2", "s-1")], docs: [doc(9, "s-1"), doc(8, "s-1")] })).toEqual([
      ["2 cards", "/relay/projects/alpha/queue"],
      ["2 replies", "/relay/projects/alpha/standing"],
      ["2 tasks ask", "/relay/projects/alpha/standing"],
      ["2 documents", "/relay/projects/alpha/documents?show=foryou"],
    ]);
    const halted = { "d-alpha": { approvals: 0, questions: 0, halt: { atRest: false, driver: null } } };
    expect(alpha([], { needs: halted })).toEqual([["1 reply", "/relay/projects/alpha"]]);
  });

  it("says how many of its cards are urgent and only the user's, as a part of them", () => {
    const over = { cards: [card("c-1", "s-1", { urgent_reason: "now" }), card("c-2", "s-1", { user_only_reason: "money" }), card("c-3", "s-1", { user_only_reason: "money" })] };
    const [beta] = draw([worker("s-1", "beta", "yours", 3)], over);
    expect(beta.links).toEqual([{ kind: "cards", words: "3 cards", urgent: "1 urgent", only: "2 only you", to: "/relay/projects/beta/queue" }]);
  });

  it("counts a choice once over all projects, one with no project or an unread one too", () => {
    const members = [worker("s-1", "alpha", "yours", 1), worker("s-2", null, "yours", 1), worker("s-3", undefined, "yours", 1), worker("s-4", undefined, "yours")];
    const open = { cards: [card("c-1", "s-1"), card("c-2", "s-2"), card("c-3", "s-3")], docs: [doc(1, "s-2"), doc(2, "s-3")] };
    const at = placed(members, open);
    expect(waitsOver(at, open)).toEqual({ cards: 3, replies: 1, asks: 0, documents: 2 });
    const drawn = draw(members, open);
    expect(drawn.find((c) => c.project === null)).toMatchObject({ label: "No project", state: null, waits: { cards: 1, documents: 1 } });
    expect(drawn.reduce((n, c) => n + c.waits.cards, 0)).toBe(2);
  });

  it("is kept to what is asked for and to a name", () => {
    const cards = draw([worker("s-1", "beta", "yours")]);
    const under = (...of: [Parameters<typeof standsUnder>[1], string]) => cards.filter((c) => standsUnder(c, ...of)).map((c) => c.id);
    expect(under("replies", "")).toEqual(["beta"]);
    expect(under("waiting", "")).toEqual(["beta"]);
    expect(under("cards", "")).toEqual([]);
    expect(under("sessions", " AL")).toEqual(["alpha"]);
  });
});

describe("an order that is held", () => {
  const order = (critical: string[], quiet: string[]): DeskOrder => [["critical", critical], ["quiet", quiet]];
  it("moves nothing, puts a new one last, and lets go of one that is gone", () => {
    const held = heldOrder(order(["a"], ["b", "c", "d"]), order(["c", "new"], ["a", "aa", "b"]), (id) => id !== "d");
    expect(held).toEqual(order(["a", "new"], ["b", "c", "aa"]));
  });
});
