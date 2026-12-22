import { useEffect } from "react";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { SessionInfo, WatchView } from "../lib/bindings";
import { formatTimestamp } from "../lib/time";
import { journalTarget } from "./Journal";
import type { Station } from "./stations";

/** A condition watch's kind from its stored condition (`{"kind": …}`), or
 *  null for an event watch or a condition that does not parse. */
export function conditionKind(w: Pick<WatchView, "condition">): string | null {
  if (!w.condition) return null;
  try {
    const v: unknown = JSON.parse(w.condition);
    return v && typeof v === "object" && typeof (v as { kind?: unknown }).kind === "string"
      ? (v as { kind: string }).kind
      : null;
  } catch {
    return null;
  }
}

/**
 * The tuned Driver's watches as stored (`list_session_watches`, the read
 * `app_control watches` returns): event watches with what they name and what
 * is pending, condition watches with their condition verbatim, deadline and
 * checks. No event tells the frontend that a watch changed, so the pane is
 * read when it opens (and on a resync); "Read again" re-reads it.
 */
export function RadioWatches({ station }: { station: Station }) {
  const read = useTauriQuery<WatchView[]>("list_session_watches", { sessionId: station.sessionId });
  const sessions = useTauriQuery<SessionInfo[]>("list_sessions");
  const titleOf = (id: string) => sessions.data?.find((s) => s.id === id)?.title || undefined;
  const refetch = read.refetch;
  useEffect(() => {
    void refetch();
  }, [refetch]);
  if (read.isPending) return <p className="rl-empty">Reading its watches…</p>;
  if (read.isError)
    return (
      <div className="rl-rscroll">
        <p className="rl-alert" role="alert">
          Could not read its watches: {errorMessage(read.error)}
        </p>
        <button type="button" className="rl-soft" onClick={() => void refetch()} disabled={read.isFetching}>
          {read.isFetching ? "Reading…" : "Read again"}
        </button>
      </div>
    );
  const watches = read.data ?? [];
  return (
    <div className="rl-rscroll">
      {watches.length === 0 && <p className="rl-empty">This Driver holds no watch.</p>}
      {watches.map((w) => {
        const kind = conditionKind(w);
        return (
          <section key={`${w.slug}:${w.request_id}`} className="rl-record" aria-label={`Watch ${w.request_id}`}>
            <h3>
              {w.condition ? `Condition · ${kind ?? "unreadable"}` : "Events"} · {w.request_id}
            </h3>
            <small>
              {w.slug} · {w.wake ? "wakes the Driver" : "does not wake"} · made {formatTimestamp(w.created_at)}
            </small>
            {w.condition ? (
              <>
                <pre className="rl-evdetail">{w.condition}</pre>
                <p>
                  {w.ended
                    ? `Ended: ${w.ended}`
                    : `Checked every ${w.every_secs ?? "?"} s${
                        w.next_check_at ? `; next ${formatTimestamp(w.next_check_at)}` : ""
                      }`}
                  {w.deadline ? ` · deadline ${formatTimestamp(w.deadline)}` : ""}
                  {w.probe_errors > 0 ? ` · ${w.probe_errors} probe error${w.probe_errors === 1 ? "" : "s"} in a row` : ""}
                </p>
              </>
            ) : (
              <>
                <p>
                  Sessions:{" "}
                  {w.targets
                    ? w.targets.map((t) => journalTarget(t, titleOf).text).join(", ")
                    : "every other session that holds no controller"}
                </p>
                <p>Kinds: {w.kinds ? w.kinds.join(", ") : "the attention kinds"}</p>
              </>
            )}
            <p>
              {w.pending_since !== null
                ? `Pending since journal row ${w.pending_since}${w.pending_kind ? ` (${w.pending_kind})` : ""}`
                : "Nothing pending"}
              {w.woke_at ? ` · last woke ${formatTimestamp(w.woke_at)}` : ""}
            </p>
          </section>
        );
      })}
      <button type="button" className="rl-soft" onClick={() => void refetch()} disabled={read.isFetching}>
        {read.isFetching ? "Reading…" : "Read again"}
      </button>
    </div>
  );
}
