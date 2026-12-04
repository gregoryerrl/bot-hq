import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useQueryClient } from "@tanstack/react-query";
import { useTauriQuery, useTauriMutation, errorMessage } from "../hooks/useInvoke";
import { useServerDraft } from "../hooks/useServerDraft";
import { cn } from "../lib/cn";
import { ConfirmDialog } from "../components/ConfirmDialog";
import type {
  ClFileContentView,
  ClFolderView,
  ClIndexEntryView,
  Policy,
  ProdReadReadiness,
  ProjectView,
} from "../lib/bindings";
import { type OpenTab, tabKey, tabLabel } from "./contextLibraryShared";
import { CloseIcon, DotIcon, FileIcon, FolderIcon, SaveIcon } from "../components/icons";
import { FolderView } from "./ContextLibraryFolderView";
import { PolicyForm } from "../components/PolicyForm";
import { SegToggle } from "../components/ui/SegToggle";
import { Button } from "../components/ui/Button";
import { fieldClass } from "../components/ui/field";
import { Chip } from "../components/ui/Chip";

/** A CL file is a project policy blueprint when its basename is `policy.yaml`. */
function isPolicyFile(filePath: string): boolean {
  return filePath.split("/").pop() === "policy.yaml";
}

// ============================================================================
// EditorArea — tab strip + active tab content
// ============================================================================

interface EditorAreaProps {
  tabs: OpenTab[];
  activeTabIndex: number;
  onSelectTab: (i: number) => void;
  onCloseTab: (i: number) => void;
  entries: ClIndexEntryView[];
  folders: ClFolderView[];
  projects: ProjectView[];
  onRefetchIndex: () => void;
  onRefetchFolders: () => void;
  onProjectChanged: () => void;
  onProjectGone: (name: string, replacement?: string) => void;
}

function EditorAreaImpl({
  tabs,
  activeTabIndex,
  onSelectTab,
  onCloseTab,
  entries,
  folders,
  projects,
  onRefetchIndex,
  onRefetchFolders,
  onProjectChanged,
  onProjectGone,
}: EditorAreaProps) {
  // **Which open tabs hold unsaved text.** Keyed by `tabKey`, because every
  // pane is mounted (below) and reports independently.
  const [dirtyTabs, setDirtyTabs] = useState<Set<string>>(() => new Set());
  // Stable by construction — see `EditorPane`'s `onDirtyChange` doc for what an
  // unstable one costs once N panes are mounted.
  const onPaneDirty = useCallback((key: string, dirty: boolean) => {
    setDirtyTabs((prev) => {
      if (prev.has(key) === dirty) return prev;
      const next = new Set(prev);
      if (dirty) next.add(key);
      else next.delete(key);
      return next;
    });
  }, []);

  // Closing a tab with unsaved text asks first. Without this the dirty marker
  // is an invitation to lose work: the user can finally SEE the tab is dirty,
  // and the close button still discards it silently.
  const [pendingClose, setPendingClose] = useState<number | null>(null);
  const requestClose = useCallback(
    (index: number) => {
      const tab = tabs[index];
      if (tab && dirtyTabs.has(tabKey(tab))) setPendingClose(index);
      else onCloseTab(index);
    },
    [tabs, dirtyTabs, onCloseTab],
  );

  return (
    <div className="flex min-w-0 flex-1 flex-col">
      {tabs.length > 0 && (
        <TabStrip
          tabs={tabs}
          activeTabIndex={activeTabIndex}
          onSelectTab={onSelectTab}
          onCloseTab={requestClose}
          dirtyTabs={dirtyTabs}
        />
      )}
      {/* **Every open tab is MOUNTED; only the active one is shown.**
          This used to render the active tab alone, keyed by path — so switching
          tabs unmounted the pane and took its unsaved text with it, silently
          (the working copy is component-local state). Hiding instead of
          swapping is what fixes that, and it fixes it without restoring
          anything: no draft is lifted, no baseline is re-derived, so the
          `syncedContent` adoption logic below cannot be handed a stale
          "clean" reading. Scroll position and focus survive too.

          The cost, measured rather than assumed: each mounted pane holds a
          `cl_read_file` query, and `cl:changed` invalidates that key for all of
          them (`Providers.tsx` CL_KEYS) — N open tabs means N reads per CL
          write instead of one. That is deliberate, and it is also a FEATURE:
          the adoption effect runs in hidden panes too, so a background tab
          stays fresh while clean and keeps the user's text while dirty. Do not
          "optimize" it by skipping hidden panes — that reintroduces the
          absorb-an-external-edit bug through the side door.

          `contents` on the active wrapper so it generates no box and the
          children stay direct flex items; `hidden` on the rest. */}
      {tabs.length === 0 ? (
        <EmptyEditor />
      ) : (
        tabs.map((t, i) => (
          <div
            key={tabKey(t)}
            className={i === activeTabIndex ? "contents" : "hidden"}
            aria-hidden={i === activeTabIndex ? undefined : true}
          >
            {t.kind === "folder" ? (
              <FolderView
                tab={t}
                folders={folders}
                project={projects.find((p) => p.name === t.project) ?? null}
                onSaved={onRefetchFolders}
                onProjectChanged={onProjectChanged}
                onProjectGone={onProjectGone}
              />
            ) : isPolicyFile(t.filePath) ? (
              <ProjectPolicyEditor
                tab={t}
                entries={entries}
                onRefetchIndex={onRefetchIndex}
              />
            ) : (
              <EditorPane
                tab={t}
                entries={entries}
                onRefetchIndex={onRefetchIndex}
                onDirtyChange={onPaneDirty}
              />
            )}
          </div>
        ))
      )}
      <ConfirmDialog
        open={pendingClose != null}
        title="Close this tab?"
        message="It has unsaved changes. Closing discards them."
        confirmLabel="Discard and close"
        confirmVariant="danger"
        onConfirm={() => {
          if (pendingClose != null) onCloseTab(pendingClose);
          setPendingClose(null);
        }}
        onCancel={() => setPendingClose(null)}
      />
    </div>
  );
}

// Memoized (O6): EditorArea is unrelated to CL search typing / sidebar drag, so
// it skips re-render while those churn the parent — its callbacks are stabilized
// (useCallback) in ContextLibrary and its data props are referentially stable
// between index refetches.
export const EditorArea = memo(EditorAreaImpl);

// ============================================================================
// ProjectPolicyEditor — structured project-policy editor for `policy.yaml`,
// with a Raw YAML escape hatch back to the plain text editor. The structured
// form (default) always writes valid YAML via set_project_policy; the raw view
// is for hand-editing comments / fields the form doesn't model.
// ============================================================================

function ProjectPolicyEditor({
  tab,
  entries,
  onRefetchIndex,
}: {
  tab: Extract<OpenTab, { kind: "file" }>;
  entries: ClIndexEntryView[];
  onRefetchIndex: () => void;
}) {
  const [view, setView] = useState<"form" | "raw">("form");
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex flex-shrink-0 items-center justify-between gap-3 border-b border-outline-variant bg-surface-container-low px-4 py-2">
        <div className="min-w-0">
          <p className="truncate font-code-sm text-code-sm text-on-surface">
            {tab.filePath}
          </p>
          <p className="font-code-sm text-code-sm text-muted">
            {tab.project} · project policy
          </p>
        </div>
        <SegToggle<"form" | "raw">
          value={view}
          onChange={setView}
          className="shrink-0"
          options={[
            { value: "form", label: "Form", tone: "warn" },
            { value: "raw", label: "Raw YAML", tone: "warn" },
          ]}
        />
      </div>
      <ProdReadMarker project={tab.project} />
      {view === "form" ? (
        <ProjectPolicyForm project={tab.project} />
      ) : (
        <EditorPane
          tab={tab}
          entries={entries}
          onRefetchIndex={onRefetchIndex}
        />
      )}
    </div>
  );
}

/**
 * One line above a project policy whose `prod_read:` block still holds `<…>`
 * placeholders (Stage B): which fields, and where. The rule is the backend's
 * (`ProdReadConfig::placeholders`), never re-implemented here.
 */
export function ProdReadMarker({ project }: { project: string }) {
  const { data } = useTauriQuery<ProdReadReadiness | null>(
    "get_project_prod_read_readiness",
    { project },
  );
  if (!data) return null;
  const lines =
    data.start_line == null
      ? ""
      : data.start_line === data.end_line
        ? ` (line ${data.start_line})`
        : ` (lines ${data.start_line}–${data.end_line})`;
  return (
    <p
      role="status"
      data-testid="prod-read-marker"
      className="flex-shrink-0 border-b border-outline-variant bg-warning-container/20 px-4 py-1.5 font-code-sm text-code-sm text-on-surface"
    >
      prod_read is not ready: {data.fields.join(", ")} still placeholder{data.fields.length === 1 ? "" : "s"} in{" "}
      {data.path}
      {lines}. Fill them in that file (sessions started after the edit read it), or an agent proposes the values with prod_read_configure (one approval card, which also moves the open sessions on the old block).
    </p>
  );
}

function ProjectPolicyForm({ project }: { project: string }) {
  const { data: server, refetch, isLoading } = useTauriQuery<Policy>(
    "get_project_policy",
    { project },
  );
  const save = useTauriMutation<void, { project: string; policy: Policy }>(
    "set_project_policy",
  );

  const { draft, setDraft, dirty } = useServerDraft<Policy>(server ?? {});
  const queryClient = useQueryClient();

  const onSave = async () => {
    try {
      await save.mutateAsync({ project, policy: draft });
    } catch {
      return; // `save.error` renders below; no unhandled rejection
    }
    await refetch();
    await queryClient.invalidateQueries({ queryKey: ["get_project_prod_read_readiness"] });
  };

  return (
    <div className="min-h-0 flex-1 overflow-y-auto overflow-x-hidden px-5 py-5">
      <div className="mb-4 flex items-start justify-between gap-4">
        <p className="max-w-prose font-body-md text-body-md text-muted">
          Per-project overrides on top of the global policy. Empty fields
          inherit the global tier; non-empty lists / non-default toggles
          replace it. The form rewrites <code>policy.yaml</code> as clean YAML
          on save — switch to Raw YAML to preserve comments or hand-edit.
        </p>
        {dirty && (
          <Button
            type="button"
            variant="primary"
            onClick={onSave}
            disabled={save.isPending}
            className="shrink-0"
          >
            <SaveIcon />
            {save.isPending ? "Saving…" : "Save policy"}
          </Button>
        )}
      </div>
      {isLoading ? (
        <div className="h-48 animate-pulse rounded-lg border border-outline-variant bg-surface-container" />
      ) : (
        <PolicyForm value={draft} onChange={setDraft} disabled={save.isPending} />
      )}
      {save.error && (
        <p className="mt-4 rounded border border-error/40 bg-error-container/20 px-3 py-2 font-code-sm text-code-sm text-on-error-container">
          Save failed: {save.error.message}
        </p>
      )}
    </div>
  );
}

// ============================================================================
// TabStrip — horizontal tab bar at the top of the editor area
// ============================================================================

function TabStrip({
  tabs,
  activeTabIndex,
  onSelectTab,
  onCloseTab,
  dirtyTabs,
}: {
  tabs: OpenTab[];
  activeTabIndex: number;
  onSelectTab: (i: number) => void;
  onCloseTab: (i: number) => void;
  /** Tabs holding unsaved text, by `tabKey`. Until this existed the editor knew
   *  it was dirty and nothing outside it did — so the user could not see which
   *  tab still owed a save. */
  dirtyTabs: Set<string>;
}) {
  return (
    <div className="flex flex-shrink-0 flex-wrap items-center border-b border-outline-variant bg-surface-container">
      {tabs.map((t, i) => {
        const active = i === activeTabIndex;
        const path = t.kind === "file" ? t.filePath : t.folderPath;

        return (
          <div
            key={tabKey(t)}
            className={cn(
              "group flex shrink-0 items-center gap-2 border-b-2 border-r border-r-outline-variant/40 px-3 py-2",
              "font-code-sm text-code-sm transition-colors",
              // The open file carries the app's one tab accent, a 2px primary
              // underline (SubTabButton, the document pane), on top of the
              // editor's lifted background (the visual pass, S2e).
              active
                ? "border-b-primary bg-background text-on-surface"
                : "border-b-transparent text-on-surface-variant hover:bg-surface-container-high hover:text-on-surface",
            )}
          >
            <button
              type="button"
              onClick={() => onSelectTab(i)}
              title={`${t.project} — ${path || "(root)"}`}
              className="flex max-w-[200px] items-center gap-1.5"
            >
              {t.kind === "folder" ? (
                <FolderIcon className="shrink-0 text-on-surface-variant/60" />
              ) : (
                <FileIcon className="shrink-0 text-on-surface-variant/60" />
              )}
              <span className="truncate">{tabLabel(t)}</span>
              {dirtyTabs.has(tabKey(t)) && (
                <span
                  className="shrink-0 text-primary"
                  title="Unsaved changes"
                  aria-label="Unsaved changes"
                >
                  <DotIcon className="size-3" />
                </span>
              )}
            </button>
            <button
              type="button"
              onClick={(e) => {
                e.stopPropagation();
                onCloseTab(i);
              }}
              aria-label={`Close ${path || t.project}`}
              className="rounded p-0.5 text-on-surface-variant/60 transition-colors hover:bg-surface-container-highest hover:text-on-surface"
            >
              <CloseIcon />
            </button>
          </div>
        );
      })}
    </div>
  );
}

// ============================================================================
// EditorPane — file content + line-number gutter + description + footer
// ============================================================================

function EditorPane({
  tab,
  entries,
  onRefetchIndex,
  onDirtyChange,
}: {
  tab: Extract<OpenTab, { kind: "file" }>;
  entries: ClIndexEntryView[];
  onRefetchIndex: () => void;
  /** Report this pane's UNSAVED-BODY state to the tab owner, keyed by tab.
   *
   *  Keyed, not a bare bool: every open pane is mounted now, so N of these
   *  arrive and a single flag upstairs would be last-reporter-wins — a clean
   *  background pane would clear the marker on the dirty tab.
   *
   *  Distinct from the existing `onDirtyChange` further down this file, which
   *  belongs to the METADATA sub-editor. The body draft had no outward channel
   *  at all before this. */
  onDirtyChange?: (tabKey: string, dirty: boolean) => void;
}) {
  const {
    data: fileContent,
    isFetching,
    error: fileError,
    refetch,
  } = useTauriQuery<ClFileContentView>("cl_read_file", {
    project: tab.project,
    filePath: tab.filePath,
  });

  // Editable working copy. EditorArea keys EditorPane by path, so this pane
  // remounts per file; a one-shot seed handles the first load.
  const [draft, setDraft] = useState<string | null>(null);
  if (draft === null && fileContent) setDraft(fileContent.content);

  // Live-refresh the open file when it changes on disk (external edit, agent
  // write, cloud sync) — the `cl:changed` watcher event invalidates this query,
  // and we adopt the new server content ONLY when the editor is clean. A dirty
  // editor keeps the user's unsaved text (last-write-wins on save).
  // `syncedContent` is the server content the draft was last synced to.
  const syncedContent = useRef<string | null>(null);
  useEffect(() => {
    if (!fileContent) return;
    const old = syncedContent.current;
    const incoming = fileContent.content;
    if (old === null) {
      syncedContent.current = incoming; // record the baseline after the first load
      return;
    }
    if (incoming === old) return; // no external change
    syncedContent.current = incoming;
    // Clean (draft still equals the last-synced content) → adopt; dirty → keep.
    setDraft((prev) => (prev === old ? incoming : prev));
  }, [fileContent]);

  // Refuse edits that would lose data on save: a truncated read (we only hold
  // the first 1 MB) or a binary / non-UTF-8 file (content is a lossy decode,
  // so writing it back would corrupt the original bytes).
  const readOnly =
    !!fileContent && (fileContent.truncated || fileContent.binary);
  const dirty =
    !readOnly &&
    fileContent != null &&
    draft != null &&
    draft !== fileContent.content;

  // Tell the tab owner, so the strip can mark this tab and closing it can ask
  // first. `key` is this pane's identity; the callback is stable (the owner
  // builds it with `useCallback`), which matters because every open pane is
  // mounted — an inline lambda would re-run this effect in ALL of them on every
  // parent render, each calling setState upward.
  const key = tabKey(tab);
  useEffect(() => {
    onDirtyChange?.(key, dirty);
  }, [key, dirty, onDirtyChange]);
  // And on unmount (the tab really closing), stop claiming it is dirty.
  //
  // **Redundant with the report above, deliberately, and that is why neither
  // one alone can be pinned.** The reopened pane reports `false` on its own
  // first effect, so cutting THIS line leaves the reopen test green; cutting the
  // report's clearing half leaves it green too, because this fires. Only
  // removing BOTH reddens `forgets a closed tab's dirty state` — measured
  // 2026-08-16, all three ways.
  //
  // Keep both anyway: the report clears one effect-cycle AFTER the reopened pane
  // paints, so this is what closes the frame where the strip would show a marker
  // for a file the user just reopened clean. Belt and braces on a guard whose
  // failure trains the user to click through a confirm.
  useEffect(() => () => onDirtyChange?.(key, false), [key, onDirtyChange]);

  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);

  // Metadata (CL index entry) editor is collapsed by default — it's secondary
  // to the file content. The toggle lives in the header; `metadataDirty` lets
  // us badge the toggle when there are unsaved metadata edits while collapsed.
  const [showMetadata, setShowMetadata] = useState(false);
  const [metadataDirty, setMetadataDirty] = useState(false);

  const handleSave = async () => {
    if (!dirty || saving || draft == null) return;
    setSaving(true);
    setSaveError(null);
    try {
      await invoke("cl_write_file", {
        project: tab.project,
        filePath: tab.filePath,
        content: draft,
      });
      await refetch(); // resync the baseline so `dirty` clears
    } catch (e) {
      setSaveError(errorMessage(e));
    } finally {
      setSaving(false);
    }
  };

  const entry = useMemo(
    () =>
      entries.find(
        (e) => e.project_id === tab.project && e.file_path === tab.filePath,
      ) ?? null,
    [entries, tab.project, tab.filePath],
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <header className="flex flex-shrink-0 items-center justify-between gap-3 border-b border-outline-variant bg-surface-container-low px-4 py-2">
        <div className="min-w-0">
          <p className="truncate font-code-sm text-code-sm text-on-surface">
            {tab.filePath}
          </p>
          <p className="font-code-sm text-code-sm text-muted">
            {tab.project}
            {fileContent && (
              <>
                <span className="mx-2 text-on-surface-variant/60">·</span>
                {fileContent.size_bytes.toLocaleString()} bytes
                {fileContent.truncated && (
                  <>
                    <span className="mx-2 text-on-surface-variant/60">·</span>
                    <span className="text-warning">
                      truncated to 1 MB
                    </span>
                  </>
                )}
                {fileContent.binary && (
                  <>
                    <span className="mx-2 text-on-surface-variant/60">·</span>
                    <span className="text-warning">binary / non-UTF-8</span>
                  </>
                )}
              </>
            )}
          </p>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {readOnly && (
            <span
              className="rounded border border-outline-variant bg-surface-container-high px-2 py-0.5 font-label-caps text-label-caps text-on-surface-variant"
              title="Read-only: editing a truncated or non-UTF-8 file could corrupt it"
            >
              READ-ONLY
            </span>
          )}
          {dirty && (
            <Chip tone="warning" title="Unsaved edits">
              UNSAVED CHANGES
            </Chip>
          )}
          <Button
            variant="secondary"
            size="md"
            onClick={() => setShowMetadata((v) => !v)}
            title={
              showMetadata
                ? "Hide CL index metadata"
                : "Edit CL index metadata (description + tags)"
            }
          >
            {showMetadata ? "Hide metadata" : "Edit metadata"}
            {!showMetadata && metadataDirty && (
              <span
                className="h-1.5 w-1.5 rounded-full bg-warning"
                aria-label="unsaved metadata edits"
              />
            )}
          </Button>
          <Button
            type="button"
            variant="primary"
            disabled={!dirty || saving}
            onClick={handleSave}
            title={
              readOnly
                ? "Read-only file — cannot save"
                : dirty
                  ? "Save changes to disk"
                  : "No unsaved changes"
            }
          >
            <SaveIcon />
            {saving ? "Saving…" : "Save Changes"}
          </Button>
        </div>
      </header>

      {saveError && (
        <p className="flex-shrink-0 border-b border-outline-variant px-4 py-1.5 font-code-sm text-code-sm text-error">
          Save failed: {saveError}{" "}
          <Button variant="link" tone="inherit" onClick={() => setSaveError(null)}>
            dismiss
          </Button>
        </p>
      )}

      <div className="min-h-0 flex-1 overflow-hidden bg-surface-container-low">
        {isFetching && !fileContent ? (
          <p className="px-4 py-3 font-code-sm text-code-sm text-muted">
            Loading…
          </p>
        ) : fileError ? (
          <p className="px-4 py-3 font-code-sm text-code-sm text-error">
            Failed to read: {String(fileError.message ?? fileError)}
          </p>
        ) : fileContent && draft != null ? (
          <CodeView value={draft} onChange={setDraft} readOnly={readOnly} />
        ) : null}
      </div>

      {/* Kept mounted but visually hidden when collapsed, so an in-progress
          metadata edit isn't lost when the user toggles it shut. */}
      <div className={cn(!showMetadata && "hidden")}>
        <DescriptionEditor
          project={tab.project}
          filePath={tab.filePath}
          initial={entry?.description ?? ""}
          tags={entry?.tags ?? null}
          onSaved={onRefetchIndex}
          onDirtyChange={setMetadataDirty}
        />
      </div>
    </div>
  );
}

// ============================================================================
// CodeView — soft-wrapped content (no syntax highlighting in v1). No
// line-number gutter: per-logical-line numbers can't stay aligned once long
// lines soft-wrap, and wrapping wins — horizontal scrolling is banned
// app-wide.
// ============================================================================

function CodeView({
  value,
  onChange,
  readOnly,
}: {
  value: string;
  onChange: (v: string) => void;
  readOnly: boolean;
}) {
  return (
    <div className="flex h-full font-code-sm text-code-sm">
      <textarea
        value={value}
        onChange={(e) => onChange(e.target.value)}
        readOnly={readOnly}
        spellCheck={false}
        aria-label="File content editor"
        data-no-focus-ring
        className="h-full flex-1 resize-none overflow-y-auto overflow-x-hidden whitespace-pre-wrap break-words border-0 bg-transparent px-4 py-3 leading-relaxed text-on-surface caret-primary outline-none focus:ring-0"
      />
    </div>
  );
}

// ============================================================================
// EmptyEditor — shown when no tabs are open
// ============================================================================

function EmptyEditor() {
  return (
    <div className="flex min-h-0 flex-1 items-center justify-center bg-background">
      <div className="text-center">
        <p className="font-headline-md text-headline-md text-on-surface-variant">
          No file open
        </p>
        <p className="mt-1 font-code-sm text-code-sm text-subtle">
          Pick a file from the sidebar to open it in a tab.
        </p>
      </div>
    </div>
  );
}

// ============================================================================
// DescriptionEditor — wraps the `cl_set_description` Tauri command
// (snake_case backend; tauri-specta camelCases the IPC keys). Saves are
// idempotent — backend treats an unknown (project, file_path) as upsert.
// ============================================================================

function DescriptionEditor({
  project,
  filePath,
  initial,
  tags,
  onSaved,
  onDirtyChange,
}: {
  project: string;
  filePath: string;
  initial: string;
  tags: string | null;
  onSaved: () => void;
  onDirtyChange?: (dirty: boolean) => void;
}) {
  const seedKey = `${project}/${filePath}`;
  const [seed, setSeed] = useState(seedKey);
  const [desc, setDesc] = useState(initial);
  const [tagsStr, setTagsStr] = useState(tags ?? "");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (seed !== seedKey) {
    setSeed(seedKey);
    setDesc(initial);
    setTagsStr(tags ?? "");
    setError(null);
  }

  const initialTagsStr = tags ?? "";
  const dirty = desc !== initial || tagsStr !== initialTagsStr;
  useEffect(() => {
    onDirtyChange?.(dirty);
  }, [dirty, onDirtyChange]);

  const handleSave = async () => {
    if (!dirty || saving) return;
    setSaving(true);
    setError(null);
    try {
      await invoke("cl_set_description", {
        project,
        filePath,
        description: desc,
        tags: tagsStr.trim() ? tagsStr.trim() : null,
      });
      onSaved();
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="flex-shrink-0 border-t border-outline-variant bg-surface-container px-4 py-3">
      <p className="mb-2 font-label-caps text-label-caps text-on-surface-variant/70">
        Metadata · CL index entry
      </p>
      <label className="block">
        <span className="mb-1 block font-label-caps text-label-caps text-on-surface-variant">
          Description
        </span>
        <textarea
          rows={2}
          value={desc}
          onChange={(e) => setDesc(e.target.value)}
          placeholder="One-line description shown in the CL index."
          className="w-full resize-y rounded border border-outline-variant bg-surface-container-lowest px-2 py-1 font-code-sm text-code-sm text-on-surface placeholder:text-on-surface-variant focus:border-primary focus:outline-none focus:ring-1 focus:ring-primary"
        />
      </label>
      <label className="mt-3 block">
        <span className="mb-1 block font-label-caps text-label-caps text-on-surface-variant">
          Tags
        </span>
        <input
          type="text"
          value={tagsStr}
          onChange={(e) => setTagsStr(e.target.value)}
          placeholder="(optional, comma-separated)"
          className={fieldClass}
        />
      </label>
      {error && (
        <p className="mt-2 font-code-sm text-code-sm text-error">
          Save failed: {error}{" "}
          <Button variant="link" tone="inherit" onClick={() => setError(null)}>
            dismiss
          </Button>
        </p>
      )}
      <div className="mt-3 flex items-center justify-end gap-2">
        <Button
          variant="secondary"
          size="sm"
          disabled={!dirty || saving}
          onClick={() => {
            setDesc(initial);
            setTagsStr(initialTagsStr);
            setError(null);
          }}
        >
          Reset
        </Button>
        <Button
          variant="primary"
          size="sm"
          disabled={!dirty || saving}
          onClick={handleSave}
        >
          {saving ? "Saving…" : "Save metadata"}
        </Button>
      </div>
    </div>
  );
}
