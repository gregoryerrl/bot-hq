import { formatRelative, formatShort, formatTimestamp } from "../lib/time";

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
