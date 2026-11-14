// A project's Driver, for its panel: the words it stands in, what a message
// would be for, a message's own id, who said a saved turn and what became of
// handing it over, the order of what was said and done, and Codex's own
// requests to the user with the answers each one offers. Pure (no React, no
// `invoke`), so every word and every rule here is pinned by
// `nativeDriver.test.ts`.
//
// Three things hold throughout:
//
// - **What the backend says is passed on as it is.** A reason, a refusal, a
//   record's standing: none is reworded here, and a word this file does not
//   know is shown raw rather than swallowed.
// - **An answer is what Codex offered, exactly.** A button's answer is built
//   from the request's own body: the decision as it was listed, the
//   permissions as they were asked. Nothing is offered that the request did
//   not offer, and a request that cannot be read offers nothing.
// - **Only the user's own turns are the user's.** A label this file does not
//   know is an unknown sender, never "You".

import type { DriverActivityView, DriverStandingView, DriverStatusView, DriverThreadView, DriverTurnView } from "./bindings";
import type { Note, Tone, Worded } from "./nativeTasks";

// ---------------------------------------------------------------------------
// Where the Driver stands.
// ---------------------------------------------------------------------------

export interface Standing {
  label: string;
  tone: Tone;
  lines: string[];
}

/** What Codex reported of the thread: the user's own settings. What it did
 *  not report is said as that for the three that decide what the Driver may
 *  do, and left out for the rest. */
function threadLines(thread: DriverThreadView | null): string[] {
  if (!thread) return ["What Codex reported of the conversation's thread is not there."];
  const or = (value: string | null) => value ?? "not reported";
  const lines = [`Model: ${thread.model && thread.model_provider ? `${thread.model} (${thread.model_provider})` : or(thread.model)}`, `Approval policy: ${or(thread.approval_policy)}`];
  if (thread.approvals_reviewer) lines.push(`Approvals reviewed by: ${thread.approvals_reviewer}`);
  lines.push(`Sandbox: ${or(thread.sandbox)}`);
  if (thread.cwd) lines.push(`Folder: ${thread.cwd}`);
  if (thread.reasoning_effort) lines.push(`Reasoning effort: ${thread.reasoning_effort}`);
  lines.push("These are your own Codex settings, as Codex reported them when the conversation began. bot-hq set none of them.");
  return lines;
}

export function standingOf(standing: DriverStandingView): Standing {
  const why = standing.why ? [`Why: ${standing.why}`] : [];
  switch (standing.kind) {
    case "absent":
      return {
        label: "Not started",
        tone: "neutral",
        lines: ["The project's Driver has not been started in this run of bot-hq. Your first message starts it: a Codex process under your own Codex home, in your own checkout of the project."],
      };
    case "starting":
      return { label: "Starting", tone: "primary", lines: ["Codex is being started for this conversation."] };
    case "running":
      return { label: "Running", tone: "success", lines: threadLines(standing.thread) };
    case "ending":
      return { label: "Ending", tone: "warning", lines: [...why, ...(standing.held_up ? [`Its end waits for: ${standing.held_up}`] : [])] };
    case "ended":
      return {
        label: "Ended",
        tone: "neutral",
        lines: [...why, ...(standing.exit ? [`Its process: ${standing.exit}`] : []), ...(standing.under_it ? [`Under it: ${standing.under_it}`] : []), "Your next message begins a new conversation."],
      };
    case "not_started":
      return { label: "Could not be started", tone: "error", lines: [...why, "Your next message tries again, as a new conversation."] };
    case "lost":
      return { label: "Lost", tone: "error", lines: [...why, "Nothing saw its process end. The project's Driver takes no message until bot-hq is started again."] };
    default:
      return { label: standing.kind, tone: "neutral", lines: why };
  }
}

// ---------------------------------------------------------------------------
// A message: what it would be for, and its own id.
// ---------------------------------------------------------------------------

export interface Composer {
  /** Whether a message can be written for the Driver as it stands. */
  can: boolean;
  /** The conversation a message is for; `null` when it is to begin one. */
  conversation: string | null;
  hint: string;
}

/**
 * What a message written now would be for. The status names the conversation
 * that is there "or else the last one of this run": a conversation that has
 * ended is not what a new message is for, so the standing decides, and the
 * name is used only for a conversation that is starting or running.
 */
export function composerFor(status: DriverStatusView | null): Composer {
  const no = (hint: string): Composer => ({ can: false, conversation: null, hint });
  if (!status) return no("Where the Driver stands has not been read yet.");
  switch (status.standing.kind) {
    case "absent":
    case "ended":
    case "not_started":
      return { can: true, conversation: null, hint: "Your message begins a new conversation and starts the project's Driver." };
    case "starting":
    case "running":
      if (!status.conversation) return no("The conversation that is there has no name here. Nothing is sent blind.");
      return {
        can: true,
        conversation: status.conversation,
        hint: status.standing.kind === "starting" ? "Codex is being started. Your message is saved, and handed over once the conversation runs." : "",
      };
    case "ending":
      return no("The conversation is ending. A message can begin a new one once it has ended.");
    case "lost":
      return no("The project's Driver is lost. It takes no message until bot-hq is started again.");
    default:
      return no(`Where the Driver stands is not something this window knows (${status.standing.kind}).`);
  }
}

/**
 * A message as it was sent: the project it is for, its own id, its text, and
 * the conversation it was written for (`null`: it was to begin one). All four
 * are fixed when the attempt is made, before anything is asked, and never
 * change: an attempt that is tried again is tried again as it was.
 */
export interface Attempt {
  project: string;
  request: string;
  text: string;
  conversation: string | null;
}

/**
 * The attempt to send `text` for `project`. `unconfirmed` is an earlier
 * attempt whose answer never said whether it was taken: the same text again
 * is that same message, whole, under the same id and for the conversation it
 * was written for, whatever conversation is there by now. So a message that
 * was saved and whose answer got lost is found again, and one that was not
 * saved is not quietly sent to a conversation it was not written for: the
 * backend says what became of it, and a new message is a new click. Another
 * text is another message: a new id, and `target` as it is now.
 */
export function attemptFor(unconfirmed: Attempt | null, project: string, text: string, target: string | null, mint: () => string): Attempt {
  if (unconfirmed && unconfirmed.project === project && unconfirmed.text === text) return unconfirmed;
  return { project, request: mint(), text, conversation: target };
}

/** What a call that failed came to. */
export interface Failure {
  /** The backend refused it: nothing was done. `false`: whether anything was done is not known. */
  sure: boolean;
  words: string;
}

/**
 * A failed call, read for what it proves. Only the backend's own refusals
 * (a conflict, or a request it does not allow) say that nothing was done.
 * Everything else, a lost answer, a keeper that went away before it answered,
 * an area that could not be reached, proves nothing: the word may have been
 * taken.
 */
export function failureOf(error: unknown): Failure {
  const kind = error && typeof error === "object" && "kind" in error ? (error as { kind: unknown }).kind : null;
  const words = error && typeof error === "object" && "message" in error ? String((error as { message: unknown }).message) : String(error);
  return { sure: kind === "Conflict" || kind === "Validation", words };
}

// ---------------------------------------------------------------------------
// A saved turn.
// ---------------------------------------------------------------------------

export function speakerOf(turn: DriverTurnView): Worded {
  switch (turn.from) {
    case "user":
      return { label: "You", tone: "primary" };
    case "driver":
      return { label: "Driver", tone: "tertiary" };
    case "automated":
      return { label: "bot-hq", tone: "neutral" };
    default:
      return { label: "Unknown sender", tone: "warning" };
  }
}

/**
 * What became of handing a message to Codex, when that is worth a line: a
 * message of the user's, or bot-hq's own message of a task's turn end (which
 * is not sent when the turn's end was no longer held open, and says so). A
 * message of the Driver's is handed nowhere. `submitted` is quiet: Codex took
 * the request (that the Driver read
 * the message is not said by it, and not here). A row that says `waiting` or
 * `handing` and that nobody holds (`left`) is told as that, never as work
 * under way, and with no more than its row says: why nobody holds it is not
 * known here (an earlier run of the app may have left it, or this run could
 * not write what became of it), so nothing is said of that.
 */
export function deliveryNote(turn: DriverTurnView): Note | null {
  if ((turn.from !== "user" && turn.from !== "automated") || turn.delivery === null) return null;
  const note = turn.delivery_note;
  if (turn.left && turn.delivery === "waiting") {
    return { tone: "warning", text: "It is saved, and nothing holds it to hand it over. It was not sent, and nothing sends it by itself." };
  }
  if (turn.left && turn.delivery === "handing") {
    return { tone: "warning", text: "Its hand-over was begun, and nothing holds it any more: what became of it is not on record." };
  }
  switch (turn.delivery) {
    case "submitted":
      return null;
    case "waiting":
      return { tone: "neutral", text: "Saved. It waits to be handed to Codex." };
    case "handing":
      return { tone: "neutral", text: "It is being handed to Codex." };
    case "not_sent":
      return { tone: "error", text: note ? `Not sent: ${note}` : "Not sent." };
    case "unknown":
      return { tone: "warning", text: note ? `Whether Codex got this is not known: ${note}` : "Whether Codex got this is not known." };
    default:
      return { tone: "warning", text: `Its hand-over is on record as: ${turn.delivery}` };
  }
}

// ---------------------------------------------------------------------------
// What was said and what the Driver did, in one order.
// ---------------------------------------------------------------------------

export type Entry = { kind: "turn"; key: string; turn: DriverTurnView } | { kind: "activity"; key: string; entry: DriverActivityView };

/**
 * The saved turns (oldest first, as a page gives them) with what the Driver
 * did between them. Each thing it did was noted after a turn: it stands after
 * that turn, in the order it was noted. What was noted after no turn, or after
 * a turn older than the first one shown, stands first.
 */
export function timeline(turns: DriverTurnView[], activity: DriverActivityView[]): Entry[] {
  const did = [...activity].sort((a, b) => a.seq - b.seq);
  const act = (entry: DriverActivityView): Entry => ({ kind: "activity", key: `a${entry.seq}`, entry });
  const first = turns.length > 0 ? turns[0].id : null;
  const out: Entry[] = did.filter((entry) => entry.after_turn === null || first === null || entry.after_turn < first).map(act);
  turns.forEach((turn, i) => {
    out.push({ kind: "turn", key: `t${turn.id}`, turn });
    const next = turns[i + 1]?.id ?? Infinity;
    for (const entry of did) {
      if (entry.after_turn !== null && entry.after_turn >= turn.id && entry.after_turn < next) out.push(act(entry));
    }
  });
  return out;
}

/**
 * The turns read so far with a page that was just read: each turn once, the
 * page's own row in place of an older reading of it (what became of a
 * hand-over is told as it stands now), oldest first.
 */
export function mergeTurns(kept: DriverTurnView[], page: DriverTurnView[]): DriverTurnView[] {
  const byId = new Map<number, DriverTurnView>();
  for (const turn of kept) byId.set(turn.id, turn);
  for (const turn of page) byId.set(turn.id, turn);
  return [...byId.values()].sort((a, b) => a.id - b.id);
}

const ACTIVITY: Record<string, string> = {
  tool: "Tool",
  command: "Command",
  files: "Files",
  mcp: "MCP tool",
  web_search: "Web search",
  sub_agent: "Sub-agent",
  note: "Note",
};

/** The kind of a thing the Driver did, in a word; one this file does not know as it is. */
export function activityLabel(kind: string): string {
  return ACTIVITY[kind] ?? kind;
}

// ---------------------------------------------------------------------------
// Codex's own requests to the user.
// ---------------------------------------------------------------------------

const COMMAND = "item/commandExecution/requestApproval";
const FILES = "item/fileChange/requestApproval";
const PERMISSIONS = "item/permissions/requestApproval";
const QUESTIONS = "item/tool/requestUserInput";
/** The decisions an approval offers when it lists none. */
const PLAIN_DECISIONS = ["accept", "acceptForSession", "decline", "cancel"];

export interface RequestLine {
  label: string;
  text: string;
}

/** One answer the user can give by a click. */
export interface Choice {
  label: string;
  /** What the answer does: this file's words for what Codex's own schema says of it. */
  gloss: string;
  tone: Tone;
  /** What is sent, exactly. */
  answer: unknown;
}

export interface Question {
  id: string;
  header: string;
  question: string;
  options: { label: string; description: string }[];
  /** Anything may be answered: it has no options, or says that another answer may be given. */
  free: boolean;
  /** Codex marked the answer as secret: it is sent, and kept nowhere. */
  secret: boolean;
}

export interface RequestModel {
  kind: "command" | "files" | "permissions" | "questions" | "other";
  title: string;
  /** Codex's own id of the item the request belongs to, when it names one. */
  item: string | null;
  lines: RequestLine[];
  choices: Choice[];
  questions: Question[];
  /** Everything Codex sent, to be read as it came. */
  raw: string;
}

type Body = Record<string, unknown>;
const isObject = (value: unknown): value is Body => typeof value === "object" && value !== null && !Array.isArray(value);
const given = (value: unknown) => value !== undefined && value !== null;
/** A value for showing: a text as it is, anything else as JSON. */
const shown = (value: unknown) => (typeof value === "string" ? value : JSON.stringify(value));

/** A decision on a command or on a change to files, in words. The gloss says
 *  what Codex's own schema says the decision does (read at version 0.163.0),
 *  in this file's words. A decision the schema does not name is shown by its
 *  own name, and said to be one this window does not know. */
function decisionWords(decision: unknown, files: boolean): { label: string; gloss: string; tone: Tone } {
  const what = files ? "The files are changed" : "The command runs";
  const not = files ? "The files are not changed" : "The command does not run";
  if (typeof decision === "string") {
    switch (decision) {
      case "accept":
        return { label: "Approve", gloss: `${what}.`, tone: "primary" };
      case "acceptForSession":
        return {
          label: "Approve for the session",
          gloss: files ? `${what}, and Codex does not ask again about later changes to the same files.` : `${what}, and Codex does not ask again for what its approval for the session covers.`,
          tone: "warning",
        };
      case "decline":
        return { label: "Decline", gloss: `${not}. The Driver goes on with its turn.`, tone: "neutral" };
      case "cancel":
        return { label: "Decline and interrupt the turn", gloss: `${not}, and the turn is interrupted.`, tone: "neutral" };
      default:
        return { label: decision, gloss: "A decision this window does not know. It is sent as Codex offered it.", tone: "neutral" };
    }
  }
  if (isObject(decision)) {
    const name = Object.keys(decision)[0];
    const held = name === undefined ? undefined : decision[name];
    if (name === "acceptWithExecpolicyAmendment") {
      const rule = isObject(held) ? held.execpolicy_amendment : undefined;
      return {
        label: "Approve, and allow commands like it",
        gloss: `${what}, and this rule lets matching commands run without asking: ${Array.isArray(rule) ? rule.join(" ") : shown(held)}`,
        tone: "warning",
      };
    }
    if (name === "applyNetworkPolicyAmendment") {
      const rule = isObject(held) && given(held.network_policy_amendment) ? held.network_policy_amendment : held;
      return { label: "Apply this network rule", gloss: `A lasting rule for this host: ${shown(rule)}`, tone: "warning" };
    }
    return { label: name ?? "A decision without a name", gloss: shown(decision), tone: "neutral" };
  }
  return { label: shown(decision), gloss: "A decision this window does not know. It is sent as Codex offered it.", tone: "neutral" };
}

const decisions = (list: unknown[], files: boolean): Choice[] => list.map((decision) => ({ ...decisionWords(decision, files), answer: { decision } }));

/** The questions of a request for the user's input, or `null` when they
 *  cannot be read whole: each needs an id of its own, and its marks have to
 *  be a yes or a no. A guess would answer something that was not asked. */
function questionsOf(body: Body): Question[] | null {
  const list = body.questions;
  if (!Array.isArray(list) || list.length === 0) return null;
  const out: Question[] = [];
  for (const one of list) {
    if (!isObject(one) || typeof one.id !== "string" || out.some((earlier) => earlier.id === one.id)) return null;
    const mark = (value: unknown) => (value === undefined || value === null ? false : typeof value === "boolean" ? value : null);
    const [other, secret] = [mark(one.isOther), mark(one.isSecret)];
    if (other === null || secret === null) return null;
    const options: Question["options"] = [];
    if (given(one.options)) {
      if (!Array.isArray(one.options)) return null;
      for (const option of one.options) {
        if (!isObject(option) || typeof option.label !== "string") return null;
        options.push({ label: option.label, description: typeof option.description === "string" ? option.description : "" });
      }
    }
    out.push({
      id: one.id,
      header: typeof one.header === "string" ? one.header : "",
      question: typeof one.question === "string" ? one.question : "",
      options,
      free: other || options.length === 0,
      secret,
    });
  }
  return out;
}

/**
 * A request of Codex's, for showing: what it is, its own words, and the
 * answers it offers. `method` is Codex's name of its kind and `bodyJson` its
 * body as Codex sent it. A request that cannot be read, or whose kind this
 * file does not know, is shown as it came, with nothing to click.
 */
export function requestModel(method: string, bodyJson: string): RequestModel {
  let body: unknown;
  try {
    body = JSON.parse(bodyJson);
  } catch {
    return { kind: "other", title: "A request of Codex's that cannot be read here", item: null, lines: [], choices: [], questions: [], raw: bodyJson };
  }
  const raw = JSON.stringify(body, null, 2);
  const other = (title: string): RequestModel => ({ kind: "other", title, item: null, lines: [], choices: [], questions: [], raw });
  if (!isObject(body)) return other(method);
  const item = typeof body.itemId === "string" ? body.itemId : null;
  const line = (label: string, value: unknown): RequestLine[] => (given(value) ? [{ label, text: shown(value) }] : []);
  switch (method) {
    case COMMAND: {
      const offered = given(body.availableDecisions) ? body.availableDecisions : PLAIN_DECISIONS;
      return {
        kind: "command",
        title: "Codex asks to run a command",
        item,
        lines: [
          { label: "Command", text: given(body.command) ? shown(body.command) : "not given" },
          ...line("In", body.cwd),
          ...line("Why", body.reason),
          ...line("Extra permissions", body.additionalPermissions),
          ...line("Network", body.networkApprovalContext),
        ],
        choices: Array.isArray(offered) ? decisions(offered, false) : [],
        questions: [],
        raw,
      };
    }
    case FILES:
      return {
        kind: "files",
        title: "Codex asks to change files",
        item,
        lines: [...line("Why", body.reason), ...(given(body.grantRoot) ? [{ label: "It also asks to write under", text: `${shown(body.grantRoot)} (for the rest of the session; Codex marks this as unstable)` }] : [])],
        choices: decisions(PLAIN_DECISIONS, true),
        questions: [],
        raw,
      };
    case PERMISSIONS: {
      const asked = body.permissions;
      return {
        kind: "permissions",
        title: "Codex asks for more permissions",
        item,
        lines: [...line("It asks for", asked), ...line("In", body.cwd), ...line("Why", body.reason)],
        choices: isObject(asked)
          ? [
              { label: "Grant for this turn", gloss: "What it asks for is granted as it was asked, for this turn.", tone: "primary", answer: { permissions: asked, scope: "turn" } },
              { label: "Grant for the session", gloss: "What it asks for is granted as it was asked, for the session.", tone: "warning", answer: { permissions: asked, scope: "session" } },
              { label: "Refuse", gloss: "Nothing is granted.", tone: "neutral", answer: { permissions: {}, scope: "turn" } },
            ]
          : [],
        questions: [],
        raw,
      };
    }
    case QUESTIONS: {
      const questions = questionsOf(body);
      if (!questions) return other("Codex asks you something this window cannot read");
      return { kind: "questions", title: "Codex asks you", item, lines: [], choices: [], questions, raw };
    }
    default:
      return other(method);
  }
}

/**
 * The answer to a request's questions from what was typed or picked for each:
 * every question that was asked, each with one text. While one has no answer
 * nothing is sent, and `missing` names it.
 */
export function answersFor(questions: Question[], said: Record<string, string>): { answer: unknown } | { missing: string } {
  const answers: Record<string, { answers: string[] }> = {};
  for (const question of questions) {
    const text = said[question.id] ?? "";
    if (text === "") return { missing: question.header || question.question || question.id };
    answers[question.id] = { answers: [text] };
  }
  return { answer: { answers } };
}

/**
 * What the user answered, as a record shows it: a decision by its button's
 * name, a grant or a refusal of permissions, the answers to questions as they
 * were kept (a secret one was not). Anything else is shown as it is written.
 */
export function answerWords(method: string, answerJson: string | null): string | null {
  if (answerJson === null) return null;
  let answer: unknown;
  try {
    answer = JSON.parse(answerJson);
  } catch {
    return answerJson;
  }
  if (!isObject(answer)) return answerJson;
  if (given(answer.decision)) return decisionWords(answer.decision, method === FILES).label;
  if (method === PERMISSIONS && isObject(answer.permissions)) {
    if (Object.keys(answer.permissions).length === 0) return "Refused";
    return answer.scope === "session" ? "Granted for the session" : "Granted for this turn";
  }
  if (isObject(answer.answers)) {
    return Object.entries(answer.answers)
      .map(([id, one]) => `${id}: ${isObject(one) && Array.isArray(one.answers) ? one.answers.map(shown).join(", ") : shown(one)}`)
      .join("; ");
  }
  return answerJson;
}
