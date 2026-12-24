import { createContext, useContext } from "react";
import type { ControllerSessionView } from "../lib/bindings";
import { useTauriQuery } from "./useInvoke";

/** Set by Relay around the classic pages it hosts; false in the classic UI. */
export const HostedInRelay = createContext(false);

/** The open Driver sessions, for a classic page hosted inside Relay, which
 *  says whose move a halt is as Relay does (`lib/standing.ts`). `null` in the
 *  classic UI, where nothing is read and nothing changes, and until the read
 *  has answered. */
export function useRelayDrivers(): ReadonlySet<string> | null {
  const hosted = useContext(HostedInRelay);
  const { data } = useTauriQuery<ControllerSessionView[]>("list_controller_sessions", {}, { enabled: hosted });
  return hosted && data ? new Set(data.map((c) => c.session_id)) : null;
}
