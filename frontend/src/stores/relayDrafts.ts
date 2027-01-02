import { invoke } from "@tauri-apps/api/core";
import { create } from "zustand";
import type { SessionTrayView } from "../lib/bindings";

// Window memory only. Unsent words can contain secrets. The session page's
// own composer has a separate lifecycle, even for the same staged message.
const CARD = "card:";
const cardPrefix = (id: string) => CARD + JSON.stringify(id) + ":";
// A repark can change asked_at. The host can append a warning to a pending
// prompt without revising the choice, so the prompt is not part of the key.
type Question = Pick<SessionTrayView, "session_id" | "choice_id" | "asked_at" | "kind" | "options">;
export const cardDraft = (c: Question & { command_text?: string | null }) =>
  cardPrefix(c.choice_id) + JSON.stringify([c.session_id, c.asked_at, c.kind, c.options, c.command_text]);
export const stationDraft = (id: string) => "station:" + id;

type Draft = { text: string; restoredBy?: Lock };
type Lock = { label: string; settled: boolean };
export const useRelayDrafts = create<{
  drafts: Map<string, Draft>;
  locks: Map<string, Lock>;
  /** What the last change under a key answered, when it failed: it can settle
   *  after its box is gone. */
  errors: Map<string, string>;
}>(() => ({
  drafts: new Map(),
  locks: new Map(),
  errors: new Map(),
}));
const state = useRelayDrafts.getState;

function write(key: string, text: string, restoredBy?: Lock) {
  const drafts = new Map(state().drafts);
  if (text) drafts.set(key, { text, restoredBy });
  else drafts.delete(key);
  useRelayDrafts.setState({ drafts });
}

// A choice stays locked across revisions, including one shown elsewhere.
export function useCardDraft(card: SessionTrayView) {
  return useRelayDraft(cardDraft(card), cardPrefix(card.choice_id));
}

export function useRelayDraft(key: string, lockKey = key) {
  const current = useRelayDrafts((s) => s.drafts.get(key));
  const lock = useRelayDrafts((s) => s.locks.get(lockKey));
  const error = useRelayDrafts((s) => s.errors.get(key));
  const fail = (words: string | null) => {
    const errors = new Map(state().errors);
    if (words === null) errors.delete(key);
    else errors.set(key, words);
    useRelayDrafts.setState({ errors });
  };
  return {
    error,
    fail,
    text: current?.text ?? "",
    busy: !!lock,
    label: lock?.label,
    edit: (text: string) => {
      if (!state().locks.has(lockKey)) write(key, text);
    },
    // Lock presence is independent of the label, which can be empty.
    begin: (label: string) => {
      const { locks, drafts } = state();
      if (locks.has(lockKey) || current !== drafts.get(key)) return false;
      useRelayDrafts.setState({ locks: new Map(locks).set(lockKey, { label, settled: false }) });
      return true;
    },
    end: () => {
      const locks = new Map(state().locks);
      locks.delete(lockKey);
      useRelayDrafts.setState({ locks });
    },
    clear: () => {
      if (state().drafts.get(key) === current) write(key, "");
    },
    restore: (words: string) => {
      const { locks, drafts } = state();
      const active = locks.get(lockKey);
      if (active && !active.settled) write(key, [words, drafts.get(key)?.text].filter(Boolean).join("\n\n"), active);
    },
  };
}

export function settleCardDraft(id: string) {
  const prefix = cardPrefix(id);
  const { drafts, locks } = state();
  // A late take-back must not restore a settled card.
  const lock = locks.get(prefix);
  if (lock) useRelayDrafts.setState({ locks: new Map(locks).set(prefix, { ...lock, settled: true }) });
  for (const key of drafts.keys()) {
    if (key.startsWith(prefix)) write(key, "");
  }
}

/** Recover missed settlements on resync or close. A cached or failed tray
 * read says nothing about a draft. Never prune text typed during this read. */
export async function pruneCardDrafts() {
  const candidates = [...state().drafts].filter(([key]) => key.startsWith(CARD));
  // A take-back can have a lock but no text. Its result can land on either
  // side of the tray read. Identify that restore without touching a later edit.
  const active = [...state().locks].filter(([key]) => key.startsWith(CARD));
  if (!candidates.length && !active.length) return;
  try {
    const tray = await invoke<SessionTrayView[]>("list_pending_tray", {});
    const open = new Set(tray.map(cardDraft));
    const choices = new Set(tray.map((c) => cardPrefix(c.choice_id)));
    for (const [key, lock] of active) {
      if (choices.has(key)) continue;
      const { locks, drafts } = state();
      if (locks.get(key) === lock) {
        useRelayDrafts.setState({ locks: new Map(locks).set(key, { ...lock, settled: true }) });
      }
      for (const [id, draft] of drafts) {
        if (draft.restoredBy === lock) write(id, "");
      }
    }
    for (const [key, before] of candidates) {
      if (!open.has(key) && state().drafts.get(key) === before) write(key, "");
    }
  } catch {
    // Try again on the next resync.
  }
}
