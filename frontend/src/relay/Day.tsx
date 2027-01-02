import { useEffect, useState } from "react";
import { TakenOff, useSettlements } from "../components/TakenOff";
import { Link, useNavigate } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { LastUserActivityView, SessionInfo } from "../lib/bindings";
import { formatShort } from "../lib/time";
import { CardRow } from "./CardRow";
import { cardRow, type Card } from "./cards";
import { DocRows } from "./ForYouDocs";
import { JournalView, useJournal, type JournalSpan } from "./Journal";
import { UNASSIGNED_LABEL } from "./places";
import { ReadTrouble } from "./ProjectView";
import { DAY_PATH, projectPath, relayCardPath } from "./shellSetting";
import { useDocPages, useOpenDocs } from "./useRelayData";
import { isWhole, useWorkspace, type Workspace } from "./workspace";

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
 * Day — "While you were away": each project's open cards with the way to its
 * Log, the FOR YOU documents, and after them the journal, collapsed. A card
 * holds a session up and a document does not: the cards come first.
 */
export function Day() {
  const [journalOpen, setJournalOpen] = useState(false);
  const { count } = useOpenDocs();
  // Those on the pages read so far: the first page is not all of them.
  const listed = useDocPages(false).data?.pages.reduce((n, p) => n + p.items.length, 0) ?? 0;
  const open = count === undefined ? "" : ` · ${count} open${listed < count ? `, the newest ${listed} shown` : ""}`;
  const sessionRead = useTauriQuery<SessionInfo[]>("list_sessions");
  const titleOf = (id: string) => sessionRead.data?.find((s) => s.id === id)?.title || undefined;
  const w = useWorkspace();
  // What the projects' part draws, by which it grows, shrinks or wraps anew and moves the documents.
  const words = (cards: Card[]) =>
    cards.map((c) => [c.choice_id, cardRow(c).what, cardRow(c).line, !!c.user_only_reason, titleOf(c.session_id)].join());
  const above = [
    w.missing.join(),
    w.stood,
    w.reading,
    ...w.list.flatMap((p) => [p.label, p.worked, ...words(p.at.yours.cards)]),
    ...words(w.rest?.yours.cards ?? []),
  ].join(" ");
  return (
    <div className="rl-agents rl-day">
      <h2>While you were away</h2>
      <section aria-labelledby="rl-day-projects" data-rl-list>
        <h3 id="rl-day-projects">Projects</h3>
        <p className="rl-note">Those whose Driver has worked, and those with an open card. Every project is on the Desk.</p>
        <Projects w={w} titleOf={titleOf} />
      </section>
      <section aria-labelledby="rl-day-foryou">
        <h3 id="rl-day-foryou">For you{open}</h3>
        <p className="rl-note">Documents of the open sessions. A closed session keeps its own on its page.</p>
        <ForYou above={above} titleOf={titleOf} />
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

/** The FOR YOU documents: the open ones, and the done ones behind their count.
 *  `above`: what is drawn over them. */
function ForYou({ above, titleOf }: { above: string; titleOf: (id: string) => string | undefined }) {
  const [layout, setLayout] = useState("");
  const settled = useSettlements();
  const [showDone, setShowDone] = useState(false);
  const [doneCount, setDoneCount] = useState(0);
  const open = useDocPages(false);
  const openRows = open.data?.pages.flatMap((p) => p.items.map((d) => d.id)) ?? [];
  return (
    <>
      <TakenOff rows={settled} above={above} titleOf={titleOf} onLayout={setLayout} />
      <ForYouList done={false} above={above + layout} onCount={setDoneCount} />
      {doneCount > 0 && (
        <button type="button" className="rl-soft" aria-expanded={showDone} onClick={() => setShowDone((s) => !s)}>
          Done · {doneCount}
        </button>
      )}
      {showDone && doneCount > 0 && (
        <ForYouList done above={[above, layout, ...openRows, open.hasNextPage, open.isFetchNextPageError].join(" ")} />
      )}
    </>
  );
}

/** The open or the done FOR YOU documents of the open sessions, last written
 *  first, a page at a time — two reads, so a page of done ones cannot hide an
 *  open one. */
function ForYouList({ done, above, onCount }: { done: boolean; above: string; onCount?: (n: number) => void }) {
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
      <DocRows items={items} done={done} above={above} />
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

/** Each project with its open cards, its Driver's own and those of its
 *  sessions, each opening in its Queue, and the way to its Driver's Log. One
 *  whose Driver never took a turn has neither, and is on the Desk. */
function Projects({ w, titleOf }: { w: Workspace; titleOf: (id: string) => string | undefined }) {
  const list = w.list.filter((p) => p.worked || p.at.yours.cards.length > 0);
  const cards = w.rest?.yours.cards ?? [];
  return (
    <>
      <ReadTrouble w={w} />
      {/* A session that opens starts a read of its own: the list stands meanwhile. */}
      {!w.stood && w.missing.length === 0 && <p className="rl-empty">Reading the projects…</p>}
      {w.stood && list.length === 0 && cards.length === 0 && <p className="rl-empty">No Driver of a project has worked yet.</p>}
      <ul className="rl-drivers">
        {w.stood && list.map((p) => (
          <li key={p.project} aria-label={`Project ${p.label}`}>
            <b>{p.label}</b> <Link to={projectPath(p.project, "log")}>Open its Log</Link>
            {p.at.yours.cards.length === 0 && (
              <p className="rl-empty">{isWhole(w) ? "No open cards in this project." : w.missing.length > 0 ? "No open card that could be read." : "Reading its cards…"}</p>
            )}
            <CardRows cards={p.at.yours.cards} own={p.driverId} titleOf={titleOf} />
          </li>
        ))}
        {w.stood && cards.length > 0 && (
          <li aria-label={UNASSIGNED_LABEL}>
            <b>{UNASSIGNED_LABEL}</b>
            <CardRows cards={cards} titleOf={titleOf} />
          </li>
        )}
      </ul>
    </>
  );
}

/** Cards as rows, each opening in its project's Queue; one of another session than `own` names it. */
function CardRows({
  cards,
  own,
  titleOf,
}: {
  cards: Card[];
  own?: string | null;
  titleOf: (id: string) => string | undefined;
}) {
  const navigate = useNavigate();
  return cards.map((card) => (
    <CardRow
      key={card.choice_id}
      card={card}
      of={card.session_id === own ? undefined : (titleOf(card.session_id) ?? card.session_id)}
      onClick={() => navigate(relayCardPath(card.choice_id, DAY_PATH))}
    />
  ));
}
