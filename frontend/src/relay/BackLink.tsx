import { createContext, useContext } from "react";
import { Link } from "react-router-dom";
import { Icon } from "./Pixels";
import { HOSTED_BASE, RELAY_BASE } from "./shellSetting";

/** A page the user can come from: where it is and what it is called. */
export interface Origin {
  path: string;
  label: string;
}

const PAGES: [path: string, label: string][] = [
  [`${RELAY_BASE}/queue`, "Queue"],
  [`${RELAY_BASE}/agents`, "Agents"],
  [`${RELAY_BASE}/day`, "Day"],
  [`${RELAY_BASE}/records`, "Records"],
  [`${HOSTED_BASE}/projects`, "Planner"],
  [`${HOSTED_BASE}/cl`, "Library"],
  [`${HOSTED_BASE}/plugins`, "Plugins"],
];

export const DESK: Origin = { path: RELAY_BASE, label: "Desk" };

/** The page of the top bar a path is, or null: one session, one task and
 *  Settings are opened from such a page and are none themselves. `search` is
 *  kept: it names the Queue's card and the Planner's view. */
export function originOf(pathname: string, search = ""): Origin | null {
  if (pathname === RELAY_BASE) return DESK;
  if (pathname === HOSTED_BASE) return { path: `${HOSTED_BASE}${search}`, label: "Sessions" };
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
