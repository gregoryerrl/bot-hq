import { useInfiniteQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { Link } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { ControlEventView, ControlEventsPageView, SessionInfo } from "../lib/bindings";
import { heldBy } from "../lib/heldBy";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { holderWords, journalParts, kindCounts, kindWords, type RowWords } from "./journalWords";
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

type TitleOf = (id: string) => string | undefined;

/**
 * A journal read on the page: counts by kind over the rows read so far, then
 * the rows, newest first, in plain words (`journalWords.ts`). Routine rows
 * that follow each other stand as one line that opens. `titleOf` names an open
 * session; a closed one is named from the closed sessions' own list.
 */
export function JournalView({
  journal,
  titleOf: openTitle,
  label,
}: {
  journal: ReturnType<typeof useJournal>;
  titleOf: TitleOf;
  label: string;
}) {
  const { query, events, withheld, truncated } = journal;
  const closed = useTauriQuery<SessionInfo[]>("list_closed_sessions");
  // The open runs of routine rows, each by one row of it: a newer read or an
  // older page adds rows at a run's ends, and it stays as the user left it.
  const [opened, setOpened] = useState<ReadonlySet<number>>(new Set());
  if (query.isPending) return <p className="rl-empty">Reading the journal…</p>;
  if (query.isError && !query.data)
    return (
      <p className="rl-alert" role="alert">
        Could not read the journal: {errorMessage(query.error)}
      </p>
    );
  const titleOf: TitleOf = (id) => openTitle(id) ?? (closed.data?.find((s) => s.id === id)?.title || undefined);
  const counts = kindCounts(events);
  const reading = query.isFetching;
  return (
    <div className="rl-journal">
      <section aria-label={`${label}: counts by kind`} className="rl-kinds">
        <h4>
          By kind, over the {events.length} row{events.length === 1 ? "" : "s"} read so far
        </h4>
        {counts.length === 0 ? <p className="rl-empty">No rows.</p> : <KindList counts={counts} />}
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
        {journalParts(events, titleOf).map((part) => {
          if ("event" in part) return <Row key={part.event.id} event={part.event} words={part.words} titleOf={titleOf} />;
          const { routine } = part;
          const ids = routine.map((r) => r.event.id);
          const open = ids.some((id) => opened.has(id));
          return (
            <li key={`routine-${ids[0]}`} className="rl-routine">
              <button
                type="button"
                className="rl-foldhead"
                aria-expanded={open}
                onClick={() =>
                  setOpened((was) => {
                    const others = [...was].filter((id) => !ids.includes(id));
                    return new Set(open ? others : [...others, ids[0]!]);
                  })
                }
              >
                <b>
                  {routine.length} routine row{routine.length === 1 ? "" : "s"}
                </b>{" "}
                <span className="rl-anote">
                  {kindCounts(routine.map((r) => r.event))
                    .map(([kind, n]) => `${kindWords(kind)} ${n}`)
                    .join(" · ")}
                </span>
              </button>
              {open && (
                <ol className="rl-events">
                  {routine.map((r) => (
                    <Row key={r.event.id} event={r.event} words={r.words} titleOf={titleOf} />
                  ))}
                </ol>
              )}
            </li>
          );
        })}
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

function KindList({ counts }: { counts: [string, number][] }) {
  return (
    <ul>
      {counts.map(([kind, n]) => (
        <li key={kind} title={kind}>
          {kindWords(kind)} <b>{n}</b>
        </li>
      ))}
    </ul>
  );
}

/** The kinds whose participant did what the row says; on a settled card it is
 *  the one who asked, and on any other kind the one it happened to. */
const DOES = new Set(["message", "decision_pending", "gate_urgent", "halt_declared", "phase_vote", "user_action", "for_driver"]);
const whoLead = (kind: string) => (DOES.has(kind) ? "by " : kind === "decision_resolved" ? "asked by " : "");

/** One row: when, what, where, who, and the row's own text. The raw kind and
 *  reference stand on the hover title. */
function Row({ event: e, words, titleOf }: { event: ControlEventView; words: RowWords; titleOf: TitleOf }) {
  const target = journalTarget(e.session_id, titleOf);
  return (
    <li className="rl-event">
      <When at={e.at} className="rl-evtime" />
      <b className="rl-evkind" title={e.ref_id ? `${e.kind} · ${e.ref_id}` : e.kind}>
        {words.what}
      </b>
      {target.to ? (
        <Link to={target.to} title={target.text}>
          {target.text}
        </Link>
      ) : (
        <span className="rl-evsrc">{target.text}</span>
      )}
      {e.source_session ? (
        <span className="rl-evagent" title={titleOf(e.source_session)}>
          {/* A limit's row stands under its account and names the Driver it stopped. */}
          {e.kind === "provider_limit" ? "" : "by "}the Driver “{titleOf(e.source_session) ?? e.source_session}”
        </span>
      ) : (
        e.agent && (
          <span className="rl-evagent">
            {whoLead(e.kind)}
            <Who sessionId={e.session_id} slug={e.agent} titleOf={titleOf} />
          </span>
        )
      )}
      {words.text && <pre className="rl-evdetail">{words.text}</pre>}
    </li>
  );
}

/** Who a row names: the user, the Driver that holds the session, or a
 *  participant by role and model, as everywhere else. */
function Who({ sessionId, slug, titleOf }: { sessionId: string; slug: string; titleOf: TitleOf }) {
  const { labels } = useParticipantLabels(slug === "user" || heldBy(slug) ? "" : sessionId);
  if (slug === "user") return <>you</>;
  return <>{heldBy(slug) ? holderWords(slug, titleOf) : authorLabel(slug, labels)}</>;
}
