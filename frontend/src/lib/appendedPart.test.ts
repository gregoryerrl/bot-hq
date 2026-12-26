import { describe, expect, it } from "vitest";
import { appendedPart } from "./appendedPart";

const sep = (at: string) => `\n\n---\n_appended ${at}_\n\n`;

describe("appendedPart", () => {
  it("finds the part appended to a document last", () => {
    const body = `# Plan\n\n---\n\nFirst.${sep("2026-12-24T08:00:00.000Z")}Second.${sep("2026-12-25T05:29:05.730Z")}Third.`;
    const { from, at } = appendedPart(body)!;
    expect(at).toBe("2026-12-25T05:29:05.730Z");
    expect(body.slice(from)).toBe("---\n_appended 2026-12-25T05:29:05.730Z_\n\nThird.");
  });

  it("finds none in a rule of the writer's own, and leaves a code block whole", () => {
    expect(appendedPart("One.\n\n---\n\nTwo.")).toBeNull();
    expect(appendedPart(`An example:\n\n\`\`\`md\nOne.${sep("2026-12-24T08:00:00Z")}Two.\n\`\`\``)).toBeNull();
    expect(appendedPart(`\`\`\`sh\nls\n\`\`\`${sep("2026-12-24T08:00:00Z")}Two.`)).not.toBeNull();
  });
});
