import { useEffect, useRef, useState } from "react";
import { Link, NavLink, useLocation, useNavigate } from "react-router-dom";
import { cn } from "../lib/cn";
import { WAIT_WORDS, waitParts, waitsOver } from "./deskCards";
import { Icon, Sprite } from "./Pixels";
import { DAY_PATH, HOSTED_BASE, RELAY_BASE } from "./shellSetting";
import { useWorkspace } from "./workspace";

/** The classic pages Relay hosts unchanged. The Library is the whole one: a
 *  project's own stands in that project. */
const HOSTED = [
  ["", "Every session", "list"],
  ["/projects", "Planner", "plan"],
  ["/cl", "The whole Library", "book"],
  ["/plugins", "Plugins", "plug"],
] as const;

/**
 * Relay's top bar: what is over every project. What waits for the user is said
 * by its kinds, never as one number, and leads to the Desk kept to it. What a
 * project has of its own stands in that project.
 */
export function TopBar({
  calm,
  onCalm,
  onHelp,
  settingsPath,
  settingsOpen,
}: {
  settingsOpen: boolean;
  /** Relay's Settings page, at the tab last open there. */
  settingsPath: string;
  calm: boolean;
  onCalm: () => void;
  onHelp: () => void;
}) {
  const navigate = useNavigate();
  const w = useWorkspace();
  const { pathname, search } = useLocation();
  const desk = pathname === RELAY_BASE;
  const waiting = desk && new URLSearchParams(search).get("show") === "waiting";
  const parts = waitParts(waitsOver(w, { cards: w.desk.cards, docs: w.docs.items ?? [] })).map(([kind, n]) => WAIT_WORDS[kind](n));
  const unsure = w.missing.length > 0 ? "not fully read" : w.stood && !w.reading ? null : "reading…";
  const words = [...parts, ...(unsure ? [unsure] : [])].join(" · ");
  return (
    <header className="rl-top">
      <button type="button" className="rl-nav rl-logo" onClick={() => navigate(RELAY_BASE)}>
        <Sprite shell={0} />
        bot-hq
      </button>
      <nav aria-label="Relay pages">
        <Link to={RELAY_BASE} className="rl-nav" aria-current={desk && !waiting ? "page" : undefined}>
          <Icon name="desk" />
          Desk
        </Link>
        <Link
          to={`${RELAY_BASE}?show=waiting`}
          className="rl-nav rl-waits"
          title={words || "Nothing waits for you"}
          aria-label={`Waiting for you: ${words || "nothing"}`}
          aria-current={waiting ? "page" : undefined}
        >
          <Icon name="queue" />
          <span>Waiting for you</span>
          {words && <b className={cn(parts.length === 0 && "rl-unsure")}>{words}</b>}
        </Link>
        <NavLink to={DAY_PATH} className="rl-nav">
          <Icon name="day" />
          Day
        </NavLink>
        <NavLink to={`${RELAY_BASE}/records`} className="rl-nav">
          <Icon name="records" />
          Records
        </NavLink>
      </nav>
      <span className="rl-topsp" />
      <button type="button" className="rl-nav" aria-current={settingsOpen ? "page" : undefined} onClick={() => navigate(settingsPath)}>
        <Icon name="tune" />
        Settings
      </button>
      <More calm={calm} onCalm={onCalm} onHelp={onHelp} />
    </header>
  );
}

/** What is used less: closed by Escape, by a step elsewhere, and by a page that
 *  it opens. */
function More({ calm, onCalm, onHelp }: { calm: boolean; onCalm: () => void; onHelp: () => void }) {
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const { pathname } = useLocation();
  useEffect(() => setOpen(false), [pathname]);
  useEffect(() => {
    if (!open) return;
    const away = (event: Event) => {
      if (!box.current?.contains(event.target as Node)) setOpen(false);
    };
    window.addEventListener("pointerdown", away);
    window.addEventListener("focusin", away);
    return () => {
      window.removeEventListener("pointerdown", away);
      window.removeEventListener("focusin", away);
    };
  }, [open]);
  return (
    <div
      className="rl-more"
      ref={box}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || !open) return;
        event.preventDefault();
        setOpen(false);
        button.current?.focus();
      }}
    >
      <button type="button" ref={button} className="rl-nav" aria-expanded={open} onClick={() => setOpen(!open)}>
        More
      </button>
      {open && (
        <div className="rl-morelist" role="group" aria-label="More">
          <button type="button" className="rl-nav" aria-pressed={calm} onClick={onCalm}>
            <Icon name="calm" />
            Calm motion
          </button>
          <button
            type="button"
            className="rl-nav"
            onClick={() => {
              setOpen(false);
              onHelp();
            }}
          >
            <Icon name="keys" />
            Keyboard map
          </button>
          {HOSTED.map(([path, label, icon]) => (
            <NavLink key={label} to={`${HOSTED_BASE}${path}`} end={path === ""} className="rl-nav">
              <Icon name={icon} />
              {label}
            </NavLink>
          ))}
        </div>
      )}
    </div>
  );
}
