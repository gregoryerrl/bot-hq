import { useLayoutEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { SessionDocumentSummary, SessionDocumentView } from "../lib/bindings";
import { errorMessage, useTauriQuery } from "./useInvoke";

export function useSessionDocuments(sessionId: string) {
  return useTauriQuery<SessionDocumentSummary[]>("session_doc_list", { sessionId });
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

  useLayoutEffect(() => {
    if (slug === null) {
      setRead(undefined);
      return;
    }
    // A named read can already have returned the revision just listed.
    if (shown?.doc && shown.doc.id === id && shown.doc.updated_at === updated_at && shown.bytes === bytes) {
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
