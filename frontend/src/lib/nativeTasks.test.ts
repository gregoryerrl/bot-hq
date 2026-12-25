import { describe, expect, it } from "vitest";
import type {
  LibraryPushView,
  LogLineView,
  MessageView,
  NativeHealthView,
  OpView,
  ReportView,
  RoomStopView,
  RunView,
  StartRequestView,
  TaskView,
  UnsettledView,
} from "./bindings";
import {
  DELIVER_NOW_WORDS,
  GIVES_UP_A_STOP_WORDS,
  MAY_GIVE_UP_A_STOP_WORDS,
  deliverNowWords,
  actionsFor,
  failureOf,
  archiveEventWords,
  archivedBy,
  canArchive,
  describeShelved,
  shelfOf,
  tasksOn,
  describeStartCancel,
  startRequestNotes,
  startRequestWords,
  roomStopWords,
  CANCEL_START_WORDS,
  START_WORDS,
  retiredByClaudeCode,
  askingWords,
  describeCancel,
  describeCreated,
  describeFollowUp,
  describeHold,
  describeLook,
  ideaNote,
  describeMarked,
  describeReport,
  describeSentAgain,
  describeStarted,
  describeViewClose,
  discardWord,
  fromWord,
  opWords,
  healthNotice,
  marksFor,
  messageNotes,
  messageWords,
  limitOf,
  projectCounts,
  pushWords,
  requestedWords,
  reportedWords,
  notReportedWords,
  removeWords,
  modelWords,
  sightWords,
  sightNotes,
  apiErrorWords,
  pauseNote,
  describePause,
  describeResume,
  PAUSE_WORDS,
  PAUSE_ALL_WORDS,
  lastSeenAlive,
  terminalNote,
  statusWord,
  tasksByStatus,
  unsettledNotes,
  tick,
  viewHasEnded,
} from "./nativeTasks";

function run(over: Partial<RunView> = {}): RunView {
  return {
    id: 1,
    name: "bothq-pilot-1-a1b2",
    session: "2db186c2-0000-4000-8000-000000000001",
    short: "2db186c2",
    sight: "working",
    waiting_for: null,
    last_seen_at: "2026-11-12T01:00:00Z",
    unknown_because: null,
    identity_doubt: null,
    last_alive_sight: null,
    last_alive_at: null,
    refused: [],
    attached: false,
    last_line: null,
    asking: null,
    started_at: "2026-11-12T00:00:00Z",
    ended_at: null,
    worktree_path: null,
    branch: null,
    base_commit: null,
    waiting: 0,
    waits_because: null,
    on_their_way: 0,
    uncertain: 0,
    copies: 0,
    turn_ends: 0,
    told_turn_ends: 0,
    told_unsure: null,
    failed_turn: null,
    runtime: "claude_code",
    ...over,
  };
}

function task(over: Partial<TaskView> = {}): TaskView {
  return {
    id: 10,
    start_request: null,
    number: 1,
    title: "Tidy the README",
    file_path: "tasks/0001-tidy-the-readme.md",
    status: "agreed",
    status_by: "user",
    status_at: "2026-11-12T00:00:00Z",
    hold: false,
    problem: null,
    undecided: 0,
    unsettled: [],
    run: null,
    archived_at: null,
    archived_by: null,
    ...over,
  };
}

/** Something not settled that was begun for run `of` (the fixtures' live run is 1). */
function unsettled(kind: string, state: string, of: number | null = 1, settlesRetired = false): UnsettledView {
  return { op: 5, kind, state, run: of, started_at: "2026-11-12T00:30:00Z", settles_retired: settlesRetired };
}

function report(state: string, code: string, text: string): ReportView {
  return { op: 3, run: 1, state, code, text };
}

function message(over: Partial<MessageView> = {}): MessageView {
  return {
    id: 1,
    tag: "bhq-fu-aaaa",
    text: "Also update the README.",
    from: "user",
    state: "queued",
    route: null,
    offers: 0,
    created_at: "2026-11-12T00:40:00Z",
    claimed_at: null,
    accepted_at: null,
    sent_again: false,
    ...over,
  };
}

describe("a task's status", () => {
  it("has a word of its own, and `running` is not said to be running", () => {
    expect(statusWord("idea")).toEqual({ label: "Idea", tone: "neutral" });
    expect(statusWord("agreed")).toEqual({ label: "Agreed", tone: "tertiary" });
    // Somebody's word about the task (a start wrote it), never what its
    // session is doing: that is said beside it, from what was seen.
    expect(statusWord("running")).toEqual({ label: "In progress", tone: "primary" });
    expect(statusWord("done")).toEqual({ label: "Done", tone: "success" });
    expect(statusWord("dropped")).toEqual({ label: "Dropped", tone: "neutral" });
    // A word this screen does not know is passed on as it is.
    expect(statusWord("parked")).toEqual({ label: "parked", tone: "neutral" });
  });

  it("groups a project's tasks: in progress, agreed, ideas, done, dropped", () => {
    const tasks = [
      task({ id: 1, number: 1, status: "done" }),
      task({ id: 2, number: 2, status: "idea" }),
      task({ id: 3, number: 3, status: "running" }),
      task({ id: 4, number: 4, status: "parked" }),
      task({ id: 5, number: 5, status: "idea" }),
      task({ id: 6, number: 6, status: "agreed" }),
    ];
    const groups = tasksByStatus(tasks);
    expect(groups.map((g) => [g.status, g.heading, g.tasks.map((t) => t.number)])).toEqual([
      ["running", "In progress", [3]],
      ["agreed", "Agreed", [6]],
      ["idea", "Ideas", [2, 5]],
      ["done", "Done", [1]],
      // No group is left out because its word is not known here.
      ["parked", "parked", [4]],
    ]);
    expect(tasksByStatus([])).toEqual([]);
  });
});

describe("what a session is seen doing now, apart from what was seen before", () => {
  const RETIRED =
    "row_unclear: Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `blocked`, not `done` or `stopped`";
  const notKnown = (over: Partial<RunView> = {}) =>
    run({
      sight: "unknown",
      unknown_because: RETIRED,
      last_alive_sight: "idle",
      last_alive_at: "2026-11-12T00:30:00Z",
      refused: ["deliver_now", "stop", "open"],
      ...over,
    });

  it("says what is missing when what the list shows now is not known", () => {
    expect(sightWords(notKnown())).toEqual({
      label: "Not known",
      tone: "warning",
      detail:
        "Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `blocked`, not `done` or `stopped`",
    });
    // A run no look has written a reason for has not been looked at yet, and is said to be that.
    expect(sightWords(notKnown({ unknown_because: null })).detail).toBe("bot-hq has not looked at it in Claude Code's list yet");
  });

  it("keeps when the session was last seen alive apart, as history, and only when it is not alive now", () => {
    expect(lastSeenAlive(notKnown())).toEqual({ word: "idle", at: "2026-11-12T00:30:00Z" });
    expect(lastSeenAlive(run({ sight: "no_process", last_alive_sight: "working", last_alive_at: "t" }))).toEqual({ word: "working", at: "t" });
    expect(lastSeenAlive(run({ sight: "gone", last_alive_sight: "waiting", last_alive_at: "t" }))).toEqual({ word: "waiting for you", at: "t" });
    // Seen alive now: that is now, not history.
    expect(lastSeenAlive(run({ sight: "idle", last_alive_sight: "idle", last_alive_at: "t" }))).toBeNull();
    // Never seen alive by a look: nothing to tell.
    expect(lastSeenAlive(run({ sight: "unknown" }))).toBeNull();
  });

  it("says what is missing, what becomes of a message meanwhile, and what is not offered and why", () => {
    expect(sightNotes(notKnown())).toEqual([
      {
        tone: "warning",
        text:
          "What Claude Code's list shows of the session now is not known: Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `blocked`, not `done` or `stopped`. " +
          "A message is kept: it goes at the session's next turn end, if the session is alive and has one, or with a wake once the list shows it stopped; " +
          "bot-hq does not wake or stop the session by itself on this evidence. " +
          "Not offered meanwhile, because bot-hq refuses them on this evidence: Deliver now, Stop, opening its terminal. " +
          "Each comes back, where it applies, once the list shows the session alive or stopped; a terminal that is already open stays usable. " +
          "Its session can still be removed, from the task's page: that ends this run.",
      },
    ]);
    // Where a removal is refused too, it is not said to be possible.
    expect(sightNotes(notKnown({ unknown_because: "row_in_doubt: Claude Code's list has 2 rows for this session", refused: ["deliver_now", "stop", "open", "remove"] }))[0].text).toMatch(
      /refuses them on this evidence: Deliver now, Stop, opening its terminal, removing its session\. Each comes back, where it applies, once the list shows the session alive or stopped; a terminal that is already open stays usable\.$/,
    );
    expect(sightNotes(run({ sight: "gone", refused: ["deliver_now", "stop", "open"] }))).toEqual([
      {
        tone: "error",
        text: "Claude Code no longer lists the session: nothing reaches it. Not offered, because bot-hq refuses them on this evidence: Deliver now, Stop, opening its terminal.",
      },
    ]);
    expect(sightNotes(run({ sight: "idle" }))).toEqual([]);
    // A turn an API error ended: said as what it is, with what makes the session go on, and
    // never as a session whose work is done. bot-hq does not stop it for a message by itself.
    const failed = run({ sight: "idle", failed_turn: { at: "2026-11-24T12:02:27.164Z", error: "server_error", passing: true, continue_queued: false, continues: 0 } });
    expect(sightWords(failed)).toEqual({
      label: "Stopped by an API error",
      tone: "error",
      detail: "an API error (the server could not be reached, or failed) ended its last turn; it is idle and goes on with a message",
    });
    const [note, ...rest] = sightNotes(failed);
    expect(rest).toEqual([]);
    expect(note.tone).toBe("error");
    expect(note.text).toMatch(/^An API error \(the server could not be reached, or failed\) ended this session's last turn at 2026-11-24T12:02:27\.164Z\./);
    expect(note.text).toMatch(/press Deliver now \(that stops the session, ends any command it still has running, and wakes it with the message\)/);
    expect(note.text).toMatch(/A message that is only sent waits: bot-hq does not stop the session for it\. It goes once Claude Code retires the idle session by itself, about an hour after the error/);
    // Stop is not a way to deliver: it holds the task.
    expect(note.text).toMatch(/Stop puts the task on hold: a message then goes only after the hold is released\.$/);
    expect(note.text).not.toMatch(/needs you/);
    expect(note.text).toMatch(/bot-hq queues a message of its own that tells it to continue, unless the task is on hold/);
    // What bot-hq has done about it by itself is said as it is.
    const withContinue = (over: object) => sightNotes(run({ sight: "idle", failed_turn: { at: "t", error: "server_error", passing: true, continue_queued: false, continues: 0, ...over } }))[0].text;
    expect(withContinue({ continue_queued: true, continues: 1 })).toMatch(/bot-hq has queued a message of its own that tells it to continue; it stops nothing/);
    expect(withContinue({ continues: 8 })).toMatch(/bot-hq has queued 8 continues in a row and queues no more: it needs you\./);
    expect(withContinue({ error: "unknown", passing: false })).toMatch(/bot-hq queues nothing by itself for this kind of error\./);
    // A kind that waiting does not cure says so; a word not known here is shown as it is.
    expect(sightNotes(run({ sight: "idle", failed_turn: { at: "t", error: "authentication_failed", passing: false, continue_queued: false, continues: 0 } }))[0].text).toMatch(/the sign-in was refused.*does not pass by waiting: it needs you/);
    expect(sightWords(run({ sight: "idle", failed_turn: { at: "t", error: "odd_new_word", passing: true, continue_queued: false, continues: 0 } })).detail).toMatch(/^an API error \(odd_new_word\) ended/);
    // A word that an object has by inheritance is a word like any other, and nothing throws (EYES-2 e0d14570).
    for (const inherited of ["constructor", "toString", "hasOwnProperty", "__proto__", "valueOf"]) {
      const odd = run({ sight: "idle", failed_turn: { at: "t", error: inherited, passing: true, continue_queued: false, continues: 0 } });
      expect(apiErrorWords(inherited)).toBe(`an API error (${inherited})`);
      expect(sightWords(odd).detail).toBe(`an API error (${inherited}) ended its last turn; it is idle and goes on with a message`);
      expect(sightNotes(odd)[0].text.startsWith(`An API error (${inherited}) ended this session's last turn at t.`)).toBe(true);
    }
    // Seen working again (a wake is under way), the old row says nothing of now.
    expect(sightWords(run({ sight: "working", failed_turn: { at: "t", error: "server_error", passing: true, continue_queued: false, continues: 0 } })).label).toBe("Working");
    expect(sightNotes(run({ sight: "working", failed_turn: { at: "t", error: "server_error", passing: true, continue_queued: false, continues: 0 } }))).toEqual([]);
    // Not looked at yet (no reason written): nothing is claimed of evidence there is none of yet.
    expect(sightNotes(notKnown({ unknown_because: null, refused: ["deliver_now", "stop", "open", "remove"] }))).toEqual([
      {
        tone: "neutral",
        text: "bot-hq has not looked at this session in Claude Code's list yet, which it does within seconds; until then Deliver now, Stop, a new terminal and its removal wait for that look.",
      },
    ]);
    // A run with no session yet is said as that, and nothing more.
    expect(sightNotes(run({ session: null, short: null, sight: "unknown", refused: ["deliver_now", "stop", "open", "remove"] }))).toEqual([]);
  });

  it("says what keeps a new terminal from opening, and when it can be opened", () => {
    expect(terminalNote(notKnown())).toBe(
      "Its terminal cannot be opened now: Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `blocked`, not `done` or `stopped`. " +
        "Whether the session has a process cannot be told, and bot-hq does not start a terminal client on a guess. " +
        "It is offered again as soon as Claude Code's list shows the session alive or stopped (opening a stopped session wakes it, within the limits any wake keeps to); " +
        "a terminal that is already open stays usable.",
    );
    expect(terminalNote(notKnown({ unknown_because: "registry_unreadable: Claude Code's list of sessions could not be read", refused: ["deliver_now", "stop", "open", "remove"] }))).toMatch(
      /^Its terminal cannot be opened now: Claude Code's list of sessions could not be read\. /,
    );
    expect(terminalNote(run({ sight: "gone", refused: ["deliver_now", "stop", "open"] }))).toBe("Claude Code no longer lists the session: there is no terminal to open.");
    // Not looked at yet: said as that, as the chip and the note beside it say it.
    expect(terminalNote(notKnown({ unknown_because: null, refused: ["deliver_now", "stop", "open", "remove"] }))).toBe(
      "Its terminal cannot be opened yet: bot-hq has not looked at the session in Claude Code's list yet, which it does within seconds; a terminal that is already open stays usable.",
    );
    // Nothing keeps it from opening: nothing is said.
    expect(terminalNote(run({ sight: "no_process" }))).toBeNull();
    expect(terminalNote(run({ sight: "idle" }))).toBeNull();
  });

  it("does not repeat the session's missing evidence in the line of a message that waits for the same reason", () => {
    const waitsFor = (because: string) => messageNotes(task({ run: notKnown({ waiting: 1, waits_because: because }) }))[0].text;
    expect(waitsFor(`${RETIRED}, so whether the session has a process cannot be told. The message is kept`)).toBe("1 message waits (row_unclear: as said of the session above)");
    // A message that waits for another reason says that reason, as it came.
    expect(waitsFor("held: the task is on hold")).toBe("1 message waits (held: the task is on hold)");
  });

  it("offers nothing that bot-hq refuses on the evidence the run records", () => {
    const of = (over: Partial<RunView>) => actionsFor(task({ status: "running", run: run({ waiting: 1, ...over }) }));
    // The retired worker's row: a message, a hold, a removal; no terminal, no Deliver now, no stop.
    expect(of({ sight: "unknown", unknown_because: RETIRED, refused: ["deliver_now", "stop", "open"] })).toEqual(["message", "hold", "remove"]);
    // The list could not be read: not even a removal.
    expect(
      of({
        sight: "unknown",
        unknown_because: "registry_unreadable: Claude Code's list of sessions could not be read",
        refused: ["deliver_now", "stop", "open", "remove"],
      }),
    ).toEqual(["message", "hold"]);
    // Gone: a removal ends the run.
    // Nothing reaches a session Claude Code no longer lists: no box to write to it.
    expect(of({ sight: "gone", refused: ["deliver_now", "stop", "open"] })).toEqual(["hold", "remove"]);
    // A terminal whose client still runs is shown again, whatever a new one would be refused.
    expect(of({ sight: "unknown", attached: true, refused: ["deliver_now", "stop", "open"] })).toContain("open");
  });

  it("offers a Codex worker's run what a session is offered, by its thread, and never a terminal", () => {
    const codex = { thread: "019a-thread", thread_status: "idle", dispatch: "accepted", rested_at: "2026-12-06T10:00:00Z", cleanup_doubt: null, observe_error: null, removal: null, daemon_lost: null, last_commit: null, context: null };
    const of = (over: Partial<RunView>) => actionsFor(task({ status: "running", run: run({ waiting: 1, session: null, short: null, runtime: "codex", codex, refused: ["open"], ...over }) }));
    expect(of({ sight: "idle" })).toEqual(["message", "deliver_now", "hold", "stop", "remove"]);
    expect(of({ sight: "working" })).not.toContain("open");
    expect(sightWords(run({ session: null, sight: "idle", runtime: "codex", codex })).label).toBe("Idle");
    expect(sightWords(run({ session: null, sight: "no_process", runtime: "codex", codex })).label).toBe("Not loaded");
    expect(sightWords(run({ session: null, sight: "unknown", runtime: "codex", codex: { ...codex, observe_error: "the daemon is down" } })).detail).toBe("the daemon is down");
    // No thread yet: nothing to reach, as a run with no session.
    const unstarted = { ...codex, thread: null };
    expect(of({ codex: unstarted })).toEqual(["hold"]);
    expect(sightWords(run({ session: null, runtime: "codex", codex: unstarted })).label).toBe("No thread yet");
    // A doubt and an unfinished removal are said.
    const notes = sightNotes(run({ session: null, runtime: "codex", codex: { ...codex, cleanup_doubt: "the daemon changed", removal: "worktree_removing" } }));
    expect(notes.map((note) => note.tone)).toEqual(["error", "warning"]);
    expect(notes[0].text).toContain("the daemon changed");
    // A lost daemon is said with its census, whole.
    const lost = "daemon_lost: the worker daemon was found gone at 2026-12-07T03:00:00.000Z (its process 48666 is gone); census: pid 49548: codex-code-mode-host --listen grpc+stdio://";
    const said = sightNotes(run({ session: null, runtime: "codex", codex: { ...codex, daemon_lost: lost } }));
    expect(said.map((note) => note.tone)).toEqual(["error"]);
    expect(said[0].text).toContain("pid 49548: codex-code-mode-host --listen grpc+stdio://");
    // A commit whose index is behind its branch is said; a settled one is not.
    const pending = "commit 2: succeeded abc on bhq/x (committed); index_pending: the branch is at abc; `git -C /w read-tree HEAD` repairs it";
    const behind = sightNotes(run({ session: null, runtime: "codex", codex: { ...codex, last_commit: pending } }));
    expect(behind.map((note) => note.tone)).toEqual(["warning"]);
    expect(behind[0].text).toContain("read-tree HEAD");
    expect(sightNotes(run({ session: null, runtime: "codex", codex: { ...codex, last_commit: "commit 1: succeeded abc on bhq/x (committed)" } }))).toEqual([]);
  });
});

describe("what may be done to a session by its short id, apart from what it is seen doing", () => {
  const SHARED = "short_id_in_doubt: another session's row in Claude Code's list has the same short id `2db186c2`";
  const NAMESAKE =
    "attach_in_doubt: another session's name or id holds the short id `2db186c2` (`notes-on-2db186c2`), and `claude attach 2db186c2` could mean that one";
  const ALL = ["deliver_now", "stop", "open", "remove"];

  it("shows a session seen alive as alive, whatever is in doubt of its short id", () => {
    expect(sightWords(run({ sight: "idle", identity_doubt: SHARED, refused: ALL })).label).toBe("Idle");
    expect(sightWords(run({ sight: "working", identity_doubt: SHARED, refused: ALL })).label).toBe("Working");
    expect(sightWords(run({ sight: "no_process", identity_doubt: SHARED, refused: ["open", "remove"] })).label).toBe("Asleep");
    // What wakes it is said as it is offered: no terminal where a new one is refused.
    expect(sightWords(run({ sight: "no_process", identity_doubt: SHARED, refused: ["open", "remove"] })).detail).toBe("it has no process; a message wakes it");
    expect(sightWords(run({ sight: "no_process" })).detail).toBe("it has no process; a message, or opening its terminal, wakes it");
  });

  it("says what is in doubt, what is not offered for it, and when that comes back, and promises no delivery", () => {
    // What becomes of a message is its own line's to say (why it waits, as the runner said it):
    // the session's note promises nothing, a hold or a session that is not at rest being what they are.
    expect(sightNotes(run({ sight: "idle", identity_doubt: SHARED, refused: ALL }))).toEqual([
      {
        tone: "warning",
        text:
          "Claude Code's list shows the session idle, but which session its short id names is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`. " +
          "Not offered meanwhile, because they go by the short id and bot-hq refuses them on this evidence: Deliver now, Stop, opening its terminal, removing its session. " +
          "Each comes back once the short id is beyond doubt, where nothing else keeps it back (a hold, an open view); a terminal that is already open stays usable.",
      },
    ]);
    expect(sightNotes(run({ sight: "no_process", identity_doubt: SHARED, refused: ["open", "remove"] }))).toEqual([
      {
        tone: "warning",
        text:
          "Claude Code's list shows the session asleep, with no process, but which session its short id names is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`. " +
          "Not offered meanwhile, because they go by the short id and bot-hq refuses them on this evidence: opening its terminal, removing its session. " +
          "Each comes back once the short id is beyond doubt, where nothing else keeps it back (a hold, an open view); a terminal that is already open stays usable.",
      },
    ]);
    for (const sight of ["working", "waiting", "idle", "no_process"]) {
      expect(sightNotes(run({ sight, identity_doubt: SHARED, refused: ALL }))[0].text, sight).not.toMatch(/message/);
    }
    // `claude attach`'s alone: a new terminal, and nothing else.
    expect(sightNotes(run({ sight: "idle", identity_doubt: NAMESAKE, refused: ["open"] }))).toEqual([
      {
        tone: "neutral",
        text:
          "A new terminal is not offered: another session's name or id holds the short id `2db186c2` (`notes-on-2db186c2`), and `claude attach 2db186c2` could mean that one. " +
          "It comes back once that is no longer so; a terminal that is already open stays usable.",
      },
    ]);
    // Beside its own row that does not say: said after what is missing.
    const unclear = sightNotes(
      run({
        sight: "unknown",
        unknown_because: "row_unclear: its state is `blocked`, not `done` or `stopped`",
        identity_doubt: "short_id_in_doubt: its row's short id `2db186c2` is not the one the run recorded",
        refused: ALL,
      }),
    )[0].text;
    expect(unclear).toMatch(
      /refuses them on this evidence: Deliver now, Stop, opening its terminal, removing its session\. .* Which session its short id names is in doubt too: its row's short id `2db186c2` is not the one the run recorded; what goes by the short id comes back only once that is beyond doubt as well\.$/,
    );
    expect(unclear).not.toContain("can still be removed");
  });

  it("says what keeps a new terminal from opening while the short id is in doubt, and when it can be opened", () => {
    expect(terminalNote(run({ sight: "idle", identity_doubt: SHARED, refused: ALL }))).toBe(
      "A new terminal cannot be opened now: `claude attach` goes by the session's short id, and which session that names is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`. " +
        "It is offered again as soon as the short id is beyond doubt; a terminal that is already open stays usable.",
    );
    expect(terminalNote(run({ sight: "no_process", identity_doubt: SHARED, refused: ["open", "remove"] }))).toMatch(/^A new terminal cannot be opened now: `claude attach` goes by the session's short id/);
    expect(terminalNote(run({ sight: "working", identity_doubt: NAMESAKE, refused: ["open"] }))).toBe(
      "A new terminal cannot be opened now: another session's name or id holds the short id `2db186c2` (`notes-on-2db186c2`), and `claude attach 2db186c2` could mean that one. " +
        "It is offered again as soon as that is no longer so; a terminal that is already open stays usable.",
    );
    // Not known, and the short id in doubt beside that: both have to go before a new terminal is offered.
    expect(
      terminalNote(
        run({
          sight: "unknown",
          unknown_because: "row_unclear: its state is `blocked`, not `done` or `stopped`",
          identity_doubt: "short_id_in_doubt: its row's short id `2db186c2` is not the one the run recorded",
          refused: ALL,
        }),
      ),
    ).toMatch(
      /It is offered again as soon as Claude Code's list shows the session alive or stopped \(.*\), and its short id is beyond doubt \(its row's short id `2db186c2` is not the one the run recorded\); a terminal that is already open stays usable\.$/,
    );
  });

  it("offers nothing that goes by a short id in doubt, and keeps a terminal that is open", () => {
    const of = (over: Partial<RunView>) => actionsFor(task({ status: "running", run: run({ waiting: 1, ...over }) }));
    expect(of({ sight: "idle", identity_doubt: SHARED, refused: ALL })).toEqual(["message", "hold"]);
    expect(of({ sight: "idle", identity_doubt: SHARED, refused: ALL, attached: true })).toEqual(["open", "message", "hold"]);
    // Asleep: a wake goes by the full id, so Deliver now stays; a new terminal and a removal do not.
    const asleep = of({ sight: "no_process", identity_doubt: SHARED, refused: ["open", "remove"] });
    expect(asleep).toContain("deliver_now");
    expect(asleep).not.toContain("open");
    expect(asleep).not.toContain("remove");
    // `claude attach`'s doubt alone takes the terminal and nothing else.
    const named = of({ sight: "idle", identity_doubt: NAMESAKE, refused: ["open"] });
    expect(named).not.toContain("open");
    expect(named).toEqual(expect.arrayContaining(["deliver_now", "stop", "remove"]));
  });
});

describe("what a session was last seen doing", () => {
  it("is said in a word, with what Claude Code's list said beside it", () => {
    expect(sightWords(run({ sight: "working" }))).toEqual({ label: "Working", tone: "primary", detail: null });
    expect(sightWords(run({ sight: "idle" }))).toEqual({ label: "Idle", tone: "neutral", detail: "its turn has ended" });
    expect(sightWords(run({ sight: "waiting", waiting_for: "permission prompt" }))).toEqual({
      label: "Waiting for you",
      tone: "warning",
      detail: "permission prompt",
    });
    expect(sightWords(run({ sight: "waiting" })).detail).toBe("it waits for its user");
    expect(sightWords(run({ sight: "no_process" }))).toEqual({
      label: "Asleep",
      tone: "neutral",
      detail: "it has no process; a message, or opening its terminal, wakes it",
    });
    expect(sightWords(run({ sight: "gone" }))).toEqual({
      label: "Gone",
      tone: "error",
      detail: "Claude Code no longer lists it",
    });
    // Every look writes why it could not tell (see below); with no reason yet, no look has been made.
    expect(sightWords(run({ sight: "unknown" }))).toEqual({
      label: "Not known",
      tone: "warning",
      detail: "bot-hq has not looked at it in Claude Code's list yet",
    });
    expect(sightWords(run({ sight: "napping" }))).toEqual({ label: "napping", tone: "neutral", detail: null });
  });

  it("says that a run has no session yet, whatever its sight says", () => {
    expect(sightWords(run({ session: null, short: null, sight: "unknown" }))).toEqual({
      label: "No session yet",
      tone: "neutral",
      detail: "its start has not been seen to arrive",
    });
  });

  it("reads what the session asks, and passes over what it cannot read", () => {
    const asking = JSON.stringify({
      at: "2026-11-12T01:00:00Z",
      asked: [{ question: "Which name?", options: ["one", "two"] }, { question: "And the colour?" }],
    });
    expect(askingWords(asking)).toEqual([
      { question: "Which name?", options: ["one", "two"] },
      { question: "And the colour?", options: [] },
    ]);
    expect(askingWords(null)).toEqual([]);
    expect(askingWords("not json")).toEqual([]);
    expect(askingWords(JSON.stringify({ asked: "no list" }))).toEqual([]);
    expect(askingWords(JSON.stringify({ asked: [{ options: ["a"] }, 7, null, { question: 3 }] }))).toEqual([]);
    expect(askingWords(JSON.stringify({ asked: [{ question: "Q", options: ["a", 2, null] }] }))).toEqual([
      { question: "Q", options: ["a"] },
    ]);
  });
});

describe("a task's messages, in a line of the list", () => {
  it("counts what waits, what is on its way, and what was never seen to arrive", () => {
    expect(messageNotes(task())).toEqual([]);
    expect(messageNotes(task({ run: run() }))).toEqual([]);
    expect(
      messageNotes(
        task({
          undecided: 2,
          run: run({ waiting: 1, waits_because: "held: the task is on hold", on_their_way: 3, copies: 1 }),
        }),
      ),
    ).toEqual([
      { tone: "neutral", text: "1 message waits (held: the task is on hold)" },
      { tone: "neutral", text: "3 messages have left and are not yet seen to arrive" },
      { tone: "warning", text: "2 messages were never seen to arrive: yours to send again or to drop" },
      { tone: "warning", text: "1 other session was found beside its own" },
    ]);
    expect(messageNotes(task({ run: run({ waiting: 2, on_their_way: 1, copies: 2 }) }))).toEqual([
      { tone: "neutral", text: "2 messages wait" },
      { tone: "neutral", text: "1 message has left and is not yet seen to arrive" },
      { tone: "warning", text: "2 other sessions were found beside its own" },
    ]);
    // Messages of a run that is over are still the user's to decide.
    expect(messageNotes(task({ undecided: 1 }))).toEqual([
      { tone: "warning", text: "1 message was never seen to arrive: yours to send again or to drop" },
    ]);
  });
});

describe("what was begun for a task and is not settled", () => {
  it("says what is under way", () => {
    const t = task({ run: run(), unsettled: [unsettled("stop", "running")] });
    expect(unsettledNotes(t)).toEqual({
      notes: [{ tone: "neutral", text: "A stop is under way." }],
      canGiveUp: false,
      underWay: true,
      earlier: 0,
    });
    for (const [kind, text] of [
      ["start", "A start is under way."],
      ["resume", "A wake of its session is under way."],
      ["deliver_now", "A “deliver now” is under way."],
      ["remove", "A removal is under way."],
      ["release", "What was not settled is being given up."],
      ["mystery", "Something that was begun for the task (mystery) is under way."],
    ]) {
      expect(unsettledNotes(task({ run: run(), unsettled: [unsettled(kind, "running")] })).notes[0].text).toBe(text);
    }
  });

  // An opening stays open on record for as long as its client lives: that is
  // a view that is open, and no trouble. Closing the view is what ends it.
  it("does not count the open view of the task's own run as something unsettled", () => {
    const open = task({ run: run({ attached: true }), unsettled: [unsettled("attach", "running")] });
    expect(unsettledNotes(open)).toEqual({ notes: [], canGiveUp: false, underWay: false, earlier: 0 });
    // Begun, and its client not there yet (or gone, with that not written down yet).
    const opening = task({ run: run({ attached: false }), unsettled: [unsettled("attach", "running")] });
    expect(unsettledNotes(opening)).toEqual({
      notes: [{ tone: "neutral", text: "Its terminal is being opened, or its client's end is being written down." }],
      canGiveUp: false,
      underWay: true,
      earlier: 0,
    });
  });

  it("says what is not known of each, what that keeps from happening, and that it can be given up", () => {
    const words: Record<string, string> = {
      start:
        "A start was begun, and what became of it is not known: its session may still appear. The task is not started a second time meanwhile.",
      resume:
        "A wake of its session was begun, and what became of it is not known: it may still arrive. The session is not woken again meanwhile, and no later message is given to it.",
      deliver_now:
        "A “deliver now” was begun, and what became of it is not known. Nothing is sent to the session meanwhile.",
      stop: "A stop was begun, and what became of it is not known: it may still arrive. Nothing is sent to the session meanwhile.",
      remove:
        "A removal was begun, and what became of it is not known: it may still happen. Nothing is sent to the session meanwhile.",
      attach:
        "Its terminal was opened, and what became of that opening is not known: its client may still arrive. The session is not woken with a message meanwhile, and its terminal is not opened again.",
      mystery: "Something that was begun for the task (mystery) is not settled: what became of it is not known.",
    };
    for (const [kind, text] of Object.entries(words)) {
      // Also while the view is said to be open: an opening that is not known is not an open view.
      const t = task({ run: run({ attached: true }), unsettled: [unsettled(kind, "unknown")] });
      expect(unsettledNotes(t), kind).toEqual({ notes: [{ tone: "warning", text }], canGiveUp: true, underWay: false, earlier: 0 });
    }
    const both = task({ run: run(), unsettled: [unsettled("stop", "running"), unsettled("resume", "unknown")] });
    expect(unsettledNotes(both).notes.map((n) => n.tone)).toEqual(["neutral", "warning"]);
    expect(unsettledNotes(both)).toMatchObject({ canGiveUp: true, underWay: true });
    expect(unsettledNotes(task())).toEqual({ notes: [], canGiveUp: false, underWay: false, earlier: 0 });
  });

  // Finding c4783a84. Giving up acts on the task's run that is not over, and
  // on no other: what an earlier run left unsettled is history, and must
  // neither offer a giving up (it would give up something of the NEW run)
  // nor hide or colour what the new run shows.
  it("counts what an earlier run left unsettled as history, and never as the live run's", () => {
    const t = task({
      status: "running",
      run: run({ id: 2, attached: true }),
      unsettled: [unsettled("attach", "unknown", 1), unsettled("attach", "running", 2)],
    });
    expect(unsettledNotes(t)).toEqual({ notes: [], canGiveUp: false, underWay: false, earlier: 1 });
    expect(actionsFor(t)).not.toContain("give_up");

    // The other way round: an old opening that is still "under way" on record does not pass for
    // the open view of the new run, and the new run's own trouble is still told.
    const mixed = task({
      status: "running",
      run: run({ id: 2, attached: true }),
      unsettled: [unsettled("attach", "running", 1), unsettled("resume", "unknown", 2), unsettled("stop", "unknown", null)],
    });
    expect(unsettledNotes(mixed)).toMatchObject({ canGiveUp: true, underWay: false, earlier: 2 });
    expect(unsettledNotes(mixed).notes).toHaveLength(1);

    // With no run that is not over, everything unsettled is history: there is nothing a giving up could act on.
    const over = task({ status: "running", run: null, unsettled: [unsettled("resume", "unknown", 1)] });
    expect(unsettledNotes(over)).toEqual({ notes: [], canGiveUp: false, underWay: false, earlier: 1 });
    expect(actionsFor(over)).toEqual(["start"]);
  });
});

describe("what a Deliver now is confirmed with", () => {
  it("says that it gives up a settle stop whose outcome is not known, of the live run alone, and that it may otherwise", () => {
    const may = `${DELIVER_NOW_WORDS} ${MAY_GIVE_UP_A_STOP_WORDS}`;
    expect(deliverNowWords(task({ run: run(), unsettled: [] }))).toBe(may);
    expect(deliverNowWords(task({ run: run(), unsettled: [unsettled("stop", "unknown", 1, true)] }))).toBe(`${DELIVER_NOW_WORDS} ${GIVES_UP_A_STOP_WORDS}`);
    // Another stop, one still under way, or one of an earlier run: the stop may still become one.
    expect(deliverNowWords(task({ run: run(), unsettled: [unsettled("stop", "unknown")] }))).toBe(may);
    expect(deliverNowWords(task({ run: run(), unsettled: [unsettled("stop", "running", 1, true)] }))).toBe(may);
    expect(deliverNowWords(task({ run: run(), unsettled: [unsettled("stop", "unknown", 7, true)] }))).toBe(may);
    expect(deliverNowWords(null)).toBe(may);
  });
});

describe("which buttons show", () => {
  it("offers a start only to a task that is agreed, has no session and no problem", () => {
    expect(actionsFor(task({ status: "agreed" }))).toEqual(["start"]);
    // A task that was started before, and whose session is over, can be started again.
    expect(actionsFor(task({ status: "running" }))).toEqual(["start"]);
    expect(actionsFor(task({ status: "idea" }))).toEqual([]);
    expect(actionsFor(task({ status: "done" }))).toEqual([]);
    expect(actionsFor(task({ status: "dropped" }))).toEqual([]);
    expect(actionsFor(task({ status: "agreed", problem: "tasks/0001.md is not a task file" }))).toEqual([]);
    expect(actionsFor(task({ status: "running", run: run() }))).not.toContain("start");
  });

  it("offers a working session its terminal, a message, a hold, a stop and a removal", () => {
    expect(actionsFor(task({ status: "running", run: run({ sight: "working" }) }))).toEqual([
      "open",
      "message",
      "hold",
      "stop",
      "remove",
    ]);
  });

  it("offers “deliver now” only when a message waits and it could go", () => {
    const waiting = (over: Partial<RunView>, t: Partial<TaskView> = {}) =>
      actionsFor(task({ status: "running", run: run({ waiting: 1, ...over }), ...t }));
    expect(waiting({})).toEqual(["open", "message", "deliver_now", "hold", "stop", "remove"]);
    expect(waiting({ waiting: 0 })).not.toContain("deliver_now");
    // While the view is open nothing is sent with a wake: it is said in the view.
    expect(waiting({ attached: true })).not.toContain("deliver_now");
    // A task on hold is sent nothing: the hold is taken off first.
    expect(waiting({}, { hold: true })).not.toContain("deliver_now");
    expect(waiting({ session: null, short: null })).not.toContain("deliver_now");
  });

  it("offers the hold's taking off in the hold's place", () => {
    const held = actionsFor(task({ status: "running", hold: true, run: run() }));
    expect(held).toContain("unhold");
    expect(held).not.toContain("hold");
    // A hold outlives the session it was put on for.
    expect(actionsFor(task({ status: "running", hold: true }))).toEqual(["start", "unhold"]);
    expect(actionsFor(task({ status: "idea" }))).not.toContain("hold");
  });

  it("offers a stop only to a session that may be running, and that bot-hq does not refuse to stop", () => {
    const of = (sight: string, refused: string[] = []) => actionsFor(task({ status: "running", run: run({ sight, refused }) }));
    for (const sight of ["working", "idle", "waiting"]) expect(of(sight), sight).toContain("stop");
    for (const sight of ["no_process", "gone"]) expect(of(sight), sight).not.toContain("stop");
    // Not known now: it may be running, and bot-hq refuses to stop it on that evidence.
    expect(of("unknown", ["deliver_now", "stop", "open"])).not.toContain("stop");
  });

  // A message is for a session: the runner refuses one for a run that has none yet.
  it("offers a run that has no session yet a hold, and nothing of a session's", () => {
    const starting = task({ status: "running", run: run({ session: null, short: null, sight: "unknown" }) });
    expect(actionsFor(starting)).toEqual(["hold"]);
  });

  it("offers to give up only what is not known", () => {
    const of = (list: UnsettledView[]) => actionsFor(task({ status: "running", run: run(), unsettled: list }));
    expect(of([unsettled("resume", "unknown")])).toContain("give_up");
    expect(of([unsettled("stop", "running")])).not.toContain("give_up");
    expect(of([unsettled("attach", "running")])).not.toContain("give_up");
    expect(of([])).not.toContain("give_up");
    // A start that is not known has a run and no session: giving it up is what frees the task.
    const lost = task({
      status: "running",
      run: run({ session: null, short: null }),
      unsettled: [unsettled("start", "unknown")],
    });
    expect(actionsFor(lost)).toEqual(["hold", "give_up"]);
  });

  it("offers every other status, and an idea only while the task has no run that is not over", () => {
    expect(marksFor(task({ status: "idea" }))).toEqual(["agreed", "done", "dropped"]);
    expect(marksFor(task({ status: "agreed" }))).toEqual(["idea", "done", "dropped"]);
    expect(marksFor(task({ status: "running" }))).toEqual(["idea", "agreed", "done", "dropped"]);
    expect(marksFor(task({ status: "dropped" }))).toEqual(["idea", "agreed", "done"]);
    // A status is somebody's word about the task, and a word said by mistake can be taken back:
    // a task marked done while its session remains is reopened without touching the session.
    expect(marksFor(task({ status: "done", run: run() }))).toEqual(["agreed", "dropped"]);
    expect(marksFor(task({ status: "running", run: run() }))).toEqual(["agreed", "done", "dropped"]);
    for (const status of ["idea", "agreed", "running", "done", "dropped"]) {
      expect(ideaNote(task({ status }))).toBeNull();
    }
  });

  it("does not offer an idea while the task has a run that is not over, whatever its session was seen doing", () => {
    for (const sight of ["working", "idle", "waiting", "no_process", "gone", "unknown"]) {
      for (const status of ["agreed", "running", "done", "dropped"]) {
        const live = task({ status, run: run({ sight }) });
        expect(marksFor(live)).not.toContain("idea");
        // A session that is gone never gets over by itself: the button that ends its run is named.
        expect(ideaNote(live)).toMatch(
          sight === "gone" ? /^Back to an idea is offered once the task's run is over\. .*“Remove its session…” ends the run/ : /^Back to an idea is offered once its session is over/,
        );
      }
    }
    // Not where that button is not offered.
    expect(ideaNote(task({ status: "done", run: run({ sight: "gone", refused: ["remove"] }) }))).not.toMatch(/Remove/);
    // A start that was never seen to arrive keeps its run all the same.
    expect(marksFor(task({ status: "running", run: run({ session: null, short: null }) }))).toEqual(["agreed", "done", "dropped"]);
    // An idea already, from before: put right by an ordinary mark, and not started again from here.
    const stranded = task({ status: "idea", run: run({ sight: "idle" }) });
    expect(marksFor(stranded)).toEqual(["agreed", "done", "dropped"]);
    expect(actionsFor(stranded)).not.toContain("start");
    expect(ideaNote(stranded)).toMatch(/mark it agreed, done or dropped/);
    expect(ideaNote(task({ status: "idea", run: run({ sight: "gone" }) }))).toMatch(/not started again\. .*“Remove its session…” ends the run/);
  });

  it("says what a removal does with the worktree: gone with the session, kept with one that is gone already", () => {
    expect(removeWords(run({ sight: "idle" }))).toMatch(/^Its session is removed from Claude Code, with its worktree/);
    expect(removeWords(run({ sight: "gone" }))).toMatch(/no longer lists this session.*its worktree stays where it is/);
    const codex = { thread: "t" } as NonNullable<RunView["codex"]>;
    expect(removeWords(run({ sight: "idle", codex }))).toMatch(/worktree is removed and its branch kept/);
    expect(notReportedWords({ ended_at: null, codex })).toBe("bot-hq does not record this for a Codex run");
  });
});

describe("a message, in its place in line", () => {
  it("says where it stands and what can be done with it", () => {
    expect(messageWords(message({ state: "queued" }), false)).toEqual({
      label: "Waits",
      tone: "neutral",
      detail: null,
      sendAgain: false,
      drop: true,
      reuse: false,
    });
    expect(messageWords(message({ state: "claimed", route: "resume" }), false)).toEqual({
      label: "On its way",
      tone: "primary",
      detail: "it left with a wake and is not yet seen to arrive",
      sendAgain: false,
      drop: false,
      reuse: false,
    });
    expect(messageWords(message({ state: "claimed", route: "turn_end" }), false).detail).toBe(
      "it left at the end of a turn and is not yet seen to arrive",
    );
    expect(messageWords(message({ state: "claimed", route: null }), false).detail).toBe(
      "it left and is not yet seen to arrive",
    );
    expect(messageWords(message({ state: "accepted" }), false)).toMatchObject({
      label: "Arrived",
      tone: "success",
      sendAgain: false,
      drop: false,
    });
    expect(messageWords(message({ state: "uncertain" }), false)).toEqual({
      label: "Never seen to arrive",
      tone: "warning",
      detail: "it left, and its arrival was never seen",
      sendAgain: true,
      drop: true,
      reuse: false,
    });
    // A message of bot-hq's own that never left is said as taken back, not as dropped by somebody.
    expect(messageWords(message({ state: "cancelled", from: "bot-hq" }), false)).toMatchObject({ label: "Taken back", tone: "neutral", sendAgain: false, drop: false });
    expect(fromWord("bot-hq")).toBe("bot-hq itself");
    expect(messageWords(message({ state: "cancelled" }), false)).toMatchObject({
      label: "Dropped",
      tone: "neutral",
      sendAgain: false,
      drop: false,
    });
    expect(messageWords(message({ state: "lost" }), false)).toMatchObject({ label: "lost", sendAgain: false, drop: false });
  });

  it("says who a message is from", () => {
    expect([fromWord("user"), fromWord("driver"), fromWord("somebody")]).toEqual(["You", "The Driver", "somebody"]);
  });

  // What was asked for a task names who asked. A delivery that bot-hq tried by itself, for a
  // message that waited, was asked for by nobody: it is on record under the message's sender,
  // and is told as bot-hq's own try, never as that sender's "Deliver now".
  it("tells a delivery that bot-hq tried by itself from one that was asked for", () => {
    const op = (over: Partial<OpView>): OpView => ({ id: 1, kind: "deliver_now", by: "user", state: "failed", outcome: "not_attempted: left alone", trigger: null, run: 2, started_at: null, finished_at: null, ...over });
    expect(opWords(op({}))).toEqual({ what: "deliver_now", by: "You" });
    expect(opWords(op({ by: "driver", kind: "start" }))).toEqual({ what: "start", by: "The Driver" });
    expect(opWords(op({ trigger: "at_rest" }))).toEqual({ what: "delivery at rest, tried by bot-hq itself", by: "for your message" });
    expect(opWords(op({ trigger: "at_rest", by: "driver" }))).toEqual({ what: "delivery at rest, tried by bot-hq itself", by: "for the Driver's message" });
    // A stop bot-hq made by itself to make room for a start that waited, asked for by nobody.
    expect(opWords(op({ kind: "stop", trigger: "make_room" }))).toEqual({ what: "stop to make room for a waiting start, tried by bot-hq itself", by: "for your start" });
    expect(opWords(op({ kind: "stop", trigger: "make_room", by: "driver" }))).toEqual({ what: "stop to make room for a waiting start, tried by bot-hq itself", by: "for the Driver's start" });
    // What set it going is said as it is recorded when it is nothing this window knows.
    expect(opWords(op({ trigger: "something_new" }))).toEqual({ what: "deliver_now (set going by: something_new)", by: "You" });
  });

  // What a run's start asked Claude Code for is said as requested, field by field: a field the
  // start left out is said to be left out, and a start that saved nothing is said to have saved
  // nothing. No model or effort is ever made up for it.
  it("says what a run's start requested, and only that", () => {
    expect(requestedWords({ model: "opus", effort: "high" })).toEqual({ model: "opus", effort: "high", recorded: true });
    expect(requestedWords({ model: "opus", effort: null })).toEqual({ model: "opus", effort: "none requested", recorded: true });
    expect(requestedWords({ model: null, effort: "low" })).toEqual({ model: "none requested", effort: "low", recorded: true });
    expect(requestedWords({ model: null, effort: null })).toEqual({ model: "none requested", effort: "none requested", recorded: true });
    expect(requestedWords(null)).toEqual({ model: "not recorded", effort: "not recorded", recorded: false });
  });

  // What a run's session reported running on is its own record's word, with the time of the reply
  // that said it. Until its record has shown one, nothing is reported; a reply that named no
  // effort reports none.
  it("says what a run's session reported running on, from its own record", () => {
    expect(reportedWords({ model_seen: "claude-haiku-5-5", effort_seen: "max", model_seen_at: "2026-12-02T10:01:00.000Z" })).toEqual({
      model: "claude-haiku-5-5",
      effort: "max",
      at: "2026-12-02T10:01:00.000Z",
    });
    expect(reportedWords({ model_seen: "claude-opus-5-5", effort_seen: null, model_seen_at: "2026-12-02T10:05:00.000Z" })).toEqual({
      model: "claude-opus-5-5",
      effort: "none reported",
      at: "2026-12-02T10:05:00.000Z",
    });
    expect(reportedWords({})).toBeNull();
    expect(reportedWords({ model_seen: null, effort_seen: "max", model_seen_at: null })).toBeNull();
    // What is said while nothing was reported: not yet, or, of a run that is over, none.
    expect(notReportedWords({ ended_at: null })).toBe("not yet: read from its record once it has answered");
    expect(notReportedWords({ ended_at: "2026-12-02T11:00:00Z" })).toBe("none read from its record");
  });

  // The board's one line: what the run holds of what its start requested, beside what its session
  // reported. A run that holds no request (its start named none, or it began before runs held
  // them) shows only what was reported; a run with neither has no line. Nothing compares the two.
  it("puts what a run holds of its start's request beside what its session reported", () => {
    const seen = { model_seen: "claude-haiku-5-5", effort_seen: "max", model_seen_at: "2026-12-02T10:01:00.000Z" };
    expect(modelWords({ model_label: "Builder", model_asked: "opus", effort_asked: "low", ...seen, ended_at: null })).toEqual({
      requested: "row Builder · model opus · effort low",
      reported: "model claude-haiku-5-5 · effort max",
      at: "2026-12-02T10:01:00.000Z",
    });
    expect(modelWords({ model_asked: "opus", ended_at: null })).toEqual({
      requested: "model opus · effort none requested",
      reported: "not yet: read from its record once it has answered",
      at: null,
    });
    expect(modelWords({ effort_asked: "high", ended_at: "2026-12-02T11:00:00Z" })).toEqual({
      requested: "model none requested · effort high",
      reported: "none read from its record",
      at: null,
    });
    expect(modelWords({ ...seen, effort_seen: null, ended_at: null })).toEqual({
      requested: null,
      reported: "model claude-haiku-5-5 · effort none reported",
      at: "2026-12-02T10:01:00.000Z",
    });
    expect(modelWords({ ended_at: null })).toBeNull();
    expect(modelWords({ model_label: null, model_asked: null, effort_asked: null, model_seen: null, effort_seen: null, model_seen_at: null, ended_at: null })).toBeNull();
  });

  // Nobody sends a message on for a run that is over.
  it("says of a run that is over what its messages can still be used for", () => {
    expect(messageWords(message({ state: "queued" }), true)).toEqual({
      label: "Never left",
      tone: "warning",
      detail: "its run was over before it could go",
      sendAgain: false,
      drop: true,
      reuse: true,
    });
    expect(messageWords(message({ state: "uncertain" }), true)).toEqual({
      label: "Never seen to arrive",
      tone: "warning",
      detail: "it left, and its arrival was never seen; its run is over",
      sendAgain: true,
      drop: true,
      reuse: false,
    });
    expect(messageWords(message({ state: "accepted" }), true)).toMatchObject({ sendAgain: false, drop: false, reuse: false });
  });
});

describe("failureOf — a refusal, or not known", () => {
  it("takes only the backend's own refusals as proof that nothing was done", () => {
    expect(failureOf({ kind: "Conflict", message: "the rule changed since it was read: nothing was saved." })).toEqual({
      sure: true,
      words: "the rule changed since it was read: nothing was saved.",
    });
    expect(failureOf({ kind: "Validation", message: "a limit is a whole number from 1 to 12" })).toMatchObject({ sure: true });
  });

  it("calls everything else not known: a lost answer is no proof that nothing was done", () => {
    for (const lost of [{ kind: "Internal", message: "the area went away before it answered" }, { kind: "DbError", message: "the database is busy" }, new Error("IPC channel closed"), "a string", undefined]) {
      expect(failureOf(lost).sure, String(lost)).toBe(false);
    }
    expect(failureOf(new Error("IPC channel closed")).words).toBe("IPC channel closed");
    expect(failureOf({ kind: "Internal", message: "it broke" }).words).toBe("it broke");
  });
});

describe("what a command answered with", () => {
  it("shows a report's state, its code and its words as they are", () => {
    expect(describeReport("Stop", report("succeeded", "stopped", "session 2db186c2 was stopped."))).toEqual({
      tone: "success",
      headline: "Stop: done",
      code: "stopped",
      lines: ["session 2db186c2 was stopped."],
    });
    // `failed` promises nothing about what was left: the words say it.
    expect(describeReport("Stop", report("failed", "not_run", "the stop could not be run. The task is on hold."))).toEqual({
      tone: "error",
      headline: "Stop: not done",
      code: "not_run",
      lines: ["the stop could not be run. The task is on hold."],
    });
    expect(describeReport("Remove", report("unknown", "outcome_unknown", "whether it was removed is not known"))).toMatchObject({
      tone: "warning",
      headline: "Remove: not known",
    });
    expect(describeReport("Deliver now", report("nothing", "held", "the task is on hold"))).toMatchObject({
      tone: "neutral",
      headline: "Deliver now: nothing was done",
    });
    expect(describeReport("Stop", report("odd", "x", "y"))).toMatchObject({ tone: "neutral", headline: "Stop: odd" });
  });

  const written: LogLineView = { written: true, account: "wrote tasks/0001.md (snapshot 1a2b3c4)", why_not: null, warning: null };

  it("says of a start what was started, what was noted, and what was left over", () => {
    expect(
      describeStarted({
        report: report("succeeded", "started", "session 2db186c2 was started."),
        log: written,
        left_over: "a client of the last session has not ended",
        request: null,
      }),
    ).toEqual({
      tone: "success",
      headline: "Start: done",
      code: "started",
      lines: [
        "session 2db186c2 was started.",
        "The task's log: wrote tasks/0001.md (snapshot 1a2b3c4)",
        "a client of the last session has not ended",
      ],
    });
    // No start, no line.
    expect(describeStarted({ report: report("failed", "not_agreed", "task 1 is `idea`"), log: null, left_over: null, request: null }).lines).toEqual([
      "task 1 is `idea`",
    ]);
  });

  it("says when a line for the task's log was not written, and that it is not tried again", () => {
    const lost: LogLineView = { written: false, account: null, why_not: "the library could not be written", warning: null };
    const started = describeStarted({ report: report("succeeded", "started", "started."), log: lost, left_over: null, request: null });
    expect(started.lines).toEqual([
      "started.",
      "The line for the task's log was NOT written: the library could not be written. It is not tried again by itself: a write that broke off may have landed.",
    ]);
    // What was done is done: the start is not made to look failed, but the answer is not all green.
    expect(started.tone).toBe("warning");
  });

  it("passes the library's own account of a write on, with its warning", () => {
    const warned: LogLineView = {
      written: true,
      account: "written but NOT indexed: tasks/0001.md",
      why_not: null,
      warning: "It is saved. A search of the library may be stale; do not save it a second time.",
    };
    expect(describeMarked({ status: "done", log: warned, unarchived: false, session: null })).toEqual({
      tone: "warning",
      headline: "The task is done now",
      code: null,
      lines: [
        "The task's log: written but NOT indexed: tasks/0001.md",
        "It is saved. A search of the library may be stale; do not save it a second time.",
      ],
    });
    expect(describeMarked({ status: "agreed", log: written, unarchived: false, session: null })).toMatchObject({ tone: "success", headline: "The task is agreed now" });
    expect(describeMarked({ status: "idea", log: null, unarchived: false, session: null })).toEqual({
      tone: "neutral",
      headline: "The task is an idea already",
      code: null,
      lines: ["Nothing was changed, and nothing was noted."],
    });
    expect(
      describeCreated({ task: 4, number: 7, path: "tasks/0007-x.md", account: "wrote tasks/0007-x.md (snapshot 9f8e7d6)", warning: null }),
    ).toEqual({
      tone: "success",
      headline: "Task 7 was made, as an idea",
      code: null,
      lines: ["wrote tasks/0007-x.md (snapshot 9f8e7d6)"],
    });
    expect(
      describeCreated({ task: 4, number: 7, path: "tasks/0007-x.md", account: "written but NOT indexed", warning: "Have the library read again." }),
    ).toMatchObject({ tone: "warning", lines: ["written but NOT indexed", "Have the library read again."] });
  });

  it("says that a message is saved, whatever became of sending it on", () => {
    expect(describeFollowUp({ tag: "bhq-fu-aaaa", report: report("succeeded", "woke", "the session was woken with it.") })).toEqual({
      tone: "success",
      headline: "The message is saved (bhq-fu-aaaa)",
      code: "woke",
      lines: ["Sending it on: done. the session was woken with it."],
    });
    expect(describeFollowUp({ tag: "bhq-fu-aaaa", report: report("nothing", "session_alive", "it goes at the session's next turn end") })).toMatchObject({
      tone: "neutral",
      lines: ["Sending it on: nothing was done. it goes at the session's next turn end"],
    });
    const lost = describeFollowUp({ tag: "bhq-fu-aaaa", report: report("unknown", "saved_not_sent_on", "it is not known whether it went") });
    expect(lost.tone).toBe("warning");
    expect(lost.headline).toBe("The message is saved (bhq-fu-aaaa)");
    expect(lost.lines).toEqual([
      "Sending it on: not known. it is not known whether it went",
      "It is saved under that name: do not send it a second time.",
    ]);
    // Also when sending it on failed: the message is saved, so this is a warning and no error.
    const failed = describeFollowUp({ tag: "t", report: report("failed", "copy_started", "a copy was started") });
    expect(failed.tone).toBe("warning");
    expect(failed.lines).toEqual([
      "Sending it on: not done. a copy was started",
      "It is saved under that name: do not send it a second time.",
    ]);
  });

  it("says what sending again came to", () => {
    expect(
      describeSentAgain({ outcome: "queued", tag: "bhq-fu-bbbb", report: report("nothing", "session_alive", "it goes at the next turn end") }),
    ).toEqual({
      tone: "neutral",
      headline: "Sent again: it waits as bhq-fu-bbbb, in the old message's place",
      code: "session_alive",
      lines: [
        "Sending it on: nothing was done. it goes at the next turn end",
        "A wake that carried the old message and was given up can still arrive: the session may then be told the same thing twice.",
      ],
    });
    // The new message is saved whatever became of sending it on.
    const lost = describeSentAgain({
      outcome: "queued",
      tag: "bhq-fu-bbbb",
      report: report("unknown", "saved_not_sent_on", "it is not known whether it went"),
    });
    expect(lost.tone).toBe("warning");
    expect(lost.lines).toEqual([
      "Sending it on: not known. it is not known whether it went",
      "It is saved under that name: do not send it a second time.",
      "A wake that carried the old message and was given up can still arrive: the session may then be told the same thing twice.",
    ]);
    expect(describeSentAgain({ outcome: "run_over", text: "x" }, false).lines).toEqual([
      "Nothing was queued, and the task has no session now to write a new message to. Its text stays with the message it was.",
    ]);
    expect(describeSentAgain({ outcome: "run_over", text: "Also update the README." })).toEqual({
      tone: "warning",
      headline: "Not sent again: the run it was for is over",
      code: null,
      lines: ["Nothing was queued. Its text is in the message box, for a new message to the session the task has now."],
    });
  });

  it("says what a hold, and its taking off, mean for the task's messages", () => {
    expect(describeHold(true)).toEqual({
      tone: "success",
      headline: "The task is on hold",
      code: null,
      lines: ["None of its messages is delivered until you take the hold off."],
    });
    expect(describeHold(false)).toEqual({
      tone: "success",
      headline: "The hold is off",
      code: null,
      lines: ["Its messages are delivered again."],
    });
  });

  it("says what a drop, a close and a look came to", () => {
    expect(describeCancel(true)).toMatchObject({ tone: "success", headline: "The message was dropped" });
    expect(describeCancel(false)).toEqual({
      tone: "neutral",
      headline: "Nothing was dropped",
      code: null,
      lines: ["The message has left, has arrived, or was dropped before."],
    });
    expect(describeViewClose(true)).toMatchObject({ tone: "success", headline: "The terminal was closed" });
    expect(describeViewClose(false)).toEqual({
      tone: "neutral",
      headline: "Nothing was closed",
      code: null,
      lines: ["That view was not the task's newest any more."],
    });
    expect(describeLook({ problems: [], complete: true })).toEqual({
      tone: "success",
      headline: "The task files were looked at",
      code: null,
      lines: ["Every file under tasks/ was read, and none has a problem."],
    });
    // A look that was not whole is no "all well", also when it found no problem.
    expect(describeLook({ problems: [], complete: false })).toEqual({
      tone: "warning",
      headline: "The task files were looked at",
      code: null,
      lines: ["Not every file under tasks/ could be read: nothing is said to be gone, and no problem is cleared."],
    });
    expect(
      describeLook({ problems: [{ path: "tasks/0003-x.md", why: "it has no `## Brief`" }], complete: false }),
    ).toEqual({
      tone: "warning",
      headline: "The task files were looked at",
      code: null,
      lines: [
        "Not every file under tasks/ could be read: nothing is said to be gone, and no problem is cleared.",
        "tasks/0003-x.md: it has no `## Brief`",
      ],
    });
  });

  it("finds the word Claude Code asks for before it throws work away", () => {
    const refusal =
      "kept 2db186c2 — its worktree is still at “/x/a-task”\n  1 unpushed commit on “a-task”. It exists on no remote, so deleting the worktree would lose it.\n  push it and run 'claude rm 2db186c2' again, or discard the worktree and its commits: claude rm 2db186c2 --discard-unpushed abc1234@a-task\n";
    expect(discardWord(refusal)).toBe("abc1234@a-task");
    expect(discardWord("kept 56898fcb — The worktree has uncommitted changes. Deleting it would lose them.")).toBeNull();
    expect(discardWord("claude rm 2db186c2 --discard-unpushed")).toBeNull();
  });
});

describe("where the planner stands", () => {
  const ready: NativeHealthView = {
    standing: "ready",
    note: null,
    watcher: { looked_at: "2026-11-12T01:00:00Z", list_readable: true, trouble: null },
    library_push: null,
    late_end: null,
  };

  it("says nothing while all is well", () => {
    expect(healthNotice(ready)).toBeNull();
    expect(healthNotice({ ...ready, watcher: { looked_at: null, list_readable: null, trouble: null } })).toBeNull();
  });

  it("says that it is starting, not available, or closing, with why", () => {
    expect(healthNotice({ ...ready, standing: "starting", watcher: null })).toEqual({
      tone: "neutral",
      headline: "The planner is starting",
      code: null,
      lines: [],
    });
    expect(
      healthNotice({ ...ready, standing: "unavailable", note: "its database could not be opened", watcher: null }),
    ).toEqual({
      tone: "error",
      headline: "The planner is not available in this run of the app",
      code: null,
      lines: ["its database could not be opened"],
    });
    expect(healthNotice({ ...ready, standing: "closing", watcher: null })).toMatchObject({ headline: "The app is closing" });
    expect(healthNotice({ ...ready, standing: "closed", note: "it ended whole", watcher: null })).toMatchObject({
      headline: "The planner is closed",
      lines: ["it ended whole"],
    });
    expect(healthNotice({ ...ready, standing: "odd", watcher: null })).toMatchObject({ headline: "The planner is odd" });
  });

  it("says when the watcher could not look", () => {
    expect(healthNotice({ ...ready, watcher: { looked_at: null, list_readable: false, trouble: null } })).toEqual({
      tone: "warning",
      headline: "What the sessions are doing may be out of date",
      code: null,
      lines: ["Claude Code's list of sessions could not be read at the last look."],
    });
    expect(
      healthNotice({ ...ready, late_end: "an earlier end left a client running", watcher: { looked_at: null, list_readable: true, trouble: "the watcher's last look failed: database is locked" } }),
    ).toEqual({
      tone: "warning",
      headline: "What the sessions are doing may be out of date",
      code: null,
      lines: ["the watcher's last look failed: database is locked", "an earlier end left a client running"],
    });
  });

  it("says what the whole library's last push came to, and that none is not “all pushed”", () => {
    expect(pushWords(null)).toEqual({
      tone: "neutral",
      text: "No push of the library has been tried in this run of the app. That does not say that everything is pushed.",
      at: null,
      summary: null,
    });
    const push = (kind: string): LibraryPushView => ({ at: "2026-11-12T01:10:00Z", kind, summary: "main -> main" });
    expect(pushWords(push("pushed"))).toEqual({
      tone: "success",
      text: "The library's last push went through.",
      at: "2026-11-12T01:10:00Z",
      summary: "main -> main",
    });
    expect(pushWords(push("up_to_date"))).toMatchObject({ tone: "success", text: "At the library's last push its remote had everything already." });
    expect(pushWords(push("no_remote"))).toMatchObject({ tone: "neutral", text: "The library is kept on this computer only: it has no remote to push to." });
    expect(pushWords(push("refused"))).toMatchObject({
      tone: "error",
      text: "The library's last push was refused: a credential-shaped file is tracked in it.",
    });
    expect(pushWords(push("failed"))).toMatchObject({ tone: "error", text: "The library's last push failed." });
    expect(pushWords(push("broke"))).toMatchObject({ tone: "warning", text: "What became of the library's last push is not known." });
    expect(pushWords(push("odd"))).toMatchObject({ tone: "neutral", text: "The library's last push: odd." });
    expect(pushWords({ at: "x", kind: "pushed", summary: "" }).summary).toBeNull();
  });

  it("says of a paused project only what the last look saw, and what a pause and a resume came to", () => {
    const paused = { paused_at: "2026-11-24T13:40:00.000Z", paused_by: "user", alive: 0, untold: 0, to_continue: 0 };
    expect(pauseNote({ ...paused, paused_at: null })).toBeNull();
    expect(pauseNote(paused)).toEqual({
      tone: "neutral",
      text:
        "Paused since 2026-11-24T13:40:00.000Z by you: nothing in it is started, woken or sent anything. " +
        "Every session of its tasks was seen with no process at bot-hq's last look (its native tasks only: not classic sessions).",
    });
    // Never called quiet while a session is seen alive, or cannot be told of.
    const alive = pauseNote({ ...paused, paused_by: "driver", alive: 1, untold: 2, to_continue: 2 })!;
    expect(alive.tone).toBe("warning");
    expect(alive.text).toMatch(/by the Driver: .* 1 session of its tasks is still seen alive: it is not quiet\. Pause it again to stop what is left\. 2 interrupted sessions are continued when it is resumed\.$/);
    const untold = pauseNote({ ...paused, paused_by: "user:all", untold: 1, to_continue: 1 })!;
    expect(untold.tone).toBe("warning");
    expect(untold.text).toMatch(/by you, with every project: .* of 1 session Claude Code's list does not tell: it is not confirmed quiet\. 1 interrupted session is continued when it is resumed\.$/);
    expect(PAUSE_WORDS).toMatch(/ends commands the sessions have running/);
    expect(PAUSE_WORDS).toMatch(/native tasks only: not classic sessions\.$/);
    expect(PAUSE_ALL_WORDS).toMatch(/^Every enabled project is paused \(one that is paused already keeps its own pause, and is looked at again\): Every session of their tasks/);

    const session = (number: number, outcome: string, resumes: boolean, text: string) => ({ task: number, number, outcome, resumes, text });
    const view = { project: "pilot", paused_at: "t", paused_by: "user", newly: true, quiet: true, sessions: [session(1, "stopped", true, "stopped (it was working); it is continued when the project is resumed."), session(2, "no_process", false, "it has no process")] };
    expect(describePause(view)).toEqual({
      tone: "success",
      headline: "pilot is paused: every session of its tasks was seen stopped",
      code: null,
      lines: [
        "Task 1: stopped (it was working); it is continued when the project is resumed.",
        "Task 2: it has no process",
        "That is of this project's native tasks only. Classic sessions are not part of it.",
      ],
    });
    const unsure = describePause({ ...view, quiet: false, sessions: [session(3, "not_confirmed", true, "session 2db186c2 was told to stop for the project's pause; its stopped state could not be confirmed.")] });
    expect(unsure.tone).toBe("warning");
    expect(unsure.headline).toBe("pilot is paused, but not every session of its tasks is confirmed stopped");
    expect(unsure.lines[0]).toMatch(/^Task 3: session 2db186c2 was told to stop/);
    expect(describePause({ ...view, sessions: [] }).lines[0]).toBe("None of its tasks has a session that is not over.");

    expect(describeResume({ project: "pilot", resumed: true, why: null, continued: [1, 3], kept: [] })).toEqual({
      tone: "success",
      headline: "pilot is resumed",
      code: null,
      lines: ["Continued with a message of bot-hq's own: task 1, task 3."],
    });
    const kept = describeResume({ project: "pilot", resumed: true, why: null, continued: [], kept: [{ number: 2, why: "resume_owed: a pause interrupted this session, and it is not continued yet: Claude Code's list of sessions could not be read" }] });
    expect(kept.tone).toBe("warning");
    expect(kept.lines).toEqual(["Task 2 was interrupted and is not continued yet; bot-hq asks again by itself. resume_owed: a pause interrupted this session, and it is not continued yet: Claude Code's list of sessions could not be read"]);
    expect(describeResume({ project: "pilot", resumed: true, why: null, continued: [], kept: [] }).lines[0]).toMatch(/^No session had been interrupted/);
    expect(describeResume({ project: "pilot", resumed: false, why: "paused_by_itself", continued: [], kept: [] })).toMatchObject({ tone: "neutral", code: "paused_by_itself" });
    expect(describeResume({ project: "pilot", resumed: false, why: "not_paused", continued: [], kept: [] }).lines).toEqual(["It is not paused."]);
  });

  it("counts a project's tasks, and only the sessions seen with a process", () => {
    const project = { project: "pilot", user_repo: "/r", checkout_path: "/c", remote_url: "u", git_rule: null, max_running: 2, tasks: 3, running: 1, archived: 0, paused_at: null, paused_by: null, alive: 0, untold: 0, to_continue: 0 };
    // A finished task's session that only sleeps is a run not over, and nothing that runs.
    expect(projectCounts(project)).toBe("3 tasks · no session seen running · at most 2 at a time");
    expect(projectCounts({ ...project, tasks: 1, alive: 1, max_running: 1 })).toBe(
      "1 task · 1 session seen running · at most 1 at a time",
    );
  });

  it("reads a limit only from a whole number from 1 to 12", () => {
    expect(["1", "2", "12", " 7 ", "07"].map(limitOf)).toEqual([1, 2, 12, 7, 7]);
    for (const not of ["", " ", "0", "13", "100", "9".repeat(400), "-1", "+3", "2.5", "2.0", "1e1", "0x2", "two", "3 4", "٣"]) {
      expect(limitOf(not), JSON.stringify(not)).toBeNull();
    }
  });
});

describe("whether a task's terminal has ended", () => {
  // Advisory b36dd193: a reading counts by WHEN IT WAS ASKED FOR, never by
  // when it came back or by how much time has passed.
  it("orders what is asked for, one after the other", () => {
    const first = tick();
    const second = tick();
    expect(second).toBeGreaterThan(first);
  });

  const opening = { run: 7, at: 10 };

  it("is not said from a reading that was asked for before the opening answered, however late it comes back", () => {
    expect(viewHasEnded(opening, { issued: 9, run: 7, attached: false })).toBe(false);
    expect(viewHasEnded(opening, { issued: 10, run: 7, attached: false })).toBe(false);
    // Also not when it shows another run, or none: it may be from before the task was started.
    expect(viewHasEnded(opening, { issued: 9, run: null, attached: false })).toBe(false);
    expect(viewHasEnded(opening, { issued: 9, run: 6, attached: true })).toBe(false);
  });

  it("is not said of a view that a later reading shows open", () => {
    expect(viewHasEnded(opening, { issued: 11, run: 7, attached: true })).toBe(false);
  });

  // A client that ended at once is never seen open: a reading asked for after
  // the opening says so without any waiting.
  it("is said as soon as a reading asked for after the opening shows the view closed", () => {
    expect(viewHasEnded(opening, { issued: 11, run: 7, attached: false })).toBe(true);
  });

  it("is said when the task's run is another one by then, or over", () => {
    expect(viewHasEnded(opening, { issued: 11, run: 8, attached: true })).toBe(true);
    expect(viewHasEnded(opening, { issued: 11, run: null, attached: false })).toBe(true);
  });

  // An older reading that comes back after a newer one changes nothing: each is judged by its own
  // asking, so the answer follows whichever reading is shown.
  it("gives the same answer for a reading whenever it comes back", () => {
    const before = { issued: 9, run: 7, attached: false };
    const after = { issued: 12, run: 7, attached: true };
    expect([viewHasEnded(opening, after), viewHasEnded(opening, before), viewHasEnded(opening, after)]).toEqual([false, false, false]);
  });
});

describe("the archive", () => {
  const archivedTask = task({ id: 2, number: 2, status: "done", archived_at: "2026-11-12T03:00:00Z", archived_by: "driver" });
  const doneTask = task({ id: 3, number: 3, status: "done" });

  it("puts archived tasks on a shelf of their own, and the default shelf is the rest", () => {
    const all = [task({ id: 1 }), archivedTask, doneTask];
    expect(tasksOn(all, "current").map((t) => t.id)).toEqual([1, 3]);
    expect(tasksOn(all, "archived").map((t) => t.id)).toEqual([2]);
    expect([shelfOf(null), shelfOf(""), shelfOf("anything"), shelfOf("archived")]).toEqual(["current", "current", "current", "archived"]);
  });

  it("offers Archive for a done task that is not archived, and for nothing else", () => {
    expect(canArchive(doneTask)).toBe(true);
    expect(canArchive(archivedTask)).toBe(false);
    for (const status of ["idea", "agreed", "running", "dropped"]) expect(canArchive(task({ status }))).toBe(false);
    // A session that goes on is no reason not to: archiving stops nothing.
    expect(canArchive(task({ status: "done", run: run() }))).toBe(true);
  });

  it("says who archived, and each line of the history", () => {
    expect([archivedBy(archivedTask), archivedBy({ archived_by: "user" }), archivedBy({ archived_by: null })]).toEqual(["the Driver", "you", "nobody on record"]);
    expect(archiveEventWords({ id: 1, action: "archived", by: "user", status: "done", at: "t" })).toBe("Archived · by you · done");
    expect(archiveEventWords({ id: 2, action: "restored", by: "driver", status: "done", at: "t" })).toBe("Restored · by the Driver · done");
    expect(archiveEventWords({ id: 3, action: "reopened", by: "driver", status: "running", at: "t" })).toBe("Taken out of the archive by a status · by the Driver · in progress");
    expect(archiveEventWords({ id: 4, action: "odd", by: null, status: null, at: "t" })).toBe("odd · by nobody on record");
  });

  it("tells each outcome in its word, with bot-hq's own words beside it", () => {
    const shelved = (code: string, changed: boolean) => ({ task: 3, code, changed, number: 3, status: "done", archived_at: null, archived_by: null, text: `said: ${code}` });
    expect(describeShelved(shelved("archived", true))).toEqual({ tone: "success", headline: "The task is archived", code: "archived", lines: ["said: archived"] });
    expect(describeShelved(shelved("already_archived", false))).toMatchObject({ tone: "neutral", headline: "The task was archived already" });
    expect(describeShelved(shelved("restored", true))).toMatchObject({ tone: "success", headline: "The task is restored" });
    expect(describeShelved(shelved("not_archived", false))).toMatchObject({ tone: "neutral", headline: "The task is not archived" });
    expect(describeShelved(shelved("not_done", false))).toMatchObject({ tone: "error", headline: "The task was not archived", lines: ["said: not_done"] });
    expect(describeShelved(shelved("no_such_task", false))).toMatchObject({ tone: "error", headline: "There is no such task in this project" });
    expect(describeShelved(shelved("new_word", false))).toMatchObject({ tone: "neutral", headline: "new_word", code: "new_word" });
  });

  it("says what became of a dropped task's session beside the mark", () => {
    const written: LogLineView = { written: true, account: "wrote tasks/0003.md", why_not: null, warning: null };
    expect(describeMarked({ status: "dropped", log: written, unarchived: false, session: "session 2db186c2 was stopped because its task was dropped." })).toEqual({
      tone: "success",
      headline: "The task is dropped now",
      code: null,
      lines: ["The task's log: wrote tasks/0003.md", "Its session: session 2db186c2 was stopped because its task was dropped."],
    });
  });

  it("says when a mark took a task out of the archive, and counts the archive with the project", () => {
    const written: LogLineView = { written: true, account: "wrote tasks/0003.md", why_not: null, warning: null };
    expect(describeMarked({ status: "agreed", log: written, unarchived: true, session: null }).lines).toEqual([
      "It is no longer archived: only a done task stays in the archive.",
      "The task's log: wrote tasks/0003.md",
    ]);
    const project = { project: "pilot", user_repo: "/r", checkout_path: "/c", remote_url: "u", git_rule: null, max_running: 2, tasks: 5, running: 1, archived: 2, paused_at: null, paused_by: null, alive: 0, untold: 0, to_continue: 0 };
    expect(projectCounts(project)).toBe("5 tasks (2 archived) · no session seen running · at most 2 at a time");
  });
});

function request(over: Partial<StartRequestView> = {}): StartRequestView {
  return {
    id: 5,
    task: 10,
    by: "user",
    state: "pending",
    model: null,
    effort: null,
    waits_because: "at_capacity",
    wait_text: "2 tasks of `pilot` are running; its limit is 2",
    checks: 1,
    next_check_at: "2026-11-12T01:00:30Z",
    request_op: 4,
    claim_op: null,
    outcome: null,
    outcome_text: null,
    cancelled_by: null,
    created_at: "2026-11-12T01:00:00Z",
    claimed_at: null,
    ended_at: null,
    room_stops: [],
    ...over,
  };
}

describe("a start that waits for room", () => {
  it("offers a start, and no second one while a request is open", () => {
    expect(actionsFor(task({ status: "agreed" }))).toEqual(["start"]);
    // It waits: only its cancel.
    expect(actionsFor(task({ status: "agreed", start_request: request() }))).toEqual(["cancel_start"]);
    // Claimed, or of an outcome not known: no second start, and nothing to cancel.
    expect(actionsFor(task({ status: "agreed", start_request: request({ state: "claimed", claim_op: 9 }) }))).toEqual([]);
    expect(actionsFor(task({ status: "agreed", start_request: request({ state: "uncertain", claim_op: 9 }) }))).toEqual([]);
  });

  it("says why a start waits, that nothing was launched, and what a claim means", () => {
    expect(startRequestNotes(null)).toEqual([]);
    expect(startRequestNotes(request())).toEqual([
      { tone: "tertiary", text: "Waiting to start (request 5, asked for by you): the project is running as many tasks as its limit allows. Nothing has been launched yet." },
      { tone: "neutral", text: "2 tasks of `pilot` are running; its limit is 2" },
    ]);
    expect(startRequestNotes(request({ by: "driver", waits_because: "queued_behind" }))[0].text).toContain("asked for by the Driver): earlier starts in this project wait for room first.");
    expect(startRequestNotes(request({ waits_because: "something_new" }))[0].text).toContain(": something_new. Nothing has been launched yet.");
    expect(startRequestNotes(request({ state: "claimed", claim_op: 9 }))[0].text).toContain("It can no longer be cancelled.");
    const unsure = startRequestNotes(request({ state: "uncertain", claim_op: 9 }))[0];
    expect(unsure.tone).toBe("warning");
    expect(unsure.text).toContain("It is not tried again by itself");
    // A request that is over is the page's history, not the row's.
    expect(startRequestNotes(request({ state: "settled", outcome: "started" }))).toEqual([]);
    expect(startRequestNotes(request({ state: "cancelled", cancelled_by: "user" }))).toEqual([]);
  });

  it("tells each request of a task's page as it came out", () => {
    expect(startRequestWords(request()).state).toEqual({ label: "waiting", tone: "tertiary" });
    expect(startRequestWords(request({ state: "settled", outcome: "started", outcome_text: "started: session 2db186c2 started" })).state).toEqual({ label: "started", tone: "success" });
    expect(startRequestWords(request({ state: "settled", outcome: "stale", outcome_text: "on_hold: held" }))).toMatchObject({ state: { label: "not started: the task changed while it waited" }, detail: "on_hold: held" });
    expect(startRequestWords(request({ state: "settled", outcome: "superseded" })).state.label).toBe("not started by this request: the task was started otherwise");
    expect(startRequestWords(request({ state: "settled", outcome: "not_started" })).state.label).toBe("its launch did not start a session");
    expect(startRequestWords(request({ state: "cancelled", cancelled_by: "driver" })).state.label).toBe("cancelled by the Driver");
    expect(startRequestWords(request({ by: "driver" })).what).toBe("Request 5, asked for by the Driver");
  });

  it("says a start that waits as waiting, never as done or refused", () => {
    const said = describeStarted({ report: report("waiting", "waiting_for_room", "Nothing was launched."), log: null, left_over: null, request: 5 });
    expect(said).toMatchObject({ tone: "tertiary", headline: "Start: waiting for room", code: "waiting_for_room" });
  });

  it("says what came of a cancel, and that a claim is not undone", () => {
    expect(describeStartCancel({ cancelled: true, state: "cancelled", text: "cancelled." })).toEqual({ tone: "success", headline: "Cancel the waiting start: done", code: null, lines: ["cancelled."] });
    expect(describeStartCancel({ cancelled: false, state: "claimed", text: "already claimed." })).toEqual({ tone: "warning", headline: "Cancel the waiting start: not done", code: "claimed", lines: ["already claimed."] });
  });

  it("says before a start that the limit counts tasks in progress, and that nothing is stopped to make room", () => {
    expect(START_WORDS).toContain("The limit counts tasks in progress: a task marked done or dropped holds no place while its session is idle or asleep, so nothing is stopped to make room");
    expect(START_WORDS).not.toContain("it may stop");
    expect(CANCEL_START_WORDS).toContain("its launch goes on and is not undone");
    expect(CANCEL_START_WORDS).not.toContain("stopped");
  });

  it("says a session Claude Code retired as that, with what settles it, and offers what reaches it", () => {
    const retired = {
      session: "2db186c2-7d3d-43d9-9ecd-d75125f27323",
      sight: "unknown",
      waiting_for: null,
      unknown_because: "session_retired: Claude Code's list shows this session's row as `blocked` with no process id and no status",
      identity_doubt: null,
      refused: [] as string[],
    };
    expect(retiredByClaudeCode(retired)).toBe(true);
    expect(sightWords(retired)).toMatchObject({ label: "Retired", tone: "neutral" });
    const notes = sightNotes(retired);
    expect(notes).toHaveLength(1);
    expect(notes[0].tone).toBe("neutral");
    expect(notes[0].text).toContain("retired this session's worker after about an hour at a prompt");
    expect(notes[0].text).toContain("settles it with Claude Code's own stop when a message waits for it, when you stop it, or when you open its terminal");
    expect(terminalNote(retired)).toBeNull();
    // Any other row that does not say is still not known, in the words it had.
    const unsaid = { ...retired, unknown_because: "row_unclear: its state is `suspended`", refused: ["deliver_now", "stop", "open"] };
    expect(retiredByClaudeCode(unsaid)).toBe(false);
    expect(sightWords(unsaid).label).toBe("Not known");
    // And a retired one whose short id is in doubt is said with that doubt, as any row that is not known.
    const doubted = { ...retired, identity_doubt: "short_id_in_doubt: its row's short id is not the one the run recorded", refused: ["deliver_now", "stop", "open", "remove"] };
    expect(sightNotes(doubted)[0].text).toContain("Which session its short id names is in doubt too");
  });

  it("tells each stop made to make room as it ended, and a process seen apart from a stop not confirmed", () => {
    const stop = (over: Partial<RoomStopView> = {}): RoomStopView => ({
      op: 12,
      task: 1,
      number: 1,
      run: 1,
      state: "succeeded",
      outcome: "stopped: session 2db186c2 was stopped to make room for task 2",
      sending: true,
      started_at: null,
      finished_at: null,
      ...over,
    });
    expect(roomStopWords(stop())).toEqual({
      what: "Stop of task 1's idle session to make room (operation 12)",
      state: { label: "stopped", tone: "success" },
      detail: "stopped: session 2db186c2 was stopped to make room for task 2",
    });
    expect(roomStopWords(stop({ state: "running", outcome: null, sending: false })).state).toEqual({ label: "about to be stopped", tone: "neutral" });
    expect(roomStopWords(stop({ state: "running", outcome: null })).state).toEqual({ label: "being stopped", tone: "neutral" });
    const seen = roomStopWords(stop({ state: "unknown", outcome: "still_running: session 2db186c2 was told to stop to make room, and the list still shows it with a process (idle)" }));
    expect(seen.state).toEqual({ label: "told to stop, still shown with a process: not known whether it stops", tone: "warning" });
    const unconfirmed = roomStopWords(stop({ state: "unknown", outcome: "stop_unconfirmed: session 2db186c2 was told to stop to make room, and its stopped state could not be confirmed: the list no longer shows the session at all" }));
    expect(unconfirmed.state).toEqual({ label: "told to stop, stopped state not confirmed: not known whether it stopped", tone: "warning" });
    expect(unconfirmed.state.label).not.toContain("process");
    expect(roomStopWords(stop({ state: "unknown", outcome: "outcome_unknown: whether session 2db186c2 was told to stop is not known" })).state).toEqual({ label: "stop sent: not known whether it reached the session", tone: "warning" });
    // A later look that saw no process does not say this stop was what ended the session.
    expect(roomStopWords(stop({ state: "succeeded", outcome: "no_process_later: the stop had answered; a later look showed the session with no process" })).state).toEqual({ label: "no process seen later, whether by this stop or otherwise", tone: "neutral" });
    expect(roomStopWords(stop({ state: "failed", outcome: "not_attempted: its task changed. Nothing was stopped" })).state).toEqual({ label: "not stopped", tone: "neutral" });
    expect(roomStopWords(stop({ state: "failed", outcome: "released: given up by the user" })).state).toEqual({ label: "given up by you", tone: "neutral" });
    // Nothing but a stop that succeeded is said to have stopped.
    for (const state of ["running", "unknown", "failed"]) {
      expect(roomStopWords(stop({ state })).state.label).not.toBe("stopped");
    }
  });

  it("tells, beside a start that waits, the newest stop made to make room for it", () => {
    const unconfirmed: RoomStopView = { op: 12, task: 1, number: 1, run: 1, state: "unknown", outcome: "stop_unconfirmed: its stopped state could not be confirmed", sending: true, started_at: null, finished_at: null };
    const notes = startRequestNotes(request({ room_stops: [{ ...unconfirmed, op: 11, state: "failed", outcome: "not_attempted: x" }, unconfirmed] }));
    expect(notes[notes.length - 1]).toEqual({ tone: "warning", text: "Stop of task 1's idle session to make room (operation 12): told to stop, stopped state not confirmed: not known whether it stopped." });
    expect(startRequestNotes(request()).some((note) => note.text.includes("to make room"))).toBe(false);
    // A start that waits on a stop not known says so, and claims nothing of the project's sessions.
    const waits = startRequestNotes(request({ waits_because: "stop_not_known", wait_text: "Task 1's session was told to stop to make room for this start (operation 12), and its stopped state could not be confirmed" }));
    expect(waits[0].text).toContain(": a stop was sent to a session to make room for it, and whether that made room is not known yet. Nothing has been launched yet.");
    expect(waits.map((note) => note.text).join(" ")).not.toMatch(/are running|Holding places/);
  });
});
