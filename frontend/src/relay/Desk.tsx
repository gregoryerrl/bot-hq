import { useEffect, type ReactNode } from "react";
import { Link, useNavigate } from "react-router-dom";
import { create } from "zustand";
import { cardsWords, docsWords, haltStanding } from "../lib/standing";
import { parseUtcMs } from "../lib/time";
import { CardWhat } from "./CardRow";
import { cardRow } from "./cards";
import { CriticalStrip } from "./CriticalStrip";
import { filterItems, type DeskFilter, type WorkItem } from "./model";
import { projectTones } from "./pixelArt";
import { RELAY_BASE, relayCardPath, relayChatPath, relayStationDocPath } from "./shellSetting";
import { Icon } from "./Pixels";
import { Tile } from "./Tile";
import { STATION_DOCS_MAX, useCritical, useDesk, useOpenDocs, useStationDocs, useTaskDrivers } from "./useRelayData";
import { Vista } from "./Vista";

const same = (a: DeskFilter, b: DeskFilter) =>
  a.kind === b.kind && (a.kind !== "project" || (b.kind === "project" && a.project === b.project));

const ALL: DeskFilter = { kind: "all" };

const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** The Desk's filter, for as long as bot-hq runs: the user leaves the Desk for
 *  a card or a session and comes back to what they were looking through. */
export const useDeskFilter = create<{ kept: DeskFilter; keep: (f: DeskFilter) => void }>((set) => ({
  kept: ALL,
  keep: (kept) => set({ kept }),
}));

interface OwedRow {
  key: string;
  title: string;
  what: ReactNode;
  line: string;
  to: string;
}

/** What waits on the user from the Drivers themselves, a row each. */
function OfDrivers({ label, rows }: { label: string; rows: OwedRow[] }) {
  if (rows.length === 0) return null;
  return (
    <ul className="rl-deskowed" aria-label={label}>
      {rows.map((r) => (
        <li key={r.key}>
          <Link to={r.to}>
            <small>
              {r.title} · {r.what}
            </small>
            <span className="rl-clamp2">{r.line}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

/** The Desk: the vista, and the work items under it. */
export function Desk() {
  const desk = useDesk();
  const critical = useCritical(desk);
  const docs = useOpenDocs();
  const forYou = useStationDocs();
  const taskDriver = useTaskDrivers();
  const said = [...desk.said].sort((a, b) => parseUtcMs(b.said_at!) - parseUtcMs(a.said_at!));
  const navigate = useNavigate();
  /** The open cards of an item's sessions, in queue order. */
  const cardsIn = (ids: string[]) => desk.cards.filter((c) => ids.includes(c.session_id));
  const { kept, keep } = useDeskFilter();
  // A project still being read is no filter yet.
  const shownProjects = [...new Set(desk.items.map((i) => i.project))].filter((p) => p !== undefined);
  // One whose last item left the Desk has no button to be seen, or let go, by:
  // it is let go for good, not taken up again when the project comes back.
  const left = kept.kind === "project" && !shownProjects.some((p) => p === kept.project);
  const filter = left ? ALL : kept;
  const letGo = left && desk.reads.state === "ready";
  useEffect(() => {
    if (letGo) keep(ALL);
  }, [letGo, keep]);
  const tones = projectTones(desk.projects, shownProjects.filter((p) => p !== null));
  /** A project's colour here; no project is dim. */
  const toneOf = (project: string | null | undefined) => (project ? tones[project] : "var(--dim)");
  const filters: [DeskFilter, string][] = [
    [ALL, "All"],
    [{ kind: "yours" }, "Your move"],
    ...shownProjects.map((p): [DeskFilter, string] => [{ kind: "project", project: p }, p ?? "No project"]),
  ];
  const idsOf = (item: WorkItem) => item.members.flatMap((m) => (m.kind === "session" ? [m.id] : []));
  /** The open documents for the user of these sessions, the newest first. */
  const docsIn = (ids: string[]) => (forYou.items ?? []).filter((d) => ids.includes(d.session_id));
  const items = filterItems(desk.items, filter, (i) => docsIn(idsOf(i)).length > 0);
  // A Driver is a station, not a tile: what itself waits on the user is counted
  // in the headline and named here, by its cards or else its halt, and by its
  // documents.
  const asked = (id: string, title: string): OwedRow[] => {
    const own = cardsIn([id]);
    if (own.length > 0)
      return own.map((c) => ({
        key: c.choice_id,
        title,
        what: <CardWhat card={c} />,
        line: cardRow(c).line,
        to: relayCardPath(c.choice_id),
      }));
    if (haltStanding(desk.needs[id], true) !== "yours") return [];
    return [{ key: id, title, what: "Halted", line: "Your move, in its chat", to: relayChatPath(id) }];
  };
  const drivers =
    filter.kind !== "project"
      ? desk.controllers.map(({ session_id: id }) => ({ id, title: desk.sessions.find((s) => s.id === id)?.title ?? id }))
      : [];
  // A document holds nothing up: none stands above anything that is asked, its
  // own Driver's, another's or a work item's.
  const owed = drivers.flatMap(({ id, title }) => asked(id, title));
  const documents = filter.kind !== "yours" ? [] : drivers.flatMap(({ id, title }) => {
    const own = docsIn([id]);
    return own.length > 0
      ? [{ key: id, title, what: docsWords(own.length), line: own[0].slug, to: relayStationDocPath(own[0].id) }]
      : [];
  });
  const count = (of: WorkItem[], kind: "session" | "task") => of.flatMap((i) => i.members).filter((m) => m.kind === kind).length;
  const tasks = count(desk.items, "task");
  const sessions = count(desk.items, "session");
  return (
    <div className="rl-desk">
      <Vista waiting={desk.waiting} reads={desk.reads}>
        {desk.reads.state === "ready" && (
          <button type="button" className="rl-solid" onClick={() => navigate(`${RELAY_BASE}/queue`)}>
            {desk.cards.length > 0 ? `Queue · ${cardsWords(desk.cards.length)}` : "Queue · no open card"} <Icon name="arrow" />
          </button>
        )}
        {!!docs.count && (
          <Link to={`${RELAY_BASE}/day`} className="rl-vlink">
            {docsWords(docs.count)}
          </Link>
        )}
      </Vista>
      <CriticalStrip critical={critical} />
      {desk.reads.state === "ready" ? (
        <>
          <div className="rl-deskbar">
            <h2>Work items</h2>
            {filters.map(([f, label]) => (
              <button
                key={label + (f.kind === "project" ? "|p" : "")}
                type="button"
                aria-pressed={same(f, filter)}
                onClick={() => keep(f)}
              >
                {f.kind === "project" && <i style={{ background: toneOf(f.project) }} />}
                {label}
              </button>
            ))}
          </div>
          <OfDrivers label="Asked by your Drivers" rows={owed} />
          {items.length > 0 ? (
            <div className="rl-tiles">
              {items.map((item) => {
                const ids = idsOf(item);
                return (
                  <Tile
                    key={item.key}
                    item={item}
                    tone={toneOf(item.project)}
                    cards={cardsIn(ids)}
                    docs={docsIn(ids)}
                    forDocs={filter.kind === "yours"}
                    // The newest first.
                    said={said.find((d) => ids.includes(d.session_id))}
                    taskDriver={item.members
                      .map((m) => (m.kind === "task" ? taskDriver(m.project, m.id)?.title : undefined))
                      .find(Boolean)}
                  />
                );
              })}
            </div>
          ) : owed.length + documents.length > 0 ? null : (
            <p className="rl-empty">
              {desk.items.length === 0 ? "No open sessions or running tasks." : "Nothing here under this filter."}
            </p>
          )}
          <OfDrivers label="Documents of your Drivers" rows={documents} />
          {filter.kind === "yours" && (!forYou.items || forYou.cut) && (
            // The headline counts every document; this filter looks for whose.
            <p className="rl-note">
              {forYou.cut
                ? `Only the ${STATION_DOCS_MAX} documents written last are looked through here; Day lists every one.`
                : forYou.failed
                  ? "The documents for you could not be read: what has one may be missing here."
                  : "Reading the documents for you…"}
            </p>
          )}
          <div className="rl-deskbase">
            <span>
              {filter.kind === "all"
                ? `${plural(sessions, "session")} + ${plural(desk.controllers.length, "Driver")} · ${plural(tasks, "task")} started or held`
                : `Under this filter: ${count(items, "session")} of ${plural(sessions, "session")} · ${count(items, "task")} of ${plural(tasks, "task")} started or held`}
            </span>
          </div>
        </>
      ) : (
        // A missing read is not an empty one: without the Driver read a Driver
        // would sit on the Desk, without the tray every tile would read as
        // watched. Nothing is drawn from partial reads.
        <p className="rl-empty">
          {desk.reads.state === "loading"
            ? "Reading the desk…"
            : "The desk is not shown while a read it needs has no answer. The classic interface (Settings, Interface) reads the same records."}
        </p>
      )}
    </div>
  );
}
