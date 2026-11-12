import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQueryClient } from "@tanstack/react-query";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { holdWindowFor, registerHideGuard, windowStays } from "../lib/hideGuards";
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
import {
  buildItems,
  clipQuestion,
  openQuestions,
  researchSummary,
  type ResearchItem,
  type TranscriptRow,
} from "../lib/meetingTranscript";
import { ChevronDownIcon, ChevronRightIcon, MicIcon } from "./icons";
import { Markdown } from "./Markdown";
import { Button } from "./ui/Button";
import { Dialog } from "./ui/Dialog";
import type { MeetingHoldView } from "./WorkHoldBanner";

/** Mirrors of the Rust meeting views (raw invoke, so no binding needed). */
interface MeetingModel {
  id: string;
  display_name: string;
  model_name: string;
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
  /** The saved row a row event shows (slice 1b I); absent from older builds. */
  row?: TranscriptRow | null;
  /** The research turn a `researching` / `orienting` event is about. */
  turn?: string | null;
  /** A `caption` event's segment: the voice's line it belongs to. */
  seq?: number | null;
}

type Status = "idle" | "starting" | "orienting" | "connecting" | "live" | "ending" | "error";

/** The answer of `meeting_start` / `meeting_resume`: the run, its meeting, the
 *  backend's answer depth and a lookup still running (build 1). */
interface Started {
  run_id: number;
  meeting_no: number;
  deep?: boolean;
  lookup?: { turn: string; ms: number } | null;
}

/** A running lookup's first question, one line. */
function firstQuestion(card: ResearchItem): string {
  const q = card.questions[0]?.text;
  return q ? clipQuestion(q, 120) : "a lookup";
}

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

/** What the status line follows of the voice service (slice 1b I): whether
 *  it holds the user's turn open (and since when), and whether its own turn
 *  is running. */
interface Turns {
  userSince: number | null;
  /** When the assistant's turn started: its counter shows a turn whose end
   *  never arrived, instead of guessing that it ended. */
  assistantSince: number | null;
}
const NO_TURNS: Turns = { userSince: null, assistantSince: null };

/** Whole seconds since `t` (ms). */
const since = (t: number): number => Math.max(0, Math.round((Date.now() - t) / 1000));

/** The live caption (slice 1b J): the voice's line while it speaks — whole
 *  words, already made safe by the backend — and, once it is done, the
 *  completed line for a few seconds. */
interface Caption {
  seq: number;
  text: string;
  done: boolean;
}
/** How long a finished line stays readable. */
export const CAPTION_HOLD_MS = 6000;
type CaptionSize = "s" | "m" | "l";
const CAPTION_PX: Record<CaptionSize, number> = { s: 17, m: 20, l: 26 };
/** The most of a line shown at once, per size: about three lines. */
const CAPTION_CHARS: Record<CaptionSize, number> = { s: 300, m: 240, l: 170 };
const CAPTION_SIZE_KEY = "bot-hq.meeting.captionSize";
function savedCaptionSize(): CaptionSize {
  try {
    const v = window.localStorage.getItem(CAPTION_SIZE_KEY);
    return v === "s" || v === "l" ? v : "m";
  } catch {
    return "m";
  }
}

/** The caption as shown: its tail (from a word start) when long, split into
 *  the sentences already said and the one being said. */
export function captionParts(text: string, max: number): { earlier: string; current: string } {
  let shown = text;
  if (shown.length > max) {
    const tail = shown.slice(shown.length - max);
    const space = tail.indexOf(" ");
    shown = `…${space >= 0 ? tail.slice(space + 1) : tail}`;
  }
  const ends = [...shown.matchAll(/[.!?]["')\]]?\s+/g)];
  const last = ends[ends.length - 1];
  if (!last || last.index === undefined) return { earlier: "", current: shown };
  const cut = last.index + last[0].length;
  return { earlier: shown.slice(0, cut), current: shown.slice(cut) };
}

/** The notes text on screen and the draft it belongs to (EYES-2 3b8f8847):
 *  the caption, Save and Discard all use THIS identity — never the newest
 *  server draft, nor the session now on screen. */
interface NotesOwner {
  sessionId: string;
  draftId: string;
  meetingNo: number;
  slug: string;
  linesCovered: number;
  expected: NotesDraft["expected"];
  /** The draft's own body: the text differs from it when edited. */
  base: string;
}

/** The notes editor of one session: the draft that owns the text, the text
 *  (with a revision that moves on every edit), and a newer server draft the
 *  user has not yet chosen about. */
interface EditorState {
  owner: NotesOwner;
  text: string;
  rev: number;
  newer: NotesDraft | null;
}

/** Each session's whole notes editor and unsent question, kept while the
 *  dialog shows another session or is remounted (EYES-2 3b8f8847, 96908478):
 *  switching sessions neither mixes nor loses them, an unresolved choice
 *  included. Drafts saved or discarded here are remembered too, so a stale
 *  refetch cannot bring one back. In memory only. */
const editorStash = new Map<string, EditorState>();
const askStash = new Map<string, string>();
const doneDrafts = new Set<string>();
/** The not-answered lookups each session's user dismissed (build 1): kept
 *  through a pause, a Resume and a remount. A key names its meeting and
 *  turn, so it never matches another lookup. In memory only. */
const dismissStash = new Map<string, ReadonlySet<string>>();
const stashKey = (o: { sessionId: string; draftId: string }) => `${o.sessionId}\u0000${o.draftId}`;

/** Test seam: forget every stashed form (module state outlives one render). */
export function resetMeetingFormStashes() {
  editorStash.clear();
  askStash.clear();
  doneDrafts.clear();
  dismissStash.clear();
}

function ownerOf(sessionId: string, d: NotesDraft): NotesOwner {
  return { sessionId, draftId: d.draft_id, meetingNo: d.meeting_no, slug: d.slug, linesCovered: d.lines_covered, expected: d.expected, base: d.body };
}


/** A research card: one line, opened on demand to the researcher's exact
 *  answer and the checks it made (slice 1b I). */
function ResearchCard({ card, open, running, onToggle }: { card: ResearchItem; open: boolean; running: boolean; onToggle: () => void }) {
  const bodyId = `meeting-card-${card.key}`;
  // Its count and answer change as the lookup runs: not announced (EYES-2
  // 944473c8) — the log is for the conversation.
  return (
    <div className="my-1" aria-live="off">
      <button
        type="button"
        onClick={onToggle}
        aria-expanded={open}
        aria-controls={bodyId}
        className="flex w-full items-start gap-2 rounded border border-outline-variant bg-surface px-2 py-1 text-left font-code-sm text-code-sm text-on-surface-variant transition-colors hover:bg-surface-container-high"
      >
        <span aria-hidden className="w-3 shrink-0">
          {open ? <ChevronDownIcon className="mt-0.5 size-3" /> : <ChevronRightIcon className="mt-0.5 size-3" />}
        </span>
        <span className="min-w-0 flex-1 break-words">{researchSummary(card, running)}</span>
      </button>
      {open && (
        <div id={bodyId} className="mt-1 space-y-2 border-l border-outline-variant pl-3">
          {card.questions.length > 0 && (
            <ul aria-label="Questions" className="space-y-0.5 font-code-sm text-code-sm text-on-surface-variant">
              {card.questions.map((q) => (
                // A hand-off is the voice's wording of the request, not
                // necessarily the user's words (EYES-2).
                <li key={q.key} className="break-words">{`${q.typed ? "You typed" : "Handed off by the voice"}: ${q.text}`}</li>
              ))}
            </ul>
          )}
          {card.answers.map((answer, i) => (
            <Markdown key={i} className="font-body-md text-body-md">
              {answer}
            </Markdown>
          ))}
          {card.checks.length > 0 && (
            <ol aria-label="Checks" className="space-y-0.5 font-code-sm text-code-sm text-muted">
              {card.checks.map((c, i) => (
                <li key={i} className="break-words">
                  {c}
                </li>
              ))}
            </ol>
          )}
        </div>
      )}
    </div>
  );
}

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
 *
 * The window (slice 1b I) is one conversation — You and Assistant — with the
 * researcher's work folded into one card per research turn, a status line
 * that says what the voice service is doing (from its own turn events), and
 * the microphone figures behind Details.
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
  // When the researcher's current turn started (slice 1b E2): shown while a
  // lookup really runs, so a voice that only SAYS it is checking shows none.
  const [researchSince, setResearchSince] = useState<number | null>(null);
  // The voice service's own turn boundaries (slice 1b I).
  const [turns, setTurns] = useState<Turns>(NO_TURNS);
  // The research turns the backend reports running, by Codex turn id.
  const [runningTurns, setRunningTurns] = useState<ReadonlyMap<string, number>>(new Map());
  // Quick or Deep answers for this meeting (build 1): the backend's, from the
  // Start or Resume answer (EYES-2 9a32b716), then the user's confirmed picks.
  const [deep, setDeep] = useState(false);
  // A depth change in flight: the toggle waits for it, so a second pick can
  // never be judged against a stale value (EYES-2 9a32b716).
  const depthOpRef = useRef<symbol | null>(null);
  const [depthBusy, setDepthBusy] = useState(false);
  // The meeting the open-questions strip is about, and the not-answered
  // lookups the user dismissed from it (build 1).
  const [meetingNo, setMeetingNo] = useState<number | null>(null);
  const [dismissed, setDismissedState] = useState<ReadonlySet<string>>(() => dismissStash.get(sessionId) ?? new Set());
  const dismiss = (key: string) =>
    setDismissedState((d) => {
      const next = new Set(d).add(key);
      dismissStash.set(sessionId, next);
      return next;
    });
  // A note from the open-questions strip (Ask again with a draft in the box).
  const [stripNote, setStripNote] = useState<string | null>(null);
  // The live caption, and its size (slice 1b J).
  const [caption, setCaption] = useState<Caption | null>(null);
  const [captionSize, setCaptionSizeState] = useState<CaptionSize>(savedCaptionSize);
  const setCaptionSize = (size: CaptionSize) => {
    setCaptionSizeState(size);
    try {
      window.localStorage.setItem(CAPTION_SIZE_KEY, size);
    } catch {
      // A size that cannot be saved still applies now.
    }
  };
  // A finished line stays readable for a few seconds, unless a new one starts.
  useEffect(() => {
    if (!caption?.done) return;
    const shown = caption;
    const t = window.setTimeout(() => setCaption((c) => (c === shown ? null : c)), CAPTION_HOLD_MS);
    return () => window.clearTimeout(t);
  }, [caption]);
  // When this request's orientation began, and what came of it (slice 1b F1).
  const [orientSince, setOrientSince] = useState<number | null>(null);
  const [orientNote, setOrientNote] = useState<string | null>(null);
  // A call that closed by itself, said once (slice 1b I).
  const [dropNote, setDropNote] = useState<string | null>(null);
  // A second's tick while orienting or live, so the counters move.
  const [, setTick] = useState(0);
  useEffect(() => {
    if (status !== "orienting" && status !== "live") return;
    const t = window.setInterval(() => setTick((n) => n + 1), 1000);
    return () => window.clearInterval(t);
  }, [status]);
  const [text, setTextState] = useState(() => askStash.get(sessionId) ?? "");
  const askInputRef = useRef<HTMLInputElement>(null);
  // The question box belongs to the session on screen; a stash keeps it
  // across a switch (EYES-2 3b8f8847).
  const setText = (value: string | ((t: string) => string), owner = sessionId) =>
    setTextState((t) => {
      const next = typeof value === "function" ? value(t) : value;
      if (next) askStash.set(owner, next);
      else askStash.delete(owner);
      return next;
    });
  const [sending, setSending] = useState(false);
  // The send in flight: only it may end the "sending" state.
  const sendRef = useRef<symbol | null>(null);
  // The request this view is showing, or null. Every continuation compares
  // its own request object with it after each await — never a bare run
  // number, which repeats across sessions.
  const attemptRef = useRef<Attempt | null>(null);
  const linkRef = useRef<MeetingLink | null>(null);
  const audioRef = useRef<HTMLAudioElement | null>(null);
  // The current request's meter and sampling timers; cleared by teardown.
  const timersRef = useRef<number[]>([]);
  const [diag, setDiag] = useState<Diag>(NO_DIAG);
  const [showDetails, setShowDetails] = useState(false);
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
  // Following the newest line only while the user is at the bottom (slice 1b I).
  const atBottomRef = useRef(true);
  const [unseen, setUnseen] = useState(0);
  const [openCards, setOpenCards] = useState<ReadonlySet<string>>(new Set());
  const items = useMemo(() => buildItems(rows), [rows]);
  const pending = useMemo(
    () => openQuestions(items, meetingNo, runningTurns, dismissed),
    [items, meetingNo, runningTurns, dismissed],
  );

  // The saved transcript and the remembered model, on open.
  useEffect(() => {
    if (!view) return;
    setRows(view.transcript);
    if (!modelId && view.model_id) setModelId(view.model_id);
  }, [view, modelId]);
  useEffect(() => {
    if (!modelId && models && models.length > 0) setModelId(models[0].id);
  }, [models, modelId]);
  // Content that does not overflow is all in view: nothing is "new" below.
  const fits = (el: HTMLElement) => el.scrollHeight - el.clientHeight < 48;
  useEffect(() => {
    const el = listRef.current;
    if (!el) return;
    if (atBottomRef.current || fits(el)) {
      atBottomRef.current = true;
      setUnseen(0);
      el.scrollTop = el.scrollHeight;
    } else setUnseen((n) => n + 1);
  }, [rows.length]);
  // A card folded shut can leave nothing below the view.
  useEffect(() => {
    const el = listRef.current;
    if (el && fits(el)) {
      atBottomRef.current = true;
      setUnseen(0);
    }
  }, [openCards]);
  const onScroll = () => {
    const el = listRef.current;
    if (!el) return;
    const bottom = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
    atBottomRef.current = bottom;
    if (bottom) setUnseen(0);
  };
  const jumpToLatest = () => {
    const el = listRef.current;
    atBottomRef.current = true;
    setUnseen(0);
    if (el) el.scrollTop = el.scrollHeight;
  };
  const toggleCard = (key: string) =>
    setOpenCards((open) => {
      const next = new Set(open);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });

  useTauriEvent<MeetingEvent>(
    "meeting:event",
    (e) => {
      const a = attemptRef.current;
      if (!a || e.session_id !== a.sessionId || e.run_id !== a.runId) return;
      // A realtime event belongs to one voice connection; the researcher's
      // checks and results belong to the meeting (EYES-2 f3ac1677).
      if (e.conn !== null && e.conn !== a.conn) return;
      if (e.kind === "final" || e.kind === "check" || e.kind === "research" || e.kind === "error") {
        // The saved row itself when the backend sends it (slice 1b I).
        const row: TranscriptRow = e.row ?? {
          meeting_no: e.run_id,
          run_id: e.run_id,
          role: e.role ?? "system",
          source: e.kind,
          text: e.text ?? "",
          at: new Date().toISOString(),
        };
        setRows((r) => [...r, row]);
        // The voice's line is done: its completed text replaces the caption.
        if (e.kind === "final" && row.role === "assistant") {
          setCaption((c) => ({ seq: c?.seq ?? 0, text: row.text, done: true }));
        }
      } else if (e.kind === "caption") {
        const seq = e.seq ?? 0;
        const text = e.text ?? "";
        setCaption((c) => (c && seq < c.seq ? c : { seq, text, done: false }));
      } else if (e.kind === "notes_draft") {
        void queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId: e.session_id }] });
      } else if (e.kind === "researching" || e.kind === "orienting") {
        if (e.kind === "researching") setResearchSince(e.text === "started" ? Date.now() : null);
        const turn = e.turn;
        if (turn) {
          setRunningTurns((t) => {
            const next = new Map(t);
            if (e.text === "started") next.set(turn, Date.now());
            else next.delete(turn);
            return next;
          });
        }
      } else if (e.kind === "closed") {
        // The call closed by itself (or the process ended): the meeting is
        // paused, not ended — Resume reconnects it (slice 1b B2). Said once,
        // with its reason and time (slice 1b I).
        setDropNote(`The voice connection closed${e.text ? ` (${e.text})` : ""} at ${clock(new Date().toISOString())}.`);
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
    setResearchSince(null);
    setTurns(NO_TURNS);
    setRunningTurns(new Map());
    setCaption(null);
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
  // The window is to be hidden to the menu bar (the app's opt-in preference,
  // `src/menu_bar.rs`). The app asks first, and hides the window only when
  // the page has answered (`lib/hideGuards.ts`). This is the dialog's guard:
  // a close of the dialog. A meeting does not go on, with its microphone,
  // behind a window that is not there. The dialog pauses it itself, whatever
  // its owner does next, and asks to be closed as a click on its own close
  // does. It pauses whether or not it is open: an owner that has only just
  // closed it is ahead of the effect above, and the app's asking can fall in
  // between. A microphone that is being asked for at that moment is not this
  // guard's to wait for: the page keeps the window for it (`holdWindowFor`
  // in `begin`), also when this dialog has gone by then.
  //
  // Registered once: what it acts on is read when it runs, through a ref. (Its
  // owner hands a new `onClose` at every render; a guard that followed that
  // would be taken away and put back each time.)
  const atHiding = useRef({ open, onClose, teardown });
  atHiding.current = { open, onClose, teardown };
  useEffect(
    () =>
      registerHideGuard(() => {
        const now = atHiding.current;
        now.teardown("pause");
        if (now.open) now.onClose();
      }),
    [],
  );
  // Leaving the session (or the view) pauses its meeting; the next session's
  // dialog starts clean (EYES-2 3412696c).
  useEffect(() => {
    setRows([]);
    setDropNote(null);
    // The forms are the session's own (EYES-2 3b8f8847): another session's
    // notes text, draft identity or question never carries over; its own
    // come back from the stash.
    const restored = editorStash.get(sessionId) ?? null;
    editorRef.current = restored;
    setEditorState(restored);
    setNotesNote(null);
    setTextState(askStash.get(sessionId) ?? "");
    setDismissedState(dismissStash.get(sessionId) ?? new Set());
    setStripNote(null);
    sendRef.current = null;
    setSending(false);
    notesOpRef.current = null;
    setNotesBusy(null);
    return () => teardown("pause");
  }, [sessionId]); // eslint-disable-line react-hooks/exhaustive-deps

  /** End a paused meeting from this (reopened) dialog, at the epoch it saw. */
  const endPaused = async () => {
    if (view?.run_id == null || view.epoch == null) return;
    setError(null);
    setDropNote(null);
    try {
      await invoke("meeting_end_paused", { sessionId, runId: view.run_id, epoch: view.epoch });
    } catch (err) {
      setError(errorMessage(err));
    }
    void queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId }] });
  };

  /** Start a new meeting, or resume the paused one (`resume`). */
  const begin = async (resume: { runId: number; epoch: number } | null) => {
    // Not while the window is being hidden to the menu bar: what was put away for that stays
    // put away. ("When that is over": the window has gone and is back, or it has stayed.)
    if (!windowStays()) {
      setError("The window is being hidden to the menu bar. Start the meeting when that is over.");
      return;
    }
    setError(null);
    setDeep(false);
    depthOpRef.current = null;
    setDepthBusy(false);
    setMeetingNo(null);
    setStripNote(null);
    setMicNote(null);
    setDropNote(null);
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
        ? await invoke<Started>("meeting_resume", {
            sessionId: a.sessionId,
            runId: resume.runId,
            epoch: resume.epoch,
            holdWork,
            attempt: a.id,
          })
        : await invoke<Started>("meeting_start", {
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
      // The backend's depth, and a lookup still running in a resumed meeting.
      setDeep(started.deep ?? false);
      setMeetingNo(started.meeting_no);
      const lookup = started.lookup;
      if (lookup) setRunningTurns(new Map([[lookup.turn, Date.now() - lookup.ms]]));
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
      // The microphone is asked for in here, through the page. It keeps the window for the
      // whole of it, with what is done when the meeting was left meanwhile, and whatever
      // becomes of this dialog: closing or leaving it cannot take the browser's asking back.
      const asking = holdWindowFor(async () => {
        const opened = await openLink(audio, ctx);
        if (mine()) return opened;
        closeLink(opened, null);
        return null;
      });
      if (!asking) {
        // The window is being hidden, and nothing had put this start away: no microphone
        // now. Its meeting is paused, as by a close of the dialog.
        closeContext(ctx);
        teardown("pause");
        setError("The window is being hidden to the menu bar, so this meeting was paused before its microphone was asked for. Resume it when that is over.");
        return;
      }
      link = await asking;
      // Left while the microphone was being asked for: it was let go of above.
      if (!link) return;
      linkRef.current = link;
      link.service.onTurn = (role) => voiceTurn(a, role);
      link.service.onSignal = (signal) => {
        if (attemptRef.current !== a) return;
        setTurns((t) =>
          signal === "user_started"
            ? { ...t, userSince: Date.now() }
            : signal === "user_done"
              ? { ...t, userSince: null }
              : signal === "assistant_started"
                ? { ...t, assistantSince: Date.now() }
                : signal === "assistant_done"
                  ? { ...t, assistantSince: null }
                  : t,
        );
      };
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
      setTurns(NO_TURNS);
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

  /** Ask the researcher in writing. The text stays in the field until the
   *  send succeeds: a failed send keeps the only copy (slice 1b I). */
  const send = async () => {
    const a = attemptRef.current;
    const body = text.trim();
    if (!a || a.runId === null || !body || sending) return;
    // Typing is fresh input: after a Stop, its answer is heard.
    const s = silenceRef.current?.attempt === a ? silenceRef.current : null;
    const wasFresh = s?.fresh ?? false;
    if (s) s.fresh = true;
    const token = Symbol("send");
    sendRef.current = token;
    setSending(true);
    try {
      await invoke("meeting_send_text", { sessionId: a.sessionId, runId: a.runId, attempt: a.id, text: body });
      // Only the box this question came from, and only if it still holds it.
      if (attemptRef.current === a) setText((t) => (t.trim() === body ? "" : t), a.sessionId);
      else if ((askStash.get(a.sessionId) ?? "").trim() === body) askStash.delete(a.sessionId);
    } catch (err) {
      if (s && silenceRef.current === s) s.fresh = wasFresh;
      if (attemptRef.current === a) setError(errorMessage(err));
    } finally {
      if (sendRef.current === token) {
        sendRef.current = null;
        setSending(false);
      }
    }
  };

  // The notes draft (slice 1b G): the user's edits, and the Save's state.
  // The text on screen has ONE owner — a session and a draft (EYES-2
  // 3b8f8847) — and the caption, Save and Discard use it. A newer draft of
  // the same meeting may take over the edits only when the user says so; a
  // draft of another meeting never does. The whole editor is the session's
  // and survives a remount (EYES-2 96908478); a pending Save or Discard owns
  // its own busy flag and freezes the text it acts on (EYES-2 f494698c).
  const draft = view?.notes_draft && !view.notes_draft.saved_at ? view.notes_draft : null;
  const [editor, setEditorState] = useState<EditorState | null>(() => editorStash.get(sessionId) ?? null);
  const editorRef = useRef<EditorState | null>(editor);
  const setEditor = (next: EditorState | null) => {
    editorRef.current = next;
    if (next) editorStash.set(next.owner.sessionId, next);
    else editorStash.delete(sessionId);
    setEditorState(next);
  };
  const owner = editor?.owner ?? null;
  const notesText = editor?.text ?? "";
  const newerDraft = editor?.newer ?? null;
  const dirty = editor !== null && editor.text !== editor.owner.base;
  const fresh = (d: NotesDraft): EditorState => ({ owner: ownerOf(sessionId, d), text: d.body, rev: 0, newer: null });
  const setNotesText = (value: string) => {
    const e = editorRef.current;
    if (e) setEditor({ ...e, text: value, rev: e.rev + 1 });
  };
  const [notesBusy, setNotesBusy] = useState<"save" | "discard" | null>(null);
  // The Save or Discard in flight: only it ends "busy".
  const notesOpRef = useRef<symbol | null>(null);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  const [notesNote, setNotesNote] = useState<string | null>(null);
  // Reconcile the editor with the server's draft once it is known, and never
  // while a Save or Discard is pending.
  const draftId = draft?.draft_id ?? null;
  useEffect(() => {
    if (!view || notesBusy) return;
    const e = editorRef.current?.owner.sessionId === sessionId ? editorRef.current : null;
    const d = draft && !doneDrafts.has(stashKey({ sessionId, draftId: draft.draft_id })) ? draft : null;
    if (!e) {
      if (d) {
        setEditor(fresh(d));
        setNotesNote(null);
      }
      return;
    }
    if (d && d.draft_id === e.owner.draftId) {
      if (e.newer) setEditor({ ...e, newer: null });
      return;
    }
    if (e.text === e.owner.base) {
      // Unedited: follow the server (a newer draft, or none).
      setEditor(d ? fresh(d) : null);
      return;
    }
    // Edited, and the server moved on or let it go: the edits stay; a newer
    // draft waits for the user's choice.
    if (d && e.newer?.draft_id !== d.draft_id) setEditor({ ...e, newer: d });
    else if (!d && e.newer) setEditor({ ...e, newer: null });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [view, draftId, sessionId, notesBusy]);
  // Edited notes whose draft is no longer waiting on the server (saved or
  // discarded elsewhere): readable and copyable, not savable.
  const orphan = editor !== null && dirty && view !== undefined && newerDraft === null &&
    (draft === null || draft.draft_id !== editor.owner.draftId || doneDrafts.has(stashKey(editor.owner)));
  // The same meeting's newer draft: it may take over the edits.
  const sameMeeting = newerDraft !== null && owner !== null && newerDraft.meeting_no === owner.meetingNo && newerDraft.slug === owner.slug;
  const takeNewerDraft = () => {
    const e = editorRef.current;
    if (e?.newer) setEditor(fresh(e.newer));
  };
  const keepMyEdits = () => {
    const e = editorRef.current;
    if (!e?.newer || !sameMeeting) return;
    setEditor({ owner: ownerOf(sessionId, e.newer), text: e.text, rev: e.rev + 1, newer: null });
  };
  const closeOrphan = () => setEditor(null);

  const prepareNotes = async () => {
    const a = attemptRef.current;
    if (!a || a.runId === null) return;
    try {
      await invoke("meeting_prepare_notes", { sessionId: a.sessionId, runId: a.runId, attempt: a.id });
    } catch (err) {
      if (attemptRef.current === a) setError(errorMessage(err));
    }
  };

  /** Clear the editor a finished Save or Discard acted on — only if it still
   *  holds exactly that draft and revision, in this dialog or in the stash a
   *  remounted dialog restored from. */
  const settleEditor = (o: NotesOwner, rev: number) => {
    const held = mountedRef.current ? editorRef.current : (editorStash.get(o.sessionId) ?? null);
    if (!held || held.owner.draftId !== o.draftId || held.owner.sessionId !== o.sessionId || held.rev !== rev) return;
    if (mountedRef.current && sessionId === o.sessionId) setEditor(null);
    else editorStash.delete(o.sessionId);
  };

  /** Save exactly the text shown, as its own draft — the user's click is the
   *  only commit. The text is frozen while it saves. */
  const saveNotes = async () => {
    const e = editorRef.current;
    if (!e || notesOpRef.current || e.newer || orphan) return;
    const { owner: o, text: body, rev } = e;
    const token = Symbol("save");
    notesOpRef.current = token;
    setNotesBusy("save");
    try {
      const saved = await invoke<{ slug: string; already?: boolean }>("meeting_notes_save", { sessionId: o.sessionId, draftId: o.draftId, body });
      doneDrafts.add(stashKey(o));
      if (saved.already) {
        // Saved earlier (from another view of this session): THIS text was
        // not written, so it stays on screen.
        if (mountedRef.current) setNotesNote(`These notes were already saved as ${saved.slug}; the text shown was not written.`);
      } else {
        settleEditor(o, rev);
        if (mountedRef.current) setNotesNote(`Saved to this session as ${saved.slug}.`);
      }
    } catch (err) {
      if (mountedRef.current) setNotesNote(errorMessage(err));
    } finally {
      if (notesOpRef.current === token) {
        notesOpRef.current = null;
        setNotesBusy(null);
      }
      void queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId: o.sessionId }] });
    }
  };

  const discardNotes = async () => {
    const e = editorRef.current;
    if (!e || notesOpRef.current || e.newer) return;
    const { owner: o, rev } = e;
    const token = Symbol("discard");
    notesOpRef.current = token;
    setNotesBusy("discard");
    try {
      await invoke("meeting_notes_discard", { sessionId: o.sessionId, draftId: o.draftId });
      doneDrafts.add(stashKey(o));
      settleEditor(o, rev);
    } catch (err) {
      if (mountedRef.current) setNotesNote(errorMessage(err));
    } finally {
      if (notesOpRef.current === token) {
        notesOpRef.current = null;
        setNotesBusy(null);
      }
      void queryClient.invalidateQueries({ queryKey: ["meeting_get", { sessionId: o.sessionId }] });
    }
  };

  /** Quick or Deep answers (build 1): the backend notes it on every question.
   *  One change at a time: the toggle is disabled until the backend answers. */
  const chooseDepth = async (next: boolean) => {
    const a = attemptRef.current;
    if (!a || a.runId === null || next === deep || depthOpRef.current) return;
    const token = Symbol("depth");
    depthOpRef.current = token;
    setDepthBusy(true);
    try {
      await invoke("meeting_set_depth", { sessionId: a.sessionId, runId: a.runId, attempt: a.id, deep: next });
      if (attemptRef.current === a) setDeep(next);
    } catch (err) {
      if (attemptRef.current === a) setError(errorMessage(err));
    } finally {
      if (depthOpRef.current === token) {
        depthOpRef.current = null;
        setDepthBusy(false);
      }
    }
  };

  /** Cancel THIS lookup (build 1; EYES-2 157a661b): it names its turn. The
   *  backend's `false` means it had already ended, so it leaves the strip;
   *  any other failure proves nothing, so it stays, with its Cancel
   *  (EYES-2 5fab5f49). */
  const cancelLookup = async (turn: string) => {
    const a = attemptRef.current;
    if (!a || a.runId === null) return;
    try {
      const stopped = await invoke<boolean>("meeting_cancel_research", {
        sessionId: a.sessionId,
        runId: a.runId,
        attempt: a.id,
        turn,
      });
      if (attemptRef.current !== a || stopped !== false) return;
      setRunningTurns((t) => {
        const next = new Map(t);
        next.delete(turn);
        return next;
      });
    } catch (err) {
      if (attemptRef.current === a) setError(errorMessage(err));
    }
  };

  /** Put a not-answered lookup's questions back in the question box, for
   *  the user to check and send themselves (build 1): a voice hand-off is
   *  the provider's wording, so it is never sent on the user's behalf. An
   *  unsent question already in the box is never replaced (EYES-2). */
  const askAgain = (card: ResearchItem) => {
    if (text.trim()) {
      setStripNote("Your unsent question is still in the box: send or clear it first.");
      askInputRef.current?.focus();
      return;
    }
    setStripNote(null);
    setText(card.questions.map((q) => q.text.trim()).join(" "));
    askInputRef.current?.focus();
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

  // What is happening now, from what was observed (slice 1b I): the
  // researcher's turn, the service's own turns, a Stop. "Hearing you" means
  // the service still holds the user's turn open — not that it heard words.
  // The words go to the live region; the seconds beside them are shown but
  // not announced every second (EYES-2 944473c8).
  const [liveWords, liveSince]: [string, number | null] = silenced
    ? ["Silenced until you speak or type", null]
    : researchSince !== null
      ? ["Researching…", researchSince]
      : turns.assistantSince !== null
        ? ["Speaking…", turns.assistantSince]
        : turns.userSince !== null
          ? ["Hearing you…", turns.userSince]
          : ["Listening", null];
  const [statusWords, statusSince]: [string, number | null] = busy
    ? status === "starting"
      ? ["Starting…", null]
      : status === "orienting"
        ? ["Preparing…", orientSince]
        : ["Connecting…", null]
    : live
      ? [`Live · ${liveWords}`, liveSince]
      : resumable
        ? ["Paused", null]
        : ["Not in a meeting", null];
  const micText =
    diag.mic === "none"
      ? "No microphone"
      : muted || diag.mic === "muted"
        ? "Mic muted"
        : diag.level === null
          ? "Mic on"
          : `Mic ${levelBar(diag.level)}`;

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
          <Button variant="ghost" onClick={toggleMute} disabled={!live || !linkRef.current?.mic} aria-pressed={muted}>
            {muted ? "Unmute" : "Mute"}
          </Button>
          <Button
            variant="ghost"
            onClick={stopTalking}
            disabled={!live || silenced}
            title="Silence the voice now (S). It is told you did not hear the rest, and is heard again when it answers what you say or type next."
          >
            Stop talking
          </Button>
          <Button variant="ghost" onClick={() => void prepareNotes()} disabled={!live}>
            Prepare notes
          </Button>
        </div>
      }
    >
      <div className="flex h-full min-h-0 flex-col gap-2">
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 font-code-sm text-code-sm">
          <span
            className={cn("flex items-center gap-1.5", live ? "text-primary" : "text-muted")}
            title={
              live && turns.userSince !== null
                ? "The voice service is still taking your turn. If you have finished, pause a moment, or type your question."
                : undefined
            }
          >
            <span aria-hidden className={cn("inline-block size-2 rounded-full", live ? "bg-primary" : "bg-outline-variant")} />
            <span role="status">{statusWords}</span>
            {statusSince !== null && <span aria-hidden="true">{`${since(statusSince)} s`}</span>}
          </span>
          {live && (
            <span className="flex items-center gap-1 text-muted">
              <MicIcon aria-hidden className="size-3" />
              {micText}
            </span>
          )}
          {live && (
            <button
              type="button"
              aria-expanded={showDetails}
              className="ml-auto text-muted underline-offset-2 hover:underline"
              onClick={() => setShowDetails((v) => !v)}
            >
              {showDetails ? "Hide details" : "Details"}
            </button>
          )}
        </div>
        {live && showDetails && (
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
        {dropNote && !live && !busy && (
          <p className="font-code-sm text-code-sm text-warning">
            {dropNote}
            {resumable ? " The meeting is paused: Resume meeting continues it." : ""}
          </p>
        )}
        {status === "orienting" && (
          <p className="font-code-sm text-code-sm text-muted">
            Preparing: the meeting reads this session and its project before it talks, as agents do at the start of a
            session. What it reads shows below.
          </p>
        )}
        {orientNote && <p className="font-code-sm text-code-sm text-warning">{orientNote}</p>}
        {restored && <p className="font-code-sm text-code-sm text-muted">{restored}</p>}
        {error && (
          <p role="alert" className="break-words font-code-sm text-code-sm text-error">
            {error}
          </p>
        )}
        {live && (
          <div className="flex flex-wrap items-center gap-2 font-code-sm text-code-sm">
            <span className="text-muted">Answers</span>
            <div role="group" aria-label="Answer depth" className="flex gap-1">
              <Button
                size="sm"
                variant={deep ? "ghost" : "secondary"}
                aria-pressed={!deep}
                disabled={depthBusy}
                onClick={() => void chooseDepth(false)}
              >
                Quick
              </Button>
              <Button
                size="sm"
                variant={deep ? "secondary" : "ghost"}
                aria-pressed={deep}
                disabled={depthBusy}
                onClick={() => void chooseDepth(true)}
              >
                Deep
              </Button>
            </div>
            {deep && <span className="text-muted">thorough, up to 10 minutes a question</span>}
          </div>
        )}
        {live && (pending.running.length > 0 || pending.notAnswered.length > 0) && (
          <section
            aria-label="Open questions"
            className="max-h-36 shrink-0 space-y-1 overflow-y-auto overflow-x-hidden rounded border border-outline-variant px-2 py-1 font-code-sm text-code-sm"
          >
            {pending.running.map((card) => (
              <div key={`open-${card.key}`} role="status">
                <div className="flex items-center gap-2 text-primary">
                  <span className="min-w-0 flex-1 truncate">{`Researching: ${firstQuestion(card)}`}</span>
                  <span aria-hidden="true">{`${since(runningTurns.get(card.turn!) ?? Date.now())} s`}</span>
                  <Button size="sm" variant="ghost" onClick={() => void cancelLookup(card.turn!)}>
                    Cancel
                  </Button>
                </div>
                {card.questions.slice(1).map((q) => (
                  <div key={q.key} className="truncate pl-4 text-muted">{`and: ${clipQuestion(q.text, 120)}`}</div>
                ))}
              </div>
            ))}
            {pending.notAnswered.map((card) => (
              <div key={`unanswered-${card.key}`} className="flex items-center gap-2 text-warning">
                <span className="min-w-0 flex-1 truncate">{`Not answered: ${card.questions.map((q) => q.text.trim()).join(" · ") || "a lookup"}`}</span>
                {card.questions.length > 0 && (
                  <Button size="sm" variant="ghost" onClick={() => askAgain(card)}>
                    Ask again
                  </Button>
                )}
                <Button size="sm" variant="ghost" onClick={() => dismiss(card.key)}>
                  Dismiss
                </Button>
              </div>
            ))}
            {stripNote && <p className="text-muted">{stripNote}</p>}
          </section>
        )}
        <div className="relative flex min-h-0 flex-1 flex-col">
          <div
            ref={listRef}
            role="log"
            aria-label="Meeting transcript"
            onScroll={onScroll}
            className="min-h-0 flex-1 space-y-1.5 overflow-y-auto overflow-x-hidden rounded border border-outline-variant p-2"
          >
            {items.length === 0 && !live && (
              <p className="font-code-sm text-code-sm text-muted">No meeting yet in this session.</p>
            )}
            {items.map((item) =>
              item.kind === "divider" ? (
                // One divider per meeting, so it is plain which meeting a line
                // belongs to (slice 1b C3).
                <div key={item.key} role="separator" className="pt-1 font-label-caps text-label-caps text-muted">
                  {`Meeting ${item.meeting}${clock(item.at) ? ` · ${clock(item.at)}` : ""}`}
                </div>
              ) : item.kind === "say" ? (
                <div key={item.key} className="font-body-md text-body-md">
                  <span
                    className={cn(
                      "mr-2 font-label-caps text-label-caps",
                      item.who === "user" ? "text-on-surface" : "text-primary",
                    )}
                  >
                    {item.who === "user" ? (item.typed ? "You · typed" : "You") : "Assistant"}
                  </span>
                  <span className="whitespace-pre-wrap break-words">{item.text}</span>
                </div>
              ) : item.kind === "research" ? (
                <ResearchCard
                  key={item.key}
                  card={item}
                  open={openCards.has(item.key)}
                  running={item.turn !== null && runningTurns.has(item.turn)}
                  onToggle={() => toggleCard(item.key)}
                />
              ) : item.kind === "checks" ? (
                <ResearchCard
                  key={item.key}
                  card={{
                    kind: "research",
                    key: item.key,
                    turn: null,
                    meeting: 0,
                    label: "Research",
                    questions: [],
                    checks: item.checks,
                    answers: [],
                    unanswered: false,
                    ms: null,
                    at: item.at,
                  }}
                  open={openCards.has(item.key)}
                  running={false}
                  onToggle={() => toggleCard(item.key)}
                />
              ) : (
                <p
                  key={item.key}
                  className={cn("break-words font-code-sm text-code-sm", item.tone === "warning" ? "text-warning" : "text-muted")}
                >
                  {item.text}
                </p>
              ),
            )}
          </div>
          {unseen > 0 && (
            <Button size="sm" variant="secondary" onClick={jumpToLatest} className="absolute bottom-2 right-3 bg-surface-container-high shadow">
              {`Jump to latest (${unseen} new)`}
            </Button>
          )}
        </div>
        {live && (
          <section aria-label="Live caption" className="rounded border border-outline-variant bg-surface-container-low px-3 py-2">
            <div className="flex items-center justify-between gap-2 font-label-caps text-label-caps text-muted">
              <span>{caption && !silenced ? (caption.done ? "Assistant said" : "Assistant is saying") : "Caption"}</span>
              <div role="group" aria-label="Caption size" className="flex items-center gap-1">
                {(["s", "m", "l"] as const).map((size) => (
                  <Button
                    key={size}
                    size="sm"
                    variant="ghost"
                    aria-pressed={captionSize === size}
                    aria-label={size === "s" ? "Small captions" : size === "m" ? "Medium captions" : "Large captions"}
                    onClick={() => setCaptionSize(size)}
                    className={cn(captionSize === size && "text-on-surface")}
                    style={{ fontSize: `${size === "s" ? 11 : size === "m" ? 13 : 15}px` }}
                  >
                    A
                  </Button>
                ))}
              </div>
            </div>
            {/* Not a live region: the transcript announces the finished line
                once; a caption re-read word by word would talk over it. */}
            <p
              aria-live="off"
              data-testid="live-caption"
              className="break-words font-body-md"
              style={{ fontSize: `${CAPTION_PX[captionSize]}px`, lineHeight: 1.5, minHeight: `${CAPTION_PX[captionSize] * 1.5 * 3}px` }}
            >
              {caption && !silenced
                ? (() => {
                    const { earlier, current } = captionParts(caption.text, CAPTION_CHARS[captionSize]);
                    return (
                      <>
                        {earlier && <span className="text-on-surface-variant">{earlier}</span>}
                        <span className="text-on-surface">{current}</span>
                      </>
                    );
                  })()
                : null}
            </p>
          </section>
        )}
        {owner && owner.sessionId === sessionId && (
          <section aria-label="Meeting notes draft" className="space-y-1.5 rounded border border-outline-variant p-2">
            <p className="font-code-sm text-code-sm text-muted">
              {`Notes for meeting ${owner.meetingNo}, drafted when its transcript had ${owner.linesCovered} lines. Saves to this session as `}
              <code className="rounded bg-surface-container-high px-1">{owner.slug}</code>
              {owner.expected
                ? `, replacing the version last changed by ${owner.expected.last_writer ?? "someone"} at ${owner.expected.updated_at}.`
                : "."}
            </p>
            {orphan && (
              <div role="status" className="flex flex-wrap items-center gap-2 font-code-sm text-code-sm text-warning">
                This draft is no longer waiting to be saved (it was saved or discarded), so these edits cannot be saved.
                Copy what you want to keep first.
                <Button variant="ghost" onClick={closeOrphan}>
                  Close it
                </Button>
              </div>
            )}
            {newerDraft &&
              (sameMeeting ? (
                <div role="status" className="flex flex-wrap items-center gap-2 font-code-sm text-code-sm text-warning">
                  A newer draft of these notes is ready; your edits are kept until you choose.
                  <Button variant="ghost" onClick={takeNewerDraft}>
                    Use the new draft
                  </Button>
                  <Button variant="ghost" onClick={keepMyEdits}>
                    Keep my edits
                  </Button>
                </div>
              ) : (
                <div role="status" className="flex flex-wrap items-center gap-2 font-code-sm text-code-sm text-warning">
                  {`Meeting ${newerDraft.meeting_no}'s notes draft replaced this one, so these edits can no longer be saved. Copy what you want to keep first.`}
                  <Button variant="ghost" onClick={takeNewerDraft}>
                    {`Show meeting ${newerDraft.meeting_no}'s draft`}
                  </Button>
                </div>
              ))}
            <textarea
              aria-label="Meeting notes"
              className="h-40 w-full rounded border border-outline-variant bg-surface p-2 font-body-md text-body-md"
              value={notesText}
              readOnly={notesBusy !== null || orphan || (newerDraft !== null && !sameMeeting)}
              onChange={(e) => setNotesText(e.target.value)}
            />
            <div className="flex flex-wrap items-center gap-2">
              <Button onClick={() => void saveNotes()} disabled={notesBusy !== null || !notesText.trim() || newerDraft !== null || orphan}>
                {notesBusy === "save" ? "Saving…" : "Save to this session"}
              </Button>
              <Button variant="ghost" onClick={() => void discardNotes()} disabled={notesBusy !== null || newerDraft !== null || orphan}>
                Discard
              </Button>
              <span className="font-code-sm text-code-sm text-muted">Edit it if you like; only Save writes it.</span>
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
            ref={askInputRef}
            aria-label="Ask the meeting"
            className="min-w-0 flex-1 rounded border border-outline-variant bg-surface px-2 py-1 font-body-md text-body-md"
            placeholder={live ? "Type a question for the meeting's researcher…" : "Start the meeting to type"}
            value={text}
            disabled={!live}
            onChange={(e) => setText(e.target.value)}
          />
          <Button type="submit" variant="secondary" disabled={!live || !text.trim() || sending}>
            Ask
          </Button>
        </form>
      </div>
    </Dialog>
  );
}
