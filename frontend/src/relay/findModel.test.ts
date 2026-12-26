import { describe, expect, it } from "vitest";
import type { FindPlace, FindSource } from "../lib/bindings";
import { cardWords, countWords, dayStart, kindWord, NO_FILTERS, pieces, stateWords, toQuestion, whoWords } from "./findModel";

const card = (over: object) =>
  ({ kind: "card", status: "answered", picked: "yes", decided_by: "the user", decided_by_unknown: null, ...over }) as Extract<FindPlace, { kind: "card" }>;

describe("what is asked", () => {
  it("leaves open what no filter names", () => {
    expect(toQuestion("a", NO_FILTERS, "best")).toEqual({
      typed: "a", kinds: [], who: [], project: null, open: null, session_id: null, from: null, before: null, order: "best",
    });
  });

  it("takes whole days on this clock, the last one included", () => {
    const q = toQuestion("a", { ...NO_FILTERS, from: "2026-12-31", until: "2026-12-31" }, "best");
    expect([q.from, q.before]).toEqual([new Date(2026, 11, 31).getTime(), new Date(2027, 0, 1).getTime()]);
    expect([dayStart(""), dayStart("soon")]).toEqual([null, null]);
  });
});

describe("what is said", () => {
  it("cuts a text at its matches", () => {
    expect(pieces({ text: "a zebra", marks: [{ from: 2, to: 7 }] })).toEqual([{ text: "a " }, { text: "zebra", mark: 0 }]);
    expect(pieces({ text: "ab c", marks: [{ from: 0, to: 1 }, { from: 1, to: 2 }] })).toEqual([{ text: "a", mark: 0 }, { text: "b", mark: 1 }, { text: " c" }]);
    expect(pieces({ text: "", marks: [] })).toEqual([]);
  });

  it("counts only what is known", () => {
    expect(countWords({ total: 1, rows: 1, hits: 1, more: false })).toBe("1 hit");
    expect(countWords({ total: 43_210, rows: 1000, hits: 50, more: true })).toBe("The best 1,000 of 43,210");
    expect(countWords({ total: null, rows: 50, hits: 50, more: true })).toBe("The newest 50");
    expect(countWords({ total: null, rows: 7, hits: 7, more: false })).toBe("7 hits");
  });

  it("says what the index lacks, and nothing of a complete one", () => {
    expect(stateWords(undefined)).toBeNull();
    expect(stateWords({ kind: "complete" })).toBeNull();
    expect(stateWords({ kind: "starting" })).toMatch(/not opened the index/);
    expect(stateWords({ kind: "failed", step: "x", code: null })).toMatch(/stands still at "x" and/);
    const [free, needed] = [5 * 2 ** 30 - 1, 5 * 2 ** 30];
    expect(stateWords({ kind: "low_disk", free, needed })).toMatch(/: 5\.3 GB are free, and it goes on at 5\.4 GB\./);
  });

  it("names who said or decided it only where the record tells", () => {
    const source = (place: FindPlace, who: FindSource["who"]) => ({ place, who }) as FindSource;
    expect(whoWords(source({ kind: "message" }, "driver"))).toBe("said by a Driver");
    expect(whoWords(source({ kind: "document", document: 1, slug: "a", part: 0, parts: 1, heading: null }, "agent"))).toBeNull();
    expect(whoWords(source(card({}), "user"))).toBe("decided by you");
    expect(whoWords(source(card({ status: "pending" }), "agent"))).toBeNull();
    expect([kindWord(card({})), kindWord(card({ status: "withdrawn" }))]).toEqual(["Decision", "Card"]);
  });

  it("says how a card stands", () => {
    expect(cardWords(card({}))).toBe("Answered “yes” by the user.");
    expect(cardWords(card({ decided_by: null, decided_by_unknown: "who answered is unknown" }))).toBe("Answered “yes”: who answered is unknown.");
    expect(cardWords(card({ status: "pending" }))).toBe("Not answered yet.");
    expect(cardWords(card({ status: "new_state" }))).toBe("Not answered (new_state).");
  });
});
