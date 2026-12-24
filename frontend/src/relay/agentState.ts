import type { NeedsYou } from "../lib/attention";
import type { SessionInfo } from "../lib/bindings";
import { plainLine } from "../lib/plainLine";
import { haltStanding, standingWords, usersMove } from "../lib/standing";
import type { AgentHealth } from "../stores/health";
import type { SessionRuntime } from "../stores/runtime";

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
 * 5. `held` — a halt that is its Driver's move, or its Driver's hold;
 * 6. `dormant` — `get_session_runtime` does not list it: no runtime (the
 *    backend lists the live sessions and the ones stored paused);
 * 7. `idle` — the rest: at rest. A temporary halt still ahead of its wake
 *    time is said on the row of either.
 */
export type AgentState = "yours" | "dead" | "paused" | "busy" | "held" | "dormant" | "idle";

/** A participant's health where it is not running, in words beside its dot. */
export const HEALTH_WORDS: Record<Exclude<AgentHealth, "running">, string> = {
  retrying: "retrying after an API error",
  // 90 seconds without output while no tool runs: long thinking looks the same.
  stalled: "silent, possibly stuck",
  dead: "stopped after errors",
};

export const AGENT_STATE_ORDER: AgentState[] = ["yours", "busy", "held", "paused", "dead", "idle", "dormant"];

export const AGENT_STATE_LABEL: Record<AgentState, string> = {
  yours: "Your move",
  held: "Its Driver's move",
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
  /** One plain line under the title; null when the state says it all. */
  note: string | null;
  driver: boolean;
}

export interface AgentInputs {
  sessions: SessionInfo[];
  /** `get_session_runtime`'s rows: the sessions that have a runtime. */
  runtime: SessionRuntime[];
  /** What waits, per session (`needsYouBySession`). */
  needs: Record<string, NeedsYou>;
  drivers: Set<string>;
  now: number;
}

/** What the runtime does, in the words a row under another state adds. */
function runtimeWords(row: SessionRuntime | undefined): string | null {
  if (!row) return "not running";
  if (row.slot0_health === "dead" || row.slot1_health === "dead") return "a participant stopped after errors";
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
  const runs = runtimeWords(row);
  const make = (state: AgentState, ...notes: (string | null)[]): AgentRow => ({
    session,
    state,
    note: notes.filter(Boolean).join("; ") || null,
    driver,
  });
  // What the group's name already says is not said again on the row.
  const more = standing === "resting" ? null : words;
  if (usersMove(needs, driver)) return make("yours", words, runs);
  if (row && (row.slot0_health === "dead" || row.slot1_health === "dead")) return make("dead", more);
  if (row?.activity === "paused") {
    const detail = row.pause_detail;
    return make("paused", detail && detail !== "at_rest" ? (PAUSE_DETAIL_WORDS[detail] ?? detail) : null);
  }
  // Its newest line, as the Sessions tile's quickview has it.
  if (row?.activity === "busy") return make("busy", plainLine(session.last_message ?? ""));
  if (row?.activity === "cancelling") return make("busy", runs);
  if (standing === "driver" || standing === "held") return make("held", words, runs);
  if (standing === "none" && row?.activity === "awaiting_user") {
    return make("idle", "it says it awaits you, with no card or halt on record");
  }
  if (!row) return make("dormant", more ?? "a message starts it");
  return make("idle", more);
}

/** Every open session's row, grouped in {@link AGENT_STATE_ORDER}; within a
 *  group, the newest session first. Empty groups are left out. */
export function agentGroups(input: AgentInputs): { state: AgentState; rows: AgentRow[] }[] {
  const rows = input.sessions
    .filter((s) => !s.archived && !s.closed_at)
    .map((s) => agentRow(s, input));
  return AGENT_STATE_ORDER.map((state) => ({
    state,
    rows: rows
      .filter((r) => r.state === state)
      .sort((a, b) => b.session.created_at.localeCompare(a.session.created_at)),
  })).filter((g) => g.rows.length > 0);
}
