import { useCallback, useEffect, useRef, useState } from "react";
import { Navigate, Outlet, useLocation, useNavigate, useRoutes, type RouteObject } from "react-router-dom";
import { Dashboard } from "../app/Dashboard";
import { HostedInRelay } from "../hooks/useHostedInRelay";
import { cn } from "../lib/cn";
import { DESK, OriginContext, originOf } from "./BackLink";
import { Desk } from "./Desk";
import { byHand } from "./byHand";
import { Find } from "./Find";
import { KeyHelp } from "./KeyHelp";
import { activeRows, inDialog, keyAction, step, typingIn } from "./keys";
import { HomeContext, NewSessionContext } from "./frame";
import { ProjectPage } from "./ProjectView";
import { askedOf } from "./resolve";
import { Resolving } from "./Resolving";
import { Day } from "./Day";
import { Records } from "./Records";
import { SessionPage } from "./SessionPage";
import { RelayTask } from "./RelayTask";
import { RelaySettings } from "./RelaySettings";
import "./relay.css";
import { HOSTED_BASE, projectAt, projectPath, RELAY_BASE, relaySessionPath } from "./shellSetting";
import { Ticker, useTickerFeed } from "./Ticker";
import { TopBar } from "./TopBar";
import { useKeptScroll } from "./useKeptScroll";
import { WorkspaceProvider } from "./workspace";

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
export default function RelayApp(props: { classicPages: RouteObject[] }) {
  return (
    <WorkspaceProvider>
      <Frame {...props} />
    </WorkspaceProvider>
  );
}

function Frame({ classicPages }: { classicPages: RouteObject[] }) {
  const [calm, setCalm] = useState(false);
  const [help, setHelp] = useState(false);
  // "+ Session": the New session dialog, over the page he is on, for the
  // project whose page opened it.
  const [creating, setCreating] = useState<{ project: string | null } | null>(null);
  const openCreating = useCallback((project: string | null) => setCreating({ project }), []);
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

  const desk = pathname === RELAY_BASE;
  const scroll = useKeptScroll(`${pathname}${desk ? search : ""}`);

  // The page a session or a task was opened from: its way back; and the last
  // one that is no project's, a project's own. Set while drawing, so the page
  // that opens reads it at once. An address that only asks where a thing is,
  // is no page.
  const origin = useRef(DESK);
  const home = useRef(DESK);
  const from = askedOf(pathname, search) ? null : originOf(pathname, search);
  if (from) origin.current = from;
  if (from && !projectAt(pathname)) home.current = from;

  // The top bar's Settings opens the tab last open there (`?tab=`).
  const [settingsPath, setSettingsPath] = useState(SETTINGS_PATH);
  useEffect(() => {
    const tab = pathname === SETTINGS_PATH ? new URLSearchParams(search).get("tab") : null;
    if (tab) setSettingsPath(`${SETTINGS_PATH}?tab=${encodeURIComponent(tab)}`);
  }, [pathname, search]);

  // Q and G are of the project that is open, or that the session or task that
  // is open was come to from; anywhere else they are the Desk's, over all.
  const near = projectAt(pathname) ??
    (/^\/relay\/(sessions|tasks)\//.test(pathname) ? projectAt(origin.current.path.split("?")[0]) : null);
  const queuePath = near ? projectPath(near.project, "queue") : `${RELAY_BASE}?show=cards`;
  const agentsPath = near ? projectPath(near.project, "agents") : `${RELAY_BASE}?show=sessions`;

  // The keyboard map (`keys.ts`). Page-wide keys never decide a card: A/X and
  // 1–9 are the focused Queue card's own.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      // An open dialog keeps its keys, as a hosted page does but for the map over it.
      const action = keyAction(e, (hosted && !help) || !!creating || finding);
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
      else if (action === "queue") navigate(queuePath);
      else if (action === "agents") navigate(agentsPath);
      else if (action === "day") navigate(`${RELAY_BASE}/day`);
      else if (action === "records") navigate(`${RELAY_BASE}/records`);
      else if (action === "find") openFind(e);
      else if (action === "help") setHelp((h) => !h);
      else {
        const items = activeRows(document.activeElement);
        const now = document.activeElement;
        const current = now instanceof HTMLElement && items.includes(now) ? now : null;
        step(items, current, action === "next" ? 1 : -1)?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [hosted, help, creating, finding, openFind, navigate, queuePath, agentsPath]);
  // Nothing of the page acts behind the open map, a card's own keys included:
  // it takes every key before they do, but for those that close it, and lets
  // Enter and Space press nothing but its own button. A field and an open dialog
  // keep theirs.
  useEffect(() => {
    if (!help) return;
    const keep = (e: KeyboardEvent) => {
      if (e.key === "Escape" || e.key === "?" || typingIn(e.target) || inDialog(e.target)) return;
      e.stopPropagation();
      const ours = e.target instanceof Element && e.target.closest(".rl-keyhelp");
      if (!ours && (e.key === "Enter" || e.key === " ")) e.preventDefault();
    };
    // A button is pressed by Enter going down and by Space coming up.
    const on = ["keydown", "keyup"] as const;
    on.forEach((type) => window.addEventListener(type, keep, true));
    return () => on.forEach((type) => window.removeEventListener(type, keep, true));
  }, [help]);
  const page = useRoutes([
    { index: true, element: <Desk /> },
    { path: "projects/:project/*", element: <ProjectPage /> },
    { path: "unassigned/*", element: <ProjectPage /> },
    // The former global lists: what is theirs stands on the Desk, by project.
    { path: "queue", element: <Navigate to={`${RELAY_BASE}?show=cards`} replace /> },
    { path: "agents", element: <Navigate to={`${RELAY_BASE}?show=sessions`} replace /> },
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
        settingsPath={settingsPath}
        settingsOpen={pathname === SETTINGS_PATH} />
      <div className="rl-main">
        <main className="rl-center">
          <div className="rl-scroll" {...scroll}>
            <NewSessionContext.Provider value={openCreating}>
              <HomeContext.Provider value={home.current}>
                <OriginContext.Provider value={origin.current}>
                  <Resolving>{page}</Resolving>
                </OriginContext.Provider>
              </HomeContext.Provider>
            </NewSessionContext.Provider>
          </div>
          {desk && <Ticker />}
        </main>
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
