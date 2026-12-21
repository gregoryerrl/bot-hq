import type { ReactNode } from "react";
import { useSharedNow } from "../hooks/useNow";
import { Valley } from "./Pixels";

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
  children,
}: {
  waiting: number;
  offDesk?: number;
  children?: ReactNode;
}) {
  const off = offDeskLine(offDesk);
  const now = useSharedNow();
  return (
    <section className="rl-vista" aria-label="What needs you">
      <Valley />
      <div className="rl-vtime">
        {dayLabel(now)} &nbsp;/&nbsp; {hm(now)}
      </div>
      <h1>{needsHeadline(waiting)}</h1>
      {off && <p className="rl-vsub">{off}</p>}
      <div className="rl-vactions">{children}</div>
    </section>
  );
}
