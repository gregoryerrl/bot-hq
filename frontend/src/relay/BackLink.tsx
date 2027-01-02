import { createContext, useContext } from "react";
import { Link } from "react-router-dom";
import { Icon } from "./Pixels";
import { searchFor } from "./resolve";
import { DAY_PATH, HOSTED_BASE, projectAt, RELAY_BASE } from "./shellSetting";

/** A page the user can come from: where it is and what it is called. */
export interface Origin {
  path: string;
  label: string;
}

const PAGES: [path: string, label: string][] = [
  [`${RELAY_BASE}/queue`, "Queue"],
  [`${RELAY_BASE}/agents`, "Agents"],
  [`${RELAY_BASE}/records`, "Records"],
  [`${HOSTED_BASE}/projects`, "Planner"],
  [`${HOSTED_BASE}/cl`, "Library"],
  [`${HOSTED_BASE}/plugins`, "Plugins"],
];

export const DESK: Origin = { path: RELAY_BASE, label: "Desk" };

/** The page of the top bar a path is, or null: one session, one task and
 *  Settings are opened from such a page and are none themselves. `search` is
 *  kept: it names the Planner's view and what the Desk is kept to. What the
 *  Desk's and Day's name to be opened was, and is not again. */
export function originOf(pathname: string, search = ""): Origin | null {
  if (pathname === RELAY_BASE) return { ...DESK, path: `${RELAY_BASE}${searchFor(search)}` };
  if (pathname === HOSTED_BASE) return { path: `${HOSTED_BASE}${search}`, label: "Sessions" };
  if (pathname === DAY_PATH) return { path: DAY_PATH, label: "Day" };
  // A project's page with what was open in it, and its name: the way back.
  const at = projectAt(pathname);
  if (at) return { path: `${pathname}${search}`, label: at.project ?? "No project" };
  const page = PAGES.find(([path]) => pathname === path || pathname.startsWith(`${path}/`));
  return page ? { path: `${pathname}${search}`, label: page[1] } : null;
}

/** The top bar's page the user was on last (`RelayApp`). */
export const OriginContext = createContext<Origin>(DESK);

/** The way back from a session or a task to the page it was opened from. */
export function BackLink() {
  const { path, label } = useContext(OriginContext);
  return (
    <Link className="rl-backlink" to={path}>
      <Icon name="back" /> Back to {label}
    </Link>
  );
}
