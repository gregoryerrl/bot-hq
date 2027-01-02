import { describe, expect, it } from "vitest";
import type { Card } from "./cards";
import { workItems, type Member, type Move } from "./model";
import { keptPlaces, places, stillOwned } from "./places";
import type { Registered } from "./projectContract";

const now = Date.parse("2027-01-02T10:00:00Z");
const projects: Registered[] = [
  { name: "alpha", label: "Alpha", driverId: "d-a", worked: true },
  { name: "beta", label: "Beta", driverId: "d-b", worked: false },
  { name: "gamma", label: "Gamma", driverId: null, worked: false },
];
const worker = (id: string, project: string | null | undefined, move: Move = "watching", cards = 0): Member => ({
  kind: "session", id, title: id, project, move, reason: "", cards, stopped: null, openedAt: "2027-01-01T10:00:00Z",
});
const card = (choice_id: string, session_id: string) => ({ choice_id, session_id }) as Card;
const doc = (id: number, session_id: string) => ({ id, session_id, slug: "plan" }) as never;

const read = (members: Member[], over: object = {}) =>
  places({
    projects,
    sessions: [{ id: "d-a", title: "Alpha Driver" }, { id: "d-b", title: "Beta Driver" }],
    controllers: [{ session_id: "d-a", slugs: ["driver"], last: [] }],
    items: workItems(members),
    halts: [], needs: {}, cards: [], docs: [], paused: () => false, turn: () => ({}), now,
    ...over,
  });
const idsOf = (p: { items: { members: Member[] }[] }) => p.items.flatMap((i) => i.members.map((m) => m.id));

describe("the places of projects", () => {
  it("has one for every registration, with no turn, no worker or no Driver too", () => {
    const { list, rest, unread } = read([]);
    expect(list.map((p) => [p.label, p.driver?.sessionId ?? null, p.worked])).toEqual([["Alpha", "d-a", true], ["Beta", "d-b", false], ["Gamma", null, false]]);
    expect([rest, unread]).toEqual([null, []]);
  });

  it("owns a session by its project, whoever directs it, and each choice once", () => {
    const members = [worker("s-1", "alpha", "yours", 1), worker("s-2", "beta"), worker("s-3", null, "yours", 1), worker("s-4", "not registered")];
    const cards = [card("c-1", "s-1"), card("c-2", "s-3"), card("c-3", "d-a")];
    // A Driver that instructed another project's session owns none of it: no
    // input here says who instructed whom.
    const { list, rest } = read(members, { cards });
    expect(list.map((p) => idsOf(p.at))).toEqual([["s-1"], ["s-2"], []]);
    expect(idsOf(rest!)).toEqual(["s-3", "s-4"]);
    const counted = [...list.map((p) => p.at), rest!].flatMap((p) => p.yours.cards.map((c) => c.choice_id));
    expect(counted.sort()).toEqual(["c-1", "c-2", "c-3"]);
  });

  it("gives each session's document to its own project, also two of one name", () => {
    const { list } = read([worker("s-1", "alpha"), worker("s-2", "beta")], { docs: [doc(1, "s-1"), doc(2, "s-2"), doc(3, "d-b")] });
    expect(list.map((p) => p.at.yours.docs.map((d) => d.id))).toEqual([[1], [2, 3], []]);
  });

  it("keeps what is not read apart from what belongs to no project", () => {
    const { list, rest, unread } = read([worker("s-1", undefined, "yours", 1)], { cards: [card("c-1", "s-1")] });
    expect(list.flatMap((p) => p.at.yours.cards)).toEqual([]);
    expect(rest).toBeNull();
    expect(unread.map((m) => m.id)).toEqual(["s-1"]);
  });

  it("follows the registry while the reads are under way: a new project, a new Driver, one that is gone", () => {
    const { list: kept } = read([worker("s-1", "alpha")]);
    const now = [{ ...projects[0], driverId: "d-a2", worked: false }, projects[1], { name: "delta", label: "Delta", driverId: "d-d", worked: false }];
    const { list: bare } = read([], { projects: now, sessions: [], controllers: [] });
    const list = keptPlaces(kept, bare, () => "alpha");
    expect(list.map((p) => [p.project, p.driverId, p.driver?.sessionId ?? null])).toEqual([
      ["alpha", "d-a2", null],
      ["beta", "d-b", "d-b"],
      ["delta", "d-d", null],
    ]);
    expect(idsOf(list[0].at)).toEqual(["s-1"]);
    // One that has moved since stands there no more, and neither does what is unread.
    for (const owner of ["beta", null, undefined]) expect(idsOf(keptPlaces(kept, bare, () => owner)[0].at)).toEqual([]);
  });

  it("drops what a moved session asked for from the kept counts, and nothing else", () => {
    const [alpha] = read([worker("s-1", "alpha", "yours", 1), worker("s-2", "alpha", "yours")], { cards: [card("c-1", "s-1"), card("c-2", "d-a")] }).list;
    const at = stillOwned(alpha.at, (id) => (id === "s-1" ? "beta" : "alpha"));
    expect([idsOf(at), at.yours.cards.map((c) => c.choice_id), at.counts.yours]).toEqual([["s-2"], ["c-2"], 2]);
    expect(stillOwned(alpha.at, () => "alpha")).toBe(alpha.at);
  });
});
