import { create } from "zustand";
import type { AgentMessage } from "../lib/bindings";

/** Rows per history page: the chat's mount read and each "load older" step. */
export const CHAT_PAGE = 300;
/** Rows kept of a chat that is left, at most: the newest. One who read further
 *  back has the rest read again. */
export const CHAT_KEPT = 11 * CHAT_PAGE;

interface ChatState {
  /** session_id → last seen message id. Used to dedupe batched events. */
  watermarks: Record<string, number>;
  /** session_id → ordered messages. */
  messages: Record<string, AgentMessage[]>;
  /** session_id → there are rows older than the first one held. */
  hasOlder: Record<string, boolean>;
  /** session_id → the last row up to which the list has no gap, while its
   *  newest page is being read: nobody heard what came while no chat was drawn. */
  wholeTo: Record<string, number>;
  /** A chat is drawn and its newest page is asked for. */
  opened: (sessionId: string) => void;
  /** It is drawn no more: only its newest `CHAT_KEPT` rows stay. */
  left: (sessionId: string) => void;
  /** Take the newest page, read from the backend, as the session's list.
   *  `hasOlder`: there are rows before it. Rows held that are newer than its
   *  last one came live after that read, and stay. With `keepOlder` so do those
   *  before its first one, where none is missing between; where no read has
   *  said whether there are rows before those, there may be. */
  setMessages: (sessionId: string, msgs: AgentMessage[], hasOlder?: boolean, keepOlder?: boolean) => void;
  /** Apply a batch of new messages, advancing the watermark. */
  applyBatch: (msgs: AgentMessage[]) => void;
  /** Prepend an OLDER page (chronological, all ids below the current first)
   *  — the "load older" read (round 8). Leaves the watermark alone: the
   *  watermark is the newest id, and older rows never advance it.
   *  `hasOlder`: there are rows before this page too. */
  prependOlder: (sessionId: string, msgs: AgentMessage[], hasOlder?: boolean) => void;
  /** Clear a session (close). */
  clear: (sessionId: string) => void;
}


export const useChatStore = create<ChatState>((set) => ({
  watermarks: {},
  messages: {},
  hasOlder: {},
  wholeTo: {},
  opened: (sessionId) =>
    set((s) => {
      const held = s.watermarks[sessionId];
      // One that is still there is of a page that never came.
      if (held === undefined || s.wholeTo[sessionId] !== undefined) return s;
      return { wholeTo: { ...s.wholeTo, [sessionId]: held } };
    }),
  left: (sessionId) =>
    set((s) => {
      const held = s.messages[sessionId];
      if (!held || held.length <= CHAT_KEPT) return s;
      return {
        messages: { ...s.messages, [sessionId]: held.slice(-CHAT_KEPT) },
        hasOlder: { ...s.hasOlder, [sessionId]: true },
      };
    }),
  setMessages: (sessionId, msgs, hasOlder = false, keepOlder = false) =>
    set((s) => {
      const last = msgs[msgs.length - 1]?.id ?? 0;
      const held = s.messages[sessionId] ?? [];
      const since = held.filter((m) => m.id > last);
      const { [sessionId]: wholeTo = Infinity, ...others } = s.wholeTo;
      const first = msgs[0]?.id ?? Infinity;
      const before = keepOlder && first <= wholeTo ? Math.max(0, held.findIndex((m) => m.id === first)) : 0;
      const older = held.slice(0, before);
      return {
        messages: { ...s.messages, [sessionId]: older.concat(msgs, since) },
        watermarks: { ...s.watermarks, [sessionId]: since[since.length - 1]?.id ?? last },
        hasOlder: { ...s.hasOlder, [sessionId]: older.length > 0 ? (s.hasOlder[sessionId] ?? true) : hasOlder },
        wholeTo: others,
      };
    }),
  applyBatch: (msgs) =>
    set((s) => {
      if (msgs.length === 0) return s;
      const messages = { ...s.messages };
      const watermarks = { ...s.watermarks };
      // Accumulate per-session appends first, then splice each session's array
      // ONCE. Spreading `[...current, msg]` inside the loop was O(N·K): a
      // 20-message batch (BatchEmitter's FLUSH_AT_N) for one session copied the
      // full length-N history up to 20 times. Skip any id that doesn't advance
      // the watermark (defensive against duplicate events).
      const appends: Record<string, AgentMessage[]> = {};
      for (const msg of msgs) {
        const wm = watermarks[msg.session_id] ?? 0;
        if (msg.id <= wm) continue;
        (appends[msg.session_id] ??= []).push(msg);
        watermarks[msg.session_id] = msg.id;
      }
      for (const sessionId of Object.keys(appends)) {
        const current = messages[sessionId] ?? [];
        messages[sessionId] = current.concat(appends[sessionId]);
      }
      return { messages, watermarks };
    }),
  prependOlder: (sessionId, msgs, more = false) =>
    set((s) => {
      const hasOlder = { ...s.hasOlder, [sessionId]: more };
      if (msgs.length === 0) return { hasOlder };
      const current = s.messages[sessionId] ?? [];
      const firstId = current.length > 0 ? current[0].id : Number.MAX_SAFE_INTEGER;
      // Only rows genuinely older than what is held; a page that overlaps
      // (a double click, a race with the mount read) must not duplicate.
      const older = msgs.filter((m) => m.id < firstId);
      if (older.length === 0) return { hasOlder };
      return {
        hasOlder,
        messages: { ...s.messages, [sessionId]: older.concat(current) },
      };
    }),
  clear: (sessionId) =>
    set((s) => {
      const { [sessionId]: _, ...messages } = s.messages;
      const { [sessionId]: __, ...watermarks } = s.watermarks;
      const { [sessionId]: ___, ...hasOlder } = s.hasOlder;
      const { [sessionId]: ____, ...wholeTo } = s.wholeTo;
      return { messages, watermarks, hasOlder, wholeTo };
    }),
}));
