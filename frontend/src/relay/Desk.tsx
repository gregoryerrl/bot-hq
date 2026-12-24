import { useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { cardsWords, docsWords, haltStanding } from "../lib/standing";
import { parseUtcMs } from "../lib/time";
import { cardRow } from "./cards";
import { CriticalLine } from "./CriticalStrip";
import { filterItems, type DeskFilter } from "./model";
import { projectTones } from "./pixelArt";
import { RELAY_BASE, relayCardPath, relayChatPath } from "./shellSetting";
import { Icon } from "./Pixels";
import { Tile } from "./Tile";
import { useCritical, useDesk, useOpenDocs, useStationDocs } from "./useRelayData";
import { Vista } from "./Vista";

const same = (a: DeskFilter, b: DeskFilter) =>
  a.kind === b.kind && (a.kind !== "project" || (b.kind === "project" && a.project === b.project));

/** The Desk: the vista, and the work items under it. */
export function Desk() {
  const desk = useDesk();
  const critical = useCritical(desk);
  const docs = useOpenDocs();
  const forYou = useStationDocs();
  const said = [...desk.said].sort((a, b) => parseUtcMs(b.said_at!) - parseUtcMs(a.said_at!));
  const navigate = useNavigate();
  /** An item's first open card in queue order, if any of its sessions has one. */
  const firstCard = (sessionIds: string[]) => desk.cards.find((c) => sessionIds.includes(c.session_id));
  const [filter, setFilter] = useState<DeskFilter>({ kind: "all" });
  // A project still being read is no filter yet.
  const shownProjects = [...new Set(desk.items.map((i) => i.project))].filter((p) => p !== undefined);
  const tones = projectTones(desk.projects, shownProjects.filter((p) => p !== null));
  /** A project's colour here; no project is dim. */
  const toneOf = (project: string | null | undefined) => (project ? tones[project] : "var(--dim)");
  const filters: [DeskFilter, string][] = [
    [{ kind: "all" }, "All"],
    [{ kind: "yours" }, "Your move"],
    ...shownProjects.map((p): [DeskFilter, string] => [{ kind: "project", project: p }, p ?? "No project"]),
  ];
  const items = filterItems(desk.items, filter);
  // A Driver is a station, not a tile: what itself waits on the user is counted
  // in the headline and named here, by its cards or else its halt.
  const ofDrivers = desk.controllers.flatMap(({ session_id: id }) => {
    const title = desk.sessions.find((s) => s.id === id)?.title ?? id;
    const own = desk.cards.filter((c) => c.session_id === id);
    if (own.length > 0) return own.map((c) => ({ key: c.choice_id, title, ...cardRow(c), to: relayCardPath(c.choice_id) }));
    if (haltStanding(desk.needs[id], true) !== "yours") return [];
    return [{ key: id, title, what: "Halted", line: "Your move, in its chat", to: relayChatPath(id) }];
  });
  const owed = filter.kind === "yours" ? ofDrivers : [];
  const tasks = desk.items.flatMap((i) => i.members).filter((m) => m.kind === "task").length;
  const sessions = desk.items.flatMap((i) => i.members).length - tasks;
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
      <CriticalLine critical={critical} />
      {desk.reads.state === "ready" ? (
        <>
          <div className="rl-deskbar">
            <h2>Work items</h2>
            {filters.map(([f, label]) => (
              <button
                key={label + (f.kind === "project" ? "|p" : "")}
                type="button"
                aria-pressed={same(f, filter)}
                onClick={() => setFilter(f)}
              >
                {f.kind === "project" && <i style={{ background: toneOf(f.project) }} />}
                {label}
              </button>
            ))}
          </div>
          {owed.length > 0 && (
            <ul className="rl-deskowed" aria-label="Asked by your Drivers">
              {owed.map((o) => (
                <li key={o.key}>
                  <Link to={o.to}>
                    <small>
                      {o.title} · {o.what}
                    </small>
                    <span className="rl-clamp2">{o.line}</span>
                  </Link>
                </li>
              ))}
            </ul>
          )}
          {items.length > 0 ? (
            <div className="rl-tiles">
              {items.map((item) => {
                const ids = item.members.flatMap((m) => (m.kind === "session" ? [m.id] : []));
                return (
                  <Tile
                    key={item.key}
                    item={item}
                    tone={toneOf(item.project)}
                    firstCard={firstCard(ids)}
                    // Both lists: the newest first.
                    doc={forYou.items?.find((d) => ids.includes(d.session_id))}
                    said={said.find((d) => ids.includes(d.session_id))}
                  />
                );
              })}
            </div>
          ) : owed.length > 0 ? null : (
            <p className="rl-empty">
              {desk.items.length === 0 ? "No open sessions or running tasks." : "Nothing here under this filter."}
            </p>
          )}
          <div className="rl-deskbase">
            <span>
              {sessions} session{sessions === 1 ? "" : "s"} + {desk.controllers.length} Driver
              {desk.controllers.length === 1 ? "" : "s"} · {tasks} task{tasks === 1 ? "" : "s"} started or held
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
