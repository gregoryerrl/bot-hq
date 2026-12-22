import type { OpenSessionHalt, SessionInfo } from "../lib/bindings";
import type { SessionRuntime } from "../stores/runtime";
import type { SessionActivity } from "../stores/activity";
import { worstHealth } from "../stores/health";

type SessionHealth = Parameters<typeof worstHealth>[0];

/**
 * Relay's Agents page: every open session in one state, the first that
 * applies, from what the backend and the classic shell's live stores say —
 * nothing guessed:
 *
 * 1. `dead` — a participant's runtime reads dead (the live health store, or
 *    the runtime read's slot health);
 * 2. `paused` — the session is paused;
 * 3. `busy` — a turn runs (or is being cancelled);
 * 4. `awaiting` — an ordinary halt is recorded, or the backend says the
 *    session awaits the user and no temporary halt explains it;
 * 5. `dormant` — `get_session_runtime` does not list it: no runtime (the
 *    backend lists the live sessions and the ones stored paused);
 * 6. `idle` — the rest. A temporary halt is idle with its wake time.
 */
export type AgentState = "dead" | "paused" | "busy" | "awaiting" | "dormant" | "idle";

export const AGENT_STATE_ORDER: AgentState[] = ["awaiting", "busy", "paused", "dead", "idle", "dormant"];

export const AGENT_STATE_LABEL: Record<AgentState, string> = {
  awaiting: "Awaiting you",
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
  exit_unconfirmed: "a stopped runtime was not seen to exit",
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
  /** The live activity store (`session:activity`), newer than the read. */
  activity: Record<string, SessionActivity | undefined>;
  pauseDetail: Record<string, string | undefined>;
  health: Record<string, SessionHealth | undefined>;
  halts: OpenSessionHalt[];
  drivers: Set<string>;
  /** Words for a wake time (`wakesLabel` against now). */
  wakes: (iso: string) => string;
}

/** One open session's state and note. */
export function agentRow(session: SessionInfo, input: AgentInputs): AgentRow {
  const row = input.runtime.find((r) => r.session_id === session.id);
  const halt = input.halts.find((h) => h.session_id === session.id);
  const driver = input.drivers.has(session.id);
  const make = (state: AgentState, note: string | null = null): AgentRow => ({ session, state, note, driver });
  if (!row) return make("dormant", "no runtime; a message starts it");
  const activity = input.activity[session.id] ?? (row.activity as SessionActivity);
  const slotDead = row.slot0_health === "dead" || row.slot1_health === "dead";
  if (worstHealth(input.health[session.id]) === "dead" || slotDead) return make("dead", "a participant's runtime is dead");
  if (activity === "paused") {
    const detail = input.pauseDetail[session.id] ?? row.pause_detail ?? null;
    return make("paused", detail ? (PAUSE_DETAIL_WORDS[detail] ?? detail) : null);
  }
  if (activity === "busy" || activity === "cancelling") return make("busy", activity === "cancelling" ? "its turn is being cancelled" : null);
  if (halt && !halt.wake_at) return make("awaiting", "halted — your move");
  if (activity === "awaiting_user" && !halt?.wake_at) return make("awaiting", null);
  if (halt?.wake_at) return make("idle", `halted · ${input.wakes(halt.wake_at)}`);
  return make("idle");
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
