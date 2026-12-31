import { describe, expect, it } from "vitest";
import { formatShort } from "../lib/time";
import { cardKind, cardLine, cardRow, gateQuestion, isCard, ledger, ledgerWords, queueOrder, rejectPick, runFacts, type Card } from "./cards";

const card = (over: Partial<Card> = {}): Card => ({
  id: 1,
  session_id: "s-1",
  choice_id: "c-1",
  agent: "hands",
  kind: "choice",
  prompt: "Which one?",
  options: ["Yes", "No"],
  status: "pending",
  picked_option: null,
  command_text: null,
  asked_at: "2026-12-21T10:00:00Z",
  answered_at: null,
  urgent_reason: null,
  user_only_reason: null,
  run_not_before: null,
  run_not_after: null,
  scheduled: false,
  waits_behind: null,
  stale: false,
  exit_code: null,
  run_refusal: null,
  review_state: "unrecorded",
  reviewed_by: null,
  reviewed_at: null,
  earlier_read: null,
  decided_by: null,
  decided_by_unknown: null,
  notes: [],
  ...over,
});

const gate = (over: Partial<Card> = {}) => card({ kind: "approval", options: ["Approve", "Reject"], ...over });

describe("the queue's order", () => {
  it("meets urgent gates, gates, close cards, then questions; oldest first in each", () => {
    const rows = [
      card({ choice_id: "q-old", asked_at: "2026-12-21T09:00:00Z" }),
      card({ choice_id: "r", kind: "request", asked_at: "2026-12-21T08:00:00Z" }),
      gate({ choice_id: "g-new", asked_at: "2026-12-21T11:00:00Z" }),
      gate({ choice_id: "g-old", asked_at: "2026-12-21T10:00:00Z" }),
      card({ choice_id: "close", kind: "close", options: ["Approve", "Reject"] }),
      gate({ choice_id: "urgent", urgent_reason: "prod is down", asked_at: "2026-12-21T12:00:00Z" }),
      card({ choice_id: "done", status: "answered" }),
      card({ choice_id: "legacy-halt", kind: "halt", options: [] }),
    ];
    expect(queueOrder(rows).map((c) => c.choice_id)).toEqual(["urgent", "g-old", "g-new", "close", "r", "q-old"]);
  });

  it("knows a card from a legacy halt row, and each card's kind", () => {
    expect(isCard(card({ kind: "halt", options: [] }))).toBe(false);
    expect(cardKind(gate())).toBe("gate");
    expect(cardKind(gate({ urgent_reason: "x" }))).toBe("urgent");
    expect(cardKind(card({ kind: "close", options: ["Approve", "Reject"] }))).toBe("close");
    // An agent's own request with Approve/Reject labels is a question, not a gate.
    expect(cardKind(card({ kind: "request", options: ["Approve", "Reject"] }))).toBe("request");
  });
});

describe("a gate's words", () => {
  it("sends Reject with its reason after an em dash", () => {
    expect(rejectPick("  ")).toBe("Reject");
    expect(rejectPick(" wrong branch ")).toBe("Reject — wrong branch");
  });

  it("keeps a push preview beside the pinned rerun command", () => {
    const prompt = "Allow `git push` to `work` in this session's repo?\n2 commits · 3 files\n1. abc12345 Changes";
    expect(gateQuestion(gate({ prompt, command_text: "git push origin abc12345:refs/heads/work" }))).toBe(prompt);
  });

  it("keeps the question and drops the fenced command it shows apart", () => {
    const c = gate({ prompt: "Run this?\n`git push origin x`\nit publishes", command_text: "git push origin x" });
    expect(gateQuestion(c)).toBe("Run this?\nit publishes");
  });
});

describe("a card on one line", () => {
  it("is its question's first line without Markdown's marks, or the command under the host's own question", () => {
    expect(cardLine(card({ prompt: "**Which one?**\n\n1. this\n2. that" }))).toBe("Which one?");
    const gate = { kind: "approval", options: ["Approve", "Reject"], command_text: "git push\norigin x" };
    expect(cardLine(card({ ...gate, prompt: "Run gated command in this session's repo?\n`git push\norigin x`" }))).toBe("Run: git push");
    expect(cardLine(card({ ...gate, prompt: "Push the branch?\n`git push\norigin x`" }))).toBe("Push the branch?");
    expect(cardLine(card({ prompt: "" }))).toBe("Question");
  });

  it("says in a row that opens it how much more there is", () => {
    expect(cardRow(card({ options: ["First"] })).what).toBe("Question · 1 option");
    expect(cardRow(card())).toEqual({ what: "Question · 2 options", line: "Which one?" });
    expect(cardRow(card({ options: [], prompt: "**Which one?**\n\n1. this\n2. that" }))).toEqual({ what: "Question", line: "Which one? …" });
    const gate = { kind: "approval", options: ["Approve", "Reject"], prompt: "Push the branch?\n`git push`" };
    expect(cardRow(card({ ...gate, command_text: "git push" }))).toEqual({ what: "Approval", line: "Push the branch?" });
    const long = "git push\norigin x";
    expect(cardRow(card({ ...gate, prompt: `Push it?\n\`${long}\``, command_text: long })).line).toBe("Push it? …");
  });
});

describe("the ledger", () => {
  const names: Record<string, string> = { hands: "HANDS · Model A" };
  const words = (c: Card) => ledgerWords(c, (id) => (id === "s-x" ? "alpha driver" : id), (slug) => names[slug] ?? "Unknown participant");

  it("lists settled cards newest first and says who decided each", () => {
    const rows = [
      card({ choice_id: "a", status: "answered", picked_option: "Yes", decided_by: "the user", answered_at: "2026-12-21T10:00:00Z" }),
      card({ choice_id: "b", status: "answered", picked_option: "No", decided_by: "driver of s-x (delegated controller)", answered_at: "2026-12-21T11:00:00Z" }),
      card({ choice_id: "c", status: "withdrawn", answered_at: "2026-12-21T09:00:00Z" }),
      card({ choice_id: "d", status: "pending" }),
      // An allowed command still running has not settled.
      card({ choice_id: "e", kind: "approval", options: ["Approve", "Reject"], status: "auto_running", asked_at: "2026-12-21T12:00:00Z" }),
    ];
    expect(ledger(rows).map((c) => c.choice_id)).toEqual(["b", "a", "c"]);
    // Who answered stands first: an answer can run to lines.
    expect(words(rows[0])).toBe("You answered: Yes");
    // A Driver by its session's name, its slug off the screen.
    expect(words(rows[1])).toBe("The Driver “alpha driver” answered: No");
    expect(ledgerWords(rows[1], (id) => id, (slug) => slug)).toBe("The Driver “s-x” answered: No");
    expect(words({ ...rows[0], picked_option: null })).toBe("You answered");
    expect(words({ ...rows[0], decided_by: null, decided_by_unknown: "actor unreadable" })).toBe(
      "Answered: Yes — who answered is not recorded (actor unreadable)",
    );
  });

  it("names no withdrawer the row does not record, and keeps a recorded reason", () => {
    // The asker, the user's Discard, a close and a reviewer's finding all withdraw.
    const nobody = " — nobody answered it; who withdrew it is not recorded";
    expect(words(card({ status: "withdrawn" }))).toBe(`Withdrawn${nobody}`);
    const withdrawn = (why: string) => words(card({ status: "withdrawn", picked_option: why }));
    expect(withdrawn("withdrawn: blocking finding")).toBe(`Withdrawn: blocking finding${nobody}`);
    expect(withdrawn("withdrawn")).toBe(`Withdrawn${nobody}`);
    expect(withdrawn("the asker took it back")).toBe(`Withdrawn: the asker took it back${nobody}`);
  });

  it("says a recorded withdrawal by its name and in this clock, with a reason in words and no tool's name", () => {
    const at = "2026-12-26T19:41:02.383Z";
    const by = (rest: string) => words(card({ status: "withdrawn", picked_option: `withdrawn at ${at} by ${rest}` }));
    const when = `Withdrawn ${formatShort(at)}`;
    expect(by("hands: withdraw_question")).toBe(`${when} by HANDS · Model A — nobody answered it`);
    expect(by("eyes-9: withdraw_question")).toBe(`${when} by Unknown participant — nobody answered it`);
    expect(by("the window: Discard")).toBe(`${when} with Discard — nobody answered it`);
    expect(by("bot-hq: the session closed")).toBe(`${when} by bot-hq: the session closed — nobody answered it`);
    expect(by("bot-hq: blocking finding: it names the wrong branch")).toBe(
      `${when} by bot-hq: blocking finding: it names the wrong branch — nobody answered it`,
    );
    // A sentence of another form is shown as it is.
    for (const other of ["withdrawn at noon by hands: withdraw_question", `withdrawn at ${at}`, `withdrawn at ${at} by hands`, "withdrawn at 2026-99-99T99:99:99.000Z by hands: x"])
      expect(words(card({ status: "withdrawn", picked_option: other }))).toBe(`W${other.slice(1)} — nobody answered it`);
  });

  it("says what an allowed run did: refused, ran with its exit, or not known", () => {
    const auto = (over: Partial<Card>) => words(card({ kind: "approval", options: ["Approve", "Reject"], status: "auto_resolved", ...over }));
    const nobody = " — nobody was asked";
    expect(auto({ run_refusal: "the repository moved" })).toBe(
      `Allowed by a rule, refused before it ran: the repository moved${nobody}`,
    );
    expect(auto({ exit_code: 0 })).toBe(`Ran under an allow rule, without a card (exit 0)${nobody}`);
    expect(auto({})).toBe(`Settled under an allow rule, without a card; its result is not recorded${nobody}`);
    expect(auto({ run_refusal: "x" })).not.toMatch(/^Ran/);
    expect(
      words(card({ status: "answered", picked_option: "Approve", decided_by: "the user", run_refusal: "outside its window" })),
    ).toBe("You answered: Approve · not run: outside its window");
  });

  it("says when the reviewer read a command and how it ended, and only what the row holds", () => {
    const run = (over: Partial<Card>) =>
      runFacts(card({ kind: "approval", options: ["Approve", "Reject"], command_text: "git push", status: "answered", picked_option: "Approve", ...over }));
    const read = { review_state: "reviewed", reviewed_by: "eyes", reviewed_at: "2026-12-21T09:58:00Z" };
    expect(run({ ...read, exit_code: 0 })).toEqual({
      read: `Reviewed by eyes · ${formatShort(read.reviewed_at)}`,
      ended: "It ran and ended well (exit 0)",
      failed: false,
    });
    expect(run({ exit_code: 1 })).toMatchObject({ ended: "It ran and ended with an error (exit 1)", failed: true });
    expect(run({ exit_code: 124 })).toMatchObject({ ended: "It ran out of time (exit 124)", failed: true });
    expect(run({ review_state: "skipped" }).read).toMatch(/^Review skipped/);
    expect(run({ review_state: "not_applicable" }).read).toBe("No reviewer step (push gate)");
    // A settled card waits for nobody.
    for (const status of ["withdrawn", "superseded", "answered"])
      expect(run({ status, picked_option: null, review_state: "queued_for_review" }).read).toBe(
        "No reviewer's read was recorded before it was settled",
      );
    // Neither is on record: that is not said to be "unread" or "not run".
    expect(run({ review_state: "unrecorded", exit_code: null })).toEqual({ read: null, ended: null, failed: false });
    // An allowed run's exit stands in its own words already.
    expect(run({ status: "auto_resolved", exit_code: 0 }).ended).toBeNull();
    expect(runFacts(card({ status: "answered", review_state: "not_applicable" }))).toEqual({ read: null, ended: null, failed: false });
  });

  it("never reads an unrecorded decider as the user", () => {
    expect(words(card({ status: "answered", decided_by: null, decided_by_unknown: "actor row unreadable" }))).toBe(
      "Answered — who answered is not recorded (actor row unreadable)",
    );
  });
});
