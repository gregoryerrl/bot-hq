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
/** That page with one of the session's custom documents open. */
export const relayDocPath = (id: string, slug: string) => `${relaySessionPath(id)}?doc=${encodeURIComponent(slug)}`;
export const DAY_PATH = `${RELAY_BASE}/day`;
/** The Desk, or the `page` the user is on, with that open card in place in the
 *  Driver radio, at the station it stands under. */
export const relayCardPath = (choiceId: string, page = RELAY_BASE) => `${page}?open=${encodeURIComponent(choiceId)}`;
/** The same for a document for the user, by its id. */
export const relayStationDocPath = (id: number) => `${RELAY_BASE}?doc=${id}`;
/** The Desk with that Driver tuned in the radio, on its chat. */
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
