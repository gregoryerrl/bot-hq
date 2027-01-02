import { useLayoutEffect, useState } from "react";
import type { Query, QueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import type { SessionDocumentSummary, SessionDocumentView } from "../lib/bindings";
import { errorMessage, useTauriQuery } from "./useInvoke";

export function useSessionDocuments(sessionId: string) {
  return useTauriQuery<SessionDocumentSummary[]>("session_doc_list", { sessionId });
}

function refreshPass() {
  let finish!: () => void;
  const done = new Promise<void>((resolve) => { finish = resolve; });
  return { done, finish };
}

type Refresh = {
  next?: ReturnType<typeof refreshPass>;
  stop: () => void;
};

const refreshes = new WeakMap<QueryClient, Map<string, Refresh>>();

export function clearDocumentRefreshes(client: QueryClient) {
  refreshes.get(client)?.forEach((entry) => entry.stop());
  refreshes.delete(client);
}

// Each cached query has its own bounded window. A slow read in one session
// must not hold up another session or the global FOR YOU and settled lists.
function schedule(client: QueryClient, query: Query) {
  const jobs = refreshes.get(client) ?? new Map<string, Refresh>();
  refreshes.set(client, jobs);
  const key = query.queryHash;
  const previous = jobs.get(key);
  if (previous) return (previous.next ??= refreshPass()).done;

  const first = refreshPass();
  let current: ReturnType<typeof refreshPass> | undefined;
  const job: Refresh = {
    next: first,
    stop: () => {
      clearTimeout(timer);
      jobs.delete(key);
      current?.finish();
      job.next?.finish();
    },
  };
  jobs.set(key, job);
  const timer = setTimeout(async () => {
    const match = { queryKey: query.queryKey, exact: true };
    try {
      while (job.next && jobs.has(key)) {
        // New events now belong to the following pass. In particular, Put
        // Back need only wait for the first read covering its own write.
        current = job.next;
        job.next = undefined;
        // Invalidation alone can reuse a first read started before the
        // change. Detach it even when the underlying IPC can't be stopped.
        await client.cancelQueries(match);
        if (!jobs.has(key)) return;
        await client.invalidateQueries(match);
        current.finish();
        current = undefined;
      }
    } finally {
      job.stop();
    }
  }, 50);
  return first.done;
}

/** Only a lost-event resync omits the session. Local mutations and their
 * doc_changed echo share the same work, including Put Back's completion. */
export function refreshDocuments(client: QueryClient, sessionId?: string) {
  const cache = client.getQueryCache();
  const lists = sessionId === undefined
    ? cache.findAll({ queryKey: ["session_doc_list"] })
    : cache.findAll({ queryKey: ["session_doc_list", { sessionId }], exact: true });
  return Promise.all([
    ...lists,
    ...cache.findAll({ queryKey: ["list_action_items"] }),
    ...cache.findAll({ queryKey: ["list_settled_documents"] }),
    ...cache.findAll({ queryKey: ["list_project_documents"] }),
  ].map((query) => schedule(client, query)));
}

type Revision = Pick<SessionDocumentSummary, "id" | "updated_at" | "bytes">;
type Read = {
  sessionId: string;
  slug: string;
  doc?: SessionDocumentView;
  bytes?: number;
  error?: string;
  pending: boolean;
};

/** The list is a signal to read, never the source of an edit's base. Keep
 * one whole response here for the mounted article, outside the query cache.
 * A direct archive link has a name but no list revision. */
export function useSessionDocument(sessionId: string, slug: string | null, revision?: Revision) {
  const [read, setRead] = useState<Read>();
  const [attempt, setAttempt] = useState(0);
  const { id, updated_at, bytes } = revision ?? {};
  const shown = read?.sessionId === sessionId && read.slug === slug ? read : undefined;
  const matches = !!shown?.doc && shown.doc.id === id && shown.doc.updated_at === updated_at && shown.bytes === bytes;

  useLayoutEffect(() => {
    if (slug === null) {
      setRead(undefined);
      return;
    }
    // A named read can already have returned the revision just listed.
    if (matches) {
      if (shown.pending || shown.error) setRead({ ...shown, pending: false, error: undefined });
      return;
    }
    setRead({ ...shown, sessionId, slug, pending: true, error: undefined });
    return startRead(sessionId, slug, setRead);
    // Only a new name, list tuple or explicit retry starts a read. Depending
    // on the response would loop when it arrives ahead of the list.
  }, [sessionId, slug, id, updated_at, bytes, attempt]);

  return {
    doc: shown?.doc,
    current: matches && !shown.pending && !shown.error,
    error: shown?.error,
    pending: slug !== null && (shown?.pending ?? true),
    retry: () => setAttempt((n) => n + 1),
  };
}

// The cleanup and in-flight request need no reference to an older body.
function startRead(sessionId: string, slug: string, setRead: React.Dispatch<React.SetStateAction<Read | undefined>>) {
  let active = true;
  async function load() {
    // StrictMode can immediately dispose the first mount.
    await Promise.resolve();
    if (!active) return;
    try {
      const doc = await invoke<SessionDocumentView | null>("session_doc_read", { sessionId, slug });
      if (!active) return;
      if (!doc) throw new Error(`Document “${slug}” was not found.`);
      if (doc.session_id !== sessionId || doc.slug !== slug) throw new Error("Unexpected document.");
      setRead({ sessionId, slug, doc, bytes: new TextEncoder().encode(doc.body).length, pending: false });
    } catch (e) {
      if (active) setRead((old) => ({ ...old, sessionId, slug, error: errorMessage(e), pending: false }));
    }
  }
  void load();
  return () => { active = false; };
}
