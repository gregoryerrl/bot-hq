import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState, type FocusEvent } from "react";
import { Link, useSearchParams } from "react-router-dom";
import { RegisterProjectModal } from "../app/ContextLibraryRegisterModal";
import { cn } from "../lib/cn";
import { OnlyYouMark } from "./CardRow";
import { CriticalStrip, STEP_PATH } from "./CriticalStrip";
import "./desk.css";
import {
  deskCards,
  heldOrder,
  orderOf,
  showOf,
  standsUnder,
  waitParts,
  waitsOver,
  WAIT_WORDS,
  type DeskCard,
  type DeskLink,
  type DeskOrder,
  type Need,
  type Show,
} from "./deskCards";
import { ReadTrouble } from "./ProjectView";
import { projectPath, RELAY_BASE, relaySessionPath } from "./shellSetting";
import { When } from "./When";
import { useWorkspace, type Workspace } from "./workspace";

const NEED: Record<Need, string> = {
  critical: "Critical", waiting: "Waiting for you", working: "Working", unknown: "Nothing known to wait", quiet: "Quiet",
};

const deskPath = (show: Show | null, name: string) => {
  const query = new URLSearchParams({ ...(show && { show }), ...(name && { name }) }).toString();
  return `${RELAY_BASE}${query && `?${query}`}`;
};

/** The project opened last from the Desk: the focus is there on the way back. */
let opened: string | null = null;

/**
 * The Desk: every registered project, one card each, in the group of its
 * highest need. It leads to what waits and answers nothing. `?show=` keeps it
 * to one kind of what waits, `?name=` to a name.
 */
export function Desk() {
  const w = useWorkspace();
  const client = useQueryClient();
  const [params, setParams] = useSearchParams();
  const show = showOf(params.get("show"));
  const name = params.get("name") ?? "";
  const [registering, setRegistering] = useState(false);
  const [registered, setRegistered] = useState<string | null>(null);
  const cards = deskCards({ ...w, critical: w.critical.rows });
  const cardOf = (id: string) => cards.find((c) => c.id === id);
  const { order, hold } = useHeldOrder(orderOf(cards.filter((c) => standsUnder(c, show, name))), `${show} ${name}`, (id) => !!cardOf(id));
  // By its cards as they are now: an order that is held can keep one where it
  // stood before it was read, or before it was not.
  const headOf = (need: Need, ids: string[]) =>
    NEED[need !== "unknown" && need !== "quiet" ? need : ids.some((id) => cardOf(id)?.need === "unknown") ? "unknown" : "quiet"];
  const list = useRef<HTMLDivElement>(null);
  const drawn = order.some(([, ids]) => ids.length > 0);

  // Back from a project: its card has the focus again, and holds nothing by it.
  const returning = useRef(opened);
  useEffect(() => {
    if (returning.current === null || !drawn) return;
    const links = [...(list.current?.querySelectorAll<HTMLElement>("[data-rl-item]") ?? [])];
    if (document.activeElement === document.body) links.find((el) => el.dataset.rlItem === returning.current)?.focus({ preventScroll: true });
    returning.current = null;
  }, [drawn]);

  const { data, isError } = w.registry.read;
  return (
    <div className="rl-projects">
      <CriticalStrip critical={w.critical} />
      <Waiting w={w} show={show} name={name} />
      <ReadTrouble w={w} />
      <Unplaced w={w} />
      <div className="rl-deskhead">
        <Link to={RELAY_BASE} aria-current={show === null && !name ? "page" : undefined}>
          All projects{data && ` (${w.registry.projects.length})`}
        </Link>
        <input
          type="search"
          className="rl-input"
          aria-label="Find a project by its name"
          placeholder="Project name…"
          value={name}
          onChange={(e) => {
            const next = new URLSearchParams(params);
            if (e.target.value) next.set("name", e.target.value);
            else next.delete("name");
            setParams(next, { replace: true });
          }}
        />
        <button type="button" className="rl-soft" onClick={() => setRegistering(true)}>
          Register a project
        </button>
      </div>
      {registered && (
        <p role="status" className="rl-note">
          “{registered}” is registered.
        </p>
      )}
      <div ref={list} className="rl-needs" {...hold(returning)}>
        {order.map(
          ([need, ids]) =>
            ids.length > 0 && (
              <section key={need} aria-label={`Projects: ${headOf(need, ids)}`}>
                <h2 className="rl-sect">
                  {headOf(need, ids)} · {ids.length}
                </h2>
                <ul className={cn("rl-pcards", (need === "unknown" || need === "quiet") && "rl-pquiet")}>
                  {ids.map((id) => (
                    <ProjectCard key={id} card={cardOf(id)!} sessions={show === "sessions"} />
                  ))}
                </ul>
              </section>
            ),
        )}
      </div>
      {!drawn && !isError && (
        <p className="rl-empty">
          {!data
            ? "Reading the projects…"
            : cards.length === 0
              ? "No project is registered yet."
              : w.stood
                ? "No project here under this filter."
                : "Reading what waits…"}
        </p>
      )}
      <div className="rl-skin rl-over">
        <RegisterProjectModal
          open={registering}
          onClose={() => setRegistering(false)}
          onRegistered={(project) => {
            setRegistered(project);
            void client.invalidateQueries({ queryKey: ["list_projects"] });
          }}
        />
      </div>
    </div>
  );
}

/** What waits over every project, each part a filter of the projects. */
function Waiting({ w, show, name }: { w: Workspace; show: Show | null; name: string }) {
  const parts = waitParts(waitsOver(w, { cards: w.desk.cards, docs: w.docs.items ?? [] }));
  const whole = w.stood && !w.reading && w.missing.length === 0;
  return (
    <nav className="rl-waitline" aria-label="What waits for you">
      <Link to={deskPath("waiting", name)} aria-current={show === "waiting" ? "page" : undefined}>
        Waiting for you
      </Link>
      {parts.map(([kind, n]) => (
        <Link key={kind} to={deskPath(show === kind ? null : kind, name)} aria-current={show === kind ? "page" : undefined}>
          {WAIT_WORDS[kind](n)}
        </Link>
      ))}
      {!whole && <span>{w.missing.length > 0 ? "not fully read" : "reading…"}</span>}
      {whole && parts.length === 0 && <span>Nothing</span>}
    </nav>
  );
}

/** Sessions whose project gave no answer: they are in no card, and are not
 *  called unassigned. */
function Unplaced({ w }: { w: Workspace }) {
  const sessions = w.unread.filter((m) => m.kind === "session");
  if (sessions.length === 0 || w.reading) return null;
  return (
    <p role="alert" className="rl-alert rl-trouble">
      Whose {sessions.length === 1 ? "this session is" : "these sessions are"} could not be read:{" "}
      {sessions.map((m, i) => (
        <span key={m.id}>
          {i > 0 && ", "}
          <Link to={relaySessionPath(m.id)}>{m.title || "Untitled session"}</Link>
          {m.cards > 0 && ` (${WAIT_WORDS.cards(m.cards)})`}
        </span>
      ))}
    </p>
  );
}

function ProjectCard({ card, sessions }: { card: DeskCard; sessions: boolean }) {
  const { id, project, label, state, critical, links, atWork, saidAt } = card;
  const stands = useId();
  return (
    <li>
      <article className={cn("rl-pcard", `rl-p${card.need}`)} aria-label={label}>
        <h3>
          {/* The whole head is the way in, called by the project's name. */}
          <Link
            className="rl-phead"
            to={projectPath(project)}
            aria-label={label}
            aria-describedby={stands}
            data-rl-item={id}
            onClick={() => (opened = id)}
          >
            <b title={label}>{label}</b>
            <span id={stands} className={cn("rl-stands", state && `rl-stands-${state.tone}`)}>
              {state ? state.words : "In no registered project"}
            </span>
          </Link>
        </h3>
        {critical.map((r) => {
          const what = <span className="rl-clamp2">{r.what.charAt(0).toUpperCase() + r.what.slice(1)}</span>;
          return (
            <p key={r.key} className="rl-pcrit" title={r.what}>
              {r.step ? <Link to={STEP_PATH[r.step.kind](r.step.id)}>{what}</Link> : what}
            </p>
          );
        })}
        {links.length > 0 && <Ways of={links} label={`What waits in ${label}`} />}
        {sessions && <Ways of={card.sessions} label={`Sessions of ${label}`} />}
        {card.need === "working" && !sessions && (atWork > 0 || saidAt) && (
          <p className="rl-pwork">
            {atWork > 0 && `${atWork} at work`}
            {atWork > 0 && saidAt && " · "}
            {saidAt && (
              <>
                its Driver wrote <When at={saidAt} age />
              </>
            )}
          </p>
        )}
      </article>
    </li>
  );
}

function Ways({ of, label }: { of: DeskLink[]; label: string }) {
  return (
    <p className="rl-pways" role="group" aria-label={label}>
      {of.map((l) => (
        <Link key={l.kind} to={l.to}>
          {l.words}
          {l.urgent && <b className="rl-purgent"> · {l.urgent}</b>}
          {l.only && (
            <>
              {" · "}
              <OnlyYouMark words={l.only} />
            </>
          )}
        </Link>
      ))}
    </p>
  );
}

/** The order the cards are drawn in. While the pointer is over them or one has
 *  the focus, none moves from under the hand: the order is made anew after. */
function useHeldOrder(now: DeskOrder, of: string, is: (id: string) => boolean) {
  const [pointer, setPointer] = useState(false);
  const [focus, setFocus] = useState(false);
  const last = useRef<{ of: string; order: DeskOrder } | null>(null);
  const before = last.current;
  const order = (pointer || focus) && before?.of === of ? heldOrder(before.order, now, is) : now;
  last.current = { of, order };
  return {
    order,
    /** `returning`: the focus that the page itself gives holds nothing. */
    hold: (returning: { current: string | null }) => ({
      onPointerEnter: () => setPointer(true),
      onPointerLeave: () => setPointer(false),
      onFocus: () => returning.current === null && setFocus(true),
      onBlur: (e: FocusEvent) => !e.currentTarget.contains(e.relatedTarget) && setFocus(false),
    }),
  };
}
