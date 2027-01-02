/**
 * How a project's Driver stands, in a few words: one rule for its project's
 * heading and its card on the Desk. From the runtime snapshot, the stuck
 * Drivers and the record of its halt; nothing of its chat is read for it.
 */
import type { StuckDriverView } from "../lib/bindings";
import { formatShort, parseUtcMs } from "../lib/time";
import { anyHealth, type SessionRuntime } from "../stores/runtime";
import type { Place } from "./places";
import { wakesLater } from "./stations";

export interface DriverState {
  words: string;
  /** What it means for the user: something is wrong, it works, or neither. */
  tone: "bad" | "works" | "plain";
}

/** Since when its oldest running turn runs, by the runtime's own clock. */
export function workingSince(run: Pick<SessionRuntime, "busy_turns"> | null | undefined, now: number): number | null {
  const starts = (run?.busy_turns ?? []).map((t) => parseUtcMs(t.started_at)).filter((at) => Number.isFinite(at) && at <= now);
  return starts.length > 0 ? Math.min(...starts) : null;
}

/** `3 min`, `2 h 5 min`. */
function howLong(ms: number): string {
  const min = Math.max(1, Math.floor(ms / 60_000));
  return min < 60 ? `${min} min` : `${Math.floor(min / 60)} h ${min % 60} min`;
}

interface Reads {
  /** `null`: it does not run. `undefined`: that is not read. */
  run: SessionRuntime | null | undefined;
  stuck: StuckDriverView | undefined;
  working: boolean;
  /** Every read has answered: those a count rests on, and those that say
   *  whether something stops a Driver (`sawAll`). */
  whole: boolean;
  /** Whether a Driver of this project can go on gave no answer. */
  unsure: boolean;
  now: number;
}

type Of = Pick<Place, "driverId" | "driver" | "worked">;

const UNREAD = "Not fully read";

/** What is known of it, and that it is not all where a Driver gave no answer. */
export function driverState(of: Of, reads: Reads): DriverState {
  const known = knownState(of, reads);
  return reads.unsure && known.words !== UNREAD ? { ...known, words: `${known.words}, not fully read` } : known;
}

function knownState({ driverId, driver, worked }: Of, { run, stuck, working, whole, unsure, now }: Reads): DriverState {
  const plain = (words: string): DriverState => ({ words, tone: "plain" });
  const bad = (words: string): DriverState => ({ words, tone: "bad" });
  if (driverId === null) return bad("No Driver yet");
  if (!driver) return whole ? bad("Its Driver's session is not open") : plain("Not read");
  const halt = driver.halt;
  const wakes = halt?.wake_at && wakesLater(halt, now) ? `${driver.resumesItself ? "wakes at" : "wake set for"} ${formatShort(halt.wake_at, now)}` : null;
  const paused = driver.state === "paused";
  if (run?.failing?.some((f) => f.on === "refused")) return bad(`${paused ? "Paused, refused" : "Refused"} by its provider`);
  if (paused) return plain("Paused");
  if (stuck?.kind === "provider_limit") return bad(["At its provider's limit", wakes].filter(Boolean).join(", "));
  if (stuck?.kind === "dead" || (run && anyHealth(run, "dead"))) return bad("Stopped after errors");
  if (working) {
    const since = workingSince(run, now);
    return { words: since === null ? "Working" : `Working · ${howLong(now - since)}`, tone: "works" };
  }
  if (run?.failing?.length) return bad("Its turns fail");
  if (wakes) return plain(`${halt?.at_rest ? "At rest" : "Halted"}, ${wakes}`);
  if (driver.haltWords) return plain(driver.haltWords.charAt(0).toUpperCase() + driver.haltWords.slice(1));
  if (!whole || unsure || run === undefined) return plain(UNREAD);
  // What waits in its project is said by what counts it, not of the Driver.
  return plain(worked ? "At rest" : "Ready");
}
