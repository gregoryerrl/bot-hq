import { invoke } from "@tauri-apps/api/core";
import { useState } from "react";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { SessionPause } from "../lib/bindings";
import { deleteWord, DELETE_TOO, LIST_CHANGED, worktreeLines, type AtClose } from "../lib/worktreeClose";
import { pausedByLine } from "../lib/pause";
import { cn } from "../lib/cn";
import { formatShort } from "../lib/time";
import { anyBusy, useActivityStore } from "../stores/activity";
import { PAUSE_DETAIL_WORDS } from "./agentState";
import { useAim } from "./useAim";
import { useStanding } from "./useRelayData";
import { busyBySlot } from "../stores/runtime";

const sentence = (s: string) => `${s.charAt(0).toUpperCase()}${s.slice(1)}.`;

/** A session's live state in words: what it waits on, as every Relay surface
 *  says it (`useStanding`: its open cards, its halt), then its Pause or a
 *  running turn from live activity or, until it arrives, the runtime snapshot. */
export function useSessionStateLine(sessionId: string) {
  const { cards, onlyYou, halt, standing, runtime } = useStanding(sessionId);
  const live = useActivityStore((s) => s.bySession[sessionId]);
  const activity = live ?? runtime?.activity;
  const detail = useActivityStore((s) => s.pauseDetailBySession[sessionId]) ??
    (live === undefined ? runtime?.pause_detail : null);
  const paused = activity === "paused";
  // A waiting card outranks busy in the activity word. The roster still
  // knows who is working. A live empty map supersedes an older snapshot.
  const busy = useActivityStore((s) => s.busyBySession[sessionId]) ?? (runtime ? busyBySlot(runtime) : undefined);
  const working = anyBusy(busy) || activity === "busy" || activity === "cancelling";
  const pause = useTauriQuery<SessionPause | null>("get_session_pause", { sessionId }, { enabled: paused });
  const only = onlyYou ? ` (${onlyYou})` : "";
  const waits = [
    ...(cards > 0 ? [`${cards === 1 ? `1 open card${only} waits` : `${cards} open cards${only} wait`} for you.`] : []),
    ...(halt ? [sentence(halt)] : []),
  ];
  const runs = paused
    ? `Paused${pause.data ? ` ${pausedByLine(pause.data, formatShort)}` : ""}${detail ? ` — ${PAUSE_DETAIL_WORDS[detail] ?? detail}` : ""}.`
    : working
      ? "A turn is running."
      : waits.length > 0
        ? null
        : activity === undefined && runtime === undefined
          ? "No live activity read; it may not be running."
          : runtime === null ? "Not running." : "Idle.";
  return { paused, standing, runtime, waits: waits.join(" "), line: [...waits, runs].filter(Boolean).join(" ") };
}

const PAUSE_HELP = "Pause stops its turn and holds every wake until it is resumed or sent a message.";
const CLOSE_HELP = "Close… asks first. It stops the runtime and archives the session; Reopen on its page brings it back.";

/**
 * A session's Pause, Resume and Close — the classic session's own commands,
 * nothing new: Pause (`cancel_session_turn`, the classic Stop), Resume
 * (`resume_session`), Close (`check_session_dirty`, a confirmation, then
 * `close_session` with archive, as the classic Close does). One state for the
 * buttons and the confirmation, which a page may draw apart: a project's
 * Control pane draws them together (`SessionControls`), Relay's session page
 * puts the buttons among its tools. No card is answered here.
 */
export function useSessionControls(sessionId: string) {
  const state = useSessionStateLine(sessionId);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<{ seen: AtClose | null; changed?: boolean } | null>(null);

  const run = async (command: string, args: Record<string, unknown>, answered?: (answer: unknown) => boolean) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const answer = await invoke(command, args);
      if (!answered?.(answer)) setConfirm(null);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };
  const askClose = async () => {
    if (busy) return;
    setError(null);
    let seen: AtClose | null = null;
    try {
      seen = await invoke<AtClose>("check_session_dirty", { sessionId });
    } catch {
      // The classic Close opens its confirmation whether or not the probe answers.
    }
    setConfirm({ seen });
  };

  return {
    ...state,
    busy,
    error,
    confirm,
    askClose: () => void askClose(),
    keepOpen: () => setConfirm(null),
    pause: () => void run("cancel_session_turn", { sessionId }),
    resume: () => void run("resume_session", { sessionId }),
    close: () => void run("close_session", { sessionId, archive: true }),
    /** With the word that the files listed here go with the worktree. An answer
     *  is another list: nothing was closed, and it is asked again. */
    closeAndDelete: (deleteShown: string) =>
      void run("close_session", { sessionId, archive: true, deleteShown }, (now) => {
        if (now) setConfirm({ seen: now as AtClose, changed: true });
        return !!now;
      }),
  };
}

type Controls = ReturnType<typeof useSessionControls>;

export function ControlButtons({ controls: c, closes = true }: { controls: Controls; closes?: boolean }) {
  return (
    <>
      {c.paused ? (
        <button type="button" className="rl-solid" disabled={c.busy} onClick={c.resume}>
          Resume
        </button>
      ) : (
        <button type="button" className="rl-soft" title={PAUSE_HELP} disabled={c.busy} onClick={c.pause}>
          Pause
        </button>
      )}
      {closes && (
        <button type="button" className="rl-soft" title={CLOSE_HELP} disabled={c.busy || c.confirm !== null} onClick={c.askClose}>
          Close…
        </button>
      )}
    </>
  );
}

/** What Close asks, and what the last of the three commands answered when it failed. */
export function ControlAsk({
  controls: { confirm, busy, error, close, closeAndDelete, keepOpen },
  noun,
  title,
}: {
  controls: Controls;
  noun: string;
  title: string;
}) {
  const what = `Close the ${noun} “${title}”`;
  const dirty = confirm?.seen?.dirty_count ?? 0;
  const word = deleteWord(confirm?.seen ?? null);
  return (
    <>
      {/* Another list is another question, drawn anew: an answer within one frame
          left the focus on the button, and a second Return deleted what nobody had read. */}
      {confirm && (
        <div key={JSON.stringify(confirm)} role="alertdialog" aria-label={what} className="rl-confirm">
          <p>
            {what}? Its runtime is stopped and the session archived.
            {dirty > 0
              ? ` ${dirty} uncommitted file${dirty === 1 ? " is" : "s are"} kept in its worktree, not committed.`
              : ""}
          </p>
          {confirm.changed && <p>{LIST_CHANGED}</p>}
          {worktreeLines(confirm.seen).map((line) => (
            <div key={line.text} className="rl-atclose">
              {line.text}
              {line.names.length > 0 && (
                <ul>
                  {line.names.map((name) => (
                    <li key={name}>{name}</li>
                  ))}
                </ul>
              )}
            </div>
          ))}
          <button type="button" className="rl-solid" disabled={busy} onClick={close}>
            Close it
          </button>
          {word && (
            <button type="button" className="rl-soft" disabled={busy} onClick={() => closeAndDelete(word)}>
              {DELETE_TOO}
            </button>
          )}
          <button type="button" className="rl-soft" disabled={busy} onClick={keepOpen}>
            Keep it open
          </button>
        </div>
      )}
      {error && (
        <p role="alert" className="rl-alert">
          {error}
        </p>
      )}
    </>
  );
}

/** `beside`: what stands above it and can move it when it changes. Pause acts at
 *  one click, among rows that open and close: it waits for the mouse as an open
 *  card does. So does what "Close…" asks, which comes after a read. */
export function SessionControls({
  sessionId,
  noun,
  title,
  beside,
  closes = true,
}: {
  sessionId: string;
  noun: string;
  title: string;
  beside: string;
  /** A project's Driver stays: bot-hq keeps one for each project. */
  closes?: boolean;
}) {
  const controls = useSessionControls(sessionId);
  const aim = useAim(`${beside} ${controls.line} ${JSON.stringify(controls.confirm)}`, { afterClick: true });
  return (
    <section
      className={cn("rl-record", aim.unaimed && "rl-unaimed")}
      aria-label="Control"
      onClickCapture={aim.onClickCapture}
    >
      {aim.hint}
      <h3>{controls.line}</h3>
      <div className="rl-controls">
        <ControlButtons controls={controls} closes={closes} />
      </div>
      <small>{PAUSE_HELP}</small>
      {closes && <small>{CLOSE_HELP}</small>}
      <ControlAsk controls={controls} noun={noun} title={title} />
    </section>
  );
}
