import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Link, useNavigate, useParams, useSearchParams } from "react-router-dom";
import { useQueryClient } from "@tanstack/react-query";
import { useTauriQuery, useTauriMutation, errorMessage } from "../hooks/useInvoke";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { useHealthStore } from "../stores/health";
import { useActivityStore } from "../stores/activity";
import { HealthDot } from "../components/HealthDot";
import { ContextMeter } from "../components/ContextMeter";
import { BacklogChip, type ParticipantBacklog } from "../components/BacklogChip";
import { useContextStore } from "../stores/context";
import { useDragResize } from "../hooks/useDragResize";
import { useChatStore } from "../stores/chat";
import { formatTimestamp } from "../lib/time";
import { ChatInput, draftKeyFor } from "../components/ChatInput";
import { ClosedSessionBar } from "../components/ClosedSessionBar";
import { ErrorBanner } from "../components/ErrorBanner";
import {
  HaltBanner,
  isApproval,
  isTrayItem,
  type SessionHalt,
  type TrayRow,
} from "../components/HaltBanner";
import { useTrayStaging, stagedFor } from "../stores/trayStaging";
import { picksDiffer, stagedKey } from "../lib/staging";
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
import { cn } from "../lib/cn";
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
import { SubTabButton } from "../components/SubTabButton";
import { Skeleton } from "../components/ui/Skeleton";
import { SessionContextTab } from "./SessionContextTab";
import { SessionTerminalTab } from "./SessionTerminalTab";
import { invoke } from "@tauri-apps/api/core";
import { shortSessionId } from "../lib/sessionId";
import { Chip } from "../components/ui/Chip";
import { ParticipantChip, accountTagOf } from "../components/ParticipantChip";
import { authorColorClass } from "../components/authorColor";


/** Session-container subtabs. Workspace = chat + IPAV documents (the
 * original session view); Context and Terminal land with this arc. */
type SessionTab = "workspace" | "context" | "terminal";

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
  // Feedback #89: the dashboard's Action items "Open" lands here with the
  // document to show (`?doc=<slug>`); the document pane selects its tab.
  const [searchParams] = useSearchParams();
  const openDocSlug = searchParams.get("doc");
  const navigate = useNavigate();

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
  const { data: sessionHalt = null } = useTauriQuery<SessionHalt | null>(
    "get_session_halt",
    { sessionId },
  );
  // ideas.md 2026-08-24: the composer's `#` picker references internal
  // documents — THIS session's IPAV/custom docs (never another session's) and
  // the Context Library's agent-visible files. Picking inserts the reference
  // at pick time: a `(session doc: slug)` the agent resolves with
  // `session_doc_read`, or a CL file's absolute path the agent Reads verbatim.
  const { data: sessionDocs = [] } = useTauriQuery<
    { slug: string; phase: string | null }[]
  >("session_doc_search", { sessionId });
  const { data: clRows = [] } = useTauriQuery<
    {
      project_id: string;
      file_path: string;
      agent_visible: boolean;
      abs_path: string | null;
    }[]
  >("cl_index_search", {});
  // Keys are the TOKENS the box shows (round 13): always project-namespaced
  // for CL files (`#bot-hq/conventions.md`), `doc/<slug>` for this session's
  // docs — same-named files across projects stay tell-apart-able, and the
  // token round-trips to its expansion at Send.
  const docMentionables = useMemo(
    () => [
      ...sessionDocs.map((d) => ({
        key: `doc/${d.slug}`,
        label: d.phase ? `doc/${d.slug} (${d.phase})` : `doc/${d.slug}`,
        insert: `(session doc: ${d.slug})`,
      })),
      ...clRows
        .filter((r) => r.agent_visible && r.abs_path)
        .map((r) => ({
          key: `${r.project_id}/${r.file_path}`,
          label: `${r.project_id}/${r.file_path}`,
          insert: r.abs_path!,
        })),
    ],
    [sessionDocs, clRows],
  );
  // ideas.md 2026-08-24: `/` promptcodes — user-configured code → prompt pairs
  // (Settings → Promptcodes, `app_settings` key "promptcodes"). Parsed
  // defensively: a malformed value reads as "none configured".
  const { data: promptcodesRaw = null } = useTauriQuery<string | null>(
    "get_app_setting",
    { key: "promptcodes" },
  );
  const promptcodes = useMemo(() => {
    if (!promptcodesRaw) return [];
    try {
      const parsed = JSON.parse(promptcodesRaw) as unknown;
      if (!Array.isArray(parsed)) return [];
      return parsed.filter(
        (c): c is { code: string; prompt: string } =>
          typeof c === "object" &&
          c !== null &&
          typeof (c as { code?: unknown }).code === "string" &&
          typeof (c as { prompt?: unknown }).prompt === "string" &&
          (c as { code: string }).code.trim() !== "",
      );
    } catch {
      return [];
    }
  }, [promptcodesRaw]);
  // rc3 D33: approvals are not parkable — they take the input slot. The gate
  // shows rows[0], and `tray_entries_for_session` is already `ORDER BY id ASC`,
  // so the row that has been blocking longest is the one asked first.
  const pendingApprovals = useMemo(
    () => trayRows.filter((r) => r.status === "pending" && isApproval(r)),
    [trayRows],
  );
  const gateChips = useMemo(() => gateChipsOf(trayRows), [trayRows]);
  // rc3 D34: tray picks staged to travel with the next Send. Pruned against
  // the pending rows at Send time — a row answered or superseded elsewhere
  // must not be re-answered by a stale stage.
  const stagedMap = useTrayStaging((s) => stagedFor(s.staged, sessionId));
  const clearStaged = useTrayStaging((s) => s.clear);
  const stagedCount = useMemo(
    () =>
      trayRows.filter(
        (r) =>
          r.status === "pending" && isTrayItem(r) && stagedMap[r.choice_id],
      ).length,
    [trayRows, stagedMap],
  );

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

  // Active subtab. All three panels stay MOUNTED — inactive ones are `hidden`
  // (display:none) — so chat scroll position, CL editor state, and the xterm
  // buffer survive tab switches (same keep-mounted convention as Settings).
  // Context/Terminal content additionally mounts only on FIRST activation, so
  // opening a session doesn't fire their queries (or spawn a PTY) unseen.
  const [tab, setTab] = useState<SessionTab>("workspace");
  const [contextMounted, setContextMounted] = useState(false);
  const [terminalMounted, setTerminalMounted] = useState(false);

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

  const [closing, setClosing] = useState(false);
  const [closeError, setCloseError] = useState<string | null>(null);
  const [showCloseConfirm, setShowCloseConfirm] = useState(false);
  // B4: # of uncommitted entries in the session's working tree, probed when the
  // user opens the close-confirm so the dialog can warn the work will be kept.
  const [dirtyCount, setDirtyCount] = useState(0);
  // B2: live agent health for this session (drives the header dots).
  const health = useHealthStore((s) => s.bySession[sessionId]);
  const attention = useHealthStore((s) => s.attentionBySession[sessionId]);
  const agentContext = useContextStore((s) => s.bySession[sessionId]);
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  // Per-agent busy flags for the chat-input turn-status line. Parallel to
  // `activity`; keyed by participant slug, rendered as ROLE · Model.
  const busy = useActivityStore((s) => s.busyBySession[sessionId]);

  // Inline title rename. `editingTitle === null` = display mode; a string =
  // the in-progress edit. Commit on Enter/blur, cancel on Escape.
  const queryClient = useQueryClient();
  const [editingTitle, setEditingTitle] = useState<string | null>(null);
  const [renameError, setRenameError] = useState<string | null>(null);
  const commitRename = async () => {
    const next = (editingTitle ?? "").trim();
    setEditingTitle(null);
    if (!next || !session || next === session.title) return;
    try {
      await invoke("rename_session", { sessionId, title: next });
      queryClient.invalidateQueries({ queryKey: ["get_session"] });
      queryClient.invalidateQueries({ queryKey: ["list_sessions"] });
    } catch (e) {
      setRenameError(errorMessage(e));
    }
  };

  // The actual force-close, fired only after the user confirms in the dialog.
  // The backend kill is unconditional — it does not wait for an in-flight turn.
  const onCloseSession = async () => {
    setShowCloseConfirm(false);
    setClosing(true);
    setCloseError(null);
    try {
      // On success the `session:closed` event (listener below) navigates back
      // to the dashboard, so this component unmounts — no need to reset state.
      await invoke("close_session", { sessionId, archive: true });
    } catch (e) {
      setCloseError(errorMessage(e));
      setClosing(false);
    }
  };

  // B4: probe for uncommitted work before opening the close-confirm, so the
  // dialog can warn the user it'll be kept (not committed). Best-effort — the
  // dialog opens regardless if the probe fails.
  const onCloseClick = async () => {
    setDirtyCount(0);
    try {
      const d = await invoke<{ dirty_count: number }>("check_session_dirty", {
        sessionId,
      });
      setDirtyCount(d.dirty_count);
    } catch {
      // ignore — show the dialog without the warning
    }
    setShowCloseConfirm(true);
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
  const sessionKnown = session !== undefined;
  useEffect(() => {
    if (!sessionId || !sessionKnown || closedAt) return;
    setRespawnError(null);
    respawn.mutate(
      { sessionId },
      { onError: (err) => setRespawnError(err) },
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
  // The Stage toggle (2026-08-15): the backend holds the staged response;
  // this query is the toggle's source of truth (reload-safe). Delivery fires
  // `session:stage_delivered` — bump the tick (clears the composer draft),
  // drop the consumed tray picks, and refetch everything the delivery moved.
  const { data: stagedResp = null, refetch: refetchStaged } = useTauriQuery<{
    text: string;
    picks: { choice_id: string; picked: string }[];
  } | null>("get_staged_response", { sessionId });
  const [deliveredTick, setDeliveredTick] = useState(0);
  useTauriEvent<{ session_id: string }>(
    "session:stage_delivered",
    (payload) => {
      if (payload.session_id !== sessionId) return;
      setDeliveredTick((t) => t + 1);
      // **Clear the PERSISTED draft too, not just the live box.**
      //
      // `deliveredTick` is a transient edge, and only a MOUNTED ChatInput can
      // observe it. ChatInput is unmounted whenever an approval gate holds the
      // input slot (`pendingApprovals.length > 0` below), so a staged message
      // delivered during a gate bumps the tick with nobody watching: on
      // remount `prevTickRef` seeds to the current tick, sees no change, and
      // the box re-seeds itself from this key — the delivered message, back in
      // the box, needing a manual clear.
      //
      // Removing the key here makes the clear survive that, because it is
      // durable state rather than an event nobody heard. The tick still does
      // the in-memory clear for the common mounted case; this is the half that
      // cannot be missed.
      localStorage.removeItem(draftKeyFor(sessionId));
      clearStaged(sessionId);
      // Drop the delivered content NOW rather than waiting for the refetch.
      // The refetch is async, so until it lands `stagedResp` still describes a
      // message the backend has already sent — and a stale non-null staged
      // response beside a freshly cleared box is what refilled the composer.
      // ChatInput guards this too; closing the window here means the guard is
      // a backstop rather than the only thing standing between the user and
      // clearing the box by hand.
      queryClient.setQueryData(["get_staged_response", { sessionId }], null);
      void refetchStaged();
      void queryClient.invalidateQueries({
        queryKey: ["list_session_tray", { sessionId }],
      });
    },
    [sessionId, clearStaged, refetchStaged, queryClient],
  );
  // Picks staged AFTER the message was staged must ride too: re-stage with
  // the same text whenever the pick set changes while staged, so the backend
  // snapshot always equals what the tray shows as staged.
  //
  // **A DELIVERY also changes the pick set, and must not re-stage.** Delivery
  // calls `clearStaged`, which empties `stagedMap` and moves the key — so
  // this effect ran, saw the pick set shrink to zero beside a `stagedResp` the
  // refetch had not yet nulled, and re-staged the message that had just been
  // sent. That is why the composer would not stay clear: the box was not
  // refilling itself, the message was genuinely being put back. Guarded on the
  // tick rather than on `stagedResp` alone, so it does not depend on the
  // delivery handler's cache write winning a race with this render.
  //
  // **Keyed on the picks' VALUES, not their count** (round 12). The key used
  // to be `Object.keys(stagedMap).length`, so changing an already-staged
  // answer (option A, then B on the same row) never re-ran this — the backend
  // kept A and delivered A. `stagedKey` moves on add, remove AND change;
  // `picksDiffer` is the comparison (`lib/staging.ts`, tested).
  const stagedPicksKey = stagedKey(stagedMap);
  const deliveredAtRef = useRef(deliveredTick);
  useEffect(() => {
    const justDelivered = deliveredAtRef.current !== deliveredTick;
    deliveredAtRef.current = deliveredTick;
    if (justDelivered) return;
    if (!stagedResp) return;
    const current = trayRows
      .filter(
        (r) =>
          r.status === "pending" && isTrayItem(r) && stagedMap[r.choice_id],
      )
      .map((r) => ({ choice_id: r.choice_id, picked: stagedMap[r.choice_id]! }));
    if (picksDiffer(current, stagedResp.picks)) {
      void invoke("stage_user_response", {
        sessionId,
        text: stagedResp.text,
        picks: current,
      }).then(() => refetchStaged());
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [stagedPicksKey, deliveredTick]);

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
        <Link to="/" className="text-tertiary underline">
          Back to dashboard
        </Link>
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
          <Link
            to="/"
            className="inline-flex shrink-0 items-center gap-1 font-code-sm text-code-sm text-on-surface-variant hover:text-on-surface"
          >
            <ArrowLeftIcon className="size-3.5" />
            Dashboard
          </Link>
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
                    setRenameError(null);
                    setEditingTitle(session.title);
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
                onChange={(e) => setEditingTitle(e.target.value)}
                onBlur={commitRename}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    e.preventDefault();
                    commitRename();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    setEditingTitle(null);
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
              disabled={closing}
              onClick={onCloseClick}
            >
              {closing ? "Closing…" : "Close session…"}
            </Button>
          </div>
        </div>
        {phaseError && (
          <p role="alert" className="mt-1 break-words font-code-sm text-code-sm text-error" title={phaseError}>
            Phase not advanced: {phaseError}
          </p>
        )}
        <div className="mt-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 font-code-sm text-code-sm text-on-surface-variant">
          <code className="shrink-0 font-code-sm text-code-sm text-muted" title={sessionId}>
            {shortSessionId(sessionId)}
          </code>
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
                <HealthDot health={participantRuntime(health, participants, p)} name={label} />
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
        open={showCloseConfirm}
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
          </>
        }
        confirmLabel="Force-close"
        cancelLabel="Keep open"
        confirmVariant="danger"
        onConfirm={onCloseSession}
        onCancel={() => setShowCloseConfirm(false)}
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
          onDismiss={() => setRenameError(null)}
        />
      )}

      <nav
        role="tablist"
        aria-label="Session tabs"
        className="flex shrink-0 items-center gap-1 border-b border-outline-variant px-4"
      >
        <SubTabButton
          active={tab === "workspace"}
          controls="session-tab-workspace"
          onClick={() => setTab("workspace")}
        >
          Workspace
        </SubTabButton>
        <SubTabButton
          active={tab === "context"}
          controls="session-tab-context"
          onClick={() => {
            setTab("context");
            setContextMounted(true);
          }}
        >
          Context
        </SubTabButton>
        <SubTabButton
          active={tab === "terminal"}
          controls="session-tab-terminal"
          onClick={() => {
            setTab("terminal");
            setTerminalMounted(true);
          }}
        >
          Terminal
        </SubTabButton>
      </nav>

      <div
        ref={splitContainerRef}
        id="session-tab-workspace"
        role="tabpanel"
        aria-label="Workspace"
        className={cn(
          "flex min-h-0 flex-1",
          tab !== "workspace" && "hidden",
        )}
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
              draftKey={draftKeyFor(sessionId)}
              sessionId={sessionId}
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
              docMentionables={docMentionables}
              promptcodes={promptcodes}
              savePastedImage={async (bytes, ext) => {
                // Vec<u8> crosses the IPC as a plain number array.
                return await invoke<string>("save_pasted_file", {
                  sessionId,
                  bytes: Array.from(bytes),
                  ext,
                });
              }}
              stagedAnswers={stagedCount}
              staged={!!stagedResp}
              stagedText={stagedResp?.text ?? null}
              deliveredTick={deliveredTick}
              onStage={async (text) => {
                // Snapshot the currently staged tray picks with the message —
                // the same set a Send would carry (rc3 D34); the effect above
                // re-stages if the set changes while staged.
                const picks = trayRows
                  .filter(
                    (r) =>
                      r.status === "pending" &&
                      isTrayItem(r) &&
                      stagedMap[r.choice_id],
                  )
                  .map((r) => ({
                    choice_id: r.choice_id,
                    picked: stagedMap[r.choice_id]!,
                  }));
                await invoke("stage_user_response", {
                  sessionId,
                  text,
                  picks,
                });
                await refetchStaged();
              }}
              onUnstage={async () => {
                await invoke("unstage_user_response", { sessionId });
                await refetchStaged();
              }}
              onSend={async (text) => {
                // rc3 D34: staged answers travel WITH the message as one user
                // response — answers recorded first, message last, one release.
                const picks = trayRows
                  .filter(
                    (r) =>
                      r.status === "pending" &&
                      isTrayItem(r) &&
                      stagedMap[r.choice_id],
                  )
                  .map((r) => ({
                    choice_id: r.choice_id,
                    picked: stagedMap[r.choice_id]!,
                  }));
                if (picks.length > 0) {
                  await invoke("send_user_response", { sessionId, text, picks });
                  clearStaged(sessionId);
                  await queryClient.invalidateQueries({
                    queryKey: ["list_session_tray", { sessionId }],
                  });
                } else {
                  await invoke("broadcast_message", { sessionId, text });
                }
              }}
              onCancel={async () => {
                await invoke("cancel_session_turn", { sessionId });
              }}
              onResume={async () => {
                await invoke("resume_session", { sessionId });
              }}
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
            openDocSlug={openDocSlug}
          />
        </div>
      </div>

      <div
        id="session-tab-context"
        role="tabpanel"
        aria-label="Context"
        className={cn("min-h-0 flex-1", tab !== "context" && "hidden")}
      >
        {contextMounted && <SessionContextTab sessionId={sessionId} />}
      </div>

      <div
        id="session-tab-terminal"
        role="tabpanel"
        aria-label="Terminal"
        className={cn("min-h-0 flex-1", tab !== "terminal" && "hidden")}
      >
        {terminalMounted && (
          <SessionTerminalTab
            sessionId={sessionId}
            active={tab === "terminal"}
          />
        )}
      </div>

      <SessionPolicyPanel
        sessionId={sessionId}
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
      />
    </div>
  );
}
