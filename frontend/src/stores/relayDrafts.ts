import { invoke } from "@tauri-apps/api/core";
import { create } from "zustand";
import type { SessionTrayView } from "../lib/bindings";

// Window memory only. Unsent words can contain secrets. The session page's
// own composer has a separate lifecycle, even for the same staged message.
const CARD = "card:";
const cardPrefix = (id: string) => CARD + JSON.stringify(id) + ":";
// The tray has no revision number. A repark can change asked_at and a
// pending prompt can be amended in place. Notes and review status, on the
// other hand, do not change the question the user was answering.
type Question = Pick<SessionTrayView, "session_id" | "choice_id" | "id" | "asked_at" | "kind" | "prompt" | "options">;
export const cardDraft = (c: Question & { command_text?: string | null }) =>
  cardPrefix(c.choice_id) + JSON.stringify([c.session_id, c.id, c.asked_at, c.kind, c.prompt, c.options, c.command_text]);
export const stationDraft = (id: string) => "station:" + id;

const empty = { text: "", busy: null as string | null, settled: false };
type Draft = typeof empty;
export const useRelayDrafts = create<{ drafts: Map<string, Draft> }>(() => ({ drafts: new Map() }));
const read = (key: string) => useRelayDrafts.getState().drafts.get(key) ?? empty;

function write(key: string, change: Partial<Draft>) {
  const drafts = new Map(useRelayDrafts.getState().drafts);
  const next = { ...read(key), ...change };
  if (next.busy || next.text) drafts.set(key, next);
  else drafts.delete(key);
  useRelayDrafts.setState({ drafts });
}

export function useRelayDraft(key: string) {
  const current = useRelayDrafts((s) => s.drafts.get(key) ?? empty);
  return {
    text: current.text,
    busy: current.busy,
    edit: (text: string) => {
      if (!read(key).busy) write(key, { text });
    },
    // One lock across all views, even if the initiating view is unmounted
    // and reopened before the backend answers.
    begin: (label: string) => {
      if (current.busy || current !== read(key)) return false;
      write(key, { busy: label });
      return true;
    },
    end: () => write(key, { busy: null }),
    clear: () => {
      if (read(key).text === current.text) write(key, { text: "" });
    },
    restore: (words: string) => {
      const { text, settled } = read(key);
      if (!settled) write(key, { text: [words, text].filter(Boolean).join("\n\n") });
    },
  };
}

export function settleCardDraft(id: string) {
  const prefix = cardPrefix(id);
  // A late take-back must not restore a settled card.
  for (const key of useRelayDrafts.getState().drafts.keys()) {
    if (key.startsWith(prefix)) write(key, { text: "", settled: true });
  }
}

/** Recover missed settlements on resync or close. A cached or failed tray
 * read says nothing about a draft. Never prune text typed during this read. */
export async function pruneCardDrafts() {
  const candidates = [...useRelayDrafts.getState().drafts].filter(([key]) => key.startsWith(CARD));
  if (!candidates.length) return;
  try {
    const tray = await invoke<SessionTrayView[]>("list_pending_tray", {});
    const open = new Set(tray.map(cardDraft));
    for (const [key, before] of candidates) {
      if (!open.has(key) && read(key) === before) write(key, { text: "", settled: true });
    }
  } catch {
    // Try again on the next resync.
  }
}
