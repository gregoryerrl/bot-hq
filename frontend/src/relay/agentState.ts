import { yourMoveWords } from "../lib/attention";
import type { OpenSessionHalt, SessionInfo } from "../lib/bindings";
import { driverMoves } from "../lib/heldBy";
import type { SessionRuntime } from "../stores/runtime";
import { wakesLater } from "./stations";

/**
 * Relay's Agents page: every open session in one state, the first that
 * applies, from the backend's own records — nothing guessed. The runtime
 * snapshot (`get_session_runtime`) is the one source for activity and
 * health: the Agents page re-reads it on every live activity or health event
 * and on a timer, so a missed event cannot pin an old state (EYES, ae9a49bb).
 * A halt is the recorded one (`list_session_halts`), with or without a
 * runtime, and its wake time is weighed as the radio weighs it (`wakesLater`).
 *
 * 1. `dead` — a participant's runtime reads dead;
 * 2. `paused` — the session is paused;
 * 3. `busy` — a turn runs (or is being cancelled);
 * 4. `held` — such a halt as in 5 with no open card, in a session a Driver
 *    holds or directs and that can be woken (`halt.driver`): the Driver's to
 *    answer, as the Desk says (#248);
 * 5. `awaiting` — an ordinary halt, or a temporary one whose wake time has
 *    passed, or the backend says the session awaits the user — with or
 *    without a runtime. A Driver session whose ring stopped by itself
 *    (`at_rest`) awaits the user only when it has an open card; without one
 *    it is `dormant` or `idle`, "at rest";
 * 6. `dormant` — `get_session_runtime` does not list it: no runtime (the
 *    backend lists the live sessions and the ones stored paused); a
 *    temporary halt still ahead keeps its wake time on the row;
 * 7. `idle` — the rest; a temporary halt still ahead shows its wake time.
 */
export type AgentState = "dead" | "paused" | "busy" | "held" | "awaiting" | "dormant" | "idle";

export const AGENT_STATE_ORDER: AgentState[] = ["awaiting", "busy", "held", "paused", "dead", "idle", "dormant"];

export const AGENT_STATE_LABEL: Record<AgentState, string> = {
  awaiting: "Awaiting you",
  held: "Its Driver's move",
  busy: "Busy",
  paused: "Paused",
  dead: "Runtime stopped",
  idle: "Idle",
  dormant: "Dormant",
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
  halts: OpenSessionHalt[];
  drivers: Set<string>;
  /** Does this session have a card open for the user? */
  cards: (sessionId: string) => boolean;
  now: number;
  /** Words for a wake time (`wakesLabel` against now). */
  wakes: (iso: string) => string;
}

/** One open session's state and note. */
export function agentRow(session: SessionInfo, input: AgentInputs): AgentRow {
  const row = input.runtime.find((r) => r.session_id === session.id);
  const halt = input.halts.find((h) => h.session_id === session.id);
  const driver = input.drivers.has(session.id);
  const make = (state: AgentState, note: string | null = null): AgentRow => ({ session, state, note, driver });
  const ahead = halt !== undefined && wakesLater(halt, input.now);
  const noRuntime = row ? "" : "; no runtime";
  if (row && (row.slot0_health === "dead" || row.slot1_health === "dead")) return make("dead", "a participant's runtime is dead");
  if (row?.activity === "paused") {
    const detail = row.pause_detail;
    return make("paused", detail ? (PAUSE_DETAIL_WORDS[detail] ?? detail) : null);
  }
  if (row?.activity === "busy" || row?.activity === "cancelling") {
    return make("busy", row.activity === "cancelling" ? "its turn is being cancelled" : null);
  }
  if (halt?.at_rest && driver) {
    if (input.cards(session.id)) return make("awaiting", `at rest, with an open card${noRuntime}`);
    return make(row ? "idle" : "dormant", `at rest${noRuntime}`);
  }
  if (halt && !ahead) {
    const overdue = halt.wake_at ? " (its wake time has passed)" : "";
    if (driverMoves(halt.driver)) {
      const words = halt.driver!.held ? "held at rest" : "halted";
      return input.cards(session.id)
        ? make("awaiting", `${words}, with an open card${overdue}${noRuntime}`)
        : make("held", `${words}${overdue}${noRuntime}`);
    }
    return make("awaiting", `${yourMoveWords(halt.driver)}${overdue}${noRuntime}`);
  }
  if (row?.activity === "awaiting_user" && !ahead) return make("awaiting", null);
  const wakes = ahead ? `halted · ${input.wakes(halt!.wake_at!)}` : null;
  if (!row) return make("dormant", wakes ? `${wakes}; no runtime` : "no runtime; a message starts it");
  return make("idle", wakes);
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
