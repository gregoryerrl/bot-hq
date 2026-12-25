// The project planner's view logic: the words a task, its session and its
// messages are shown with, which buttons a task is offered, and how a
// command's answer is told. Pure (no React, no `invoke`), so every word and
// every rule here is pinned by `nativeTasks.test.ts`.
//
// Two things hold throughout:
//
// - **What the backend says is passed on as it is.** A report's words, a
//   reason a message waits, Claude Code's own refusal: none is reworded or
//   summed up here, and a word this file does not know is shown raw rather
//   than swallowed.
// - **A button that shows is an offer, not a promise.** Whether something may
//   be done is the runner's to decide when it is asked; what is read here was
//   true when it was read. Only what could not go through anyway is left out.

import type {
  ArchiveEventView,
  CodexRunView,
  CreatedView,
  FollowUpView,
  LibraryPushView,
  LogLineView,
  LookView,
  MarkedView,
  MessageView,
  NativeHealthView,
  NativeProjectView,
  OpView,
  ProjectPauseView,
  ProjectResumeView,
  ReportView,
  RequestedView,
  RoomStopView,
  RunView,
  SentAgainView,
  ShelvedView,
  StartCancelView,
  StartRequestView,
  TaskStartedView,
  TaskView,
} from "./bindings";

/** A chip's tone (the same words as `ui/Chip`'s, which this file does not
 *  import: nothing under `lib/` reaches into the components). */
export type Tone = "neutral" | "primary" | "secondary" | "tertiary" | "success" | "warning" | "error";

export interface Worded {
  label: string;
  tone: Tone;
}

/** One line to show, with how loud it is. */
export interface Note {
  tone: Tone;
  text: string;
}

/** What a command answered with, for the strip that shows it. */
export interface Outcome {
  tone: Tone;
  headline: string;
  /** The answer's one fixed word, when it has one: shown beside the headline. */
  code: string | null;
  lines: string[];
}

const plural = (n: number, one: string, many: string) => (n === 1 ? `1 ${one}` : `${n} ${many}`);

// ---------------------------------------------------------------------------
// A task's status: somebody's word about it.
// ---------------------------------------------------------------------------

/**
 * `running` is written by a start and says nothing of what the session is
 * doing now (it may be asleep, or over), so it is not shown as "Running":
 * what the session was last seen doing is said beside it (`sightWords`).
 */
const STATUS: Record<string, Worded & { heading: string }> = {
  running: { label: "In progress", tone: "primary", heading: "In progress" },
  agreed: { label: "Agreed", tone: "tertiary", heading: "Agreed" },
  idea: { label: "Idea", tone: "neutral", heading: "Ideas" },
  done: { label: "Done", tone: "success", heading: "Done" },
  dropped: { label: "Dropped", tone: "neutral", heading: "Dropped" },
};

/** The order the planner lists its groups in. */
export const STATUS_ORDER = ["running", "agreed", "idea", "done", "dropped"] as const;

export function statusWord(status: string): Worded {
  const known = STATUS[status];
  return known ? { label: known.label, tone: known.tone } : { label: status, tone: "neutral" };
}

export interface TaskGroup {
  status: string;
  heading: string;
  tasks: TaskView[];
}

/** A project's tasks by status, in the planner's order; within a status, in
 *  the order they came in (by number). A status this file does not know gets
 *  a group of its own at the end: no task is left out. */
export function tasksByStatus(tasks: TaskView[]): TaskGroup[] {
  const order: string[] = [...STATUS_ORDER];
  for (const task of tasks) if (!order.includes(task.status)) order.push(task.status);
  return order
    .map((status) => ({
      status,
      heading: STATUS[status]?.heading ?? status,
      tasks: tasks.filter((task) => task.status === status),
    }))
    .filter((group) => group.tasks.length > 0);
}

/** The statuses that can be said of the task now: every other one, whatever
 *  its session is doing, except an idea while it has a run that is not over
 *  (`task.run`), however that run's session was last seen. A status is
 *  somebody's word about the task, and a word said by mistake is taken back
 *  the same way (a task marked done while its session remains is reopened
 *  without touching the session). bot-hq refuses the idea itself as well:
 *  this only keeps the button away. */
export function marksFor(task: TaskView): string[] {
  return ["idea", "agreed", "done", "dropped"].filter((status) => status !== task.status && !(status === "idea" && task.run !== null));
}

/** Why the task is not offered "Back to an idea" now, or `null` when it is
 *  (or is an idea already, and nothing is wrong with that). A task that is an
 *  idea while its run is not over (put back before bot-hq refused that) is
 *  told how it is put right: an ordinary mark, which touches no session.
 *  Claude Code may have no such session any more while the run still stands:
 *  then its button, named here, is what ends the run. */
export function ideaNote(task: TaskView): string | null {
  const run = task.run;
  if (run === null) return null;
  if (run.sight === "gone" && !run.codex && !run.refused.includes("remove")) {
    const ends = "Its session is gone: “Remove its session…” ends the run, and leaves its worktree where it is.";
    return task.status === "idea"
      ? `This task is an idea while its run is not over, so it is not started again. ${ends}`
      : `Back to an idea is offered once the task's run is over. ${ends}`;
  }
  if (task.status === "idea") {
    return "This task is an idea while its session is not over. It is not started again from here: mark it agreed, done or dropped to put it right. That leaves the session as it is.";
  }
  return "Back to an idea is offered once its session is over: a task is replanned only when no session of it is going.";
}

// ---------------------------------------------------------------------------
// The archive: done tasks put away. Organization only: an archived task's
// session, terminal and worktree are as they were, and its session counts
// against the project's limit as before (`src/native/archive.rs`).
// ---------------------------------------------------------------------------

/** Which of a project's tasks the planner shows: those not archived (its
 *  default), or the archived ones. */
export type Shelf = "current" | "archived";

/** The planner's tasks on one shelf, in the order they came. */
export function tasksOn(tasks: TaskView[], shelf: Shelf): TaskView[] {
  return tasks.filter((task) => (task.archived_at != null) === (shelf === "archived"));
}

/** The shelf an address asks for: the archive only when it says so. */
export function shelfOf(view: string | null): Shelf {
  return view === "archived" ? "archived" : "current";
}

/** Whether a task is offered "Archive": a done task that is not archived.
 *  The backend decides again when it is asked (a stale screen is refused). */
export function canArchive(task: TaskView): boolean {
  return task.status === "done" && task.archived_at == null;
}

/** Who did something to a task, in the planner's words. */
function whoWord(by: string | null): string {
  if (by === "user") return "you";
  if (by === "driver") return "the Driver";
  return by ?? "nobody on record";
}

/** Who archived the task, for its row and its page. */
export function archivedBy(task: Pick<TaskView, "archived_by">): string {
  return whoWord(task.archived_by);
}

const SHELVED: Record<string, { tone: Tone; headline: string }> = {
  archived: { tone: "success", headline: "The task is archived" },
  already_archived: { tone: "neutral", headline: "The task was archived already" },
  restored: { tone: "success", headline: "The task is restored" },
  not_archived: { tone: "neutral", headline: "The task is not archived" },
  not_done: { tone: "error", headline: "The task was not archived" },
  no_such_task: { tone: "error", headline: "There is no such task in this project" },
};

/** What an archiving or a restoring came to: its word, and its own words. */
export function describeShelved(shelved: ShelvedView): Outcome {
  const said = SHELVED[shelved.code] ?? { tone: "neutral" as Tone, headline: shelved.code };
  return { tone: said.tone, headline: said.headline, code: shelved.code, lines: [shelved.text] };
}

const ARCHIVE_ACTION: Record<string, string> = {
  archived: "Archived",
  restored: "Restored",
  reopened: "Taken out of the archive by a status",
};

/** One line of a task's archive history: what, by whom, and the status. */
export function archiveEventWords(event: ArchiveEventView): string {
  const what = ARCHIVE_ACTION[event.action] ?? event.action;
  const status = event.status ? ` · ${statusWord(event.status).label.toLowerCase()}` : "";
  return `${what} · by ${whoWord(event.by)}${status}`;
}

/** A mark's button. */
export const MARK_LABEL: Record<string, string> = {
  idea: "Back to an idea",
  agreed: "Agree",
  done: "Done",
  dropped: "Drop",
};

// ---------------------------------------------------------------------------
// What a session was last seen doing.
// ---------------------------------------------------------------------------

/** The words of what a run keeps as `<code>: <words>`. */
function keptWords(kept: string | null): string | null {
  if (!kept) return null;
  const at = kept.indexOf(": ");
  return at < 0 ? kept : kept.slice(at + 2);
}

/** What is missing, from a run's `unknown_because` (`<code>: <words>`): the words. */
function unknownWords(run: Pick<RunView, "unknown_because">): string | null {
  return keptWords(run.unknown_because);
}

/**
 * Whether the session's row is the one Claude Code's service leaves of a
 * worker it retired after about an hour at a prompt (`session_retired`). It
 * is still not known to have no process, but it is no dead end: a message,
 * Stop and its terminal each settle it first, with Claude Code's own stop.
 */
export function retiredByClaudeCode(run: Pick<RunView, "sight" | "unknown_because"> | null | undefined): boolean {
  return run?.sight === "unknown" && (run.unknown_because?.startsWith("session_retired:") ?? false);
}

/**
 * What puts in doubt the session a command taking its short id alone would
 * reach (`RunView.identity_doubt`): of the short id itself, which every such
 * command goes by (`short_id`), or of `claude attach` alone (`attach`).
 * Kept apart from what the session is seen doing.
 */
function doubtOf(run: Pick<RunView, "identity_doubt">): { of: "short_id" | "attach"; words: string } | null {
  const doubt = run.identity_doubt;
  const words = keptWords(doubt);
  if (!doubt || !words) return null;
  return { of: doubt.startsWith("attach_in_doubt:") ? "attach" : "short_id", words };
}

/** Claude Code's word for an API error, in plain words; its own word where none is known here. */
const API_ERRORS = new Map<string, string>([
  ["server_error", "an API error (the server could not be reached, or failed)"],
  ["overloaded", "an API error (the service was overloaded)"],
  ["rate_limit", "an API error (a rate limit)"],
  ["authentication_failed", "an API error (the sign-in was refused)"],
  ["billing_error", "an API error (billing)"],
  ["invalid_request", "an API error (the request was refused as invalid)"],
  ["model_not_found", "an API error (the model was not found)"],
  ["max_output_tokens", "an API error (the output limit was reached)"],
  ["unknown", "an API error"],
]);

/** Kinds of API error that waiting does not cure: these need the user. */
const NEEDS_THE_USER = ["authentication_failed", "billing_error", "invalid_request", "model_not_found"];

/** Always words: a word that is not known here is shown as it is (looked up in a map of its own
 *  words only, so that `constructor` or `toString` is a word like any other). */
export function apiErrorWords(error: string): string {
  return API_ERRORS.get(error) ?? `an API error (${error})`;
}

/** Whether the run has something to reach: a Claude Code session, or a
 *  Codex worker's thread (a Codex run has no Claude session id). */
export function hasSession(run: Pick<RunView, "session"> & Partial<Pick<RunView, "codex">>): boolean {
  return run.session !== null || (run.codex != null && run.codex.thread !== null);
}

/** A Codex worker's run as bot-hq last observed its thread. */
function codexSightWords(sight: string, codex: CodexRunView): Worded & { detail: string | null } {
  if (codex.thread === null) {
    return { label: "No thread yet", tone: "neutral", detail: "its Codex worker's thread has not been seen started" };
  }
  switch (sight) {
    case "working":
      return { label: "Working", tone: "primary", detail: null };
    case "idle":
      return { label: "Idle", tone: "neutral", detail: "its turn has ended" };
    case "waiting":
      return { label: "Waiting", tone: "warning", detail: "its thread waits on something within its turn" };
    case "no_process":
      return { label: "Not loaded", tone: "neutral", detail: "its thread is not loaded in its worker's daemon; a message loads it" };
    case "unknown":
      return { label: "Not known", tone: "warning", detail: codex.observe_error ?? "bot-hq has not observed its thread yet" };
    default:
      return { label: sight, tone: "neutral", detail: null };
  }
}

/** The run's session as Claude Code's list showed it at bot-hq's last look:
 *  never an earlier look's word. When that is not known, what is missing.
 *  A Codex worker's run: its thread as bot-hq last observed it. */
export function sightWords(
  run: Pick<RunView, "session" | "sight" | "waiting_for" | "unknown_because" | "refused"> & Partial<Pick<RunView, "failed_turn" | "codex">>,
): Worded & { detail: string | null } {
  if (run.codex) return codexSightWords(run.sight, run.codex);
  if (run.session === null) {
    return { label: "No session yet", tone: "neutral", detail: "its start has not been seen to arrive" };
  }
  switch (run.sight) {
    case "working":
      return { label: "Working", tone: "primary", detail: null };
    case "idle":
      // Its record ends in a turn an API error ended: idle, and not because its work is done.
      if (run.failed_turn) {
        return { label: "Stopped by an API error", tone: "error", detail: `${apiErrorWords(run.failed_turn.error)} ended its last turn; it is idle and goes on with a message` };
      }
      return { label: "Idle", tone: "neutral", detail: "its turn has ended" };
    case "waiting":
      return { label: "Waiting for you", tone: "warning", detail: run.waiting_for || "it waits for its user" };
    case "no_process":
      // A new terminal is named among what wakes it only where one is offered.
      return {
        label: "Asleep",
        tone: "neutral",
        detail: run.refused.includes("open") ? "it has no process; a message wakes it" : "it has no process; a message, or opening its terminal, wakes it",
      };
    case "gone":
      return { label: "Gone", tone: "error", detail: "Claude Code no longer lists it" };
    case "unknown":
      if (retiredByClaudeCode(run)) {
        return { label: "Retired", tone: "neutral", detail: "Claude Code retired its worker after about an hour at a prompt; a message, or opening its terminal, settles and wakes it" };
      }
      // Every look writes why it could not tell; no reason yet means no look has been made.
      return { label: "Not known", tone: "warning", detail: unknownWords(run) ?? "bot-hq has not looked at it in Claude Code's list yet" };
    default:
      return { label: run.sight, tone: "neutral", detail: null };
  }
}

/** The sights of a session that has a process. */
const ALIVE = ["working", "idle", "waiting"];

/** How a session was seen alive, in words. */
const ALIVE_WORD: Record<string, string> = { working: "working", idle: "idle", waiting: "waiting for you" };

/**
 * When the session was last seen alive, and how: history, kept apart from
 * what is seen now, and never a sign that it runs now. `null` while it is
 * seen alive now (that is now, not history), and for a session no look has
 * seen alive.
 */
export function lastSeenAlive(run: Pick<RunView, "sight" | "last_alive_sight" | "last_alive_at">): { word: string; at: string } | null {
  if (ALIVE.includes(run.sight) || !run.last_alive_sight || !run.last_alive_at) return null;
  return { word: ALIVE_WORD[run.last_alive_sight] ?? run.last_alive_sight, at: run.last_alive_at };
}

/** The planner's words for what bot-hq refuses on the evidence a run records (`RunView.refused`). */
const REFUSED_WORD: Record<string, string> = {
  deliver_now: "Deliver now",
  stop: "Stop",
  open: "opening its terminal",
  remove: "removing its session",
};

const refusedWords = (run: Pick<RunView, "refused">) => run.refused.map((one) => REFUSED_WORD[one] ?? one).join(", ");

/** Whether the run's short id is in doubt (`RunView.identity_doubt`): a session at rest is then
 *  not stopped to be woken with a message, and Deliver now is refused. */
export function shortIdInDoubt(run: Pick<RunView, "identity_doubt"> | null | undefined): boolean {
  return run?.identity_doubt?.startsWith("short_id_in_doubt:") ?? false;
}

/** How a session seen alive or asleep is shown in a sentence. */
const SEEN_WORD: Record<string, string> = { ...ALIVE_WORD, no_process: "asleep, with no process" };

/**
 * What the evidence about a session means while it reaches nothing: for a
 * session whose state now is not known, what is missing, what becomes of a
 * message meanwhile, and what is not offered because bot-hq refuses it on
 * that evidence; for a session that is gone, the same. For a session seen
 * alive or asleep, nothing, unless its short id is in doubt: it is then
 * still shown as seen, and the note says what is in doubt, what is not
 * offered for it, and what still goes. Nothing for a run that has no
 * session yet.
 */
export function sightNotes(run: Pick<RunView, "session" | "sight" | "unknown_because" | "identity_doubt" | "refused"> & Partial<Pick<RunView, "failed_turn" | "codex">>): Note[] {
  if (run.codex) return codexNotes(run.codex);
  if (run.session === null) return [];
  const failed = failedTurnNote(run);
  return failed ? [failed, ...sightNotesOf(run)] : sightNotesOf(run);
}

/**
 * A session whose record ends in a turn an API error ended, while it is
 * seen idle: what happened, that nothing more comes by itself, and what
 * makes it go on. bot-hq does not stop it for a message by itself, because
 * nothing says whether work of its own is still running.
 */
function failedTurnNote(run: Pick<RunView, "sight"> & Partial<Pick<RunView, "failed_turn">>): Note | null {
  const failed = run.failed_turn;
  if (!failed || run.sight !== "idle") return null;
  // What bot-hq does about it by itself: a continue of its own for an error that passes, and nothing else.
  const cure = NEEDS_THE_USER.includes(failed.error)
    ? " This kind of error does not pass by waiting: it needs you (its terminal shows the error)."
    : !failed.passing
      ? " bot-hq queues nothing by itself for this kind of error."
      : failed.continue_queued
        ? " bot-hq has queued a message of its own that tells it to continue; it stops nothing, and goes as said below."
        : failed.continues >= 8
          ? ` bot-hq has queued ${failed.continues} continues in a row and queues no more: it needs you.`
          : " bot-hq queues a message of its own that tells it to continue, unless the task is on hold, its project paused, or a message for it is already on its way.";
  return {
    tone: "error",
    text:
      `${apiErrorWords(failed.error).replace(/^an /, "An ")} ended this session's last turn at ${failed.at}. It is idle with its process, and nothing more comes by itself.${cure} ` +
      "To make it go on now, send it a message and press Deliver now (that stops the session, ends any command it still has running, and wakes it with the message), or type in its terminal. " +
      "A message that is only sent waits: bot-hq does not stop the session for it. It goes once Claude Code retires the idle session by itself, about an hour after the error (bot-hq then wakes it with the message), " +
      "or at a turn end that work of the session's own brings. Stop puts the task on hold: a message then goes only after the hold is released.",
  };
}

function sightNotesOf(run: Pick<RunView, "session" | "sight" | "unknown_because" | "identity_doubt" | "refused">): Note[] {
  const refused = run.refused.length > 0 ? refusedWords(run) : null;
  const doubt = doubtOf(run);
  const seen = SEEN_WORD[run.sight];
  if (doubt !== null && seen !== undefined) {
    if (doubt.of === "attach") {
      return [
        {
          tone: "neutral",
          text: `A new terminal is not offered: ${doubt.words}. It comes back once that is no longer so; a terminal that is already open stays usable.`,
        },
      ];
    }
    // What becomes of a message is its own line's to say (why it waits, as the runner said it on
    // this evidence): a hold, or a session that is not at rest, makes any promise here untrue.
    const text =
      `Claude Code's list shows the session ${seen}, but which session its short id names is in doubt: ${doubt.words}. ` +
      (refused ? `Not offered meanwhile, because they go by the short id and bot-hq refuses them on this evidence: ${refused}. ` : "") +
      "Each comes back once the short id is beyond doubt, where nothing else keeps it back (a hold, an open view); a terminal that is already open stays usable.";
    return [{ tone: "warning", text }];
  }
  if (run.sight === "unknown" && run.unknown_because === null) {
    // No look of this build has written anything of it yet: nothing is claimed of evidence there is none of.
    return [
      {
        tone: "neutral",
        text: "bot-hq has not looked at this session in Claude Code's list yet, which it does within seconds; until then Deliver now, Stop, a new terminal and its removal wait for that look.",
      },
    ];
  }
  if (retiredByClaudeCode(run) && doubt === null) {
    // What a retirement leaves: said as what it is, with what bot-hq does about it.
    return [
      {
        tone: "neutral",
        text:
          "Claude Code's service retired this session's worker after about an hour at a prompt (its row is `blocked`, with no process). Its conversation and its worktree are kept. " +
          "bot-hq settles it with Claude Code's own stop when a message waits for it, when you stop it, or when you open its terminal, and wakes it from there; " +
          "when Claude Code's service is not running at all, it is woken as it is.",
      },
    ];
  }
  if (run.sight === "unknown") {
    const why = unknownWords(run) ?? "what Claude Code's list shows of it could not be told";
    // A turn end's claim does not look at the list: a session that is alive after all takes the message then.
    const text =
      `What Claude Code's list shows of the session now is not known: ${why}. ` +
      "A message is kept: it goes at the session's next turn end, if the session is alive and has one, or with a wake once the list shows it stopped; " +
      "bot-hq does not wake or stop the session by itself on this evidence." +
      (refused
        ? ` Not offered meanwhile, because bot-hq refuses them on this evidence: ${refused}.` +
          " Each comes back, where it applies, once the list shows the session alive or stopped; a terminal that is already open stays usable."
        : "") +
      (run.refused.includes("remove") ? "" : " Its session can still be removed, from the task's page: that ends this run.") +
      (doubt !== null ? ` Which session its short id names is in doubt too: ${doubt.words}; what goes by the short id comes back only once that is beyond doubt as well.` : "");
    return [{ tone: "warning", text }];
  }
  if (run.sight === "gone") {
    const text = "Claude Code no longer lists the session: nothing reaches it." + (refused ? ` Not offered, because bot-hq refuses them on this evidence: ${refused}.` : "");
    return [{ tone: "error", text }];
  }
  return [];
}

/**
 * What keeps a NEW terminal of the session from being opened, and when it
 * can be: `null` when nothing does. A terminal whose client still runs is
 * shown again whatever this says (the backend shows it again before it looks
 * at the list), so the words say that too.
 */
export function terminalNote(run: Pick<RunView, "sight" | "unknown_because" | "identity_doubt" | "refused">): string | null {
  if (!run.refused.includes("open")) return null;
  if (run.sight === "gone") return "Claude Code no longer lists the session: there is no terminal to open.";
  // Seen alive or asleep: what keeps a new terminal back is the short id it would go by.
  const doubt = doubtOf(run);
  if (doubt !== null && SEEN_WORD[run.sight] !== undefined) {
    return doubt.of === "attach"
      ? `A new terminal cannot be opened now: ${doubt.words}. It is offered again as soon as that is no longer so; a terminal that is already open stays usable.`
      : `A new terminal cannot be opened now: \`claude attach\` goes by the session's short id, and which session that names is in doubt: ${doubt.words}. ` +
          "It is offered again as soon as the short id is beyond doubt; a terminal that is already open stays usable.";
  }
  if (run.sight === "unknown" && run.unknown_because === null) {
    // No look has been made yet: said as that, as the chip and the session's note say it.
    return "Its terminal cannot be opened yet: bot-hq has not looked at the session in Claude Code's list yet, which it does within seconds; a terminal that is already open stays usable.";
  }
  const why = unknownWords(run) ?? "what Claude Code's list shows of it could not be told";
  return (
    `Its terminal cannot be opened now: ${why}. ` +
    "Whether the session has a process cannot be told, and bot-hq does not start a terminal client on a guess. " +
    "It is offered again as soon as Claude Code's list shows the session alive or stopped (opening a stopped session wakes it, within the limits any wake keeps to)" +
    // A doubt of the short id beside that has to go too.
    (doubt !== null ? `, and its short id is beyond doubt (${doubt.words})` : "") +
    "; a terminal that is already open stays usable."
  );
}

export interface Asked {
  question: string;
  options: string[];
}

/** What the session asks its user, from the record bot-hq kept of it (JSON:
 *  `{at, asked: [{question, options}]}`). What cannot be read is passed over. */
export function askingWords(asking: string | null): Asked[] {
  if (!asking) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(asking);
  } catch {
    return [];
  }
  const asked = (parsed as { asked?: unknown } | null)?.asked;
  if (!Array.isArray(asked)) return [];
  return asked.flatMap((one) => {
    const question = (one as { question?: unknown } | null)?.question;
    if (typeof question !== "string") return [];
    const options = (one as { options?: unknown }).options;
    return [{ question, options: Array.isArray(options) ? options.filter((o): o is string => typeof o === "string") : [] }];
  });
}

// ---------------------------------------------------------------------------
// A task's messages, for its line in the list.
// ---------------------------------------------------------------------------

/** What waits, what is on its way, what was never seen to arrive, and
 *  sessions found beside the run's own. */
export function messageNotes(task: TaskView): Note[] {
  const notes: Note[] = [];
  const run = task.run;
  if (run && run.waiting > 0) {
    // A message that waits for the very reason the session is not known is not given that long
    // reason a second time: the session's own line says it.
    const code = (why: string | null) => (why ? why.split(":", 1)[0] : null);
    const same = run.sight === "unknown" && code(run.waits_because) !== null && code(run.waits_because) === code(run.unknown_because);
    const why = same ? ` (${code(run.waits_because)}: as said of the session above)` : run.waits_because ? ` (${run.waits_because})` : "";
    notes.push({ tone: "neutral", text: `${run.waiting === 1 ? "1 message waits" : `${run.waiting} messages wait`}${why}` });
  }
  if (run && run.on_their_way > 0) {
    notes.push({
      tone: "neutral",
      text: `${run.on_their_way === 1 ? "1 message has left and is" : `${run.on_their_way} messages have left and are`} not yet seen to arrive`,
    });
  }
  if (task.undecided > 0) {
    notes.push({
      tone: "warning",
      text: `${task.undecided === 1 ? "1 message was" : `${task.undecided} messages were`} never seen to arrive: yours to send again or to drop`,
    });
  }
  if (run && run.copies > 0) {
    notes.push({
      tone: "warning",
      text: `${run.copies === 1 ? "1 other session was" : `${run.copies} other sessions were`} found beside its own`,
    });
  }
  return notes;
}

// ---------------------------------------------------------------------------
// What was begun for a task and is not settled.
// ---------------------------------------------------------------------------

const UNDER_WAY: Record<string, string> = {
  start: "A start is under way.",
  resume: "A wake of its session is under way.",
  deliver_now: "A “deliver now” is under way.",
  stop: "A stop is under way.",
  remove: "A removal is under way.",
  release: "What was not settled is being given up.",
  attach: "Its terminal is being opened, or its client's end is being written down.",
};

const NOT_KNOWN: Record<string, string> = {
  start:
    "A start was begun, and what became of it is not known: its session may still appear. The task is not started a second time meanwhile.",
  resume:
    "A wake of its session was begun, and what became of it is not known: it may still arrive. The session is not woken again meanwhile, and no later message is given to it.",
  deliver_now: "A “deliver now” was begun, and what became of it is not known. Nothing is sent to the session meanwhile.",
  stop: "A stop was begun, and what became of it is not known: it may still arrive. Nothing is sent to the session meanwhile.",
  remove: "A removal was begun, and what became of it is not known: it may still happen. Nothing is sent to the session meanwhile.",
  attach:
    "Its terminal was opened, and what became of that opening is not known: its client may still arrive. The session is not woken with a message meanwhile, and its terminal is not opened again.",
};

/**
 * What was begun for the task's run that is not over, and is not settled:
 * what is under way, and what has an outcome that is not known.
 *
 * **Only that run's.** Giving up (`native_task_release`) acts on the run that
 * is not over and on no other, so what an earlier run left unsettled is
 * history (`earlier` counts it, the task's page lists it): it offers no
 * giving up, which would give up something of the NEW run, and it is never
 * taken for anything the new run shows.
 *
 * `canGiveUp`: something of the run has an outcome that is not known.
 * `underWay`: something of the run is under way on record. That a command
 * was begun does not say that anybody is still at it: one that was cut off
 * stays under way for good, so it can be given up too, on purpose.
 *
 * An opening stays open on record for as long as its client lives, so an
 * opening of the run that is under way while its view is open is the open
 * view itself: it is not listed, and closing the view is what ends it.
 */
export function unsettledNotes(task: TaskView): { notes: Note[]; canGiveUp: boolean; underWay: boolean; earlier: number } {
  const live = task.run;
  const notes: Note[] = [];
  let canGiveUp = false;
  let underWay = false;
  let earlier = 0;
  for (const one of task.unsettled) {
    if (live === null || one.run !== live.id) {
      earlier += 1;
    } else if (one.state === "unknown") {
      canGiveUp = true;
      notes.push({
        tone: "warning",
        text:
          NOT_KNOWN[one.kind] ??
          `Something that was begun for the task (${one.kind}) is not settled: what became of it is not known.`,
      });
    } else if (!(one.kind === "attach" && live.attached)) {
      underWay = true;
      notes.push({
        tone: "neutral",
        text: UNDER_WAY[one.kind] ?? `Something that was begun for the task (${one.kind}) is under way.`,
      });
    }
  }
  return { notes, canGiveUp, underWay, earlier };
}

/** What giving up means, for whoever is about to. */
export const GIVE_UP_WORDS =
  "Giving it up is your word that it did not happen. It is no proof: a command that was given up and arrives after all still does what it was sent to do. What a wake carried becomes yours to send again or to drop.";

/** The same, for something that is under way on record: it may just be at
 *  work. The runner takes one thing at a time for a task, so a giving up
 *  waits for whatever is really at work, and then finds nothing to give up. */
export const GIVE_UP_UNDER_WAY_WORDS =
  "It may simply be at work still: then this waits for it, and finds nothing to give up. If it was cut off, it stays under way on record for good, and giving it up is what frees the task.";

// ---------------------------------------------------------------------------
// Which buttons show.
// ---------------------------------------------------------------------------

export type TaskAction =
  | "start"
  | "cancel_start"
  | "open"
  | "message"
  | "deliver_now"
  | "hold"
  | "unhold"
  | "stop"
  | "remove"
  | "give_up";

/** What keeps a Codex worker's run back: a doubt about its commands, a
 *  removal that did not finish, a lost daemon; and a commit of bot-hq's
 *  whose index is behind its branch, or not settled yet. */
function codexNotes(codex: CodexRunView): Note[] {
  const notes: Note[] = [];
  if (codex.cleanup_doubt !== null) {
    notes.push({ tone: "error", text: `A doubt stands about this Codex worker: ${codex.cleanup_doubt}. No message is sent to it, and no stop sees it quiet, while it stands.` });
  }
  if (codex.removal !== null) {
    notes.push({ tone: "warning", text: "Its removal did not finish: nothing is sent to it. Remove it again to finish." });
  }
  if (codex.daemon_lost !== null) {
    notes.push({ tone: "error", text: `Its worker's daemon was lost: ${codex.daemon_lost}.` });
  }
  // A commit bot-hq made that left the index behind its branch, or that a stop of the app left unsettled.
  if (codex.last_commit !== null && (codex.last_commit.includes("index_pending") || codex.last_commit.includes("running (unreconciled"))) {
    notes.push({ tone: "warning", text: `Its last commit by bot-hq: ${codex.last_commit}.` });
  }
  return notes;
}

/** The sights a session may be running under: what a stop is offered for. */
const MAY_RUN = ["working", "idle", "waiting", "unknown"];

/**
 * What the task is offered, in the order it is shown.
 *
 * - A start: no run that is not over, the status a start takes (`agreed`, or
 *   `running` after an earlier session), and no problem with the file.
 * - Its terminal, a message, a stop, a removal: only a run that has its
 *   session (the runner takes no message for a run that has none yet).
 * - "Deliver now": only when a message waits and could go. While the view is
 *   open nothing is sent with a wake, and a task on hold is sent nothing, so
 *   the session would be stopped for nothing.
 * - Giving up: only when something of the run that is not over has an
 *   outcome that is not known (`unsettledNotes`). What is merely under way
 *   is given up from the task's page, on purpose.
 * - Nothing that bot-hq refuses on the evidence the run records
 *   (`RunView.refused`: Deliver now, Stop, a new terminal, a removal, by
 *   what the list showed at the last look). The backend decides that list,
 *   by the same rule it refuses by; a terminal whose client still runs is
 *   shown again whatever a new one would be refused. A message is taken for
 *   any other session: it is kept until the session can be reached. One that
 *   Claude Code no longer lists is not reached again, so no box is offered.
 */
export function actionsFor(task: TaskView): TaskAction[] {
  const run = task.run;
  const session = run !== null && hasSession(run);
  const refused = (what: string) => run !== null && run.refused.includes(what);
  const actions: TaskAction[] = [];
  const startable = run === null && (task.status === "agreed" || task.status === "running") && !task.problem;
  // A task whose start waits for room, or was just claimed, is not offered a second start.
  if (startable && task.start_request === null) actions.push("start");
  // Only a request that still waits can be cancelled: a claim is not undone.
  if (task.start_request?.state === "pending") actions.push("cancel_start");
  // A Codex worker has no terminal.
  if (run !== null && session && !run.codex && (run.attached || !refused("open"))) actions.push("open");
  if (session && run.sight !== "gone") actions.push("message");
  if (run !== null && session && run.waiting > 0 && !run.attached && !task.hold && !refused("deliver_now")) actions.push("deliver_now");
  if (task.hold) actions.push("unhold");
  else if (run !== null) actions.push("hold");
  if (run !== null && session && MAY_RUN.includes(run.sight) && !refused("stop")) actions.push("stop");
  if (session && !refused("remove")) actions.push("remove");
  if (unsettledNotes(task).canGiveUp) actions.push("give_up");
  return actions;
}

// ---------------------------------------------------------------------------
// A start that waits for room.
// ---------------------------------------------------------------------------

/** What a start does when the project is busy, for whoever is about to ask for it. */
export const START_WORDS =
  "If the project has room, the task starts now. If it is at its limit, or its checkout is taken, the start waits instead of being refused: bot-hq starts it by itself once there is room, oldest start first, after checking the task again. The limit counts tasks in progress: a task marked done or dropped holds no place while its session is idle or asleep, so nothing is stopped to make room. You can cancel the start while it waits.";

/** What cancelling a waiting start does. */
export const CANCEL_START_WORDS =
  "The start that waits is cancelled: nothing has been launched for it, and nothing will be. If bot-hq has claimed it in the meantime, its launch goes on and is not undone.";

const WAITS_BECAUSE: Record<string, string> = {
  at_capacity: "the project is running as many tasks as its limit allows",
  checkout_in_use: "another task's session is in the project's checkout itself",
  checkout_setup_open: "checkout setup is open in this project",
  queued_behind: "earlier starts in this project wait for room first",
  registry_unreadable: "Claude Code's list of sessions could not be read at the last look",
  task_files_unread: "the project's task files could not all be read at the last look",
  brief_unread: "the task's brief could not be read at the last look",
  check_failed: "the last look could not be made",
  rechecking: "something it needs changed as it was about to start; it is looked at again",
  stop_not_known: "a stop was sent to a session to make room for it, and whether that made room is not known yet",
};

const whoAsked = (by: string) => (by === "user" ? "you" : by === "driver" ? "the Driver" : by);

/**
 * A task's start request that is not over, in words: why it waits and that nothing was
 * launched; or that it was claimed and its launch is bot-hq's now; or that its launch's
 * outcome is not known and it is never repeated by itself. Nothing is said for a request
 * that is over: the task's page lists those.
 */
export function startRequestNotes(request: StartRequestView | null): Note[] {
  if (request === null) return [];
  const asked = `asked for by ${whoAsked(request.by)}`;
  switch (request.state) {
    case "pending": {
      const why = (request.waits_because && WAITS_BECAUSE[request.waits_because]) ?? request.waits_because ?? "no room yet";
      const notes: Note[] = [{ tone: "tertiary", text: `Waiting to start (request ${request.id}, ${asked}): ${why}. Nothing has been launched yet.` }];
      // bot-hq's own words at its last look: what holds the project's places, when it is full.
      if (request.wait_text) notes.push({ tone: "neutral", text: request.wait_text });
      // The newest stop bot-hq made to make room for it, and what came of that.
      const stop = request.room_stops[request.room_stops.length - 1];
      if (stop) {
        const words = roomStopWords(stop);
        notes.push({ tone: words.state.tone === "success" ? "neutral" : words.state.tone, text: `${words.what}: ${words.state.label}.` });
      }
      return notes;
    }
    case "claimed":
      return [{ tone: "neutral", text: `Its start that waited (request ${request.id}) is being launched now. It can no longer be cancelled.` }];
    case "uncertain":
      return [
        {
          tone: "warning",
          text: `Whether its start that waited (request ${request.id}) launched is not known. It is not tried again by itself: bot-hq looks for its session, or you can give it up.`,
        },
      ];
    default:
      return [];
  }
}

const REQUEST_OUTCOME: Record<string, string> = {
  started: "started",
  not_started: "its launch did not start a session",
  stale: "not started: the task changed while it waited",
  superseded: "not started by this request: the task was started otherwise",
};

/** A start request of a task's page, in words: what it is, and what came of it. */
export function startRequestWords(request: StartRequestView): { what: string; state: Worded; detail: string | null } {
  const what = `Request ${request.id}, ${`asked for by ${whoAsked(request.by)}`}`;
  switch (request.state) {
    case "pending":
      return { what, state: { label: "waiting", tone: "tertiary" }, detail: request.wait_text };
    case "claimed":
      return { what, state: { label: "being launched", tone: "neutral" }, detail: null };
    case "uncertain":
      return { what, state: { label: "not known", tone: "warning" }, detail: request.outcome_text };
    case "cancelled":
      return { what, state: { label: `cancelled by ${whoAsked(request.cancelled_by ?? "someone")}`, tone: "neutral" }, detail: null };
    default: {
      const outcome = request.outcome ?? "settled";
      const tone: Tone = outcome === "started" ? "success" : "neutral";
      return { what, state: { label: REQUEST_OUTCOME[outcome] ?? outcome, tone }, detail: request.outcome_text };
    }
  }
}

/** The answer to cancelling a waiting start, for the strip that shows it. */
export function describeStartCancel(cancelled: StartCancelView): Outcome {
  return cancelled.cancelled
    ? { tone: "success", headline: "Cancel the waiting start: done", code: null, lines: [cancelled.text] }
    : { tone: "warning", headline: "Cancel the waiting start: not done", code: cancelled.state, lines: [cancelled.text] };
}

/** What removing the session of `run` does, for whoever is about to ask for it
 *  (`src/native/runner.rs`, `remove_of` and `remove_codex`). bot-hq reads
 *  Claude Code's list again before it removes anything. */
export function removeWords(run: Pick<RunView, "sight"> & Partial<Pick<RunView, "codex">>): string {
  if (run.codex)
    return "The run's worktree is removed and its branch kept, and its Codex thread is archived. Nothing is removed while the run still works, or while its worktree holds changes that are not committed or files that git ignores: the answer says so then.";
  if (run.sight === "gone")
    return "Claude Code no longer lists this session, so nothing is removed from it. This ends the run here and closes its terminal; its worktree stays where it is. Should Claude Code list the session again by then, it is removed with its worktree, unless work in it was not pushed.";
  return "Its session is removed from Claude Code, with its worktree, and its terminal is closed. Work that was not pushed is not thrown away by this: Claude Code keeps the session then, and says what would be lost.";
}

/** What a stop does, for whoever is about to ask for it. */
export const STOP_WORDS =
  "The session is stopped; it can be woken again. The task is put on hold first: nothing is sent to it until you take the hold off, whatever becomes of the stop. Its terminal is closed with it.";

/** What "deliver now" does, for whoever is about to ask for it. */
export const DELIVER_NOW_WORDS =
  "This stops the session and wakes it with the message that waits. If it is in the middle of a turn, that turn is cut off, and what it had not finished is not finished.";

/** What a Deliver now gives up beside its own work (#185): a stop bot-hq
 *  sent to settle the run's retired session, whose outcome is not known. */
export const GIVES_UP_A_STOP_WORDS =
  "This gives up an earlier stop that has no known outcome: if it still arrives, it stops the session again.";

/** The same, as it is said when the planner does not show such a stop: it
 *  may become one while the confirmation is open, or before the planner
 *  hears of it. */
export const MAY_GIVE_UP_A_STOP_WORDS =
  "If an earlier stop bot-hq sent to settle the session has no known outcome, this gives it up: if it still arrives, it stops the session again.";

/** The words a Deliver now is confirmed with, for this task: always one
 *  sentence on a settle stop with no known outcome, `GIVES_UP_A_STOP_WORDS`
 *  when its run is shown to have one and `MAY_GIVE_UP_A_STOP_WORDS`
 *  otherwise. */
export function deliverNowWords(task: TaskView | null | undefined): string {
  const live = task?.run ?? null;
  const givesUp = live !== null && (task?.unsettled ?? []).some((one) => one.run === live.id && one.state === "unknown" && one.settles_retired);
  return `${DELIVER_NOW_WORDS} ${givesUp ? GIVES_UP_A_STOP_WORDS : MAY_GIVE_UP_A_STOP_WORDS}`;
}

// ---------------------------------------------------------------------------
// A message, in its place in line.
// ---------------------------------------------------------------------------

export interface MessageWords extends Worded {
  detail: string | null;
  /** Whether it can be sent again (its arrival was never seen). */
  sendAgain: boolean;
  /** Whether it can be dropped. */
  drop: boolean;
  /** Whether its text is offered for a new message: it never left, and
   *  nobody sends it on for a run that is over. */
  reuse: boolean;
}

/** Where a message stands. `runOver`: the run it is for has ended. */
export function messageWords(message: Pick<MessageView, "state" | "route"> & Partial<Pick<MessageView, "from">>, runOver: boolean): MessageWords {
  const none = { detail: null, sendAgain: false, drop: false, reuse: false };
  switch (message.state) {
    case "queued":
      return runOver
        ? { label: "Never left", tone: "warning", detail: "its run was over before it could go", sendAgain: false, drop: true, reuse: true }
        : { ...none, label: "Waits", tone: "neutral", drop: true };
    case "claimed": {
      const way = message.route === "resume" ? " with a wake" : message.route === "turn_end" ? " at the end of a turn" : "";
      return { ...none, label: "On its way", tone: "primary", detail: `it left${way} and is not yet seen to arrive` };
    }
    case "accepted":
      return { ...none, label: "Arrived", tone: "success" };
    case "uncertain":
      return {
        label: "Never seen to arrive",
        tone: "warning",
        detail: `it left, and its arrival was never seen${runOver ? "; its run is over" : ""}`,
        sendAgain: true,
        drop: true,
        reuse: false,
      };
    case "cancelled":
      // A message of bot-hq's own that never left: bot-hq takes its own back when it is no longer
      // what the session is to be told (the session went on, or somebody sent it a message).
      if (message.from === "bot-hq") return { ...none, label: "Taken back", tone: "neutral", detail: "it was never sent: the session went on by itself, somebody sent it a message of their own, or it was dropped" };
      return { ...none, label: "Dropped", tone: "neutral" };
    default:
      return { ...none, label: message.state, tone: "neutral" };
  }
}

/** Who a message is from. */
export function fromWord(from: string): string {
  return from === "user" ? "You" : from === "driver" ? "The Driver" : from === "bot-hq" ? "bot-hq itself" : from;
}

/**
 * What was asked for a task, and by whom, in words. A delivery that bot-hq tried by itself
 * for a message that waited (`trigger` "at_rest") was asked for by nobody: it is on record
 * under the message's sender, and is told as bot-hq's own try for that message. Whether the
 * try was made, and what it came to, is its state and outcome, shown beside this as they are.
 */
export function opWords(op: Pick<OpView, "kind" | "by" | "trigger">): { what: string; by: string } {
  const whose = op.by === "user" ? "your" : op.by === "driver" ? "the Driver's" : `${op.by}'s`;
  if (op.trigger === "at_rest") {
    return { what: "delivery at rest, tried by bot-hq itself", by: `for ${whose} message` };
  }
  // A stop bot-hq made by itself to make room for a start that waited: on record under that
  // start's asker, who did not ask for this stop.
  if (op.trigger === "make_room") {
    return { what: "stop to make room for a waiting start, tried by bot-hq itself", by: `for ${whose} start` };
  }
  return { what: op.trigger ? `${op.kind} (set going by: ${op.trigger})` : op.kind, by: fromWord(op.by) };
}

/** The fixed word an operation's outcome opens with (`code: text`), or null. */
function outcomeCode(outcome: string | null): string | null {
  if (outcome === null) return null;
  const at = outcome.indexOf(":");
  return at > 0 ? outcome.slice(0, at) : null;
}

/**
 * A stop bot-hq made to make room for a start request, in words: whose session, and what came
 * of it. Only "stopped" says it stopped. A stop after which the list still showed a process is
 * told apart from one whose stopped state could not be confirmed (the list could not be read, or
 * no longer showed the session, or could not be told): the second is not said to be running.
 */
export function roomStopWords(stop: RoomStopView): { what: string; state: Worded; detail: string | null } {
  // Says what was tried, never that it happened: that is the state's word alone.
  const what = `Stop of task ${stop.number}'s idle session to make room (operation ${stop.op})`;
  const code = outcomeCode(stop.outcome);
  let state: Worded;
  switch (stop.state) {
    case "running":
      state = { label: stop.sending ? "being stopped" : "about to be stopped", tone: "neutral" };
      break;
    case "succeeded":
      // A later look that showed no process cannot tell this stop from anything else that ended the session.
      state =
        code === "no_process_later"
          ? { label: "no process seen later, whether by this stop or otherwise", tone: "neutral" }
          : { label: "stopped", tone: "success" };
      break;
    case "unknown":
      state =
        code === "still_running"
          ? { label: "told to stop, still shown with a process: not known whether it stops", tone: "warning" }
          : code === "stop_unconfirmed"
            ? { label: "told to stop, stopped state not confirmed: not known whether it stopped", tone: "warning" }
            : { label: "stop sent: not known whether it reached the session", tone: "warning" };
      break;
    default:
      state = { label: code === "released" ? "given up by you" : "not stopped", tone: "neutral" };
  }
  return { what, state, detail: stop.outcome };
}

/** Said beside a run's requested and reported model and effort: what each of the two is. Neither is
 *  said to be in effect, and nothing compares them. */
export const REQUESTED_NOTE =
  "Requested at start: what its start asked for. Reported by its session: what the session's own record says its newest answered reply ran on, and when. A requested alias is not the id the record shows, so the two can differ in words alone.";

/**
 * The Claude model and effort a run's start requested, in words, each as it was saved. A field
 * the start left out is "none requested"; a start that saved no selection that can be read, as one
 * from before bot-hq saved them, has both "not recorded". Nothing is made up.
 */
export function requestedWords(requested: RequestedView | null): { model: string; effort: string; recorded: boolean } {
  if (requested === null) return { model: "not recorded", effort: "not recorded", recorded: false };
  return { model: requested.model ?? "none requested", effort: requested.effort ?? "none requested", recorded: true };
}

/**
 * What a run's session reported running on: the model and effort of the newest reply its own
 * record shows the API answered, and that reply's time, as the watcher wrote them down. `null`
 * while its record has shown none. A reply that named no effort reports "none reported".
 */
export function reportedWords(
  run: Pick<RunView, "model_seen" | "effort_seen" | "model_seen_at">,
): { model: string; effort: string; at: string | null } | null {
  if (!run.model_seen) return null;
  return { model: run.model_seen, effort: run.effort_seen ?? "none reported", at: run.model_seen_at ?? null };
}

/** What is said of a run whose session has reported nothing: not yet while it goes on, none once it is over.
 *  Of a Codex run nothing is ever written down: the watcher reads Claude Code's records (`src/native/watch.rs`). */
export function notReportedWords(run: Pick<RunView, "ended_at"> & Partial<Pick<RunView, "codex">>): string {
  if (run.codex) return "bot-hq does not record this for a Codex run";
  return run.ended_at ? "none read from its record" : "not yet: read from its record once it has answered";
}

/**
 * The board's words on a run's model: what the run holds of its start's request (its saved row's
 * label, the model, the effort) beside what its session reported (`reportedWords`). A run that
 * holds no request, because its start named none or because it began before runs held one (the
 * task's page reads the start's own record), has only what was reported; `null` when there is
 * neither. Nothing here compares the two: a requested alias is not the reported id.
 */
export function modelWords(
  run: Pick<RunView, "model_label" | "model_asked" | "effort_asked" | "model_seen" | "effort_seen" | "model_seen_at" | "ended_at"> &
    Partial<Pick<RunView, "codex">>,
): { requested: string | null; reported: string; at: string | null } | null {
  const holds = Boolean(run.model_label || run.model_asked || run.effort_asked);
  const reported = reportedWords(run);
  if (!holds && reported === null) return null;
  const requested = holds
    ? [run.model_label ? `row ${run.model_label}` : null, `model ${run.model_asked ?? "none requested"}`, `effort ${run.effort_asked ?? "none requested"}`]
        .filter((part): part is string => part !== null)
        .join(" · ")
    : null;
  return {
    requested,
    reported: reported ? `model ${reported.model} · effort ${reported.effort}` : notReportedWords(run),
    at: reported?.at ?? null,
  };
}

/** What sending again can do, for whoever is about to. */
export const SEND_AGAIN_WORDS =
  "The old message is closed, and its text waits again as a new message in the old one's place. If a wake carried the old message and what came of that wake is not known, that wake is given up. A wake that was given up and arrives after all still wakes the session with the old message: the session may then be told the same thing twice.";

// ---------------------------------------------------------------------------
// What a command answered with.
// ---------------------------------------------------------------------------

/** What a call that failed came to. */
export interface Failure {
  /** The backend refused it: nothing was done. `false`: whether anything was done is not known. */
  sure: boolean;
  words: string;
}

/**
 * A failed call, read for what it proves. Only the backend's own refusals
 * (a conflict, or a request it does not allow) say that nothing was done.
 * Everything else, a lost answer, an area that could not be reached, proves
 * nothing: the word may have been taken.
 */
export function failureOf(error: unknown): Failure {
  const kind = error && typeof error === "object" && "kind" in error ? (error as { kind: unknown }).kind : null;
  const words = error && typeof error === "object" && "message" in error ? String((error as { message: unknown }).message) : String(error);
  return { sure: kind === "Conflict" || kind === "Validation", words };
}

const STATE_WORDS: Record<string, { word: string; tone: Tone }> = {
  succeeded: { word: "done", tone: "success" },
  // It did not do what was asked. The word promises nothing more: what was
  // left, and whether asking again makes sense, is in the answer's own words.
  failed: { word: "not done", tone: "error" },
  unknown: { word: "not known", tone: "warning" },
  nothing: { word: "nothing was done", tone: "neutral" },
  // Nothing was launched now: the start waits for room as a request.
  waiting: { word: "waiting for room", tone: "tertiary" },
};

const stateWords = (state: string) => STATE_WORDS[state] ?? { word: state, tone: "neutral" as Tone };

/** A report: its state in a word, its code, and its words as they are. */
export function describeReport(what: string, report: ReportView): Outcome {
  const said = stateWords(report.state);
  return { tone: said.tone, headline: `${what}: ${said.word}`, code: report.code, lines: [report.text] };
}

/** What became of a line for a task's log: the library's own account of the
 *  write, or why there is none. `bad`: the answer is not all well. */
function logLines(log: LogLineView): { lines: string[]; bad: boolean } {
  if (!log.written) {
    return {
      lines: [
        `The line for the task's log was NOT written: ${log.why_not ?? "no reason was given"}. It is not tried again by itself: a write that broke off may have landed.`,
      ],
      bad: true,
    };
  }
  const lines = log.account ? [`The task's log: ${log.account}`] : [];
  if (log.warning) lines.push(log.warning);
  return { lines, bad: log.warning !== null };
}

export function describeStarted(started: TaskStartedView): Outcome {
  const outcome = describeReport("Start", started.report);
  if (started.log) {
    const log = logLines(started.log);
    outcome.lines.push(...log.lines);
    // What was done is done; but the answer is not all well.
    if (log.bad && outcome.tone === "success") outcome.tone = "warning";
  }
  if (started.left_over) outcome.lines.push(started.left_over);
  return outcome;
}

const STATUS_SAID: Record<string, string> = { idea: "an idea", agreed: "agreed", done: "done", dropped: "dropped" };

export function describeMarked(marked: MarkedView): Outcome {
  const what = STATUS_SAID[marked.status] ?? marked.status;
  if (marked.log === null) {
    return { tone: "neutral", headline: `The task is ${what} already`, code: null, lines: ["Nothing was changed, and nothing was noted."] };
  }
  const log = logLines(marked.log);
  const lines = marked.unarchived ? ["It is no longer archived: only a done task stays in the archive.", ...log.lines] : [...log.lines];
  // A dropped task's session is told to stop by bot-hq: what became of that, in its words.
  if (marked.session !== null) lines.push(`Its session: ${marked.session}`);
  return { tone: log.bad ? "warning" : "success", headline: `The task is ${what} now`, code: null, lines };
}

export function describeCreated(created: CreatedView): Outcome {
  return {
    tone: created.warning ? "warning" : "success",
    headline: `Task ${created.number} was made, as an idea`,
    code: null,
    lines: created.warning ? [created.account, created.warning] : [created.account],
  };
}

/** What became of sending a saved message on. A message that is saved is told
 *  as saved whatever this says, so nothing here is an error. */
function sentOn(report: ReportView): { tone: Tone; lines: string[] } {
  const said = stateWords(report.state);
  const lines = [`Sending it on: ${said.word}. ${report.text}`];
  const doubt = report.state === "failed" || report.state === "unknown";
  if (doubt) lines.push("It is saved under that name: do not send it a second time.");
  return { tone: doubt ? "warning" : said.tone, lines };
}

export function describeFollowUp(sent: FollowUpView): Outcome {
  const on = sentOn(sent.report);
  return { tone: on.tone, headline: `The message is saved (${sent.tag})`, code: sent.report.code, lines: on.lines };
}

/** `hasSession`: whether the task has a session now, and so a box to write a new message in. */
export function describeSentAgain(again: SentAgainView, hasSession = true): Outcome {
  if (again.outcome === "run_over") {
    return {
      tone: "warning",
      headline: "Not sent again: the run it was for is over",
      code: null,
      lines: [
        hasSession
          ? "Nothing was queued. Its text is in the message box, for a new message to the session the task has now."
          : "Nothing was queued, and the task has no session now to write a new message to. Its text stays with the message it was.",
      ],
    };
  }
  const on = sentOn(again.report);
  return {
    tone: on.tone,
    headline: `Sent again: it waits as ${again.tag}, in the old message's place`,
    code: again.report.code,
    lines: [
      ...on.lines,
      "A wake that carried the old message and was given up can still arrive: the session may then be told the same thing twice.",
    ],
  };
}

/** A hold that was put on, or taken off. (The command answers with nothing: it either did it or is an error.) */
export function describeHold(on: boolean): Outcome {
  return on
    ? { tone: "success", headline: "The task is on hold", code: null, lines: ["None of its messages is delivered until you take the hold off."] }
    : { tone: "success", headline: "The hold is off", code: null, lines: ["Its messages are delivered again."] };
}

export function describeCancel(dropped: boolean): Outcome {
  return dropped
    ? { tone: "success", headline: "The message was dropped", code: null, lines: [] }
    : { tone: "neutral", headline: "Nothing was dropped", code: null, lines: ["The message has left, has arrived, or was dropped before."] };
}

export function describeViewClose(closed: boolean): Outcome {
  return closed
    ? { tone: "success", headline: "The terminal was closed", code: null, lines: [] }
    : { tone: "neutral", headline: "Nothing was closed", code: null, lines: ["That view was not the task's newest any more."] };
}

export function describeLook(look: LookView): Outcome {
  const lines: string[] = [];
  if (!look.complete) {
    lines.push("Not every file under tasks/ could be read: nothing is said to be gone, and no problem is cleared.");
  }
  for (const problem of look.problems) lines.push(`${problem.path}: ${problem.why}`);
  if (lines.length === 0) lines.push("Every file under tasks/ was read, and none has a problem.");
  return {
    tone: look.complete && look.problems.length === 0 ? "success" : "warning",
    headline: "The task files were looked at",
    code: null,
    lines,
  };
}

/**
 * The word Claude Code asks for before it throws work away, from its own
 * refusal of a removal (`… claude rm <id> --discard-unpushed <word>`). It is
 * given back only on the user's second, explicit asking; whether it is a word
 * `claude rm` prints is the backend's to check.
 */
export function discardWord(refusal: string): string | null {
  return /--discard-unpushed\s+(\S+)/.exec(refusal)?.[1] ?? null;
}

// ---------------------------------------------------------------------------
// Where the planner stands.
// ---------------------------------------------------------------------------

/** What to say above the planner, when something is to be said. */
export function healthNotice(health: NativeHealthView): Outcome | null {
  const noted = health.note ? [health.note] : [];
  switch (health.standing) {
    case "ready":
      break;
    case "starting":
      return { tone: "neutral", headline: "The planner is starting", code: null, lines: [] };
    case "unavailable":
      return { tone: "error", headline: "The planner is not available in this run of the app", code: null, lines: noted };
    case "closing":
      return { tone: "neutral", headline: "The app is closing", code: null, lines: noted };
    default:
      return { tone: "neutral", headline: `The planner is ${health.standing}`, code: null, lines: noted };
  }
  const lines: string[] = [];
  if (health.watcher?.list_readable === false) {
    lines.push("Claude Code's list of sessions could not be read at the last look.");
  }
  if (health.watcher?.trouble) lines.push(health.watcher.trouble);
  if (health.late_end) lines.push(health.late_end);
  if (lines.length === 0) return null;
  return { tone: "warning", headline: "What the sessions are doing may be out of date", code: null, lines };
}

const PUSH_WORDS: Record<string, Note> = {
  pushed: { tone: "success", text: "The library's last push went through." },
  up_to_date: { tone: "success", text: "At the library's last push its remote had everything already." },
  no_remote: { tone: "neutral", text: "The library is kept on this computer only: it has no remote to push to." },
  refused: { tone: "error", text: "The library's last push was refused: a credential-shaped file is tracked in it." },
  failed: { tone: "error", text: "The library's last push failed." },
  broke: { tone: "warning", text: "What became of the library's last push is not known." },
};

/**
 * What the last push of the WHOLE library came to: of any project's write,
 * and of the classic sessions' too. It says nothing about one file, and it is
 * the latest attempt, not a list of all of them. No attempt in this run of
 * the app is not "everything is pushed".
 */
export function pushWords(push: LibraryPushView | null): Note & { at: string | null; summary: string | null } {
  if (push === null) {
    return {
      tone: "neutral",
      text: "No push of the library has been tried in this run of the app. That does not say that everything is pushed.",
      at: null,
      summary: null,
    };
  }
  const said = PUSH_WORDS[push.kind] ?? { tone: "neutral" as Tone, text: `The library's last push: ${push.kind}.` };
  return { ...said, at: push.at, summary: push.summary || null };
}

/** A project's tasks in numbers. `alive` counts sessions last seen with a
 *  process, an idle one of a finished task too, which takes no place under the
 *  project's limit; `running`, every run not yet over, also counts the
 *  finished tasks whose session only sleeps. */
export function projectCounts(project: NativeProjectView): string {
  const archived = project.archived > 0 ? ` (${project.archived} archived)` : "";
  const alive = project.alive === 0 ? "no session" : plural(project.alive, "session", "sessions");
  return `${plural(project.tasks, "task", "tasks")}${archived} · ${alive} seen running · at most ${project.max_running} at a time`;
}

// ---------------------------------------------------------------------------
// A project's pause
// ---------------------------------------------------------------------------

/** What a pause does, said before it is made. */
export const PAUSE_WORDS =
  "Every session of this project's tasks that is alive is told to stop, an idle one too. That interrupts turns and ends commands the sessions have running; each session's conversation and worktree are kept. " +
  "Until you resume the project nothing in it is started, woken or sent anything. Resume continues the conversations that were interrupted; it cannot bring back a command that was ended, and it sets nothing going in a session that was idle. " +
  "This is about this project's native tasks only: not classic sessions.";

/** The same, for every enabled project. */
export const PAUSE_ALL_WORDS =
  "Every enabled project is paused (one that is paused already keeps its own pause, and is looked at again): " +
  PAUSE_WORDS.replace("this project's tasks", "their tasks").replace("resume the project nothing in it", "resume them nothing in them").replace("about this project's native tasks only", "about those projects' native tasks only");

/** Who paused a project, in words. */
function pausedBy(by: string | null): string {
  if (by === "user") return "you";
  if (by === "driver") return "the Driver";
  if (by === "user:all") return "you, with every project";
  return by ?? "somebody";
}

/**
 * What stands of a paused project: since when and by whom, what bot-hq's
 * last look saw of its tasks' sessions (never "quiet" on a look that could
 * not tell of one), and how many interrupted sessions a resume continues.
 * `null` for a project that is not paused.
 */
export function pauseNote(project: Pick<NativeProjectView, "paused_at" | "paused_by" | "alive" | "untold" | "to_continue">): Note | null {
  if (project.paused_at === null) return null;
  const seen =
    project.alive > 0
      ? `${plural(project.alive, "session of its tasks is", "sessions of its tasks are")} still seen alive: it is not quiet. Pause it again to stop what is left.`
      : project.untold > 0
        ? `No session of its tasks is seen alive, but of ${plural(project.untold, "session", "sessions")} Claude Code's list does not tell: it is not confirmed quiet.`
        : "Every session of its tasks was seen with no process at bot-hq's last look (its native tasks only: not classic sessions).";
  const owed = project.to_continue > 0 ? ` ${plural(project.to_continue, "interrupted session is", "interrupted sessions are")} continued when it is resumed.` : "";
  return {
    tone: project.alive > 0 || project.untold > 0 ? "warning" : "neutral",
    text: `Paused since ${project.paused_at} by ${pausedBy(project.paused_by)}: nothing in it is started, woken or sent anything. ${seen}${owed}`,
  };
}

/** What a pause came to, task by task. */
export function describePause(view: ProjectPauseView): Outcome {
  const lines = view.sessions.map((one) => `Task ${one.number}: ${one.text}`);
  if (view.sessions.length === 0) lines.push("None of its tasks has a session that is not over.");
  if (view.quiet) {
    return {
      tone: "success",
      headline: `${view.project} is paused: every session of its tasks was seen stopped`,
      code: null,
      lines: [...lines, "That is of this project's native tasks only. Classic sessions are not part of it."],
    };
  }
  return {
    tone: "warning",
    headline: `${view.project} is paused, but not every session of its tasks is confirmed stopped`,
    code: null,
    lines: [...lines, "Nothing in it is started, woken or sent anything meanwhile. Pause it again once what is named above is settled."],
  };
}

/** What a resume came to. */
export function describeResume(view: ProjectResumeView): Outcome {
  if (!view.resumed) {
    const why = view.why === "paused_by_itself" ? "It was paused by itself, not with every project: resume it on its own page." : "It is not paused.";
    return { tone: "neutral", headline: `${view.project} was not resumed`, code: view.why, lines: [why] };
  }
  const lines: string[] = [];
  if (view.continued.length > 0) {
    lines.push(`Continued with a message of bot-hq's own: ${view.continued.map((number) => `task ${number}`).join(", ")}.`);
  }
  for (const kept of view.kept) lines.push(`Task ${kept.number} was interrupted and is not continued yet; bot-hq asks again by itself. ${kept.why}`);
  if (lines.length === 0) lines.push("No session had been interrupted that is still to be continued. A session that was idle stays asleep until something is sent to it.");
  return { tone: view.kept.length > 0 ? "warning" : "success", headline: `${view.project} is resumed`, code: null, lines };
}

/** How many of a project's tasks may run at a time: what the limit can be set
 *  to. The backend holds the same bounds and refuses anything else
 *  (`MOST_AT_ONCE`, `src/native/area.rs`). */
export const LIMIT_BOUNDS = { least: 1, most: 12 } as const;

/** The limit a draft says, or null when it is not a whole number within the
 *  bounds: nothing else is sent to be saved. Digits only, so "2.5", "1e1" and
 *  "-1" say nothing, whatever a number box lets through. */
export function limitOf(draft: string): number | null {
  const text = draft.trim();
  if (!/^[0-9]+$/.test(text)) return null;
  const limit = Number(text);
  return limit >= LIMIT_BOUNDS.least && limit <= LIMIT_BOUNDS.most ? limit : null;
}

// ---------------------------------------------------------------------------
// A task's terminal.
// ---------------------------------------------------------------------------

let ticks = 0;

/**
 * The next number in the one order this window keeps of what it asks the
 * backend for and of the answers it takes. A reading is stamped when it is
 * ASKED FOR, an opening when its answer is taken: so "this reading was asked
 * for after that opening had answered" is a comparison of two numbers, and
 * neither the time a reading took nor the time that has passed since says
 * anything.
 */
export function tick(): number {
  ticks += 1;
  return ticks;
}

/**
 * Whether the view this screen opened has ended.
 *
 * `opening`: the run whose terminal was opened, and the tick at which the
 * opening's answer was taken. `read`: a reading of the task, the tick at
 * which it was asked for, and what it shows.
 *
 * A reading that was asked for before the opening had answered may be from
 * before the opening, however late it comes back: it says nothing. One that
 * was asked for afterwards is from after the opening was written down, so it
 * settles the matter at once: the view has ended when the task's run is
 * another one by then (or over), or when the run is no longer open in a
 * view. A client that ended at once is told the same way, without waiting.
 */
export function viewHasEnded(
  opening: { run: number; at: number },
  read: { issued: number; run: number | null; attached: boolean },
): boolean {
  if (read.issued <= opening.at) return false;
  if (read.run !== opening.run) return true;
  return !read.attached;
}
