import type { NeedsYou } from "../lib/attention";
import type { SessionInfo } from "../lib/bindings";
import { plainLine } from "../lib/plainLine";
import { haltStanding, openCards, OVERDUE, standingWords, stoppedWord, usersMove, wakeTime, wakingWords } from "../lib/standing";
import { parseUtcMs } from "../lib/time";
import type { AgentHealth } from "../stores/health";
import { anyHealth, NOT_RUNNING, type SessionRuntime } from "../stores/runtime";
import { haltedAgo, newestLine, type NewestLine } from "./model";
import { span } from "./silence";

/**
 * Relay's Agents page: every open session in one state, the first that
 * applies, from the backend's own records — nothing guessed. Whose move it is
 * comes from `lib/standing.ts`, the one derivation the Desk and the radio
 * read too. The runtime snapshot (`get_session_runtime`) is the one source
 * for activity and health: the Agents page re-reads it on every live activity
 * or health event and on a timer, so a missed event cannot pin an old state
 * (EYES, ae9a49bb).
 *
 * 1. `yours` — an open card, or a halt that is the user's move, with or
 *    without a runtime; what the runtime does meanwhile is on the row;
 * 2. `dead` — a participant's runtime reads dead;
 * 3. `paused` — the session is paused;
 * 4. `busy` — a turn runs (or is being cancelled);
 * 5. `idle` — at rest: its ring stopped by itself, with or without a runtime;
 *    a Driver that directs it is named on its row, as on its tile;
 * 6. `held` — a halt that was declared and is its Driver's move, or its
 *    Driver's hold;
 * 7. `waking` — a temporary halt still ahead of its wake time, with a runtime
 *    to wake: neither at rest nor anybody's move;
 * 8. `dormant` — `get_session_runtime` does not list it: no runtime (the
 *    backend lists the live sessions and the ones stored paused). A wake time
 *    it has stands on its row: nothing fires while it does not run;
 * 9. `idle` again — the rest.
 *
 * A row goes on from its group's name, so the two cannot say two things, and
 * does not repeat it. Every word about its state, that it does not run among
 * them, stands before the free text (a halt's reason, a newest line): a row is
 * cut at its end, and nothing else may be lost there.
 */
export type AgentState = "yours" | "dead" | "paused" | "busy" | "held" | "waking" | "dormant" | "idle";

/** A participant's health where it is not running, in words beside its dot. */
export const HEALTH_WORDS: Record<Exclude<AgentHealth, "running">, string> = {
  retrying: "retrying after an API error",
  // 90 seconds without output while no tool runs: long thinking looks the same.
  stalled: "silent, possibly stuck",
  dead: "stopped after errors",
};

export const AGENT_STATE_ORDER: AgentState[] = ["yours", "busy", "held", "waking", "paused", "dead", "idle", "dormant"];

export const AGENT_STATE_LABEL: Record<AgentState, string> = {
  yours: "Your move",
  held: "Its Driver's move",
  waking: "Halted, wakes by itself",
  busy: "Working",
  paused: "Paused",
  dead: "Stopped after errors",
  idle: "At rest",
  dormant: "Not running",
};

/** What the Pause's detail says (the classic paused bar's words). */
export const PAUSE_DETAIL_WORDS: Record<string, string> = {
  at_rest: "at rest",
  turn_in_flight: "a turn is still stopping",
  stopping: "its stop is still settling",
  exit_unconfirmed: "a runtime was not seen to stop or to exit",
};

export interface AgentRow {
  session: SessionInfo;
  state: AgentState;
  /** What the state's name leaves out; null when it says it all. */
  note: string | null;
  /** Its newest line, where that is what tells most of it: while it works, and
   *  at rest with nobody asked. */
  said: NewestLine | null;
  driver: boolean;
}

export interface AgentInputs {
  sessions: SessionInfo[];
  /** `get_session_runtime`'s rows: the sessions that have a runtime. */
  runtime: SessionRuntime[];
  /** What waits, per session (`needsYouBySession`). */
  needs: Record<string, NeedsYou>;
  drivers: Set<string>;
  /** Each Driver's own newest line (`list_controller_sessions`): its session's
   *  newest can be a peer's. */
  driverSaid?: Record<string, NewestLine>;
  /** When each session's halt was declared (`list_session_halts`). */
  haltedAt?: Record<string, string>;
  /** Why, as declared: `needs` keeps no reason of a halt still to wake. */
  haltReason?: Record<string, string>;
  /** When a watch of its own wakes a Driver at rest, in words (`wakesWords`). */
  wakes?: Record<string, string | undefined>;
  /** The Pause of each paused session, in words (`pauseWords`). */
  paused?: Record<string, string>;
  /** Since when a session's runtime is silent, where that is known. */
  silent?: Record<string, number>;
  now: number;
}

/** A runtime that lives and says nothing: for how long, where that is known. */
const silentWords = (row: SessionRuntime | undefined, since: number | undefined, now: number): string | null =>
  !row || !anyHealth(row, "stalled")
    ? null
    : `silent ${since === undefined ? "for a while" : `for ${span(now - since)}`}: thinking, or stuck`;

/** What the runtime does, in the words a row under another state adds. */
export function runtimeWords(row: SessionRuntime | undefined): string | null {
  if (!row) return NOT_RUNNING;
  if (anyHealth(row, "dead")) return "a participant stopped after errors";
  if (row.activity === "paused") return "paused";
  if (row.activity === "busy") return "a turn is running";
  if (row.activity === "cancelling") return "its turn is being cancelled";
  return null;
}

/** One open session's state and note. */
export function agentRow(session: SessionInfo, input: AgentInputs): AgentRow {
  const row = input.runtime.find((r) => r.session_id === session.id);
  const needs = input.needs[session.id];
  const driver = input.drivers.has(session.id);
  const standing = haltStanding(needs, driver);
  const words = standingWords(needs, driver, input.now) || null;
  const silent = silentWords(row, input.silent?.[session.id], input.now);
  const runs = [runtimeWords(row), row?.activity === "busy" && silent].filter(Boolean).join(", ") || null;
  const make = (state: AgentState, ...notes: (string | null)[]): AgentRow => ({
    session,
    state,
    note: notes.filter(Boolean).join("; ") || null,
    said: null,
    driver,
  });
  const said = input.driverSaid?.[session.id] ?? newestLine(session);
  const reason = plainLine((needs?.halt ?? needs?.held)?.reason ?? input.haltReason?.[session.id] ?? "");
  const since = input.haltedAt?.[session.id];
  /** A declared halt's row: every word about its state, since when among them,
   *  then its reason. */
  const halted = (state: AgentState, how: string | null): AgentRow => {
    const row = make(state, how && haltedAgo(how, since, input.now), runs);
    return { ...row, note: [row.note, reason].filter(Boolean).join(" — ") };
  };
  // Whose move a halt is stands in its group's name.
  const stopped = stoppedWord(needs?.halt?.atRest) + (needs?.halt?.overdue ? OVERDUE : "");
  /** A halt that is the user's move, with no card beside it. Why it is not its
   *  Driver's is said; one that stopped by itself tells its newest line. */
  const usersHalt = (): AgentRow => {
    const how = needs?.halt?.driver?.cannot_be_woken ? words : stopped;
    return needs?.halt?.atRest ? { ...make("yours", how, runs), said } : halted("yours", how);
  };
  if (usersMove(needs, driver)) return openCards(needs) > 0 ? make("yours", words, runs) : usersHalt();
  if (row && anyHealth(row, "dead")) return make("dead", standing === "resting" ? null : words);
  if (row?.activity === "paused") {
    const detail = row.pause_detail;
    const by = (input.paused?.[session.id] ?? "").replace(/^paused ?/, "");
    return make("paused", by, detail && detail !== "at_rest" ? (PAUSE_DETAIL_WORDS[detail] ?? detail) : null);
  }
  if (row?.activity === "busy") return { ...make("busy", silent), said };
  if (row?.activity === "cancelling") return make("busy", runs);
  if (needs?.halt?.atRest) {
    const wakes = input.wakes?.[session.id];
    const rests =
      standing === "driver"
        ? make("idle", "its Driver's move", runs)
        : // The watch starts one that does not run.
          make("idle", wakes ? [wakes, runs].filter(Boolean).join(", ") : row ? null : "a message starts it");
    return { ...rests, said };
  }
  if (standing === "driver" || standing === "held") return halted("held", standing === "held" ? words : stopped);
  // Its group's name says that it wakes by itself, so the time goes first.
  if (standing === "waking" && row) {
    return halted("waking", wakeTime(needs!.wakesAt!, input.now) + (since ? `, ${haltedAgo("halted", since, input.now)}` : ""));
  }
  if (standing === "none" && row?.activity === "awaiting_user") {
    return make("idle", "it says it awaits you, with no card or halt on record");
  }
  if (!row) return make("dormant", needs?.wakesAt ? wakingWords(needs.wakesAt, input.now, true) : "a message starts it");
  return { ...make("idle"), said };
}

/** Every open session's row, grouped in {@link AGENT_STATE_ORDER}; within a
 *  group, the newest session first, and under its Driver's move the newest
 *  halt (one whose time is not known after them). Empty groups are left out. */
export function agentGroups(input: AgentInputs): { state: AgentState; rows: AgentRow[] }[] {
  const haltedAt = (r: AgentRow) => {
    const at = r.state === "held" && input.haltedAt?.[r.session.id];
    return at ? parseUtcMs(at) : 0;
  };
  const rows = input.sessions
    .filter((s) => !s.archived && !s.closed_at)
    .map((s) => agentRow(s, input));
  return AGENT_STATE_ORDER.map((state) => ({
    state,
    rows: rows
      .filter((r) => r.state === state)
      .sort((a, b) => haltedAt(b) - haltedAt(a) || b.session.created_at.localeCompare(a.session.created_at)),
  })).filter((g) => g.rows.length > 0);
}
