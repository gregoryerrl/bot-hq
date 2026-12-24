import type { OpenSessionHalt, SessionHaltView } from "../lib/bindings";
import { useTauriQuery } from "./useInvoke";

/** The halt events refresh these reads (`Providers`). No event says that a
 *  halt's Driver can no longer be woken, or can again, so they are also read
 *  on this clock. */
export const HALT_REFRESH_MS = 30_000;

/** Every open session's halt. */
export const useSessionHalts = () =>
  useTauriQuery<OpenSessionHalt[] | null>("list_session_halts", {}, { refetchInterval: HALT_REFRESH_MS });

/** One session's halt. */
export const useSessionHalt = (sessionId: string) =>
  useTauriQuery<SessionHaltView | null>("get_session_halt", { sessionId }, { refetchInterval: HALT_REFRESH_MS });
