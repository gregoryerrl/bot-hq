/**
 * What is critical, as one list and one number: what stops work until the user
 * acts, said before everything else at the Driver radio and on the Desk. Pure,
 * over the backend's own records. One line per session, the first of these
 * that applies:
 *
 * 1. an approval its session marked urgent;
 * 2. a participant's runtime that stopped after errors (the halt that says the
 *    same death adds no second line);
 * 3. turns that fail (`SessionRuntime.failing`), while none runs:
 *    - an account its provider refuses: one line for all its sessions;
 *    - two sessions or more that fail on the network: one line for them;
 *    - a Driver, or a session with no Driver that can act: a line of its own;
 * 4. a Driver at its provider's limit, or one nothing wakes while a session's
 *    halt is its move (a halt that is the user's own is not);
 *
 * and, of bot-hq itself, a last restart that left it short of something. More
 * is named and not counted, because it is often nothing or is somebody else's:
 * a restart that failed and changed nothing (for a day), failing turns under a
 * Driver that can act, a turn with ten minutes of no visible work, and a
 * session that went idle and asked for nothing. Agents separately shows the
 * runtime's shorter silence.
 *
 * Not critical: a Pause, any other halt, a card that is not urgent, a session
 * or a Driver that is simply not running, so an account that stays refused is
 * no standing alarm.
 */
import { ATTENTION_IDLE_UNFLAGGED, wakesLabel, type NeedsYou } from "../lib/attention";
import type { FailingOn, RestartTroubleView, SessionInfo, StuckDriverView, TurnsFailing } from "../lib/bindings";
import { formatShort, parseUtcMs } from "../lib/time";
import { anyHealth, type SessionRuntime } from "../stores/runtime";
import type { Card } from "./cards";
import type { DriverOf } from "./stations";

/** Where a row leads: its card, its Driver's chat (a message starts it
 *  again), or its session's page. */
export type CriticalStep = { kind: "card" | "driver" | "session"; id: string };

export interface CriticalRow {
  key: string;
  /** The session's title; `null` for bot-hq itself and for a line of several
   *  sessions. */
  title: string | null;
  what: string;
  /** Part of the number; the others are only named. */
  counted: boolean;
  step: CriticalStep | null;
  /** The sessions it is about. */
  of: string[];
}

export interface CriticalInput {
  /** The open sessions. */
  sessions: Pick<SessionInfo, "id" | "title">[];
  /** Every open card, in the queue's order. */
  cards: Pick<Card, "choice_id" | "session_id" | "urgent_reason" | "user_only_reason">[];
  runtime: Pick<SessionRuntime, "session_id" | "activity" | "slot0_health" | "slot1_health" | "rest_health" | "attention" | "no_visible_work_ms" | "failing">[];
  drivers: ReadonlySet<string>;
  /** Which open Driver last instructed each session; `undefined` when the
   *  last read of it gave no answer. */
  driverOf: DriverOf | undefined;
  stuck: StuckDriverView[];
  needs: Record<string, NeedsYou>;
  restart: RestartTroubleView | null;
  now: number;
}

/** Same threshold as the watchdog. Runtime signals do not reset this clock. */
const SILENT_MS = 10 * 60_000;

/** How long a failed restart that changed nothing is named. */
const TOLD_MS = 24 * 3_600_000;

type Session = CriticalInput["sessions"][number];

const runOf = (id: string, input: CriticalInput) => input.runtime.find((r) => r.session_id === id);
const stuckOf = (id: string, input: CriticalInput) => input.stuck.find((d) => d.session_id === id);

const stepTo = (id: string, input: CriticalInput): CriticalStep => ({ kind: input.drivers.has(id) ? "driver" : "session", id });

const rowOf = ({ id, title }: Session, input: CriticalInput, what: string, counted = true, step = stepTo(id, input)): CriticalRow => ({
  key: id,
  title,
  what,
  counted,
  step,
  of: [id],
});

/** An urgent approval, or a participant that is dead. */
function urgentOrDead(s: Session, input: CriticalInput): CriticalRow | null {
  const urgent = input.cards.find((c) => c.session_id === s.id && c.urgent_reason);
  if (urgent) {
    const only = urgent.user_only_reason ? ", only you" : "";
    return rowOf(s, input, `urgent approval${only}: ${urgent.urgent_reason}`, true, { kind: "card", id: urgent.choice_id });
  }
  // A Pause ends the runtimes itself: a dead one says nothing under it.
  const run = runOf(s.id, input);
  if (run?.activity === "paused") return null;
  const dead = (run && anyHealth(run, "dead")) || stuckOf(s.id, input)?.kind === "dead";
  return dead ? rowOf(s, input, "a participant stopped after errors") : null;
}

/** Whose turns fail in a session that stands still for it: one that runs a
 *  turn is trying again. */
function failingIn(id: string, input: CriticalInput): TurnsFailing[] {
  const run = runOf(id, input);
  return !run || ["paused", "busy", "cancelling"].includes(run.activity) ? [] : (run.failing ?? []);
}

/** Whether a session whose turns fail is the user's: a Driver, or one with no
 *  Driver that can act on it by itself (that runs, does not fail and is not
 *  stuck). Not claimed while it is not read which Driver directs what. */
function isTheUsers(id: string, input: CriticalInput): boolean {
  if (input.drivers.has(id)) return true;
  if (!input.driverOf) return false;
  const driver = input.driverOf[id];
  const run = driver === undefined ? undefined : runOf(driver, input);
  return !run || run.activity === "paused" || anyHealth(run, "dead") || !!run.failing?.length || !!stuckOf(run.session_id, input);
}

/** What the user can do about an account that is refused. */
function remedy(account: string): string {
  if (account.startsWith("gateway ")) return "check the key and the balance of that model row, or pick another";
  const there = account.startsWith("codex ") ? "sign in there again" : "pay, renew or sign in there";
  return `${there}, or pick a model of another account`;
}

const WHERE: Partial<Record<FailingOn, string>> = { network: " on the network", provider: " at the provider" };

/** One line for each refused account, one for a network that several sessions
 *  fail on, then the others by themselves; `said` are the sessions in them. */
function failingRows(sessions: Session[], input: CriticalInput): { rows: CriticalRow[]; said: Set<string> } {
  const failing = sessions
    .map((s) => ({ s, on: failingIn(s.id, input) }))
    .filter((f) => f.on.length > 0)
    // By id, so that a line of several keeps where it leads.
    .sort((a, b) => (a.s.id < b.s.id ? -1 : 1));
  const oldest = (all: TurnsFailing[]) => formatShort(all.map((f) => f.since).sort()[0], input.now);
  const first = (ids: string[]) => stepTo(ids.find((id) => input.drivers.has(id)) ?? ids[0], input);
  const rows: CriticalRow[] = [];
  const said = new Set<string>();

  const refused = failing.flatMap(({ s, on }) => on.filter((f) => f.on === "refused").map((f) => ({ id: s.id, f })));
  // A model row with a key of its own by its id: two may bear one name, and
  // one may get another.
  const keyOf = ({ account, row }: TurnsFailing) => row ?? account;
  for (const key of [...new Set(refused.map((r) => keyOf(r.f)))].sort()) {
    const of = refused.filter((r) => keyOf(r.f) === key);
    const { account } = of[0].f;
    const ids = [...new Set(of.map((r) => r.id))];
    ids.forEach((id) => said.add(id));
    const then = `then write to ${ids.length > 1 ? `its ${ids.length} sessions` : "its session"}`;
    const what = `${account} is refused by its provider since ${oldest(of.map((r) => r.f))}: ${remedy(account)}, ${then}`;
    rows.push({ key: `account ${key}`, title: null, what, counted: true, step: first(ids), of: ids });
  }

  const cut = failing.filter(({ s, on }) => !said.has(s.id) && on.some((f) => f.on === "network"));
  if (cut.length > 1) {
    const ids = cut.map(({ s }) => s.id);
    ids.forEach((id) => said.add(id));
    const since = oldest(cut.flatMap(({ on }) => on.filter((f) => f.on === "network")));
    const counted = ids.some((id) => isTheUsers(id, input));
    const what = `${ids.length} sessions fail on the network since ${since}: a message tries again`;
    rows.push({ key: "network", title: null, what, counted, step: first(ids), of: ids });
  }

  for (const { s, on } of failing.filter((f) => !said.has(f.s.id))) {
    said.add(s.id);
    const fails = `its turns fail${WHERE[on[0].on] ?? ""} since ${oldest([on[0]])}`;
    rows.push(rowOf(s, input, `${fails}, a message tries again: ${on[0].line}`, isTheUsers(s.id, input)));
  }
  return { rows, said };
}

function ofSession(s: Session, input: CriticalInput): CriticalRow | null {
  const { id } = s;
  const row = (what: string, counted = true) => rowOf(s, input, what, counted);
  const run = runOf(id, input);
  const paused = run?.activity === "paused";
  const stuck = paused ? undefined : stuckOf(id, input);
  if (stuck?.kind === "provider_limit") {
    const need = input.needs[id];
    const next = need?.wakesAt
      ? wakesLabel(need.wakesAt, input.now)
      : need?.halt?.overdue
        ? "and its wake time has passed"
        : "and bot-hq no longer resumes it by itself";
    return row(`at its provider's limit, ${next}`);
  }
  if (stuck?.kind === "no_watch" && Object.values(input.needs).some((n) => n.halt?.driver?.session_id === id))
    return row("halted with nothing to wake it, and a session under it waits for it");
  if (!paused && (run?.no_visible_work_ms ?? 0) >= SILENT_MS) return row("no text and no tool call for 10 minutes", false);
  if (run?.attention === ATTENTION_IDLE_UNFLAGGED) return row("went idle and asked for nothing", false);
  return null;
}

/** The list, what counts first. */
export function criticalRows(input: CriticalInput): CriticalRow[] {
  const { restart: r, now } = input;
  const first = input.sessions.flatMap((s) => urgentOrDead(s, input) ?? []);
  const failing = failingRows(input.sessions.filter((s) => !first.some((x) => x.key === s.id)), input);
  const own = input.sessions.map((s) => first.find((x) => x.key === s.id) ?? (failing.said.has(s.id) ? null : ofSession(s, input)));
  // Failing turns come behind the last urgent or dead one.
  own.splice(Math.max(0, ...own.map((x, i) => (x && first.includes(x) ? i + 1 : 0))), 0, ...failing.rows);
  const rows = own.filter((x) => x !== null);
  if (r && (r.needs_you || now - parseUtcMs(r.at) < TOLD_MS))
    rows.unshift({ key: "restart", title: null, what: `The last restart: ${r.what}`, counted: r.needs_you, step: null, of: [] });
  return [...rows.filter((x) => x.counted), ...rows.filter((x) => !x.counted)];
}

/** The Drivers whose state gave no answer, by title: no row says that nothing
 *  is wrong with them. */
export const unreadDrivers = (input: Pick<CriticalInput, "sessions" | "stuck">): string[] =>
  input.sessions
    .filter((s) => input.stuck.some((d) => d.session_id === s.id && d.kind === "unread"))
    .map((s) => `whether “${s.title}” can go on`);

/** The list as it could be read. */
export interface Critical {
  rows: CriticalRow[];
  /** What gave no answer: without it an empty list does not mean that nothing
   *  is critical. */
  unread: string[];
  /** A read behind it has not answered yet. */
  pending: boolean;
}

/** Its one line: how many, or why there is no number, and the first row — what
 *  is wrong before the title, since a line that is too long ends in "…". */
export function criticalHead({ rows, unread, pending }: Critical): { words: string; first: string | null } {
  const missing = unread.length > 0 ? "not everything could be read" : null;
  const said = [criticalWords(rows), missing].filter(Boolean).join(" · ");
  const words = said || (pending ? "Reading what is critical…" : "Nothing critical");
  const r = rows[0];
  return { words: words.charAt(0).toUpperCase() + words.slice(1), first: r ? [r.what, r.title].filter(Boolean).join(" — ") : null };
}

/** `2 critical`, `1 to look at`; `null` when there is no row. */
export function criticalWords(rows: CriticalRow[]): string | null {
  const counted = rows.filter((r) => r.counted).length;
  const named = rows.length - counted;
  return [counted > 0 ? `${counted} critical` : null, named > 0 ? `${named} to look at` : null].filter(Boolean).join(" · ") || null;
}
