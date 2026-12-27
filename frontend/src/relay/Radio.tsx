import { Fragment, useEffect, useLayoutEffect, useRef, useState, type MutableRefObject, type ReactNode } from "react";
import { create } from "zustand";
import { useLocation, useNavigate } from "react-router-dom";
import { FileViewerDialog } from "../components/FileViewerDialog";
import { TakenOff, useSettlements } from "../components/TakenOff";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionPause } from "../lib/bindings";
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
import { paneTo, useRowStays } from "./inView";
import { MessageBox } from "./MessageBox";
import { MOVE_LABEL, newestHaltFirst, refLabel, rowWords, sessionNumbers, type Member, type Move } from "./model";
import { Icon, Sprite } from "./Pixels";
import { once } from "./once";
import { CardAfter, QueueCard, useCardDeparture } from "./QueueCard";
import { RadioChat, type ChatPosition } from "./RadioChat";
import { RadioControl, RadioLog, UndrivenControl } from "./RadioControl";
import { RadioWatches } from "./RadioWatches";
import { RELAY_BASE } from "./shellSetting";
import { NO_DRIVER, docsOf, lineParts, waitingAt, wakesLater, type Station, type Undriven } from "./stations";
import { memberPath } from "./Tile";
import { STATION_DOCS_MAX, useCritical, useDesk, type Desk, type StationDocsRead } from "./useRelayData";
import { useStagedCards } from "./useStaged";
import { useStations } from "./useStations";
import { RowReason, When } from "./When";
import { WorkerDetail, type SessionMember } from "./WorkerDetail";

type Pane = "chat" | "standing" | "cards" | "docs" | "log" | "watches" | "control";
/** Keep the user's selection for the lifetime of the window. A refetch must
 * never substitute another card, or another Driver for one a link asked for.
 * Focus and measurements belong to the mounted radio. */
export const useRadio = create<{
  tuned: string | null;
  pane: Pane;
  title: string | null;
  lost: boolean;
  cardId: string | null;
  spread: boolean;
  expanded: boolean;
  // A link awaits the read identifying its station. Consume it in the same
  // update that tunes the station, so it cannot tune twice.
  wanted: string | number | null;
}>(() => ({ expanded: false, tuned: null, pane: "chat", title: null, lost: false, cardId: null, spread: false, wanted: null }));

const showStations = () => useRadio.setState({ spread: true });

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
 * `onTuned` is told the tuned station's project.
 */
export function Radio({ onTuned, expanded, onExpand }: {
  onTuned?: (project: string | null) => void;
  expanded: boolean;
  onExpand?: (expanded: boolean) => void;
}) {
  const desk = useDesk();
  const critical = useCritical(desk);
  const quiet = !critical.pending && !critical.rows.length && !critical.unread.length;
  const [previewInChat, setPreviewInChat] = useState<string | null>(null);
  const { state, stood, list, rest, docs, working, now } = useStations(desk);
  const { tuned, pane, title, lost, cardId, spread, wanted } = useRadio();
  // The document a tile's link asked for, open in the Docs pane.
  // `nth`: the same link opens it again after the user closed it.
  const [link, setLink] = useState<{ doc: number; nth: number } | null>(null);
  const [gone, setGone] = useState<"card" | "document" | null>(null);
  // The card the user picked a moment ago: opened, it takes the focus, once.
  const picked = useRef<string | null>(null);

  const places: (Station | Undriven)[] = rest ? [...list, rest] : list;
  // Pin even the initial selection. If its Driver leaves, no other station
  // inherits the message box, even if the list changes order during a read.
  const selected = tuned === null ? places[0] : places.find((p) => p.sessionId === tuned);
  const place = lost ? undefined : selected;
  const at = place?.sessionId;
  const name = at === NO_DRIVER ? "No Driver" : place?.title;
  useLayoutEffect(() => {
    if (at && name !== undefined && (at !== tuned || name !== title)) {
      useRadio.setState({ tuned: at, title: name });
    } else if (!at && title !== null && !lost && state.state === "ready") {
      // Even a reopened session must be picked again.
      useRadio.setState({ lost: true });
    }
  }, [at, name, tuned, title, lost, state.state]);
  const station = list.find((s) => s === place) ?? null;
  const project = place?.project ?? null;
  useEffect(() => onTuned?.(project), [onTuned, project]);
  const tune = (id: string, to: Pane, card: string | null = null, doc: number | null = null) => {
    useRadio.setState({ tuned: id, pane: to, title: null, lost: false, cardId: card, spread: false, wanted: null });
    setGone(null);
    setLink((was) => (doc === null ? null : { doc, nth: (was?.nth ?? 0) + 1 }));
  };
  const showCards = (station: Station | Undriven) => {
    const cards = station.yours.cards;
    const id = cards.length === 1 ? cards[0].choice_id : null;
    picked.current = id;
    tune(station.sessionId, "cards", id);
  };
  const opened = pane === "cards" && !!cardId && !!place && tuned === place.sessionId;
  const answered = opened && place.yours.cards.length === 0;
  const folded = opened && !answered && !spread;
  // Back, they stay until the user opens a card: one that comes opens nothing.
  useEffect(() => {
    if (answered) showStations();
  }, [answered]);
  // Of more stations than there is room for, the tuned one stays in view, also
  // when they change places: they stand by project and title, a session can be
  // renamed, and another one above it can be taller.
  const standing = useRef<HTMLDivElement>(null);
  const order = places.map((p) => p.sessionId).join(" ");
  // Where the panes begin: whatever comes, goes, wraps or is renamed above them
  // moves it, and an answer or a Pause can come under a mouse that stands still.
  // Measured before anything else runs after a drawing here, and by the panes'
  // own height for what draws by itself: they have what is left of the radio.
  const [panes, setPanes] = useState<HTMLElement | null>(null);
  const [above, setAbove] = useState(0);
  const measure = () => panes && setAbove(Math.round(panes.getBoundingClientRect().top));
  useLayoutEffect(() => void measure());
  useEffect(() => {
    if (!panes || typeof ResizeObserver === "undefined") return;
    const seen = new ResizeObserver(measure);
    seen.observe(panes.parentElement!);
    return () => seen.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [panes]);
  useLayoutEffect(() => {
    if (!folded) paneTo(standing.current?.querySelector(".rl-tunedst"), standing.current);
  }, [at, folded, order]);
  /** How a station the user is not tuned to stands, in a few words; `null`
   *  where nothing of it does. */
  const stands = (s: Station) => {
    const active = s.state === "paused" ? "paused" : working(s.sessionId) ? "working now" : null;
    if (s.halt?.wake_at && wakesLater(s.halt, now)) {
      const wake = s.resumesItself ? "wakes" : "wake set for";
      return `${active ?? "halted"} · ${wake} ${formatShort(s.halt.wake_at, now)}`;
    }
    if (active) return active;
    // The full explanation is in Standing. A free-form reason cannot fit
    // the single status line of another station.
    if (s.halt?.driver?.cannot_be_woken) return "its Driver cannot be woken";
    return s.haltWords;
  };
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
      const at = places.find((p) => p.yours.docs.some((d) => d.id === wanted));
      if (at) tune(at.sessionId, "docs", null, wanted);
      else {
        useRadio.setState({ wanted: null });
        setGone("document");
      }
      return;
    }
    const at = places.find((p) => p.yours.cards.some((c) => c.choice_id === wanted));
    if (at) tune(at.sessionId, "cards", wanted);
    else {
      useRadio.setState({ wanted: null });
      setGone("card");
    }
  });
  // A link elsewhere in Relay (Day's "Open its Log") tunes the radio with
  // `?radio=<session>&pane=<pane>`, a tile's card with `?open=<card>` and its
  // document with `?doc=<id>`; each visit to such a link tunes afresh.
  const location = useLocation();
  useEffect(() => {
    const params = new URLSearchParams(location.search);
    const card = params.get("open");
    if (card) {
      useRadio.setState({ wanted: card });
      // Opened by a read that answers later, it is not what the user is at.
      picked.current = state.state === "ready" ? card : null;
    }
    // Only on the Desk: a session's page has a `?doc=` of its own, a slug.
    if (location.pathname === RELAY_BASE && params.get("doc")) useRadio.setState({ wanted: Number(params.get("doc")) });
    const id = params.get("radio");
    if (!id) return;
    const to = params.get("pane") as Pane | null;
    useRadio.setState({
      title: null, lost: false, tuned: id, pane: to && PANES.includes(to) ? to : "chat", cardId: null, spread: false, wanted: null,
    });
    setLink(null);
  }, [location.key, location.search]);

  const toggle = useRef<HTMLButtonElement>(null);
  const returnFocus = useRef(false);
  useLayoutEffect(() => {
    if (!returnFocus.current) return;
    returnFocus.current = false;
    focusOf(toggle.current, { preventScroll: true });
  }, [expanded]);
  const changeLayout = () => {
    returnFocus.current = document.activeElement === toggle.current;
    onExpand?.(!expanded);
  };
  const back = expanded && (
    <button type="button" ref={toggle} className="rl-soft" onClick={once(changeLayout)}>Back to Desk</button>
  );
  const go = (step: CriticalStep) => {
    if (step.kind === "driver") return tune(step.id, "chat");
    picked.current = step.id;
    useRadio.setState({ wanted: step.id });
  };
  return (
    <>
      <div className={cn("rl-radiohead", quiet && "rl-quiet")}>
        <h2 className="rl-radiotitle"><Icon name="signal" /> Driver radio</h2>
        {!expanded && onExpand && place && place.sessionId !== NO_DRIVER && (
          <button ref={toggle} className="rl-soft rl-expand" type="button" onClick={once(changeLayout)}>Expand chat</button>
        )}
        <CriticalStrip critical={critical} onGo={go} />
      </div>
      <div className="rl-standing" aria-label="Standing lines" ref={standing}>
        {folded && (
          <button type="button" className="rl-soft" onClick={showStations}>
            Show the {places.length === 1 ? "station" : `${places.length} stations`}
          </button>
        )}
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
              s === place ? "rl-tunedst" : "rl-untuned",
              `rl-st-${s.state}`,
              working(s.sessionId) && "rl-busy",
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
                <PlaceName
                  // Two of one project are told apart by their titles.
                  name={s !== place && list.some((o) => o !== s && o.project === s.project) ? s.title : stationName(s)}
                  title={s === place && s.project !== null ? s.title : null}
                />
                {s === place ? (
                  <>
                    {previewInChat === s.sessionId && (expanded || pane === "chat") ? (
                      <ChatStatus station={s} />
                    ) : <PlaceLine place={s} />}
                    {/* What the two rings mean, in words. */}
                    <small className="rl-ringwords">
                      {working(s.sessionId) && <b>working now · </b>}
                      tuned in · {s.project === null && "no project · "}
                      <LastSaid at={s.saidAt} />
                    </small>
                  </>
                ) : (
                  <small className={cn(working(s.sessionId) && s.state !== "paused" && "rl-worksnow")}>
                    {stands(s) ?? <LastSaid at={s.saidAt} />}
                  </small>
                )}
              </span>
            </button>
            <CardCount place={s} onOpen={showCards} />
            <CountButtons place={s} read={docs} all={s === place} onPick={(p) => tune(s.sessionId, p)} />
          </section>
        ))}
        {!folded && rest && (
          <section className={cn("rl-station rl-undriven", rest === place ? "rl-tunedst" : "rl-untuned")} aria-label="No Driver">
            <button
              type="button"
              className="rl-tune"
              aria-pressed={rest === place}
              title={rest.line}
              onClick={once(() => tune(NO_DRIVER, "standing"))}
            >
              <span>
                <PlaceName name="No Driver" title={rest === place ? rest.title : null} />
                {rest === place ? (
                  <PlaceLine place={rest} />
                ) : (
                  <small>{rest.title}</small>
                )}
              </span>
            </button>
            <CardCount place={rest} onOpen={showCards} />
            <CountButtons place={rest} read={docs} all={rest === place} onPick={(p) => tune(NO_DRIVER, p)} />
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
      {!place && tuned === NO_DRIVER && state.state === "ready" && (
        <p className="rl-note">{!rest && "Nothing is left without a Driver. "}Pick a station above.</p>
      )}
      {!place && tuned && tuned !== NO_DRIVER && state.state === "ready" && (
        <p className="rl-alert" role="alert">
          {title ? `The station “${title}” left the radio.` : `The Driver session asked for (${tuned}) is not open.`}{" "}
          Pick a station above.
        </p>
      )}
      {expanded && !place && (
        <div className="rl-conversation rl-expanded" id="rl-expanded-chat">
          <header className="rl-chathead">
            <h2>{state.state === "loading" ? "Reading stations…" : "Pick a Driver station"}</h2>
            {back}
          </header>
        </div>
      )}
      {place && (
        <Tuned
          key={place.sessionId}
          place={place}
          station={station}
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
            above: `${above} ${expanded}`,
          }}
          wide={expanded && station ? (
            <header className="rl-chathead">
              <div>
                <h2>{place.title}</h2>
                <small>{station.project ?? "No project"} · {stands(station) ?? <LastSaid at={station.saidAt} />}</small>
              </div>
              {back}
            </header>
          ) : null}
          onPreview={setPreviewInChat}
          panes={setPanes}
          docs={docs}
          link={link}
          desk={desk}
          now={now}
          named={folded}
        />
      )}
    </>
  );
}

/** A place's name and, where it is tuned in, its session's title. */
function PlaceName({ name, title }: { name: string; title: string | null }) {
  return (
    <strong>
      {name}
      {title && <em>{title}</em>}
    </strong>
  );
}

/** When its Driver last said something. */
const LastSaid = ({ at }: { at: string | null }) =>
  at ? (
    <>
      last said <When at={at} age />
    </>
  ) : (
    <>nothing said yet</>
  );

/** The card count has its own control next to the tuning button. */
function CardCount({ place, onOpen }: { place: Station | Undriven; onOpen: (p: Station | Undriven) => void }) {
  const [cards] = lineParts(place);
  if (!cards) return null;
  return (
    <button type="button" className="rl-linecards" onClick={once(() => onOpen(place))}>
      {cards}
    </button>
  );
}

function PlaceLine({ place }: { place: Station | Undriven }) {
  const [, rest] = lineParts(place);
  return rest ? <small>{rest.replace(/^ · /, "")}</small> : null;
}

/** The preview is already in Chat. Pause and wake remain visible. */
function ChatStatus({ station }: { station: Station }) {
  const state = [station.state === "paused" && "Paused", station.restLine ?? station.haltWords].filter(Boolean).join(" · ");
  return state ? <small className="rl-chatstatus">{state}</small> : null;
}

/** The parts of a place's "Yours", and in words. Without an answer about the
 *  documents its number may be short of some, which they say. */
const yoursAt = (place: Station | Undriven, docs: StationDocsRead) =>
  waitingAt(place.yours, docsCount(docs.items && place.yours.docs.length, docs.failed && !docs.items));
const yoursWords = (place: Station | Undriven, docs: StationDocsRead) => waitingWords(yoursAt(place, docs), true);

/** A place's counts, and beside them how many of "Yours" are documents, while
 *  there is one: they are no card and hold nothing up. Where the user is not
 *  tuned in (without `all`), only what waits on them. */
function CountButtons({
  place,
  read,
  all,
  onPick,
}: {
  place: Station | Undriven;
  read: StationDocsRead;
  all: boolean;
  onPick: (pane: Pane) => void;
}) {
  const docs = place.yours.docs.length;
  return (
    <div className="rl-counts">
      {(all ? MOVES : MOVES.slice(0, 1)).map((m) => (
        <button
          key={m}
          type="button"
          className={m === "yours" && place.counts.yours > 0 ? "rl-due" : undefined}
          title={m === "yours" ? yoursWords(place, read) : undefined}
          onClick={once(() => onPick("standing"))}
        >
          {COUNT_LABEL[m]} <b>{place.counts[m]}</b>
        </button>
      ))}
      {all && docs > 0 && (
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
  /** Where the panes begin: a card moves with it. */
  above: string;
}

function Tuned({
  place,
  station,
  pane: asked,
  wide,
  onPreview,
  onPane,
  card,
  docs,
  link,
  desk,
  now,
  named,
  panes,
}: {
  place: Station | Undriven;
  /** The same as a Driver's; `null` for what stands under none. */
  station: Station | null;
  pane: Pane;
  wide: ReactNode;
  onPane: (p: Pane) => void;
  onPreview: (id: string | null) => void;
  card: OpenCard;
  docs: StationDocsRead;
  /** The document a tile's link asked for. */
  link: { doc: number; nth: number } | null;
  desk: Desk;
  now: number;
  /** Say its name here: the stations, which say it, are put away. */
  named: boolean;
  /** Told the row of tabs, under which the panes begin. */
  panes: (el: HTMLElement | null) => void;
}) {
  // The place can be as it last stood; the cards that are open are known.
  const open = card.all.filter((c) => place.yours.cards.some((y) => y.choice_id === c.choice_id));
  const mine = docsOf(place, docs.items ?? []);
  const settled = docsOf(place, useSettlements());
  const [takenLayout, setTakenLayout] = useState("");
  const position = useRef<ChatPosition>({ most: false, anchor: null });
  const allowed = station || UNDRIVEN_PANES.includes(asked);
  const pane = !allowed || (wide && asked === "chat") ? "standing" : asked;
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
    !(wide && p === "chat") && (station || UNDRIVEN_PANES.includes(p)) &&
    (p !== "docs" || mine.length > 0 || settled.length > 0 || pane === "docs" || (docs.failed && !docs.items));
  return (
    <div className="rl-tuned">
      {named && (
        <div className="rl-tunedtitle">
          <b>{station ? stationName(station) : "No Driver"}</b>
          <small>{station?.project === null ? "No project" : place.title}</small>
        </div>
      )}
      <div className="rl-rtabs" role="tablist" aria-label="Driver panes" ref={panes}>
        {tabs.filter(([p]) => drawn(p)).map(([p, label]) => (
          <button key={p} type="button" role="tab" aria-selected={p === pane} onClick={() => p !== pane && onPane(p)}>
            {label}
          </button>
        ))}
      </div>
      {pane === "standing" && (
        <div className="rl-rscroll">
          {!station && (
            <p className="rl-note">
              Here stands what no Driver directed yet, or only one that is closed or no longer in control, while its project has
              no Driver open.
            </p>
          )}
          <Moves
            chatBeside={!!wide}
            place={place}
            station={station}
            desk={desk}
            now={now}
            onCard={card.onOpen}
            docs={docs}
            onDocs={() => onPane("docs")}
            onChat={() => {
              if (wide) document.querySelector<HTMLTextAreaElement>("#rl-expanded-chat textarea")?.focus();
              else onPane("chat");
            }}
            record={station && <DriverRecord station={station} now={now} />}
          />
        </div>
      )}
      {pane === "cards" && <Cards cards={open} open={card} />}
      {pane === "docs" && (
        <div className="rl-rscroll">
          {/* Afresh for each document asked for while the pane is drawn. */}
          <TakenOff rows={settled} above={card.above} titleOf={card.titleOf} onLayout={setTakenLayout} />
          <StationDocs key={link?.nth} docs={mine} read={docs} opened={link?.doc ?? null} above={card.above + takenLayout} />
        </div>
      )}
      {station && (wide || pane === "chat") && (
        <div className={wide ? "rl-conversation rl-expanded" : "rl-conversation"} id={wide ? "rl-expanded-chat" : undefined}>
          {wide}
          <RadioChat station={station} onPreview={onPreview} expanded={!!wide} position={position} />
        </div>
      )}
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
function Moves({
  chatBeside,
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
    .filter((who) => (open?.answering && who.id === open.id) || place.yours.members.includes(who))
    .sort(newestHaltFirst);
  // What else belongs to an item on the user's move and has no other row; and
  // the session being read, when it has put up a card.
  const beside = place.items
    .filter((i) => i.move === "yours")
    .flatMap((item) => item.members.map((who) => ({ who, item })))
    .filter(({ who }) =>
      who.kind === "task" ? who.move !== "yours" : !halted.includes(who) && (who.move !== "yours" || who.id === open?.id),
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
            place.yours.cards.map((c) => (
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
                Listed in Docs; the newest is {own[0].slug}.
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
  const { marked } = useStagedCards(rows);
  const { picked } = open;
  useEffect(() => {
    if (!open.id || picked.current !== open.id) return;
    picked.current = null;
    focusOf(pane.current?.querySelector<HTMLElement>(".rl-qcard"), { preventScroll: true });
  }, [open.id, picked]);
  const outcome = !opened && open.id ? settled[open.id] : undefined;
  const departure = useCardDeparture(open.id, opened, outcome);
  useEffect(() => {
    if (outcome) focusOf(after.current);
  }, [outcome]);
  // The card's buttons do not move under the pointer. A pane with nothing to
  // scroll cannot make up for it, so the card also waits for the mouse
  // (`beside`).
  useRowStays(pane, open.id);
  return (
    <div className="rl-rscroll" ref={pane}>
      {open.id && !opened && <CardAfter ref={after} outcome={outcome} departure={departure} />}
      {rows.length === 0 && !open.id && <p className="rl-empty">No open cards.</p>}
      {rows.map((c, i) => (
        <Fragment key={c.choice_id}>
          <CardRow
            card={c}
            staged={marked.has(c)}
            of={open.titleOf(c.session_id)}
            age
            expanded={c === opened}
            onClick={() => open.onOpen(c === opened ? null : c.choice_id)}
          />
          {c === opened && (
            <QueueCard
              card={c}
              sessionTitle={open.titleOf(c.session_id)}
              onAnswered={(id, how) => setSettled((s) => ({ ...s, [id]: how }))}
              onViewFile={(path) => setViewFile({ sessionId: c.session_id, path })}
              beside={[open.above, ...rows.slice(0, i + 1).map((r) => r.choice_id + marked.has(r) + open.titleOf(r.session_id))].join(" ")}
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
