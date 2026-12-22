import { invoke } from "@tauri-apps/api/core";
import { useLayoutEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { ContextMeter } from "../components/ContextMeter";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { SessionDocumentView, SessionPause } from "../lib/bindings";
import { participantRuntime, useParticipantLabels } from "../lib/participants";
import { pausedByLine } from "../lib/pause";
import { formatTimestamp } from "../lib/time";
import { useActivityStore } from "../stores/activity";
import { useContextStore } from "../stores/context";
import { PAUSE_DETAIL_WORDS } from "./agentState";
import { HOSTED_BASE } from "./shellSetting";
import type { Station } from "./stations";

/** The slug of the document a Driver keeps its log in. */
export const DRIVER_LOG_SLUG = "driver-log";

const sessionPath = (id: string) => `${HOSTED_BASE}/sessions/${encodeURIComponent(id)}`;

/** The session's documents, on the classic document pane's own query key (so
 *  `doc_changed` refreshes both). */
function useDocs(sessionId: string) {
  return useTauriQuery<SessionDocumentView[]>("session_doc_search", { sessionId });
}

/** A document's body as written, plain text. */
function DocBody({ doc }: { doc: SessionDocumentView }) {
  return (
    <section className="rl-record rl-doc" aria-label={doc.slug}>
      <small>
        {doc.slug} · updated {formatTimestamp(doc.updated_at)}
      </small>
      <pre>{doc.body}</pre>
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
          <DocBody doc={log} />
        ) : (
          <p className="rl-empty">
            This Driver keeps no <code>{DRIVER_LOG_SLUG}</code> document.{" "}
            <Link to={sessionPath(station.sessionId)}>Open the session</Link>
          </p>
        ))}
    </div>
  );
}

/**
 * The tuned Driver's controls — the classic session's own commands, nothing
 * new: Pause (`cancel_session_turn`, the classic Stop), Resume
 * (`resume_session`), Close (`check_session_dirty`, a confirmation, then
 * `close_session` with archive, as the classic Close does); each participant's
 * context meter (the classic `ContextMeter`); and its handoff documents. No
 * card is answered here.
 */
export function RadioControl({ station }: { station: Station }) {
  const sessionId = station.sessionId;
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  const detail = useActivityStore((s) => s.pauseDetailBySession[sessionId]);
  const paused = activity === "paused";
  const pause = useTauriQuery<SessionPause | null>("get_session_pause", { sessionId }, { enabled: paused });
  const { participants, labels } = useParticipantLabels(sessionId);
  const context = useContextStore((s) => s.bySession[sessionId]);
  const docs = useDocs(sessionId);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<{ dirty: number | null } | null>(null);

  const run = async (command: string, args: Record<string, unknown>) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await invoke(command, args);
      setConfirm(null);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  const askClose = async () => {
    if (busy) return;
    setError(null);
    let dirty: number | null = null;
    try {
      dirty = (await invoke<{ dirty_count: number }>("check_session_dirty", { sessionId })).dirty_count;
    } catch {
      // The classic Close opens its confirmation whether or not the probe answers.
    }
    setConfirm({ dirty });
  };

  const drivers = participants.filter((p) => station.slugs.includes(p.slug));
  const handoffs = (docs.data ?? []).filter((d) => station.slugs.some((s) => d.slug === `handoff-${s}`));
  const state =
    activity === undefined
      ? "No live activity read; it may not be running."
      : paused
        ? `Paused${pause.data ? ` ${pausedByLine(pause.data)}` : ""}${detail ? ` — ${PAUSE_DETAIL_WORDS[detail] ?? detail}` : ""}.`
        : activity === "busy" || activity === "cancelling"
          ? "A turn is running."
          : activity === "awaiting_user"
            ? "It waits for you."
            : "Idle.";

  return (
    <div className="rl-rscroll">
      <section className="rl-record" aria-label="Control">
        <h3>{state}</h3>
        <div className="rl-controls">
          {paused ? (
            <button type="button" className="rl-solid" disabled={busy} onClick={() => void run("resume_session", { sessionId })}>
              Resume
            </button>
          ) : (
            <button type="button" className="rl-soft" disabled={busy} onClick={() => void run("cancel_session_turn", { sessionId })}>
              Pause
            </button>
          )}
          <button type="button" className="rl-soft" disabled={busy || confirm !== null} onClick={() => void askClose()}>
            Close…
          </button>
        </div>
        <small>Pause stops its turn and holds every wake until it is resumed or sent a message.</small>
        {confirm && (
          <div role="alertdialog" aria-label="Close this Driver session" className="rl-confirm">
            <p>
              Close this Driver session? Its runtime is stopped and the session archived.
              {confirm.dirty !== null && confirm.dirty > 0
                ? ` ${confirm.dirty} uncommitted file${confirm.dirty === 1 ? " is" : "s are"} kept in its worktree, not committed.`
                : ""}
            </p>
            <button type="button" className="rl-solid" disabled={busy} onClick={() => void run("close_session", { sessionId, archive: true })}>
              Close it
            </button>
            <button type="button" className="rl-soft" disabled={busy} onClick={() => setConfirm(null)}>
              Keep it open
            </button>
          </div>
        )}
        {error && (
          <p role="alert" className="rl-alert">
            {error}
          </p>
        )}
      </section>
      <section className="rl-record" aria-label="Context">
        <h3>Context</h3>
        {drivers.length === 0 && <p className="rl-empty">Reading its roster…</p>}
        {drivers.map((p) => {
          const name = labels[p.slug] ?? "Driver";
          const reading = participantRuntime(context, participants, p);
          return (
            <p key={p.slug} className="rl-meter">
              {name}
              {reading ? <ContextMeter context={reading} name={name} /> : <span> — no reading yet</span>}
            </p>
          );
        })}
      </section>
      <section aria-label="Handoff">
        {docs.isError && (
          <p role="alert" className="rl-alert">
            Could not read its handoff document.
          </p>
        )}
        {docs.isSuccess && handoffs.length === 0 && <p className="rl-empty">No handoff document yet.</p>}
        {handoffs.map((d) => (
          <DocBody key={d.slug} doc={d} />
        ))}
      </section>
      <p>
        <Link to={sessionPath(sessionId)}>Open the whole session</Link>
      </p>
    </div>
  );
}
