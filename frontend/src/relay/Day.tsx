import { useInfiniteQuery, useMutation, useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { ActionItemView, ActionItemsPageView, LastUserActivityView, SessionInfo } from "../lib/bindings";
import { formatTimestamp } from "../lib/time";
import { KIND_LABEL, cardKind, gateQuestion } from "./cards";
import { JournalView, useJournal, type JournalSpan } from "./Journal";
import { RELAY_BASE, relaySessionPath } from "./shellSetting";
import { useControllers, useNeeds } from "./useRelayData";

/** The spans Day offers beside "since your last words", in hours. */
export const DAY_SPANS = [1, 4, 12, 24] as const;
type Span = "words" | (typeof DAY_SPANS)[number];

const sessionPath = relaySessionPath;

/**
 * How far back Day's journal goes. "Since your last words" is the instant of
 * the user's last recorded words (`get_last_user_activity`); with none on
 * record, all of the journal. A fixed span is `hours` back from the moment it
 * was picked, held there so the page does not drift.
 */
export function dayStart(span: Span, last: LastUserActivityView | null, pickedAt: number): JournalSpan {
  if (span === "words") return { sinceAt: last?.at ?? null };
  return { sinceAt: new Date(pickedAt - span * 3_600_000).toISOString() };
}

/**
 * Day — "While you were away": the FOR YOU documents, each Driver's open cards
 * with the way to its Log, and after them the journal, collapsed.
 */
export function Day() {
  const [journalOpen, setJournalOpen] = useState(false);
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const titleOf = (id: string) => sessionRead.data?.find((s) => s.id === id)?.title || undefined;
  return (
    <div className="rl-agents rl-day">
      <h2>While you were away</h2>
      <section aria-labelledby="rl-day-foryou">
        <h3 id="rl-day-foryou">For you</h3>
        <ForYou />
      </section>
      <section aria-labelledby="rl-day-drivers">
        <h3 id="rl-day-drivers">Drivers</h3>
        <Drivers titleOf={titleOf} />
      </section>
      <section aria-labelledby="rl-day-journal">
        <h3 id="rl-day-journal">The journal</h3>
        <button type="button" className="rl-soft" aria-expanded={journalOpen} onClick={() => setJournalOpen((o) => !o)}>
          {journalOpen ? "Hide what happened" : "Show what happened, row by row"}
        </button>
        {journalOpen && <DayJournal titleOf={titleOf} />}
      </section>
    </div>
  );
}

/** The journal since the user last spoke, or over a span the user picks. */
function DayJournal({ titleOf }: { titleOf: (id: string) => string | undefined }) {
  const [span, setSpan] = useState<{ span: Span; at: number }>({ span: "words", at: Date.now() });
  const lastRead = useTauriQuery<LastUserActivityView | null>("get_last_user_activity");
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
          ? "No words of yours on record: the whole journal"
          : null
      : `The last ${span.span} hour${span.span === 1 ? "" : "s"}, since ${formatTimestamp(
          new Date(span.at - span.span * 3_600_000).toISOString(),
        )}`;

  return (
    <>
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
      {start && <JournalView journal={journal} titleOf={titleOf} label="Journal rows" />}
    </>
  );
}

/** The FOR YOU documents: the open ones, and the done ones behind their count. */
function ForYou() {
  const [showDone, setShowDone] = useState(false);
  const [doneCount, setDoneCount] = useState(0);
  return (
    <>
      <ForYouList done={false} onCount={setDoneCount} />
      {doneCount > 0 && (
        <button type="button" className="rl-soft" aria-expanded={showDone} onClick={() => setShowDone((s) => !s)}>
          Done · {doneCount}
        </button>
      )}
      {showDone && doneCount > 0 && <ForYouList done />}
    </>
  );
}

/** The open or the done FOR YOU documents of the open sessions, newest first,
 *  a page at a time — two reads, so a page of done ones cannot hide an open
 *  one. Done is the user's own mark, and nothing but this page sets it. */
function ForYouList({ done, onCount }: { done: boolean; onCount?: (n: number) => void }) {
  const client = useQueryClient();
  const q = useInfiniteQuery({
    queryKey: ["list_action_items", { done }],
    initialPageParam: null as number | null,
    queryFn: ({ pageParam }) => invoke<ActionItemsPageView>("list_action_items", { beforeId: pageParam, done }),
    getNextPageParam: (last) => last.next_before_id ?? undefined,
  });
  const mark = useMutation({
    mutationFn: (d: ActionItemView) => invoke("set_action_item_done", { id: d.id, done: !done }),
    onSettled: () => client.invalidateQueries({ queryKey: ["list_action_items"] }),
  });
  const count = q.data?.pages[0]?.done_count;
  useEffect(() => {
    if (count !== undefined) onCount?.(count);
  }, [count, onCount]);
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
      {!done && items.length === 0 && !q.hasNextPage && <p className="rl-empty">No open FOR YOU documents.</p>}
      {mark.isError && (
        <p className="rl-alert" role="alert">
          Could not mark {mark.variables.slug}: {errorMessage(mark.error)}
        </p>
      )}
      <ul className="rl-foryou">
        {items.map((d) => (
          <li key={d.id}>
            <Link to={sessionPath(d.session_id)} className="rl-arow" data-rl-item>
              <span className="rl-atitle">{d.slug}</span>
              <span className="rl-anote">
                {d.title} · {formatTimestamp(d.updated_at)}
              </span>
              {d.first_line && <span className="rl-anote">{d.first_line}</span>}
            </Link>
            <button
              type="button"
              className="rl-soft"
              aria-label={`${done ? "Not done" : "Done"}: ${d.slug}`}
              disabled={mark.isPending}
              onClick={() => mark.mutate(d)}
            >
              {done ? "Not done" : "Done"}
            </button>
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
