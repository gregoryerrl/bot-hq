import { useQueries, useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { draftKeyFor } from "../components/ChatInput";
import { useTauriQuery } from "../hooks/useInvoke";
import type { StagedPick, StagedRead, StagedResponseView } from "../lib/bindings";
import { inTurn } from "../lib/staging";
import { isLocked, useActivityStore } from "../stores/activity";
import type { Card } from "./cards";
import { useStageRetry, useTrayStaging } from "../stores/trayStaging";

/** The same backend slots as the open card and composer, one per session.
 * Local tray picks and drafts are not evidence of a staged answer. Keep
 * known rows marked but withhold the subtotal if any read is uncertain. */
export function useStagedCards(cards: readonly Card[]) {
  const checking = useTrayStaging((s) => s.checking);
  const ids = [...new Set(cards.map((c) => c.session_id))];
  const slots = useQueries({
    queries: ids.map((sessionId) => ({
      queryKey: ["get_staged_response", { sessionId }],
      queryFn: () => invoke<StagedResponseView | null>("get_staged_response", { sessionId }),
    })),
  });
  const picks = new Map<string, Set<string>>();
  slots.forEach((slot, i) => {
    if (checking.has(ids[i]) || !slot.isSuccess) return;
    if (slot.data !== null && !Array.isArray(slot.data?.picks)) return;
    picks.set(ids[i], new Set(slot.data?.picks.map((p) => p.choice_id)));
  });
  const marked = new Set(cards.filter((c) => picks.get(c.session_id)?.has(c.choice_id)));
  return { marked, count: picks.size === ids.length ? marked.size : null };
}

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
  const checking = useTrayStaging((s) => s.checking.has(sessionId));
  const retryDelivery = useStageRetry(sessionId);
  const read = useTauriQuery<StagedResponseView | null>("get_staged_response", { sessionId });
  const key = ["get_staged_response", { sessionId }];
  // Read again before each change: the session's own page can have filled the
  // slot since, or the turn's end delivered it.
  const inSlot = () => invoke<StagedResponseView | null>("get_staged_response", { sessionId });
  // An earlier background read must not overwrite a newer slot or undo a
  // confirmed take-back when it completes.
  const publish = async (slot: StagedResponseView | null) => {
    await queryClient.cancelQueries({ queryKey: key });
    queryClient.setQueryData(key, slot);
  };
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
  const show = async (empty: boolean, dropPicks: () => void) => {
    if (empty) await publish(null);
    // A refetch already updates the cache. On failure its data can be the
    // old slot. Writing that back would mark a stale answer as confirmed.
    else await read.refetch();
    await new Promise<void>((done) => setTimeout(() => done(dropPicks()), 0));
  };
  // Each card and the message box has a hook of its own, over the one slot: two
  // changes asked for at the same moment go one after the other.
  // A background refresh leaves the confirmed value usable. A delivery
  // event or failed read invalidates that evidence.
  const known = !checking && read.isSuccess;
  return {
    staged: known ? read.data : null,
    known,
    failed: !!retryDelivery || (!checking && read.isError && !read.isFetching),
    retry: retryDelivery ?? read.refetch,
    stage: (text: string, picks: StagedPick[]) =>
      inTurn(sessionId, async () => {
        // The session's own composer shows what is staged in its box, and its
        // draft goes with the delivery: words typed there would be lost.
        if (localStorage.getItem(draftKeyFor(sessionId))?.trim()) {
          throw new Error("an unsent message stands in the session's own box; stage, send or clear it there first");
        }
        const now = await inSlot();
        if (now && ((text && now.text.trim()) || picks.some((p) => now.picks.some((q) => q.choice_id === p.choice_id)))) {
          await publish(now);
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
     *  A station take-back always goes to its in-memory draft, even if
     *  the field closes. Only then does the session page let the words go. */
    takeBack: (...[choiceId, adopt]: [string] | [null, (words: string) => void]): Promise<string> =>
      inTurn(sessionId, async () => {
        const now = await inSlot();
        const words = choiceId === null ? now?.text.trim() : now?.picks.find((p) => p.choice_id === choiceId)?.picked;
        // Delivered a moment ago, it must not come back as if it was not sent.
        // A choice can have an empty option. Only a message must have text.
        if (!now || words === undefined || (choiceId === null && !words)) {
          await publish(now);
          throw new Error("it was delivered already");
        }
        // A change to a different pick does not replace this card's answer.
        const shown = read.data;
        const changed = choiceId === null
          ? shown?.text !== now.text || (shown.id ?? null) !== (now.id ?? null)
          : shown?.picks.find((p) => p.choice_id === choiceId)?.picked !== words;
        if (changed) {
          await publish(now);
          throw new Error("what is staged has changed");
        }
        const left = choiceId === null ? { ...now, text: "" } : { ...now, picks: now.picks.filter((p) => p.choice_id !== choiceId) };
        const empty = !left.text.trim() && left.picks.length === 0;
        const { move, moved } = useTrayStaging.getState();
        let there = false;
        if (choiceId === null) {
          // Every reader sees which response it is before it goes.
          await publish(now);
          move(sessionId, now.id ?? null);
        }
        try {
          if (empty) await change("unstage_user_response", {}, now);
          else await change("stage_user_response", { text: left.text, picks: left.picks }, now);
          if (choiceId === null || empty) useTrayStaging.getState().tookBack(sessionId);
          await show(empty, () => {
            if (choiceId !== null) useTrayStaging.getState().unstage(sessionId, choiceId);
          });
          if (choiceId === null) {
            adopt(words);
            there = true;
          }
        } finally {
          if (choiceId === null) moved(sessionId, there);
        }
        return words;
      }),
  };
}
