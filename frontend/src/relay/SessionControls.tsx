import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { SessionPause } from "../lib/bindings";
import { pausedByLine } from "../lib/pause";
import { formatShort } from "../lib/time";
import { useActivityStore } from "../stores/activity";
import { PAUSE_DETAIL_WORDS } from "./agentState";
import { useStanding } from "./useRelayData";

const sentence = (s: string) => `${s.charAt(0).toUpperCase()}${s.slice(1)}.`;

/** A session's live state in words: what it waits on, as every Relay surface
 *  says it (`useStanding`: its open cards, its halt), then its Pause or a
 *  running turn from the activity store and its Pause record. */
export function useSessionStateLine(sessionId: string) {
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  const detail = useActivityStore((s) => s.pauseDetailBySession[sessionId]);
  const paused = activity === "paused";
  const pause = useTauriQuery<SessionPause | null>("get_session_pause", { sessionId }, { enabled: paused });
  const { cards, halt } = useStanding(sessionId);
  const waits = [
    ...(cards > 0 ? [`${cards === 1 ? "1 open card waits" : `${cards} open cards wait`} for you.`] : []),
    ...(halt ? [sentence(halt)] : []),
  ];
  const runs = paused
    ? `Paused${pause.data ? ` ${pausedByLine(pause.data, formatShort)}` : ""}${detail ? ` — ${PAUSE_DETAIL_WORDS[detail] ?? detail}` : ""}.`
    : activity === "busy" || activity === "cancelling"
      ? "A turn is running."
      : waits.length > 0
        ? null
        : activity === undefined
          ? "No live activity read; it may not be running."
          : "Idle.";
  return { paused, line: [...waits, runs].filter(Boolean).join(" ") };
}

/**
 * A session's Pause, Resume and Close — the classic session's own commands,
 * nothing new: Pause (`cancel_session_turn`, the classic Stop), Resume
 * (`resume_session`), Close (`check_session_dirty`, a confirmation, then
 * `close_session` with archive, as the classic Close does). The radio's
 * Control pane and Relay's session page share it. No card is answered here.
 */
export function SessionControls({ sessionId, noun }: { sessionId: string; noun: string }) {
  const { paused, line } = useSessionStateLine(sessionId);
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

  return (
    <section className="rl-record" aria-label="Control">
      <h3>{line}</h3>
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
        <div role="alertdialog" aria-label={`Close this ${noun}`} className="rl-confirm">
          <p>
            Close this {noun}? Its runtime is stopped and the session archived.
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
  );
}
