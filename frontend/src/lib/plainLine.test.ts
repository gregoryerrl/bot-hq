import { describe, expect, it } from "vitest";
import { docPreview, plainLine } from "./plainLine";

describe("plainLine", () => {
  it("takes Markdown's marks off and leaves the words", () => {
    for (const [written, read] of [
      ["## The plan", "The plan"],
      ["- [ ] run `cargo test`", "run cargo test"],
      ["> **Done:** the parser, see [the notes](https://example.com/a)", "Done: the parser, see the notes"],
      ["an *important* word", "an important word"],
      ["**Built and", "Built and"],
      ["a * b * c and snake_case_name", "a * b * c and snake_case_name"],
      ["1. first step", "1. first step"],
    ])
      expect(plainLine(written)).toBe(read);
  });

  it("goes to the first line that says something", () => {
    expect(plainLine("\n```sh\nnpm test\n```")).toBe("npm test");
    expect(plainLine("---\n\n# \nThe body")).toBe("The body");
    expect(plainLine("\n \n")).toBe("");
  });
});

describe("docPreview", () => {
  it("ends a line the backend cut at a whole word", () => {
    const long = `**Run** ${"word ".repeat(60)}`.slice(0, 198);
    expect(long.endsWith("word")).toBe(false);
    expect(docPreview(long)).toMatch(/^Run (word )+word…$/);
    expect(docPreview("run this")).toBe("run this");
    expect(docPreview("```sh")).toBe("");
  });
});
