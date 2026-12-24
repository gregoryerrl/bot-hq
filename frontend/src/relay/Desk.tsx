import { useState } from "react";
import { Link, useNavigate } from "react-router-dom";
import { cardsWords, docsWords } from "../lib/standing";
import { filterItems, type DeskFilter } from "./model";
import { projectTone } from "./pixelArt";
import { RELAY_BASE } from "./shellSetting";
import { Icon } from "./Pixels";
import { Tile } from "./Tile";
import { useDesk, useOpenDocs } from "./useRelayData";
import { Vista } from "./Vista";

/** A project's colour by its place in `list_projects`; no project is dim. */
export function toneOf(projects: string[], project: string | null | undefined) {
  return typeof project === "string" ? projectTone(projects.indexOf(project)) : "var(--dim)";
}

const same = (a: DeskFilter, b: DeskFilter) =>
  a.kind === b.kind && (a.kind !== "project" || (b.kind === "project" && a.project === b.project));

/** The Desk: the vista, and the work items under it. */
export function Desk() {
  const desk = useDesk();
  const docs = useOpenDocs();
  const navigate = useNavigate();
  /** An item's first open card in queue order, if any of its sessions has one. */
  const firstCard = (sessionIds: string[]) => desk.cards.find((c) => sessionIds.includes(c.session_id));
  const [filter, setFilter] = useState<DeskFilter>({ kind: "all" });
  // A project still being read is no filter yet.
  const shownProjects = [...new Set(desk.items.map((i) => i.project))].filter((p) => p !== undefined);
  const filters: [DeskFilter, string][] = [
    [{ kind: "all" }, "All"],
    [{ kind: "yours" }, "Your move"],
    ...shownProjects.map((p): [DeskFilter, string] => [{ kind: "project", project: p }, p ?? "No project"]),
  ];
  const items = filterItems(desk.items, filter);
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
                {f.kind === "project" && <i style={{ background: toneOf(desk.projects, f.project) }} />}
                {label}
              </button>
            ))}
          </div>
          {items.length > 0 ? (
            <div className="rl-tiles">
              {items.map((item) => (
                <Tile
                  key={item.key}
                  item={item}
                  tone={toneOf(desk.projects, item.project)}
                  firstCard={firstCard(item.members.flatMap((m) => (m.kind === "session" ? [m.id] : [])))}
                />
              ))}
            </div>
          ) : (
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
            : "The desk is not shown while a read it needs has no answer. The classic UI reads the same records."}
        </p>
      )}
    </div>
  );
}
