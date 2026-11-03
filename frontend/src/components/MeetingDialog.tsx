import { Fragment, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQueryClient } from "@tanstack/react-query";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import {
  closeContext,
  closeLink,
  newAudioContext,
  openLink,
  outboundStats,
  setMicEnabled,
  SpeechOnset,
  type MeetingLink,
} from "../lib/meetingRtc";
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
/** A meeting-notes draft waiting for the user's Save (slice 1b G). */
interface NotesDraft {
  draft_id: string;
  meeting_no: number;
  slug: string;
  body: string;
  lines_covered: number;
  expected: { updated_at: string; last_writer: string | null } | null;
  saved_at: string | null;
}
interface MeetingView {
  hold: MeetingHoldView;
  notes_draft?: NotesDraft | null;
  run_id: number | null;
  phase: string | null;
  /** The run's epoch: Resume and End-while-paused name the state they saw. */
  epoch: number | null;
  model_id: string | null;
  transcript: TranscriptRow[];
}
interface MeetingEvent {
  session_id: string;
  run_id: number;
  /** The voice connection of a realtime event; null for the meeting's own
   *  phases and the researcher's checks and results. */
  conn: number | null;
  kind: string;
  role: string | null;
  text: string | null;
}

type Status = "idle" | "starting" | "orienting" | "connecting" | "live" | "ending" | "error";

/** The answer of `meeting_orient` (slice 1b F1). */
interface OrientView {
  status: "not_started" | "running" | "complete" | "partial";
  checks: number;
  briefing_chars: number;
  gaps: string[];
}

/** One Start request of this dialog. The backend ties the run to `id`: only
 *  this request may connect, type to or end it, a newer request stops it, and
 *  a cancelled one stops before it creates or replaces anything (EYES-2
 *  2b389712). `runId` is null until the Start answers. */
interface Attempt {
  sessionId: string;
  id: string;
  runId: number | null;
  /** The voice connection this request opened (null until connected). */
  conn: number | null;
  /** How the dialog left this request: a paused meeting must not be ended
   *  by its own late failure. */
  left: "paused" | "ended" | null;
  /** Where the current diagnostics window opened (monotonic ms). */
  windowStart: number | null;
}

/** A local clock time for a meeting divider ("" when unreadable). */
function clock(at: string): string {
  const d = new Date(at);
  return Number.isNaN(d.getTime()) ? "" : d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/** The dialog's microphone diagnostics (shown, and sampled to the log as
 *  metadata only). The device label is shown here and never logged. */
type MicState = "none" | "live" | "muted" | "ended" | "meter_unavailable";
interface Diag {
  mic: MicState;
  label: string | null;
  sourceMuted: boolean;
  level: number | null;
  bytesSent: number | null;
  userTurns: number;
}
const NO_DIAG: Diag = { mic: "none", label: null, sourceMuted: false, level: null, bytesSent: null, userTurns: 0 };

const whole = (v: number | null): number | null => (v === null ? null : Math.round(v));

/** Ten blocks for a 0–100 level. */
function levelBar(level: number): string {
  const filled = Math.round(level / 10);
  return "▮".repeat(filled) + "▯".repeat(10 - filled);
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
function endAttempt(a: Attempt): Promise<unknown> {
  return invoke("meeting_end", { sessionId: a.sessionId, runId: a.runId, attempt: a.id }).catch(() => {});
}

/** Pause the request's meeting: its call stops, the meeting stays resumable
 *  (slice 1b B1). */
function pauseAttempt(a: Attempt): Promise<unknown> {
  return invoke("meeting_pause", { sessionId: a.sessionId, runId: a.runId, attempt: a.id }).catch(() => {});
}

const ROLE_LABEL: Record<string, string> = {
  user: "You",
  assistant: "Meeting",
  check: "Checking",
  research: "Found",
  briefing: "Briefing",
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
  // When the researcher's current turn started (slice 1b E2): shown while a
  // lookup really runs, so a voice that only SAYS it is checking shows none.
  const [researchSince, setResearchSince] = useState<number | null>(null);
  // When this request's orientation began, and what came of it (slice 1b F1).
  const [orientSince, setOrientSince] = useState<number | null>(null);
  const [orientNote, setOrientNote] = useState<string | null>(null);
  // A second's tick while orienting, so its counter moves.
  const [, setTick] = useState(0);
  useEffect(() => {
    if (status !== "orienting") return;
    const t = window.setInterval(() => setTick((n) => n + 1), 1000);
    return () => window.clearInterval(t);
  }, [status]);
  const [text, setText] = useState("");
  // The request this view is showing, or null. Every continuation compares
  // its own request object with it after each await — never a bare run
  // number, which repeats across sessions.
  const attemptRef = useRef<Attempt | null>(null);
  const linkRef = useRef<MeetingLink | null>(null);
  const audioRef = useRef<HTMLAudioElement | null>(null);
  // The current request's meter and sampling timers; cleared by teardown.
  const timersRef = useRef<number[]>([]);
  const [diag, setDiag] = useState<Diag>(NO_DIAG);
  // The boundary of what the voice was given (slice 1b C3).
  const [restored, setRestored] = useState<string | null>(null);
  // Stop pressed: the voice is silenced locally (D1).
  const [silenced, setSilenced] = useState(false);
  // The request a Stop silenced, and whether the user has spoken or typed
  // since. Read synchronously by the button, the S key and the turn hook:
  // a repeated Stop is one Stop (EYES-1 36924a66), and only the voice's reply
  // to fresh input is heard again — never what it went on to say, nor a reply
  // to the note (EYES-1 c780f25d).
  const silenceRef = useRef<{ attempt: Attempt; fresh: boolean } | null>(null);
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
      // A realtime event belongs to one voice connection; the researcher's
      // checks and results belong to the meeting (EYES-2 f3ac1677).
      if (e.conn !== null && e.conn !== a.conn) return;
      if (e.kind === "final" || e.kind === "check" || e.kind === "research" || e.kind === "error") {
        const role = e.role ?? "system";
        if (e.kind === "final") setPartial((p) => ({ ...p, [role]: "" }));
        if (e.kind === "check") setChecking(true);
        if (e.kind === "research" || (e.kind === "final" && role === "assistant")) setChecking(false);
        setRows((r) => [
          ...r,
          { meeting_no: e.run_id, run_id: e.run_id, role, source: e.kind, text: e.text ?? "", at: new Date().toISOString() },
        ]);
      } else if (e.kind === "notes_draft") {
        void queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId: e.session_id }] });
      } else if (e.kind === "researching") {
        setResearchSince(e.text === "started" ? Date.now() : null);
      } else if (e.kind === "closed") {
        // The call closed by itself (or the process ended): the meeting is
        // paused, not ended — Resume reconnects it (slice 1b B2).
        teardown("pause");
      }
    },
    [sessionId],
  );

  /** Leave the current request: "pause" (close, unmount, session switch, a
   *  closed call) keeps the meeting resumable; "end" (End meeting, a setup
   *  failure) ends it. A Start still pending is cancelled either way. */
  const teardown = (mode: "pause" | "end") => {
    const a = attemptRef.current;
    attemptRef.current = null;
    for (const t of timersRef.current) window.clearInterval(t);
    timersRef.current = [];
    setDiag(NO_DIAG);
    silenceRef.current = null;
    setSilenced(false);
    closeLink(linkRef.current, audioRef.current);
    linkRef.current = null;
    setPartial({});
    setChecking(false);
    setResearchSince(null);
    setOrientSince(null);
    setStatus("idle");
    if (a) {
      // Even before the Start answered: the backend withdraws the request,
      // so a start still in progress stops and creates nothing.
      const left = mode === "pause" && a.runId !== null ? pauseAttempt(a) : endAttempt(a);
      a.left = mode === "pause" && a.runId !== null ? "paused" : "ended";
      void left.finally(() => queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId: a.sessionId }] }));
    }
    void queryClient.invalidateQueries({ queryKey: ["meeting_hold_get", { sessionId }] });
  };

  // Closing the dialog pauses the meeting (the hold stays); Resume continues
  // it (slice 1b B1).
  useEffect(() => {
    // Unconditionally: a Start still pending has no run yet, and must be
    // cancelled too (EYES-2 b425dfff).
    if (!open) teardown("pause");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);
  // Leaving the session (or the view) pauses its meeting; the next session's
  // dialog starts clean (EYES-2 3412696c).
  useEffect(() => {
    setRows([]);
    return () => teardown("pause");
  }, [sessionId]); // eslint-disable-line react-hooks/exhaustive-deps

  /** End a paused meeting from this (reopened) dialog, at the epoch it saw. */
  const endPaused = async () => {
    if (view?.run_id == null || view.epoch == null) return;
    setError(null);
    try {
      await invoke("meeting_end_paused", { sessionId, runId: view.run_id, epoch: view.epoch });
    } catch (err) {
      setError(errorMessage(err));
    }
    void queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId }] });
  };

  /** Start a new meeting, or resume the paused one (`resume`). */
  const begin = async (resume: { runId: number; epoch: number } | null) => {
    setError(null);
    setMicNote(null);
    // Started inside the click, so the remote voice may play.
    const audio = new Audio();
    audio.autoplay = true;
    void audio.play().catch(() => {});
    audioRef.current = audio;
    // Also inside the click, so the level meter may run.
    const ctx = newAudioContext();
    setStatus("starting");
    setRestored(null);
    setOrientNote(null);
    const a: Attempt = { sessionId, id: newAttemptId(), runId: null, conn: null, left: null, windowStart: null };
    // A Resume knows its meeting already: closing the dialog while it is
    // pending pauses (never ends) that meeting.
    if (resume) a.runId = resume.runId;
    attemptRef.current = a;
    const mine = () => attemptRef.current === a;
    let link: MeetingLink | null = null;
    try {
      const started = resume
        ? await invoke<{ run_id: number; meeting_no: number }>("meeting_resume", {
            sessionId: a.sessionId,
            runId: resume.runId,
            epoch: resume.epoch,
            holdWork,
            attempt: a.id,
          })
        : await invoke<{ run_id: number; meeting_no: number }>("meeting_start", {
            sessionId: a.sessionId,
            modelId,
            holdWork,
            attempt: a.id,
          });
      a.runId = started.run_id;
      if (!mine()) {
        // Cancelled while starting: end this request's own run. The backend
        // never hands it to another request, so this cannot stop a newer
        // meeting, in this view or a remounted one. (A resumed meeting the
        // dialog paused on the way out stays paused.)
        closeContext(ctx);
        if (a.left !== "paused") void endAttempt(a);
        return;
      }
      void queryClient.invalidateQueries({ queryKey: ["meeting_hold_get", { sessionId: a.sessionId }] });
      // Orient before any microphone (slice 1b F1): a new meeting reads the
      // session and its project first; a resumed one returns at once.
      setStatus("orienting");
      setOrientSince(Date.now());
      const oriented = await invoke<OrientView>("meeting_orient", { sessionId: a.sessionId, runId: a.runId, attempt: a.id });
      if (!mine()) {
        closeContext(ctx);
        return;
      }
      setOrientSince(null);
      if (oriented.status !== "complete") {
        setOrientNote(
          `The meeting's preparation is incomplete (${(oriented.gaps ?? []).join("; ") || "it did not finish"}), so it continues with only what it found. End the meeting and start again to retry.`,
        );
      }
      link = await openLink(audio, ctx);
      if (!mine()) {
        closeLink(link, null);
        return;
      }
      linkRef.current = link;
      link.service.onTurn = (role) => voiceTurn(a, role);
      if (link.micError) setMicNote(`No microphone (${link.micError}). You can still listen and type.`);
      setStatus("connecting");
      const answer = await invoke<{ sdp: string; conn: number; restored: number; shortened: number }>("meeting_connect", {
        sessionId: a.sessionId,
        runId: a.runId,
        attempt: a.id,
        offerSdp: link.offerSdp,
      });
      // Cancelled meanwhile: the teardown closed this link and ended the run.
      if (!mine()) return;
      a.conn = answer.conn;
      if (answer.restored > 0) {
        setRestored(
          `The voice was given the last ${answer.restored} lines of earlier conversation` +
            (answer.shortened > 0 ? ` (${answer.shortened} shortened; the full lines stay in the transcript).` : "."),
        );
      }
      await link.pc.setRemoteDescription({ type: "answer", sdp: answer.sdp });
      if (!mine()) return;
      setMicEnabled(link, !muted);
      setStatus("live");
      startDiagnostics(a, link);
    } catch (err) {
      if (!mine()) {
        // A cancelled request's failure releases only its own resources; a
        // meeting the dialog paused on the way out stays paused.
        if (link) closeLink(link, null);
        else closeContext(ctx);
        if (a.left !== "paused") void endAttempt(a);
        return;
      }
      if (!link) closeContext(ctx);
      setError(errorMessage(err));
      teardown("end");
      setStatus("error");
    }
  };

  /** One sample: shown in the dialog, and sent to the log as typed metadata
   *  (EYES-2 db1c0d8c) for the request's own connection. */
  const sampleOnce = async (a: Attempt, link: MeetingLink) => {
    if (attemptRef.current !== a || a.runId === null || a.conn === null) return;
    const windowEnd = performance.now();
    const marks = link.service.takeMarks(a.windowStart ?? windowEnd);
    a.windowStart = windowEnd;
    const stats = await outboundStats(link);
    if (attemptRef.current !== a) return;
    const track = link.mic?.getAudioTracks()[0] ?? null;
    const level = link.meter?.level() ?? null;
    const mic: MicState = !track
      ? "none"
      : track.readyState === "ended"
        ? "ended"
        : !track.enabled
          ? "muted"
          : level === null
            ? "meter_unavailable"
            : "live";
    const sourceMuted = track?.muted ?? false;
    setDiag({ mic, label: track?.label || null, sourceMuted, level, bytesSent: whole(stats.bytesSent), userTurns: link.service.userTurns });
    const sample = {
      mic,
      source_muted: sourceMuted,
      level_pct: level,
      packets_sent: whole(stats.packetsSent),
      bytes_sent: whole(stats.bytesSent),
      // Micro units: quiet speech must not round to 0 (EYES-2 e9e17312).
      audio_energy_micro: stats.audioEnergy === null ? null : Math.round(stats.audioEnergy * 1_000_000),
      samples_ms: stats.samplesDuration === null ? null : Math.round(stats.samplesDuration * 1000),
      service: link.service.take(),
      usage_audio_ms: link.service.usageAudioMs,
      marks,
    };
    void invoke("meeting_diag", { sessionId: a.sessionId, runId: a.runId, attempt: a.id, conn: a.conn, sample }).catch(() => {});
  };

  /** The meter (every 150 ms) and the samples (every 2 s), owned by this
   *  request: teardown clears them, and a tick of an older request stops. */
  const startDiagnostics = (a: Attempt, link: MeetingLink) => {
    a.windowStart = performance.now();
    const onset = new SpeechOnset();
    const meter = window.setInterval(() => {
      if (attemptRef.current !== a) return;
      const level = link.meter?.level() ?? null;
      // Measured for the interruption retest, never used to mute (D2/D3).
      if (onset.feed(level)) link.service.mark("local_speech_started");
      setDiag((d) => ({ ...d, level, userTurns: link.service.userTurns }));
    }, 150);
    const sampler = window.setInterval(() => void sampleOnce(a, link), 2000);
    timersRef.current.push(meter, sampler);
    void sampleOnce(a, link);
  };

  /** A service turn started. After a Stop, the user's turn is fresh input,
   *  and the voice's next turn after it — its answer — is heard again. */
  const voiceTurn = (a: Attempt, role: "user" | "assistant") => {
    const s = silenceRef.current;
    if (attemptRef.current !== a || !s || s.attempt !== a) return;
    if (role === "user") s.fresh = true;
    else if (s.fresh) {
      silenceRef.current = null;
      if (audioRef.current) audioRef.current.muted = false;
      setSilenced(false);
    }
  };

  /** Stop (D1): silence the voice now, tell it the user did not hear the
   *  rest, mark the transcript. Generation is not cancelled at the provider;
   *  the voice stays silent until it answers what the user says or types
   *  next. Pressed again while silenced, it does nothing. */
  const stopTalking = () => {
    const a = attemptRef.current;
    const link = linkRef.current;
    if (!a || !link || a.runId === null || a.conn === null) return;
    if (silenceRef.current?.attempt === a) return;
    silenceRef.current = { attempt: a, fresh: false };
    if (audioRef.current) audioRef.current.muted = true;
    setSilenced(true);
    link.service.mark("stop_pressed");
    void invoke("meeting_stop_talking", { sessionId: a.sessionId, runId: a.runId, attempt: a.id, conn: a.conn }).catch((err) => {
      if (attemptRef.current === a) setError(errorMessage(err));
    });
  };

  // The S key stops the voice, unless the user is typing.
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "s" && e.key !== "S") return;
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      const target = e.target as HTMLElement | null;
      if (target && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable)) return;
      if (!attemptRef.current || attemptRef.current.conn === null) return;
      e.preventDefault();
      stopTalking();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open]); // eslint-disable-line react-hooks/exhaustive-deps

  const send = async () => {
    const a = attemptRef.current;
    const body = text.trim();
    if (!a || a.runId === null || !body) return;
    setText("");
    // Typing is fresh input: after a Stop, its answer is heard.
    const s = silenceRef.current?.attempt === a ? silenceRef.current : null;
    const wasFresh = s?.fresh ?? false;
    if (s) s.fresh = true;
    try {
      await invoke("meeting_send_text", { sessionId: a.sessionId, runId: a.runId, attempt: a.id, text: body });
    } catch (err) {
      if (s && silenceRef.current === s) s.fresh = wasFresh;
      if (attemptRef.current === a) setError(errorMessage(err));
    }
  };

  // The notes draft (slice 1b G): the user's edits, and the Save's state.
  const draft = view?.notes_draft && !view.notes_draft.saved_at ? view.notes_draft : null;
  const [notesText, setNotesText] = useState<string>("");
  const [notesFor, setNotesFor] = useState<string | null>(null);
  const [notesBusy, setNotesBusy] = useState(false);
  const [notesNote, setNotesNote] = useState<string | null>(null);
  useEffect(() => {
    if (draft && draft.draft_id !== notesFor) {
      setNotesFor(draft.draft_id);
      setNotesText(draft.body);
      setNotesNote(null);
    }
  }, [draft, notesFor]);

  const prepareNotes = async () => {
    const a = attemptRef.current;
    if (!a || a.runId === null) return;
    try {
      await invoke("meeting_prepare_notes", { sessionId: a.sessionId, runId: a.runId, attempt: a.id });
    } catch (err) {
      if (attemptRef.current === a) setError(errorMessage(err));
    }
  };

  /** Save exactly the text shown — the user's click is the only commit. */
  const saveNotes = async () => {
    if (!draft || notesBusy) return;
    setNotesBusy(true);
    try {
      const saved = await invoke<{ slug: string }>("meeting_notes_save", { sessionId, draftId: draft.draft_id, body: notesText });
      setNotesNote(`Saved to this session as ${saved.slug}.`);
    } catch (err) {
      setNotesNote(errorMessage(err));
    } finally {
      setNotesBusy(false);
      void queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId }] });
    }
  };

  const discardNotes = async () => {
    if (!draft) return;
    await invoke("meeting_notes_discard", { sessionId, draftId: draft.draft_id }).catch(() => {});
    void queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId }] });
  };

  const toggleMute = () => {
    const next = !muted;
    setMuted(next);
    setMicEnabled(linkRef.current, !next);
  };

  const live = status === "live";
  // A meeting this session still has (paused, or its call closed) can be
  // resumed instead of starting a new one (slice 1b B3).
  const resumable = view?.run_id != null && view.epoch != null && view.phase != null && view.phase !== "starting";
  const busy = status === "starting" || status === "orienting" || status === "connecting";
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
            resumable ? (
              <>
                <Button onClick={() => void begin({ runId: view!.run_id!, epoch: view!.epoch! })}>Resume meeting</Button>
                <Button variant="secondary" onClick={() => void endPaused()}>
                  End meeting
                </Button>
              </>
            ) : (
              <Button onClick={() => void begin(null)} disabled={!modelId || noModels}>
                Start meeting
              </Button>
            )
          ) : (
            <Button variant="secondary" onClick={() => teardown("end")}>
              End meeting
            </Button>
          )}
          <Button variant="ghost" onClick={toggleMute} disabled={!live || !linkRef.current?.mic}>
            {muted ? "Unmute" : "Mute"}
          </Button>
          <Button variant="ghost" onClick={() => void prepareNotes()} disabled={!live}>
            Prepare notes
          </Button>
          <Button
            variant="ghost"
            onClick={stopTalking}
            disabled={!live || silenced}
            title="Silence the voice now (S). It is told you did not hear the rest, and is heard again when it answers what you say or type next."
          >
            Stop talking
          </Button>
          <span className="ml-auto font-code-sm text-code-sm text-muted">
            {busy
              ? status === "starting"
                ? "Starting…"
                : status === "orienting"
                  ? `Orienting… ${orientSince === null ? 0 : Math.max(0, Math.round((Date.now() - orientSince) / 1000))} s`
                  : "Connecting…"
              : live
                ? silenced
                  ? "Live · silenced until you speak or type"
                  : researchSince !== null
                    ? `Live · researching… ${Math.max(0, Math.round((Date.now() - researchSince) / 1000))} s`
                    : checking
                      ? "Live · checking…"
                      : "Live"
                : "Not in a meeting"}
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
                // A paused meeting keeps the researcher it started with: Resume
                // cannot change it (advisory 1b34d654), so the picker says so.
                value={resumable && view?.model_id ? view.model_id : modelId}
                disabled={resumable}
                onChange={(e) => setModelId(e.target.value)}
              >
                {(models ?? []).map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.display_name}
                  </option>
                ))}
              </select>
              {resumable && <span className="text-muted">End the meeting to choose another model.</span>}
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
        {status === "orienting" && (
          <p className="font-code-sm text-code-sm text-muted">
            Preparing: the meeting reads this session and its project before it talks, as agents do at the start of a
            session. What it reads shows below.
          </p>
        )}
        {orientNote && <p className="font-code-sm text-code-sm text-warning">{orientNote}</p>}
        {restored && <p className="font-code-sm text-code-sm text-muted">{restored}</p>}
        {live && (
          <p aria-label="Microphone diagnostics" className="break-words font-code-sm text-code-sm text-muted">
            {diag.mic === "none"
              ? "Microphone: none — listening and typing only"
              : `Microphone: ${diag.label ?? "default"}${diag.mic === "muted" ? " (muted)" : ""}${diag.mic === "ended" ? " (ended)" : ""}${diag.sourceMuted ? " · the device sends no audio" : ""}`}
            {" · level "}
            {diag.level === null ? "meter unavailable" : `${levelBar(diag.level)} ${diag.level}%`}
            {" · sent "}
            {diag.bytesSent === null ? "–" : `${Math.round(diag.bytesSent / 1024)} kB`}
            {` · Service input turns: ${diag.userTurns}`}
          </p>
        )}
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
            <Fragment key={`${r.at}-${i}`}>
              {/* One divider per meeting, so it is plain which meeting a line
                  belongs to (slice 1b C3). */}
              {(i === 0 || rows[i - 1].meeting_no !== r.meeting_no) && (
                <div role="separator" className="pt-1 font-label-caps text-label-caps text-muted">
                  {`Meeting ${r.meeting_no}${clock(r.at) ? ` · ${clock(r.at)}` : ""}`}
                </div>
              )}
              <div className={cn("font-body-md text-body-md", r.role === "check" && "text-muted")}>
                <span className="mr-2 font-label-caps text-label-caps text-primary">{ROLE_LABEL[r.role] ?? r.role}</span>
                <span className="break-words">{r.text}</span>
              </div>
            </Fragment>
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
        {draft && (
          <section aria-label="Meeting notes draft" className="space-y-1.5 rounded border border-outline-variant p-2">
            <p className="font-code-sm text-code-sm text-muted">
              {`Notes for meeting ${draft.meeting_no}, drafted when its transcript had ${draft.lines_covered} lines. Saves to this session as ${draft.slug}`}
              {draft.expected
                ? `, replacing the version last changed by ${draft.expected.last_writer ?? "someone"} at ${draft.expected.updated_at}.`
                : "."}{" "}
              Edit it if you like; only Save writes it.
            </p>
            <textarea
              aria-label="Meeting notes"
              className="h-40 w-full rounded border border-outline-variant bg-surface p-2 font-body-md text-body-md"
              value={notesText}
              onChange={(e) => setNotesText(e.target.value)}
            />
            <div className="flex gap-2">
              <Button onClick={() => void saveNotes()} disabled={notesBusy || !notesText.trim()}>
                Save to this session
              </Button>
              <Button variant="ghost" onClick={() => void discardNotes()} disabled={notesBusy}>
                Discard
              </Button>
            </div>
          </section>
        )}
        {notesNote && <p className="font-code-sm text-code-sm text-muted">{notesNote}</p>}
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
