import { render } from "@testing-library/react";
import { createElement } from "react";
import { describe, expect, it } from "vitest";
import { Markdown } from "../components/Markdown";
import type { MarkRange } from "./markRanges";

/** Every place of each of `words` in `source`, as the index gives them. */
const rangesOf = (source: string, ...words: string[]): MarkRange[] =>
  words
    .flatMap((w) => [...source.matchAll(new RegExp(w.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "g"))].map((m) => ({ from: m.index, to: m.index + w.length })))
    .sort((a, b) => a.from - b.from);

/** `source` drawn with `marks`. */
const draw = (source: string, marks: MarkRange[] | undefined) => render(createElement(Markdown, { marks, children: source })).container;

/** What is drawn as marked, by the number of its range. */
const drawn = (source: string, marks: MarkRange[]) =>
  [...draw(source, marks).querySelectorAll("mark")].map((m) => `${m.dataset["mark"]}:${m.textContent}`);

describe("ranges marked in drawn Markdown", () => {
  it("marks a word in prose, a heading, a list, a table, a link and a quote", () => {
    const source = "# The gate\n\nA gate, **a gate** and\nthe gate.\n\n- gate one\n\n| a | b |\n|---|---|\n| gate | x |\n\n> quoted\n> gate\n\n[gate](https://example.com/x)";
    const marks = rangesOf(source, "gate");
    expect(drawn(source, marks)).toEqual(marks.map((_, i) => `${i}:gate`));
  });

  it("marks inline code and a fenced block, also one inside a list or a quote", () => {
    const source = "run `cargo test` now\n\n```sh\nsh cargo test\n  cargo test --lib\n```\n\n- a\n\n  ```\n  cargo\n  ```\n\n> ```\n> let x;\n> cargo\n> ```\n";
    const marks = rangesOf(source, "cargo");
    expect(drawn(source, marks)).toEqual(marks.map((_, i) => `${i}:cargo`));
    // The fence's own line is not drawn, and does not draw the match away.
    expect(drawn("```sh\nsh x\n```", [{ from: 6, to: 8 }])).toEqual(["0:sh"]);
  });

  it("finds its place behind an escape and an entity", () => {
    const source = "a \\*star\\* &amp; the word, &lt;b&gt; and word";
    expect(drawn(source, rangesOf(source, "star", "word"))).toEqual(["0:star", "1:word", "2:word"]);
  });

  it("draws one range over a bold word in pieces of one number", () => {
    const source = "say **hold** on";
    expect(drawn(source, [{ from: 0, to: source.length }])).toEqual(["0:say ", "0:hold", "0: on"]);
  });

  it("counts as the window counts, past an emoji", () => {
    const source = "🦓🦓 zebra";
    expect(drawn(source, rangesOf(source, "zebra"))).toEqual(["0:zebra"]);
  });

  it("marks nothing for what stands only in a link's address", () => {
    const source = "[docs](https://example.com/zebra)";
    expect(drawn(source, rangesOf(source, "zebra"))).toEqual([]);
  });

  it("leaves everything as it is without ranges", () => {
    const source = "# T\n\nsome `code` and\n\n```js\na\nb\n```\n\n- x\n- y\n\n| a |\n|---|\n| b |\n";
    const plain = render(createElement(Markdown, null, source)).container.innerHTML;
    expect(draw(source, []).innerHTML).toBe(plain);
    expect(draw(source, undefined).innerHTML).toBe(plain);
    // And with one, the rest of it is what it was.
    const marked = draw(source, rangesOf(source, "some")).innerHTML;
    expect(marked.replace(/<\/?mark[^>]*>/g, "")).toBe(plain);
  });
});
