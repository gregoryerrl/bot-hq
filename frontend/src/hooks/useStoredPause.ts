import { useEffect } from "react";
import { useTauriQuery } from "./useInvoke";
import type { StoredPause } from "../lib/pause";

/**
 * A session's stored Pause (#199) — who took it and when — read while the
 * session is paused and re-read at each Pause. The window can hear the
 * session become paused before the row is written; the backend's
 * `session:pause_stored` then invalidates this query (Providers.tsx), so the
 * bar never stays unattributed.
 */
export function useStoredPause(sessionId: string, activity: string | undefined): StoredPause | null {
  const { data = null, refetch } = useTauriQuery<StoredPause | null>(
    "get_session_pause",
    { sessionId },
    { enabled: activity === "paused" },
  );
  useEffect(() => {
    if (activity === "paused") void refetch();
  }, [activity, refetch]);
  return data;
}
