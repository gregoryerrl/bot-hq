import { invoke } from "@tauri-apps/api/core";
import { useSyncExternalStore } from "react";
import type { SessionTrayView } from "../lib/bindings";

// Separate from bothq:draft:… — the session composer owns that draft, even
// when it and the station are showing the same staged message.
const CARD = "bothq:card:";
export const cardDraft = (id: string) => CARD + id;
export const stationDraft = (id: string) => "bothq:station:" + id;

// One window, possibly several views of the same card. A storage event does
// not fire in the window that wrote the key. Notify those views ourselves.
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}
const notify = () => listeners.forEach((listener) => listener());
const pending = new Map<string, { label: string; settled: boolean }>();
// A full or unavailable store must not stop typing or turn a successful send
// into a failure. Keep the latest value in this window if a write fails.
const unsaved = new Map<string, string>();
function read(key: string) {
  try {
    return unsaved.get(key) ?? localStorage.getItem(key) ?? "";
  } catch {
    return unsaved.get(key) ?? "";
  }
}

function write(key: string, value: string) {
  try {
    if (value) localStorage.setItem(key, value);
    else localStorage.removeItem(key);
    unsaved.delete(key);
  } catch {
    unsaved.set(key, value);
  }
  notify();
}

export function useRelayDraft(key: string) {
  const text = useSyncExternalStore(subscribe, () => read(key));
  const busy = useSyncExternalStore(subscribe, () => pending.get(key)?.label ?? null);
  return {
    text, busy,
    edit: (value: string) => {
      if (!pending.has(key)) write(key, value);
    },
    // The lock outlives the field, including when its page is left and
    // reopened before the backend answers. Only the caller that got it ends it.
    begin: (label: string) => {
      if (pending.has(key) || text !== read(key)) return false;
      pending.set(key, { label, settled: false });
      notify();
      return true;
    },
    end: () => {
      pending.delete(key);
      notify();
    },
    clear: () => {
      if (read(key) === text) write(key, "");
    },
    restore: (words: string) => {
      if (!pending.get(key)?.settled) write(key, [words, read(key)].filter(Boolean).join("\n\n"));
    },
  };
}

export function settleCardDraft(id: string) {
  const key = cardDraft(id);
  const active = pending.get(key);
  if (active) active.settled = true;
  write(key, "");
}

/** Recover missed settlements on startup or resync. A cached or failed read
 * says nothing about a draft. Never prune text typed during this read. */
export async function pruneCardDrafts() {
  try {
    const candidates = new Map<string, string>();
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (key?.startsWith(CARD)) candidates.set(key, read(key));
    }
    if (!candidates.size) return;
    const tray = await invoke<SessionTrayView[]>("list_pending_tray", {});
    const open = new Set(tray.map((card) => cardDraft(card.choice_id)));
    for (const [key, before] of candidates) {
      if (!open.has(key) && read(key) === before) settleCardDraft(key.slice(CARD.length));
    }
  } catch {
    // Try again on the next resync.
  }
}
