import type { ReactNode } from "react";
import { useSharedNow } from "../hooks/useNow";
import { Valley } from "./Pixels";
import type { ReadState } from "./useRelayData";

/** `MONDAY, DECEMBER 21` in the user's own clock and language. */
function dayLabel(ms: number) {
  return new Date(ms)
    .toLocaleDateString(undefined, { weekday: "long", month: "long", day: "numeric" })
    .toUpperCase();
}

const hm = (ms: number) => {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};

/** The headline: how many work items are the user's move right now. */
export function needsHeadline(n: number) {
  if (n === 0) return "No items blocked on you";
  return n === 1 ? "1 item needs you" : `${n} items need you`;
}

/** The line under it, for what needs the user off the Desk (a Driver's own
 *  card or halt): never folded into the headline's count, never hidden. */
export function offDeskLine(n: number) {
  if (n === 0) return null;
  return n === 1 ? "and 1 Driver session needs you" : `and ${n} Driver sessions need you`;
}

/**
 * The landscape at the top of the Desk, with the real count of what needs
 * the user over it: the work items on the user's move, and the Driver
 * sessions that need the user beside them. `children` are the vista's actions.
 */
export function Vista({
  waiting,
  offDesk = 0,
  reads = { state: "ready" },
  children,
}: {
  waiting: number;
  offDesk?: number;
  /** A count is said only when every read it rests on has answered. */
  reads?: ReadState;
  children?: ReactNode;
}) {
  const ready = reads.state === "ready";
  const headline =
    reads.state === "loading"
      ? "Reading what waits on you…"
      : reads.state === "failed"
        ? "Could not read what waits on you"
        : needsHeadline(waiting);
  const off = ready ? offDeskLine(offDesk) : null;
  const now = useSharedNow();
  return (
    <section className="rl-vista" aria-label="What needs you">
      <Valley />
      <div className="rl-vtime">
        {dayLabel(now)} &nbsp;/&nbsp; {hm(now)}
      </div>
      <h1>{headline}</h1>
      {reads.state === "failed" && (
        <p className="rl-vsub" role="alert">
          No answer from {reads.what.join(", ")}. The classic UI reads the same records.
        </p>
      )}
      {off && <p className="rl-vsub">{off}</p>}
      <div className="rl-vactions">{children}</div>
    </section>
  );
}
