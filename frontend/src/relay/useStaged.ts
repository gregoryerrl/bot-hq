import { useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { useTauriQuery } from "../hooks/useInvoke";
import type { StagedPick, StagedResponseView } from "../lib/bindings";
import { isLocked, useActivityStore } from "../stores/activity";
import { useTrayStaging } from "../stores/trayStaging";

/** Does a turn run in the session? What the user sends would cut it, so it is
 *  staged for the turn's end instead (the classic composer's lock). */
export function useWorking(sessionId: string): boolean {
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  const busyFlags = useActivityStore((s) => s.busyBySession[sessionId]);
  return isLocked(activity, busyFlags);
}

/**
 * What the user staged for a session, held by the backend until its turn ends
 * (`stage_user_response`): one slot, a message or an answer. Relay never
 * writes over a filled slot; it shows what is in it, with the way to take it
 * back. The picks are kept in the classic tray's store too, which the session's
 * composer holds the slot against (`useSessionComposer`).
 */
export function useStaged(sessionId: string) {
  const queryClient = useQueryClient();
  const read = useTauriQuery<StagedResponseView | null>("get_staged_response", { sessionId });
  const key = ["get_staged_response", { sessionId }];
  // The slot is shown empty first, and the picks go once every reader has seen
  // that: the session page's composer puts back what it still sees staged when
  // the picks change, and would stage a delivered message anew.
  const emptied = (dropPicks: () => void) => {
    queryClient.setQueryData(key, null);
    setTimeout(dropPicks, 0);
  };
  useTauriEvent<{ session_id: string }>(
    "session:stage_delivered",
    (payload) => {
      if (payload.session_id === sessionId) emptied(() => useTrayStaging.getState().clear(sessionId));
    },
    [sessionId, queryClient],
  );
  const staged = read.data ?? null;
  return {
    staged,
    /** Is the slot known to be empty? */
    free: read.isSuccess && !staged,
    stage: async (text: string, picks: StagedPick[]) => {
      // Read again first: the session's own page, or another window of the
      // radio, can have filled it since.
      const now = await invoke<StagedResponseView | null>("get_staged_response", { sessionId });
      if (now) {
        queryClient.setQueryData(key, now);
        throw new Error("something is staged for this session already");
      }
      await invoke("stage_user_response", { sessionId, text, picks });
      for (const p of picks) useTrayStaging.getState().stage(sessionId, p.choice_id, p.picked);
      queryClient.setQueryData(key, { text, picks });
    },
    /** Empties the slot and hands back what was in it. */
    takeBack: async () => {
      // Delivered a moment ago, it must not come back as if it was not sent.
      const now = await invoke<StagedResponseView | null>("get_staged_response", { sessionId });
      if (now) await invoke("unstage_user_response", { sessionId });
      emptied(() => {
        for (const p of now?.picks ?? []) useTrayStaging.getState().unstage(sessionId, p.choice_id);
      });
      if (!now) throw new Error("it was delivered already");
      return now;
    },
  };
}
