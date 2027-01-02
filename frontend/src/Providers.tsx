import {
  QueryClient,
  QueryClientProvider,
  useQueryClient,
} from "@tanstack/react-query";
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { invoke } from "@tauri-apps/api/core";
import { clearDocumentRefreshes, refreshDocuments } from "./hooks/useSessionDocuments";
import { useTauriEvent } from "./hooks/useTauriEvent";
import { draftKeyFor, draftFilesKeyFor } from "./components/ChatInput";
import { useHealthStore, type AgentHealth } from "./stores/health";
import { useContextStore } from "./stores/context";
import { useChatStore } from "./stores/chat";
import { useActivityStore, type PauseDetail, type SessionActivity } from "./stores/activity";
import { inTurn } from "./lib/staging";
import type { StagedResponseView } from "./lib/bindings";
import { pruneCardDrafts, settleCardDraft } from "./stores/relayDrafts";
import { offerStageRetry, useTrayStaging } from "./stores/trayStaging";
import {
  busyBySlot,
  startsBySlot,
  seedRuntimeStores,
  type SessionRuntime,
} from "./stores/runtime";
import { useOsNotifications } from "./hooks/useOsNotifications";

export function Providers({ children }: { children: ReactNode }) {
  useOsNotifications();
  const [queryClient] = useState(
    () =>
      new QueryClient({
        defaultOptions: {
          queries: {
            staleTime: 5_000,
            refetchOnWindowFocus: false,
            retry: 1,
          },
        },
      }),
  );

  return (
    <QueryClientProvider client={queryClient}>
      <GlobalEventSync />
      {children}
    </QueryClientProvider>
  );
}

/** One listener for both shells, including sessions whose page is closed.
 * Decide from the backend after earlier slot changes, never a cached id. */
export function StageDeliverySync({ onResync }: { onResync?: () => void } = {}) {
  const client = useQueryClient();
  // Keep each delivery's original guards, even across a longer outage.
  const checks = useRef(new Set<{ run: () => void; release: () => void; waiting: boolean }>());
  useEffect(() => {
    const active = checks.current;
    return () => {
      for (const check of active) {
        offerStageRetry(check.run);
        check.release();
      }
      active.clear();
    };
  }, []);
  const refresh = (sessionId: string, delivered?: readonly string[]) => {
    const draft = () => localStorage.getItem(draftKeyFor(sessionId));
    const files = () => localStorage.getItem(draftFilesKeyFor(sessionId));
    const returned = () => useTrayStaging.getState().returned[sessionId];
    const words = draft(), attachments = files(), before = returned();
    const key = ["get_staged_response", { sessionId }];
    // The cache can still be empty when the ring took the stage immediately.
    // Check the press's result in turn, even if its reply came after this event.
    const known = client.getQueryData<StagedResponseView | null>(key);
    const empty = known === null;
    // Cached answers alone protect a draft unless this box staged words since.
    const answersOnly = !!known && !known.text.trim();
    const active = checks.current;
    const check = {
      release: useTrayStaging.getState().beginCheck(sessionId),
      waiting: false,
      run: () => {
        offerStageRetry(check.run);
        check.waiting = false;
        void inTurn(sessionId, reconcile).finally(() => {
          if (!check.waiting && active.delete(check)) check.release();
        });
      },
    };
    const reconcile = async () => {
      let slot: StagedResponseView | null;
      for (let attempt = 1; ; attempt++) {
        if (!active.has(check)) return;
        try {
          slot = await invoke<StagedResponseView | null>("get_staged_response", { sessionId });
          break;
        } catch {
          // A bare refetch could publish an empty slot while leaving the
          // delivered words editable. Retry this whole check, in order.
          if (!active.has(check)) return;
          if (attempt === 3) {
            check.waiting = true;
            offerStageRetry(check.run, sessionId);
            return;
          }
          await new Promise((done) => setTimeout(done, 100 * attempt));
        }
      }
      if (!active.has(check)) return;
      await client.cancelQueries({ queryKey: key });
      client.setQueryData(key, slot);
      if (!delivered) return;
      const { stagedBox, markBox } = useTrayStaging.getState();
      const ours = stagedBox[sessionId];
      if (!slot && ours) markBox(sessionId, false);
      // ChatInput itself drops the draft key once the press succeeds.
      const current = draft();
      const clearBox = !slot && (!answersOnly || !!ours) && (!empty || !!ours) && before === returned() && attachments === files()
        && (words === current || (!!ours && current === null));
      if (clearBox) {
        localStorage.removeItem(draftKeyFor(sessionId));
        localStorage.removeItem(draftFilesKeyFor(sessionId));
      }
      // An answered card is settled even when the draft belongs to a later press.
      useTrayStaging.getState().clear(sessionId, { choiceIds: delivered, clearBox });
      void client.invalidateQueries({ queryKey: ["list_session_tray", { sessionId }] });
    };
    active.add(check);
    check.run();
  };
  useTauriEvent("session:resync", () => {
    for (const check of checks.current) {
      if (check.waiting) check.run();
    }
    onResync?.();
  }, [onResync]);
  useTauriEvent<{ session_id: string; choice_ids: string[] }>("session:stage_delivered", (p) => refresh(p.session_id, p.choice_ids ?? []), [client]);
  useTauriEvent<{ session_id: string }>("session:stage_merged", (p) => refresh(p.session_id), [client]);
  return null;
}

// Per-event invalidation targets. Query keys are `[command, args]`
// (useInvoke.ts), and `invalidateQueries({ queryKey: [command] })` prefix-
// matches every args variant — so naming the command alone covers all sessions.
// A bare `invalidateQueries()` (no key) refetches EVERY mounted query, which on
// a single choice-resolve during a live multi-participant session meant 10-20+ Tauri round-trips.
// Scope each event to only what it can actually change.
const TRAY_KEYS = [
  "list_pending_tray",
  "list_session_tray",
  // rc3 D35: the halt slot rides the same awaiting/halt-cleared events —
  // per session, and for the dashboard and bell, every open session's.
  "get_session_halt",
  "list_session_halts",
  // Relay: an Approve before its window schedules a run, a Cancel ends it.
  "list_scheduled_gates",
] as const;
// A phase advance changes only the chip, not doc data (docs refresh via DOC_KEYS
// on a `doc_changed` event) — so `session_doc_list` belongs only in DOC_KEYS.
const PHASE_KEYS = ["get_session_phase"] as const;
// Relay's Day: the FOR YOU documents across the open sessions
// (`list_action_items`) change when a document is written, and with a session
// that closes or reopens (CLOSE_KEYS, SESSION_LIST_KEYS).
// A project's whole list (`list_project_documents`) is the same and says of
// each whether its session is closed.
const DOC_KEYS = ["session_doc_list", "list_action_items", "list_settled_documents", "list_project_documents"] as const;
const CLOSE_KEYS = [
  "list_sessions",
  "list_closed_sessions",
  "list_pending_tray",
  "list_session_halts",
  // Relay: a closed Driver session leaves the radio (and so `RESYNC_KEYS`).
  "list_controller_sessions",
  "list_session_drivers",
  "list_task_drivers",
  "list_action_items",
  "list_settled_documents",
  "list_project_documents",
  // A project names its current Driver session: a closed one is no more.
  "list_projects",
  // Relay: a close cancels the session's scheduled runs.
  "list_scheduled_gates",
] as const;
// Filesystem-watcher CL freshness. `cl:changed` fires AFTER the watcher re-syncs
// the SQLite index for the changed scope, so refetching here reads fresh rows.
// Invalidation is prefix-based (queryKey is `[command]`), so this refreshes every
// project's CL nav regardless of the event's `project` payload — fine, CL writes
// are infrequent. `cl_read_file` IS included: EditorPane re-seeds its draft from
// the refetched content only when the editor is clean (see ContextLibraryEditor.tsx),
// so an open file live-refreshes on an external change without clobbering unsaved edits.
const CL_KEYS = [
  "cl_index_search",
  "list_projects",
  "cl_folder_search",
  "cl_read_file",
  // A session's project follows from the registry and its folders, and the
  // documents listed under a project follow from that.
  "get_session_project_info",
  "list_project_documents",
  // The policy editor's `prod_read` marker: a Raw YAML save, or an approved
  // `prod_read_configure` write, changes the file it reads.
  "get_project_prod_read_readiness",
] as const;
// Project registry (register/unregister) and session creation (the dialog and
// plugin-created sessions alike, `session:created`) are DB-only changes nothing
// else refetches, so explicit `app.emit` events drive them. Which project a
// session belongs to is read through the registry, and what a project lists by it.
const PROJECT_KEYS = ["list_projects", "get_session_project_info", "list_project_documents"] as const;
// Relay's Driver reads ride session creation: a new session may hold control,
// and one a Driver made is directed by it from the start. A project's Driver is
// such a session too, named in `list_projects`.
const SESSION_LIST_KEYS = [
  "list_sessions", "list_controller_sessions", "list_session_drivers", "list_action_items", "list_settled_documents",
  "list_project_documents", "list_projects",
] as const;
// Saved-model registry (upsert/delete) — DB-only, watcher-invisible; the Dashboard
// picker is a cross-view consumer so it needs an explicit event.
// `list_account_marks` rides the same event: a mark is set by the pump (no
// event of its own — the next model-changed or mount refreshes it) and
// cleared by `clear_account_mark`, which emits `model:changed`.
const MODEL_KEYS = ["list_models", "list_account_marks"] as const;
// EYES-sign-off findings — the session-header banner refetches when the bridge
// fires `session:findings_changed` (eyes_flag / disposition_finding / approve_finding).
const FINDINGS_KEYS = ["list_session_findings"] as const;
// The roster read (round 10). Its rows change at SPAWN (`spawn_knobs_recorded`,
// the effort/ultracode the reconciliation decided) — after a SessionView has
// often already mounted and read them, so the SpawnBadge stayed blank for the
// session. The spawn's first observable event is the agent's health flip, so
// the roster refetches on `session:agent_health` and on the resync sweep.
const ROSTER_KEYS = ["list_session_participants", "get_session_participant_controls"] as const;
const CONFIGURATION_KEYS = [
  ...MODEL_KEYS, ...ROSTER_KEYS, "list_roles", "get_app_setting",
  "get_general_policy", "get_project_policy", "get_session_policy",
  "get_tool_gate_keywords", "get_session_tool_gate",
] as const;
// The project planner (native tasks). `native:changed` is said after the last
// thing each of the planner's commands writes, when a session is seen to do
// something else, when the library's last push has ended, and when where the
// planner stands changes: it is the planner's one reason to read again, so
// its screens ask for nothing again by themselves. The event names a project
// when one is known; every planner read is refetched either way (only the
// mounted ones are asked for, and a task's page is keyed by task, not project).
const NATIVE_KEYS = ["native_health", "native_projects", "native_tasks", "native_task_detail", "list_task_drivers"] as const;
// Plugin registry: install / enable / disable / uninstall / crash all change
// `list_installed_plugins`, which the tab row (Shell) and the manager panel
// share as one cache entry. Round 8: the two components each carried their own
// copies of these listeners; the map is the one place (the `plugin:*` events
// are typed in `src/tauri_events/types.rs`).
const PLUGIN_KEYS = ["list_installed_plugins"] as const;
// Everything a lagged burst could have left stale. `session:resync` fires when
// the backend's broadcast receiver skipped events, and the emitter's watermark
// only recovers a skipped `MessagePersisted` when a LATER row in that session
// arrives — the tail of the burst (the last message before a session goes idle)
// never does. So the chat query is refetched too (round 8): ChatPane re-seeds
// its store from the refetched history. The stage toggle and the session row
// ride the same list for the same reason.
export const RESYNC_KEYS = [
  ...TRAY_KEYS,
  ...PHASE_KEYS,
  ...DOC_KEYS,
  ...CLOSE_KEYS,
  ...CL_KEYS,
  ...PROJECT_KEYS,
  ...MODEL_KEYS,
  ...FINDINGS_KEYS,
  ...PLUGIN_KEYS,
  ...ROSTER_KEYS,
  "get_session_messages",
  // Relay's Driver chat: the record of the user's own words, read beside the
  // channel — a lost batch must not leave the user's last line out of it.
  "get_session_user_words",
  // And the Driver's own lines: a turn's last one may be in the lost batch.
  "get_driver_lines",
  // A session's, where its row is open at a station.
  "read_session_last_words",
  // Relay's radio Watches pane: no event says a watch changed; a resync
  // re-reads it with the rest.
  "list_session_watches",
  "get_staged_response",
  "get_session",
  // #199: a lost `session:pause_stored` would leave the Paused bar unattributed.
  "get_session_pause",
  // Relay slice 1: the `ui_shell` read. A lost `configuration:changed` (a
  // controller's rollback to `classic`) must not leave the window in Relay.
  "get_app_setting",
] as const;

/**
 * Event-driven cache invalidation: each backend `session:*` event invalidates
 * only the query families it can affect (see the key maps above). Renders
 * nothing. `agent:messages:batch` is intentionally excluded from this global
 * map — the chat consumes it directly (SessionView), and the Dashboard consumes
 * it locally for a throttled Quickview refetch (Dashboard.tsx). It changes no
 * OTHER view, so it stays out of the key maps above.
 */
function GlobalEventSync() {
  const queryClient = useQueryClient();
  const invalidate = useCallback(
    (keys: readonly string[]) => {
      for (const key of keys) {
        void queryClient.invalidateQueries({ queryKey: [key] });
      }
    },
    [queryClient],
  );
  const onTray = useCallback(() => invalidate(TRAY_KEYS), [invalidate]);
  // A finding about a card stops nothing more once the card is withdrawn.
  const onCardSettled = useCallback((p: { choice_id: string }) => {
    if (p.choice_id) settleCardDraft(p.choice_id);
    invalidate([...TRAY_KEYS, ...FINDINGS_KEYS]);
  }, [invalidate]);
  const onPhase = useCallback(() => invalidate(PHASE_KEYS), [invalidate]);
  useEffect(() => () => clearDocumentRefreshes(queryClient), [queryClient]);
  const onDoc = useCallback((p: { session_id: string }) => {
    if (p.session_id) void refreshDocuments(queryClient, p.session_id);
  }, [queryClient]);
  // #199: the session's Pause is now in its record; the bar may have read
  // "no row" when it heard the session pause (hooks/useStoredPause.ts).
  const onPauseStored = useCallback(
    (p: { session_id: string }) =>
      void queryClient.invalidateQueries({
        queryKey: ["get_session_pause", { sessionId: p.session_id }],
      }),
    [queryClient],
  );
  const onCl = useCallback(() => invalidate(CL_KEYS), [invalidate]);
  const onProject = useCallback(() => invalidate(PROJECT_KEYS), [invalidate]);
  // `session:created` also fires for a REOPENED row (`AppState::reopen_session`),
  // whose SessionView is usually already mounted — so the row itself refetches
  // too, not only the list (round 11).
  const onSessionCreated = useCallback(
    () => invalidate([...SESSION_LIST_KEYS, "get_session"]),
    [invalidate],
  );
  const onSessionListChanged = useCallback(
    () => invalidate([...SESSION_LIST_KEYS, "get_session", "get_session_project_info"]),
    [invalidate],
  );
  const onModel = useCallback(() => invalidate(MODEL_KEYS), [invalidate]);
  const onPlugin = useCallback(() => invalidate(PLUGIN_KEYS), [invalidate]);
  const onNative = useCallback(() => invalidate(NATIVE_KEYS), [invalidate]);
  const onFindings = useCallback(() => invalidate(FINDINGS_KEYS), [invalidate]);
  const setHealth = useHealthStore((s) => s.setHealth);
  const setAttention = useHealthStore((s) => s.setAttention);
  const clearHealth = useHealthStore((s) => s.clearSession);
  const setActivity = useActivityStore((s) => s.setActivity);
  const clearActivity = useActivityStore((s) => s.clearSession);
  const setContext = useContextStore((s) => s.setContext);
  const clearContext = useContextStore((s) => s.clearSession);
  const clearChat = useChatStore((s) => s.clear);
  const onClose = useCallback(
    (p: { session_id: string }) => {
      invalidate(CLOSE_KEYS);
      void pruneCardDrafts();
      clearHealth(p.session_id);
      clearActivity(p.session_id);
      clearContext(p.session_id);
      // The chat store and the composer draft too — for ANY session (round
      // 8). Only the mounted SessionView cleared them, so a session closed
      // while the user was elsewhere (an agent's `close_session`, another
      // view) kept its whole message array resident for the app's lifetime
      // and left an orphan `bothq:draft:<sid>` key forever.
      clearChat(p.session_id);
      localStorage.removeItem(draftKeyFor(p.session_id));
      localStorage.removeItem(draftFilesKeyFor(p.session_id));
    },
    [invalidate, clearHealth, clearActivity, clearContext, clearChat],
  );
  const onParticipantChanged = useCallback(
    (p: { session_id: string; agent: string; context_reset?: boolean }) => {
      if (p.context_reset !== false) useContextStore.getState().clearAgent(p.session_id, p.agent);
      for (const command of ["list_session_participants", "get_session_participant_controls", "get_session"]) {
        void queryClient.invalidateQueries({ queryKey: [command, { sessionId: p.session_id }] });
      }
      void queryClient.invalidateQueries({ queryKey: ["get_session_runtime"] });
      // Relay: a roster change can add or remove the participant that makes a
      // session a Driver (its invite-time grant of application control).
      void queryClient.invalidateQueries({ queryKey: ["list_controller_sessions"] });
      void queryClient.invalidateQueries({ queryKey: ["list_session_drivers"] });
      void queryClient.invalidateQueries({ queryKey: ["list_task_drivers"] });
    }, [queryClient],
  );
  const onAgentContext = useCallback(
    (p: {
      session_id: string;
      agent: string;
      used_tokens: number;
      context_window: number;
      compacts_at?: number | null;
    }) => {
      setContext(p.session_id, p.agent, {
        usedTokens: p.used_tokens,
        contextWindow: p.context_window,
        compactsAt: p.compacts_at,
        receivedAt: new Date().toISOString(),
      });
    },
    [setContext],
  );
  const onHealth = useCallback(
    (p: { session_id: string; agent: string; health: string }) => {
      setHealth(p.session_id, p.agent, p.health as AgentHealth, Date.now());
      // A health flip is the spawn's first observable edge: re-read the roster
      // so spawn-time columns written after the mount read reach the view.
      // THIS session's roster only (round 11): the event carries the session,
      // and the prefix key refetched every open session's roster on one
      // agent's retrying→running flip.
      for (const key of ROSTER_KEYS) {
        void queryClient.invalidateQueries({
          queryKey: [key, { sessionId: p.session_id }],
        });
      }
    },
    [setHealth, queryClient],
  );
  const onAttention = useCallback(
    (p: { session_id: string; state: string | null }) => {
      setAttention(p.session_id, p.state ?? null);
    },
    [setAttention],
  );
  const onActivity = useCallback(
    (p: {
      session_id: string;
      state: string;
      slot0_busy: boolean;
      slot1_busy: boolean;
      busy_slots: number[];
      busy_turns?: { slot: number; started_at: string }[];
      pause_detail?: string | null;
    }) => {
      // `slot0_busy` / `slot1_busy` name TURN SLOTS 0 and 1, not agents —
      // `src/core/activity.rs` fills them from `slugs.get(0)` / `.get(1)`.
      // They were the retired `brian_busy` / `rain_busy` until the D10 hard retirement, and
      // the names now say what they always meant. Keying them by literal slugs
      // is what made the
      // turn-status line print "brian is working": no rc3 roster has that
      // slug, so the lookup missed and the raw key rendered (rc3 D10).
      //
      // Shared with the `get_session_runtime` backfill so the live event and
      // the mount snapshot cannot key the same session two ways.
      setActivity(
        p.session_id,
        p.state as SessionActivity,
        busyBySlot(p),
        (p.pause_detail ?? null) as PauseDetail | null,
        startsBySlot(p),
      );
    },
    [setActivity],
  );
  // Recovery: the backend emits `session:resync` when its broadcast receiver
  // lagged and dropped events — refetch every event-backed query so the UI
  // can't be left stale. This is what lets us drop the fixed-interval safety
  // polls (PendingTray/phase/pending-choices) that previously filled this gap.
  const onResync = useCallback(() => {
    // The lost broadcast may have replaced a runtime. There is no live-meter
    // readback endpoint: forget uncertain readings until the new pump reports.
    useContextStore.setState({ bySession: {} });
    void refreshDocuments(queryClient);
    invalidate(RESYNC_KEYS.filter((key) => key !== "get_staged_response" && !DOC_KEYS.some((doc) => key === doc)));
    void queryClient.invalidateQueries({
      queryKey: ["get_staged_response"],
      predicate: (q) => {
        const id = (q.queryKey[1] as { sessionId?: string } | undefined)?.sessionId;
        return !id || !useTrayStaging.getState().checking.has(id);
      },
    });
    void pruneCardDrafts();
  }, [invalidate, queryClient]);
  const onConfiguration = useCallback(() => {
    invalidate(CONFIGURATION_KEYS);
  }, [invalidate]);

  useTauriEvent("session:pending_choice", onTray, [onTray]);
  useTauriEvent("session:choice_resolved", onCardSettled, [onCardSettled]);
  useTauriEvent("session:card_noted", onTray, [onTray]);
  useTauriEvent("session:awaiting_user", onTray, [onTray]);
  useTauriEvent("session:halt_cleared", onTray, [onTray]);
  useTauriEvent("session:phase_changed", onPhase, [onPhase]);
  useTauriEvent("session:doc_changed", onDoc, [onDoc]);
  useTauriEvent("session:pause_stored", onPauseStored, [onPauseStored]);
  useTauriEvent("session:findings_changed", onFindings, [onFindings]);
  useTauriEvent("cl:changed", onCl, [onCl]);
  useTauriEvent("project:changed", onProject, [onProject]);
  useTauriEvent("session:created", onSessionCreated, [onSessionCreated]);
  useTauriEvent("session:list_changed", onSessionListChanged, [onSessionListChanged]);
  useTauriEvent("model:changed", onModel, [onModel]);
  useTauriEvent("configuration:changed", onConfiguration, [onConfiguration]);
  useTauriEvent("session:closed", onClose, [onClose]);
  useTauriEvent("session:agent_health", onHealth, [onHealth]);
  useTauriEvent("session:agent_context", onAgentContext, [onAgentContext]);
  useTauriEvent("session:participant_changed", onParticipantChanged, [onParticipantChanged]);
  useTauriEvent("session:attention", onAttention, [onAttention]);
  useTauriEvent("session:activity", onActivity, [onActivity]);
  useTauriEvent("plugin:state-changed", onPlugin, [onPlugin]);
  useTauriEvent("plugin:uninstalled", onPlugin, [onPlugin]);
  useTauriEvent("plugin:crashed", onPlugin, [onPlugin]);
  useTauriEvent("native:changed", onNative, [onNative]);

  // Bug C: backfill the event-driven stores once on mount. The activity/health
  // events fire on transitions and can be missed during the respawn window
  // before these listeners are live, so fetch the current snapshot and seed the
  // stores — otherwise the footer / tiles / input-indicator stay grey until the
  // next transition. The ref guard survives React StrictMode's double-mount.
  const didBackfill = useRef(false);
  useEffect(() => {
    if (didBackfill.current) return;
    didBackfill.current = true;
    invoke<SessionRuntime[]>("get_session_runtime")
      .then((rows) =>
        seedRuntimeStores(
          rows,
          setActivity,
          setHealth,
          setAttention,
        ),
      )
      .catch(() => {
        // Best-effort: a failed backfill just leaves the stores to the live
        // events (the pre-fix behavior). Never block render.
      });
  }, [setActivity, setHealth, setAttention]);

  return <StageDeliverySync onResync={onResync} />;
}
