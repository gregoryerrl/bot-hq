import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useParams } from "react-router-dom";
import { ClassicLink, useClassicNavigate } from "../components/ClassicLink";
import { useQueryClient } from "@tanstack/react-query";
import { useTauriQuery, useTauriMutation, errorMessage } from "../hooks/useInvoke";
import { pausedByLine } from "../lib/pause";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { useStoredPause } from "../hooks/useStoredPause";
import { useHealthStore } from "../stores/health";
import { useActivityStore } from "../stores/activity";
import { useRuntimes } from "../relay/useRelayData";
import { NOT_RUNNING, runtimeFor } from "../stores/runtime";
import { HealthDot } from "../components/HealthDot";
import { ContextMeter } from "../components/ContextMeter";
import { BacklogChip, type ParticipantBacklog } from "../components/BacklogChip";
import { useContextStore } from "../stores/context";
import { useDragResize } from "../hooks/useDragResize";
import { useChatStore } from "../stores/chat";
import { formatTimestamp } from "../lib/time";
import { deleteWord, DELETE_TOO, LIST_CHANGED, worktreeLines, type AtClose } from "../lib/worktreeClose";
import { ChatInput } from "../components/ChatInput";
import { useSessionComposer } from "../hooks/useSessionComposer";
import { useSessionHalt } from "../hooks/useSessionHalts";
import { ClosedSessionBar } from "../components/ClosedSessionBar";
import { ErrorBanner } from "../components/ErrorBanner";
import {
  HaltBanner,
  type TrayRow,
} from "../components/HaltBanner";
import { ApprovalGate } from "../components/ApprovalGate";
import { WorkHoldBanner } from "../components/WorkHoldBanner";
import { MeetingDialog } from "../components/MeetingDialog";
import { ScheduledRuns } from "../components/ScheduledRuns";
import { ChatPane } from "../components/ChatPane";
import { DocumentPane } from "../components/DocumentPane";
import { type Phase } from "../components/PhasePill";
import { PHASE_NAMES } from "../lib/phase";
import { SessionFindingsBanner } from "../components/SessionFindingsBanner";
import { SessionPolicyPanel } from "./SessionPolicyPanel";
import { GateChipsContext, gateChipsOf } from "../lib/gateChips";
import {
  ATTENTION_IDLE_LABEL,
  ATTENTION_IDLE_TOOLTIP,
  ATTENTION_IDLE_UNFLAGGED,
} from "../lib/attention";
import {
  authorLabel,
  participantAccount,
  participantLabel,
  participantRuntime,
  useParticipantLabels,
  type ParticipantView,
} from "../lib/participants";
import { FileViewerDialog } from "../components/FileViewerDialog";
import { SpawnBadge } from "../components/SpawnBadge";
import type { AppError, ResolveResult, SessionInfo } from "../lib/bindings";
import { Button } from "../components/ui/Button";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { ArrowLeftIcon, BranchIcon, EditIcon, GearIcon, MicIcon, WarnIcon } from "../components/icons";
import { Skeleton } from "../components/ui/Skeleton";
import { invoke } from "@tauri-apps/api/core";
import { Chip } from "../components/ui/Chip";
import { ParticipantChip, accountTagOf } from "../components/ParticipantChip";
import { authorColorClass } from "../components/authorColor";


/** Hand mirror of the Rust `ParticipantSystemPrompt` (rc3 P1) — the raw-invoke
 * convention `WorkspaceFile` follows, so `bindings.ts` (which is `@ts-nocheck`
 * and regenerates only at app launch) is not what tsc checks here. */
interface ParticipantSystemPrompt {
  slug: string;
  content: string | null;
  bytes: number;
  unavailable: string | null;
}

/** Hand mirror of the Rust `ContextReadingView` (rc3 P7). */
interface ContextReadingView {
  model: string | null;
  used_tokens: number | null;
  reported_window: number | null;
  verdict: string;
  created_at: string;
}

/** One recorded reading as a fixed-width line. Operands are printed exactly as
 *  recorded — a missing one renders as `—`, never as a substituted figure, so a
 *  provider that sent no window stays visibly different from one that did. */
function readingLine(r: ContextReadingView): string {
  const used = r.used_tokens?.toLocaleString() ?? "—";
  const window = r.reported_window?.toLocaleString() ?? "—";
  const pct =
    r.used_tokens !== null && r.reported_window
      ? ` (${Math.floor((r.used_tokens / r.reported_window) * 100)}%)`
      : "";
  // Local time like every other timestamp surface (round 10 — this printed
  // the raw stored UTC string); zone-safe through `parseUtcMs`.
  return `${formatTimestamp(r.created_at)}  ${r.verdict.padEnd(19)}${used} / ${window}${pct}${
    r.model ? `  ${r.model}` : ""
  }`;
}

function normalizePhase(raw: string | null | undefined): Phase | null {
  if (!raw) return null;
  const lower = raw.toLowerCase();
  // Accept either single-letter chips ("I"/"P"/"A"/"V") or full names.
  switch (lower) {
    case "i":
    case "investigate":
      return "investigate";
    case "p":
    case "plan":
      return "plan";
    case "a":
    case "apply":
      return "apply";
    case "v":
    case "verify":
      return "verify";
    default:
      return PHASE_NAMES.includes(lower as Phase) ? (lower as Phase) : null;
  }
}

export function SessionView() {
  const { sessionId = "" } = useParams<{ sessionId: string }>();
  const navigate = useClassicNavigate();

  const {
    data: session,
    error: sessionError,
    isLoading: sessionLoading,
  } = useTauriQuery<SessionInfo | null>("get_session", { sessionId });

  // Who is in this session, in turn order — the header roster (rc3 D10) — plus
  // the key → `ROLE · Model` index every author-keyed surface below resolves
  // through (the turn-status line, and the roster row itself).
  const { participants, labels, hues, slugs } = useParticipantLabels(sessionId);
  // The account the session bills, when every participant bills the same
  // one (see the header's account chip); null when they differ or none says.
  const sharedAccount = useMemo(() => {
    const accounts = participants.map((p) => participantAccount(p));
    const first = accounts[0];
    return first && accounts.every((a) => a?.text === first.text) ? first : null;
  }, [participants]);

  // WS1c (2026-08-27): per-participant delivery lag — the starvation chip's
  // read. Event-driven, NOT a poll (EYES A7 — the refetchInterval polls were
  // deliberately removed; notes.md records the cleanup). No second
  // `agent:messages:batch` subscription either (ChatPane inside this tree
  // already holds one, and the test harness deliberately refuses duplicate
  // subscribers): the chat store's WATERMARK advances on exactly those
  // batches, so the refetch keys on it — throttled trailing-edge, because a
  // busy turn's 50 ms batches would otherwise refetch per chunk.
  const { data: backlogs = [], refetch: refetchBacklogs } = useTauriQuery<
    ParticipantBacklog[]
  >("session_participant_backlogs", { sessionId }, { enabled: !!sessionId });
  const backlogBySlug = new Map(backlogs.map((b) => [b.slug, b]));
  const chatWatermark = useChatStore((s) => s.watermarks[sessionId] ?? 0);
  const backlogRefreshRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => {
    if (chatWatermark === 0) return;
    if (backlogRefreshRef.current != null) return;
    backlogRefreshRef.current = setTimeout(() => {
      backlogRefreshRef.current = null;
      void refetchBacklogs();
    }, 3_000);
  }, [chatWatermark, refetchBacklogs]);
  useEffect(
    () => () => {
      if (backlogRefreshRef.current) clearTimeout(backlogRefreshRef.current);
    },
    [],
  );

  // rc3 D30: why the session stopped, rendered above the input box. Same query
  // key the tray tab uses, so answering anywhere invalidates both.
  const { data: trayRows = [] } = useTauriQuery<TrayRow[]>("list_session_tray", {
    sessionId,
  });
  // rc3 D35: the halt is SESSION state — its own slot, its own query, nothing
  // to do with the tray. Invalidated by the same awaiting/halt-cleared events.
  const { data: sessionHalt = null } = useSessionHalt(sessionId);
  // The composer's wiring — pickers, Stage, send/stage/unstage/cancel/resume —
  // shared with Relay's session page so the two pages never send differently.
  const { pendingApprovals, inputProps: composerProps } = useSessionComposer(
    sessionId,
    trayRows,
  );
  const gateChips = useMemo(() => gateChipsOf(trayRows), [trayRows]);
  // Respawn agents on mount. Idempotent — `ensure_session_started` is a no-op
  // if the session's agents are already running. Reads each agent's stored
  // claude session id from the session row + passes `--resume <uuid>` so they
  // come back with full memory.
  const respawn = useTauriMutation<void, { sessionId: string }>(
    "respawn_session",
  );
  // rc3 round-4: the phase-write path the harness already promised agents.
  // Same `AppState::advance_phase` the agent-side tool reaches, so the user's
  // path and the participants' cannot drift.
  const advancePhase = useTauriMutation<
    void,
    { sessionId: string; target: string }
  >("advance_session_phase");
  const [respawnError, setRespawnError] = useState<AppError | null>(null);
  // Bumped by the HaltBanner's tray pointer; DocumentPane opens its Tray tab
  // on any change (round 10 — the pointer used to be a button wired to nothing).
  const [openTraySignal, setOpenTraySignal] = useState(0);
  const openTray = useCallback(() => setOpenTraySignal((n) => n + 1), []);
  // Stable per session, so `memo(ChatMessage)` rows are not re-rendered by a
  // fresh arrow on every SessionView render (round 10).
  const onViewFile = useCallback(
    (path: string) => setViewFile({ sessionId, path }),
    [sessionId],
  );
  // A refused phase advance (an open gate, unresolved findings, an invalid
  // target) used to snap the select back with no message — indistinguishable
  // from a mis-click (round 8). Rendered beside the select; cleared on the
  // next attempt.
  const [phaseError, setPhaseError] = useState<string | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  // The session's voice meeting (slice 1): opening the dialog starts nothing;
  // Start meeting does. Closing it ends the meeting and keeps any hold.
  const [meetingOpen, setMeetingOpen] = useState(false);


  // Resizable chat/document split. `leftPct` is the chat pane's width as a % of
  // the container; the rest goes to the DocumentPane. Seeded from localStorage
  // and clamped to [25,75] so neither pane can be dragged away entirely.
  const splitContainerRef = useRef<HTMLDivElement>(null);
  const [leftPct, setLeftPct] = useState<number>(() => {
    const saved = Number(localStorage.getItem("bothq:split:leftPct"));
    return Number.isFinite(saved) && saved >= 25 && saved <= 75 ? saved : 60;
  });
  const onSplitHandleDown = useDragResize({
    containerRef: splitContainerRef,
    value: leftPct,
    setValue: setLeftPct,
    storageKey: "bothq:split:leftPct",
    compute: (ev, rect) =>
      Math.min(75, Math.max(25, ((ev.clientX - rect.left) / rect.width) * 100)),
  });
  // rc3 P1: the composed system prompt of whichever participant chip was
  // clicked. Held as resolved TEXT rather than a slug so a slow read can't land
  // under a different participant's heading.
  // A file a gate names (`--body-file /tmp/x.md`), opened in the same
  // full-screen viewer the prompt view uses; `read_workspace_file` reads it.
  const [viewFile, setViewFile] = useState<{
    sessionId: string;
    path: string;
  } | null>(null);
  const [promptView, setPromptView] = useState<{
    title: string;
    text: string;
    note?: string;
  } | null>(null);

  /** Read what this participant was actually told, and show it. */
  const openComposedPrompt = async (p: ParticipantView) => {
    const title = `${participantLabel(p)} — composed system prompt`;
    try {
      const view = await invoke<ParticipantSystemPrompt>(
        "get_participant_system_prompt",
        { sessionId, slug: p.slug },
      );
      setPromptView({
        title,
        // An unavailable prompt still opens the dialog, carrying its reason —
        // a blank pane would read as "the prompt is empty", which is the
        // opposite of what this view exists to show.
        text: view.content ?? view.unavailable ?? "",
        note: view.content
          ? `${view.bytes.toLocaleString()} bytes, composed at spawn. bot-hq APPENDS this to ` +
            `claude-code's own system prompt, so what you see here is bot-hq's portion only.`
          : undefined,
      });
    } catch (e) {
      setPromptView({ title, text: errorMessage(e) });
    }
  };

  /** What this participant's context window was doing — including after the
   *  session is closed, which is when it matters (rc3 P7). */
  const openContextHistory = async (p: ParticipantView) => {
    const title = `${participantLabel(p)} — context readings`;
    try {
      const rows = await invoke<ContextReadingView[]>(
        "list_participant_context_readings",
        { sessionId, slug: p.slug },
      );
      setPromptView({
        title,
        text: rows.length
          ? rows.map(readingLine).join("\n")
          : "No readings recorded for this participant yet — it has not " +
            "completed a turn since bot-hq started recording them.",
        note:
          "One row per completed turn, oldest first. `no_window` means the " +
          "provider reported no context window, so no meter was possible; " +
          "`implausible_window` means the prompt exceeded the window it was " +
          "accepted into, so the figure is not trusted for display. Nothing " +
          "here is substituted from the model's configured context window.",
      });
    } catch (e) {
      setPromptView({ title, text: errorMessage(e) });
    }
  };

  // This view stays while the route goes from one session to another, so all of
  // a close carries its session: what the dialog lists is what it closes, and
  // an answer about a session that is not shown any more is dropped.
  const [closingId, setClosingId] = useState<string | null>(null);
  const [closeError, setCloseError] = useState<string | null>(null);
  // `seen`, B4: # of uncommitted entries in the session's working tree, probed
  // when the user opens the close-confirm so the dialog can warn the work will
  // be kept. `changed`: another list than the one the user pressed on.
  const [closeAsked, setCloseAsked] = useState<{ of: string; seen: AtClose | null; changed?: boolean } | null>(null);
  const shownRef = useRef(sessionId);
  useEffect(() => {
    shownRef.current = sessionId;
    setCloseAsked(null);
    setCloseError(null);
    // So does a title that is typed, and the error of its rename.
    setTitleEdit(null);
    setRenameFailed(null);
  }, [sessionId]);
  const atClose = closeAsked?.seen ?? null;
  const dirtyCount = atClose?.dirty_count ?? 0;
  const deleteShown = deleteWord(atClose);
  // B2: live agent health for this session (drives the header dots).
  const health = useHealthStore((s) => s.bySession[sessionId]);
  const attention = useHealthStore((s) => s.attentionBySession[sessionId]);
  const agentContext = useContextStore((s) => s.bySession[sessionId]);
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  // #199: who took the Pause and when, from its stored record.
  const storedPause = useStoredPause(sessionId, activity);
  // Per-agent busy flags for the chat-input turn-status line. Parallel to
  // `activity`; keyed by participant slug, rendered as ROLE · Model.
  const busy = useActivityStore((s) => s.busyBySession[sessionId]);

  // Inline title rename. `editingTitle === null` = display mode; a string =
  // the in-progress edit. Commit on Enter/blur, cancel on Escape.
  const queryClient = useQueryClient();
  // Both carry their session, as the close question does.
  const [titleEdit, setTitleEdit] = useState<{ of: string; text: string } | null>(null);
  const editingTitle = titleEdit?.of === sessionId ? titleEdit.text : null;
  const [renameFailed, setRenameFailed] = useState<{ of: string; error: string } | null>(null);
  const renameError = renameFailed?.of === sessionId ? renameFailed.error : null;
  const commitRename = async () => {
    const next = (editingTitle ?? "").trim();
    setTitleEdit(null);
    if (!next || !session || next === session.title) return;
    try {
      await invoke("rename_session", { sessionId, title: next });
      queryClient.invalidateQueries({ queryKey: ["get_session"] });
      queryClient.invalidateQueries({ queryKey: ["list_sessions"] });
    } catch (e) {
      if (shownRef.current === sessionId) setRenameFailed({ of: sessionId, error: errorMessage(e) });
    }
  };

  // The actual force-close, fired only after the user confirms in the dialog.
  // The backend kill is unconditional — it does not wait for an in-flight turn.
  // `word`: the dialog's second button, the word that the files it lists
  // go with the worktree. An answer is another list: nothing was closed.
  const onCloseSession = async (word: string | null = null) => {
    if (!closeAsked) return;
    const { of } = closeAsked;
    setCloseAsked(null);
    setClosingId(of);
    setCloseError(null);
    try {
      // On success the `session:closed` event (listener below) navigates back
      // to the dashboard, so this component unmounts — no need to reset state.
      const now = await invoke<AtClose | null>("close_session", {
        sessionId: of,
        archive: true,
        ...(word ? { deleteShown: word } : {}),
      });
      if (now) {
        setClosingId((id) => (id === of ? null : id));
        if (shownRef.current === of) setCloseAsked({ of, seen: now, changed: true });
      }
    } catch (e) {
      setClosingId((id) => (id === of ? null : id));
      if (shownRef.current === of) setCloseError(errorMessage(e));
    }
  };

  // B4: probe for uncommitted work before opening the close-confirm, so the
  // dialog can warn the user it'll be kept (not committed), and for the files
  // git ignores, so it can say which stay and which go. Best-effort — the
  // dialog opens regardless if the probe fails.
  const onCloseClick = async () => {
    let seen: AtClose | null = null;
    try {
      seen = await invoke<AtClose>("check_session_dirty", { sessionId });
    } catch {
      // ignore — show the dialog without the warning
    }
    if (shownRef.current === sessionId) setCloseAsked({ of: sessionId, seen });
  };

  // Round 10 (B4): a CLOSED session is read-only history — no respawn on
  // view. Waits for the row (`session` is undefined until `get_session`
  // answers) and skips when `closed_at` is set; the backend refuses a closed
  // row too (`ensure_session_started`), so this is the frontend half of one
  // rule, not the rule. The Reopen button (`ClosedSessionBar`) is the only way
  // an archived session's participants come back; once it clears `closed_at`
  // the invalidated read re-runs this effect, which then finds the roster
  // already live and no-ops.
  const closedAt = session?.closed_at ?? null;
  const dormant = runtimeFor(useRuntimes(), sessionId) === null && !closedAt;
  const sessionKnown = session !== undefined;
  useEffect(() => {
    if (!sessionId || !sessionKnown || closedAt) return;
    setRespawnError(null);
    respawn.mutate(
      { sessionId },
      {
        onSuccess: () => void queryClient.invalidateQueries({ queryKey: ["get_session_runtime"] }),
        onError: (err) => setRespawnError(err),
      },
    );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId, sessionKnown, closedAt]);

  const clearChat = useChatStore((s) => s.clear);

  // IPAV phase indicator. `get_session_phase` (in-memory on `CoreAppState`) is
  // invalidated by the global `session:phase_changed` listener in Providers, so
  // a phase transition refetches it and the effect below re-syncs local state.
  const { data: initialPhase } = useTauriQuery<string | null>(
    "get_session_phase",
    { sessionId },
    { enabled: !!sessionId },
  );
  const [phase, setPhase] = useState<Phase | null>(null);
  useEffect(() => {
    setPhase(normalizePhase(initialPhase));
  }, [initialPhase]);
  // When THIS session finishes closing, purge its messages from the store
  // (closed sessions otherwise accumulate forever) and leave its now-dead
  // view for the dashboard instead of stranding the user inside it.
  useTauriEvent<{ session_id: string }>(
    "session:closed",
    (payload) => {
      if (payload.session_id !== sessionId) return;
      clearChat(sessionId);
      navigate("/");
    },
    [sessionId, navigate, clearChat],
  );
  if (!session) {
    // `data` is undefined for the whole first fetch (and its retry), so a cold
    // open used to flash "Session not found" before the row arrived. Only a
    // settled empty answer is "not found".
    if (sessionLoading && !sessionError) {
      return (
        <div className="p-6" aria-busy="true" aria-label="Loading session">
          <Skeleton
            className="space-y-3"
            rowClassName="h-5 rounded bg-surface-container"
          />
        </div>
      );
    }
    return (
      <div className="p-6 font-body-md text-body-md text-on-surface-variant">
        {sessionError ? (
          <>
            <p className="mb-2 text-on-error-container">
              Failed to load session: {sessionError.message}
            </p>
            <p className="font-code-sm text-code-sm text-muted">id: {sessionId}</p>
          </>
        ) : (
          <>Session not found.</>
        )}{" "}
        <ClassicLink to="/" className="text-tertiary underline">
          Back to dashboard
        </ClassicLink>
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col">
      {/* The visual pass, S4: two fixed rows. Row 1 is the session — the way
          back, the title, the phase and the actions — and never wraps (the
          title truncates). Row 2 is what runs in it — the id, the worktree,
          the account, the roster as one chip per participant, the review
          state — and wraps BETWEEN chips, never inside one. */}
      <header className="border-b border-outline-variant px-4 py-2">
        <div className="flex min-w-0 items-center gap-3">
          <ClassicLink
            to="/"
            className="inline-flex shrink-0 items-center gap-1 font-code-sm text-code-sm text-on-surface-variant hover:text-on-surface"
          >
            <ArrowLeftIcon className="size-3.5" />
            Dashboard
          </ClassicLink>
          <div className="min-w-0 flex-1">
            {editingTitle === null ? (
              <h2 className="group flex min-w-0 items-center gap-1 font-headline-md text-headline-md tracking-tight">
                {/* Row 1 never wraps, so a long title truncates; the whole
                    title is its tooltip. */}
                <span className="truncate" title={session.title}>
                  {session.title}
                </span>
                <button
                  type="button"
                  aria-label="Rename session"
                  title="Rename session"
                  onClick={() => {
                    setRenameFailed(null);
                    setTitleEdit({ of: sessionId, text: session.title });
                  }}
                  className="shrink-0 px-1 text-on-surface-variant opacity-0 transition-opacity hover:text-on-surface focus:opacity-100 group-hover:opacity-100"
                >
                  <EditIcon className="size-3.5" />
                </button>
              </h2>
            ) : (
              <input
                autoFocus
                value={editingTitle}
                onChange={(e) => setTitleEdit({ of: sessionId, text: e.target.value })}
                onBlur={commitRename}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    commitRename();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    setTitleEdit(null);
                  }
                }}
                aria-label="Session title"
                className="w-full max-w-sm rounded border border-outline-variant bg-surface px-2 py-0.5 font-headline-md text-headline-md tracking-tight text-on-surface focus:border-primary focus:outline-none"
              />
            )}
          </div>
          {phase && (
            <label className="inline-flex shrink-0 items-center gap-1.5 font-label-caps text-label-caps text-on-surface-variant">
              Phase
              {/* **The user's own hand on the phase**, and until round 4 it
                  did not exist: no Tauri command wrote the phase and this
                  was plain text — while `protocol.rs` told every agent "the
                  ring stops until the user advances the chip". An agent
                  calling `request_phase_advance` could only ever be
                  declined.

                  It lives HERE and not on `SessionPhaseChip`, which is the
                  obvious-looking home: that chip's only render site is the
                  dashboard tile, whose whole surface is `onClick={open}` →
                  navigate, so a button inside it would both advance and
                  navigate away (and nest interactives). It also puts the
                  control in the list rather than in the session — and the
                  escape valve for a stalled phase is needed while you are
                  IN one. */}
              <select
                aria-label="Session phase"
                className="rounded border border-outline-variant bg-surface-container-lowest px-1.5 py-0.5 font-code-sm text-code-sm text-on-surface focus:border-primary focus:outline-none"
                value={phase}
                onChange={(e) => {
                  setPhaseError(null);
                  void advancePhase
                    .mutateAsync({
                      sessionId,
                      target: e.target.value,
                    })
                    .catch((err: unknown) => setPhaseError(errorMessage(err)));
                }}
              >
                {PHASE_NAMES.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
            </label>
          )}
          <div className="flex shrink-0 items-center gap-2">
            <Button
              variant="ghost"
              size="sm"
              title="Meeting — talk with a read-only voice assistant about this session"
              aria-label="Meeting"
              onClick={() => setMeetingOpen(true)}
            >
              <MicIcon className="mr-1 inline-block size-3.5 align-middle" />
              Meeting
            </Button>
            <Button
              variant="ghost"
              size="icon"
              title="Session settings — policy & push gate"
              aria-label="Session settings"
              onClick={() => setSettingsOpen(true)}
            >
              <GearIcon />
            </Button>
            {/* Labelled, not a bare ✕: the glyph read as "close this view"
                while the action ends the agents and archives the session;
                ← Dashboard is the way back. The confirm stays behind it. */}
            <Button
              variant="ghost"
              size="sm"
              title="Ends the session's agents and archives it (asks first)"
              aria-label="Close session"
              disabled={closingId === sessionId}
              onClick={onCloseClick}
            >
              {closingId === sessionId ? "Closing…" : "Close session…"}
            </Button>
          </div>
        </div>
        {phaseError && (
          <p role="alert" className="mt-1 break-words font-code-sm text-code-sm text-error" title={phaseError}>
            Phase not advanced: {phaseError}
          </p>
        )}
        <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 font-code-sm text-code-sm text-on-surface-variant">
          <code className="break-all font-code-sm text-code-sm text-muted">{sessionId}</code>
          {session.base_repo_path && (
            <span
              className="inline-flex shrink-0 items-center gap-1 text-muted"
              title={`Isolated worktree of ${session.base_repo_path} — work lands on branch bothq/${sessionId}`}
            >
              <BranchIcon className="size-3" />
              worktree
            </span>
          )}
          {/* 0090: which Claude account the session bills, from each
              participant's SPAWN SNAPSHOT (the email the CLI reported, else
              the config dir). Shown ONCE when every participant bills the
              same account; when they differ, each chip carries a short tag
              instead (EYES: who bills which stays readable without a hover).
              Nothing for a row that predates 0090 or bills a gateway. */}
          {sharedAccount && (
            <Chip tone="neutral" title={sharedAccount.title} data-testid="session-account">
              {sharedAccount.text}
            </Chip>
          )}
          {/* rc3 D10 + the roster the user asked for: who is IN this session,
              as ROLE · Model, legible while it runs. */}
          {participants.map((p) => {
            const label = participantLabel(p);
            const account = participantAccount(p);
            const tag = sharedAccount ? null : accountTagOf(p);
            return (
              <ParticipantChip
                key={p.id}
                label={label}
                hueClass={authorColorClass(label, hues)}
                enabled={p.enabled}
                title={
                  (p.enabled
                    ? `Participant ${p.turn_position + 1} — ${p.participation_mode}. Live agent health.`
                    : `Participant ${p.turn_position + 1} — not running in this session.`) +
                  (account ? ` ${account.title}.` : "")
                }
                onOpenPrompt={() => void openComposedPrompt(p)}
              >
                {/* CONFIGURATION, beside the label: what this participant was
                    spawned with is a fact about the spawn, while the dot and
                    the meter are facts about the process. */}
                <SpawnBadge participant={p} />
                {tag && account && (
                  <Chip size="sm" tone="neutral" data-testid={`participant-account-${p.slug}`} title={account.title}>
                    {tag}
                  </Chip>
                )}
                {/* Both stores hold TWO key spaces: the live
                    `session:agent_health` / `session:agent_context` events
                    key by the participant's slug, while the mount backfill
                    unpacks the slot-shaped `get_session_runtime` pair. A bare
                    `[p.slug]` read the first and missed the second, so every
                    dot and meter went blank after a restart until the next
                    transition — `participantRuntime` spans both. It needs the
                    whole roster because a slot is a place IN it: the backend
                    numbers slots over the SPAWNABLE rows, so a disabled or
                    on-demand row shifts every slot after it. */}
                <HealthDot health={dormant && p.enabled ? "dormant" : participantRuntime(health, participants, p)} name={label} />
                {dormant && p.enabled && <span className="font-code-sm text-code-sm text-on-surface-variant">{NOT_RUNNING}</span>}
                <ContextMeter
                  context={participantRuntime(agentContext, participants, p)}
                  name={label}
                  onOpenHistory={() => void openContextHistory(p)}
                />
                <BacklogChip backlog={backlogBySlug.get(p.slug)} name={label} />
              </ParticipantChip>
            );
          })}
          <SessionFindingsBanner sessionId={sessionId} />
          {attention === ATTENTION_IDLE_UNFLAGGED && (
            <Chip tone="warning" title={ATTENTION_IDLE_TOOLTIP}>
              {ATTENTION_IDLE_LABEL}
            </Chip>
          )}
        </div>
      </header>

      {/* One instance per session (EYES-2 3b8f8847): no form state can
          outlive the session it belongs to. */}
      <MeetingDialog key={sessionId} sessionId={sessionId} open={meetingOpen} onClose={() => setMeetingOpen(false)} />

      <ConfirmDialog
        open={closeAsked?.of === sessionId}
        title="Force-close session?"
        message={
          <>
            This <strong className="text-on-surface">force-closes</strong> the
            session and stops every participant immediately — their subprocesses
            are killed regardless of any in-flight work. The session moves to
            Settings → Archive; reopening later resumes them via{" "}
            <code className="text-on-surface">--resume</code>.
            {dirtyCount > 0 && (
              <span className="mt-2 block text-warning">
                <WarnIcon className="mr-1 inline-block size-3 align-middle" />
                {dirtyCount} uncommitted change{dirtyCount === 1 ? "" : "s"}{" "}
                in this session's working tree will be kept, not committed.
              </span>
            )}
            {closeAsked?.changed && <span className="mt-2 block">{LIST_CHANGED}</span>}
            {worktreeLines(atClose).map((line) => (
              <span key={line.text} className="mt-2 block">
                {line.text}
                {line.names.map((name) => (
                  <span key={name} className="block break-all pl-4 font-code-sm text-code-sm text-on-surface-variant">
                    {name}
                  </span>
                ))}
              </span>
            ))}
          </>
        }
        confirmLabel="Force-close"
        cancelLabel="Keep open"
        confirmVariant="danger"
        also={deleteShown ? { label: DELETE_TOO, onClick: () => void onCloseSession(deleteShown) } : undefined}
        onConfirm={() => void onCloseSession()}
        onCancel={() => setCloseAsked(null)}
      />

      {/* rc3 P1: ~48 KB of standing instruction that nothing could display
          until now. Full-screen, because reading it is the point. */}
      <FileViewerDialog
        target={viewFile}
        inlineTitle={promptView?.title}
        inlineText={promptView?.text}
        inlineNote={promptView?.note}
        onClose={() => {
          setPromptView(null);
          setViewFile(null);
        }}
      />

      {respawnError && (
        <ErrorBanner
          edge
          label="Agent spawn failed:"
          message={respawnError.message}
          dismissLabel="retry"
          onDismiss={() => {
            setRespawnError(null);
            respawn.mutate(
              { sessionId },
              { onError: (err) => setRespawnError(err) },
            );
          }}
        />
      )}

      {closeError && (
        <ErrorBanner
          edge
          label="Close failed:"
          message={closeError}
          onDismiss={() => setCloseError(null)}
        />
      )}

      {renameError && (
        <ErrorBanner
          edge
          label="Rename failed:"
          message={renameError}
          onDismiss={() => setRenameFailed(null)}
        />
      )}

      {/* The session's workspace: chat beside the documents. Its two subtabs
          (Context, Terminal) were removed 2026-12, and with them the subtab row. */}
      <div
        ref={splitContainerRef}
        id="session-workspace"
        aria-label="Workspace"
        className="flex min-h-0 flex-1"
      >
        <section
          style={{ flexBasis: `${leftPct}%` }}
          className="flex h-full min-h-0 min-w-0 shrink-0 grow-0 flex-col border-r border-outline-variant"
        >
          {/* Chat history + live batches — virtualized, and a render boundary:
              per-batch re-renders stop inside ChatPane instead of re-rendering
              this whole view (header, subtabs, DocumentPane). */}
          {/* Feedback #61: an 8-hex token in a chat message that resolves to a
              gate of THIS session renders with the gate's state beside it. */}
          <GateChipsContext.Provider value={gateChips}>
            <ChatPane sessionId={sessionId} onViewFile={onViewFile} />
          </GateChipsContext.Provider>

          <div className="border-t border-outline-variant">
            {/* Round 10 (B4): a closed session's history is read-only — the
                composer, the halt banner and the gate slot all stand down for
                the one control that applies, Reopen. */}
            {closedAt ? (
              <ClosedSessionBar sessionId={sessionId} closedAt={closedAt} />
            ) : (
            <>
            {/* Feedback #66a: approved commands waiting for their run window,
                each with the user's Cancel. */}
            <ScheduledRuns
              rows={trayRows}
              label={(agent) => authorLabel(agent, labels)}
              hues={hues}
              onCancel={async (choiceId) => {
                await invoke("cancel_scheduled_gate", { choiceId });
                await queryClient.invalidateQueries({
                  queryKey: ["list_session_tray", { sessionId }],
                });
              }}
            />
            {/* rc3 D30: the halt sits ABOVE the box that answers it. */}
            <HaltBanner
              halt={sessionHalt}
              rows={trayRows}
              label={(agent) => authorLabel(agent, labels)}
              hues={hues}
              onOpenTray={openTray}
            />
            {/* The meeting work hold (voice meeting slice 1): above the box
                whose messages it holds, with its one release, Resume work. */}
            <WorkHoldBanner
              sessionId={sessionId}
              busyLabels={Object.entries(busy ?? {})
                .filter(([, isBusy]) => isBusy)
                .map(([key]) => authorLabel(key, labels))}
            />
            {/* rc3 D33: an approval TAKES the input slot. Something is
                synchronously blocked on it — a pre-push hook, a gated command —
                so it is not a card to get to later. Oldest first: a user
                approving a push needs to read that push, not five at once. */}
            {pendingApprovals.length > 0 ? (
              <ApprovalGate
                rows={pendingApprovals}
                label={(agent) => authorLabel(agent, labels)}
                hues={hues}
                // The busy map is slot-keyed; a close card names its declarer
                // by slug (feedback #87 c).
                isActing={(agent) =>
                  Object.entries(busy ?? {}).some(
                    ([key, isBusy]) =>
                      isBusy && (Object.hasOwn(slugs, key) ? slugs[key] : key) === agent,
                  )
                }
                onResolve={async (choiceId, picked, confirmStale = false) => {
                  const res = await invoke<ResolveResult>("resolve_choice", {
                    choiceId,
                    picked,
                    confirmStale,
                  });
                  await queryClient.invalidateQueries({
                    queryKey: ["list_session_tray", { sessionId }],
                  });
                  return res;
                }}
                onCancel={async () => {
                  await invoke("cancel_session_turn", { sessionId });
                }}
                onViewFile={onViewFile}
              />
            ) : (
            /* key remounts the input per session so the draft seed (a lazy
                initializer) re-runs — without it, switching sessions would
                carry session A's text into session B. */
            <ChatInput
              key={sessionId}
              {...composerProps}
              placeholder="Broadcast to every participant…"
              activity={activity}
              busy={busy}
              // The busy map's keys are slot keys (Providers.tsx unpacks the
              // frozen `slot0_busy`/`slot1_busy` pair); `labels` indexes both
              // key spaces, so one lookup names the participant either way.
              busyLabel={(key) => authorLabel(key, labels)}
              // …and the chat rows the status line reads are authored by slug.
              busySlug={(key) => (Object.hasOwn(slugs, key) ? slugs[key] : key)}
              authorHues={hues}
              // rc3 D17: typing `@` offers THIS session's participants and
              // nothing else, which is what makes mentioning a non-participant
              // impossible to express rather than an error to report. Disabled
              // rows are left out — there is no process behind one to summon.
              mentionables={participants
                .filter((p) => p.enabled)
                .map((p) => ({ slug: p.slug, label: participantLabel(p) }))}
              pausedBy={pausedByLine(storedPause)}
              onClose={onCloseClick}
            />
            )}
            </>
            )}
          </div>
        </section>

        <div
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize chat and document panes"
          onMouseDown={onSplitHandleDown}
          className="w-1.5 shrink-0 cursor-col-resize bg-transparent transition-colors hover:bg-primary/40"
        />

        <div className="min-h-0 min-w-0 flex-1">
          <DocumentPane
            sessionId={sessionId}
            sessionPhase={phase}
            openTraySignal={openTraySignal}
          />
        </div>
      </div>

      <SessionPolicyPanel
        sessionId={sessionId}
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
      />
    </div>
  );
}
