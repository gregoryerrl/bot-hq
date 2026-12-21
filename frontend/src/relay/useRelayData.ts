import { useMemo } from "react";
import { useNow } from "../hooks/useNow";
import { useTauriQuery } from "../hooks/useInvoke";
import { needsYou, needsYouBySession, type NeedsYou } from "../lib/attention";
import type { OpenSessionHalt, SessionTrayView } from "../lib/bindings";

/**
 * What waits on the user, per open session — the same derivation and the
 * same two reads (`list_pending_tray`, `list_session_halts`) as the classic
 * bell and dashboard, so both shells count alike. The query keys are the
 * classic ones, so `Providers`' tray and halt invalidations refresh Relay too.
 */
export function useNeeds() {
  const { data: pending } = useTauriQuery<SessionTrayView[]>("list_pending_tray", {});
  const { data: halts } = useTauriQuery<OpenSessionHalt[] | null>("list_session_halts", {});
  const now = useNow(30_000);
  return useMemo(() => {
    const rows = pending ?? [];
    const bySession: Record<string, NeedsYou> = needsYouBySession(rows, halts ?? [], now);
    const waiting = Object.keys(bySession).filter((sid) => needsYou(bySession[sid]));
    return { pending: rows, bySession, waiting };
  }, [pending, halts, now]);
}
