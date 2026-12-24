import { useInfiniteQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Link } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import type { ControlEventView, ControlEventsPageView } from "../lib/bindings";
import { heldBy } from "../lib/heldBy";
import { HOSTED_BASE, relaySessionPath } from "./shellSetting";
import { When } from "./When";

/** Rows asked for per journal page (the backend's cap is 100). */
export const JOURNAL_PAGE = 50;

/** How far back a journal read goes: to an instant, or over all of it. */
export type JournalSpan = { sinceAt: string | null };

/**
 * The control-events journal of `span` (`null`: read nothing yet), newest row
 * first and back a page at a time (`list_control_events`). Whether older rows
 * remain is the backend's word (`next_before_id`): a page can withhold every
 * row it read and still have older ones.
 */
export function useJournal(span: JournalSpan | null) {
  const q = useInfiniteQuery({
    queryKey: ["list_control_events", span],
    enabled: span !== null,
    initialPageParam: null as number | null,
    queryFn: ({ pageParam }) =>
      invoke<ControlEventsPageView>("list_control_events", {
        sinceAt: span?.sinceAt ?? null,
        beforeId: pageParam,
        limit: JOURNAL_PAGE,
      }),
    getNextPageParam: (last) => last.next_before_id ?? undefined,
  });
  const pages = q.data?.pages ?? [];
  return {
    query: q,
    events: pages.flatMap((p) => p.events),
    withheld: pages.reduce((n, p) => n + p.withheld, 0),
    truncated: pages.some((p) => p.truncated),
  };
}

/** What a journal kind says happened. One not listed here is shown as the
 *  journal names it. */
const KIND_WORDS: Record<string, string> = {
  message: "message",
  decision_pending: "card opened",
  decision_resolved: "card settled",
  gate_urgent: "urgent approval",
  halt_declared: "halted",
  halt_cleared: "halt ended",
  session_closed: "session closed",
  health: "runtime health",
  activity: "activity",
  participant_changed: "participants changed",
  doc_changed: "document changed",
  findings_changed: "review findings changed",
  phase_vote: "phase vote",
  user_action: "document for you",
  paused_usage: "usage while paused",
  provider_limit: "provider limit",
  ring_recovered: "stuck turn released",
  watch_wake: "woken by a watch",
  watch_dropped: "watch dropped",
  condition_met: "condition met",
  condition_expired: "condition ran out of time",
  condition_failed: "condition ended without an answer",
  native_turn_end: "task turn ended",
  native_api_answers: "provider answers again",
  native_run_lost: "task run lost",
  native_review_done: "review done",
  journal_restart: "bot-hq started",
  journal_gap: "rows missing here",
};
export const kindWords = (kind: string): string => KIND_WORDS[kind] ?? kind;

/** Rows per kind among `events`, most first (ties by name). */
export function kindCounts(events: ControlEventView[]): [string, number][] {
  const by = new Map<string, number>();
  for (const e of events) by.set(e.kind, (by.get(e.kind) ?? 0) + 1);
  return [...by].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
}

/** The journal's own session id for its markers (`JOURNAL_SESSION`). */
const JOURNAL_SESSION = "*";
const NATIVE_PREFIX = "native:";
const ACCOUNT_PREFIX = "account:";

/**
 * Where a journal row's `session_id` leads. Not every one is a session: the
 * journal's markers stand under `*`, a native task's events under
 * `native:<project>`, and a provider account's under `account:<folder>` — the
 * native ones open the project's planner page, the others nothing.
 */
export function journalTarget(
  id: string,
  titleOf: (id: string) => string | undefined,
): { to: string | null; text: string } {
  if (id === JOURNAL_SESSION) return { to: null, text: "the journal" };
  if (id.startsWith(NATIVE_PREFIX)) {
    const project = id.slice(NATIVE_PREFIX.length);
    return { to: `${HOSTED_BASE}/projects/${encodeURIComponent(project)}`, text: `planner · ${project}` };
  }
  if (id.startsWith(ACCOUNT_PREFIX)) return { to: null, text: `account · ${id.slice(ACCOUNT_PREFIX.length)}` };
  return { to: relaySessionPath(id), text: titleOf(id) ?? id };
}

/** A participant as the journal names it: a Driver that holds the session
 *  stands there as `controller:<session>/<slug>`, said by its session's title. */
export function holderWords(by: string, titleOf: (id: string) => string | undefined): string {
  const held = heldBy(by);
  return held ? `its Driver “${titleOf(held.session) ?? held.session}”` : by;
}

/** A row's text as journaled, but for the line bot-hq puts under an answer
 *  given while a Driver held the session (`answer_detail` in
 *  `storage::session_direction`): that one names the Driver in words. */
export function detailWords(
  e: Pick<ControlEventView, "kind" | "detail">,
  titleOf: (id: string) => string | undefined,
): string {
  const detail = e.detail ?? "";
  if (e.kind !== "decision_resolved") return detail;
  return detail.replace(/\n\(held by (controller:[^\n]*)\)$/, (_, by: string) => `\n(held by ${holderWords(by, titleOf)})`);
}

/**
 * A journal read on the page: counts by kind over the rows read so far, then
 * the rows, newest first, each with all it holds. `titleOf` names a session it
 * knows.
 */
export function JournalView({
  journal,
  titleOf,
  label,
}: {
  journal: ReturnType<typeof useJournal>;
  titleOf: (id: string) => string | undefined;
  label: string;
}) {
  const { query, events, withheld, truncated } = journal;
  if (query.isPending) return <p className="rl-empty">Reading the journal…</p>;
  if (query.isError && !query.data)
    return (
      <p className="rl-alert" role="alert">
        Could not read the journal: {errorMessage(query.error)}
      </p>
    );
  const counts = kindCounts(events);
  const reading = query.isFetching;
  return (
    <div className="rl-journal">
      <section aria-label={`${label}: counts by kind`} className="rl-kinds">
        <h4>
          By kind, over the {events.length} row{events.length === 1 ? "" : "s"} read so far
        </h4>
        {counts.length === 0 ? (
          <p className="rl-empty">No rows.</p>
        ) : (
          <ul>
            {counts.map(([kind, n]) => (
              <li key={kind} title={kind}>
                {kindWords(kind)} <b>{n}</b>
              </li>
            ))}
          </ul>
        )}
        {withheld > 0 && (
          <p className="rl-note">
            {withheld} watch row{withheld === 1 ? "" : "s"} withheld: a condition watch's rows are its controller's.
          </p>
        )}
        <button type="button" className="rl-soft" disabled={reading} onClick={() => void query.refetch()}>
          Read again
        </button>
      </section>
      <ol className="rl-events" aria-label={label}>
        {events.map((e) => (
          <li key={e.id} className="rl-event">
            <When at={e.at} className="rl-evtime" />
            <b className="rl-evkind" title={e.kind}>
              {kindWords(e.kind)}
            </b>
            <Target target={journalTarget(e.session_id, titleOf)} />
            {e.agent && <span className="rl-evagent">{holderWords(e.agent, titleOf)}</span>}
            {e.ref_id && <span className="rl-evref">{e.ref_id}</span>}
            {e.source_slug && (
              <span className="rl-evsrc">
                from {e.source_slug}
                {e.source_session ? ` of ${titleOf(e.source_session) ?? e.source_session}` : ""}
              </span>
            )}
            {e.detail && <pre className="rl-evdetail">{detailWords(e, titleOf)}</pre>}
          </li>
        ))}
      </ol>
      {query.hasNextPage ? (
        <button type="button" className="rl-soft" disabled={reading} onClick={() => void query.fetchNextPage()}>
          {query.isFetchingNextPage ? "Reading…" : "Older rows"}
        </button>
      ) : (
        truncated && <p className="rl-note">The journal keeps a week at most; older rows are gone.</p>
      )}
      {query.isError && (
        <p className="rl-alert" role="alert">
          Could not read the journal further: {errorMessage(query.error)}
        </p>
      )}
    </div>
  );
}

function Target({ target }: { target: { to: string | null; text: string } }) {
  return target.to ? <Link to={target.to}>{target.text}</Link> : <span className="rl-evsrc">{target.text}</span>;
}
