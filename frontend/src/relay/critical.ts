/**
 * What is critical, as one list and one number: what stops work until the user
 * acts, said before everything else at the Driver radio and on the Desk. Pure,
 * over the backend's own records. One line per session, the first of these
 * that applies:
 *
 * 1. an approval its session marked urgent;
 * 2. a participant's runtime that stopped after errors (the halt that says the
 *    same death adds no second line);
 * 3. a Driver at its provider's limit, or one bot-hq cannot give a turn while
 *    a session under it is halted;
 *
 * and, of bot-hq itself, a last restart that left it short of something. More
 * is named and not counted, because it is often nothing or is somebody else's:
 * a restart that failed and changed nothing (for a day), a runtime silent for
 * a while (long thinking looks the same), and a session that went idle and
 * asked for nothing.
 *
 * Not critical: a Pause, any other halt, a card that is not urgent, a session
 * or a Driver that is simply not running.
 */
import { ATTENTION_IDLE_UNFLAGGED, type NeedsYou } from "../lib/attention";
import type { RestartTroubleView, SessionInfo, StuckDriverView } from "../lib/bindings";
import { parseUtcMs } from "../lib/time";
import type { SessionRuntime } from "../stores/runtime";
import type { Card } from "./cards";
import type { DriverOf } from "./stations";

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
  cards: Pick<Card, "choice_id" | "session_id" | "urgent_reason">[];
  runtime: Pick<SessionRuntime, "session_id" | "activity" | "slot0_health" | "slot1_health" | "attention">[];
  drivers: ReadonlySet<string>;
  stuck: StuckDriverView[];
  needs: Record<string, NeedsYou>;
  driverOf: DriverOf;
  restart: RestartTroubleView | null;
  now: number;
}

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
  if (urgent) return row(`urgent approval: ${urgent.urgent_reason}`, true, { kind: "card", id: urgent.choice_id });
  const run = input.runtime.find((r) => r.session_id === id);
  // A Pause ends the runtimes itself: a dead one says nothing under it.
  const paused = run?.activity === "paused";
  const health = run && !paused ? [run.slot0_health, run.slot1_health] : [];
  const stuck = paused ? undefined : input.stuck.find((d) => d.session_id === id);
  if (health.includes("dead") || stuck?.kind === "dead") return row("a participant stopped after errors");
  if (stuck?.kind === "provider_limit") return row(stuck.why);
  const under = Object.keys(input.driverOf).filter((s) => input.driverOf[s] === id);
  if (stuck?.kind === "no_watch" && under.some((s) => input.needs[s]?.halt || input.needs[s]?.held))
    return row("halted with nothing to wake it, and a session under it waits for it");
  if (health.includes("stalled")) return row("silent for a while: thinking, or stuck", false);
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

/** `2 critical`, `1 to look at`; `null` when there is no row. */
export function criticalWords(rows: CriticalRow[]): string | null {
  const counted = rows.filter((r) => r.counted).length;
  const named = rows.length - counted;
  return [counted > 0 ? `${counted} critical` : null, named > 0 ? `${named} to look at` : null].filter(Boolean).join(" · ") || null;
}
