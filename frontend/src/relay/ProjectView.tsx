import { useContext, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Link, Navigate, useLocation, useNavigate } from "react-router-dom";
import { cardsWords, docsWords } from "../lib/standing";
import { Agents } from "./Agents";
import { Conversation } from "./Conversation";
import { HomeContext, useWide } from "./frame";
import { Icon } from "./Pixels";
import { ProjectDoc, ProjectDocs } from "./ProjectDocs";
import { ProjectLibrary } from "./ProjectLibrary";
import { ProjectQueue } from "./Queue";
import { RadioControl, RadioLog, UndrivenControl } from "./RadioControl";
import { RadioWatches } from "./RadioWatches";
import "./project.css";
import { projectAt, projectPath, RELAY_BASE, type Section } from "./shellSetting";
import { DriverRecord, Elsewhere, Moves } from "./Standing";
import type { Station } from "./stations";
import { isWhole, useWorkspace, type Workspace } from "./workspace";

const NAME: Record<Section, string> = {
  driver: "Driver",
  standing: "Standing",
  log: "Log",
  watches: "Watches",
  control: "Control",
  queue: "Queue",
  agents: "Sessions & agents",
  documents: "Documents",
  library: "Library",
};
/** What stands beside the Driver, and has one selector of its own there. */
const BESIDE: Section[] = ["standing", "log", "watches", "control"];
/** The lists that take the same place. */
const LISTS: Section[] = ["queue", "agents", "documents"];
/** What belongs to no project has no Driver and no Library. */
const UNASSIGNED: Section[] = ["standing", ...LISTS, "control"];

/** The project an address names, drawn afresh for each. */
export function ProjectPage() {
  const at = projectAt(useLocation().pathname);
  if (!at) return <Navigate to={RELAY_BASE} replace />;
  return <ProjectView key={at.project ?? "no project"} project={at.project} section={at.section} />;
}

/** Why a project's page shows less than there is, and the way to ask again. */
export function ReadTrouble({ w }: { w: Pick<Workspace, "missing" | "retry"> }) {
  if (w.missing.length === 0) return null;
  return (
    <p role="alert" className="rl-alert rl-trouble">
      No answer from {w.missing.join(", ")}. What is shown can be short or old.{" "}
      <button type="button" className="rl-soft" onClick={w.retry}>
        Try again
      </button>
    </p>
  );
}

/**
 * One project: its Driver, with the one box that writes to it, and its Queue,
 * sessions and agents, documents and Library. Where there is room, what stands
 * beside the Driver or a list is drawn next to the conversation; else one of
 * them at a time. The conversation stays drawn, out of sight and out of the
 * order of focus, while another surface covers it.
 *
 * The Driver is held from the first look: one that takes its place later never
 * gets what was typed for it. The page says so and leads to the new one.
 */
function ProjectView({ project, section }: { project: string | null; section: Section }) {
  const w = useWorkspace();
  const wide = useWide();
  const navigate = useNavigate();
  const { pathname, search } = useLocation();
  const query = new URLSearchParams(search);
  const place = w.list.find((p) => p.project === project) ?? null;
  const here = project === null ? w.rest : (place?.at ?? null);

  const driverId = place?.driverId ?? null;
  const [pinned, setPinned] = useState(driverId);
  if (pinned === null && driverId !== null) setPinned(driverId);
  const last = useRef<Station | null>(null);
  if (place?.driver && place.driver.sessionId === pinned) last.current = place.driver;
  else if (last.current?.sessionId !== pinned) last.current = null;
  const station = last.current;
  const replaced = pinned !== null && driverId !== pinned;
  const closed = !!station && !replaced && !place?.driver;
  const current = replaced || closed ? null : station;
  const stopped = replaced
    ? driverId
      ? "Another Driver has taken this one's place. Nothing more can be sent to this one."
      : "This Driver's session is not open any more. Nothing can be sent to it."
    : closed
      ? "This Driver's session is not open any more. Nothing can be sent to it."
      : null;

  // Where the pane begins: what comes, goes or wraps over it moves it, and an
  // answer can come under a mouse that stands still. Measured before anything
  // else runs after a drawing, and by its own size for what draws by itself.
  const [pane, setPane] = useState<HTMLElement | null>(null);
  const [above, setAbove] = useState("");
  const measure = () => {
    if (!pane) return;
    const { top, left, width } = pane.getBoundingClientRect();
    setAbove([top, left, width].map(Math.round).join(" ") + (wide ? " beside" : ""));
  };
  useLayoutEffect(measure);
  useEffect(() => {
    if (!pane || typeof ResizeObserver === "undefined") return;
    const seen = new ResizeObserver(measure);
    seen.observe(pane);
    return () => seen.disconnect();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pane, wide]);

  if (project !== null && !place) {
    const { data, isError, refetch } = w.registry.read;
    return (
      <div className="rl-project rl-nowhere">
        <HomeLink />
        {data ? (
          <p role="alert" className="rl-alert">
            No project “{project}” is registered.
          </p>
        ) : isError ? (
          <p role="alert" className="rl-alert">
            The projects could not be read.{" "}
            <button type="button" className="rl-soft" onClick={() => void refetch()}>
              Try again
            </button>
          </p>
        ) : (
          <p className="rl-empty">Reading the projects…</p>
        )}
      </div>
    );
  }

  const label = place?.label ?? "No project";
  const path = (to: Section, more?: Record<string, string>) => projectPath(project, to, more);
  const go = (to: Section, more?: Record<string, string>) => navigate(path(to, more));
  const asked: Section = project !== null || UNASSIGNED.includes(section) ? section : "standing";
  const doc = asked === "documents" && query.get("session") && query.get("slug");
  const full = asked === "library" || !!doc;
  const chat = project !== null && !full && (wide || asked === "driver");
  const shown: Section | null = full ? null : asked !== "driver" ? asked : wide ? "standing" : null;

  // As its lists have them: what is another project's now is not counted here.
  const owned = <T extends { session_id: string }>(of: T[] = []) => of.filter((x) => w.owner(x.session_id) === project).length;
  const [cards, docs] = [owned(here?.yours.cards), owned(here?.yours.docs)];
  const counted = (n: number) => (w.missing.length > 0 ? "?" : w.stood ? n : "…");
  const papers = w.docs.items ? `${docs}${w.docs.cut ? "+" : ""}` : w.docs.isError ? "?" : "…";
  const count: Partial<Record<Section, { n: string | number; words: string }>> = {
    queue: { n: counted(cards), words: cardsWords(cards) },
    documents: { n: papers, words: docsWords(docs) },
  };
  const named = (s: Section) => (
    <>
      {NAME[s]}
      {count[s] && (
        <b title={typeof count[s].n === "string" && !/\d/.test(count[s].n) ? "Not read" : count[s].words}>{count[s].n}</b>
      )}
    </>
  );
  const inDriver = asked === "driver" || BESIDE.includes(asked);
  const first: Section = project === null ? "standing" : "driver";
  const tab = (s: Section, on: boolean) => (
    // The one he is at leaves what is open in it alone.
    <Link key={s} to={s === asked && !full ? pathname + search : path(s)} aria-current={on ? "page" : undefined}>
      {named(s)}
    </Link>
  );
  const rest: Section[] = project === null ? ["agents", "documents", "control"] : ["agents", "documents", "library", ...BESIDE];

  /** A pane that is about the Driver itself. */
  const ofDriver = (draw: (s: Station) => ReactNode) =>
    current ? draw(current) : <div className="rl-rscroll"><NoDriver {...{ w, driverId, stopped }} onNew={() => setPinned(driverId)} /></div>;

  return (
    <div className="rl-project">
      <header className="rl-projhead">
        <HomeLink />
        <h1 title={label}>{label}</h1>
        {place && <DriverStands w={w} place={place} />}
        <nav aria-label={`Parts of ${label}`}>
          {tab(first, wide ? inDriver : asked === first)}
          {tab("queue", asked === "queue")}
          {wide ? (
            rest.filter((s) => !BESIDE.includes(s) || project === null).map((s) => tab(s, asked === s))
          ) : (
            <select
              aria-label="More of this project"
              value={rest.includes(asked) ? asked : ""}
              onChange={(e) => go(e.target.value as Section)}
            >
              <option value="" disabled>
                More…
              </option>
              {rest.map((s) => (
                <option key={s} value={s}>
                  {NAME[s]}
                  {count[s] && ` (${count[s].n})`}
                </option>
              ))}
            </select>
          )}
        </nav>
      </header>
      <ReadTrouble w={w} />
      <div className={wide && chat ? "rl-columns" : "rl-onecolumn"}>
        {project !== null && (
          <section className="rl-conversation" aria-label={`Conversation with the Driver of ${label}`} hidden={!chat}>
            {station ? (
              <Conversation
                key={station.sessionId}
                station={station}
                shown={chat}
                stopped={stopped}
                notice={<DriverNotice {...{ w, station, stopped, driverId }} onNew={() => setPinned(driverId)} />}
              />
            ) : (
              <NoDriver {...{ w, driverId, stopped }} onNew={() => setPinned(driverId)} />
            )}
          </section>
        )}
        {shown && (
          <section className="rl-tuned" aria-label={NAME[shown]} ref={setPane}>
            {wide && project !== null && inDriver && (
              <div className="rl-rtabs" role="tablist" aria-label="Beside the Driver">
                {BESIDE.map((s) => (
                  <button key={s} type="button" role="tab" aria-selected={s === shown} onClick={() => s !== shown && go(s)}>
                    {NAME[s]}
                  </button>
                ))}
              </div>
            )}
            {!here ? (
              <p className="rl-empty">
                {!w.stood ? "Reading what stands here…" : isWhole(w) ? "Everything that is open belongs to a project." : "Not fully read."}
              </p>
            ) : !w.stood ? (
              w.reading && <p className="rl-empty">Reading what stands here…</p>
            ) : shown === "standing" ? (
              <div className="rl-rscroll">
                {project === null && <p className="rl-note">What is open and belongs to no registered project.</p>}
                <Moves
                  chatBeside={wide && !!station}
                  owns={(id) => w.owner(id) === project}
                  place={here}
                  station={current}
                  desk={w.desk}
                  now={w.now}
                  onCard={(card) => go("queue", { card })}
                  docs={{ items: w.docs.items, cut: w.docs.cut, failed: w.docs.isError }}
                  onDocs={() => go("documents")}
                  onChat={() => {
                    if (wide && station) document.querySelector<HTMLTextAreaElement>(".rl-project .rl-conversation textarea")?.focus();
                    else go("driver");
                  }}
                  record={current && <DriverRecord station={current} now={w.now} />}
                />
                {current && <Elsewhere w={w} driver={current.sessionId} project={project} />}
              </div>
            ) : shown === "queue" ? (
              <ProjectQueue project={project} place={here} above={above} />
            ) : shown === "agents" ? (
              <Agents project={project} />
            ) : shown === "documents" ? (
              <ProjectDocs project={project} place={here} above={above} />
            ) : shown === "control" && project === null ? (
              <UndrivenControl place={here} above={above} />
            ) : (
              ofDriver((s) =>
                shown === "log" ? (
                  <RadioLog station={s} />
                ) : shown === "watches" ? (
                  <RadioWatches station={s} />
                ) : (
                  <RadioControl station={s} above={above} />
                ),
              )
            )}
          </section>
        )}
        {doc && <ProjectDoc key={`${query.get("session")} ${doc}`} project={project} session={query.get("session")!} slug={doc} />}
        {asked === "library" && project !== null && <ProjectLibrary project={project} />}
      </div>
    </div>
  );
}

/** The way back to the last page that is no project's. */
function HomeLink() {
  const { path, label } = useContext(HomeContext);
  return (
    <Link className="rl-backlink" to={path}>
      <Icon name="back" /> {label === "Desk" ? "Desk" : `Back to ${label}`}
    </Link>
  );
}

function DriverStands({ w, place }: { w: Workspace; place: Parameters<Workspace["stateOf"]>[0] }) {
  const { words, tone } = w.stateOf(place);
  return <span className={`rl-stands rl-stands-${tone}`}>{words}</span>;
}

/** Over the conversation: that this Driver is not the project's any more, and
 *  what stops it, said where it is talked to. */
function DriverNotice({ w, station, stopped, driverId, onNew }: {
  w: Workspace;
  station: Station;
  stopped: string | null;
  driverId: string | null;
  onNew: () => void;
}) {
  // Why nothing can be sent stands at the box; here is the way on.
  if (stopped)
    return driverId && driverId !== station.sessionId ? (
      <p role="alert" className="rl-alert rl-trouble">
        This project has a new Driver.{" "}
        <button type="button" className="rl-soft" onClick={onNew}>
          Open the new Driver
        </button>
      </p>
    ) : null;
  const wrong = w.critical.rows.filter((r) => r.of.includes(station.sessionId) && r.step?.kind !== "card");
  return wrong.map((r) => (
    <p key={r.key} className={r.counted ? "rl-alert rl-trouble" : "rl-note rl-trouble"} role={r.counted ? "alert" : undefined}>
      {r.what.charAt(0).toUpperCase() + r.what.slice(1)}
    </p>
  ));
}

/** What stands where a Driver would, while there is none to draw. */
function NoDriver({ w, driverId, stopped, onNew }: { w: Workspace; driverId: string | null; stopped: string | null; onNew: () => void }) {
  if (stopped && driverId)
    return (
      <p className="rl-empty">
        Another Driver has taken the place of the one you were at.{" "}
        <button type="button" className="rl-soft" onClick={onNew}>
          Open the new Driver
        </button>
      </p>
    );
  return (
    <p className="rl-empty">
      {driverId === null && w.registry.read.data
        ? "bot-hq has no Driver for this project yet. It makes one by itself."
        : w.reading
          ? "Reading its Driver…"
          : w.missing.length > 0
            ? "Its Driver could not be read."
            : "Its Driver's session is not open."}
    </p>
  );
}
