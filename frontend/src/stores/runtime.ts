import type { AgentBusy, PauseDetail, SessionActivity, TurnStarts } from "./activity";
import type { AgentHealth } from "./health";
import type { TurnsFailing } from "../lib/bindings";
import { slotKey } from "../lib/participants";

/** One live session's runtime snapshot from the backend `get_session_runtime`
 *  command (Bug C backfill). Mirrors the Rust `SessionRuntime` (snake_case).
 *
 *  The `slot0_*` / `slot1_*` field names are **turn slots 0 and 1**, not
 *  agents — `src/tauri_cmd/sessions.rs` fills them from
 *  `handle.participants.get(0)` / `.get(1)`. They were `brian_*` / `rain_*`
 *  until the D10 hard retirement. See {@link slotKey}. */
export interface SessionRuntime {
  session_id: string;
  activity: string;
  slot0_busy: boolean;
  slot1_busy: boolean;
  /** Every busy turn slot (round 12) — the pair above stops at slot 1. */
  busy_slots: number[];
  /** The same turns with the time each was handed out. */
  busy_turns?: { slot: number; started_at: string }[];
  /** How a paused session stands (#216 A4); null in any other state. */
  pause_detail: string | null;
  slot0_health: string | null;
  slot1_health: string | null;
  /** Of every participant after those two, in turn order. */
  rest_health?: string[];
  /** Set by the watchdog only after ten minutes of no visible work. */
  no_visible_work_ms?: number | null;
  /** The participants whose turns fail, from the halt that says it until a
   *  turn works. */
  failing?: TurnsFailing[];
  attention: string | null;
}

export const NOT_RUNNING = "not running";

/** null means the runtime list answered without this session. A pending or
 *  failed read (even with cached rows) leaves its presence unknown. */
export function runtimeFor(
  read: { isSuccess: boolean; data: SessionRuntime[] | undefined },
  sessionId: string,
): SessionRuntime | null | undefined {
  if (!read.isSuccess || !Array.isArray(read.data)) return undefined;
  return read.data.find(row => row.session_id === sessionId) ?? null;
}

/** Whether any participant of the session has this health. */
export const anyHealth = (
  r: Pick<SessionRuntime, "slot0_health" | "slot1_health" | "rest_health">,
  health: AgentHealth,
): boolean => [r.slot0_health, r.slot1_health, ...(r.rest_health ?? [])].includes(health);

/**
 * The two busy booleans of a SLOT-SHAPED payload, as a keyed busy map.
 *
 * **The single place the frozen pair is unpacked.** Both producers of a busy
 * map are this shape — the live `session:activity` event
 * (`SessionActivityEvent { slot0_busy, slot1_busy }`, filled in
 * `src/core/activity.rs` from `slugs.get(0)` / `.get(1)`) and the
 * `get_session_runtime` backfill below — and both go through here, so they
 * cannot land under different keys and leave the turn-status line resolving one
 * and not the other.
 *
 * Keying it by the literal `brian` / `rain` is what made the line print
 * "brian is working": no rc3 roster has those slugs, so the roster lookup missed
 * and the raw key rendered (rc3 D10).
 *
 * **The pin that matters is in `Providers.test.tsx`, not the one below.** This
 * function being correct says nothing about whether anything calls it: re-keying
 * the map inline at the `session:activity` handler left the whole suite green
 * while every test here still passed. Those tests fire the event and read the
 * store, so they fail when the wire is cut rather than when the unpacker is.
 */
export function busyBySlot(p: {
  slot0_busy: boolean;
  slot1_busy: boolean;
  busy_slots?: number[];
}): AgentBusy {
  // The pair names slots 0 and 1; `busy_slots` (round 12) names every busy
  // slot, so a roster of three or more shows its later participants working.
  // Both are read — a payload from an older producer carries only the pair.
  const out: AgentBusy = { [slotKey(0)]: p.slot0_busy, [slotKey(1)]: p.slot1_busy };
  for (const slot of p.busy_slots ?? []) out[slotKey(slot)] = true;
  return out;
}

/** When each turn in flight was handed out, under the busy map's own keys. */
export function startsBySlot(p: { busy_turns?: { slot: number; started_at: string }[] }): TurnStarts {
  const out: TurnStarts = {};
  for (const turn of p.busy_turns ?? []) {
    const at = Date.parse(turn.started_at);
    if (!Number.isNaN(at)) out[slotKey(turn.slot)] = at;
  }
  return out;
}

/** Seed the event-driven activity + health stores from a one-shot runtime
 *  snapshot. Those stores are otherwise populated only by `session:activity` /
 *  `session:agent_health` events, which fire on transitions and can be missed
 *  during the respawn window before the React listeners mount — leaving the
 *  footer / tiles / input-indicator stale until the next transition. Pure: takes
 *  the store setters so it's unit-testable. Null health = agent not yet tracked
 *  → skip (a missing entry reads as healthy, same as a missing event). */
export function seedRuntimeStores(
  rows: SessionRuntime[],
  setActivity: (
    id: string,
    a: SessionActivity,
    busy?: AgentBusy,
    pauseDetail?: PauseDetail | null,
    started?: TurnStarts,
  ) => void,
  setHealth: (id: string, agent: string, h: AgentHealth) => void,
  setAttention?: (id: string, state: string | null) => void,
): void {
  for (const r of rows) {
    // Slot-shaped wire -> slot keys, through the same unpacking the live event
    // uses. Keying these by the literal slugs `"brian"` / `"rain"` is what
    // blanked every health dot after a restart: no rc3 roster has those slugs,
    // so `SessionView`'s per-participant lookup missed every entry this seeded.
    // The Pause's detail with it (#216 A4, EYES 9fb38dcc): a mount or a
    // refetch must not read a Pause as more at rest than the live event did.
    setActivity(
      r.session_id,
      r.activity as SessionActivity,
      busyBySlot(r),
      (r.pause_detail ?? null) as PauseDetail | null,
      startsBySlot(r),
    );
    if (r.slot0_health)
      setHealth(r.session_id, slotKey(0), r.slot0_health as AgentHealth);
    if (r.slot1_health)
      setHealth(r.session_id, slotKey(1), r.slot1_health as AgentHealth);
    // Null = clear — pass it through so a stale pre-reload chip resets.
    if (setAttention) setAttention(r.session_id, r.attention ?? null);
  }
}
