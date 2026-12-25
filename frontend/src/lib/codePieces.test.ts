import { describe, expect, it } from "vitest";
import { codePieces, holds } from "./codePieces";

/** `[ ]` around a piece that is held together, `¦` where the line may go on. */
const drawn = (text: string) =>
  codePieces(text)
    .map((p) => (p.held ? `[${p.text}]` : p.text) + (p.joint ? "¦" : ""))
    .join("");

describe("codePieces", () => {
  it.each([
    ["an option", "gh pr view --repo a", "gh pr view [--repo] a"],
    ["an operator", '[ "$x" != "$y" ] && a || b', '[ "$x" [!=] "$y" ] && a [||] b'],
    ["an arrow", "a -> b => c", "a [->] b => c"],
    ["a path goes on after a slash, not after its first", "/tmp/out.json", "[/tmp/]¦out.json"],
    ["an option's path is not parted from its slash", "--out=/tmp/a", "[--out=]¦[/tmp/]¦a"],
    ["a path in quotes, at home or from here", '"/a/b" ~/c ./d ../e', '["/a/]¦b" [~/c] [./d] [../e]'],
    ["an address", "https://example.com/a", "[https://]¦example.com/¦a"],
    ["a name with a hyphen stays whole", "src/left-lines.rs", "src/¦[left-lines.rs]"],
    ["a joint is not taken between two marks", "a&&b", "a&&¦b"],
    ["an assignment", "KEY=value,other", "KEY=¦value,¦other"],
    ["plain words need nothing", "cargo test", "cargo test"],
    ["a mark at a word's end is no break inside it", "ready? go", "ready? go"],
  ])("%s", (_what, text, want) => expect(drawn(text)).toBe(want));

  it("keeps every character, whatever stands in the text", () => {
    const texts = [
      "",
      " ",
      "a\n\n  b\t--c\r\n",
      "0123456789abcdef".repeat(13),
      'for f in *.ts; do sed -i "s/a-b/c|d/g" "$f"; done\n# é—“x” 日本語 👩‍👩‍👧\u00a0y',
      "https://example.com/a-b/c?d=e&f=g#h",
      "&&||!!--//::,,",
    ];
    for (const text of texts) {
      expect(codePieces(text).map((p) => p.text).join("")).toBe(text);
      expect(holds(text).map((p) => p.text).join("")).toBe(text);
    }
  });

  it("does not go back over a long run of marks", () => {
    const began = performance.now();
    codePieces("=".repeat(20_000));
    // It took a second and more when each mark looked for the run's end again.
    expect(performance.now() - began).toBeLessThan(400);
  });
});

describe("holds", () => {
  it.each([
    ["an option", "--repo", "[--r]epo"],
    ["an operator", "!=", "[!=]"],
    ["a name with hyphens", "left-lines-2.rs", "left[-l]ines[-2].rs"],
    ["an attribute", "#[test]", "[#[]test]"],
    ["a filter", ".[0]", "[.[]0]"],
    ["two calls", "a)(b", "a[)(]b"],
    ["a mark at the end holds nothing", "a-b?", "a[-b]?"],
    ["a character of two halves stays whole", "a-👩b", "a[-👩]b"],
    ["an accent stays with its letter", "a-e\u0301t --e\u0301", "a-e\u0301t --e\u0301"],
    ["a flag stays one", "a-\u{1F1F5}\u{1F1ED} -b", "a-\u{1F1F5}\u{1F1ED} [-b]"],
  ])("%s", (_what, text, want) =>
    expect(
      holds(text)
        .map((p) => (p.hold ? `[${p.text}]` : p.text))
        .join(""),
    ).toBe(want),
  );

  // What is held cannot wrap at all, nor where two such parts touch: a long one
  // would leave its box.
  it.each([
    ["-", 3],
    ["|", 3],
    ["/", 3],
    ["!", 3],
    ["?", 3],
    ["}", 3],
    ["|-----", 3],
    ["-a", 8],
    ["--a", 12],
  ])("holds little of a long run of %s", (of, most) => {
    const run = of.repeat(200);
    for (const text of [run, `${run}a`, `a${run} b`]) {
      let [longest, here] = [0, 0];
      for (const p of codePieces(text).flatMap((piece) => holds(piece.text))) {
        here = p.hold ? here + p.text.length : 0;
        longest = Math.max(longest, here);
      }
      expect(longest).toBe(most);
    }
  });
});
