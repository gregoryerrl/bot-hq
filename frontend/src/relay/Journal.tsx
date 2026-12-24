import { useInfiniteQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Link } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import type { ControlEventView, ControlEventsPageView } from "../lib/bindings";
import { formatTimestamp } from "../lib/time";
import { HOSTED_BASE, relaySessionPath } from "./shellSetting";

/** Rows asked for per journal page (the backend's cap is 100). */
export const JOURNAL_PAGE = 50;

/** Where a journal read starts: after a row id, or after the last row
 *  stamped before an instant (`since_at`). */
export type JournalStart = { sinceId: number } | { sinceAt: string };

/**
 * The control-events journal read forward from `start`, a page at a time
 * (`list_control_events`). More rows may follow while the last page SCANNED a
 * whole page — a page can withhold every row it scanned and still have later
 * ones — so `more` rests on the scan, never on the rows shown.
 */
export function useJournal(start: JournalStart | null) {
  const q = useInfiniteQuery({
    queryKey: ["list_control_events", start],
    enabled: start !== null,
    initialPageParam: start as JournalStart,
    queryFn: ({ pageParam }) =>
      invoke<ControlEventsPageView>("list_control_events", {
        sinceId: "sinceId" in pageParam ? pageParam.sinceId : null,
        sinceAt: "sinceAt" in pageParam ? pageParam.sinceAt : null,
        limit: JOURNAL_PAGE,
      }),
    // The journal keeps growing: a page that reached its end still has a
    // next one to ask for later.
    getNextPageParam: (last): JournalStart => ({ sinceId: last.next_since_id }),
  });
  const pages = q.data?.pages ?? [];
  const last = pages[pages.length - 1];
  return {
    query: q,
    pages,
    events: pages.flatMap((p) => p.events),
    withheld: pages.reduce((n, p) => n + p.withheld, 0),
    truncated: pages[0]?.truncated ?? false,
    markers: pages.flatMap((p) => p.markers),
    more: last ? last.scanned >= JOURNAL_PAGE : false,
  };
}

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

/**
 * A journal read on the page: counts by kind over the rows read so far, then
 * every row whole, as stored. `titleOf` names a session it knows.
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
  const { query, events, withheld, truncated, markers, more } = journal;
  if (query.isPending) return <p className="rl-empty">Reading the journal…</p>;
  if (query.isError && !query.data)
    return (
      <p className="rl-alert" role="alert">
        Could not read the journal: {errorMessage(query.error)}
      </p>
    );
  const shown = new Set(events.map((e) => e.id));
  const counts = kindCounts(events);
  return (
    <div className="rl-journal">
      {truncated && (
        <p className="rl-note">Older rows from this point were swept from the journal; it starts at its oldest kept row.</p>
      )}
      {markers
        .filter((m) => !shown.has(m.id))
        .map((m) => (
          <p key={m.id} className="rl-note">
            {m.kind} at {formatTimestamp(m.at)}
            {m.detail ? ` — ${m.detail}` : ""}
          </p>
        ))}
      <section aria-label={`${label}: counts by kind`} className="rl-kinds">
        <h4>
          By kind, over the {events.length} row{events.length === 1 ? "" : "s"} read so far
        </h4>
        {counts.length === 0 ? (
          <p className="rl-empty">No rows.</p>
        ) : (
          <ul>
            {counts.map(([kind, n]) => (
              <li key={kind}>
                {kind} <b>{n}</b>
              </li>
            ))}
          </ul>
        )}
        {withheld > 0 && (
          <p className="rl-note">
            {withheld} watch row{withheld === 1 ? "" : "s"} withheld: a condition watch's rows are its controller's.
          </p>
        )}
      </section>
      <ol className="rl-events" aria-label={label}>
        {events.map((e) => (
          <li key={e.id} className="rl-event">
            <span className="rl-evtime">{formatTimestamp(e.at)}</span>
            <b className="rl-evkind">{e.kind}</b>
            <Target target={journalTarget(e.session_id, titleOf)} />
            {e.agent && <span className="rl-evagent">{e.agent}</span>}
            {e.ref_id && <span className="rl-evref">{e.ref_id}</span>}
            {e.source_slug && (
              <span className="rl-evsrc">
                from {e.source_slug}
                {e.source_session ? ` of ${titleOf(e.source_session) ?? e.source_session}` : ""}
              </span>
            )}
            {e.detail && <pre className="rl-evdetail">{e.detail}</pre>}
          </li>
        ))}
      </ol>
      <button
        type="button"
        className="rl-soft"
        disabled={query.isFetchingNextPage}
        onClick={() => void query.fetchNextPage()}
      >
        {query.isFetchingNextPage ? "Reading…" : more ? "Load more" : "Read newer rows"}
      </button>
      {!more && !query.isFetchingNextPage && <small className="rl-note"> The end of the journal as last read.</small>}
      {query.isFetchNextPageError && (
        <p className="rl-alert" role="alert">
          Could not read the next page: {errorMessage(query.error)}
        </p>
      )}
    </div>
  );
}

function Target({ target }: { target: { to: string | null; text: string } }) {
  return target.to ? <Link to={target.to}>{target.text}</Link> : <span className="rl-evsrc">{target.text}</span>;
}
