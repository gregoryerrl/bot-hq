import { describe, expect, it } from "vitest";
import { needsYouBySession, type NeedsYou } from "./attention";
import type { HaltDriver } from "./bindings";
import {
  cardsWords,
  docsCount,
  docsWords,
  haltStanding,
  haltWords,
  hostedTile,
  standingWords,
  usersMove,
  waitingCount,
  waitingOf,
  waitingWords,
  wakingWords,
} from "./standing";

const NOW = Date.parse("2026-12-21T12:00:00Z");
const DRIVER: HaltDriver = { session_id: "d", held: false, cannot_be_woken: null };
const halt = (over: Partial<Parameters<typeof needsYouBySession>[1][number]> = {}) => ({
  session_id: "a",
  declared_by: "hands",
  reason: "r",
  wake_at: null,
  at_rest: false,
  driver: null as HaltDriver | null,
  ...over,
});
/** One session's needs from the two reads, as every surface gets them. */
const needs = (h: ReturnType<typeof halt> | null, questions = 0): NeedsYou | undefined =>
  needsYouBySession(
    Array.from({ length: questions }, () => ({ session_id: "a", kind: "choice", options: ["x", "y"] })),
    h ? [h] : [],
    NOW,
  )["a"];

describe("whose move a session is", () => {
  const cases: [string, NeedsYou | undefined, boolean, ReturnType<typeof haltStanding>, string | null, boolean][] = [
    ["nothing recorded", needs(null), false, "none", null, false],
    ["a plain halt", needs(halt()), false, "yours", "halted — your move", true],
    ["a halt under a Driver", needs(halt({ driver: DRIVER })), false, "driver", "halted · its Driver's move", false],
    ["a hold", needs(halt({ driver: { ...DRIVER, held: true } })), false, "held", "held at rest by its Driver", false],
    [
      "a hold whose Driver cannot be woken",
      needs(halt({ driver: { ...DRIVER, held: true, cannot_be_woken: "paused" } })),
      false,
      "yours",
      "held at rest — its Driver cannot be woken: paused",
      true,
    ],
    ["a ring that stopped by itself under a Driver", needs(halt({ at_rest: true, driver: DRIVER })), false, "driver", "at rest · its Driver's move", false],
    ["a Driver whose ring stopped by itself",needs(halt({ at_rest: true })), true, "resting", "at rest", false],
    ["the same stop in a session no Driver directs", needs(halt({ at_rest: true })), false, "yours", "at rest — your move", true],
    [
      "the same under a Driver that cannot be woken",
      needs(halt({ at_rest: true, driver: { ...DRIVER, cannot_be_woken: "paused" } })),
      false,
      "yours",
      "at rest — its Driver cannot be woken: paused",
      true,
    ],
    ["a Driver's declared halt", needs(halt()), true, "yours", "halted — your move", true],
    [
      "a wake time that has passed",
      needs(halt({ wake_at: "2026-12-21T11:30:00Z" })),
      false,
      "yours",
      "halted — your move (its wake time has passed)",
      true,
    ],
  ];
  it.each(cases)("reads %s", (_, n, isDriver, standing, words, yours) => {
    expect(haltStanding(n, isDriver)).toBe(standing);
    expect(haltWords(n, isDriver, NOW)).toBe(words);
    expect(usersMove(n, isDriver)).toBe(yours);
  });

  it("leaves a temporary halt ahead of its wake to the clock", () => {
    const n = needs(halt({ wake_at: "2026-12-21T12:30:00Z" }));
    expect(haltStanding(n, false)).toBe("waking");
    expect(haltWords(n, false, NOW)).toMatch(/^halted, wakes by itself at \d\d:\d\d$/);
    // Beside a card too, and on another day with the day.
    expect(standingWords(needs(halt({ wake_at: "2026-12-21T12:30:00Z" }), 1), false, NOW)).toMatch(/^1 question · halted, wakes by itself at /);
    const at = (day: number) => new Date(2026, 11, day, 14, 5).toISOString();
    const noon = new Date(2026, 11, 21, 12, 0).getTime();
    expect([21, 22, 23].map((day) => wakingWords(at(day), noon))).toEqual([
      "halted, wakes by itself at 14:05",
      "halted, wakes by itself tomorrow at 14:05",
      "halted, wakes by itself Dec 23 at 14:05",
    ]);
    // Without a runtime, or under a Pause, bot-hq does not wake it: no promise.
    expect([21, 22].map((day) => wakingWords(at(day), noon, true))).toEqual([
      "halted, its wake set for 14:05",
      "halted, its wake set for tomorrow at 14:05",
    ]);
    expect(haltWords({ ...n!, wakeWaits: true }, false, NOW)).toMatch(/^halted, its wake set for \d\d:\d\d$/);
    expect(usersMove(n, false)).toBe(false);
  });

  it("is the user's for a card wherever it is, and only names a halt beside it that is not theirs", () => {
    const driven = needs(halt({ driver: DRIVER }), 1);
    expect(usersMove(driven, false)).toBe(true);
    expect(standingWords(driven, false, NOW)).toBe("1 question · halted");
    expect(standingWords(needs(halt({ driver: { ...DRIVER, held: true } }), 2), false, NOW)).toBe("2 questions · held at rest");
    expect(standingWords(needs(halt({ at_rest: true, driver: DRIVER }), 1), false, NOW)).toBe("1 question · at rest");
    expect(standingWords(needs(halt({ at_rest: true }), 1), true, NOW)).toBe("1 question · at rest");
    expect(standingWords(needs(halt(), 1), false, NOW)).toBe("1 question · halted — your move");
    expect(standingWords(undefined, false, NOW)).toBe("");
  });
});

describe("the hosted tile's needs", () => {
  it("lose a halt that is not the user's, said apart, and keep everything else as it is", () => {
    const driven = needs(halt({ driver: DRIVER }));
    expect(hostedTile(driven, false, "awaiting_user", NOW)).toEqual({ needs: { ...driven, halt: null }, quiet: "halted · its Driver's move" });
    expect(hostedTile(needs(halt({ at_rest: true })), true, undefined, NOW).quiet).toBe("at rest");
    // A card beside it is what the tile says.
    expect(hostedTile(needs(halt({ driver: DRIVER }), 1), false, "paused", NOW)).toMatchObject({ needs: { questions: 1, halt: null }, quiet: null });
    const mine = needs(halt());
    expect(hostedTile(mine, false, "awaiting_user", NOW)).toEqual({ needs: mine, quiet: null });
    expect(hostedTile(undefined, false, undefined, NOW)).toEqual({ needs: undefined, quiet: null });
  });

  it("say a turn at work and a Pause while nothing waits on the user", () => {
    expect(hostedTile(undefined, false, "busy", NOW).quiet).toBe("working");
    expect(hostedTile(undefined, false, "idle", NOW).quiet).toBeNull();
    expect(hostedTile(undefined, false, "paused", NOW).quiet).toBe("paused");
    expect(hostedTile(needs(halt({ driver: DRIVER })), false, "paused", NOW).quiet).toBe("paused");
    expect(hostedTile(needs(halt()), false, "paused", NOW).quiet).toBeNull();
  });
});

describe("the count of what waits", () => {
  it("counts cards, halts that are the user's and have no card, and tasks that ask", () => {
    const bySession = needsYouBySession(
      [{ session_id: "a", kind: "choice", options: ["x", "y"] }],
      [
        halt(), // has the card: counted once, as the card
        halt({ session_id: "b" }),
        halt({ session_id: "c", driver: DRIVER }),
        halt({ session_id: "d", at_rest: true }),
        halt({ session_id: "e", wake_at: "2026-12-21T12:30:00Z" }),
      ],
      NOW,
    );
    const w = waitingOf(bySession, new Set(["d"]), 1, 2, 9);
    expect(w).toEqual({ cards: 1, halted: 1, asking: 2, docs: 9 });
    expect(waitingWords(w)).toBe("1 card to answer · 1 halted · 2 tasks ask · 9 documents for you");
    expect(waitingCount(w)).toBe(13);
  });

  it("says each count's own noun, and that nothing waits", () => {
    expect(cardsWords(1)).toBe("1 card to answer");
    expect(cardsWords(3)).toBe("3 cards to answer");
    expect(waitingWords({ cards: 0, halted: 10, asking: 1, docs: 0 })).toBe("10 halted · 1 task asks");
    expect(waitingWords({ cards: 0, halted: 0, asking: 0, docs: 0 })).toBe("Nothing waits on you");
    expect([docsWords(1), docsWords(9)]).toEqual(["1 document for you", "9 documents for you"]);
  });

  it("never says that nothing waits while the documents are not read", () => {
    const none = { cards: 0, halted: 0, asking: 0 };
    expect(docsCount(undefined, false)).toBe("reading");
    // The number of an earlier answer is not today's.
    expect(docsCount(4, true)).toBe("failed");
    expect(waitingWords({ ...none, docs: "reading" })).toBe("No session or task waits on you · reading the documents for you…");
    // Of one place alone: another may have something.
    expect(waitingWords({ ...none, docs: 0 }, true)).toBe("Nothing here.");
    expect(waitingWords({ ...none, docs: "failed" }, true)).toBe("No session or task here · the documents for you could not be read");
    expect(waitingWords({ ...none, cards: 1, docs: "failed" })).toBe("1 card to answer · the documents for you could not be read");
    expect(waitingCount({ ...none, cards: 1, docs: "failed" })).toBe(1);
  });
});
