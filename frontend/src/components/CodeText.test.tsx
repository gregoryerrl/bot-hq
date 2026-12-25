import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { CodeText } from "./CodeText";
import { Markdown } from "./Markdown";

const COMMAND = 'gh pr view --repo a/b && [ "$x" != "$y" ]\n  echo "left-lines"';

describe("CodeText", () => {
  it("shows the text itself, character for character", () => {
    const { container } = render(<CodeText text={COMMAND} />);
    expect(container.textContent).toBe(COMMAND);
  });

  it("keeps a mark and what follows it on one line, and makes no box of a word", () => {
    // Measured in Chrome and WebKit: beside a box a line may go on, so a word as
    // an inline block parted the code of a sentence from the mark around it.
    const { container } = render(<CodeText text={COMMAND} />);
    const held = [...container.querySelectorAll("span")];
    expect(held.map((s) => s.textContent)).toEqual(["--r", "!=", "-l"]);
    for (const s of held) expect(s.className).toBe("whitespace-nowrap");
  });

  it("draws a document's code this way, in a block and in a line", () => {
    const { container } = render(<Markdown>{"Use `--repo`:\n\n```sh\n" + COMMAND + "\n```"}</Markdown>);
    expect(container.querySelector("p code span")).toHaveTextContent("--r");
    expect(container.querySelector("pre code")?.textContent).toBe(`${COMMAND}\n`);
    expect(container.querySelectorAll("pre code span")).toHaveLength(3);
  });
});
