/**
 * Relay's Desk, as a pure function of the backend's reads: work items, whose
 * move each is, and why. No fixture shapes — every input is a real read
 * (`list_sessions`, `get_session_project_info`, `list_controller_sessions`,
 * the tray and halts through `needsYouBySession`, the activity store,
 * `native_tasks`).
 *
 * bot-hq has no work-item index (the brief, §3): an item is derived from the
 * issue or pull-request number in its members' titles, within one project. A
 * session or task with no number is an item of its own. Driver sessions (the
 * open sessions that hold application control) are not Desk items: they are
 * the radio's stations.
 */
import { yourMoveWords, type NeedsYou } from "../lib/attention";
import type { SessionInfo, TaskView } from "../lib/bindings";
import { askingWords, hasSession, sightWords, statusWord, tasksByStatus, type Asked, type TaskGroup } from "../lib/nativeTasks";
import { plainLine } from "../lib/plainLine";
import { haltStanding, openCards, standingWords, stoppedWord, usersMove } from "../lib/standing";
import { parseUtcMs } from "../lib/time";
import type { TurnStarts } from "../stores/activity";
import { span } from "./silence";

/** Whose move an item is. */
export type Move = "yours" | "watching" | "parked";

/** How the moves fold into an item's: the user's move first, then anything
 *  still being worked, then what waits on something else. */
export const MOVE_RANK: Record<Move, number> = { yours: 0, watching: 1, parked: 2 };

export const MOVE_LABEL: Record<Move, string> = {
  yours: "Your move",
  watching: "Watching",
  parked: "Parked",
};

export interface Ref {
  kind: "issue" | "pr";
  n: number;
}

/**
 * The first issue or pull-request number a title names: `#1578`, `PR 388`,
 * `PR #388`, `pull request 388`. A `#` must not follow a word character, so
 * `C#` or `abc#12` is not an issue. (No lookbehind: older WebKit webviews
 * refuse it at parse time, which would fail the whole Relay chunk.)
 */
export function parseRef(title: string): Ref | null {
  const re = /\b(?:PR|pull request)\s*#?(\d+)\b|(?:^|[^\w#])#(\d+)\b/gi;
  const m = re.exec(title);
  if (!m) return null;
  return m[1] ? { kind: "pr", n: Number(m[1]) } : { kind: "issue", n: Number(m[2]) };
}

export const refLabel = (r: Ref) => (r.kind === "pr" ? `PR ${r.n}` : `#${r.n}`);

/** Does a session's latest line come from the turn that runs (`now`), or from
 *  before it (`before`)? `null` where no turn runs, its start is not known, or
 *  nobody of the session said the line. */
export type Spoken = "now" | "before" | null;

/** Is a line older than every turn that runs? The turn that said it can still
 *  be ending. A turn with no start known proves nothing. */
export function beforeTurns(at: string, turn: TurnStarts): boolean {
  const starts = Object.values(turn);
  return starts.length > 0 && starts.every((start) => parseUtcMs(at) < start);
}

/** A halt with no card beside it, in the parts a row at a station draws. */
export interface HaltTold {
  /** How the session stands still, in words. */
  how: string;
  /** Its reason; at rest what was said last, and when. */
  tells: string;
  saidAt: string | null;
  /** When it was declared, where that is known. */
  at?: string;
}

const ago = (at: string, now: number) => `${span(Math.max(0, now - parseUtcMs(at)))} ago`;

/** A halt's words with its age in them, "halted 3m ago · its Driver's move": the
 *  one way Agents and a station say it. At rest is no halt anybody declared. */
export const haltedAgo = (how: string, at: string | undefined, now: number): string =>
  at ? how.replace(/^halted/, `$& ${ago(at, now)}`) : how;

/** Why a row at a station stands where it does, a halt with its age. */
export function rowWords(row: Pick<WorkItem, "reason" | "halt">, now: number): string {
  if (!row.halt) return row.reason;
  const { how, tells, saidAt, at } = row.halt;
  const said = [saidAt && ago(saidAt, now), tells].filter(Boolean).join(" · ");
  return [haltedAgo(how, at, now), said].filter(Boolean).join(" — ");
}

/** The order of rows at a station: by move, what holds an open card first, then
 *  the newest halt, then what has no halt or none with a time, as it stood. */
export function newestHaltFirst(a: Pick<WorkItem, "move" | "halt" | "cards">, b: typeof a): number {
  const at = (row: typeof a) => (row.cards > 0 ? Number.MAX_SAFE_INTEGER : row.halt?.at ? parseUtcMs(row.halt.at) : 0);
  return MOVE_RANK[a.move] - MOVE_RANK[b.move] || at(b) - at(a);
}

/** One session or task on the Desk. */
export type Member =
  | {
      kind: "session";
      id: string;
      title: string;
      /** `undefined` while its project read has not answered. */
      project: string | null | undefined;
      move: Move;
      reason: string;
      /** Its open cards (gates, close cards, questions, requests). */
      cards: number;
      /** How it stands still, in a word; `null` without a halt or a Pause. */
      stopped: ReturnType<typeof stoppedWord> | "paused" | null;
      /** When it was opened (`sessions.created_at`). */
      openedAt: string;
      /** Since when it is that move: its oldest open card, its halt, or its
       *  latest line. A Pause says its own time. */
      since?: string | null;
      /** Where its reason is its latest line ({@link Spoken}). */
      spoken?: Spoken;
      /** Where its reason is its halt. */
      halt?: HaltTold;
    }
  | {
      kind: "task";
      project: string;
      /** The task's id — what the classic task page's route takes. */
      id: number;
      number: number;
      title: string;
      move: Move;
      reason: string;
      held: boolean;
      /** Every question its session asks its user, with the choices offered. */
      asks?: Asked[];
    };

export interface WorkItem {
  key: string;
  ref: Ref | null;
  project: string | null | undefined;
  title: string;
  move: Move;
  reason: string;
  members: Member[];
  /** The member its title, move, reason and times come from: the first in the
   *  order of a station's rows ({@link newestHaltFirst}). */
  lead: Member;
  /** Open cards across its sessions. */
  cards: number;
  /** Since when, of that member. */
  since?: string | null;
  /** The same member's. */
  spoken?: Spoken;
  halt?: HaltTold;
}

/** A session's move: what waits on the user (`lib/standing.ts`: a card
 *  wherever it is, or a halt that is theirs), then a Pause, then a halt that
 *  is its Driver's or wakes by itself, then its latest line. `paused` is the
 *  Pause in words (`pauseWords`), `null` without one; `times` when its oldest
 *  open card was asked and its halt declared, and why; `turn` the starts of the turns
 *  that run in it, `null` without one; `controls` whether it holds application
 *  control, as a session beside its project's Driver can. */
export function sessionMember(
  s: Pick<SessionInfo, "id" | "title" | "last_message" | "last_author" | "last_message_at" | "created_at">,
  project: string | null | undefined,
  needs: NeedsYou | undefined,
  paused: string | null,
  now: number,
  times: { asked?: string; halted?: string; reason?: string } = {},
  turn: TurnStarts | null = null,
  controls = false,
): Member {
  const base = { kind: "session" as const, id: s.id, title: s.title, project, openedAt: s.created_at };
  const cards = openCards(needs);
  const standing = haltStanding(needs, controls);
  const halted = standing !== "none";
  const atRest = !!needs?.halt?.atRest;
  const stopped = halted ? stoppedWord(standing === "held" || atRest) : paused ? "paused" : null;
  const words = standingWords(needs, controls, now);
  const said = newestLine(s);
  // A halt alone is told by its own reason, or by what was said last where the
  // ring stopped by itself and asked nothing; beside a card, the card is what
  // is needed (the tile shows its question).
  const tells = cards > 0 ? "" : atRest ? said.text : plainLine((needs?.halt ?? needs?.held)?.reason ?? "");
  const told = (before: string) => [before, tells].filter(Boolean).join(" — ");
  // The needs keep no reason of a halt that wakes by itself.
  const why = tells || (standing === "waking" ? plainLine(times.reason ?? "") : "");
  const halt = (how: string) => (cards > 0 ? undefined : { how, tells: why, saidAt: atRest ? said.at : null, at: times.halted });
  if (usersMove(needs, controls)) {
    // "your move" is what the tile's mark says already.
    const plain = words === yourMoveWords(null, stoppedWord(atRest)) && !!tells;
    const reason = told(!plain ? words : atRest ? stoppedWord(true) : "");
    return {
      ...base,
      cards,
      stopped,
      move: "yours",
      reason,
      since: cards > 0 ? times.asked : times.halted,
      halt: halt(plain ? stoppedWord(atRest) : words),
    };
  }
  if (paused) return { ...base, cards, stopped: "paused", move: "parked", reason: paused };
  if (halted) return { ...base, cards, stopped, move: "parked", reason: told(words), since: times.halted, halt: halt(words) };
  const known = turn && Object.keys(turn).length > 0 && said.at && s.last_author !== "user";
  const spoken = !known ? null : beforeTurns(said.at!, turn) ? "before" : "now";
  return { ...base, cards, stopped, move: "watching", reason: said.text, since: said.at, spoken };
}

/** What was said last in a session, and when. */
export interface NewestLine {
  text: string;
  at: string | null;
}

/** A session's newest line. The user's own words, their answers to its cards
 *  among them, are not the session's: it says that they are the last. The line
 *  alone: `last_author` is a participant slug, which rc3 D10 keeps off the
 *  screen (the classic tile maps it through the roster). */
export function newestLine(s: Pick<SessionInfo, "last_message" | "last_author" | "last_message_at">): NewestLine {
  if (s.last_author === "user") return { text: "nothing said since it was last written to", at: s.last_message_at };
  return asLine(s.last_message, s.last_message_at);
}

/** Words as a newest line, or that there are none yet. */
export function asLine(text: string | null | undefined, at: string | null | undefined): NewestLine {
  const line = lastLine(text ?? null);
  return line ? { text: line, at: at ?? null } : { text: "nothing said yet", at: null };
}

/** A last message as a tile's line; one with no word in it (a bare number)
 *  is said to be just that. */
function lastLine(text: string | null): string {
  const line = plainLine(text ?? "");
  return !line || /\p{L}/u.test(line) ? line : `its last line: ${line}`;
}

/** The statuses of a task nobody works on any more. */
export const FINISHED: ReadonlySet<string> = new Set(["done", "dropped"]);

/** A task's hold, by one name wherever Relay says it. */
export const HELD = "Held";

/** Is a task on the Desk: it has a run and is running or held, or, whatever
 *  its status says, that run lives and waits for the user. (One that ended
 *  keeps its last question on record.) */
export const onDesk = (t: TaskView): boolean =>
  !t.archived_at && !!t.run && (t.status === "running" || t.hold || (runIsLive(t.run) && asksUser(t)));

/** Does a task on the Desk wait for the user. */
export const waitsForUser = (t: TaskView): boolean => onDesk(t) && asksUser(t);

const asksUser = (t: TaskView) => taskMember("", t).move === "yours";

/** Is there something to watch: the run's session was last seen with a
 *  process, or its start has not been seen to arrive yet. Asleep, gone,
 *  retired and not known are not — nothing works there until it is woken. */
export function runIsLive(run: TaskView["run"]): boolean {
  return !!run && (!hasSession(run) || ["working", "idle", "waiting"].includes(run.sight));
}

/** A task's move: its run waiting for its user, then a hold, then whether its
 *  session is there to work, with its last line. */
export function taskMember(project: string, t: TaskView): Member {
  const base = { kind: "task" as const, project, id: t.id, number: t.number, title: t.title, held: t.hold };
  // A finished task's run that has ended waits for nobody: its question is history.
  const over = FINISHED.has(t.status) && !runIsLive(t.run);
  const asked = over ? [] : askingWords(t.run?.asking ?? null);
  if (asked.length > 0) return { ...base, move: "yours", reason: `asks: ${asked[0].question}`, asks: asked };
  // Claude Code's own "waiting" is a prompt at its user; a Codex thread's is
  // something within its turn.
  if (t.run?.sight === "waiting" && !t.run.codex) {
    return { ...base, move: "yours", reason: `waits for you: ${t.run.waiting_for || "its session asks its user"}` };
  }
  // The planner keeps no name with a hold, so none is said.
  const held = HELD.toLowerCase();
  if (t.hold) return { ...base, move: "parked", reason: t.status === "running" ? held : `${t.status} · ${held}` };
  const seen = t.run ? sightWords(t.run).label : "Not known";
  const line = lastLine(t.run?.last_line ?? null);
  if (!runIsLive(t.run)) return { ...base, move: "parked", reason: line ? `${seen} · ${line}` : seen };
  return { ...base, move: "watching", reason: line || seen };
}

/** The name of a task's state, one for every page of Relay: the planner's word,
 *  but a task marked running whose session has no process is not in progress. A
 *  hold stands beside it (`HELD`). */
export function taskStateWord(t: Pick<TaskView, "status" | "run">): string {
  return t.status === "running" && !runIsLive(t.run) ? "Started, nothing running now" : statusWord(t.status).label;
}

/** The planner's groups as Relay lists them, the running ones by their state's
 *  name: what is in progress, and apart from it what nothing runs for. */
export function taskGroups(tasks: TaskView[]): TaskGroup[] {
  return tasksByStatus(tasks).flatMap((g) => {
    if (g.status !== "running") return [g];
    const part = (status: string, of: TaskView[]) => (of.length > 0 ? [{ status, heading: taskStateWord(of[0]), tasks: of }] : []);
    return [
      ...part(g.status, g.tasks.filter((t) => runIsLive(t.run))),
      ...part("asleep", g.tasks.filter((t) => !runIsLive(t.run))),
    ];
  });
}

/** The planner's read has no time for a task's move, so none is said. */
const sinceOf = (m: Member) => (m.kind === "session" ? (m.since ?? null) : null);

const spokenOf = (m: Member) => (m.kind === "session" ? m.spoken : undefined);

const haltOf = (m: Member) => (m.kind === "session" ? m.halt : undefined);

const cardsOf = (m: Member) => (m.kind === "session" ? m.cards : 0);

const rankOf = (m: Member) => ({ move: m.move, halt: haltOf(m), cards: cardsOf(m) });

/** What an item says of itself, all of it from one member. */
const toldBy = (m: Member) => ({
  lead: m,
  title: m.title,
  move: m.move,
  reason: m.reason,
  since: sinceOf(m),
  spoken: spokenOf(m),
  halt: haltOf(m),
});

const memberKey = (m: Member) => (m.kind === "session" ? `s:${m.id}` : `t:${m.project}:${m.number}`);

/**
 * Members folded into work items: one per (project, ref) — only when the
 * backend has named the project, so two projects' `#7` never merge while a
 * read is pending or for sessions with no project — or one per member. Items come in move order (yours, watching, parked),
 * then in the order their first member was given.
 */
export function workItems(members: Member[]): WorkItem[] {
  const byKey = new Map<string, WorkItem>();
  for (const m of members) {
    const ref = parseRef(m.title);
    const key = ref && typeof m.project === "string" ? `${m.project}|${ref.kind}:${ref.n}` : memberKey(m);
    const item = byKey.get(key);
    if (!item) {
      byKey.set(key, {
        key,
        ref,
        project: m.project,
        members: [m],
        cards: cardsOf(m),
        ...toldBy(m),
      });
      continue;
    }
    item.members.push(m);
    item.cards += cardsOf(m);
    if (newestHaltFirst(rankOf(m), rankOf(item.lead)) < 0) Object.assign(item, toldBy(m));
  }
  return [...byKey.values()]
    .map((item, order) => ({ item, order }))
    .sort((a, b) => MOVE_RANK[a.item.move] - MOVE_RANK[b.item.move] || a.order - b.order)
    .map(({ item }) => item);
}

/** An item's sessions by number, oldest first, when it has more than one: two
 *  links that both read "Session" cannot be told apart. */
export function sessionNumbers(members: Member[]): Map<string, number> {
  const sessions = members.filter((m) => m.kind === "session");
  if (sessions.length < 2) return new Map();
  return new Map([...sessions].sort((a, b) => parseUtcMs(a.openedAt) - parseUtcMs(b.openedAt)).map((m, i) => [m.id, i + 1]));
}

/** The Desk's filter: everything, the user's move, or one project. */
export type DeskFilter = { kind: "all" } | { kind: "yours" } | { kind: "project"; project: string | null | undefined };

/** `forYou`: has it an open document for the user? It keeps its own move, and
 *  is found under theirs, after what is. */
export function filterItems(items: WorkItem[], f: DeskFilter, forYou: (i: WorkItem) => boolean): WorkItem[] {
  if (f.kind === "all") return items;
  if (f.kind === "yours") return items.filter((i) => i.move === "yours" || forYou(i));
  return items.filter((i) => i.project === f.project);
}
