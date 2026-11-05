import { describe, expect, it } from "vitest";
import { buildItems, duration, openQuestions, researchSummary, type ResearchItem, type TranscriptRow } from "./meetingTranscript";

const row = (over: Partial<TranscriptRow>): TranscriptRow => ({
  meeting_no: 1,
  run_id: 1,
  role: "user",
  source: "speech",
  text: "",
  at: "2026-11-04T07:00:00Z",
  ...over,
});

describe("buildItems", () => {
  it("folds a research turn's checks and answer into one card, by turn id, even when rows interleave", () => {
    const items = buildItems([
      row({ role: "user", text: "What is slide 18 about?" }),
      row({ role: "check", source: "tool", text: 'Checking: cl_read {"path":"talk.md"}', turn: "t1" }),
      row({ role: "assistant", text: "I'll check that." }),
      row({ role: "check", source: "tool", text: "Checking: session_doc_read {}", turn: "t1" }),
      row({ role: "check", source: "tool", text: "Checking: web_search {}", turn: "t2" }),
      row({ role: "research", source: "tool", text: "For slide 18, we scale the columns.", turn: "t1", ms: 9400 }),
      row({ role: "assistant", text: "For slide 18, we scale the columns." }),
    ]);
    expect(items.map((i) => i.kind)).toEqual(["divider", "say", "research", "say", "research", "say"]);
    const first = items[2] as ResearchItem;
    expect(first.checks).toEqual(['cl_read {"path":"talk.md"}', "session_doc_read {}"]);
    expect(first.answers).toEqual(["For slide 18, we scale the columns."]);
    expect(researchSummary(first)).toBe("Research · 2 checks · 9 s");
    expect(researchSummary(items[4] as ResearchItem)).toBe("Research · 1 check · no recorded answer");
  });

  it("names the orientation's card Preparation from its first check, and says when a card is running", () => {
    const items = buildItems([row({ role: "check", source: "orientation", text: "Checking: session_overview {}", turn: "o" })]);
    const card = items[1] as ResearchItem;
    expect(card.turn).toBe("o");
    expect(researchSummary(card, true)).toBe("Preparation · 1 check · running");
    expect(researchSummary(card)).toBe("Preparation · 1 check · no recorded answer");
  });

  it("names the orientation's card Preparation", () => {
    const items = buildItems([
      row({ role: "check", source: "tool", text: "Checking: session_overview {}", turn: "o" }),
      row({ role: "briefing", source: "orientation", text: "The project is demo.", turn: "o", ms: 61_000 }),
    ]);
    expect(researchSummary(items[1] as ResearchItem)).toBe("Preparation · 1 check · 1 min 1 s");
  });

  it("pairs nothing for rows saved before turn ids: consecutive checks fold, answers stand alone", () => {
    const items = buildItems([
      row({ role: "check", source: "tool", text: "Checking: a" }),
      row({ role: "check", source: "tool", text: "Checking: b" }),
      row({ role: "research", source: "tool", text: "An answer." }),
      row({ role: "check", source: "tool", text: "Checking: c" }),
    ]);
    expect(items.map((i) => i.kind)).toEqual(["divider", "checks", "research", "checks"]);
    expect(items[1]).toMatchObject({ checks: ["a", "b"] });
    expect((items[2] as ResearchItem).checks).toEqual([]);
  });

  it("marks typed questions, keeps host rows as notices and divides meetings", () => {
    const items = buildItems([
      row({ role: "user", source: "typed", text: "typed one" }),
      row({ role: "system", source: "host", text: "Voice error: x" }),
      row({ role: "system", source: "stop", text: "You stopped the voice." }),
      row({ meeting_no: 2, run_id: 2, role: "check", source: "tool", text: "Checking: x", turn: "t1" }),
      row({ meeting_no: 1, role: "check", source: "tool", text: "Checking: y", turn: "t1" }),
    ]);
    expect(items[1]).toMatchObject({ kind: "say", who: "user", typed: true });
    expect(items[2]).toMatchObject({ kind: "notice", tone: "warning" });
    expect(items[3]).toMatchObject({ kind: "notice", tone: "muted" });
    expect(items.filter((i) => i.kind === "divider")).toHaveLength(3);
    expect(items.filter((i) => i.kind === "research")).toHaveLength(2);
  });

  it("shows each lookup's question, from the voice's hand-off or the typed question of its turn", () => {
    const items = buildItems([
      row({ role: "ask", source: "voice", text: "Rate slide 18", turn: "h1" }),
      row({ role: "check", source: "tool", text: "Checking: cl_read {}", turn: "h1" }),
      row({ role: "user", source: "typed", text: "Why is the second chart so slow to load on the dashboard page?", turn: "t2" }),
      row({ role: "check", source: "tool", text: "Checking: repo_search {}", turn: "t2" }),
    ]);
    const cards = items.filter((i): i is ResearchItem => i.kind === "research");
    expect(researchSummary(cards[0], true)).toBe("Research: Rate slide 18 · 1 check · running");
    expect(cards[1].questions.map((q) => [q.text, q.typed])).toEqual([
      ["Why is the second chart so slow to load on the dashboard page?", true],
    ]);
    expect(researchSummary(cards[1])).toContain("Research: Why is the second chart");
    expect(items.filter((i) => i.kind === "say")).toHaveLength(1);
  });

  it("gives each question of a lookup its own entry, follow-ups included", () => {
    const items = buildItems([
      row({ role: "user", source: "typed", text: "Why is it slow?", turn: "t1" }),
      row({ role: "ask", source: "voice", text: "Rate slide 18", turn: "t1" }),
      row({ role: "user", source: "typed", text: "Answer please", turn: "t1" }),
    ]);
    const card = items.find((i): i is ResearchItem => i.kind === "research")!;
    expect(card.questions.map((q) => [q.text, q.typed])).toEqual([
      ["Why is it slow?", true],
      ["Rate slide 18", false],
      ["Answer please", true],
    ]);
    expect(researchSummary(card, true)).toBe("Research: Why is it slow? (+2 more) · running");
    expect(items.filter((i) => i.kind === "say")).toHaveLength(2);
  });

  it("lists the open questions of the current meeting: running, and ended without an answer", () => {
    const items = buildItems([
      row({ meeting_no: 1, role: "ask", source: "voice", text: "old", turn: "o1" }),
      row({ meeting_no: 1, role: "unanswered", source: "host", text: "ended", turn: "o1" }),
      row({ meeting_no: 2, role: "ask", source: "voice", text: "running one", turn: "r1" }),
      row({ meeting_no: 2, role: "user", source: "typed", text: "typed, then failed", turn: "f1" }),
      row({ meeting_no: 2, role: "unanswered", source: "host", text: "ended", turn: "f1", ms: 3000 }),
      row({ meeting_no: 2, role: "ask", source: "voice", text: "answered", turn: "a1" }),
      row({ meeting_no: 2, role: "research", source: "tool", text: "the answer", turn: "a1" }),
    ]);
    const running = new Map([["r1", 0], ["a1", 0]]);
    const open = openQuestions(items, 2, running, new Set());
    expect(open.running.map((c) => c.turn)).toEqual(["r1"]);
    expect(open.notAnswered.map((c) => c.questions[0].text)).toEqual(["typed, then failed"]);
    expect(researchSummary(open.notAnswered[0])).toBe("Research: typed, then failed · 3 s · not answered");
    expect(openQuestions(items, 2, running, new Set([open.notAnswered[0].key])).notAnswered).toEqual([]);
    expect(openQuestions(items, 1, new Map(), new Set()).notAnswered.map((c) => c.turn)).toEqual(["o1"]);
    // A saved end wins over a running mark that came late (EYES-2 5fab5f49).
    const late = openQuestions(items, 2, new Map([["f1", 0]]), new Set());
    expect(late.running).toEqual([]);
    expect(late.notAnswered.map((c) => c.turn)).toEqual(["f1"]);
  });

  it("formats durations", () => {
    expect(duration(400)).toBe("0 s");
    expect(duration(12_400)).toBe("12 s");
    expect(duration(125_000)).toBe("2 min 5 s");
  });
});
