import { describe, expect, it } from "vitest";
import type { CardNote } from "./bindings";
import { noteWords } from "./cardNotes";

const at = "2026-12-24T10:00:00Z";
const note = (over: Partial<CardNote> = {}): CardNote => ({
  choice_id: "c-1",
  session_id: "s-drv",
  session_title: "alpha driver",
  slug: "driver",
  at,
  pick: "Yes",
  text: "it is the smaller change",
  outdated: false,
  ...over,
});
const words = (over?: Partial<CardNote>) => noteWords(note(over), Date.parse(at) + 60_000);

describe("noteWords", () => {
  it("says whose read it is, the pick as a conditional, and why", () => {
    expect(words().who).toMatch(/^Driver’s read, “alpha driver”, .*:$/);
    expect(words().says).toBe("would pick “Yes” — it is the smaller change");
    expect(words({ pick: null }).says).toBe("it is the smaller change");
    expect(words({ session_title: null }).who).toMatch(/^Driver’s read, [^“]*:$/);
    expect(words().who).not.toContain("changed");
    expect(words({ outdated: true }).who).toMatch(/, before this card changed:$/);
  });
});
