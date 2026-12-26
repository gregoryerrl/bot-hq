import { describe, expect, it } from "vitest";
import { headingOf } from "./docPlace";

const at = (...texts: string[]) => texts.map((text, i) => ({ text, down: i / texts.length }));

describe("the heading a place in a document stands under", () => {
  it("is found as it reads, not as it is written", () => {
    expect(headingOf({ heading: "The `gate` and **[it](x)**", part: 1, parts: 3 }, at("One", "The gate and it"))).toBe(1);
    expect(headingOf({ heading: "snake_case", part: 0, parts: 1 }, at("snake_case"))).toBe(0);
  });

  it("is found by its beginning when it was too long to be kept whole", () => {
    // As `bounded_heading` keeps it: 200 characters, a pair of units counted as one.
    const kept = (heading: string) => ({ heading: `${[...heading].slice(0, 200).join("")}…`, part: 1, parts: 3 });
    const long = `The 🔔 ${"word ".repeat(60)}end`;
    expect(headingOf(kept(long), at("The 🔔 word", long))).toBe(1);
    // The cut fell inside a link: in its words, behind them, in its address.
    for (const before of [195, 188, 180]) {
      const start = "a".repeat(before);
      expect(headingOf(kept(`${start} [the docs](https://example.com/some/where)`), at("b", `${start} the docs`))).toBe(1);
    }
    // Nothing is left to compare.
    expect(headingOf(kept(`[${"a".repeat(300)}](x)`), at("b", "a".repeat(300)))).toBeNull();
    // One that is not cut ends where it ends.
    expect(headingOf({ heading: "More…", part: 0, parts: 1 }, at("More… of it"))).toBeNull();
  });

  it("is the nearest of several that read the same", () => {
    const headings = at("Fixed", "a", "Fixed", "b", "Fixed");
    expect([0, 4, 9].map((part) => headingOf({ heading: "Fixed", part, parts: 10 }, headings))).toEqual([0, 2, 4]);
  });

  it("is none where the document has it no more, or never had one", () => {
    expect(headingOf({ heading: "Gone", part: 0, parts: 1 }, at("Here"))).toBeNull();
    expect(headingOf({ heading: null, part: 0, parts: 1 }, at("Here"))).toBeNull();
  });
});
