import { describe, expect, it } from "vitest";
import type { ControlEventView } from "../lib/bindings";
import { formatTimestamp } from "../lib/time";
import { detailWords, holderWords, journalParts, kindCounts, rowWords } from "./journalWords";

let nextId = 100;
const event = (kind: string, over: Partial<ControlEventView> = {}): ControlEventView => ({
  id: nextId--,
  at: "2026-12-21T11:00:00Z",
  session_id: "s-1",
  kind,
  agent: "hands",
  ref_id: null,
  detail: null,
  source_session: null,
  source_slug: null,
  at_rest: false,
  ...over,
});
const titleOf = (id: string) => (id === "s-drv" ? "alpha driver" : undefined);
const words = (kind: string, over: Partial<ControlEventView> = {}) => rowWords(event(kind, over), titleOf);

describe("kindCounts", () => {
  it("counts the rows per kind, most first", () => {
    expect(kindCounts([event("b"), event("a"), event("b")])).toEqual([
      ["b", 2],
      ["a", 1],
    ]);
  });
});

describe("detailWords", () => {
  const answer = (detail: string, kind = "decision_resolved") => detailWords({ kind, detail }, titleOf);

  it("names the Driver that held the session by its session's title", () => {
    expect(answer("Yes\n(held by controller:s-drv/hands)")).toBe("Yes\n(held by its Driver “alpha driver”)");
    expect(answer("Yes\n(held by controller:s-gone/hands)")).toBe("Yes\n(held by its Driver “s-gone”)");
    expect(holderWords("controller:s-drv/hands", titleOf)).toBe("its Driver “alpha driver”");
    expect(holderWords("hands", titleOf)).toBe("hands");
  });

  it("leaves text somebody wrote as it stands", () => {
    expect(answer("(held by controller:s-drv/hands)")).toBe("(held by controller:s-drv/hands)");
    expect(answer("see\n(held by controller:s-drv/hands)", "message")).toBe("see\n(held by controller:s-drv/hands)");
  });
});

describe("rowWords", () => {
  it("tells a halt from a ring that stopped by itself", () => {
    expect(words("halt_declared", { detail: "Which one?" })).toEqual({ what: "halted", text: "Which one?", routine: false });
    expect(words("halt_declared", { detail: "A full lap.", at_rest: true })).toMatchObject({ what: "at rest", routine: false });
  });

  it("says a state in words, and a Pause and a state it does not know as no routine", () => {
    expect(words("activity", { detail: "awaiting_user" })).toEqual({ what: "waiting at a halt or a card", text: null, routine: true });
    expect(words("activity", { detail: "busy" })).toMatchObject({ what: "working", routine: true });
    expect(words("activity", { detail: "paused" })).toMatchObject({ what: "paused", routine: false });
    expect(words("activity", { detail: "paused:exit_unconfirmed" })).toMatchObject({
      what: "paused, but its process was not seen to stop",
      routine: false,
    });
    expect(words("activity", { detail: "a_new_state" })).toEqual({ what: "a_new_state", text: null, routine: false });
    expect(words("health", { detail: "stalled" })).toMatchObject({ what: "silent, possibly stuck", routine: true });
    expect(words("health", { detail: "running" }).routine).toBe(true);
    expect(words("health", { detail: "dead" })).toMatchObject({ what: "stopped after errors", routine: false });
    // The rows a restart leaves: its stop ends every runtime, then the start.
    expect(words("health", { detail: "dead:restart" })).toMatchObject({ what: "stopped for the restart", routine: true });
    expect(words("journal_restart", { detail: "journal restarted by a planned restart; events before …" }).what).toBe("bot-hq restarted, as planned");
    expect(words("journal_restart", { detail: "journal restarted; events before …" }).what).toBe("bot-hq started");
    // When it was seen, and by what: the call may have begun before the Pause.
    expect(words("paused_usage", { detail: "2026-12-21T11:00:00Z (arrival)" })).toEqual({
      what: "usage while paused",
      text: `Its report arrived at ${formatTimestamp("2026-12-21T11:00:00Z")}; the call itself may be older than the Pause.`,
      routine: false,
    });
    expect(words("paused_usage", { detail: "2026-12-21T11:00:00Z (other_source)" }).text).toBe(
      `Seen at ${formatTimestamp("2026-12-21T11:00:00Z")} (other_source).`,
    );
    expect(words("paused_usage", { detail: "another form" }).text).toBe("another form");
  });

  it("shows a message for whoever wrote it, never its kind or number", () => {
    const message = (detail: string, over: Partial<ControlEventView> = {}) => words("message", { detail, ref_id: "77", ...over });
    expect(message("text", { agent: "user" })).toEqual({ what: "message", text: null, routine: false });
    expect(message("text", { agent: null, source_session: "s-drv" })).toEqual({ what: "message", text: null, routine: false });
    expect(message("text")).toEqual({ what: "message", text: null, routine: true });
    expect(message("system_notice", { agent: null })).toEqual({ what: "notice of bot-hq", text: null, routine: true });
    expect(message("phase_change", { agent: null })).toEqual({ what: "moved to another phase", text: null, routine: false });
  });

  it("drops the ids and the tool hint of a planner's row, also where the journal cut it", () => {
    const task = "task 4 (task id 99, run 105) of `alpha` has ended a turn (its turn end 3)";
    expect(words("native_turn_end", { detail: `${task}. app_control native task_read shows what it last said.` }).text).toBe("Task 4 has ended a turn");
    expect(words("native_turn_end", { detail: `${task}; the run's last turn was ended by an API error (overloaded). app_con` }).text).toBe(
      "Task 4 has ended a turn; the run's last turn was ended by an API error (overloaded)",
    );
    expect(
      words("native_review_done", { detail: "review 7 of `alpha` (request r-1) completed with 2 finding(s). app_control native review_read shows it" }).text,
    ).toBe("Review 7 completed with 2 finding(s)");
    expect(words("native_run_lost", { detail: "a sentence of another form" }).text).toBe("A sentence of another form");
  });

  it("names a document for the user, and what happened to it", () => {
    const doc = (what: string) =>
      words("user_action", { ref_id: "deploy-command", detail: `session s-1: the FOR YOU document \`deploy-command\` ${what} by hands. app_control document` });
    expect(doc("was written")).toEqual({ what: "document for you written", text: "deploy-command", routine: false });
    expect(doc("was marked not done").what).toBe("document marked not done");
    expect(doc("was put back").what).toBe("document put back on your list");
    expect(words("user_action", { source_session: "alpha", ref_id: "draft", detail: "Taken off by lead of alpha: already sent" }))
      .toMatchObject({ what: "document taken off your list", text: "draft · Taken off by lead of alpha: already sent" });
    expect(words("user_action", { detail: "something else" })).toMatchObject({ what: "document for you", text: "something else" });
  });

  it("keeps the journal's own markers and a kind it does not know", () => {
    expect(words("journal_gap", { detail: "12 bridge events were dropped before the journal read them" }).text).toBe("12 events were not recorded.");
    expect(words("journal_restart", { detail: "journal restarted; …" }).text).toBe("What happened just before may be missing here.");
    expect(words("a_new_kind", { detail: "as it came" })).toEqual({ what: "a_new_kind", text: "as it came", routine: false });
  });
});

describe("journalParts", () => {
  it("folds routine rows that follow each other and leaves no row out", () => {
    const rows = [
      event("activity", { detail: "busy" }),
      event("doc_changed"),
      event("halt_declared", { detail: "done" }),
      event("message", { detail: "text" }),
    ];
    const parts = journalParts(rows, titleOf);
    expect(parts.map((p) => ("event" in p ? p.event.kind : p.routine.map((r) => r.event.kind)))).toEqual([
      ["activity", "doc_changed"],
      "halt_declared",
      ["message"],
    ]);
  });

  it("puts the question to an answer whose card was opened among the rows read", () => {
    const answered = (ref_id: string) => event("decision_resolved", { ref_id, detail: "Yes" });
    const parts = journalParts([answered("c-1"), answered("c-2"), event("decision_pending", { ref_id: "c-1", detail: "Which slice?" })], titleOf);
    expect(parts.map((p) => ("event" in p ? p.words.text : null))).toEqual(["Asked: Which slice?\nYes", "Yes", "Which slice?"]);
  });
});
