import { useEffect, useState } from "react";
import { useLocation, useNavigate } from "react-router-dom";
import { useNow } from "../hooks/useNow";
import { useTauriQuery } from "../hooks/useInvoke";
import { wakesLabel } from "../lib/attention";
import type { SessionPause } from "../lib/bindings";
import { cn } from "../lib/cn";
import { haltAuthor } from "../lib/heldBy";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { pausedByLine } from "../lib/pause";
import { formatShort } from "../lib/time";
import { useActivityStore } from "../stores/activity";
import { KIND_LABEL, cardKind, cardLine, type Card } from "./cards";
import { MOVE_LABEL, refLabel, type Move, type WorkItem } from "./model";
import { Icon, Sprite } from "./Pixels";
import { RadioChat } from "./RadioChat";
import { RadioControl, RadioLog } from "./RadioControl";
import { RadioWatches } from "./RadioWatches";
import { RELAY_BASE, relaySessionPath } from "./shellSetting";
import { stations, uncovered, wakesLater, type Station } from "./stations";
import { memberPath } from "./Tile";
import { readState, useDesk, useSessionProjects } from "./useRelayData";
import { When } from "./When";

type Pane = "chat" | "standing" | "cards" | "log" | "watches" | "control";
const PANES: Pane[] = ["chat", "standing", "cards", "log", "watches", "control"];
const MOVES: Move[] = ["yours", "watching", "parked"];
const COUNT_LABEL: Record<Move, string> = { yours: "Yours", watching: "Watching", parked: "Parked" };

const capitalized = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

const projectName = (p: string | null | undefined) =>
  typeof p === "string" ? p : p === null ? "No project" : "Reading its project…";

/**
 * The Driver radio: one station per open Driver session (the sessions that
 * hold application control), and the tuned one's Chat, Standing, Cards, Log,
 * Watches and Control.
 * A station says what its session's record says — a Pause, its halt as
 * declared (a provider limit's included, with its wake time), or its latest
 * line — so the user sees why a Driver is silent without opening it.
 */
export function Radio() {
  const desk = useDesk();
  const { projectOf, reads: projectReads } = useSessionProjects(desk.controllers.map((c) => c.session_id));
  const activity = useActivityStore((s) => s.bySession);
  const now = useNow(30_000);
  const [tuned, setTuned] = useState<string | null>(null);
  const [pane, setPane] = useState<Pane>("chat");
  // A station asked for by a link: while it is set, the radio shows that
  // station or says it is not there — never another Driver in its place.
  const [requested, setRequested] = useState<string | null>(null);

  // Nothing is drawn from partial reads: a station's counts rest on the
  // Desk's reads, its name on its project's.
  const state = desk.reads.state !== "ready" ? desk.reads : readState(projectReads);
  const list =
    state.state === "ready"
      ? stations({
          controllers: desk.controllers,
          sessions: desk.sessions,
          projectOf,
          halts: desk.halts,
          needs: desk.needs,
          cards: desk.cards,
          paused: (id) => activity[id] === "paused",
          items: desk.items,
          driverOf: desk.driverOf,
          now,
        })
      : [];
  const alone = state.state === "ready" ? uncovered(desk.items, list, desk.driverOf) : [];
  const station = list.find((s) => s.sessionId === tuned) ?? (requested ? undefined : list[0]);
  const tune = (id: string, to: Pane) => {
    setRequested(null);
    setTuned(id);
    setPane(to);
  };
  // A link elsewhere in Relay (Day's "Open its Log") tunes the radio with
  // `?radio=<session>&pane=<pane>`; each visit to such a link tunes afresh.
  const location = useLocation();
  useEffect(() => {
    const params = new URLSearchParams(location.search);
    const id = params.get("radio");
    if (!id) return;
    const to = params.get("pane") as Pane | null;
    setRequested(id);
    setTuned(id);
    setPane(to && PANES.includes(to) ? to : "chat");
  }, [location.key, location.search]);

  return (
    <>
      <div className="rl-standing" aria-label="Standing lines">
        <h2 className="rl-radiotitle">
          <Icon name="signal" /> Driver radio
        </h2>
        {state.state === "loading" && <p className="rl-empty">Tuning in…</p>}
        {state.state === "failed" && (
          <p className="rl-alert" role="alert">
            No answer from {state.what.join(", ")}: the stations are not shown.
          </p>
        )}
        {state.state === "ready" && list.length === 0 && <p className="rl-empty">No Driver session open.</p>}
        {list.map((s, i) => (
          <section
            key={s.sessionId}
            className={cn(
              "rl-station",
              s === station && "rl-tunedst",
              `rl-st-${s.state}`,
              activity[s.sessionId] === "busy" && "rl-busy",
            )}
            aria-label={`Driver of ${projectName(s.project)}`}
          >
            <button
              type="button"
              className="rl-tune"
              aria-pressed={s === station}
              title={`${s.title} — ${s.line}`}
              onClick={() => tune(s.sessionId, "chat")}
            >
              <Sprite shell={i} />
              <span>
                <strong>{projectName(s.project)}</strong>
                <small>{s.line}</small>
                {/* What the two rings mean, in words. */}
                <small className="rl-ringwords">
                  {activity[s.sessionId] === "busy" && <b>working now · </b>}
                  {s === station && "tuned in · "}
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
            <div className="rl-counts">
              {MOVES.map((m) => (
                <button key={m} type="button" onClick={() => tune(s.sessionId, "standing")}>
                  {COUNT_LABEL[m]} <b>{s.counts[m]}</b>
                </button>
              ))}
            </div>
          </section>
        ))}
        {alone.length > 0 && <p className="rl-nodriver">No Driver session open for {alone.join(", ")}</p>}
      </div>
      {!station && requested && state.state === "ready" && (
        <p className="rl-alert" role="alert">
          The Driver session asked for ({requested}) is not open: its panes are not shown. Pick a station above.
        </p>
      )}
      {station && (
        <Tuned
          key={station.sessionId}
          station={station}
          pane={pane}
          onPane={setPane}
          now={now}
        />
      )}
    </>
  );
}

function Tuned({
  station,
  pane,
  onPane,
  now,
}: {
  station: Station;
  pane: Pane;
  onPane: (p: Pane) => void;
  now: number;
}) {
  const open = station.yours.cards;
  const tabs: [Pane, string][] = [
    ["chat", "Chat"],
    ["standing", "Standing"],
    ["cards", `Cards ${open.length}`],
    ["log", "Log"],
    ["watches", "Watches"],
    ["control", "Control"],
  ];
  return (
    <div className="rl-tuned">
      <div className="rl-tunedtitle">
        <b>{projectName(station.project)}</b>
        <small>{station.title}</small>
      </div>
      <div className="rl-rtabs" role="tablist" aria-label="Driver panes">
        {tabs.map(([p, label]) => (
          <button key={p} type="button" role="tab" aria-selected={p === pane} onClick={() => onPane(p)}>
            {label}
          </button>
        ))}
      </div>
      {pane === "chat" && <RadioChat station={station} />}
      {pane === "standing" && <Standing station={station} now={now} />}
      {pane === "cards" && <Cards cards={open} />}
      {pane === "log" && <RadioLog station={station} />}
      {pane === "watches" && <RadioWatches station={station} />}
      {pane === "control" && <RadioControl station={station} />}
    </div>
  );
}

/** The tuned Driver's record — its Pause and its halt, as stored — and what
 *  its counts stand for: the open cards, then the items under it by move. One
 *  of another project says which. */
function Standing({ station, now }: { station: Station; now: number }) {
  const navigate = useNavigate();
  const { labels } = useParticipantLabels(station.sessionId);
  const paused = station.state === "paused";
  const pause = useTauriQuery<SessionPause | null>(
    "get_session_pause",
    { sessionId: station.sessionId },
    { enabled: paused },
  );
  const h = station.halt;
  const open = (item: WorkItem) => navigate(memberPath(item.members.find((m) => m.move === item.move) ?? item.members[0]));
  const rowsOf = (m: Move) => (m === "yours" ? [] : station.items.filter((i) => i.move === m));
  const elsewhere = (project: string | null | undefined) =>
    project !== station.project && <small>{projectName(project)}</small>;
  // Without a named project only what its Driver instructed stands under the
  // station; its own cards and halt always do.
  const moves = typeof station.project === "string" || station.items.length > 0 ? MOVES : MOVES.slice(0, 1);
  return (
    <div className="rl-rscroll">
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
      {moves.map((m) => (
        <section key={m} aria-label={MOVE_LABEL[m]}>
          <h3 className="rl-sect">
            {MOVE_LABEL[m]} · {station.counts[m]}
          </h3>
          {station.counts[m] === 0 && <p className="rl-empty">Nothing here.</p>}
          {m === "yours" && station.yours.ownHalt && (
            <button type="button" className="rl-rcard" onClick={() => navigate(relaySessionPath(station.sessionId))}>
              {station.title}
              <span>{station.haltWords}</span>
            </button>
          )}
          {m === "yours" && <CardRows cards={station.yours.cards} />}
          {m === "yours" &&
            station.yours.members.map((who) => (
              <button key={memberPath(who)} type="button" className="rl-rcard" onClick={() => navigate(memberPath(who))}>
                {elsewhere(who.project)}
                {who.title}
                <span>{who.reason}</span>
              </button>
            ))}
          {rowsOf(m).map((i) => (
            <button key={i.key} type="button" className="rl-rcard" onClick={() => open(i)}>
              {elsewhere(i.project)}
              {i.ref && <b>{refLabel(i.ref)} </b>}
              {i.title}
              <span>{i.reason}</span>
            </button>
          ))}
        </section>
      ))}
      {typeof station.project !== "string" && (
        <p className="rl-empty">
          {station.project === null
            ? "This Driver's session has no project: only the sessions it instructed stand under it."
            : "Reading its project…"}
        </p>
      )}
    </div>
  );
}

/** The open cards of the tuned Driver and of the sessions under it; each opens in the Queue. */
function Cards({ cards }: { cards: Card[] }) {
  return (
    <div className="rl-rscroll">
      {cards.length === 0 && <p className="rl-empty">No open cards.</p>}
      <CardRows cards={cards} />
    </div>
  );
}

function CardRows({ cards }: { cards: Card[] }) {
  const navigate = useNavigate();
  return (
    <>
      {cards.map((c) => (
        <button
          key={c.choice_id}
          type="button"
          className="rl-rcard"
          onClick={() => navigate(`${RELAY_BASE}/queue?card=${encodeURIComponent(c.choice_id)}`)}
        >
          <small>{KIND_LABEL[cardKind(c)]}</small>
          {cardLine(c)}
        </button>
      ))}
    </>
  );
}
