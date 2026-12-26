import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  accountLabelOf,
  billsASubscription,
  formatLimitMark,
  markIsLive,
  marksFor,
  normalizeConfigDir,
} from "../lib/accounts";
import { useSearchParams } from "react-router-dom";
import { useTauriQuery, useTauriMutation, errorMessage } from "../hooks/useInvoke";
import { SessionTile } from "../components/SessionTile";
import { needsYouBySession, type NeedsYou } from "../lib/attention";
import { hostedTile } from "../lib/standing";
import { useRelayDrivers } from "../hooks/useHostedInRelay";
import { useNow } from "../hooks/useNow";
import { useSessionHalts } from "../hooks/useSessionHalts";
import { usePointerSwap } from "../hooks/usePointerSwap";
import { Button } from "../components/ui/Button";
import { Input } from "../components/ui/Input";
import type {
  AccountMark,
  ClaudeOverrides,
  ModelView,
  ProjectView,
  RoleView,
  SessionInfo,
  SessionTrayView,
} from "../lib/bindings";
import {
  EFFORT_LEVELS,
  ULTRACODE,
  pickToFields,
  roleDefaultEffort,
} from "../lib/effort";
import { cn } from "../lib/cn";
import { PARTICIPANT_COLORS } from "../components/authorColor";
import { CheckIcon, CloseIcon, RescanIcon, WarnIcon } from "../components/icons";
import { PresetOfferBanner } from "./PresetOfferCard";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { pickFolder } from "./contextLibraryShared";
import { Skeleton } from "../components/ui/Skeleton";
import { Dialog } from "../components/ui/Dialog";
import {
  rosterAdvisory,
  EDIT_FILES,
  takenColors,
  useParticipantLabels,
} from "../lib/participants";
import { fieldClass } from "../components/ui/field";
import { useActivityStore } from "../stores/activity";

/**
 * How many participants this dialog offers to add: **4** (CLAUDE.md: "dialog
 * default 1, cap 4").
 *
 * **Deliberately NOT the backend's ceiling.** `MAX_SESSION_PARTICIPANTS`
 * (`src/storage/participants.rs`, re-exported by `src/tauri_cmd/sessions.rs`),
 * where the limit is ENFORCED, is 8 — the storage/seeder cap that stops a
 * plugin or a wide roster from spawning without bound. This is the PRODUCT
 * cap: every participant is a claude-code subprocess with its own context
 * window and its own bill, so how many the dialog offers is a product call,
 * and it was raised from 2 (the two literally-named agents rc3 D10 retired) to
 * 4 on purpose. Do not "harmonise" the two numbers; a session seeded through
 * `seed_session_roster` already runs at whatever size its creator chose, up to
 * the backend's 8.
 */
export const MAX_PARTICIPANTS = 4;

/** One row of the dialog's participant list. */
type ParticipantRow = {
  /** Stable React key — rows are added, removed and reordered by index. */
  key: number;
  /** `null` until a role is chosen; Create stays disabled until it is not. */
  roleId: number | null;
  /** `""` = the role's default model (rc3 D8). */
  modelId: string;
  /** rc3 **D12**: effort is per participant. `null` = the Default choice —
   *  spawn resolves the role's configured default, else the medium floor.
   *  An ultracode pick stores `"xhigh"` here (see `lib/effort.ts`). */
  effort: string | null;
  /** rc3 **D12**: ultracode is per participant. `null` = Default; a concrete
   *  level pick stores an explicit `false` so it clears a role-default
   *  ultracode. */
  ultracode: boolean | null;
  /** rc3 **D20**: the palette entry by NAME, or `null` to take the rotation —
   *  which already guarantees no two participants share a hue. */
  color: string | null;
  /** rc3 **D20** (migration 0053): the name the user gave this participant.
   *  `""` means "take the ordinal", which is what the placeholder shows. Sent
   *  as `null` so the column stores an absence rather than an empty string. */
  label: string;
};

let nextParticipantKey = 1;
const emptyParticipant = (): ParticipantRow => ({
  key: nextParticipantKey++,
  roleId: null,
  modelId: "",
  effort: null,
  ultracode: null,
  color: null,
  label: "",
});

/** The model a participant row will spawn on: its own pick, else the role's
 *  default (rc3 D8). `undefined` when neither names a saved model. */
function effectiveModel(
  row: Pick<ParticipantRow, "roleId" | "modelId">,
  roles: RoleView[],
  models: ModelView[],
): ModelView | undefined {
  const id = row.modelId || roles.find((r) => r.id === row.roleId)?.default_model_id || "";
  return id ? models.find((m) => m.id === id) : undefined;
}

/** The New-session shortcut as this machine spells it: the handler accepts
 *  ⌘ and Ctrl alike (`Shell.tsx`), and the tip used to say ⌘N on every
 *  platform. */
export const NEW_SESSION_SHORTCUT = /Mac|iPhone|iPad/.test(
  typeof navigator === "undefined" ? "" : navigator.platform,
)
  ? "⌘N"
  : "Ctrl+N";

/** The account label the dialog shows beside a row's model (0090): the
 *  config dir's last path segment, `default` for the default dir, the
 *  provider for a gateway row, `—` when no model resolves yet. */
export function accountLabelFor(
  row: Pick<ParticipantRow, "roleId" | "modelId">,
  roles: RoleView[],
  models: ModelView[],
): string {
  const m = effectiveModel(row, roles, models);
  return m ? accountLabelOf(m) : "—";
}

/** The row's limit line (0091): the account its model bills carries a mark
 *  FOR THAT MODEL whose reset is still ahead → "limited until <local time>";
 *  else null (a Fable limit says nothing about the same account's Opus row).
 *  It names no other account. */
export function rowLimit(
  row: Pick<ParticipantRow, "roleId" | "modelId">,
  roles: RoleView[],
  models: ModelView[],
  marks: AccountMark[],
): string | null {
  const m = effectiveModel(row, roles, models);
  if (!m) return null;
  const live = marksFor(m, marks).filter((mark) => markIsLive(mark));
  return live.length === 0 ? null : formatLimitMark(live[0]).headline;
}

/** The distinct Claude accounts the saved subscription rows can bill, for
 *  the dialog's quick-select: `""` is the default dir, else a config dir. */
export function accountChoices(models: ModelView[]): { dir: string; label: string }[] {
  const seen = new Map<string, string>();
  for (const m of models) {
    // 0102: a Codex row bills a ChatGPT account in its own home — not a
    // Claude account, so not a choice here.
    if (!billsASubscription(m) || m.runtime === "codex") continue;
    const dir = normalizeConfigDir(m.claude_config_dir);
    if (!seen.has(dir)) {
      seen.set(dir, dir ? accountLabelOf(m) : "default (~/.claude)");
    }
  }
  return [...seen.entries()].map(([dir, label]) => ({ dir, label }));
}

/** Move every subscription-billed row onto `dir`: a row whose effective model
 *  has a saved twin (same provider + model id) on that account gets that
 *  twin as its pick; a row with no twin is returned in `missing` and left as
 *  it was. Gateway rows are not accounts and are left alone. */
export function remapRowsToAccount(
  rows: ParticipantRow[],
  dir: string,
  roles: RoleView[],
  models: ModelView[],
): { rows: ParticipantRow[]; missing: number[] } {
  const want = normalizeConfigDir(dir);
  const missing: number[] = [];
  const next = rows.map((row, index) => {
    const current = effectiveModel(row, roles, models);
    // A Codex row is left where the user put it, like a gateway row (0102).
    if (!current || !billsASubscription(current) || current.runtime === "codex") return row;
    if (normalizeConfigDir(current.claude_config_dir) === want) return row;
    const twin = models.find(
      (m) =>
        billsASubscription(m) &&
        m.provider === current.provider &&
        m.model_name === current.model_name &&
        normalizeConfigDir(m.claude_config_dir) === want,
    );
    if (!twin) {
      missing.push(index);
      return row;
    }
    return { ...row, modelId: twin.id };
  });
  return { rows: next, missing };
}

// Quickview liveness throttle: collapse bursts of agent:messages:batch into at
// most one dashboard refetch per this window (see onMessageBatch in Dashboard).
const QUICKVIEW_REFRESH_THROTTLE_MS = 2500;

/**
 * Thin wrapper that drives the per-session phase + roster queries, so
 * `SessionTile` stays pure presentational (test-friendly without a
 * QueryClient). Each loader is its own hook call — fine for the typical bot-hq
 * session count (< 20). React Query dedupes by `[command, { sessionId }]`.
 *
 * The roster is here for the Quickview byline: `last_author` is a participant
 * slug, and rc3 D10 forbids showing one. The tile needs the roster to turn it
 * into `ROLE · Model`.
 */
function SessionTileLoader({
  session,
  needs,
  quiet = null,
}: {
  session: SessionInfo;
  needs: NeedsYou | undefined;
  quiet?: string | null;
}) {
  const { data: phase = null } = useTauriQuery<string | null>(
    "get_session_phase",
    { sessionId: session.id },
  );
  const { labels, hues } = useParticipantLabels(session.id);
  return (
    <SessionTile
      session={session}
      needs={needs}
      quiet={quiet}
      phase={phase}
      authorLabels={labels}
      authorHues={hues}
    />
  );
}

/**
 * The sessions, and the New session dialog. `dialogOnly` (Relay's "+ Session",
 * over whatever page it was pressed on) draws that dialog alone, open from the
 * start and with `project` picked; the classic UI passes nothing.
 */
export function Dashboard({
  dialogOnly,
}: {
  dialogOnly?: { project: string | null; onClose: () => void; onCreated: (sessionId: string) => void };
}) {
  const {
    data: sessions = [],
    refetch,
    isLoading,
    error,
  } = useTauriQuery<SessionInfo[]>("list_sessions");

  // Quickview liveness: agent:messages:batch fires on every message batch.
  // Throttle a list_sessions refetch so the dashboard's per-tile Quickview
  // stays current while watched, without re-running the per-session preview
  // query on every batch. Local to the dashboard — the listener (and its cost)
  // unmounts with it; that's why Providers.tsx leaves this event out of the
  // global invalidation map.
  const lastQuickviewRefreshRef = useRef(0);
  const quickviewRefreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(
    null,
  );
  const onMessageBatch = useCallback(() => {
    const now = Date.now();
    const sinceLast = now - lastQuickviewRefreshRef.current;
    if (sinceLast >= QUICKVIEW_REFRESH_THROTTLE_MS) {
      lastQuickviewRefreshRef.current = now;
      refetch();
    } else if (quickviewRefreshTimerRef.current == null) {
      // Trailing edge: reflect the tail of a burst once the window elapses.
      quickviewRefreshTimerRef.current = setTimeout(() => {
        quickviewRefreshTimerRef.current = null;
        lastQuickviewRefreshRef.current = Date.now();
        refetch();
      }, QUICKVIEW_REFRESH_THROTTLE_MS - sinceLast);
    }
  }, [refetch]);
  useTauriEvent("agent:messages:batch", onMessageBatch, [onMessageBatch]);
  useEffect(
    () => () => {
      if (quickviewRefreshTimerRef.current) {
        clearTimeout(quickviewRefreshTimerRef.current);
      }
    },
    [],
  );

  // Durable pending-tray rows for all open sessions — the same source the
  // header bell uses: questions and approval gates, surviving a restart.
  const { data: pending = [] } = useTauriQuery<SessionTrayView[]>(
    "list_pending_tray",
    {},
  );
  // Every open session's halt (the user, 2026-09-25: a halted session showed
  // "your move" nowhere on the dashboard). The clock re-reads temporary halts
  // whose wake time passes without a wake — nothing announces that.
  const { data: haltRows } = useSessionHalts();
  const halts = useMemo(() => haltRows ?? [], [haltRows]);
  const now = useNow(30_000);

  // Project dropdown source for the New Session dialog. Refreshed live via the
  // `project:changed` event (project register/unregister) — no poll needed.
  const { data: projects = [] } = useTauriQuery<ProjectView[]>(
    "list_projects",
    {},
  );

  // Saved models for the per-agent pickers. Refreshed live via the
  // `model:changed` event (upsert/delete) — no poll needed.
  const { data: models = [] } = useTauriQuery<ModelView[]>(
    "list_models",
    {},
  );
  // 0091: usage-limit marks, shown on the row of a model that bills a marked
  // account — "limited until …" and nothing more. Deliberately NOT beside the
  // Account quick-select above the rows: switching accounts is not the answer
  // to a limit (spec §8), so the limit text offers no switch.
  const { data: accountMarks = [] } = useTauriQuery<AccountMark[]>(
    "list_account_marks",
    {},
  );
  // The roles a participant can be invited from. Archived ones are excluded by
  // the backend; everything else is invitable.
  //
  // **`on_mention` roles are offered as of rc3 D17.** They used to be filtered
  // out here because nothing could wake one; the user can now summon one by
  // name, so hiding them would hide the whole mode.
  const { data: roles = [] } = useTauriQuery<RoleView[]>("list_roles", {
    includeArchived: false,
  });
  const invitableRoles = roles;
  // Worktree isolation default (Settings → Policy → Session defaults; the
  // Agents tab that used to host it was retired by rc3 D8).
  // Anything but "0" means on.
  const { data: worktreeDefault } = useTauriQuery<string | null>(
    "get_app_setting",
    { key: "worktree_default" },
  );

  // In Relay the role's default has one name, in both lists and in the help.
  const defaultName = dialogOnly ? "Role default" : "Default";

  // Role defaults, so a row's "Default (…)" option shows what it resolves to.
  // Called exactly as the Roles tab does (no args) so the React Query cache is
  // shared — a cache-hit if Settings → Roles was opened.
  const { data: claudeOverrides } =
    useTauriQuery<ClaudeOverrides>("get_claude_overrides");
  /**
   * What a row spawns with if left on Default, given the ROLE it picked.
   *
   * `claude-overrides.json` keys its scopes by role slug — the same string
   * `resolve_participant_overrides` (`src/core/session.rs`) walks participant →
   * role to produce — so this reads the entry spawn will actually resolve.
   * `roleDefaultEffort` mirrors the spawn floor: a row with no role yet and a
   * role with no entry both show the medium floor, never `_all` or the
   * settings.json knob (no-inherit, 2026-08-25).
   */
  const defaultEffortFor = useMemo(() => {
    return (roleId: number | null) => {
      const slug =
        roleId === null ? null : roles.find((r) => r.id === roleId)?.slug ?? null;
      return roleDefaultEffort(
        slug ? claudeOverrides?.per_role?.[slug] : undefined,
      );
    };
  }, [claudeOverrides, roles]);

  // Drag-to-SWAP (ideas.md 2026-08-24, tray c38a216b): dropping tile A on
  // tile B exchanges exactly those two slots server-side; the refetch
  // re-renders the grid in the stored order. POINTER-driven, not HTML5 DnD —
  // the webview never fires an HTML5 drop (see `usePointerSwap`). `dragId`
  // is the tile being dragged; `dropTarget` only ever names a DIFFERENT tile,
  // so the ring highlight cannot appear on the tile being dragged.
  const swapOrder = useTauriMutation<boolean, { a: string; b: string }>(
    "swap_session_order",
  );
  const swapTiles = useCallback(
    (from: string, to: string) => {
      swapOrder.mutate({ a: from, b: to }, { onSettled: () => void refetch() });
    },
    [swapOrder, refetch],
  );
  const {
    dragId,
    dropTarget,
    onPointerDown: onTilePointerDown,
    onClickCapture: onTileClickCapture,
  } = usePointerSwap(swapTiles);

  const createSession = useTauriMutation<
    SessionInfo,
    {
      id: string;
      title: string;
      repoPath: string | null;
      project: string | null;
      // Null: derived from `options.participants` by the backend, which is the
      // single source now that the dialog picks participants rather than
      // toggling a second agent and choosing two models by name.
      multiParticipant: boolean | null;
      slot0ModelId: string | null;
      slot1ModelId: string | null;
      // Effort/ultracode/worktree/participant picks (bundled — at the tauri
      // 10-arg limit).
      options: {
        // Slot projections of `participants[0]` / `participants[1]`, kept
        // because they were the columns spawn read until migration 0060 (see
        // the note below). Not a second source
        // — nothing writes them but the projection in `handleCreate`, so they
        // cannot disagree with the roster they are derived from.
        slot0Effort: string | null;
        slot1Effort: string | null;
        slot0Ultracode: boolean | null;
        slot1Ultracode: boolean | null;
        useWorktree: boolean | null;
        participants: {
          roleId: number;
          modelId: string | null;
          // rc3 D12 — per-participant, per the shared contract.
          effort: string | null;
          ultracode: boolean | null;
          color: string | null;
          label: string | null;
        }[];
      };
    }
  >("create_session");

  // What each session waits on the user for, by kind — questions, approval
  // gates, a halt (the user's 2026-09-25 revision of rc3 D35 for these
  // notifier surfaces; see `needsYouBySession`).
  const needsBySession = useMemo(
    () => needsYouBySession(pending, halts, now),
    [pending, halts, now],
  );

  // Hosted inside Relay, a halt that is a Driver's move is not called the
  // user's, as on every other Relay page; null in the classic UI.
  const relayDrivers = useRelayDrivers();
  // What each session does, for the same tiles; the classic UI follows nothing.
  const activity = useActivityStore((s) => (relayDrivers ? s.bySession : null));

  const [creating, setCreating] = useState(dialogOnly !== undefined);
  // Inline create-session error so a rejected mutation doesn't leave the dialog
  // silently stuck on "Creating…" (the dialog stays open on failure to show it).
  const [createError, setCreateError] = useState<string | null>(null);
  // Every way out of the dialog — Escape, the scrim, the close button, Cancel.
  // Stable, so the Dialog's Escape listener is not re-bound on every render.
  const dialogClosed = dialogOnly?.onClose;
  const closeCreate = useCallback(() => {
    setCreating(false);
    dialogClosed?.();
  }, [dialogClosed]);

  // A dialog closed while its session was being created is gone when the answer
  // comes: the session exists, and the user stays where they are.
  const shown = useRef(false);
  useEffect(() => {
    shown.current = true;
    return () => {
      shown.current = false;
    };
  }, []);

  // ⌘/Ctrl-N lands here as `/?new=1` (see Shell) — open the dialog and eat
  // the param so refresh/back doesn't re-open it.
  const [searchParams, setSearchParams] = useSearchParams();
  useEffect(() => {
    if (searchParams.get("new") === "1") {
      setCreating(true);
      setSearchParams({}, { replace: true });
    }
  }, [searchParams, setSearchParams]);
  const [title, setTitle] = useState("");
  // Selected project name (matches ProjectView.name). Empty string = no
  // project (no working repo). When set, we look up the project's
  // working_repo_path and pass it as repoPath to create_session.
  // Only one the list has counts as selected: Relay asks for its project before
  // the list has been read, and for one that may not be registered.
  const [pickedProject, setSelectedProject] = useState("");
  const selectedProject = projects.some((p) => p.name === pickedProject) ? pickedProject : "";
  // Ad-hoc working repo picked directly (folder not registered as a project).
  // When set it overrides the dropdown: repoPath = this path, project = null
  // (the backend derives the project from the path basename and the session
  // inherits the general policy tier, since the repo isn't a registered project).
  const [adHocRepo, setAdHocRepo] = useState("");
  const [filter, setFilter] = useState("");
  // The session's participants, in turn order. Default 1 (design §1) — the
  // list IS the running order, so row 0 takes the first turn.
  const [participants, setParticipants] = useState<ParticipantRow[]>([
    emptyParticipant(),
  ]);
  // Worktree isolation for this session (seeded from the app default).
  const [useWorktree, setUseWorktree] = useState(true);
  // The user has set it in this dialog: no default moves it any more.
  const worktreeSet = useRef(false);

  // Case-insensitive substring filter on session title. In-memory so no
  // debounce needed — the list isn't a paginated query.
  const filteredSessions = useMemo(() => {
    const q = filter.trim().toLowerCase();
    if (!q) return sessions;
    return sessions.filter((s) => s.title.toLowerCase().includes(q));
  }, [sessions, filter]);

  // Reset the dialog's picks each time it opens (not on every query change, so
  // user edits aren't clobbered).
  useEffect(() => {
    if (!creating) return;
    setCreateError(null);
    setParticipants([emptyParticipant()]);
    worktreeSet.current = false;
    setUseWorktree(worktreeDefault !== "0");
    setSelectedProject(dialogOnly?.project ?? "");
    setAdHocRepo("");
    // Each row's effort/ultracode reset with it — `emptyParticipant()` opens
    // them on Default, so there is nothing else to clear here.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [creating]);

  // A dialog that opens with its page (`dialogOnly`, `?new=1`) is reset before
  // the worktree default has been read: take it when it lands.
  useEffect(() => {
    if (worktreeDefault !== undefined && !worktreeSet.current) setUseWorktree(worktreeDefault !== "0");
  }, [worktreeDefault]);

  // Every row has a role. Until then Create is disabled — a participant with no
  // role is a participant with no capabilities, and guessing one for the user
  // is how a session silently gets an agent they did not choose.
  const rosterReady =
    participants.length > 0 && participants.every((p) => p.roleId !== null);
  // Why Create is greyed out, said beside it — a disabled button with no
  // reason sends the user hunting through the form.
  const createBlockedBy = !title.trim()
    ? "Give the session a title to create it."
    : participants.length === 0
      ? "Add at least one participant."
      : !rosterReady
        ? "Pick a role for every participant."
        : null;

  // The quick-select's answer: rows it could not move (no saved twin of
  // their model on that account), by 1-based position. Cleared by any row
  // edit — the user is then choosing by hand.
  const [accountMissing, setAccountMissing] = useState<number[]>([]);
  const patchParticipant = (index: number, patch: Partial<ParticipantRow>) =>
    setParticipants((rows) =>
      rows.map((row, i) => (i === index ? { ...row, ...patch } : row)),
    );

  /** The role a row picked, or null while it has none. */
  const roleAt = (row: ParticipantRow) =>
    roles.find((r) => r.id === row.roleId) ?? null;

  /**
   * What this row would be called with no label — the placeholder for the Name
   * field.
   *
   * Mirrors the backend's ordinal rule (`participant_display_name` +
   * `slug_ordinal`) over the rows ABOVE this one: the first of a role is bare,
   * the second is `-2`. It is a hint, not the stored value — the name that
   * ships is whatever `participant_display_name` derives from the slug the
   * backend assigns, so a placeholder that guessed wrong costs a hint and never
   * a name.
   */
  const ordinalNameFor = (index: number): string => {
    const role = roleAt(participants[index]);
    if (!role) return "Name";
    const nth = participants
      .slice(0, index)
      .filter((r) => r.roleId === role.id).length;
    return nth === 0 ? role.display_name : `${role.display_name}-${nth + 1}`;
  };

  /**
   * rc3 **D11** — what the picked roster, taken together, cannot do.
   *
   * Computed from ticked capability boxes only: rows with no role yet are
   * excluded, so a half-filled dialog makes no claim. Advisory — Create is
   * never disabled by it (see the button's `disabled`, which this does not
   * appear in).
   */
  const rosterWarning = useMemo(() => {
    const picked = participants
      .map((row) => roles.find((r) => r.id === row.roleId))
      .filter((r): r is RoleView => r !== undefined);
    if (picked.length !== participants.length) return null;
    return rosterAdvisory(picked);
  }, [participants, roles]);

  /**
   * The next role NOT already on the roster, for a freshly added row (round
   * 8): a second slot used to open on "(choose a role)", and the roster
   * shipped as `hands` + `hands-2` when the user picked the same role again.
   * The user can still change it — this is the default, not a rule.
   */
  const nextUnusedRoleId = (rows: readonly ParticipantRow[]): number | null => {
    const used = new Set(rows.map((r) => r.roleId));
    return invitableRoles.find((r) => !used.has(r.id))?.id ?? null;
  };

  const handleCreate = async () => {
    if (!title.trim() || !rosterReady) return;
    const id = `s-${crypto.randomUUID().slice(0, 8)}`;
    const proj = projects.find((p) => p.name === selectedProject);
    // Ad-hoc repo wins over the dropdown; project stays null so the backend
    // derives it from the path basename (general policy tier).
    const repoPath = adHocRepo.trim() || proj?.working_repo_path || null;
    const project = adHocRepo.trim() ? null : selectedProject || null;
    setCreateError(null);
    let ok = false;
    try {
      await createSession.mutateAsync({
        id,
        title: title.trim(),
        repoPath,
        project,
        // The roster is the source: the backend derives the multi-participant
        // flag and the per-slot model columns from `participants`, so sending
        // them here too would be a second source that can disagree with it.
        multiParticipant: null,
        slot0ModelId: null,
        slot1ModelId: null,
        options: {
          // rc3 D12: the ROW is the source. The per-slot fields below are a
          // mechanical projection of rows 0 and 1, kept as the fallback for a
          // caller that sends no `participants` array at all — `resolve_participant_picks`
          // applies them to slots 0 and 1 only when a pick leaves effort unset.
          //
          // They were `brianEffort` / `rainEffort` until the D10 hard
          // retirement. The justification written here then — that the columns
          // spawn reads are still per-slot — stopped being true when 0060
          // dropped those columns; spawn reads each participant's own row.
          slot0Effort: participants[0]?.effort ?? null,
          slot1Effort: participants[1]?.effort ?? null,
          slot0Ultracode: participants[0]?.ultracode ?? null,
          slot1Ultracode: participants[1]?.ultracode ?? null,
          useWorktree,
          participants: participants.map((p) => ({
            roleId: p.roleId as number,
            modelId: p.modelId || null,
            effort: p.effort,
            ultracode: p.ultracode,
            color: p.color,
            // Blank is an absence, not a name — the backend trims and falls
            // back to the ordinal either way, but storing `""` would make an
            // untouched input indistinguishable from a cleared one.
            label: p.label.trim() || null,
          })),
        },
      });
      ok = true;
    } catch (e) {
      // Keep the dialog open so the inline error is visible.
      setCreateError(errorMessage(e));
    } finally {
      // Only tear the dialog down on success; on failure it stays up to show
      // the error (this guarantees we never get wedged on "Creating…").
      if (ok) {
        setTitle("");
        setSelectedProject("");
        setCreating(false);
        refetch();
        if (shown.current) dialogOnly?.onCreated(id);
      }
    }
  };

  // First-input focus when the dialog opens. (Escape-to-dismiss and the focus
  // trap are the Dialog's own; a child's effects run first, so this lands
  // after the trap has moved focus into the frame, and the title field is
  // where the cursor ends up.)
  const dialogTitleRef = useRef<HTMLInputElement | null>(null);
  useEffect(() => {
    if (!creating) return;
    dialogTitleRef.current?.focus();
  }, [creating]);

  return (
    <div className={dialogOnly ? undefined : "mx-auto h-full max-w-6xl overflow-y-auto overflow-x-hidden px-6 py-6"}>
      {!dialogOnly && (
      <>
      <div className="mb-6 flex items-center justify-between">
        <div>
          <h2 className="font-headline-lg text-headline-lg text-on-surface">Sessions</h2>
          <p className="mt-1 font-code-sm text-code-sm text-muted">
            {filter.trim()
              ? `${filteredSessions.length} of ${sessions.length} match`
              : `${sessions.length} open`}
          </p>
        </div>
        <Button variant="primary" onClick={() => setCreating(true)}>
          + New session
        </Button>
      </div>
      <PresetOfferBanner />
      </>
      )}
      {/* The `lg` Dialog: the FIXED frame (user 2026-08-25), shared with the
          model dialog — adding participants scrolls the roster list instead of
          growing the dialog; the full rationale sits on `ui/Dialog`'s `lg`. Its
          body is a flex column so the two-column block can take the body's
          height, and the error line and the actions ride in the pinned footer,
          outside every scroller. */}
      {creating && (
        <Dialog
          open
          onClose={closeCreate}
          title="New session"
          size="lg"
          bodyClassName="flex flex-col"
          footer={
            <>
              {createError && (
                <p className="w-full min-w-0 break-words rounded border border-error/40 bg-error-container/20 px-3 py-2 font-code-sm text-code-sm text-on-error-container">
                  Create failed: {createError}
                </p>
              )}
              {createBlockedBy && !createSession.isPending && (
                <span
                  data-testid="create-blocked-by"
                  className="mr-auto font-code-sm text-code-sm text-on-surface-variant"
                >
                  {createBlockedBy}
                </span>
              )}
              <Button variant="ghost" onClick={closeCreate}>
                Cancel
              </Button>
              <Button
                variant="primary"
                onClick={handleCreate}
                disabled={createBlockedBy !== null || createSession.isPending}
              >
                {createSession.isPending ? "Creating…" : "Create session"}
              </Button>
            </>
          }
        >
          {/* Two columns (ideas.md 2026-08-24): the session's SCOPE — title,
              project, repo, worktree — on the left; the ROSTER on the right.
              Inside the fixed frame the body is the flexible middle: each
              column scrolls itself on md+, and below md the whole body
              scrolls as one stack (a per-list scroller inside an
              auto-height column would constrain nothing there). */}
          <div className="min-h-0 flex-1 gap-x-6 overflow-x-hidden max-md:space-y-4 max-md:overflow-y-auto md:flex">
            <div className="min-h-0 space-y-4 overflow-x-hidden md:w-[340px] md:shrink-0 md:overflow-y-auto md:pr-1">
            <label className="block">
              <span className="mb-1 block font-label-caps text-label-caps text-on-surface-variant">
                Title
              </span>
              <Input
                ref={dialogTitleRef}
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                placeholder="e.g., refactor auth flow"
                onKeyDown={(e) => {
                  if (e.key === "Enter") handleCreate();
                }}
              />
            </label>
            <label className="block">
              <span className="mb-1 block font-label-caps text-label-caps text-on-surface-variant">
                Project
              </span>
              <select
                value={selectedProject}
                onChange={(e) => {
                  setSelectedProject(e.target.value);
                  if (e.target.value) setAdHocRepo("");
                }}
                className={fieldClass}
              >
                <option value="">(none — no working repo)</option>
                {projects.map((p) => (
                  <option key={p.name} value={p.name}>
                    {p.display_name || p.name}
                  </option>
                ))}
              </select>
              <span className="mt-1 block font-body-md text-body-md text-muted">
                Sets the session's working repo + project-specific
                policy. Leave blank for ad-hoc scopes.
              </span>
            </label>
            {/* Ad-hoc repo: pick a folder that isn't a registered project. */}
            {adHocRepo ? (
              <div className="flex items-center justify-between gap-2 rounded border border-outline-variant bg-surface-container-lowest px-3 py-1.5">
                <span
                  className="truncate font-code-sm text-code-sm text-on-surface"
                  title={adHocRepo}
                >
                  {adHocRepo}
                </span>
                <Button
                  variant="ghost"
                  size="icon"
                  onClick={() => setAdHocRepo("")}
                  aria-label="Clear picked folder"
                >
                  <CloseIcon />
                </Button>
              </div>
            ) : (
              <Button
                variant="link"
                onClick={async () => {
                  try {
                    const picked = await pickFolder("Choose a working repo");
                    if (picked) {
                      setAdHocRepo(picked);
                      setSelectedProject("");
                    }
                  } catch (e) {
                    setCreateError(errorMessage(e));
                  }
                }}
                className="font-code-sm text-code-sm"
              >
                or pick a folder not listed…
              </Button>
            )}
            {adHocRepo && (
              <p className="font-code-sm text-code-sm text-muted">
                Ad-hoc repo — not a registered project, so this session uses
                the general policy tier.
              </p>
            )}
            {(projects.find((p) => p.name === selectedProject)
              ?.working_repo_path ||
              adHocRepo.trim()) && (
              <label className="flex items-center gap-2">
                <input
                  type="checkbox"
                  checked={useWorktree}
                  onChange={(e) => {
                    worktreeSet.current = true;
                    setUseWorktree(e.target.checked);
                  }}
                  className="size-4 accent-primary"
                />
                <span className="font-body-md text-body-md text-on-surface">
                  Isolated git worktree (parallel-safe, branch{" "}
                  <code className="font-code-sm text-code-sm">bothq/…</code>)
                </span>
              </label>
            )}
            </div>
            <div className="flex min-h-0 min-w-0 flex-col md:flex-1">
              <div className="mb-1 flex shrink-0 items-center justify-between gap-2">
                <span className="font-label-caps text-label-caps text-on-surface-variant">
                  Participants
                </span>
                {/* 0090: which Claude account the session bills, as a
                    quick-select over the saved subscription rows — it
                    swaps every row to the same model on that account where
                    one is saved, and names the rows it could not move. It
                    never shows a limit: switching accounts is not the answer
                    to a limit (spec §8), so no limit text sits beside it. */}
                {accountChoices(models).length > 1 && (
                  <label className="flex min-w-0 items-center gap-1 font-code-sm text-code-sm text-on-surface-variant">
                    <span className="shrink-0">Account</span>
                    <select
                      aria-label="Account for every participant"
                      value=""
                      onChange={(e) => {
                        if (!e.target.value) return;
                        const dir = e.target.value === "default" ? "" : e.target.value;
                        const { rows, missing } = remapRowsToAccount(
                          participants,
                          dir,
                          roles,
                          models,
                        );
                        setParticipants(rows);
                        setAccountMissing(missing.map((i) => i + 1));
                      }}
                      className={cn(fieldClass, "min-w-0 max-w-[12rem]")}
                    >
                      <option value="">(pick for all rows)</option>
                      {accountChoices(models).map((a) => (
                        <option key={a.dir || "default"} value={a.dir || "default"}>
                          {a.label}
                        </option>
                      ))}
                    </select>
                  </label>
                )}
                <span className="font-code-sm text-code-sm text-on-surface-variant">
                  {participants.length} of {MAX_PARTICIPANTS}
                </span>
              </div>
              {accountMissing.length > 0 && (
                <p
                  role="status"
                  className="mb-1 break-words font-code-sm text-code-sm text-muted"
                >
                  No saved model on that account for participant{" "}
                  {accountMissing.join(", ")} — add one in Settings → Models or
                  pick a model by hand.
                </p>
              )}
              {/* The one scroller on md+: overflow lands here, never on the
                  frame — the footer stays reachable at any roster size. No
                  flex-1: the list takes its natural height and SHRINKS
                  (min-h-0) when the column runs out, so the add-button and
                  hints sit right under the cards instead of pinned to the
                  column floor. */}
              <div className="flex min-h-0 flex-col gap-2 overflow-x-hidden md:overflow-y-auto md:pr-1">
                {participants.map((row, index) => (
                  <div
                    key={row.key}
                    className="rounded-md border border-outline-variant bg-surface p-2"
                  >
                    <div className="mb-1 flex items-center justify-between gap-2">
                      <span className="shrink-0 font-code-sm text-code-sm text-on-surface-variant">
                        Participant {index + 1}
                      </span>
                      {/* rc3 D20: the colour this participant's byline takes,
                          folded into the header line so the controls fit one
                          row. "Rotate" is the DEFAULT rather than an absence
                          — the rotation already guarantees no two
                          participants of one session share a hue, so a pick
                          is a preference, not a fix. Swatches rather than a
                          select: the thing being chosen is a colour, and its
                          name is the label of last resort. */}
                      <span className="flex items-center gap-1">
                        <button
                          type="button"
                          aria-label={`Participant ${index + 1} colour: rotate`}
                          aria-pressed={row.color === null}
                          title="Rotate — a distinct hue by turn order"
                          onClick={() => patchParticipant(index, { color: null })}
                          className={cn(
                            "size-5 rounded-full border font-code-sm text-code-sm leading-none text-on-surface-variant",
                            row.color === null
                              ? "border-primary ring-1 ring-primary"
                              : "border-outline-variant",
                          )}
                        >
                          <RescanIcon className="mx-auto size-2.5" />
                        </button>
                        {PARTICIPANT_COLORS.map((c) => {
                          // Feedback #11/#12 leftover: a hue another row
                          // picked is taken — two picks of one colour are
                          // the collision the rotation exists to prevent.
                          const takenBy = takenColors(participants, index).get(c.name);
                          return (
                            <button
                              key={c.name}
                              type="button"
                              aria-label={`Participant ${index + 1} colour: ${c.name}`}
                              aria-pressed={row.color === c.name}
                              disabled={takenBy !== undefined}
                              title={
                                takenBy !== undefined
                                  ? `${c.name} — taken by participant ${takenBy}`
                                  : c.name
                              }
                              onClick={() => patchParticipant(index, { color: c.name })}
                              className={cn(
                                "size-5 rounded-full border",
                                c.swatch,
                                row.color === c.name
                                  ? "border-primary ring-1 ring-primary"
                                  : "border-outline-variant",
                                takenBy !== undefined && "cursor-not-allowed opacity-25",
                              )}
                            />
                          );
                        })}
                        {participants.length > 1 && (
                          <Button
                            variant="ghost"
                            size="icon"
                            aria-label={`Remove participant ${index + 1}`}
                            onClick={() =>
                              setParticipants((rows) =>
                                rows.filter((_, i) => i !== index),
                              )
                            }
                            className="ml-1"
                          >
                            <CloseIcon />
                          </Button>
                        )}
                      </span>
                    </div>
                    {/* One line for the dropdowns (user 2026-08-25) — the
                        fixed frame is wide enough that stacking them read as
                        wasted space. Collapses to 2×2 below md. */}
                    <div className="grid grid-cols-2 gap-2 md:grid-cols-4">
                      <label className="block">
                        <span className="mb-1 block font-label-caps text-label-caps text-on-surface-variant">
                          Role
                        </span>
                        <select
                          aria-label={`Participant ${index + 1} role`}
                          value={row.roleId ?? ""}
                          onChange={(e) => {
                            const roleId = e.target.value
                              ? Number(e.target.value)
                              : null;
                            const incoming = roles.find(
                              (r) => r.id === roleId,
                            );
                            // An ultracode pick cannot follow the row to a
                            // role that can't take it (no edit_files): the
                            // option would grey out while the row still
                            // shipped {effort:"xhigh", ultracode:true} — a
                            // posture the user never picked for THAT role.
                            // Reset the whole pick to Default, not just the
                            // flag, so no phantom xhigh survives either.
                            const dropUltracode =
                              row.ultracode === true &&
                              !incoming?.capabilities.includes(EDIT_FILES);
                            patchParticipant(index, {
                              roleId,
                              ...(dropUltracode
                                ? { effort: null, ultracode: null }
                                : {}),
                            });
                          }}
                          className={fieldClass}
                        >
                          <option value="">(choose a role)</option>
                          {invitableRoles.map((r) => (
                            <option key={r.id} value={r.id}>
                              {r.display_name}
                            </option>
                          ))}
                        </select>
                      </label>
                      <label className="block">
                        <span className="mb-1 block font-label-caps text-label-caps text-on-surface-variant">
                          Model
                        </span>
                        <select
                          aria-label={`Participant ${index + 1} model`}
                          value={row.modelId}
                          onChange={(e) => {
                            setAccountMissing([]);
                            patchParticipant(index, { modelId: e.target.value });
                          }}
                          className={fieldClass}
                        >
                          <option value="">{dialogOnly ? "Role default" : "(role default)"}</option>
                          {models.map((m) => (
                            <option key={m.id} value={m.id}>
                              {m.display_name}
                            </option>
                          ))}
                        </select>
                        {/* 0090: the account this row bills — the model's
                            config dir (`default` = ~/.claude), or the
                            provider for a gateway row. The model name alone
                            cannot say: the same model id runs on both. */}
                        <span
                          data-testid={`participant-${index + 1}-account`}
                          className="mt-0.5 block truncate font-code-sm text-code-sm text-on-surface-variant"
                          title="Which account this participant bills"
                        >
                          bills: {accountLabelFor(row, roles, models)}
                        </span>
                        {rowLimit(row, roles, models, accountMarks) && (
                          <span
                            data-testid={`participant-${index + 1}-limit`}
                            className="mt-0.5 block break-words font-code-sm text-code-sm text-warning"
                          >
                            {rowLimit(row, roles, models, accountMarks)}
                          </span>
                        )}
                      </label>
                      {/* rc3 D12: effort belongs to the PARTICIPANT, next to
                          the role and model it applies to. One select since
                          no-inherit (2026-08-25): ultracode is a choice in
                          it, not a sibling checkbox — a pick decomposes to
                          the stored pair via `pickToFields`, and picking any
                          concrete level explicitly clears a role-default
                          ultracode. */}
                      <label className="block">
                        <span className="mb-1 block font-label-caps text-label-caps text-on-surface-variant">
                          Effort
                        </span>
                        <select
                          aria-label={`Participant ${index + 1} effort`}
                          value={
                            row.ultracode === true
                              ? ULTRACODE
                              : row.effort ?? ""
                          }
                          onChange={(e) =>
                            patchParticipant(index, pickToFields(e.target.value))
                          }
                          className={fieldClass}
                        >
                          <option value="">
                            {row.roleId === null
                              ? dialogOnly
                                ? "Role default"
                                : "The role's"
                              : `${defaultName} (${defaultEffortFor(row.roleId)})`}
                          </option>
                          {EFFORT_LEVELS.map((v) => (
                            <option key={v} value={v}>
                              {v}
                            </option>
                          ))}
                          {/* Ultracode rides in on `--settings`, which spawn
                              injects only for a role holding `edit_files` —
                              offering it to any other role would be a choice
                              that changes nothing. Capability, not role name:
                              bot-hq does not know what a role means. */}
                          <option
                            value={ULTRACODE}
                            disabled={
                              !roleAt(row)?.capabilities.includes(EDIT_FILES)
                            }
                          >
                            {ULTRACODE}
                          </option>
                        </select>
                      </label>
                      {/* rc3 D20's other half (migration 0053): the NAME
                          this participant goes by. Empty takes the ordinal,
                          which is what the placeholder shows — so the field
                          reads as an override of something that already
                          works, not as a blank that has to be filled. */}
                      <label className="block">
                        <span className="mb-1 block font-label-caps text-label-caps text-on-surface-variant">
                          Name
                        </span>
                        <input
                          type="text"
                          value={row.label}
                          placeholder={ordinalNameFor(index)}
                          aria-label={`Participant ${index + 1} name`}
                          onChange={(e) =>
                            patchParticipant(index, { label: e.target.value })
                          }
                          className="w-full rounded border border-outline-variant bg-surface px-2 py-1 font-code-sm text-code-sm text-on-surface placeholder:text-on-surface-variant"
                        />
                      </label>
                    </div>
                  </div>
                ))}
              </div>
              <div className="shrink-0">
              {participants.length < MAX_PARTICIPANTS && (
                <Button
                  variant="link"
                  onClick={() =>
                    setParticipants((rows) => [
                      ...rows,
                      { ...emptyParticipant(), roleId: nextUnusedRoleId(rows) },
                    ])
                  }
                  className="mt-2 font-code-sm text-code-sm"
                >
                  + Add participant
                </Button>
              )}
              <p className="mt-1 font-body-md text-body-md text-muted">
                Row order sets each participant's turn slot. Effort applies to
                this session only — {defaultName} uses the role's configured effort
                (Settings → Roles).
              </p>
              {/* rc3 D11. Advisory, never blocking: it names a gap in what
                  the roster's ticked boxes allow, and the user decides
                  whether that is what they meant. */}
              {rosterWarning && (
                <p
                  role="status"
                  className="mt-2 rounded border border-warning/50 bg-warning/15 px-3 py-2 font-code-sm text-code-sm text-warning"
                >
                  <WarnIcon className="mr-1 inline-block size-3 align-middle" />
                  {rosterWarning}
                </p>
              )}
              {invitableRoles.length === 0 && (
                <p className="mt-1 font-code-sm text-code-sm text-muted">
                  No roles yet — add one in <b>Settings → Roles</b> before
                  starting a session.
                </p>
              )}
              {models.length === 0 && invitableRoles.length > 0 && (
                <p className="mt-1 font-code-sm text-code-sm text-muted">
                  No saved models yet — each participant uses its role's
                  configured default. Add models in <b>Settings → Models</b> to
                  pick per session (and to run a pre-flight connection test).
                </p>
              )}
              {/* The list can offer a model whose gateway its CLI cannot talk to.
                  Say so here, where the choice is made, rather than letting it
                  surface as a spawn error. */}
              {models.length > 0 && (
                <p className="mt-1 font-body-md text-body-md text-muted">
                  A Claude Code model runs through the claude CLI, so its
                  endpoint must speak the Anthropic Messages API; a Codex model
                  runs through the codex CLI. Use <b>Test</b> in{" "}
                  <b>Settings → Models</b> to check one before a session
                  depends on it.
                </p>
              )}
              </div>
            </div>
          </div>
        </Dialog>
      )}
      {!dialogOnly && (
      <>
      {sessions.length > 0 && (
        <div className="relative mb-4">
          <Input
            placeholder="Filter sessions by title…"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            className="w-full pr-8"
          />
          {filter.length > 0 && (
            <button
              type="button"
              onClick={() => setFilter("")}
              aria-label="Clear filter"
              title="Clear filter"
              className="absolute inset-y-0 right-0 flex w-8 items-center justify-center text-on-surface-variant hover:text-on-surface"
            >
              <CloseIcon />
            </button>
          )}
        </div>
      )}
      {error && (
        <div className="mb-6 rounded-lg border border-error/40 bg-error-container/30 px-4 py-3">
          <p className="font-body-md text-body-md text-on-error-container">
            Failed to load sessions: {error.message}
          </p>
          <Button variant="link" tone="inherit" onClick={() => refetch()} className="mt-1 font-code-sm text-code-sm">
            Retry
          </Button>
        </div>
      )}
      {isLoading ? (
        <Skeleton
          className="grid grid-cols-1 gap-gutter md:grid-cols-2 xl:grid-cols-3"
          rowClassName="h-40 rounded-lg border border-outline-variant bg-surface"
        />
      ) : sessions.length === 0 ? (
        <div className="rounded-lg border border-dashed border-outline-variant p-10 text-center">
          <p className="font-headline-md text-headline-md text-on-surface">
            Welcome to bot-hq
          </p>
          <p className="mx-auto mt-2 max-w-md font-body-md text-body-md text-muted">
            A session is a scoped piece of work — you pick which of your roles
            take part, what each one runs on, and you stay the conductor.
          </p>
          <ol className="mx-auto mt-5 max-w-sm space-y-2.5 text-left">
            {[
              {
                done: projects.length > 0,
                body: (
                  <>
                    Add a project in the <b>Context Library</b> tab (or pick a
                    repo folder when you start a session) — so sessions know your
                    repo and conventions.
                  </>
                ),
              },
              {
                done: models.length > 0,
                body: (
                  <>
                    Add a model in <b>Settings → Models</b> (optional — agents
                    use their built-in default otherwise).
                  </>
                ),
              },
              {
                done: false,
                body: (
                  <>
                    Create a session with <b>+ New session</b> (or{" "}
                    <kbd className="rounded border border-outline-variant bg-surface-container-lowest px-1 py-0.5 font-code-sm text-code-sm">
                      {NEW_SESSION_SHORTCUT}
                    </kbd>
                    ) and choose its participants.
                  </>
                ),
              },
            ].map((step, i) => (
              <li key={i} className="flex items-start gap-2.5">
                <span
                  className={cn(
                    "mt-0.5 flex size-5 shrink-0 items-center justify-center rounded-full font-code-sm text-code-sm",
                    step.done
                      ? "bg-success/20 text-success"
                      : "border border-outline-variant text-on-surface-variant",
                  )}
                  aria-hidden
                >
                  {step.done ? <CheckIcon className="size-3" /> : i + 1}
                </span>
                <span className="font-code-sm text-code-sm text-muted">
                  {step.body}
                </span>
              </li>
            ))}
          </ol>
        </div>
      ) : filteredSessions.length === 0 ? (
        <div className="rounded-lg border border-dashed border-outline-variant p-10 text-center">
          <p className="font-body-md text-body-md text-muted">
            No sessions match <code className="font-code-sm text-code-sm">{filter.trim()}</code>.
          </p>
        </div>
      ) : (
        <div className="grid grid-cols-1 gap-gutter md:grid-cols-2 xl:grid-cols-3">
          {filteredSessions.map((s) => (
            <div
              key={s.id}
              // No `draggable`: WebKit would start its own drag and cancel the
              // pointer stream (EYES Q2a).
              data-session-tile={s.id}
              data-testid={`tile-wrap-${s.id}`}
              onPointerDown={(e) => onTilePointerDown(e, s.id)}
              onClickCapture={onTileClickCapture}
              className={cn(
                "rounded-lg",
                dragId !== null && "select-none",
                dragId === s.id && "opacity-60",
                dropTarget === s.id && "ring-2 ring-primary/60",
              )}
            >
              <SessionTileLoader
                session={s}
                {...(relayDrivers
                  ? hostedTile(needsBySession[s.id], relayDrivers.has(s.id), activity?.[s.id], now)
                  : { needs: needsBySession[s.id] })}
              />
            </div>
          ))}
        </div>
      )}
      </>
      )}
    </div>
  );
}
