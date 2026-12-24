import type { ReactNode } from "react";
import { useSharedNow } from "../hooks/useNow";
import { waitingWords, type Waiting } from "../lib/standing";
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

/**
 * The landscape at the top of the Desk, with the real count of what needs
 * the user over it, in the words the Queue and Agents count in
 * (`waitingWords`): cards to answer, sessions halted, tasks that ask, Driver
 * sessions included. `children` are the vista's actions.
 */
export function Vista({
  waiting,
  reads = { state: "ready" },
  children,
}: {
  waiting: Waiting;
  /** A count is said only when every read it rests on has answered. */
  reads?: ReadState;
  children?: ReactNode;
}) {
  const headline =
    reads.state === "loading"
      ? "Reading what waits on you…"
      : reads.state === "failed"
        ? "Could not read what waits on you"
        : waitingWords(waiting);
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
      <div className="rl-vactions">{children}</div>
    </section>
  );
}
