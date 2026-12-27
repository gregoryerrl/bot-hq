import { useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { draftKeyFor } from "../components/ChatInput";
import { useTauriQuery } from "../hooks/useInvoke";
import type { StagedPick, StagedRead, StagedResponseView } from "../lib/bindings";
import { inTurn } from "../lib/staging";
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
 * (`stage_user_response`): one slot, with at most one message and one answer a
 * card, delivered together. Relay adds to it and never replaces what is in it;
 * each part is taken back by itself. The picks are kept in the classic tray's
 * store too, which the session's composer holds the slot against
 * (`useSessionComposer`).
 */
export function useStaged(sessionId: string) {
  const queryClient = useQueryClient();
  const read = useTauriQuery<StagedResponseView | null>("get_staged_response", { sessionId });
  const key = ["get_staged_response", { sessionId }];
  // Read again before each change: the session's own page can have filled the
  // slot since, or the turn's end delivered it.
  const inSlot = () => invoke<StagedResponseView | null>("get_staged_response", { sessionId });
  // The backend refuses the change when the slot is not as it was read any
  // more: a delivery in between would be sent twice, or handed back as unsent.
  const change = async (command: string, to: object, held: StagedResponseView | null) => {
    try {
      await invoke(command, { sessionId, ...to, read: { held } satisfies StagedRead });
    } catch (e) {
      void queryClient.invalidateQueries({ queryKey: key });
      throw e;
    }
  };
  // The slot is shown as it stands first, and the picks that left it go once
  // every reader has seen that: the session page's composer puts back what it
  // still sees staged when the picks change, and would stage a delivered
  // message anew. A change that waits its turn begins after both.
  const show = (slot: StagedResponseView | null, dropPicks: () => void) => {
    queryClient.setQueryData(key, slot);
    return new Promise<void>((done) => setTimeout(() => done(dropPicks()), 0));
  };
  // Each card and the message box has a hook of its own, over the one slot: two
  // changes asked for at the same moment go one after the other.
  return {
    staged: read.data ?? null,
    /** Has the slot been read? Until then nothing is staged from here. */
    known: read.isSuccess,
    stage: (text: string, picks: StagedPick[]) =>
      inTurn(sessionId, async () => {
        // The session's own composer shows what is staged in its box, and its
        // draft goes with the delivery: words typed there would be lost.
        if (localStorage.getItem(draftKeyFor(sessionId))?.trim()) {
          throw new Error("an unsent message stands in the session's own box; stage, send or clear it there first");
        }
        const now = await inSlot();
        if (now && ((text && now.text.trim()) || picks.some((p) => now.picks.some((q) => q.choice_id === p.choice_id)))) {
          queryClient.setQueryData(key, now);
          throw new Error(`${text ? "a message" : "an answer to this card"} is staged already`);
        }
        const slot = { text: text || (now?.text ?? ""), picks: [...(now?.picks ?? []), ...picks] };
        await change("stage_user_response", { ...slot }, now);
        for (const p of picks) useTrayStaging.getState().stage(sessionId, p.choice_id, p.picked);
        await read.refetch();
      }),
    /** Takes one part out of the slot, a card's answer or (`null`) the message,
     *  and hands back its words; the rest stays staged.
     *
     *  The session page's box holds the message's words too. `adopt` puts them
     *  where they were taken back to and says whether they are there: only then
     *  does that box let them go. A box that was closed meanwhile leaves them
     *  to the session's own, as its draft. */
    takeBack: (choiceId: string | null, adopt: (words: string) => boolean = () => true): Promise<string> =>
      inTurn(sessionId, async () => {
        const now = await inSlot();
        const words = choiceId === null ? now?.text.trim() : now?.picks.find((p) => p.choice_id === choiceId)?.picked;
        // Delivered a moment ago, it must not come back as if it was not sent.
        if (!now || !words) {
          queryClient.setQueryData(key, now);
          throw new Error("it was delivered already");
        }
        // The message this hook's page shows, which the user pressed on, can be
        // delivered and another staged before this change has its turn.
        const shown = read.data;
        if (choiceId === null && (shown?.text !== now.text || (shown.id ?? null) !== (now.id ?? null))) {
          queryClient.setQueryData(key, now);
          throw new Error("what is staged has changed");
        }
        const left = choiceId === null ? { ...now, text: "" } : { ...now, picks: now.picks.filter((p) => p.choice_id !== choiceId) };
        const empty = !left.text.trim() && left.picks.length === 0;
        const { move, moved } = useTrayStaging.getState();
        let there = false;
        if (choiceId === null) {
          // Every reader sees which response it is before it goes.
          queryClient.setQueryData(key, now);
          move(sessionId, now.id ?? null);
        }
        try {
          if (empty) await change("unstage_user_response", {}, now);
          else await change("stage_user_response", { text: left.text, picks: left.picks }, now);
          if (choiceId === null || empty) useTrayStaging.getState().tookBack(sessionId);
          const current = empty ? null : (await read.refetch()).data;
          await show(current ?? null, () => {
            if (choiceId !== null) useTrayStaging.getState().unstage(sessionId, choiceId);
          });
          if (choiceId === null) {
            there = adopt(words);
            const draft = draftKeyFor(sessionId);
            if (!there) localStorage.setItem(draft, [words, localStorage.getItem(draft)].filter((t) => t?.trim()).join("\n\n"));
          }
        } finally {
          if (choiceId === null) moved(sessionId, there);
        }
        return words;
      }),
  };
}
