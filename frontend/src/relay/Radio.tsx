import { Fragment, useEffect, useLayoutEffect, useRef, useState, type MutableRefObject } from "react";
import { useLocation, useNavigate } from "react-router-dom";
import { FileViewerDialog } from "../components/FileViewerDialog";
import { useTauriQuery } from "../hooks/useInvoke";
import { wakesLabel } from "../lib/attention";
import type { OpenSessionHalt, SessionPause } from "../lib/bindings";
import { cn } from "../lib/cn";
import { haltAuthor } from "../lib/heldBy";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { pausedByLine } from "../lib/pause";
import { docsCount, docsWords, waitingWords } from "../lib/standing";
import { formatShort } from "../lib/time";
import { CardRow, focusOf } from "./CardRow";
import type { Card, Outcome } from "./cards";
import { CriticalStrip } from "./CriticalStrip";
import type { CriticalStep } from "./critical";
import { StationDocs } from "./ForYouDocs";
import { MessageBox } from "./MessageBox";
import { MOVE_LABEL, type Member, type Move, type WorkItem } from "./model";
import { Icon, Sprite } from "./Pixels";
import { once } from "./once";
import { CardAfter, QueueCard } from "./QueueCard";
import { RadioChat } from "./RadioChat";
import { RadioControl, RadioLog, UndrivenControl } from "./RadioControl";
import { RadioWatches } from "./RadioWatches";
import { RELAY_BASE } from "./shellSetting";
import { NO_DRIVER, docsOf, waitingAt, wakesLater, type DriverOf, type Station, type Undriven } from "./stations";
import { memberPath } from "./Tile";
import { STATION_DOCS_MAX, useCritical, useDesk, type StationDocsRead } from "./useRelayData";
import { useStations } from "./useStations";
import { When } from "./When";

type Pane = "chat" | "standing" | "cards" | "docs" | "log" | "watches" | "control";
const PANES: Pane[] = ["chat", "standing", "cards", "docs", "log", "watches", "control"];
/** What stands under no open Driver has no chat, log or watches. */
const UNDRIVEN_PANES: Pane[] = ["standing", "cards", "docs", "control"];
const MOVES: Move[] = ["yours", "watching", "parked"];
const COUNT_LABEL: Record<Move, string> = { yours: "Yours", watching: "Watching", parked: "Parked" };

const capitalized = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

const projectName = (p: string | null | undefined) =>
  typeof p === "string" ? p : p === null ? "No project" : "Reading its project…";

/** A station by its project, or by its Driver's own title when it has none:
 *  "No project" over "No Driver" read as two of a kind. */
const stationName = (s: Station) => (s.project === null ? s.title : projectName(s.project));

/**
 * The Driver radio: one station per open Driver session (the sessions that
 * hold application control), and the tuned one's Chat, Standing, Cards, Docs,
 * Log, Watches and Control. Its last entry, "No Driver", is what stands under
 * none, drawn only while there is such a session or task. Every open card is
 * answered here, in the Cards pane, and every open document for the user read
 * and marked done in Docs, which is drawn while there is one.
 * A station says what its session's record says — a Pause, its halt as
 * declared (a provider limit's included, with its wake time), or its latest
 * line — so the user sees why a Driver is silent without opening it.
 */
export function Radio() {
  const desk = useDesk();
  const critical = useCritical(desk);
  const { state, stood, list, rest, docs, activity, now } = useStations(desk);
  const [tuned, setTuned] = useState<string | null>(null);
  const [pane, setPane] = useState<Pane>("chat");
  // A station asked for by a link: while it is set, the radio shows that
  // station or says it is not there — never another Driver in its place.
  const [requested, setRequested] = useState<string | null>(null);
  // The card open in the Cards pane, by its id: a refetch never puts another
  // in its place, and nothing opens but what the user picked.
  const [cardId, setCardId] = useState<string | null>(null);
  // The document a tile's link asked for, open in the Docs pane.
  // `nth`: the same link opens it again after the user closed it.
  const [link, setLink] = useState<{ doc: number; nth: number } | null>(null);
  // A card, or a document by its id, asked for by a link, until the station it
  // stands under is known.
  const [wanted, setWanted] = useState<string | number | null>(null);
  const [gone, setGone] = useState<"card" | "document" | null>(null);
  // An open card has the radio's height: the stations are put away until it is
  // closed, the last one here is answered, or they are asked for.
  const [spread, setSpread] = useState(false);
  // The card the user picked a moment ago: opened, it takes the focus, once.
  const picked = useRef<string | null>(null);

  const places: (Station | Undriven)[] = rest ? [...list, rest] : list;
  const place = places.find((p) => p.sessionId === tuned) ?? (requested ? undefined : places[0]);
  const tune = (id: string, to: Pane, card: string | null = null, doc: number | null = null) => {
    setRequested(null);
    setGone(null);
    setTuned(id);
    setPane(to);
    setCardId(card);
    setLink((was) => (doc === null ? null : { doc, nth: (was?.nth ?? 0) + 1 }));
    setSpread(false);
    // What a link asked for before does not take the radio back.
    setWanted(null);
  };
  const opened = pane === "cards" && !!cardId && !!place && tuned === place.sessionId;
  const answered = opened && place.yours.cards.length === 0;
  const folded = opened && !answered && !spread;
  // Back, they stay until the user opens a card: one that comes opens nothing.
  useEffect(() => {
    if (answered) setSpread(true);
  }, [answered]);
  const failed =
    state.state === "failed"
      ? `No answer from ${state.what.join(", ")}: the stations are ${stood ? "shown as they last stood" : "not shown"}.`
      : null;
  const driverless = state.state === "ready" && list.length === 0;
  useEffect(() => {
    if (wanted === null || state.state !== "ready") return;
    if (typeof wanted === "number") {
      // Not read yet, or unreadable, which Standing says: neither is "gone".
      if (!docs.items) return;
      setWanted(null);
      const at = places.find((p) => p.yours.docs.some((d) => d.id === wanted));
      if (at) tune(at.sessionId, "docs", null, wanted);
      else setGone("document");
      return;
    }
    setWanted(null);
    const at = places.find((p) => p.yours.cards.some((c) => c.choice_id === wanted));
    if (at) tune(at.sessionId, "cards", wanted);
    else setGone("card");
  });
  // A link elsewhere in Relay (Day's "Open its Log") tunes the radio with
  // `?radio=<session>&pane=<pane>`, a tile's card with `?open=<card>` and its
  // document with `?doc=<id>`; each visit to such a link tunes afresh.
  const location = useLocation();
  useEffect(() => {
    const params = new URLSearchParams(location.search);
    const card = params.get("open");
    if (card) {
      setWanted(card);
      // Opened by a read that answers later, it is not what the user is at.
      picked.current = state.state === "ready" ? card : null;
    }
    // Only on the Desk: a session's page has a `?doc=` of its own, a slug.
    if (location.pathname === RELAY_BASE && params.get("doc")) setWanted(Number(params.get("doc")));
    const id = params.get("radio");
    if (!id) return;
    const to = params.get("pane") as Pane | null;
    setRequested(id);
    setTuned(id);
    setPane(to && PANES.includes(to) ? to : "chat");
    setCardId(null);
    setLink(null);
    // An earlier link's card or document, still waited for, does not follow.
    setWanted(null);
  }, [location.key, location.search]);

  const go = (step: CriticalStep) => {
    if (step.kind === "driver") return tune(step.id, "chat");
    picked.current = step.id;
    setWanted(step.id);
  };
  return (
    <>
      <CriticalStrip critical={critical} onGo={go} />
      <div className="rl-standing" aria-label="Standing lines">
        <h2 className="rl-radiotitle">
          <Icon name="signal" /> Driver radio
          {folded && (
            <button type="button" className="rl-soft" onClick={() => setSpread(true)}>
              Show the {places.length === 1 ? "station" : `${places.length} stations`}
            </button>
          )}
        </h2>
        {state.state === "loading" && !stood && <p className="rl-empty">Tuning in…</p>}
        {failed && (
          <p className="rl-alert" role="alert">
            {failed}
          </p>
        )}
        {driverless && <p className="rl-empty">No Driver session open.</p>}
        {!folded && list.map((s, i) => (
          <section
            key={s.sessionId}
            className={cn(
              "rl-station",
              s === place && "rl-tunedst",
              `rl-st-${s.state}`,
              activity[s.sessionId] === "busy" && "rl-busy",
            )}
            aria-label={s.project === null ? `${s.title}, a Driver without a project` : `Driver of ${projectName(s.project)}`}
          >
            <button
              type="button"
              className="rl-tune"
              aria-pressed={s === place}
              title={`${s.title} — ${s.line}`}
              // Closing a card brings the stations back under the mouse.
              onClick={once(() => tune(s.sessionId, "chat"))}
            >
              <Sprite shell={i} />
              <span>
                <strong>{stationName(s)}</strong>
                <small>{s.line}</small>
                {/* What the two rings mean, in words. */}
                <small className="rl-ringwords">
                  {activity[s.sessionId] === "busy" && <b>working now · </b>}
                  {s === place && "tuned in · "}
                  {s.project === null && "no project · "}
                  {s.saidAt ? (
                    <>
                      last message <When at={s.saidAt} age />
                    </>
                  ) : (
                    "no message yet"
                  )}
                </small>
              </span>
            </button>
            <CountButtons place={s} read={docs} onPick={(p) => tune(s.sessionId, p)} />
          </section>
        ))}
        {!folded && rest && (
          <section className={cn("rl-station rl-undriven", rest === place && "rl-tunedst")} aria-label="No Driver">
            <button
              type="button"
              className="rl-tune"
              aria-pressed={rest === place}
              title={rest.line}
              onClick={once(() => tune(NO_DRIVER, "standing"))}
            >
              <span>
                <strong>No Driver</strong>
                <small>{rest.line}</small>
              </span>
            </button>
            <CountButtons place={rest} read={docs} onPick={(p) => tune(NO_DRIVER, p)} />
          </section>
        )}
      </div>
      {gone && (
        <p className="rl-alert" role="alert">
          {gone === "card"
            ? "The card asked for is not open any more; the Queue's Answered tab says what became of it."
            : "The document asked for does not stand here any more; Day lists every one, the done ones too."}
        </p>
      )}
      {!place && requested && state.state === "ready" && (
        <p className="rl-alert" role="alert">
          The Driver session asked for ({requested}) is not open: its panes are not shown. Pick a station above.
        </p>
      )}
      {place && (
        <Tuned
          key={place.sessionId}
          place={place}
          station={list.find((s) => s === place) ?? null}
          pane={pane}
          onPane={(p) => tune(place.sessionId, p)}
          // Picked at another station that is gone since: not this one's.
          card={{
            id: tuned === place.sessionId ? cardId : null,
            all: desk.cards,
            titleOf: (id) => desk.sessions.find((s) => s.id === id)?.title ?? id,
            onOpen: (id) => {
              picked.current = id;
              tune(place.sessionId, "cards", id);
            },
            picked,
            // Each of these adds or takes height above the panes.
            above: [failed, driverless, folded ? 0 : places.length, gone].join(" "),
          }}
          docs={docs}
          link={link}
          halts={desk.halts}
          driverOf={desk.driverOf}
          now={now}
        />
      )}
    </>
  );
}

/** The parts of a place's "Yours", in words. Without an answer about the
 *  documents its number may be short of some, which they say. */
const yoursWords = (place: Station | Undriven, docs: StationDocsRead) =>
  waitingWords(
    waitingAt(place.yours, docsCount(docs.items && place.yours.docs.length, docs.failed && !docs.items)),
    true,
  );

/** A place's counts, and beside them how many of "Yours" are documents, while
 *  there is one: they are no card and hold nothing up. */
function CountButtons({
  place,
  read,
  onPick,
}: {
  place: Station | Undriven;
  read: StationDocsRead;
  onPick: (pane: Pane) => void;
}) {
  const docs = place.yours.docs.length;
  return (
    <div className="rl-counts">
      {MOVES.map((m) => (
        <button
          key={m}
          type="button"
          title={m === "yours" ? yoursWords(place, read) : undefined}
          onClick={once(() => onPick("standing"))}
        >
          {COUNT_LABEL[m]} <b>{place.counts[m]}</b>
        </button>
      ))}
      {docs > 0 && (
        <button type="button" title={`${docsWords(docs)}, counted in Yours`} onClick={once(() => onPick("docs"))}>
          Docs <b>{docs}</b>
        </button>
      )}
    </div>
  );
}

/** The card open in the Cards pane, and how one is opened. */
interface OpenCard {
  id: string | null;
  /** Every open card: the open one stays, also when its session moved to
   *  another station. */
  all: Card[];
  titleOf: (sessionId: string) => string;
  onOpen: (choiceId: string | null) => void;
  /** The card the user picked and whose focus is still owed. */
  picked: MutableRefObject<string | null>;
  /** What the radio draws above its panes, which moves a card when it changes. */
  above: string;
}

function Tuned({
  place,
  station,
  pane: asked,
  onPane,
  card,
  docs,
  link,
  halts,
  driverOf,
  now,
}: {
  place: Station | Undriven;
  /** The same as a Driver's; `null` for what stands under none. */
  station: Station | null;
  pane: Pane;
  onPane: (p: Pane) => void;
  card: OpenCard;
  docs: StationDocsRead;
  /** The document a tile's link asked for. */
  link: { doc: number; nth: number } | null;
  halts: OpenSessionHalt[];
  driverOf: DriverOf;
  now: number;
}) {
  // The place can be as it last stood; the cards that are open are known.
  const open = card.all.filter((c) => place.yours.cards.some((y) => y.choice_id === c.choice_id));
  const mine = docsOf(place, docs.items ?? []);
  const pane = station || UNDRIVEN_PANES.includes(asked) ? asked : "standing";
  const tabs: [Pane, string][] = [
    ["chat", "Chat"],
    ["standing", "Standing"],
    ["cards", `Cards ${open.length}`],
    ["docs", docs.items ? `Docs ${mine.length}` : "Docs"],
    ["log", "Log"],
    ["watches", "Watches"],
    ["control", "Control"],
  ];
  // Without a document the pane is drawn only while the user is in it, or to
  // say that they could not be read.
  const drawn = (p: Pane) =>
    (station || UNDRIVEN_PANES.includes(p)) && (p !== "docs" || mine.length > 0 || pane === "docs" || (docs.failed && !docs.items));
  return (
    <div className="rl-tuned">
      <div className="rl-tunedtitle">
        <b>{station ? stationName(station) : "No Driver"}</b>
        <small>{station?.project === null ? "No project" : place.title}</small>
      </div>
      <div className="rl-rtabs" role="tablist" aria-label="Driver panes">
        {tabs.filter(([p]) => drawn(p)).map(([p, label]) => (
          <button key={p} type="button" role="tab" aria-selected={p === pane} onClick={() => p !== pane && onPane(p)}>
            {label}
          </button>
        ))}
      </div>
      {pane === "standing" && (
        <div className="rl-rscroll">
          {station ? (
            <DriverRecord station={station} now={now} />
          ) : (
            <p className="rl-note">
              {place.line}. Here stands what no Driver directed yet, or only one that is closed or no longer in control, while its
              project has no Driver open.
            </p>
          )}
          <Moves
            place={place}
            station={station}
            halts={halts}
            driverOf={driverOf}
            onCard={card.onOpen}
            docs={docs}
            onDocs={() => onPane("docs")}
            onChat={() => onPane("chat")}
          />
        </div>
      )}
      {pane === "cards" && <Cards cards={open} open={card} />}
      {pane === "docs" && (
        <div className="rl-rscroll">
          {/* Afresh for each document asked for while the pane is drawn. */}
          <StationDocs key={link?.nth} docs={mine} read={docs} opened={link?.doc ?? null} above={card.above} />
        </div>
      )}
      {station && pane === "chat" && <RadioChat station={station} />}
      {station && pane === "log" && <RadioLog station={station} />}
      {station && pane === "watches" && <RadioWatches station={station} />}
      {pane === "control" && (station ? (
        <RadioControl station={station} above={card.above} />
      ) : (
        <UndrivenControl place={place} above={card.above} />
      ))}
    </div>
  );
}

/** The tuned Driver's record: its Pause and its halt, as stored. */
function DriverRecord({ station, now }: { station: Station; now: number }) {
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
          <h3>
            {wakesLater(h, now)
              ? `Temporary halt · ${wakesLabel(h.wake_at!, now)}`
              : station.haltWords && capitalized(station.haltWords)}
          </h3>
          <small>
            Declared by {haltAuthor(h.declared_by, (by) => authorLabel(by, labels)) || "a participant"} at <When at={h.declared_at} />
            {h.wake_at && !wakesLater(h, now) && (
              <>
                {" "}
                · its wake time <When at={h.wake_at} /> has passed
              </>
            )}
          </small>
          <p>{h.reason}</p>
        </section>
      )}
    </>
  );
}

/** What the counts stand for: what waits on the user by its parts, the cards
 *  first and the documents as one row that leads to Docs, then the items by
 *  move. One of another project than its Driver's says which. */
function Moves({
  place,
  station,
  halts,
  driverOf,
  onCard,
  docs,
  onDocs,
  onChat,
}: {
  place: Station | Undriven;
  station: Station | null;
  halts: OpenSessionHalt[];
  driverOf: DriverOf;
  onCard: (choiceId: string) => void;
  docs: StationDocsRead;
  onDocs: () => void;
  onChat: () => void;
}) {
  const navigate = useNavigate();
  // A halted session opens in place, one at a time; the one being answered
  // stays, with what is typed to it, also when it is no longer the user's move.
  const [openId, setOpenId] = useState<string | null>(null);
  const [replied, setReplied] = useState<string | null>(null);
  const halted = place.items
    .flatMap((i) => i.members)
    .filter((who) => who.kind === "session")
    .filter((who) => who.id === openId || place.yours.members.includes(who));
  const open = (item: WorkItem) => navigate(memberPath(item.members.find((m) => m.move === item.move) ?? item.members[0]));
  const rowsOf = (m: Move) => (m === "yours" ? [] : place.items.filter((i) => i.move === m));
  const elsewhere = (project: string | null | undefined) =>
    project !== place.project && <small>{projectName(project)}</small>;
  // Without a named project only what its Driver instructed stands under the
  // station; its own cards and halt always do.
  const moves = typeof place.project === "string" || place.items.length > 0 ? MOVES : MOVES.slice(0, 1);
  const own = place.yours.docs;
  const unread = docs.failed && !docs.items;
  return (
    <>
      {moves.map((m) => (
        <section key={m} aria-label={MOVE_LABEL[m]}>
          <h3 className="rl-sect">
            {MOVE_LABEL[m]} · {place.counts[m]}
          </h3>
          {m === "yours" ? (
            <p className={unread ? "rl-alert" : "rl-note"} role={unread ? "alert" : undefined}>
              {yoursWords(place, docs)}
            </p>
          ) : (
            place.counts[m] === 0 && <p className="rl-empty">Nothing here.</p>
          )}
          {m === "yours" && station?.yours.ownHalt && (
            // Its reason stands whole above; the chat is where it is answered.
            <button type="button" className="rl-rcard" onClick={onChat}>
              {station.title}
              <span>{station.haltWords}</span>
            </button>
          )}
          {m === "yours" &&
            place.yours.cards.map((c) => <CardRow key={c.choice_id} card={c} onClick={() => onCard(c.choice_id)} />)}
          {m === "yours" && replied && (
            <p className="rl-note" role="status">
              Sent to “{replied}”.
            </p>
          )}
          {m === "yours" &&
            halted.map((who) => (
              <Fragment key={who.id}>
                <button
                  type="button"
                  className="rl-rcard rl-opens"
                  aria-expanded={who.id === openId}
                  onClick={(e) => {
                    if (e.detail > 1) return;
                    setReplied(null);
                    setOpenId(who.id === openId ? null : who.id);
                  }}
                >
                  {elsewhere(who.project)}
                  {who.title}
                  {who.id !== openId && <span>{who.reason}</span>}
                </button>
                {who.id === openId && (
                  <WorkerHalt
                    who={who}
                    halt={halts.find((h) => h.session_id === who.id)}
                    directed={!!station && !!driverOf[who.id]}
                    onSent={() => {
                      setOpenId(null);
                      setReplied(who.title);
                    }}
                  />
                )}
              </Fragment>
            ))}
          {m === "yours" &&
            place.yours.members
              .filter((who) => who.kind === "task")
              .map((who) => (
                <button key={memberPath(who)} type="button" className="rl-rcard" onClick={() => navigate(memberPath(who))}>
                  {elsewhere(who.project)}
                  {who.title}
                  {who.asks ? (
                    // Whole here; it is answered on the task's page.
                    who.asks.map((a, i) => (
                      <span key={i}>
                        asks: {a.question}
                        {a.options.length > 0 && <small>{a.options.join(" · ")}</small>}
                      </span>
                    ))
                  ) : (
                    <span>{who.reason}</span>
                  )}
                </button>
              ))}
          {m === "yours" && own.length > 0 && (
            // One row for them all: each stands in Docs, and listed here they
            // pushed what is watched and parked out of view.
            <button type="button" className="rl-rcard" onClick={once(onDocs)}>
              {docsWords(own.length)}
              <span>
                Listed in Docs; the newest is {own[0].slug}.
                {docs.cut && ` Only the ${STATION_DOCS_MAX} written last are looked through; Day lists every one.`}
              </span>
            </button>
          )}
          {rowsOf(m).map((i) => (
            <button key={i.key} type="button" className="rl-rcard" onClick={() => open(i)}>
              {elsewhere(i.project)}
              {i.title}
              <span className={m === "watching" ? "rl-live" : undefined}>{i.reason}</span>
            </button>
          ))}
        </section>
      ))}
      {station && typeof station.project !== "string" && (
        <p className="rl-empty">
          {station.project === null
            ? "This Driver's session has no project: only the sessions it instructed stand under it."
            : "Reading its project…"}
        </p>
      )}
    </>
  );
}

/** A halted session answered in place: its halt whole, and one message to it. */
function WorkerHalt({
  who,
  halt,
  directed,
  onSent,
}: {
  who: Extract<Member, { kind: "session" }>;
  halt: OpenSessionHalt | undefined;
  /** Does a Driver direct it? */
  directed: boolean;
  onSent: () => void;
}) {
  const { labels } = useParticipantLabels(who.id);
  return (
    <div className="rl-reply">
      {halt ? (
        <>
          <small>
            Halted by {haltAuthor(halt.declared_by, (by) => authorLabel(by, labels)) || "a participant"} at{" "}
            <When at={halt.declared_at} />
            {halt.driver?.cannot_be_woken && ` · its Driver cannot be woken: ${halt.driver.cannot_be_woken}`}
          </small>
          <p>{halt.reason}</p>
        </>
      ) : (
        <p>It is not halted any more: {who.reason}</p>
      )}
      <MessageBox
        sessionId={who.id}
        whose="This session"
        label={`Message ${who.title}`}
        sendLabel="Send"
        placeholder="Message this session…"
        effect={
          [
            halt && "A message ends the halt.",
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

/**
 * The open cards of what stands here, the queue's urgent ones first. A row
 * opens its whole card under it, one at a time, and hands it the focus: its
 * keys act on the card the user just picked, and on no card that comes back or
 * opens while the user is typing elsewhere. After an answer nothing opens by
 * itself.
 */
function Cards({ cards, open }: { cards: Card[]; open: OpenCard }) {
  const pane = useRef<HTMLDivElement>(null);
  const after = useRef<HTMLDivElement>(null);
  const [settled, setSettled] = useState<Record<string, Outcome>>({});
  const [viewFile, setViewFile] = useState<{ sessionId: string; path: string } | null>(null);
  const opened = open.all.find((c) => c.choice_id === open.id);
  const rows = opened && !cards.includes(opened) ? [opened, ...cards] : cards;
  const { picked } = open;
  useEffect(() => {
    if (!open.id || picked.current !== open.id) return;
    picked.current = null;
    focusOf(pane.current?.querySelector<HTMLElement>(".rl-qcard"), { preventScroll: true });
  }, [open.id, picked]);
  const outcome = !opened && open.id ? settled[open.id] : undefined;
  useEffect(() => {
    if (outcome) focusOf(after.current);
  }, [outcome]);
  // A card that opens is shown from its row on, at the top of the pane, not
  // where the last one was scrolled to. After that a row that comes or goes
  // above it must not move the card's buttons under the pointer (WebKit does
  // not anchor a scroll by itself). A pane with nothing to scroll cannot make
  // up for it, so the card also waits for the mouse (`beside`).
  const stood = useRef<{ id: string; top: number } | null>(null);
  useLayoutEffect(() => {
    const row = pane.current?.querySelector<HTMLElement>('.rl-rcard[aria-expanded="true"]');
    if (!pane.current || !row || !open.id) {
      stood.current = null;
      return;
    }
    if (stood.current?.id === open.id) pane.current.scrollTop += row.offsetTop - stood.current.top;
    else pane.current.scrollTop += row.getBoundingClientRect().top - pane.current.getBoundingClientRect().top;
    stood.current = { id: open.id, top: row.offsetTop };
  });
  return (
    <div className="rl-rscroll" ref={pane}>
      {open.id && !opened && <CardAfter ref={after} outcome={outcome} />}
      {rows.length === 0 && !open.id && <p className="rl-empty">No open cards.</p>}
      {rows.map((c, i) => (
        <Fragment key={c.choice_id}>
          <CardRow
            card={c}
            expanded={c === opened}
            onClick={() => open.onOpen(c === opened ? null : c.choice_id)}
          />
          {c === opened && (
            <QueueCard
              card={c}
              sessionTitle={open.titleOf(c.session_id)}
              onAnswered={(id, how) => setSettled((s) => ({ ...s, [id]: how }))}
              onViewFile={(path) => setViewFile({ sessionId: c.session_id, path })}
              beside={[open.above, ...rows.slice(0, i).map((r) => r.choice_id)].join(" ")}
            />
          )}
        </Fragment>
      ))}
      <div className="rl-skin rl-over">
        <FileViewerDialog target={viewFile} onClose={() => setViewFile(null)} />
      </div>
    </div>
  );
}
