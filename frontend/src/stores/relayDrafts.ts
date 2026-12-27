import { invoke } from "@tauri-apps/api/core";
import { create } from "zustand";
import type { SessionTrayView } from "../lib/bindings";

// Window memory only. Unsent words can contain secrets. The session page's
// own composer has a separate lifecycle, even for the same staged message.
const CARD = "card:";
export const cardDraft = (id: string) => CARD + id;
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
  const key = cardDraft(id);
  // A late take-back must not restore a settled card.
  if (read(key) !== empty) write(key, { text: "", settled: true });
}

/** Recover missed settlements on resync or close. A cached or failed tray
 * read says nothing about a draft. Never prune text typed during this read. */
export async function pruneCardDrafts() {
  const candidates = [...useRelayDrafts.getState().drafts].filter(([key]) => key.startsWith(CARD));
  if (!candidates.length) return;
  try {
    const tray = await invoke<SessionTrayView[]>("list_pending_tray", {});
    const open = new Set(tray.map((card) => cardDraft(card.choice_id)));
    for (const [key, before] of candidates) {
      if (!open.has(key) && read(key) === before) settleCardDraft(key.slice(CARD.length));
    }
  } catch {
    // Try again on the next resync.
  }
}
