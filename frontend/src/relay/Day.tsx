import { useEffect, useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { LastUserActivityView, SessionInfo } from "../lib/bindings";
import { formatShort } from "../lib/time";
import { cardRow, type Card } from "./cards";
import { DocRows } from "./ForYouDocs";
import { JournalView, useJournal, type JournalSpan } from "./Journal";
import { RELAY_BASE } from "./shellSetting";
import { useDesk, useDocPages, useOpenDocs } from "./useRelayData";
import { useStations } from "./useStations";

/** The spans Day offers beside "since your last words", in hours. */
export const DAY_SPANS = [1, 4, 12, 24] as const;
type Span = "words" | (typeof DAY_SPANS)[number];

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
  const docs = useOpenDocs();
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const titleOf = (id: string) => sessionRead.data?.find((s) => s.id === id)?.title || undefined;
  return (
    <div className="rl-agents rl-day">
      <h2>While you were away</h2>
      <section aria-labelledby="rl-day-foryou">
        <h3 id="rl-day-foryou">For you{docs.count !== undefined && ` · ${docs.count} open`}</h3>
        <p className="rl-note">Documents of the open sessions. A closed session keeps its own on its page.</p>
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
        ? `Since your last words, ${formatShort(lastRead.data.at)}${
            titleOf(lastRead.data.session_id) ? ` in ${titleOf(lastRead.data.session_id)}` : ""
          }`
        : lastRead.isSuccess
          ? "No words of yours on record: the whole journal"
          : null
      : `The last ${span.span} hour${span.span === 1 ? "" : "s"}, since ${formatShort(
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

/** The open or the done FOR YOU documents of the open sessions, last written
 *  first, a page at a time — two reads, so a page of done ones cannot hide an
 *  open one. */
function ForYouList({ done, onCount }: { done: boolean; onCount?: (n: number) => void }) {
  const q = useDocPages(done);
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
      <DocRows items={items} done={done} />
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

/** Each open Driver, with the cards its station counts (its own and those of
 *  the sessions it directs), each opening in the Queue, and the way to its Log
 *  on the radio. Then those that stand under none. */
function Drivers({ titleOf }: { titleOf: (id: string) => string | undefined }) {
  const { state, stood, list, rest } = useStations(useDesk());
  if (state.state === "failed")
    return (
      <p className="rl-alert" role="alert">
        Could not read {state.what.join(", ")}; the Drivers' cards are not shown.
      </p>
    );
  // A session that opens starts a read of its own: the list stands meanwhile.
  if (!stood) return <p className="rl-empty">Reading the Drivers…</p>;
  return (
    <>
      {list.length === 0 && <p className="rl-empty">No Driver session open.</p>}
      <ul className="rl-drivers">
        {list.map((s) => (
          <li key={s.sessionId} aria-label={`Driver ${s.title}`}>
            <b>{s.title}</b>{" "}
            <Link to={`${RELAY_BASE}?radio=${encodeURIComponent(s.sessionId)}&pane=log`}>Open its Log</Link>
            {s.yours.cards.length === 0 && (
              <p className="rl-empty">No open cards in its session or in those it directs.</p>
            )}
            <DriverCards cards={s.yours.cards} own={s.sessionId} titleOf={titleOf} />
          </li>
        ))}
        {rest && rest.yours.cards.length > 0 && (
          <li aria-label="No Driver">
            <b>No Driver</b>
            <DriverCards cards={rest.yours.cards} titleOf={titleOf} />
          </li>
        )}
      </ul>
    </>
  );
}

/** Cards as rows into the Queue; one of another session than `own` names it. */
function DriverCards({
  cards,
  own,
  titleOf,
}: {
  cards: Card[];
  own?: string;
  titleOf: (id: string) => string | undefined;
}) {
  const navigate = useNavigate();
  return cards.map((card) => {
    const { what, line } = cardRow(card);
    return (
      <button
        key={card.choice_id}
        type="button"
        className="rl-rcard rl-opens"
        onClick={() => navigate(`${RELAY_BASE}/queue?card=${encodeURIComponent(card.choice_id)}`)}
      >
        <small>
          {what}
          {card.session_id !== own && ` · ${titleOf(card.session_id) ?? card.session_id}`}
        </small>
        {line}
      </button>
    );
  });
}
