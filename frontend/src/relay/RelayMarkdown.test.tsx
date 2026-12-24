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
});
