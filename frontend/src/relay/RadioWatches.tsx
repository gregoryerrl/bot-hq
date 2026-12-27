import { useEffect } from "react";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { SessionInfo, WatchView } from "../lib/bindings";
import { formatShort } from "../lib/time";
import { Fold } from "./Fold";
import { journalTarget } from "./Journal";
import { kindWords } from "./journalWords";
import type { Station } from "./stations";
import { When } from "./When";

/** A condition watch's stored condition (`{"kind": …}`), or null for an event
 *  watch or a condition that does not parse. */
export function parseCondition(w: Pick<WatchView, "condition">): ({ kind: string } & Record<string, unknown>) | null {
  if (!w.condition) return null;
  try {
    const v: unknown = JSON.parse(w.condition);
    return v && typeof v === "object" && typeof (v as { kind?: unknown }).kind === "string"
      ? (v as { kind: string })
      : null;
  } catch {
    return null;
  }
}

/** What a condition waits for (`control_conditions.rs`, `Condition`), by the
 *  name that tells it from another of its kind. */
function conditionWords(c: ReturnType<typeof parseCondition>): string {
  switch (c?.kind) {
    case "ci_run": {
      const run = typeof c.run_id === "number" ? `CI run ${c.run_id}` : "a CI run";
      const what = typeof c.job === "string" ? `the ${c.job} job of ${run}` : run;
      const later = typeof c.after_attempt === "number" ? `, attempt ${c.after_attempt + 1} or later` : "";
      return `when ${what} ${c.until === "started" ? "starts" : "ends"}${later}`;
    }
    case "git_ref":
      return `when ${typeof c.ref === "string" ? c.ref : "a git ref"} moves`;
    case "path": {
      const what = typeof c.path === "string" ? c.path : "a file";
      return `when ${what} ${c.until === "exists" ? "appears" : c.until === "gone" ? "is gone" : "changes"}`;
    }
    case "process":
      return `when ${typeof c.pid === "number" ? `process ${c.pid}` : "a process"} ends`;
    case "time":
      return typeof c.at === "string" ? `at ${formatShort(c.at)}` : "at a set time";
    case "disk": {
      const less = typeof c.below_gib === "number" ? `less than ${c.below_gib} GiB` : "too little";
      return `when the disk that holds ${typeof c.path === "string" ? c.path : "a folder"} has ${less} free`;
    }
    default:
      return "on a condition this page cannot read";
  }
}

const count = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** A watch in one sentence: what it waits for, and whether that wakes. */
export function watchSentence(w: Pick<WatchView, "condition" | "kinds" | "targets" | "wake">): string {
  const what = w.condition
    ? conditionWords(parseCondition(w))
    : `on ${w.kinds ? `${count(w.kinds.length, "kind")} of event` : "what needs attention"} in ${
        w.targets ? count(w.targets.length, "place") : "every session that holds no Driver"
      }`;
  return w.wake ? `Wakes this Driver ${what}` : `Keeps a note for this Driver ${what}, without waking it`;
}

const ENDED_WORDS: Record<string, string> = {
  met: "It happened",
  expired: "Its time ran out first",
  // The reads failed, or the CI run ended without the job it waited for.
  failed: "It ended without an answer",
};

/** Where a watch stands now. */
function watchState(w: WatchView): string {
  const parts = [];
  if (w.condition) {
    // When and with what, as long as the journal holds the event.
    const when = w.ended_at ? ` at ${formatShort(w.ended_at)}` : "";
    const what = w.ended_detail ? `: ${w.ended_detail}` : "";
    parts.push(w.ended ? (ENDED_WORDS[w.ended] ?? `Ended: ${w.ended}`) + when + what : "Still waiting");
    if (!w.ended && w.blind_since) parts.push(`could not read anything since ${formatShort(w.blind_since)}`);
    if (!w.ended && w.deadline) parts.push(`gives up ${formatShort(w.deadline)}`);
  } else {
    parts.push(
      w.pending_since !== null
        ? `Something it has not read yet${w.pending_kind ? `: ${kindWords(w.pending_kind)}` : ""}`
        : "Nothing new since it last read",
    );
  }
  if (w.woke_at) parts.push(`last woke it ${formatShort(w.woke_at)}`);
  return parts.join(" · ");
}

/**
 * The tuned Driver's watches (`list_session_watches`, the read `app_control
 * watches` returns): one sentence each and where it stands, with the watch as
 * stored under "As stored" — an event watch's sessions and kinds, a condition
 * watch's condition verbatim, its deadline and checks. No event tells the
 * frontend that a watch changed, so the pane is read when it opens (and on a
 * resync); "Read again" re-reads it.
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
      {watches.map((w) => (
        <section key={`${w.slug}:${w.request_id}`} className="rl-record" aria-label={`Watch ${w.request_id}`}>
          <h3>{watchSentence(w)}</h3>
          <small>{watchState(w)}</small>
          <Fold name="As stored" holds={w.request_id} label={`Watch ${w.request_id} as stored`}>
            <Stored watch={w} titleOf={titleOf} />
          </Fold>
        </section>
      ))}
      <button type="button" className="rl-soft" onClick={() => void refetch()} disabled={read.isFetching}>
        {read.isFetching ? "Reading…" : "Read again"}
      </button>
    </div>
  );
}

/** A watch's record, whole. */
function Stored({ watch: w, titleOf }: { watch: WatchView; titleOf: (id: string) => string | undefined }) {
  return (
    <>
      <p>
        {w.slug} · {w.wake ? "wakes" : "does not wake"} · made <When at={w.created_at} />
      </p>
      {w.condition ? (
        <>
          <pre className="rl-evdetail">{w.condition}</pre>
          <p>
            Checked every {w.every_secs ?? "?"} s
            {!w.ended && w.next_check_at && (
              <>
                , next <When at={w.next_check_at} />
              </>
            )}
            {w.deadline && (
              <>
                {" "}
                · deadline <When at={w.deadline} />
              </>
            )}
            {w.ended && ` · ended: ${w.ended}`}
            {w.probe_errors > 0 && ` · ${count(w.probe_errors, "probe error")} in a row`}
            {w.blind_error && ` · last error: ${w.blind_error}`}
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
      {w.pending_since !== null && (
        <p>
          Pending since journal row {w.pending_since}
          {w.pending_kind ? ` (${w.pending_kind})` : ""}
        </p>
      )}
    </>
  );
}
