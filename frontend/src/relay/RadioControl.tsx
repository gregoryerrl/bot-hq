import { useLayoutEffect, useMemo, useRef } from "react";
import { Link } from "react-router-dom";
import { ContextMeter } from "../components/ContextMeter";
import { useTauriQuery } from "../hooks/useInvoke";
import type { ContextReadingView, SessionDocumentView } from "../lib/bindings";
import { participantRuntime, useParticipantLabels } from "../lib/participants";
import { useContextStore } from "../stores/context";
import { newestPart, RelayMarkdown } from "./RelayMarkdown";
import { SessionControls } from "./SessionControls";
import { relayDocPath, relaySessionPath } from "./shellSetting";
import type { Station } from "./stations";
import { When } from "./When";

/** The slug of the document a Driver keeps its log in. */
export const DRIVER_LOG_SLUG = "driver-log";

const sessionPath = relaySessionPath;

/** The session's documents, on the classic document pane's own query key (so
 *  `doc_changed` refreshes both). */
function useDocs(sessionId: string) {
  return useTauriQuery<SessionDocumentView[]>("session_doc_search", { sessionId });
}

/** A document's body, its Markdown drawn; of a long one the newest part, with
 *  the way to all of it. */
function DocBody({ doc, sessionId }: { doc: SessionDocumentView; sessionId: string }) {
  const { text, cut } = useMemo(() => newestPart(doc.body), [doc.body]);
  return (
    <section className="rl-doc" aria-label={doc.slug}>
      <small>
        {doc.slug} · updated <When at={doc.updated_at} />
      </small>
      {cut && (
        <p className="rl-earlier">
          Its newest part. Earlier entries are in <Link to={relayDocPath(sessionId, doc.slug)}>the whole document</Link>.
        </p>
      )}
      <RelayMarkdown text={text} />
    </section>
  );
}

/** The tuned Driver's log: its `driver-log` document, as it stands, opened
 *  at its newest end — Drivers write newest last, and a log runs to megabytes.
 *  Only the opening is placed: a later refresh leaves the user's scroll be. */
export function RadioLog({ station }: { station: Station }) {
  const docs = useDocs(station.sessionId);
  const log = docs.data?.find((d) => d.slug === DRIVER_LOG_SLUG);
  const pane = useRef<HTMLDivElement>(null);
  const placed = useRef<string | null>(null);
  const hasLog = log !== undefined;
  useLayoutEffect(() => {
    const el = pane.current;
    if (!el || !hasLog || placed.current === station.sessionId) return;
    placed.current = station.sessionId;
    el.scrollTop = el.scrollHeight;
  }, [hasLog, station.sessionId]);
  return (
    <div className="rl-rscroll" ref={pane} data-testid="radio-log">
      {docs.isError && (
        <p role="alert" className="rl-alert">
          Could not read this Driver's documents.
        </p>
      )}
      {docs.isPending && <p className="rl-empty">Reading its documents…</p>}
      {docs.isSuccess &&
        (log ? (
          <DocBody doc={log} sessionId={station.sessionId} />
        ) : (
          <p className="rl-empty">
            This Driver keeps no <code>{DRIVER_LOG_SLUG}</code> document.{" "}
            <Link to={sessionPath(station.sessionId)}>Open the session</Link>
          </p>
        ))}
    </div>
  );
}

/** The live meter starts empty at each start of bot-hq and fills when a turn
 *  ends. Until then: the last reading on record, with its time, or why there
 *  is none. */
function StoredReading({ sessionId, slug, name }: { sessionId: string; slug: string; name: string }) {
  const { data, isPending, isError } = useTauriQuery<ContextReadingView[]>("list_participant_context_readings", { sessionId, slug });
  if (isPending) return <span> — reading its record…</span>;
  if (isError) return <span> — its record could not be read</span>;
  const last = data.at(-1);
  if (!last) return <span> — no reading yet: one is taken when a turn ends</span>;
  if (last.verdict !== "usable" || last.used_tokens === null || last.reported_window === null) {
    return (
      <span>
        {" — its last turn, "}
        <When at={last.created_at} />, gave no usable reading
      </span>
    );
  }
  return (
    <>
      <ContextMeter context={{ usedTokens: last.used_tokens, contextWindow: last.reported_window }} name={name} />
      <span>
        {" at the end of its last turn, "}
        <When at={last.created_at} />
      </span>
    </>
  );
}

/**
 * The tuned Driver's controls: Pause, Resume and Close (`SessionControls`,
 * the classic session's own commands, shared with Relay's session page);
 * each Driver participant's context meter (the classic `ContextMeter`); and
 * links to its handoff documents. No card is answered here.
 */
export function RadioControl({ station }: { station: Station }) {
  const sessionId = station.sessionId;
  const { participants, labels } = useParticipantLabels(sessionId);
  const context = useContextStore((s) => s.bySession[sessionId]);
  const docs = useDocs(sessionId);
  const drivers = participants.filter((p) => station.slugs.includes(p.slug));
  const handoffs = (docs.data ?? []).filter((d) => station.slugs.some((s) => d.slug === `handoff-${s}`));

  return (
    <div className="rl-rscroll">
      {/* Keyed: a Close confirmation opened on one station must not carry
          over to the next station's session. */}
      <SessionControls key={sessionId} sessionId={sessionId} noun="Driver session" />
      <section className="rl-record" aria-label="Context">
        <h3>Context</h3>
        {drivers.length === 0 && <p className="rl-empty">Reading its roster…</p>}
        {drivers.map((p) => {
          const name = labels[p.slug] ?? "Driver";
          const reading = participantRuntime(context, participants, p);
          return (
            <p key={p.slug} className="rl-meter">
              {name}
              {reading ? (
                <ContextMeter context={reading} name={name} />
              ) : (
                <StoredReading sessionId={sessionId} slug={p.slug} name={name} />
              )}
            </p>
          );
        })}
      </section>
      <section className="rl-record" aria-label="Handoff">
        <h3>Handoff</h3>
        {docs.isError && (
          <p role="alert" className="rl-alert">
            Could not read its handoff document.
          </p>
        )}
        {docs.isPending && <p>Reading its documents…</p>}
        {docs.isSuccess && handoffs.length === 0 && <p>No handoff document yet.</p>}
        {handoffs.map((d) => (
          <p key={d.slug}>
            <Link to={relayDocPath(sessionId, d.slug)}>{d.slug}</Link>, updated <When at={d.updated_at} />
          </p>
        ))}
      </section>
      <p className="rl-rfoot">
        <Link to={sessionPath(sessionId)}>Open the whole session</Link>
      </p>
    </div>
  );
}
