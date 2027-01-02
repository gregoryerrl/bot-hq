/**
 * How the user last had each Driver's conversation: which of its two
 * transcripts, and where in each they were reading. Window memory: it keeps
 * through other projects, pages and sizes of the window, and holds no words.
 */
import { create } from "zustand";
import type { ReadingPlace } from "../components/ChatPane";

/** `lines` is what was said; `everything` is the session's own transcript. */
export type ChatMode = "lines" | "everything";

/** A place in the Driver's lines. A null anchor follows the newest one.
 *  `most`: the earlier ones were asked for. */
export interface ChatPosition {
  most: boolean;
  anchor: { id: string; fraction: number } | null;
}

export const useChatModes = create<{ of: Record<string, ChatMode> }>(() => ({ of: {} }));
export const setChatMode = (sessionId: string, mode: ChatMode) =>
  useChatModes.setState((s) => ({ of: { ...s.of, [sessionId]: mode } }));

const lines = new Map<string, ChatPosition>();
const everything = new Map<string, ReadingPlace>();

const kept = <T>(all: Map<string, T>, id: string, fresh: T): T => {
  const at = all.get(id) ?? fresh;
  all.set(id, at);
  return at;
};
export const linesPlace = (sessionId: string) => kept(lines, sessionId, { most: false, anchor: null });
export const everythingPlace = (sessionId: string) => kept<ReadingPlace>(everything, sessionId, { at: null });

/** For a test's start. */
export function forgetChatPlaces() {
  lines.clear();
  everything.clear();
  useChatModes.setState({ of: {} });
}
