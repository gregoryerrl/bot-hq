/**
 * Which interface shell the window shows — the `ui_shell` application
 * setting (Relay slice 1). `classic` is today's UI; `relay` is the second
 * shell under `/relay`. Anything else, an unset row or a failed read is
 * `classic`: the safe side is the UI that already works.
 *
 * The setting is a plain row of the settings table, so three things can set it
 * back to `classic` without Relay having to render: Relay's own control, the
 * error boundary's plain control, and a controller's
 * `app_control admin set_setting ui_shell classic`.
 */
import { invoke } from "@tauri-apps/api/core";

export const UI_SHELL_KEY = "ui_shell";
export type UiShell = "classic" | "relay";

/** The query key `useTauriQuery("get_app_setting", …)` stores the setting under. */
export const UI_SHELL_QUERY_KEY = ["get_app_setting", { key: UI_SHELL_KEY }] as const;

export function parseUiShell(value: unknown): UiShell {
  return value === "relay" ? "relay" : "classic";
}

/** Write the setting. The Tauri command emits no event, so callers update the
 *  cached read themselves (or reload). */
export async function setUiShell(shell: UiShell): Promise<void> {
  await invoke("set_app_setting", { key: UI_SHELL_KEY, value: shell });
}

/** Relay's own route subtree. */
export const RELAY_BASE = "/relay";
/** Where the classic pages are hosted, unchanged, inside the Relay frame. */
export const HOSTED_BASE = "/relay/classic";
/** The Library's page with one of its files open. */
export const libraryFilePath = (project: string, file: string) => `${HOSTED_BASE}/cl?${new URLSearchParams({ project, file })}`;
/** Relay's own page for one session (`SessionPage.tsx`). */
export const relaySessionPath = (id: string) => `${RELAY_BASE}/sessions/${encodeURIComponent(id)}`;
/** That page with one of the session's custom documents open. `list`: what the
 *  project's list it was chosen from is kept to. A Driver's document leads to
 *  its project's (`Resolving`), and takes that along for the way back. */
export const relayDocPath = (id: string, slug: string, list: Record<string, string> = {}) =>
  `${relaySessionPath(id)}?${new URLSearchParams({ doc: slug, ...list })}`;
export const DAY_PATH = `${RELAY_BASE}/day`;
/** An open card by its id alone: `Resolving` finds its project and opens it
 *  there. `page`: the one that the way back leads to. */
export const relayCardPath = (choiceId: string, page = RELAY_BASE) => `${page}?open=${encodeURIComponent(choiceId)}`;
/** A Driver by its session's id alone: `Resolving` opens its project. */
export const relayChatPath = (id: string) => `${RELAY_BASE}?radio=${encodeURIComponent(id)}&pane=chat`;
/** Relay's own page for one planner task (`RelayTask.tsx`), by the task's id. */
export const relayTaskPath = (project: string, task: number | string) =>
  `${RELAY_BASE}/tasks/${encodeURIComponent(project)}/${encodeURIComponent(String(task))}`;
/**
 * Navigation state that tells the gate to leave a classic path alone while
 * `ui_shell = relay`: the plain classic route of a page that cannot be hosted.
 * The next ordinary navigation returns to Relay.
 */
export const PLAIN_CLASSIC_STATE = "bhqPlainClassic";

export interface GateLocation {
  pathname: string;
  search: string;
  hash: string;
  state: unknown;
}

const under = (path: string, base: string) => path === base || path.startsWith(`${base}/`);

function plainClassic(state: unknown): boolean {
  return typeof state === "object" && state !== null && (state as Record<string, unknown>)[PLAIN_CLASSIC_STATE] === true;
}

/**
 * Where the shell gate sends `loc` when the setting reads `shell`, or `null`
 * to render it where it is. Search and hash ride along; the caller passes the
 * navigation state through (the planner's task page and Settings read them).
 *
 * - `relay`: a Relay path stays; the classic home goes to Relay's Desk; any
 *   other classic path goes to its hosted twin under `/relay/classic` — so a
 *   classic link inside a hosted page keeps working — unless it carries the
 *   plain-classic marker.
 * - `classic`: a hosted path goes back to its classic path; any other Relay
 *   path goes to the classic home; a classic path stays.
 */
export function gateTarget(shell: UiShell, loc: GateLocation): string | null {
  const tail = `${loc.search}${loc.hash}`;
  if (shell === "relay") {
    if (under(loc.pathname, RELAY_BASE)) return null;
    if (plainClassic(loc.state)) return null;
    if (loc.pathname === "/" || loc.pathname === "") return `${RELAY_BASE}${tail}`;
    return `${HOSTED_BASE}${loc.pathname}${tail}`;
  }
  if (!under(loc.pathname, RELAY_BASE)) return null;
  if (under(loc.pathname, HOSTED_BASE)) {
    const rest = loc.pathname.slice(HOSTED_BASE.length);
    return `${rest || "/"}${tail}`;
  }
  return `/${tail}`;
}

/** The hosted twin of a classic path — what Relay links to for a session, a
 *  task or Settings. */
export function hosted(classicPath: string): string {
  return `${HOSTED_BASE}${classicPath.startsWith("/") ? classicPath : `/${classicPath}`}`;
}

/** The parts of a project's view: its Driver, what stands beside the Driver,
 *  and its lists. Each has an address. */
export const SECTIONS = ["driver", "standing", "log", "watches", "control", "queue", "agents", "documents", "library"] as const;
export type Section = (typeof SECTIONS)[number];

const PROJECTS_BASE = `${RELAY_BASE}/projects`;
/** What belongs to no registered project. A path of its own: a project can have any name. */
export const UNASSIGNED_BASE = `${RELAY_BASE}/unassigned`;

/** A project's view at one of its sections; `null` is what belongs to none. */
export function projectPath(project: string | null, section: Section = "driver", query: Record<string, string> = {}): string {
  const base = project === null ? UNASSIGNED_BASE : `${PROJECTS_BASE}/${encodeURIComponent(project)}`;
  const search = new URLSearchParams(query).toString();
  return `${base}${section === "driver" ? "" : `/${section}`}${search && `?${search}`}`;
}

/** The project and section an address names, or `null` for any other page.
 *  A section that does not exist is read as the Driver's. */
export function projectAt(pathname: string): { project: string | null; section: Section } | null {
  const none = under(pathname, UNASSIGNED_BASE);
  if (!none && !pathname.startsWith(`${PROJECTS_BASE}/`)) return null;
  const parts = pathname.slice(none ? UNASSIGNED_BASE.length + 1 : PROJECTS_BASE.length + 1).split("/");
  const name = none ? null : parts.shift();
  if (name === "") return null;
  const section = SECTIONS.find((s) => s === parts[0]) ?? "driver";
  try {
    return { project: name == null ? null : decodeURIComponent(name), section };
  } catch {
    return null;
  }
}

/** One of a project's documents, whole, by its session and its name there:
 *  two sessions can each have one of the same name. `list`: what the list it
 *  was chosen from is kept to, for the way back. */
export const projectDocPath = (project: string | null, session: string, slug: string, list: Record<string, string> = {}) =>
  projectPath(project, "documents", { session, slug, ...list });
