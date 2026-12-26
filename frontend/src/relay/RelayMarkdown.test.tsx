import { describe, expect, it } from "vitest";
import { newestPart } from "./RelayMarkdown";

describe("newestPart", () => {
  it("leaves a short document whole", () => {
    expect(newestPart("a\n\nb", 10)).toEqual({ text: "a\n\nb", cut: false });
  });

  it("starts a long one at a whole paragraph, else a whole line, else where it must", () => {
    expect(newestPart("old entry\n\ncut here\n\nnew entry", 15)).toEqual({ text: "new entry", cut: true });
    expect(newestPart("old\ncut line\nnew line", 12)).toEqual({ text: "new line", cut: true });
    expect(newestPart("abcdefgh", 3)).toEqual({ text: "fgh", cut: true });
  });

  it("opens a code block again when the cut falls inside it", () => {
    const body = "```sh\nfirst\n\nsecond\n```\nafter";
    expect(newestPart(body, 20).text).toBe("```\nsecond\n```\nafter");
    // Past the block's end nothing is opened.
    expect(newestPart(body, 8).text).toBe("after");
  });

  it("opens it again with its own fence, so that its end still closes it", () => {
    expect(newestPart("~~~sh\nfirst\n\nsecond\n~~~\nafter", 20).text).toBe("~~~\nsecond\n~~~\nafter");
    // A longer fence holds a shorter one, and one of tildes holds backticks.
    expect(newestPart("````md\n```\nin it\n\nsecond\n````\nafter", 21).text).toBe("````\nsecond\n````\nafter");
    expect(newestPart("~~~\n```\nin it\n~~~\n\nafter all", 10).text).toBe("after all");
    // Backticks around words on one line open nothing.
    expect(newestPart("```not a block```\n\nthe last words", 16).text).toBe("the last words");
  });
});
