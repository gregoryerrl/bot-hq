import type { ReactNode } from "react";
import { cn } from "../lib/cn";
import { formatRelative, formatShort, formatTimestamp } from "../lib/time";
import { rowWords, type WorkItem } from "./model";

/**
 * A time on a Relay page: the one short form (`14:05`, or `Dec 21 14:05` when
 * it is not today), the whole of it on hover. `age` says how long ago instead,
 * for a card that waits and a line just said.
 */
export function When({ at, age = false, className }: { at: string; age?: boolean; className?: string }) {
  return (
    <time dateTime={at} title={formatTimestamp(at)} className={className}>
      {age ? formatRelative(at) : formatShort(at)}
    </time>
  );
}

/** Why a row at a station stands where it does, in two lines. What is worked
 *  tells its latest line: with its age, whether it is from before the turn that
 *  runs, and in the live colour only where it is of that turn. A halt has its
 *  own age. */
export function RowReason({ row, children }: { row: Pick<WorkItem, "move" | "reason" | "since" | "spoken" | "halt">; children?: ReactNode }) {
  const works = row.move === "watching";
  return (
    <span className={cn("rl-clamp2", works && (row.spoken === undefined || row.spoken === "now") && "rl-live")}>
      {children}
      {works && row.since && (
        <>
          <When at={row.since} age />
          {" · "}
        </>
      )}
      {works && row.spoken === "before" && "before this turn: "}
      {rowWords(row, Date.now())}
    </span>
  );
}
