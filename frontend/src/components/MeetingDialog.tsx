import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQueryClient } from "@tanstack/react-query";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import { closeLink, openLink, setMicEnabled, type MeetingLink } from "../lib/meetingRtc";
import { cn } from "../lib/cn";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import type { MeetingHoldView } from "./WorkHoldBanner";

/** Mirrors of the Rust meeting views (raw invoke, so no binding needed). */
interface MeetingModel {
  id: string;
  display_name: string;
  model_name: string;
}
interface TranscriptRow {
  meeting_no: number;
  run_id: number;
  role: string;
  source: string;
  text: string;
  at: string;
}
interface MeetingView {
  hold: MeetingHoldView;
  run_id: number | null;
  phase: string | null;
  model_id: string | null;
  transcript: TranscriptRow[];
}
interface MeetingEvent {
  session_id: string;
  run_id: number;
  kind: string;
  role: string | null;
  text: string | null;
}

type Status = "idle" | "starting" | "connecting" | "live" | "ending" | "error";

/** One Start request of this dialog. The backend ties the run to `id`: only
 *  this request may connect, type to or end it, a newer request stops it, and
 *  a cancelled one stops before it creates or replaces anything (EYES-2
 *  2b389712). `runId` is null until the Start answers. */
interface Attempt {
  sessionId: string;
  id: string;
  runId: number | null;
}

/** A fresh request id, unique across dialogs, sessions and reloads. */
function newAttemptId(): string {
  const c = globalThis.crypto as Crypto | undefined;
  if (typeof c?.randomUUID === "function") return c.randomUUID();
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
}

/** Tell the backend a request is over: its start stops and its run, if any,
 *  ends. Settles every cleanup on the request's own path — repeated calls
 *  are harmless, and another request's run is never touched. */
function endAttempt(a: Attempt) {
  void invoke("meeting_end", { sessionId: a.sessionId, runId: a.runId, attempt: a.id }).catch(() => {});
}

const ROLE_LABEL: Record<string, string> = {
  user: "You",
  assistant: "Meeting",
  check: "Checking",
  research: "Found",
  system: "bot-hq",
};

/**
 * The session's voice meeting (plan of s-fcf14763, slice 1): a read-only Codex
 * researcher behind a realtime voice, outside the turn ring. Start requests a
 * work hold by default; closing or ending the meeting never releases it — the
 * banner's Resume work does. The transcript is saved and re-readable.
 *
 * Every await re-checks the request it started for (EYES-2 68a5d6bc): an End,
 * a close or a session switch while the Start, the microphone prompt or the
 * connect is pending abandons that request and stops its tracks. Ownership of
 * the run lives in the backend, keyed by session and request, so it survives
 * this dialog's remounts (EYES-2 2b389712).
 */
export function MeetingDialog({
  sessionId,
  open,
  onClose,
}: {
  sessionId: string;
  open: boolean;
  onClose: () => void;
}) {
  const queryClient = useQueryClient();
  const { data: models } = useTauriQuery<MeetingModel[]>("meeting_models", {}, { enabled: open });
  const { data: view } = useTauriQuery<MeetingView>("meeting_get", { sessionId }, { enabled: open });
  const [modelId, setModelId] = useState<string>("");
  const [holdWork, setHoldWork] = useState(true);
  const [status, setStatus] = useState<Status>("idle");
  const [error, setError] = useState<string | null>(null);
  const [micNote, setMicNote] = useState<string | null>(null);
  const [muted, setMuted] = useState(false);
  const [rows, setRows] = useState<TranscriptRow[]>([]);
  const [partial, setPartial] = useState<Record<string, string>>({});
  const [checking, setChecking] = useState(false);
  const [text, setText] = useState("");
  // The request this view is showing, or null. Every continuation compares
  // its own request object with it after each await — never a bare run
  // number, which repeats across sessions.
  const attemptRef = useRef<Attempt | null>(null);
  const linkRef = useRef<MeetingLink | null>(null);
  const audioRef = useRef<HTMLAudioElement | null>(null);
  const listRef = useRef<HTMLDivElement | null>(null);

  // The saved transcript and the remembered model, on open.
  useEffect(() => {
    if (!view) return;
    setRows(view.transcript);
    if (!modelId && view.model_id) setModelId(view.model_id);
  }, [view, modelId]);
  useEffect(() => {
    if (!modelId && models && models.length > 0) setModelId(models[0].id);
  }, [models, modelId]);
  useEffect(() => {
    const el = listRef.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [rows, partial]);

  useTauriEvent<MeetingEvent>(
    "meeting:event",
    (e) => {
      const a = attemptRef.current;
      if (!a || e.session_id !== a.sessionId || e.run_id !== a.runId) return;
      if (e.kind === "final" || e.kind === "check" || e.kind === "research" || e.kind === "error") {
        const role = e.role ?? "system";
        if (e.kind === "final") setPartial((p) => ({ ...p, [role]: "" }));
        if (e.kind === "check") setChecking(true);
        if (e.kind === "research" || (e.kind === "final" && role === "assistant")) setChecking(false);
        setRows((r) => [
          ...r,
          { meeting_no: e.run_id, run_id: e.run_id, role, source: e.kind, text: e.text ?? "", at: new Date().toISOString() },
        ]);
      } else if (e.kind === "closed") {
        teardown();
      }
    },
    [sessionId],
  );

  const teardown = () => {
    const a = attemptRef.current;
    attemptRef.current = null;
    closeLink(linkRef.current, audioRef.current);
    linkRef.current = null;
    setPartial({});
    setChecking(false);
    setStatus("idle");
    // Even before the Start answered: the backend withdraws the request, so
    // a start still in progress stops and creates nothing.
    if (a) endAttempt(a);
    void queryClient.invalidateQueries({ queryKey: ["meeting_hold_get", { sessionId }] });
  };

  // Closing the dialog ends the meeting (the hold stays).
  useEffect(() => {
    // Unconditionally: a Start still pending has no run yet, and must be
    // cancelled too (EYES-2 b425dfff).
    if (!open) teardown();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);
  // Leaving the session (or the view) ends its meeting; the next session's
  // dialog starts clean (EYES-2 3412696c).
  useEffect(() => {
    setRows([]);
    return () => teardown();
  }, [sessionId]); // eslint-disable-line react-hooks/exhaustive-deps

  const start = async () => {
    setError(null);
    setMicNote(null);
    // Started inside the click, so the remote voice may play.
    const audio = new Audio();
    audio.autoplay = true;
    void audio.play().catch(() => {});
    audioRef.current = audio;
    setStatus("starting");
    const a: Attempt = { sessionId, id: newAttemptId(), runId: null };
    attemptRef.current = a;
    const mine = () => attemptRef.current === a;
    let link: MeetingLink | null = null;
    try {
      const started = await invoke<{ run_id: number; meeting_no: number }>("meeting_start", {
        sessionId: a.sessionId,
        modelId,
        holdWork,
        attempt: a.id,
      });
      a.runId = started.run_id;
      if (!mine()) {
        // Cancelled while starting: end this request's own run. The backend
        // never hands it to another request, so this cannot stop a newer
        // meeting, in this view or a remounted one.
        endAttempt(a);
        return;
      }
      void queryClient.invalidateQueries({ queryKey: ["meeting_hold_get", { sessionId: a.sessionId }] });
      link = await openLink(audio);
      if (!mine()) {
        closeLink(link, null);
        return;
      }
      linkRef.current = link;
      if (link.micError) setMicNote(`No microphone (${link.micError}). You can still listen and type.`);
      setStatus("connecting");
      const answer = await invoke<string>("meeting_connect", {
        sessionId: a.sessionId,
        runId: a.runId,
        attempt: a.id,
        offerSdp: link.offerSdp,
      });
      // Cancelled meanwhile: the teardown closed this link and ended the run.
      if (!mine()) return;
      await link.pc.setRemoteDescription({ type: "answer", sdp: answer });
      if (!mine()) return;
      setMicEnabled(link, !muted);
      setStatus("live");
    } catch (err) {
      if (!mine()) {
        // A cancelled request's failure releases only its own resources.
        closeLink(link, null);
        endAttempt(a);
        return;
      }
      setError(errorMessage(err));
      teardown();
      setStatus("error");
    }
  };

  const send = async () => {
    const a = attemptRef.current;
    const body = text.trim();
    if (!a || a.runId === null || !body) return;
    setText("");
    try {
      await invoke("meeting_send_text", { sessionId: a.sessionId, runId: a.runId, attempt: a.id, text: body });
    } catch (err) {
      if (attemptRef.current === a) setError(errorMessage(err));
    }
  };

  const toggleMute = () => {
    const next = !muted;
    setMuted(next);
    setMicEnabled(linkRef.current, !next);
  };

  const live = status === "live";
  const busy = status === "starting" || status === "connecting";
  const noModels = models !== undefined && models.length === 0;

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="Meeting"
      size="lg"
      footer={
        <div className="flex w-full flex-wrap items-center gap-2">
          {status === "idle" || status === "error" ? (
            <Button onClick={() => void start()} disabled={!modelId || noModels}>
              Start meeting
            </Button>
          ) : (
            <Button variant="secondary" onClick={() => teardown()}>
              End meeting
            </Button>
          )}
          <Button variant="ghost" onClick={toggleMute} disabled={!live || !linkRef.current?.mic}>
            {muted ? "Unmute" : "Mute"}
          </Button>
          <span className="ml-auto font-code-sm text-code-sm text-muted">
            {busy ? (status === "starting" ? "Starting…" : "Connecting…") : live ? (checking ? "Live · checking…" : "Live") : "Not in a meeting"}
          </span>
        </div>
      }
    >
      <div className="flex h-full min-h-0 flex-col gap-3">
        {(status === "idle" || status === "error") && (
          <div className="flex flex-wrap items-center gap-4 font-code-sm text-code-sm">
            <label className="flex items-center gap-2">
              Research model
              <select
                aria-label="Research model"
                className="rounded border border-outline-variant bg-surface-container-lowest px-1.5 py-0.5"
                value={modelId}
                onChange={(e) => setModelId(e.target.value)}
              >
                {(models ?? []).map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.display_name}
                  </option>
                ))}
              </select>
            </label>
            <label className="flex items-center gap-2">
              <input type="checkbox" checked={holdWork} onChange={(e) => setHoldWork(e.target.checked)} />
              Hold work while we talk
            </label>
          </div>
        )}
        {noModels && (
          <p className="font-code-sm text-code-sm text-muted">
            The meeting needs a Codex model row with a signed-in Codex home (Settings → Models).
          </p>
        )}
        {view?.hold?.hold?.active && (
          <p className="font-code-sm text-code-sm text-muted">
            Work is held. Ending the meeting keeps it held; use Resume work above the composer to release it.
          </p>
        )}
        {micNote && <p className="font-code-sm text-code-sm text-warning">{micNote}</p>}
        {error && (
          <p role="alert" className="break-words font-code-sm text-code-sm text-error">
            {error}
          </p>
        )}
        <div
          ref={listRef}
          aria-label="Meeting transcript"
          className="min-h-0 flex-1 space-y-1.5 overflow-y-auto overflow-x-hidden rounded border border-outline-variant p-2"
        >
          {rows.length === 0 && !live && (
            <p className="font-code-sm text-code-sm text-muted">No meeting yet in this session.</p>
          )}
          {rows.map((r, i) => (
            <div key={`${r.at}-${i}`} className={cn("font-body-md text-body-md", r.role === "check" && "text-muted")}>
              <span className="mr-2 font-label-caps text-label-caps text-primary">{ROLE_LABEL[r.role] ?? r.role}</span>
              <span className="break-words">{r.text}</span>
            </div>
          ))}
          {Object.entries(partial)
            .filter(([, t]) => t)
            .map(([role, t]) => (
              <div key={`partial-${role}`} className="font-body-md text-body-md text-muted">
                <span className="mr-2 font-label-caps text-label-caps">{ROLE_LABEL[role] ?? role}</span>
                <span className="break-words">{t}</span>
              </div>
            ))}
        </div>
        <form
          className="flex gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void send();
          }}
        >
          <input
            aria-label="Ask the meeting"
            className="min-w-0 flex-1 rounded border border-outline-variant bg-surface px-2 py-1 font-body-md text-body-md"
            placeholder={live ? "Type to the meeting…" : "Start the meeting to type"}
            value={text}
            disabled={!live}
            onChange={(e) => setText(e.target.value)}
          />
          <Button type="submit" variant="secondary" disabled={!live || !text.trim()}>
            Ask
          </Button>
        </form>
      </div>
    </Dialog>
  );
}
