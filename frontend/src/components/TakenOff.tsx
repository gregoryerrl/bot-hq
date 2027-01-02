import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useLayoutEffect, useState } from "react";
import { Link } from "react-router-dom";
import { refreshDocuments } from "../hooks/useSessionDocuments";
import { errorMessage } from "../hooks/useInvoke";
import type { SettledDocument } from "../lib/bindings";
import { driverWords } from "../lib/cardNotes";
import { formatShort } from "../lib/time";
import { byHand } from "../relay/byHand";
import { relayDocPath } from "../relay/shellSetting";
import { useAim } from "../relay/useAim";
import { useKept } from "../relay/useKeptScroll";

const SETTLED = "list_settled_documents";

/** `kept`: Relay's own lists, whose read stays for the way back to them. It has
 *  a key of its own, under the same name: a read shared with the panes would
 *  stay for them too. */
const useSettled = (kept: boolean, watch = false) =>
  useQuery({
    queryKey: [SETTLED, {}, ...(kept ? ["kept"] : [])],
    queryFn: () => invoke<SettledDocument[]>(SETTLED, {}),
    ...(watch ? { enabled: false } : { refetchOnWindowFocus: "always" as const }),
    ...(kept && { gcTime: Infinity }),
  });

/** One shared read, independent of the open and Done pages. A window left
 * open across an expiry loses the line too. The host checks expiry again.
 * `kept`: see `useSettled`. */
export function useSettlements(kept = false) {
  const read = useSettled(kept);
  const [, refresh] = useState(0);
  const now = Date.now();
  const rows = (read.data ?? []).filter((r) => Date.parse(r.expires_at) > now);
  const next = rows.reduce((at, row) => Math.min(at, Date.parse(row.expires_at)), Infinity);
  useEffect(() => {
    if (!Number.isFinite(next)) return;
    const timer = window.setTimeout(() => refresh((n) => n + 1), Math.max(1, next - Date.now()));
    return () => window.clearTimeout(timer);
  }, [next]);
  return rows;
}

export function TakenOff({ rows, above, openDoc, list, keep, titleOf, onLayout }: {
  rows: SettledDocument[];
  above: string;
  openDoc?: (slug: string) => void;
  /** What a project's Documents are kept to, for the way back from one of these. */
  list?: Record<string, string>;
  /** The name under which it stays open there. */
  keep?: string;
  /** On Day and in a project's Documents this list sits above guarded Done buttons. */
  titleOf?: (id: string) => string | undefined;
  onLayout?: (layout: string) => void;
}) {
  const [expanded, setExpanded] = useKept(keep, false);
  const client = useQueryClient();
  // Observe the parent's shared read without issuing another. A failed
  // refresh still has its previous rows, even when this project has none.
  const { isLoadingError } = useSettled(!!titleOf, true);
  const put = useMutation({
    mutationFn: (row: SettledDocument) => invoke("put_document_back", { id: row.id, auditId: row.audit_id }),
    onSettled: (_data, _error, row) => refreshDocuments(client, row.session_id),
  });
  const layout = JSON.stringify([expanded, isLoadingError, put.isError,
    ...rows.map((r) => [r.audit_id, titleOf?.(r.session_id), titleOf?.(r.source_session)])]);
  useLayoutEffect(() => onLayout?.(layout), [layout, onLayout]);
  const aim = useAim(above + layout, { afterClick: true });
  if (isLoadingError) return <p role="alert">Could not read which documents were taken off your list.</p>;
  if (!rows.length && !put.isError) return null;
  return (
    <div className={titleOf ? "rl-taken" : "max-h-48 min-w-0 shrink-0 overflow-y-auto overflow-x-hidden px-3 py-1 font-body-md text-body-md [overflow-wrap:anywhere]"}>
      {aim.hint}
      {put.isError && <p role="alert">Could not put it back. {errorMessage(put.error)}</p>}
      {rows.length > 0 && (
        <button type="button" className={titleOf ? "rl-soft" : "underline"} aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
          Taken off · {rows.length}
        </button>
      )}
      {expanded && rows.map((r) => (
        <div className={titleOf ? "rl-takenrow" : "my-2 border-l-2 border-outline-variant pl-2"} key={r.audit_id}>
          {openDoc ? (
            <button type="button" className="underline" onClick={() => openDoc(r.slug)}>{r.slug}</button>
          ) : (
            <Link to={relayDocPath(r.session_id, r.slug, list)} className="underline">{r.slug} · {titleOf?.(r.session_id) ?? r.session_id}</Link>
          )}
          {titleOf ? (
            <p>Taken off by {driverWords(titleOf(r.source_session) ?? r.source_session)} — {r.why}</p>
          ) : (
            <p>Taken off by {r.source_slug} of {r.source_session}: {r.why}</p>
          )}
          <time dateTime={r.at} title={r.at}>{formatShort(r.at)}</time>{" "}
          <button type="button" className={titleOf ? "rl-soft" : "underline disabled:opacity-50"} aria-label={`Put it back: ${r.slug}`}
            disabled={put.isPending} onClickCapture={aim.onClickCapture}
            onClick={(e) => { if (e.detail < 2 && byHand(e.nativeEvent)) put.mutate(r); }}>
            Put it back
          </button>
        </div>
      ))}
    </div>
  );
}
