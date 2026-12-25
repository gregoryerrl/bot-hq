import { describe, expect, it } from "vitest";
import { headingOf } from "./docPlace";

const at = (...texts: string[]) => texts.map((text, i) => ({ text, down: i / texts.length }));

describe("the heading a place in a document stands under", () => {
  it("is found as it reads, not as it is written", () => {
    expect(headingOf({ heading: "The `gate` and **[it](x)**", part: 1, parts: 3 }, at("One", "The gate and it"))).toBe(1);
    expect(headingOf({ heading: "snake_case", part: 0, parts: 1 }, at("snake_case"))).toBe(0);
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
