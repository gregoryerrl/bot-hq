/**
 * What is critical, as one list and one number: what stops work until the user
 * acts, said before everything else at the Driver radio and on the Desk. Pure,
 * over the backend's own records. One line per session, the first of these
 * that applies:
 *
 * 1. an approval its session marked urgent;
 * 2. a participant's runtime that stopped after errors (the halt that says the
 *    same death adds no second line);
 * 3. a Driver at its provider's limit, or one nothing wakes while a session's
 *    halt is its move (a halt that is the user's own is not);
 *
 * and, of bot-hq itself, a last restart that left it short of something. More
 * is named and not counted, because it is often nothing or is somebody else's:
 * a restart that failed and changed nothing (for a day), a runtime silent for
 * ten minutes, and a session that went idle and asked for nothing. A shorter
 * silence is a model that thinks, and one of unknown length may be: Agents
 * says those on the session's row, and nothing calls the user to them.
 *
 * Not critical: a Pause, any other halt, a card that is not urgent, a session
 * or a Driver that is simply not running.
 */
import { ATTENTION_IDLE_UNFLAGGED, wakesLabel, type NeedsYou } from "../lib/attention";
import type { RestartTroubleView, SessionInfo, StuckDriverView } from "../lib/bindings";
import { parseUtcMs } from "../lib/time";
import { anyHealth, type SessionRuntime } from "../stores/runtime";
import type { Card } from "./cards";
import { span } from "./silence";

/** Where a row leads: its card, its Driver's chat (a message starts it
 *  again), or its session's page. */
export type CriticalStep = { kind: "card" | "driver" | "session"; id: string };

export interface CriticalRow {
  key: string;
  /** The session's title; `null` for bot-hq itself. */
  title: string | null;
  what: string;
  /** Part of the number; the others are only named. */
  counted: boolean;
  step: CriticalStep | null;
}

export interface CriticalInput {
  /** The open sessions. */
  sessions: Pick<SessionInfo, "id" | "title">[];
  /** Every open card, in the queue's order. */
  cards: Pick<Card, "choice_id" | "session_id" | "urgent_reason" | "user_only_reason">[];
  runtime: Pick<SessionRuntime, "session_id" | "activity" | "slot0_health" | "slot1_health" | "rest_health" | "attention">[];
  drivers: ReadonlySet<string>;
  stuck: StuckDriverView[];
  needs: Record<string, NeedsYou>;
  restart: RestartTroubleView | null;
  /** Since when a session's runtime is silent, where that is known (`silence.ts`). */
  silent: Record<string, number>;
  now: number;
}

/** How long a runtime is silent before it is named. */
const SILENT_MS = 10 * 60_000;

/** How long a failed restart that changed nothing is named. */
const TOLD_MS = 24 * 3_600_000;

function ofSession(id: string, title: string, input: CriticalInput): CriticalRow | null {
  const isDriver = input.drivers.has(id);
  const row = (what: string, counted = true, step?: CriticalStep): CriticalRow => ({
    key: id,
    title,
    what,
    counted,
    step: step ?? { kind: isDriver ? "driver" : "session", id },
  });
  const urgent = input.cards.find((c) => c.session_id === id && c.urgent_reason);
  if (urgent) {
    const only = urgent.user_only_reason ? ", only you" : "";
    return row(`urgent approval${only}: ${urgent.urgent_reason}`, true, { kind: "card", id: urgent.choice_id });
  }
  const run = input.runtime.find((r) => r.session_id === id);
  // A Pause ends the runtimes itself: a dead one says nothing under it.
  const paused = run?.activity === "paused";
  const heard = (health: "dead" | "stalled") => !!run && !paused && anyHealth(run, health);
  const stuck = paused ? undefined : input.stuck.find((d) => d.session_id === id);
  if (heard("dead") || stuck?.kind === "dead") return row("a participant stopped after errors");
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
  const silent = heard("stalled") ? input.now - (input.silent[id] ?? input.now) : 0;
  if (silent >= SILENT_MS) return row(`silent for ${span(silent)}: thinking, or stuck`, false);
  if (run?.attention === ATTENTION_IDLE_UNFLAGGED) return row("went idle and asked for nothing", false);
  return null;
}

/** The list, what counts first. */
export function criticalRows(input: CriticalInput): CriticalRow[] {
  const { restart: r, now } = input;
  const rows = input.sessions.flatMap((s) => ofSession(s.id, s.title, input) ?? []);
  if (r && (r.needs_you || now - parseUtcMs(r.at) < TOLD_MS))
    rows.unshift({ key: "restart", title: null, what: `The last restart: ${r.what}`, counted: r.needs_you, step: null });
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
