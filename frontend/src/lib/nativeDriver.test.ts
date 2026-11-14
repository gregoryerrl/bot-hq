import { describe, expect, it } from "vitest";
import type { DriverActivityView, DriverStandingView, DriverStatusView, DriverTurnView } from "./bindings";
import {
  answerWords,
  answersFor,
  activityLabel,
  attemptFor,
  composerFor,
  deliveryNote,
  failureOf,
  mergeTurns,
  requestModel,
  speakerOf,
  standingOf,
  timeline,
  type Question,
} from "./nativeDriver";

const standing = (over: Partial<DriverStandingView> = {}): DriverStandingView => ({
  kind: "absent",
  why: null,
  held_up: null,
  exit: null,
  under_it: null,
  thread: null,
  ...over,
});

const status = (over: Partial<DriverStatusView> = {}): DriverStatusView => ({
  conversation: null,
  standing: standing(),
  turn: null,
  waiting: 0,
  generation: 0,
  broken_work: 0,
  trouble: null,
  requests_trouble: null,
  activity: [],
  activity_dropped: 0,
  other_threads: 0,
  has_last_words: false,
  requests: [],
  records: [],
  records_problem: null,
  message_chars: 100_000,
  ...over,
});

const turn = (over: Partial<DriverTurnView> = {}): DriverTurnView => ({
  id: 1,
  at: "2026-11-13T04:00:00.000Z",
  from: "user",
  over: "chat",
  text: "What is open?",
  cut: false,
  conversation: "c0123456789ab",
  opened: true,
  turn_id: null,
  phase: null,
  delivery: "submitted",
  delivery_note: null,
  left: false,
  ...over,
});

const activity = (over: Partial<DriverActivityView> = {}): DriverActivityView => ({
  seq: 1,
  at: "2026-11-13T04:00:01.000Z",
  kind: "tool",
  item: "item-1",
  over: true,
  after_turn: 1,
  title: "tasks_list",
  detail: "asked with: {}\nsuccess: true\nanswer: []",
  ...over,
});

describe("standingOf — where the Driver stands, in words", () => {
  it("says of a Driver that was not started what a first message does", () => {
    const said = standingOf(standing());
    expect(said.label).toBe("Not started");
    expect(said.lines.join(" ")).toMatch(/first message starts it/);
    expect(said.lines.join(" ")).toMatch(/your own Codex home/);
  });

  it("shows what Codex reported of the thread as the user's own settings", () => {
    const said = standingOf(
      standing({
        kind: "running",
        thread: {
          id: "thr_1",
          model: "gpt-6-astra",
          model_provider: "openai",
          approval_policy: "on-request",
          approvals_reviewer: null,
          sandbox: '{"type":"workspaceWrite"}',
          cwd: "/repo",
          reasoning_effort: null,
        },
      }),
    );
    expect(said).toMatchObject({ label: "Running", tone: "success" });
    expect(said.lines).toEqual([
      "Model: gpt-6-astra (openai)",
      "Approval policy: on-request",
      'Sandbox: {"type":"workspaceWrite"}',
      "Folder: /repo",
      "These are your own Codex settings, as Codex reported them when the conversation began. bot-hq set none of them.",
    ]);
  });

  it("says what is not reported as that, and never invents a setting", () => {
    const said = standingOf(
      standing({
        kind: "running",
        thread: { id: "thr_1", model: null, model_provider: null, approval_policy: null, approvals_reviewer: "guardian", sandbox: null, cwd: null, reasoning_effort: "high" },
      }),
    );
    expect(said.lines.slice(0, 5)).toEqual([
      "Model: not reported",
      "Approval policy: not reported",
      "Approvals reviewed by: guardian",
      "Sandbox: not reported",
      "Reasoning effort: high",
    ]);
  });

  it("gives an end its reason, how the process ended, and what became of what hung under it", () => {
    const ending = standingOf(standing({ kind: "ending", why: "you ended the conversation", held_up: "its process has not ended" }));
    expect(ending).toMatchObject({ label: "Ending", tone: "warning" });
    expect(ending.lines).toEqual(["Why: you ended the conversation", "Its end waits for: its process has not ended"]);

    const ended = standingOf(standing({ kind: "ended", why: "you ended the conversation", exit: "it was ended from outside (signal 9)", under_it: "nothing was found under it" }));
    expect(ended.label).toBe("Ended");
    expect(ended.lines).toEqual([
      "Why: you ended the conversation",
      "Its process: it was ended from outside (signal 9)",
      "Under it: nothing was found under it",
      "Your next message begins a new conversation.",
    ]);
  });

  it("is loud about a Driver that could not be started or is lost, and shows a kind it does not know as it is", () => {
    expect(standingOf(standing({ kind: "not_started", why: "there is no codex to start" }))).toMatchObject({
      label: "Could not be started",
      tone: "error",
      lines: ["Why: there is no codex to start", "Your next message tries again, as a new conversation."],
    });
    const lost = standingOf(standing({ kind: "lost", why: "its work broke off" }));
    expect(lost).toMatchObject({ label: "Lost", tone: "error" });
    expect(lost.lines.join(" ")).toMatch(/until bot-hq is started again/);
    expect(standingOf(standing({ kind: "dozing" }))).toMatchObject({ label: "dozing", tone: "neutral" });
  });
});

describe("composerFor — what a message would be for", () => {
  it("writes nothing while where the Driver stands is not read", () => {
    expect(composerFor(null)).toMatchObject({ can: false, conversation: null });
  });

  it("begins a conversation when none is there", () => {
    for (const kind of ["absent", "ended", "not_started"]) {
      // The last conversation of this run is still named by the status: a new message is not for it.
      const said = composerFor(status({ conversation: "c-old", standing: standing({ kind }) }));
      expect(said, kind).toMatchObject({ can: true, conversation: null });
      expect(said.hint, kind).toMatch(/begins a new conversation/);
    }
  });

  it("names the conversation that is there", () => {
    for (const kind of ["starting", "running"]) {
      expect(composerFor(status({ conversation: "c-now", standing: standing({ kind }) })), kind).toMatchObject({ can: true, conversation: "c-now" });
    }
    // A conversation that is said to be there and has no id cannot be named: nothing is sent blind.
    expect(composerFor(status({ conversation: null, standing: standing({ kind: "running" }) }))).toMatchObject({ can: false });
  });

  it("takes no message while a conversation is ending, for a lost Driver, or for a standing it does not know", () => {
    expect(composerFor(status({ conversation: "c-now", standing: standing({ kind: "ending" }) }))).toMatchObject({ can: false, conversation: null });
    expect(composerFor(status({ conversation: "c-now", standing: standing({ kind: "ending" }) })).hint).toMatch(/once it has ended/);
    expect(composerFor(status({ conversation: "c-now", standing: standing({ kind: "lost", why: "its work broke off" }) }))).toMatchObject({ can: false });
    expect(composerFor(status({ conversation: "c-now", standing: standing({ kind: "dozing" }) }))).toMatchObject({ can: false });
  });
});

describe("attemptFor — a message's own id, text and target, kept together", () => {
  it("keeps the whole attempt while the text is the same, whatever conversation is there by then", () => {
    let made = 0;
    const mint = () => `id-${++made}`;
    const first = attemptFor(null, "pilot", "Hello.", "c-A", mint);
    expect(first).toEqual({ project: "pilot", request: "id-1", text: "Hello.", conversation: "c-A" });
    // Its answer was lost, and meanwhile another conversation is there: the same text again is
    // still the same message, for the conversation it was written for.
    expect(attemptFor(first, "pilot", "Hello.", "c-B", mint)).toBe(first);
    expect(attemptFor(first, "pilot", "Hello.", null, mint)).toBe(first);
    expect(made).toBe(1);
  });

  it("takes a new id, and the target of the moment, for another text or with nothing kept", () => {
    let made = 0;
    const mint = () => `id-${++made}`;
    const first = attemptFor(null, "pilot", "Hello.", null, mint);
    expect(first).toEqual({ project: "pilot", request: "id-1", text: "Hello.", conversation: null });
    expect(attemptFor(first, "pilot", "Hello!", "c-B", mint)).toEqual({ project: "pilot", request: "id-2", text: "Hello!", conversation: "c-B" });
    // An attempt of another project is nothing to this one.
    expect(attemptFor(first, "other", "Hello.", "c-X", mint)).toEqual({ project: "other", request: "id-3", text: "Hello.", conversation: "c-X" });
  });
});

describe("failureOf — a refusal, or not known", () => {
  it("takes only the backend's own refusals as proof that nothing was done", () => {
    expect(failureOf({ kind: "Conflict", message: "that conversation has ended: the message was not saved or sent." })).toEqual({
      sure: true,
      words: "that conversation has ended: the message was not saved or sent.",
    });
    expect(failureOf({ kind: "Validation", message: "that is not an answer this request allows" })).toMatchObject({ sure: true });
  });

  it("calls everything else not known: a lost answer is no proof that nothing was done", () => {
    for (const lost of [{ kind: "Internal", message: "the Driver's keeper went away before it answered" }, { kind: "DbError", message: "the database is busy" }, new Error("IPC channel closed"), "a string", undefined]) {
      expect(failureOf(lost).sure, String(lost)).toBe(false);
    }
    expect(failureOf(new Error("IPC channel closed")).words).toBe("IPC channel closed");
    expect(failureOf({ kind: "Internal", message: "it broke" }).words).toBe("it broke");
  });
});

describe("speakerOf and deliveryNote — who said it, and what became of handing it over", () => {
  it("calls only the user's own turns theirs", () => {
    expect(speakerOf(turn()).label).toBe("You");
    expect(speakerOf(turn({ from: "driver" })).label).toBe("Driver");
    expect(speakerOf(turn({ from: "automated" })).label).toBe("bot-hq");
    expect(speakerOf(turn({ from: "unknown" })).label).toBe("Unknown sender");
    expect(speakerOf(turn({ from: "somebody" })).label).toBe("Unknown sender");
  });

  it("is quiet about a message Codex took, and says each other state in words", () => {
    expect(deliveryNote(turn({ delivery: "submitted" }))).toBeNull();
    expect(deliveryNote(turn({ delivery: "waiting" }))).toEqual({ tone: "neutral", text: "Saved. It waits to be handed to Codex." });
    expect(deliveryNote(turn({ delivery: "handing" }))).toEqual({ tone: "neutral", text: "It is being handed to Codex." });
    expect(deliveryNote(turn({ delivery: "not_sent", delivery_note: "the conversation had ended" }))).toEqual({ tone: "error", text: "Not sent: the conversation had ended" });
    expect(deliveryNote(turn({ delivery: "not_sent" }))).toEqual({ tone: "error", text: "Not sent." });
    expect(deliveryNote(turn({ delivery: "unknown", delivery_note: "Codex did not answer" }))).toEqual({
      tone: "warning",
      text: "Whether Codex got this is not known: Codex did not answer",
    });
  });

  it("tells a message that nobody holds as that, and says no more than its row does", () => {
    const waiting = deliveryNote(turn({ delivery: "waiting", left: true }));
    const handing = deliveryNote(turn({ delivery: "handing", left: true }));
    // Saved and never begun: it was not sent. Begun and not written down: not on record.
    expect(waiting?.text).toMatch(/nothing holds it to hand it over.*was not sent.*nothing sends it by itself/);
    expect(handing?.text).toMatch(/hand-over was begun.*what became of it is not on record/);
    expect([waiting?.tone, handing?.tone]).toEqual(["warning", "warning"]);
    // Why nobody holds it is not known here: this run's keeper may have let go of it, so
    // nothing is said of an earlier run, and a hand-over that was begun is not called unsent.
    for (const note of [waiting, handing]) expect(note?.text).not.toMatch(/earlier run|restart/i);
    expect(handing?.text).not.toMatch(/not sent|never sent/);
  });

  it("says what became of bot-hq's own message of a turn end, like a message of the user's", () => {
    const told = { from: "automated", over: "automated" };
    expect(deliveryNote(turn({ ...told, delivery: "submitted" }))).toBeNull();
    expect(deliveryNote(turn({ ...told, delivery: "not_sent", delivery_note: "it was not handed over: the session's turn end was no longer held open" }))).toEqual({
      tone: "error",
      text: "Not sent: it was not handed over: the session's turn end was no longer held open",
    });
    expect(deliveryNote(turn({ ...told, delivery: "unknown" }))?.text).toBe("Whether Codex got this is not known.");
    expect(deliveryNote(turn({ ...told, delivery: "waiting", left: true }))?.tone).toBe("warning");
    // A message of the Driver's is handed nowhere, whatever its row says.
    expect(deliveryNote(turn({ from: "driver", delivery: "not_sent" }))).toBeNull();
  });

  it("says nothing of delivery for a turn that is not the user's, and shows a word it does not know as it is", () => {
    expect(deliveryNote(turn({ from: "driver", delivery: null }))).toBeNull();
    expect(deliveryNote(turn({ delivery: null }))).toBeNull();
    expect(deliveryNote(turn({ delivery: "mislaid" }))).toEqual({ tone: "warning", text: "Its hand-over is on record as: mislaid" });
  });
});

describe("timeline — what was said and what the Driver did, in order", () => {
  it("puts what the Driver did after the turn it was noted after", () => {
    const turns = [turn({ id: 1 }), turn({ id: 2, from: "driver", text: "One task is open." }), turn({ id: 5, text: "And then?" })];
    const did = [
      activity({ seq: 3, after_turn: 2, title: "later" }),
      activity({ seq: 1, after_turn: 1, title: "first" }),
      activity({ seq: 2, after_turn: 1, title: "second" }),
      activity({ seq: 4, after_turn: 5, title: "last" }),
    ];
    const told = timeline(turns, did).map((entry) => (entry.kind === "turn" ? `turn ${entry.turn.id}` : entry.entry.title));
    expect(told).toEqual(["turn 1", "first", "second", "turn 2", "later", "turn 5", "last"]);
  });

  it("puts what came before every turn shown, or after none, first", () => {
    const turns = [turn({ id: 7 }), turn({ id: 9 })];
    const did = [activity({ seq: 2, after_turn: 3, title: "of an older page" }), activity({ seq: 1, after_turn: null, title: "before any turn" }), activity({ seq: 3, after_turn: 8, title: "between" })];
    const told = timeline(turns, did).map((entry) => (entry.kind === "turn" ? `turn ${entry.turn.id}` : entry.entry.title));
    expect(told).toEqual(["before any turn", "of an older page", "turn 7", "between", "turn 9"]);
  });

  it("gives every entry a key of its own", () => {
    const keys = timeline([turn({ id: 1 }), turn({ id: 2 })], [activity({ seq: 1 }), activity({ seq: 2 })]).map((entry) => entry.key);
    expect(new Set(keys).size).toBe(4);
  });
});

describe("mergeTurns and activityLabel", () => {
  it("keeps each turn once, takes the newer reading of it, and orders them by id", () => {
    const kept = [turn({ id: 2, delivery: "waiting" }), turn({ id: 1 })];
    const page = [turn({ id: 2, delivery: "submitted" }), turn({ id: 3, from: "driver" })];
    const merged = mergeTurns(kept, page);
    expect(merged.map((one) => [one.id, one.delivery])).toEqual([
      [1, "submitted"],
      [2, "submitted"],
      [3, "submitted"],
    ]);
    expect(mergeTurns([], [])).toEqual([]);
  });

  it("names a kind of thing the Driver did, and shows one it does not know as it is", () => {
    expect(["tool", "command", "files", "mcp", "web_search", "sub_agent", "note"].map(activityLabel)).toEqual(["Tool", "Command", "Files", "MCP tool", "Web search", "Sub-agent", "Note"]);
    expect(activityLabel("dance")).toBe("dance");
  });
});

describe("requestModel — a request of Codex's, as it is shown", () => {
  const command = {
    threadId: "thr_1",
    turnId: "t1",
    itemId: "item_9",
    startedAtMs: 1_762_950_000_000,
    command: "git push origin main",
    cwd: "/repo",
    reason: "it reaches the remote",
    availableDecisions: ["accept", { acceptWithExecpolicyAmendment: { execpolicy_amendment: ["git", "push"] } }, "decline", "cancel"],
  };

  it("shows a command approval with the command, where and why, and exactly the decisions it offers", () => {
    const model = requestModel("item/commandExecution/requestApproval", JSON.stringify(command));
    expect(model).toMatchObject({ kind: "command", title: "Codex asks to run a command", item: "item_9" });
    expect(model.lines).toEqual([
      { label: "Command", text: "git push origin main" },
      { label: "In", text: "/repo" },
      { label: "Why", text: "it reaches the remote" },
    ]);
    expect(model.choices.map((choice) => choice.label)).toEqual(["Approve", "Approve, and allow commands like it", "Decline", "Decline and interrupt the turn"]);
    // Each button sends the decision exactly as Codex offered it.
    expect(model.choices.map((choice) => choice.answer)).toEqual([
      { decision: "accept" },
      { decision: { acceptWithExecpolicyAmendment: { execpolicy_amendment: ["git", "push"] } } },
      { decision: "decline" },
      { decision: "cancel" },
    ]);
    expect(model.choices[1].gloss).toMatch(/git push/);
    expect(model.choices[2].gloss).toMatch(/goes on with its turn/);
  });

  it("offers the plain four decisions when the request lists none, and none when its list is empty", () => {
    const { availableDecisions: _, ...plain } = command;
    expect(requestModel("item/commandExecution/requestApproval", JSON.stringify(plain)).choices.map((choice) => choice.answer)).toEqual([
      { decision: "accept" },
      { decision: "acceptForSession" },
      { decision: "decline" },
      { decision: "cancel" },
    ]);
    expect(requestModel("item/commandExecution/requestApproval", JSON.stringify({ ...command, availableDecisions: [] })).choices).toEqual([]);
  });

  it("shows a decision it does not know by its own name, with what it holds", () => {
    const model = requestModel("item/commandExecution/requestApproval", JSON.stringify({ ...command, availableDecisions: ["acceptTwice", { applyNetworkPolicyAmendment: { network_policy_amendment: { host: "example.invalid", action: "allow" } } }] }));
    expect(model.choices[0]).toMatchObject({ label: "acceptTwice", answer: { decision: "acceptTwice" } });
    expect(model.choices[1].label).toBe("Apply this network rule");
    expect(model.choices[1].gloss).toMatch(/example\.invalid/);
  });

  it("says what a command approval does not give, and shows extra permissions and network context as they came", () => {
    const model = requestModel(
      "item/commandExecution/requestApproval",
      JSON.stringify({ threadId: "thr_1", turnId: "t1", itemId: "item_9", startedAtMs: 1, additionalPermissions: { network: { enabled: true } }, networkApprovalContext: { host: "example.invalid" } }),
    );
    expect(model.lines).toEqual([
      { label: "Command", text: "not given" },
      { label: "Extra permissions", text: '{"network":{"enabled":true}}' },
      { label: "Network", text: '{"host":"example.invalid"}' },
    ]);
  });

  it("shows a change to files with its reason and the four decisions on files", () => {
    const model = requestModel("item/fileChange/requestApproval", JSON.stringify({ threadId: "thr_1", turnId: "t1", itemId: "item_2", startedAtMs: 1, reason: "outside the workspace", grantRoot: "/elsewhere" }));
    expect(model).toMatchObject({ kind: "files", title: "Codex asks to change files", item: "item_2" });
    expect(model.lines).toEqual([
      { label: "Why", text: "outside the workspace" },
      { label: "It also asks to write under", text: "/elsewhere (for the rest of the session; Codex marks this as unstable)" },
    ]);
    expect(model.choices.map((choice) => choice.answer)).toEqual([{ decision: "accept" }, { decision: "acceptForSession" }, { decision: "decline" }, { decision: "cancel" }]);
    expect(model.choices[1].gloss).toMatch(/same files/);
  });

  it("offers permissions as they were asked, for the turn or the session, or none", () => {
    const asked = { network: { enabled: true } };
    const model = requestModel("item/permissions/requestApproval", JSON.stringify({ threadId: "thr_1", turnId: "t1", itemId: "item_3", startedAtMs: 1, cwd: "/repo", reason: "it needs the network", permissions: asked }));
    expect(model).toMatchObject({ kind: "permissions", title: "Codex asks for more permissions" });
    expect(model.lines).toEqual([
      { label: "It asks for", text: '{"network":{"enabled":true}}' },
      { label: "In", text: "/repo" },
      { label: "Why", text: "it needs the network" },
    ]);
    expect(model.choices.map((choice) => [choice.label, choice.answer])).toEqual([
      ["Grant for this turn", { permissions: asked, scope: "turn" }],
      ["Grant for the session", { permissions: asked, scope: "session" }],
      ["Refuse", { permissions: {}, scope: "turn" }],
    ]);
  });

  it("reads the questions of a request for the user's input", () => {
    const model = requestModel(
      "item/tool/requestUserInput",
      JSON.stringify({
        threadId: "thr_1",
        turnId: "t1",
        itemId: "item_4",
        isBlocking: true,
        questions: [
          { id: "q1", header: "Branch", question: "Which branch?", isOther: false, isSecret: false, options: [{ label: "main", description: "the default branch" }, { label: "release", description: "the release branch" }] },
          { id: "q2", header: "Token", question: "Which token?", isSecret: true },
          { id: "q3", header: "Name", question: "What name?", isOther: true, options: [{ label: "pilot", description: "" }] },
        ],
      }),
    );
    expect(model).toMatchObject({ kind: "questions", title: "Codex asks you", choices: [] });
    expect(model.questions).toEqual([
      { id: "q1", header: "Branch", question: "Which branch?", options: [{ label: "main", description: "the default branch" }, { label: "release", description: "the release branch" }], free: false, secret: false },
      { id: "q2", header: "Token", question: "Which token?", options: [], free: true, secret: true },
      { id: "q3", header: "Name", question: "What name?", options: [{ label: "pilot", description: "" }], free: true, secret: false },
    ]);
  });

  it("shows a request it cannot read, or does not know, as it came, with nothing to click", () => {
    const unreadable = requestModel("item/commandExecution/requestApproval", "{not json");
    expect(unreadable).toMatchObject({ kind: "other", choices: [], questions: [], raw: "{not json" });
    expect(unreadable.title).toMatch(/cannot be read/);
    const unknown = requestModel("item/somethingNew/request", '{"a":1}');
    expect(unknown).toMatchObject({ kind: "other", title: "item/somethingNew/request", choices: [], raw: '{\n  "a": 1\n}' });
    // A question list that cannot be read offers no form: a guess would answer something that was not asked.
    expect(requestModel("item/tool/requestUserInput", '{"questions":[{"header":"no id"}]}')).toMatchObject({ kind: "other", questions: [] });
  });
});

describe("answersFor — the user's answers to Codex's questions", () => {
  const questions: Question[] = [
    { id: "q1", header: "Branch", question: "Which branch?", options: [], free: true, secret: false },
    { id: "q2", header: "Token", question: "Which token?", options: [], free: true, secret: true },
  ];

  it("answers every question that was asked, each with one text", () => {
    expect(answersFor(questions, { q1: "main", q2: "s3cret" })).toEqual({ answer: { answers: { q1: { answers: ["main"] }, q2: { answers: ["s3cret"] } } } });
  });

  it("sends nothing while a question has no answer, and names it", () => {
    expect(answersFor(questions, { q1: "main" })).toEqual({ missing: "Token" });
    expect(answersFor(questions, { q1: "", q2: "x" })).toEqual({ missing: "Branch" });
  });
});

describe("answerWords — what the user answered, as a record shows it", () => {
  it("names a decision as its button did", () => {
    expect(answerWords("item/commandExecution/requestApproval", '{"decision":"accept"}')).toBe("Approve");
    expect(answerWords("item/commandExecution/requestApproval", '{"decision":{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["git","push"]}}}')).toBe("Approve, and allow commands like it");
    expect(answerWords("item/fileChange/requestApproval", '{"decision":"cancel"}')).toBe("Decline and interrupt the turn");
  });

  it("tells a grant from a refusal of permissions", () => {
    expect(answerWords("item/permissions/requestApproval", '{"permissions":{"network":{"enabled":true}},"scope":"session"}')).toBe("Granted for the session");
    expect(answerWords("item/permissions/requestApproval", '{"permissions":{"network":{"enabled":true}},"scope":"turn"}')).toBe("Granted for this turn");
    expect(answerWords("item/permissions/requestApproval", '{"permissions":{},"scope":"turn"}')).toBe("Refused");
  });

  it("lists the answers to questions as they were kept, and shows anything else as it is", () => {
    expect(answerWords("item/tool/requestUserInput", '{"answers":{"q1":{"answers":["main"]},"q2":{"answers":["(not kept: the question was marked secret)"]}}}')).toBe(
      "q1: main; q2: (not kept: the question was marked secret)",
    );
    expect(answerWords("item/commandExecution/requestApproval", "not json")).toBe("not json");
    expect(answerWords("item/commandExecution/requestApproval", null)).toBeNull();
  });
});
