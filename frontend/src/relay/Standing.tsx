import { Fragment, useRef, useState, type ReactNode } from "react";
import { Link, useNavigate } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionPause } from "../lib/bindings";
import { cn } from "../lib/cn";
import { haltAuthor } from "../lib/heldBy";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { pausedByLine } from "../lib/pause";
import { docsCount, docsWords, waitingWords } from "../lib/standing";
import { formatShort } from "../lib/time";
import { CardRow } from "./CardRow";
import { useRowStays } from "./inView";
import { MessageBox } from "./MessageBox";
import { MOVE_LABEL, newestHaltFirst, refLabel, rowWords, sessionNumbers, type Member, type Move } from "./model";
import { once } from "./once";
import { waitingAt, wakesLater, type Station, type Undriven } from "./stations";
import { relaySessionPath } from "./shellSetting";
import { memberPath } from "./Tile";
import { STATION_DOCS_MAX, type Desk, type StationDocsRead } from "./useRelayData";
import { useStagedCards } from "./useStaged";
import { RowReason, When } from "./When";
import { WorkerDetail, type SessionMember } from "./WorkerDetail";
import type { Workspace } from "./workspace";

export const MOVES: Move[] = ["yours", "watching", "parked"];

const capitalized = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

export const projectName = (p: string | null | undefined) =>
  typeof p === "string" ? p : p === null ? "No project" : "Reading its project…";

/** The parts of a place's "Yours", and in words. Without an answer about the
 *  documents its number may be short of some, which they say. */
export const yoursAt = (place: Station | Undriven, docs: StationDocsRead) =>
  waitingAt(place.yours, docsCount(docs.items && place.yours.docs.length, docs.failed && !docs.items));
export const yoursWords = (place: Station | Undriven, docs: StationDocsRead) => waitingWords(yoursAt(place, docs), true);

/** The tuned Driver's record: its Pause and its halt, as stored. */
export function DriverRecord({ station, now }: { station: Station; now: number }) {
  const { labels } = useParticipantLabels(station.sessionId);
  const paused = station.state === "paused";
  const pause = useTauriQuery<SessionPause | null>(
    "get_session_pause",
    { sessionId: station.sessionId },
    { enabled: paused },
  );
  const h = station.halt;
  return (
    <>
      {paused && (
        <section className="rl-record">
          <h3>Paused{pause.data ? ` ${pausedByLine(pause.data, formatShort)}` : ""}</h3>
          <p>Nothing of it runs until it is resumed or sent a message.</p>
        </section>
      )}
      {h && (
        // The halt's own colour only when it needs the user.
        <section className={cn("rl-record", station.yours.ownHalt && "rl-owed")}>
          <h3>{station.haltWords && capitalized(station.haltWords)}</h3>
          <small>
            Declared by {haltAuthor(h.declared_by, (by) => authorLabel(by, labels)) || "a participant"} at <When at={h.declared_at} />
            {h.wake_at && !wakesLater(h, now) && (
              <>
                {" "}
                · its wake time <When at={h.wake_at} /> has passed
              </>
            )}
          </small>
          {station.resumesItself && <p>Message to resume sooner.</p>}
          {station.resumesItself && h.at_rest ? (
            <details>
              <summary>Original record</summary>
              <p>{h.reason}</p>
            </details>
          ) : <p>{h.reason}</p>}
        </section>
      )}
    </>
  );
}

/** What the counts stand for: what waits on the user by its parts, the cards
 *  first and the documents as one row that leads to Docs, then the items by
 *  move. One of another project than its Driver's says which. The Driver's
 *  `record` is as long as its halt's words: it stands on top, and under what
 *  waits on the user while a card does, so that no halt hides a card. */
export function Moves({
  chatBeside,
  owns,
  place,
  station,
  desk,
  now,
  onCard,
  docs,
  onDocs,
  onChat,
  record,
}: {
  place: Station | Undriven;
  station: Station | null;
  desk: Desk;
  now: number;
  onCard: (choiceId: string) => void;
  docs: StationDocsRead;
  onDocs: () => void;
  onChat: () => void;
  record: ReactNode;
  chatBeside: boolean;
  /** Whether a session is this project's now: the place can be as it last stood. */
  owns: (sessionId: string) => boolean;
}) {
  const navigate = useNavigate();
  const { marked } = useStagedCards(place.yours.cards);
  // A session opens in place, one at a time, wherever its row stands: it stays
  // open when its move changes. One the user answers (`answering`) keeps its
  // row, with what is typed to it, also when it is no longer their move.
  const [open, setOpen] = useState<{ id: string; answering: boolean } | null>(null);
  const [replied, setReplied] = useState<string | null>(null);
  const [doc, setDoc] = useState<{ session: string; slug: string } | null>(null);
  const list = useRef<HTMLDivElement>(null);
  useRowStays(list, open?.id ?? null);
  const toggle = (id: string, isOpen: boolean) =>
    once(() => {
      setReplied(null);
      setDoc(null);
      setOpen(isOpen ? null : { id, answering: false });
    });
  const halted = place.items
    .flatMap((i) => i.members)
    .filter((who) => who.kind === "session")
    .filter((who) => owns(who.id))
    .filter((who) => (open?.answering && who.id === open.id) || place.yours.members.includes(who))
    .sort(newestHaltFirst);
  // What else belongs to an item on the user's move and has no other row; and
  // the session being read, when it has put up a card.
  const beside = place.items
    .filter((i) => i.move === "yours")
    .flatMap((item) => item.members.map((who) => ({ who, item })))
    .filter(({ who }) =>
      who.kind === "task" ? who.move !== "yours" : owns(who.id) && !halted.includes(who) && (who.move !== "yours" || who.id === open?.id),
    );
  const rowsOf = (m: Move) => (m === "yours" ? [] : place.items.filter((i) => i.move === m));
  const elsewhere = (project: string | null | undefined) =>
    project !== place.project && <small>{projectName(project)}</small>;
  const detail = (who: SessionMember, box?: ReactNode) => (
    <WorkerDetail
      who={who}
      desk={desk}
      now={now}
      openDoc={doc?.session === who.id ? doc.slug : null}
      onDoc={(slug) => setDoc(slug === null ? null : { session: who.id, slug })}
      box={box}
    />
  );
  const sessionRow = (who: SessionMember, over: ReactNode, box?: ReactNode) => {
    const isOpen = who.id === open?.id;
    return (
      <Fragment key={who.id}>
        <button type="button" className="rl-rcard rl-opens" aria-expanded={isOpen} onClick={toggle(who.id, isOpen)}>
          {over}
          {who.title}
          {!isOpen && <span className="rl-clamp4">{rowWords(who, now)}</span>}
        </button>
        {isOpen && detail(who, box)}
      </Fragment>
    );
  };
  // A task is read on its own page.
  const taskRow = (who: Member, line: ReactNode, over: ReactNode = elsewhere(who.project)) => (
    <button key={memberPath(who)} type="button" className="rl-rcard rl-opens" onClick={() => navigate(memberPath(who))}>
      {over}
      {who.title}
      {line}
    </button>
  );
  // Without a named project only what its Driver instructed stands under the
  // station; its own cards and halt always do.
  const moves = typeof place.project === "string" || place.items.length > 0 ? MOVES : MOVES.slice(0, 1);
  const own = place.yours.docs;
  const unread = docs.failed && !docs.items;
  const cardsFirst = place.yours.cards.length > 0;
  // Of one kind, what waits is said by its number and its rows; a line for it
  // said "2 documents for you" twice.
  const { cards, halted: halts, asking, docs: papers } = yoursAt(place, docs);
  const oneKind = typeof papers === "number" && [cards, halts, asking, papers].filter((n) => n > 0).length === 1;
  return (
    <div ref={list}>
      {!cardsFirst && record}
      {moves.map((m) => [
        <section key={m} aria-label={MOVE_LABEL[m]}>
          <h3 className="rl-sect">
            {MOVE_LABEL[m]} · {place.counts[m]}
          </h3>
          {m === "yours" ? (
            !oneKind && (
              <p className={unread ? "rl-alert" : "rl-note"} role={unread ? "alert" : undefined}>
                {yoursWords(place, docs)}
              </p>
            )
          ) : (
            place.counts[m] === 0 && <p className="rl-empty">Nothing here.</p>
          )}
          {m === "yours" &&
            place.yours.cards.filter((c) => owns(c.session_id)).map((c) => (
              <CardRow key={c.choice_id} card={c} staged={marked.has(c)} age
                of={desk.sessions.find((s) => s.id === c.session_id)?.title ?? c.session_id}
                onClick={() => onCard(c.choice_id)} />
            ))}
          {m === "yours" && station?.yours.ownHalt && (
            // Its reason stands whole in the record; the chat is where it is answered.
            <button type="button" className="rl-rcard rl-opens" onClick={onChat}>
              {station.title}
              <span>{station.haltWords}</span>
            </button>
          )}
          {m === "yours" && replied && (
            <p className="rl-note" role="status">
              Sent to “{replied}”.
            </p>
          )}
          {m === "yours" &&
            halted.map((who) =>
              sessionRow(
                who,
                elsewhere(who.project),
                chatBeside ? (
                  <p>Open the session to reply. The message box beside it goes to the Driver.</p>
                ) : <HaltedBox
                  who={who}
                  halted={desk.halts.some((h) => h.session_id === who.id)}
                  directed={!!station && !!desk.driverOf[who.id]}
                  onAnswering={() => setOpen((was) => (was?.answering ? was : { id: who.id, answering: true }))}
                  onSent={() => {
                    setOpen(null);
                    setReplied(who.title);
                  }}
                />,
              ),
            )}
          {m === "yours" &&
            place.yours.members
              .filter((who) => who.kind === "task")
              .map((who) =>
                taskRow(
                  who,
                  who.asks ? (
                    // Whole here; it is answered on the task's page.
                    who.asks.map((a, i) => (
                      <span key={i}>
                        asks: {a.question}
                        {a.options.length > 0 && <small>{a.options.join(" · ")}</small>}
                      </span>
                    ))
                  ) : (
                    <span>{who.reason}</span>
                  ),
                ),
              )}
          {m === "yours" &&
            beside.map(({ who, item }) => {
              const why = (
                <small>
                  {who.move === "yours"
                    ? "Its card stands above"
                    : `Not your move, on the same work item${item.ref ? ` (${refLabel(item.ref)})` : ""}`}
                </small>
              );
              return who.kind === "session" ? sessionRow(who, why) : taskRow(who, <span className="rl-clamp2">{who.reason}</span>, why);
            })}
          {m === "yours" && own.length > 0 && (
            // One row for them all: each stands in Docs, and listed here they
            // pushed what is watched and parked out of view.
            <button type="button" className="rl-rcard rl-opens" onClick={once(onDocs)}>
              {docsWords(own.length)}
              <span>
                Listed in Documents; the newest is {own[0].slug}.
                {docs.cut && ` Only the ${STATION_DOCS_MAX} written last are looked through; Day lists every one.`}
              </span>
            </button>
          )}
          {rowsOf(m).map((i) => {
            const sessions = i.members.filter((who) => who.kind === "session");
            const numbers = sessionNumbers(i.members);
            const line = <RowReason row={i} />;
            const isOpen = !open?.answering && sessions.some((who) => who.id === open?.id);
            // The one the row tells of, or beside a task the session to open.
            const lead = i.lead.kind === "session" ? i.lead : (sessions.find((who) => who.move === m) ?? sessions[0]);
            return !lead ? (
              taskRow(i.lead, line)
            ) : (
              <Fragment key={i.key}>
                <button type="button" className="rl-rcard rl-opens" aria-expanded={isOpen} onClick={toggle(lead.id, isOpen)}>
                  {elsewhere(i.project)}
                  {i.title}
                  {!isOpen && line}
                </button>
                {isOpen &&
                  sessions.map((who) => {
                    // By the Desk's number, with a title the row above does not say already.
                    const n = numbers.get(who.id);
                    const which = [n && `Session ${n}`, who.title !== i.title && who.title].filter(Boolean).join(" · ");
                    return (
                      <Fragment key={who.id}>
                        {which && i.members.length > 1 && <h4 className="rl-which">{which}</h4>}
                        {detail(who)}
                      </Fragment>
                    );
                  })}
                {isOpen && i.members.filter((who) => who.kind === "task").map((who) => taskRow(who, <span>{who.reason}</span>))}
              </Fragment>
            );
          })}
        </section>,
        m === "yours" && cardsFirst && <Fragment key="record">{record}</Fragment>,
      ])}
      {station && typeof station.project !== "string" && (
        <p className="rl-empty">
          {station.project === null
            ? "This Driver's session has no project: only the sessions it instructed stand under it."
            : "Reading its project…"}
        </p>
      )}
    </div>
  );
}

/** What this Driver directs in other projects: each stands, and is counted, in
 *  its own, which is named here. */
export function Elsewhere({ w, driver, project }: { w: Pick<Workspace, "desk" | "owner" | "registry">; driver: string; project: string | null }) {
  const away = w.desk.sessions.flatMap((s) => {
    const owner = w.owner(s.id);
    return w.desk.driverOf[s.id] === driver && s.id !== driver && owner !== undefined && owner !== project ? [{ ...s, owner }] : [];
  });
  if (away.length === 0) return null;
  const label = (owner: string | null) => w.registry.projects.find((p) => p.name === owner)?.label ?? projectName(owner);
  return (
    <section aria-label="Directed in other projects">
      <h3 className="rl-sect">Directed in other projects</h3>
      {away.map((s) => (
        <Link key={s.id} className="rl-rcard rl-opens" to={relaySessionPath(s.id)}>
          <small>In {label(s.owner)}</small>
          {s.title}
        </Link>
      ))}
    </section>
  );
}

/** One message to a halted session, under its halt. */
function HaltedBox({
  who,
  halted,
  directed,
  onAnswering,
  onSent,
}: {
  who: SessionMember;
  halted: boolean;
  /** Does a Driver direct it? */
  directed: boolean;
  /** The user is in the box. */
  onAnswering: () => void;
  onSent: () => void;
}) {
  return (
    <div onFocus={onAnswering} onChange={onAnswering}>
      {!halted && <p>It is not halted any more.</p>}
      <MessageBox
        sessionId={who.id}
        whose="This session"
        label={`Message ${who.title}`}
        sendLabel="Send"
        placeholder="Message this session…"
        effect={
          [
            halted && "A message ends the halt.",
            directed && "It goes past the Driver: the session's next halt is your move, until its Driver writes to it again.",
          ]
            .filter(Boolean)
            .join(" ") || null
        }
        onSent={onSent}
      />
    </div>
  );
}
