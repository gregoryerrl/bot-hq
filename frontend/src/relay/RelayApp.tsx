import { useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { Navigate, Outlet, useLocation, useNavigate, useRoutes, type RouteObject } from "react-router-dom";
import { Dashboard } from "../app/Dashboard";
import { HostedInRelay } from "../hooks/useHostedInRelay";
import { cn } from "../lib/cn";
import { DESK, OriginContext, originOf } from "./BackLink";
import { Desk } from "./Desk";
import { byHand } from "./byHand";
import { Find } from "./Find";
import { KeyHelp } from "./KeyHelp";
import { keyAction, step } from "./keys";
import { Queue } from "./Queue";
import { Agents } from "./Agents";
import { Day } from "./Day";
import { Radio, useRadio } from "./Radio";
import { NO_DRIVER } from "./stations";
import { Records } from "./Records";
import { SessionPage } from "./SessionPage";
import { RelayTask } from "./RelayTask";
import { RelaySettings } from "./RelaySettings";
import "./relay.css";
import { HOSTED_BASE, RELAY_BASE, relaySessionPath } from "./shellSetting";
import { Ticker, useTickerFeed } from "./Ticker";
import { TopBar } from "./TopBar";

function watchWindow(change: () => void) {
  window.addEventListener("resize", change);
  return () => window.removeEventListener("resize", change);
}

// Room for the reading column, its margins and the full station controls.
const fitsChat = () => window.innerWidth >= 1100 && window.innerHeight >= 600;

const SETTINGS_PATH = `${RELAY_BASE}/settings`;

/** A hosted classic page takes Relay's palette (`rl-skin`: its colours, nothing
 *  of its markup), and gets the pane's height, as the classic shell's `main`
 *  gives it. It is told it is hosted, so a halt reads there as it does on
 *  Relay's own pages. */
function Hosted() {
  return (
    <HostedInRelay.Provider value={true}>
      <div className="rl-hosted rl-skin">
        <Outlet />
      </div>
    </HostedInRelay.Provider>
  );
}

/**
 * The Relay shell's frame and its pages (relative to `/relay`). The hosted
 * classic pages are the classic route table's own children, under `classic`,
 * imported unchanged.
 */
export default function RelayApp({ classicPages }: { classicPages: RouteObject[] }) {
  const [calm, setCalm] = useState(false);
  const [help, setHelp] = useState(false);
  // "+ Session": the New session dialog, over the page he is on, for the
  // project of the station that is tuned in when it is opened.
  const tuned = useRef<string | null>(null);
  const onTuned = useCallback((project: string | null) => void (tuned.current = project), []);
  const [creating, setCreating] = useState<{ project: string | null } | null>(null);
  const closeCreating = useCallback(() => setCreating(null), []);
  // Find in record, over the page he is on.
  const [finding, setFinding] = useState(false);
  // It keeps his question for him: a script that opens it gets a new one, empty.
  const [findOf, setFindOf] = useState(0);
  // One that is open already stays as it is.
  const openFind = useCallback(
    (event: Event) => {
      if (finding) return;
      if (!byHand(event)) setFindOf((n) => n + 1);
      setFinding(true);
    },
    [finding],
  );
  const closeFind = useCallback(() => setFinding(false), []);
  const navigate = useNavigate();
  const { pathname, search } = useLocation();
  const hosted = pathname.startsWith(HOSTED_BASE);
  useTickerFeed();

  const canExpand = useSyncExternalStore(watchWindow, fitsChat) && pathname === RELAY_BASE;
  const expanded = useRadio((s) => s.expanded && !s.lost && !!s.tuned && s.tuned !== NO_DRIVER) && canExpand;
  const deskTop = useRef(0);
  const scroller = useRef<HTMLDivElement>(null);
  const expand = (value: boolean) => {
    if (value) deskTop.current = scroller.current?.scrollTop ?? 0;
    const { pane, cardId } = useRadio.getState();
    // A card or document already being read stays beside the conversation.
    const keep = pane === "standing" || pane === "docs" || (pane === "cards" && cardId !== null);
    useRadio.setState({ expanded: value, pane: value && !keep ? "chat" : pane });
  };

  // Other pages start at the top. A Desk behind an expanded conversation
  // stays mounted, out of both keyboard navigation and the accessibility tree.
  useLayoutEffect(() => {
    if (scroller.current) scroller.current.scrollTop = pathname === RELAY_BASE && expanded ? deskTop.current : 0;
  }, [pathname]);
  const wasExpanded = useRef(false);
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    el.inert = expanded;
    if (wasExpanded.current && !expanded && pathname === RELAY_BASE) el.scrollTop = deskTop.current;
    wasExpanded.current = expanded;
  }, [expanded, pathname]);

  // The page a session or a task was opened from: its way back. Set while
  // drawing, so the page that opens reads it at once.
  const origin = useRef(DESK);
  origin.current = originOf(pathname, search) ?? origin.current;

  // The top bar's Settings opens the tab last open there (`?tab=`).
  const [settingsPath, setSettingsPath] = useState(SETTINGS_PATH);
  useEffect(() => {
    const tab = pathname === SETTINGS_PATH ? new URLSearchParams(search).get("tab") : null;
    if (tab) setSettingsPath(`${SETTINGS_PATH}?tab=${encodeURIComponent(tab)}`);
  }, [pathname, search]);

  // The keyboard map (`keys.ts`). Page-wide keys never decide a card: A/X and
  // 1–9 are the focused Queue card's own.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      // An open dialog keeps its keys, as a hosted page does.
      const action = keyAction(e, hosted || !!creating || finding);
      if (!action) return;
      if (action === "escape") {
        if (help) {
          e.preventDefault();
          setHelp(false);
        }
        return;
      }
      e.preventDefault();
      if (action === "desk") navigate(RELAY_BASE);
      else if (action === "queue") navigate(`${RELAY_BASE}/queue`);
      else if (action === "agents") navigate(`${RELAY_BASE}/agents`);
      else if (action === "day") navigate(`${RELAY_BASE}/day`);
      else if (action === "records") navigate(`${RELAY_BASE}/records`);
      else if (action === "find") {
        setHelp(false);
        openFind(e);
      } else if (action === "help") setHelp((h) => !h);
      else {
        const items = [...document.querySelectorAll<HTMLElement>(".relay [data-rl-item]")].filter((el) => !el.closest('[aria-hidden="true"]'));
        const now = document.activeElement;
        const current = now instanceof HTMLElement && items.includes(now) ? now : null;
        step(items, current, action === "next" ? 1 : -1)?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [hosted, help, creating, finding, openFind, navigate]);
  const page = useRoutes([
    { index: true, element: <Desk /> },
    { path: "queue", element: <Queue /> },
    { path: "agents", element: <Agents /> },
    { path: "day", element: <Day /> },
    { path: "records", element: <Records onFind={openFind} /> },
    { path: "sessions/:sessionId", element: <SessionPage /> },
    { path: "tasks/:project/:task", element: <RelayTask /> },
    { path: "settings", element: <RelaySettings /> },
    { path: "classic", element: <Hosted />, children: classicPages },
    { path: "*", element: <Navigate to="/relay" replace /> },
  ]);
  return (
    <div className={cn("relay", calm && "rl-calm")}>
      <TopBar
        calm={calm}
        onCalm={() => setCalm((c) => !c)}
        onHelp={() => setHelp((h) => !h)}
        onNewSession={() => setCreating({ project: tuned.current })}
        settingsPath={settingsPath}
        settingsOpen={pathname === SETTINGS_PATH} />
      <div className="rl-main">
        <main className="rl-center" aria-owns={expanded ? "rl-expanded-chat" : undefined}>
          <div
            className="rl-scroll"
            ref={scroller}
            aria-hidden={expanded || undefined}
            onScroll={(event) => {
              if (pathname === RELAY_BASE && !expanded) deskTop.current = event.currentTarget.scrollTop;
            }}
          >
            <OriginContext.Provider value={origin.current}>{page}</OriginContext.Provider>
          </div>
          <Ticker />
        </main>
        <aside className="rl-radio" aria-label="Project Drivers">
          <Radio onTuned={onTuned} expanded={expanded} onExpand={canExpand ? expand : undefined} />
        </aside>
      </div>
      {creating && (
        <div className="rl-skin rl-over">
          <Dashboard
            dialogOnly={{
              project: creating.project,
              onClose: closeCreating,
              onCreated: (id) => {
                closeCreating();
                navigate(relaySessionPath(id));
              },
            }}
          />
        </div>
      )}
      <Find key={findOf} open={finding} onClose={closeFind} />
      {help && <KeyHelp onClose={() => setHelp(false)} />}
    </div>
  );
}
