import { ContextMeter } from "../components/ContextMeter";
import { HealthDot } from "../components/HealthDot";
import { participantLabel, participantRuntime, useParticipantLabels } from "../lib/participants";
import { runningTool } from "../lib/runningTool";
import { useActivityStore } from "../stores/activity";
import { useChatStore } from "../stores/chat";
import { useContextStore } from "../stores/context";
import { useHealthStore } from "../stores/health";
import { busyBySlot, NOT_RUNNING } from "../stores/runtime";
import { HEALTH_WORDS } from "./agentState";
import { useStanding } from "./useRelayData";
import { When } from "./When";

/** Subscribe only to the outstanding-call flag. An unanswered call does not
 * show that a process is still running, or that its participant has a turn. */
function PendingTool({ sessionId, slug }: { sessionId: string; slug: string }) {
  const waiting = useChatStore((s) => !!runningTool(s.messages[sessionId], slug));
  return waiting ? " · Awaiting tool result" : null;
}

/** Who is in a session, and what each of them does: its health, its turn and,
 *  with `meters`, how full its context is. */
export function Roster({ sessionId, closed = false, meters = true }: { sessionId: string; closed?: boolean; meters?: boolean }) {
  const { participants, slugs } = useParticipantLabels(sessionId);
  const { runtime } = useStanding(sessionId);
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  const busy = useActivityStore((s) => s.busyBySession[sessionId]);
  const health = useHealthStore((s) => s.bySession[sessionId]);
  const healthSince = useHealthStore((s) => s.sinceBySession[sessionId]);
  const agentContext = useContextStore((s) => s.bySession[sessionId]);
  const slugOf = (key: string) => (Object.hasOwn(slugs, key) ? slugs[key]! : key);
  const busySlugs = new Set(
    Object.entries(busy ?? (runtime && !closed ? busyBySlot(runtime) : {}))
      .filter(([, b]) => b)
      .map(([key]) => slugOf(key)),
  );
  return (
    <ul className="rl-roster" aria-label="Who is in this session">
      {participants.map((p) => {
        const label = participantLabel(p);
        const dormant = !closed && p.enabled && runtime === null;
        const state = dormant ? "dormant" : participantRuntime(health, participants, p) ?? "running";
        const since = participantRuntime(healthSince, participants, p);
        return (
          <li key={p.slug} data-state={!p.enabled ? "off" : dormant ? "dormant" : busySlugs.has(p.slug) ? "busy" : "idle"}>
            <HealthDot health={state} name={label} />
            <span>{label}</span>
            <small data-health={state}>
              {!p.enabled
                ? "disabled"
                : state === "dormant"
                  ? NOT_RUNNING
                  : state !== "running"
                    ? HEALTH_WORDS[state]
                    : busySlugs.has(p.slug)
                      ? "working"
                      : p.participation_mode === "on_mention"
                        ? "on mention"
                        : activity === undefined && (closed || runtime === undefined)
                          ? "Turn unknown"
                          : "No active turn"}
              {p.enabled && state === "running" && <PendingTool sessionId={sessionId} slug={p.slug} />}
              {p.enabled && !dormant && state !== "running" && since !== undefined && (
                <>
                  {" since "}
                  <When at={new Date(since).toISOString()} />
                </>
              )}
            </small>
            {meters && <ContextMeter context={participantRuntime(agentContext, participants, p)} name={label} />}
          </li>
        );
      })}
    </ul>
  );
}
