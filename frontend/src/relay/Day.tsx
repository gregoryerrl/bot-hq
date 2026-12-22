import { useInfiniteQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { ActionItemsPageView, LastUserActivityView, SessionInfo } from "../lib/bindings";
import { formatTimestamp } from "../lib/time";
import { KIND_LABEL, cardKind, gateQuestion } from "./cards";
import { JournalView, useJournal, type JournalStart } from "./Journal";
import { HOSTED_BASE, RELAY_BASE } from "./shellSetting";
import { useControllers, useNeeds } from "./useRelayData";

/** The spans Day offers beside "since your last words", in hours. */
export const DAY_SPANS = [1, 4, 12, 24] as const;
type Span = "words" | (typeof DAY_SPANS)[number];

const sessionPath = (id: string) => `${HOSTED_BASE}/sessions/${encodeURIComponent(id)}`;

/**
 * Where Day's journal starts. "Since your last words" is the instant of the
 * user's last recorded words (`get_last_user_activity`); with none on record
 * the journal is read from its start. A fixed span is `hours` back from the
 * moment it was picked, held there so the page does not drift.
 */
export function dayStart(span: Span, last: LastUserActivityView | null, pickedAt: number): JournalStart {
  if (span === "words") return last ? { sinceAt: last.at } : { sinceId: 0 };
  return { sinceAt: new Date(pickedAt - span * 3_600_000).toISOString() };
}

/**
 * Day — "While you were away": the journal since the user last spoke (or a
 * span the user picks), the FOR YOU documents, and each Driver's open cards
 * with the way to its Log.
 */
export function Day() {
  const [span, setSpan] = useState<{ span: Span; at: number }>({ span: "words", at: Date.now() });
  const lastRead = useTauriQuery<LastUserActivityView | null>("get_last_user_activity");
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const titleOf = (id: string) => sessionRead.data?.find((s) => s.id === id)?.title || undefined;
  const ready = span.span !== "words" || lastRead.isSuccess;
  const start = ready ? dayStart(span.span, lastRead.data ?? null, span.at) : null;
  const journal = useJournal(start);

  const shown =
    span.span === "words"
      ? lastRead.data
        ? `Since your last words, ${formatTimestamp(lastRead.data.at)}${
            titleOf(lastRead.data.session_id) ? ` in ${titleOf(lastRead.data.session_id)}` : ""
          }`
        : lastRead.isSuccess
          ? "No words of yours on record: the journal from its start"
          : null
      : `The last ${span.span} hour${span.span === 1 ? "" : "s"}, since ${formatTimestamp(
          new Date(span.at - span.span * 3_600_000).toISOString(),
        )}`;

  return (
    <div className="rl-agents rl-day">
      <h2>While you were away</h2>
      <div className="rl-span" role="group" aria-label="Span">
        <button type="button" aria-pressed={span.span === "words"} onClick={() => setSpan({ span: "words", at: Date.now() })}>
          Since your last words
        </button>
        {DAY_SPANS.map((h) => (
          <button key={h} type="button" aria-pressed={span.span === h} onClick={() => setSpan({ span: h, at: Date.now() })}>
            {h} h
          </button>
        ))}
      </div>
      {span.span === "words" && lastRead.isError && (
        <p className="rl-alert" role="alert">
          Could not read when you last spoke ({errorMessage(lastRead.error)}); pick a span instead.
        </p>
      )}
      {shown && <p className="rl-shown">Shown: {shown}.</p>}
      <section aria-labelledby="rl-day-journal">
        <h3 id="rl-day-journal">The journal</h3>
        {start && <JournalView journal={journal} titleOf={titleOf} label="Journal rows" />}
      </section>
      <section aria-labelledby="rl-day-foryou">
        <h3 id="rl-day-foryou">For you</h3>
        <ForYou />
      </section>
      <section aria-labelledby="rl-day-drivers">
        <h3 id="rl-day-drivers">Drivers</h3>
        <Drivers titleOf={titleOf} />
      </section>
    </div>
  );
}

/** The FOR YOU documents of the open sessions, newest first, a page at a time. */
function ForYou() {
  const q = useInfiniteQuery({
    queryKey: ["list_action_items"],
    initialPageParam: null as number | null,
    queryFn: ({ pageParam }) => invoke<ActionItemsPageView>("list_action_items", { beforeId: pageParam }),
    getNextPageParam: (last) => last.next_before_id ?? undefined,
  });
  if (q.isPending) return <p className="rl-empty">Reading the documents…</p>;
  if (q.isError && !q.data)
    return (
      <p className="rl-alert" role="alert">
        Could not read the FOR YOU documents: {errorMessage(q.error)}
      </p>
    );
  const items = q.data.pages.flatMap((p) => p.items);
  return (
    <>
      {items.length === 0 && <p className="rl-empty">No FOR YOU documents in the open sessions.</p>}
      <ul className="rl-foryou">
        {items.map((d) => (
          <li key={d.id}>
            <Link to={sessionPath(d.session_id)} className="rl-arow" data-rl-item>
              <span className="rl-atitle">{d.slug}</span>
              {d.done && <span className="rl-achip">Done</span>}
              <span className="rl-anote">
                {d.title} · {formatTimestamp(d.updated_at)}
              </span>
              {d.first_line && <span className="rl-anote">{d.first_line}</span>}
            </Link>
          </li>
        ))}
      </ul>
      {q.hasNextPage && (
        <button type="button" className="rl-soft" disabled={q.isFetchingNextPage} onClick={() => void q.fetchNextPage()}>
          {q.isFetchingNextPage ? "Reading…" : "Older documents"}
        </button>
      )}
      {q.isFetchNextPageError && (
        <p className="rl-alert" role="alert">
          Could not read the next page: {errorMessage(q.error)}
        </p>
      )}
    </>
  );
}

/** Each open Driver: the cards parked in its own session, each opening in
 *  the Queue, and the way to its Log on the radio. */
function Drivers({ titleOf }: { titleOf: (id: string) => string | undefined }) {
  const navigate = useNavigate();
  const { controllers, read } = useControllers();
  const needs = useNeeds();
  const failed = [read.isError && "the Driver sessions", ...needs.reads.filter(([, q]) => q.isError).map(([n]) => n)].filter(
    Boolean,
  );
  if (failed.length)
    return (
      <p className="rl-alert" role="alert">
        Could not read {failed.join(", ")}; the Drivers' cards are not shown.
      </p>
    );
  if (read.isPending || needs.reads.some(([, q]) => q.isPending)) return <p className="rl-empty">Reading the Drivers…</p>;
  if (controllers.length === 0) return <p className="rl-empty">No Driver session open.</p>;
  return (
    <ul className="rl-drivers">
      {controllers.map((c) => {
        const cards = needs.pending.filter((p) => p.session_id === c.session_id);
        const title = titleOf(c.session_id) ?? c.session_id;
        return (
          <li key={c.session_id} aria-label={`Driver ${title}`}>
            <b>{title}</b>{" "}
            <Link to={`${RELAY_BASE}?radio=${encodeURIComponent(c.session_id)}&pane=log`}>Open its Log</Link>
            {cards.length === 0 ? (
              <p className="rl-empty">No open cards in its session.</p>
            ) : (
              cards.map((card) => (
                <button
                  key={card.choice_id}
                  type="button"
                  className="rl-rcard"
                  onClick={() => navigate(`${RELAY_BASE}/queue?card=${encodeURIComponent(card.choice_id)}`)}
                >
                  <small>{KIND_LABEL[cardKind(card)]}</small>
                  {gateQuestion(card).split("\n")[0]}
                </button>
              ))
            )}
          </li>
        );
      })}
    </ul>
  );
}
