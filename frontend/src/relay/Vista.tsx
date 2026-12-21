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

/** The headline: how many sessions wait on the user right now. */
export function needsHeadline(n: number) {
  if (n === 0) return "Nothing is waiting on you";
  return n === 1 ? "1 session needs you" : `${n} sessions need you`;
}

/**
 * The landscape at the top of the Desk, with the real count of what needs
 * the user over it. `children` are the vista's actions.
 */
export function Vista({ waiting, children }: { waiting: number; children?: ReactNode }) {
  const now = useSharedNow();
  return (
    <section className="rl-vista" aria-label="What needs you">
      <Valley />
      <div className="rl-vtime">
        {dayLabel(now)} &nbsp;/&nbsp; {hm(now)}
      </div>
      <h1>{needsHeadline(waiting)}</h1>
      <div className="rl-vactions">{children}</div>
    </section>
  );
}
