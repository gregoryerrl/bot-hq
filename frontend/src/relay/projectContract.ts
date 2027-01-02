/**
 * What Relay needs of the backend about projects and their Drivers, in one
 * place: the registered projects, and the one Driver session of each. Nothing
 * else in Relay reads these fields.
 */
import { useMemo } from "react";
import { useTauriQuery } from "../hooks/useInvoke";
import { HALT_REFRESH_MS } from "../hooks/useSessionHalts";
import type { ProjectView } from "../lib/bindings";

/** One registered project. Its name is its identity; `label` is what it is called. */
export interface Registered {
  name: string;
  label: string;
  /** Its current Driver session; `null` while bot-hq has none for it. */
  driverId: string | null;
  /** Has that Driver taken a turn? */
  worked: boolean;
}

export const registeredOf = (rows: readonly ProjectView[]): Registered[] =>
  rows
    .filter((r) => r.registered)
    .map((r) => ({
      name: r.name,
      label: r.display_name || r.name,
      driverId: r.driver_session_id,
      worked: r.driver_worked,
    }));

/** The registered projects, as last read. No event tells of a Driver's first
 *  turn, so it is read like the halts. */
export function useRegistry() {
  const read = useTauriQuery<ProjectView[]>("list_projects", {}, { refetchInterval: HALT_REFRESH_MS });
  const projects = useMemo(() => registeredOf(read.data ?? []), [read.data]);
  return { projects, read };
}

/** The project whose current Driver a session is; `undefined` for any other
 *  session, a former Driver among them. */
export const projectOfDriver = (projects: readonly Registered[], sessionId: string): string | undefined =>
  projects.find((p) => p.driverId === sessionId)?.name;

/** The project that owns a session: the registry's for a Driver, else the one
 *  read for it. `null` is no registered project, `undefined` is not read. */
export function ownerOf(
  projects: readonly Registered[],
  sessionId: string,
  read: string | null | undefined,
): string | null | undefined {
  const own = projectOfDriver(projects, sessionId);
  if (own !== undefined || read === undefined) return own;
  return projects.some((p) => p.name === read) ? read : null;
}
