import { NOT_RUNNING } from "../stores/runtime";
import { cn } from "../lib/cn";
import type { AgentHealth } from "../stores/health";

// Semantic status tokens: `success` (green) / `warning` (amber) / `error` (red).
type DotState = AgentHealth | "dormant";
const STYLES: Record<DotState, { dot: string; label: string }> = {
  dormant: { dot: "bg-muted", label: NOT_RUNNING },
  running: { dot: "bg-success", label: "running" },
  retrying: { dot: "bg-warning animate-pulse", label: "retrying (transient API error)" },
  stalled: { dot: "bg-error animate-pulse", label: "stalled — no response, possibly hung" },
  dead: { dot: "bg-error", label: "stopped — gave up after errors" },
};

/** A small colored liveness dot for an agent. `undefined` health is treated as
 *  running (the event only fires on transitions). `hideWhenHealthy` suppresses
 *  the dot while running — for low-noise problem-only indicators (dashboard). */
export function HealthDot({
  health,
  name,
  hideWhenHealthy = false,
}: {
  health?: DotState;
  name: string;
  hideWhenHealthy?: boolean;
}) {
  const state: DotState = health ?? "running";
  if (hideWhenHealthy && state === "running") return null;
  const s = STYLES[state];
  return (
    <span
      className={cn("inline-block size-2 shrink-0 rounded-full align-middle", s.dot)}
      title={`${name}: ${s.label}`}
      aria-label={`${name} ${s.label}`}
    />
  );
}

