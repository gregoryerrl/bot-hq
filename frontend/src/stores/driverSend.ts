import { create } from "zustand";
import { invoke } from "@tauri-apps/api/core";
import type { DriverSaidView } from "../lib/bindings";
import { attemptFor, failureOf, type Attempt } from "../lib/nativeDriver";

/**
 * Where a message for a project's Driver stands, from the click on Send
 * until the panel has shown what became of it.
 *
 * It lives here, and not in the panel, because the panel goes away with its
 * page: a message that was sent just before the user left must still be the
 * same message when they come back (its id is the only thing that keeps it
 * from being sent twice), and what became of it must still be told.
 */
export type Sending =
  /** It is on its way: no answer yet. */
  | { phase: "in_flight"; attempt: Attempt }
  /**
   * No answer said whether it was taken. The attempt is kept as it was: the
   * same text sent again asks about the same message, for the conversation it
   * was written for.
   */
  | { phase: "unconfirmed"; attempt: Attempt; why: string }
  /** The backend refused it: nothing was saved or sent. Its text is still the user's to send, as a new message. */
  | { phase: "refused"; attempt: Attempt; why: string }
  /** It was taken (`already`: it was on record before this asking, and nothing was sent a second time). */
  | { phase: "taken"; attempt: Attempt; already: boolean };

interface DriverSendStore {
  /** project -> its message. In memory only: it does not outlive the window. */
  byProject: Record<string, Sending>;
  /**
   * Send `text` to `project`'s Driver. `conversation` is the conversation a
   * NEW message would be for now (`null`: it begins one). When the project
   * has an unconfirmed message with this very text, that message is asked
   * about again instead, as it was. One at a time: while a message is on its
   * way, nothing more is asked.
   */
  send: (project: string, text: string, conversation: string | null) => Promise<void>;
  /**
   * The panel has shown what became of the project's message, or the user
   * has put it aside: a message that was taken or refused is forgotten. One
   * that is on its way, or whose outcome is not known, is kept.
   */
  settle: (project: string) => void;
}

export const useDriverSend = create<DriverSendStore>((set, get) => {
  const put = (project: string, sending: Sending) => set((s) => ({ byProject: { ...s.byProject, [project]: sending } }));
  return {
    byProject: {},
    send: async (project, text, conversation) => {
      const earlier = get().byProject[project];
      if (earlier?.phase === "in_flight") return;
      // Fixed before anything is asked: whatever becomes of the answer, this is the message.
      const attempt = attemptFor(earlier?.phase === "unconfirmed" ? earlier.attempt : null, project, text, conversation, () => crypto.randomUUID());
      put(project, { phase: "in_flight", attempt });
      try {
        const taken = await invoke<DriverSaidView>("native_driver_send", {
          project: attempt.project,
          request: attempt.request,
          conversation: attempt.conversation,
          text: attempt.text,
        });
        put(project, { phase: "taken", attempt, already: taken.already });
      } catch (e) {
        const failure = failureOf(e);
        put(project, failure.sure ? { phase: "refused", attempt, why: failure.words } : { phase: "unconfirmed", attempt, why: failure.words });
      }
    },
    settle: (project) =>
      set((s) => {
        const now = s.byProject[project];
        if (!now || now.phase === "in_flight" || now.phase === "unconfirmed") return s;
        const byProject = { ...s.byProject };
        delete byProject[project];
        return { byProject };
      }),
  };
});
