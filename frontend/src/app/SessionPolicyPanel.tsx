import { useEffect, useState } from "react";
import { useTauriQuery, useTauriMutation } from "../hooks/useInvoke";
import { useServerDraft } from "../hooks/useServerDraft";
import type {
  GatedKeyword,
  Policy,
  SessionProjectInfo,
} from "../lib/bindings";
import { PolicyForm } from "../components/PolicyForm";
import { GatedKeywordList } from "../components/GatedKeywordList";
import { CheckIcon, CloseIcon, SaveIcon } from "../components/icons";
import { Button } from "../components/ui/Button";
import { cn } from "../lib/cn";
import { useFocusTrap } from "../hooks/useFocusTrap";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { SessionRosterEditor } from "./SessionRosterEditor";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { useDiscardGuard, useReportDirty } from "../hooks/useDiscardGuard";

/**
 * Right-side drawer for editing a session's canonical policy snapshot
 * (`.local/session-policies/<sid>.yaml`). A fixed inset-y right-side drawer
 * with Escape-to-close. Reads via `get_session_policy` — which
 * returns the snapshot verbatim when seeded, else the resolved general+project
 * blueprint, so the form shows real values even before the agents finish
 * spawning. Writes via `set_session_policy`, which preserves the frozen
 * tool_gate keywords (those are managed globally in Settings → Tool Gate).
 */
export function SessionPolicyPanel({
  sessionId,
  open,
  onClose,
}: {
  sessionId: string;
  open: boolean;
  onClose: () => void;
}) {
  const { data: server, refetch, isLoading } = useTauriQuery<Policy>(
    "get_session_policy",
    { sessionId },
    { enabled: open && !!sessionId },
  );
  const save = useTauriMutation<void, { sessionId: string; policy: Policy }>(
    "set_session_policy",
  );
  // Re-hydrate the draft whenever the server snapshot changes (initial load +
  // post-save refetch), matching the Settings draft/dirty idiom.
  const { draft, setDraft, dirty } = useServerDraft<Policy>(server ?? {});
  const [saved, setSaved] = useState(false);
  useEffect(() => {
    if (!saved) return;
    const id = setTimeout(() => setSaved(false), 2000);
    return () => clearTimeout(id);
  }, [saved]);

  // Unsaved edits in either section (the policy form or the session's gated
  // keywords): every way out of the drawer — the close button, Escape, a
  // click on the scrim — asks before it drops them. The keyword section
  // unmounts with the drawer, so its edits used to vanish without a word.
  const [gateDirty, setGateDirty] = useState(false);
  const discard = useDiscardGuard(dirty || gateDirty);
  const requestClose = () =>
    discard.guard(() => {
      setDraft(server ?? {});
      onClose();
    });

  // Trap focus in the drawer while open (Tab can't escape to the page behind).
  const trapRef = useFocusTrap<HTMLElement>(open);

  // Escape-to-close, scoped to open so it doesn't fight other handlers — and
  // off while the discard question is up, whose own Escape answers "Cancel".
  useEscapeKey(requestClose, open && !discard.asking);

  if (!open) return null;

  const onSave = async () => {
    try {
      await save.mutateAsync({ sessionId, policy: draft });
    } catch {
      return; // `save.error` renders below; no unhandled rejection
    }
    setSaved(true);
    refetch();
  };

  return (
    <>
    {/* The scrim: the drawer is modal (aria-modal), so the page behind it is
        dimmed and a click on it closes the drawer — through the same guard.
        The theme's `scrim`, lighter than a dialog's /60: a drawer leaves the
        page in view. */}
    <div
      className="fixed inset-0 z-30 bg-scrim/40"
      onClick={requestClose}
      aria-hidden
      data-testid="session-settings-scrim"
    />
    <aside
      ref={trapRef}
      tabIndex={-1}
      role="dialog"
      aria-modal="true"
      aria-label="Session settings"
      // DESIGN.md's Right-Pane Overlay: a 12px backdrop blur (`backdrop-blur-md`)
      // under a 95% fill — an opaque fill would leave nothing to blur.
      className={cn(
        "fixed inset-y-0 right-0 z-30 flex w-full flex-col",
        "border-l border-outline-variant bg-background/95 shadow-2xl backdrop-blur-md md:w-1/2",
      )}
    >
      <header className="flex h-12 flex-shrink-0 items-center justify-between border-b border-outline-variant bg-surface-container px-4">
        <div className="flex items-center gap-2">
          <h2 className="font-headline-md text-headline-md text-on-surface">
            Session Settings
          </h2>
          {dirty && (
            <span className="rounded border border-warning/40 bg-warning/15 px-1.5 py-0.5 font-label-caps text-label-caps text-warning">
              Unsaved
            </span>
          )}
          {saved && !dirty && (
            <span className="rounded border border-success/40 bg-success/15 px-1.5 py-0.5 font-label-caps text-label-caps text-success">
              Saved <CheckIcon className="inline-block size-3 align-middle" />
            </span>
          )}
        </div>
        <div className="flex items-center gap-2">
          <Button
            type="button"
            variant="primary"
            disabled={!dirty || save.isPending}
            onClick={onSave}
          >
            <SaveIcon />
            {save.isPending ? "Saving…" : "Save"}
          </Button>
          <Button
            variant="ghost"
            size="icon"
            onClick={requestClose}
            aria-label="Close session settings"
          >
            <CloseIcon />
          </Button>
        </div>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto overflow-x-hidden px-5 py-5">
        <p className="mb-4 rounded border border-outline-variant/40 bg-surface-container/60 px-3 py-2 font-body-md text-body-md text-muted">
          This session's policy. Push / force-push enforcement
          is <span className="text-on-surface">live</span> — the git hooks and
          MCP tools re-read this snapshot on every call. The agents' own
          system-prompt copy was fixed at spawn, so restart the session if you
          want them to <em>see</em> the new rules (enforcement applies either
          way).
        </p>
        <PolicyOriginBadge sessionId={sessionId} open={open} />
        <SessionRosterEditor key={sessionId} sessionId={sessionId} />
        <SessionRelaySection sessionId={sessionId} />
        {isLoading ? (
          <div className="h-40 animate-pulse rounded-lg border border-outline-variant bg-surface-container" />
        ) : (
          <PolicyForm value={draft} onChange={setDraft} disabled={save.isPending} />
        )}
        {save.error && (
          <p className="mt-4 rounded border border-error/40 bg-error-container/20 px-3 py-2 font-code-sm text-code-sm text-on-error-container">
            Save failed: {save.error.message}
          </p>
        )}

        <SessionToolGateSection sessionId={sessionId} onDirtyChange={setGateDirty} />
      </div>
    </aside>
    <ConfirmDialog
      open={discard.asking}
      title="Discard changes?"
      message="Session settings have unsaved changes. Closing discards them."
      confirmLabel="Discard changes"
      confirmVariant="danger"
      onConfirm={discard.confirm}
      onCancel={discard.cancel}
    />
    </>
  );
}

/**
 * The relay opt-in (Plan Batch 6): a session that holds an application
 * controller receives attributed peer messages (`send_session_message`) only
 * once it is ticked here — or by its controller through `app_control`. Sessions
 * without a controller accept relay by default, so for them the tick is inert.
 * Saved on the click: there is nothing to batch with the policy draft.
 */
function SessionRelaySection({ sessionId }: { sessionId: string }) {
  const accepts = useTauriQuery<boolean>("get_session_accepts_relay", { sessionId });
  const save = useTauriMutation<void, { sessionId: string; accepts: boolean }>(
    "set_session_accepts_relay",
  );
  const onToggle = async (next: boolean) => {
    try {
      await save.mutateAsync({ sessionId, accepts: next });
    } catch {
      return; // `save.error` renders below
    }
    accepts.refetch();
  };
  return (
    <section className="mt-6 rounded-lg border border-outline-variant/40 bg-surface-container/40 px-4 py-3">
      <label className="flex cursor-pointer items-start gap-3">
        <input
          type="checkbox"
          className="mt-1 size-4 accent-primary"
          checked={accepts.data ?? false}
          disabled={accepts.isLoading || save.isPending}
          onChange={(e) => onToggle(e.target.checked)}
          data-testid="session-accepts-relay"
        />
        <span>
          <span className="block font-body-md text-body-md text-on-surface">
            Accept relayed messages while a controller is here
          </span>
          <span className="mt-1 block font-body-sm text-body-sm text-muted">
            Participants of other sessions holding <span className="text-on-surface">Cross-session messaging</span> can
            send this session a host row that opens <code className="font-code-sm text-code-sm">Message from &lt;slug&gt; of &lt;session&gt;</code> with
            their text quoted under it — a peer's line, never a direction. A session whose participant holds <span className="text-on-surface">Application control</span> refuses
            those until this is ticked (its controller can also tick it with <code className="font-code-sm text-code-sm">app_control admin set_session_relay</code>);
            every other session accepts them without it.
          </span>
        </span>
      </label>
      {save.error && (
        <p className="mt-2 font-code-sm text-code-sm text-on-error-container">
          Save failed: {save.error.message}
        </p>
      )}
    </section>
  );
}

/**
 * Surfaces HOW this session's project (and therefore its policy) was resolved —
 * registered repo vs path-basename inference vs no project. Closes the
 * 2026-06-11 "why am I getting the full inherited policy?" gap: an
 * unregistered repo silently inheriting general policy is now visible.
 */
function PolicyOriginBadge({
  sessionId,
  open,
}: {
  sessionId: string;
  open: boolean;
}) {
  const { data: info } = useTauriQuery<SessionProjectInfo>(
    "get_session_project_info",
    { sessionId },
    { enabled: open && !!sessionId },
  );
  if (!info) return null;
  const { project, provenance } = info;
  const badgeCls = {
    registered: "border-success/40 bg-success/15 text-success",
    inferred: "border-warning/40 bg-warning/15 text-warning",
    none: "border-outline-variant bg-surface-container text-on-surface-variant",
  }[provenance];
  const badgeLabel =
    provenance === "registered"
      ? `${project} · registered`
      : provenance === "inferred"
        ? `${project} · inferred from path`
        : "no project";
  const explanation =
    provenance === "registered"
      ? `Resolved from the registered project "${project}" — its policy.yaml (if any) narrows the rules below.`
      : provenance === "inferred"
        ? `This repo isn't a registered project; "${project}" is just its folder name, so general policy applies until you register it.`
        : "Repo-less session — general policy applies by inheritance.";
  return (
    <div className="mb-4 rounded border border-outline-variant/40 bg-surface-container/60 px-3 py-2">
      <div className="mb-1 flex items-center gap-2">
        <span className="font-label-caps text-label-caps text-on-surface-variant">
          Policy origin
        </span>
        <span
          className={cn(
            "rounded border px-1.5 py-0.5 font-label-caps text-label-caps",
            badgeCls,
          )}
        >
          {badgeLabel}
        </span>
      </div>
      <p className="font-code-sm text-code-sm text-muted">
        {explanation}
      </p>
    </div>
  );
}

// ----------------------------------------------------------------------------
// Per-session gated-Bash keywords. Seeded from the global Tool Gate at spawn;
// editable here for THIS session only (global stays the default for new
// sessions). The enforcement hook sources from this snapshot first, so edits
// are live on the next Bash call.
// ----------------------------------------------------------------------------

function SessionToolGateSection({
  sessionId,
  onDirtyChange,
}: {
  sessionId: string;
  /** Unsaved keywords, for the drawer's "Discard changes?" guard. */
  onDirtyChange?: (dirty: boolean) => void;
}) {
  const { data: server = [], refetch, isLoading } = useTauriQuery<
    GatedKeyword[]
  >("get_session_tool_gate", { sessionId }, { enabled: !!sessionId });
  const save = useTauriMutation<
    void,
    { sessionId: string; keywords: GatedKeyword[] }
  >("set_session_tool_gate");

  const { draft, setDraft, dirty } = useServerDraft<GatedKeyword[]>(server);
  useReportDirty(dirty, onDirtyChange);
  const [saved, setSaved] = useState(false);
  useEffect(() => {
    if (!saved) return;
    const id = setTimeout(() => setSaved(false), 2000);
    return () => clearTimeout(id);
  }, [saved]);

  const onSave = async () => {
    try {
      await save.mutateAsync({
        sessionId,
        keywords: draft.filter((k) => k.keyword.trim() !== ""),
      });
    } catch {
      return; // `save.error` renders below; no unhandled rejection
    }
    setSaved(true);
    refetch();
  };

  return (
    <section className="mt-8 border-t border-outline-variant/30 pt-5">
      <div className="mb-3 flex items-start justify-between gap-4">
        <div>
          <h3 className="font-headline-md text-headline-md text-on-surface">
            Gated commands — this session
          </h3>
          <p className="mt-1 font-body-md text-body-md text-muted">
            Seeded from the global Tool Gate at spawn; edits apply to this
            session only.{" "}
            <span className="text-primary">Gate</span> blocks a matching Bash
            command and asks you to Approve/Reject;{" "}
            <span className="text-success">Auto-allow</span> runs it with no
            approval prompt. Publications still receive the session's review
            before running automatically. Case-insensitive keyword matching.
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {saved && !dirty && (
            <span className="rounded border border-success/40 bg-success/15 px-1.5 py-0.5 font-label-caps text-label-caps text-success">
              Saved <CheckIcon className="inline-block size-3 align-middle" />
            </span>
          )}
          {dirty && (
            <Button
              type="button"
              variant="primary"
              onClick={onSave}
              disabled={save.isPending}
            >
              <SaveIcon />
              {save.isPending ? "Saving…" : "Save keywords"}
            </Button>
          )}
        </div>
      </div>

      {isLoading ? (
        <div className="h-20 animate-pulse rounded-lg border border-outline-variant bg-surface-container" />
      ) : (
        <div className="rounded-lg border border-outline-variant bg-surface-container p-3">
          <GatedKeywordList
            value={draft}
            onChange={setDraft}
            placeholder="keyword (e.g. gh issue comment, rm -rf)"
            inputClassName="min-w-0 flex-1 border-0 border-b border-outline-variant bg-transparent rounded-none px-0 py-1 font-code-sm text-code-sm text-on-surface placeholder:text-on-surface-variant caret-primary focus:border-primary focus:outline-none"
            emptyState={
              <p className="py-1 font-code-sm text-code-sm text-muted">
                No keywords — only what always asks is gated in this session: a{" "}
                <code>gh</code> command that is no plain read, and, where pushes
                ask, a push past bot-hq's own push hook.
              </p>
            }
            footer={(addRow) => (
              <div className="mt-3">
                <Button variant="secondary" size="sm" onClick={addRow}>
                  + Add keyword
                </Button>
              </div>
            )}
          />
        </div>
      )}
      {save.error && (
        <p className="mt-3 rounded border border-error/40 bg-error-container/20 px-3 py-2 font-code-sm text-code-sm text-on-error-container">
          Save failed: {save.error.message}
        </p>
      )}
    </section>
  );
}
