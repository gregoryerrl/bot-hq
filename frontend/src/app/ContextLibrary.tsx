import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useLocation, useSearchParams } from "react-router-dom";
import { useTauriQuery, errorMessage } from "../hooks/useInvoke";
import { useDragResize } from "../hooks/useDragResize";
import type {
  ClFolderView,
  ClIndexEntryView,
  ClRescanReportView,
  ProjectView,
} from "../lib/bindings";
import {
  baseName,
  buildTree,
  collapseKey,
  type CtxTarget,
  isInternalGlobalsPath,
  tabKey,
  tabsAfterProjectGone,
  type OpenTab,
  type TreeNode,
} from "./contextLibraryShared";
import { WorkspaceSidebar } from "./ContextLibrarySidebar";
import { EditorArea } from "./ContextLibraryEditor";
import { RegisterProjectModal } from "./ContextLibraryRegisterModal";
import { ContextManager } from "./ContextManager";
import { SubTabButton } from "../components/SubTabButton";
import { cn } from "../lib/cn";
import {
  ActionModal,
  ContextMenu,
  type ContextMenuItem,
} from "./ContextLibraryContextMenu";

// ============================================================================
// ContextLibrary — 2-pane Industrial Terminal layout. The left WorkspaceSidebar
// and the right EditorArea live in sibling files; shared types/helpers/icons in
// contextLibraryShared.
//
//   ┌────────────┬──────────────────────────────────────────┐
//   │ WORKSPACE  │ [tabs] [×] [tabs] [×]   UNSAVED  [Save]  │
//   │  + search  │ ───────────────────────────────────────  │
//   │  + filter  │   1 │ # contents of the active tab       │
//   │  + rescan  │   2 │ ...                                │
//   │  ────────  │     │                                    │
//   │  tree:     │     │ description editor (working save)  │
//   │  ▾ proj    │     │                                    │
//   │    file ←  │     │                                    │
//   └────────────┴──────────────────────────────────────────┘
//
// File-content saves go through `cl_write_file` (wired in ContextLibraryEditor);
// description saves via the existing `cl_set_description` command.
// ============================================================================

type CtxAction =
  | { mode: "newFile"; target: CtxTarget }
  | { mode: "newFolder"; target: CtxTarget }
  | { mode: "rename"; target: CtxTarget }
  | { mode: "delete"; target: CtxTarget }
  | { mode: "registerProject"; target: CtxTarget };

// Drag-resize bounds for the workspace sidebar (VS-Code-style explorer).
const SIDEBAR_MIN_PX = 180;
const SIDEBAR_MAX_PX = 480;
const SIDEBAR_DEFAULT_PX = 240;

/** A file the page's address names, and which visit named it: the same address
 *  followed again opens the file again. */
interface Addressed {
  project: string;
  filePath: string;
  visit: string;
}

function LibraryTree({ addressed, only }: { addressed: Addressed | null; only?: string }) {
  const [query, setQuery] = useState("");
  // 300ms debounce — input value updates instantly for keystroke feedback;
  // the Tauri call uses the settled value so we don't hammer the bridge.
  const [debouncedQuery, setDebouncedQuery] = useState("");
  useEffect(() => {
    const id = setTimeout(() => setDebouncedQuery(query), 300);
    return () => clearTimeout(id);
  }, [query]);

  // Resizable sidebar, same listener pattern as SessionView's chat/document
  // split but in absolute px (explorer-style). Seeded from localStorage and
  // clamped so the tree can't collapse away or swallow the editor.
  const containerRef = useRef<HTMLDivElement>(null);
  const [sidebarWidth, setSidebarWidth] = useState<number>(() => {
    const saved = Number(localStorage.getItem("bot-hq.cl.sidebarWidth"));
    return Number.isFinite(saved) &&
      saved >= SIDEBAR_MIN_PX &&
      saved <= SIDEBAR_MAX_PX
      ? saved
      : SIDEBAR_DEFAULT_PX;
  });
  const onSidebarHandleDown = useDragResize({
    containerRef,
    value: sidebarWidth,
    setValue: setSidebarWidth,
    storageKey: "bot-hq.cl.sidebarWidth",
    compute: (ev, rect) =>
      Math.min(SIDEBAR_MAX_PX, Math.max(SIDEBAR_MIN_PX, ev.clientX - rect.left)),
  });

  const [rescanning, setRescanning] = useState(false);
  const [rescanReport, setRescanReport] = useState<ClRescanReportView | null>(
    null,
  );
  // Projects whose rescan FAILED — rendered beside the report chip so a bad
  // project can't hide inside a clean-looking aggregate.
  const [rescanFailures, setRescanFailures] = useState<string[]>([]);
  const [registerOpen, setRegisterOpen] = useState(false);

  // Persist expand/collapse choices across route navigation + restarts. Keyed
  // by collapseKey(project, folderPath) — the project-root node uses "".
  const [collapsed, setCollapsed] = useState<Set<string>>(() => {
    try {
      const raw = localStorage.getItem("bot-hq.cl.collapsed");
      if (raw) return new Set(JSON.parse(raw) as string[]);
    } catch {
      // Bad JSON or localStorage disabled — fall through to empty.
    }
    return new Set();
  });
  useEffect(() => {
    try {
      localStorage.setItem("bot-hq.cl.collapsed", JSON.stringify([...collapsed]));
    } catch {
      // Storage quota or disabled — silent no-op.
    }
  }, [collapsed]);

  const {
    data: entries = [],
    isLoading,
    refetch,
  } = useTauriQuery<ClIndexEntryView[]>("cl_index_search", {
    project: null,
    query: debouncedQuery.trim() || null,
  });

  // Refreshed live via the `project:changed` event (register/unregister) plus
  // `cl:changed` (file edits) — no poll needed.
  const { data: projectRegistry, isError: projectRegistryError, refetch: refetchProjects } = useTauriQuery<
    ProjectView[]
  >("list_projects", {});
  const projects = projectRegistry ?? [];
  // What "Rescan all projects" goes by: every project with a file in the index,
  // whatever is searched for. While nothing is, it is the tree's own read.
  const { data: wholeIndex, isError: wholeIndexError, refetch: refetchWhole } = useTauriQuery<ClIndexEntryView[]>(
    "cl_index_search",
    { project: null, query: null },
    { enabled: only === undefined },
  );
  // A read that failed blocks it also while an older answer of it stands.
  const allRescanBlocked =
    only === undefined && (!projectRegistry || !wholeIndex || projectRegistryError || wholeIndexError);

  // Folder descriptions feed both the tree (so a described-but-empty folder
  // still shows) and the folder-view editor (current description lookup).
  const { data: folders = [], refetch: refetchFolders } = useTauriQuery<
    ClFolderView[]
  >("cl_folder_search", {
    project: null,
    query: debouncedQuery.trim() || null,
  });

  const byProject = useMemo(() => {
    const acc: Record<string, ClIndexEntryView[]> = {};
    for (const e of entries) {
      if (only !== undefined && e.project_id !== only) continue;
      (acc[e.project_id] = acc[e.project_id] ?? []).push(e);
    }
    for (const k of Object.keys(acc)) {
      acc[k].sort((a, b) => a.file_path.localeCompare(b.file_path));
    }
    return acc;
  }, [entries, only]);

  const byProjectFolders = useMemo(() => {
    const acc: Record<string, string[]> = {};
    for (const f of folders) {
      if (only !== undefined && f.project_id !== only) continue;
      (acc[f.project_id] = acc[f.project_id] ?? []).push(f.folder_path);
    }
    return acc;
  }, [folders, only]);

  // After register/unregister: refresh projects + index + folders so the tree,
  // the project filter, and any open folder-view all reflect the change.
  const onProjectChanged = useCallback(() => {
    refetchProjects();
    refetch();
    refetchFolders();
  }, [refetchProjects, refetch, refetchFolders]);

  // Right-click context menu + the new-file / rename / delete action modal.
  const [menu, setMenu] = useState<{
    target: CtxTarget;
    x: number;
    y: number;
  } | null>(null);
  const [action, setAction] = useState<CtxAction | null>(null);
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);

  const menuItems = (target: CtxTarget): ContextMenuItem[] => {
    // SYSTEM subtree (agent custom-instructions, custom-general-rules.md) is
    // read+update only — no create/rename/delete. The backend guard in
    // cl_rename/cl_delete_path enforces the same; this hides the menu.
    if (target.project === "_globals" && isInternalGlobalsPath(target.path)) {
      return [];
    }
    if (target.kind === "folder") {
      const items: ContextMenuItem[] = [
        {
          label: "New file",
          onSelect: () => setAction({ mode: "newFile", target }),
        },
        {
          label: "New folder",
          onSelect: () => setAction({ mode: "newFolder", target }),
        },
      ];
      // Top-level folder in GLOBAL → promote to a registered project (moves
      // the folder under projects/).
      if (
        target.project === "_globals" &&
        target.path !== "" &&
        !target.path.includes("/")
      ) {
        items.push({
          label: "Promote to project",
          onSelect: () => setAction({ mode: "registerProject", target }),
        });
      }
      // The project-root folder (and the Global category header, which
      // targets the `_globals` root) can't be renamed/deleted from here.
      if (target.path !== "") {
        items.push({
          label: "Rename",
          onSelect: () => setAction({ mode: "rename", target }),
        });
        items.push({
          label: "Delete",
          danger: true,
          onSelect: () => setAction({ mode: "delete", target }),
        });
      }
      return items;
    }
    return [
      {
        label: "Rename",
        onSelect: () => setAction({ mode: "rename", target }),
      },
      {
        label: "Delete",
        danger: true,
        onSelect: () => setAction({ mode: "delete", target }),
      },
    ];
  };

  const actionModalConfig = (a: CtxAction) => {
    const t = a.target;
    switch (a.mode) {
      case "newFile":
        return {
          title: "New file",
          inputLabel: "File name",
          confirmLabel: "Create",
        };
      case "newFolder":
        return {
          title: "New folder",
          inputLabel: "Folder name",
          confirmLabel: "Create",
        };
      case "rename":
        return {
          title: "Rename",
          inputLabel: "New name",
          initialValue: baseName(t.path),
          confirmLabel: "Rename",
        };
      case "delete":
        return {
          title: `Delete ${t.kind}`,
          message: `Delete "${baseName(t.path) || t.project}"? This permanently removes it from disk and cannot be undone.`,
          confirmLabel: "Delete",
          danger: true,
        };
      case "registerProject":
        return {
          title: "Promote to project",
          message: `Moves the existing Global folder "${t.path}" into projects/ and registers it as a Context Library project. (To register a new folder instead, use the sidebar's Register project button.)`,
          inputLabel: "Project name",
          initialValue: baseName(t.path),
          confirmLabel: "Promote",
        };
    }
  };

  const runAction = async (value: string) => {
    if (!action) return;
    const { target, mode } = action;
    setActionBusy(true);
    setActionError(null);
    try {
      if (mode === "registerProject") {
        const name = value;
        // Mirror the backend validate_project_name guard (cl.rs) exactly so the
        // UI rejects the same reserved / malformed names up front.
        if (
          name === "_globals" ||
          name === "projects" ||
          name.includes("/") ||
          name.includes("\\") ||
          name.startsWith(".")
        ) {
          setActionError(`"${name}" is a reserved or invalid project name.`);
          return;
        }
        if (projects.some((p) => p.name === name)) {
          setActionError(`A project named "${name}" already exists.`);
          return;
        }
        // Physically move the folder under projects/ — registering it in
        // place would double-index it (the `_globals` walk only skips the
        // projects/ dir itself, not arbitrary registered roots).
        await invoke("cl_rename", {
          project: "_globals",
          fromPath: target.path,
          toPath: `projects/${name}`,
        });
        try {
          await invoke("cl_register_project", {
            name,
            displayName: name,
            workingRepoPath: null,
            clPath: null,
            description: null,
          });
        } catch (e) {
          // Roll the move back so the folder doesn't vanish from the tree
          // (the `_globals` walk skips everything under projects/).
          await invoke("cl_rename", {
            project: "_globals",
            fromPath: `projects/${name}`,
            toPath: target.path,
          }).catch(() => undefined);
          throw e;
        }
        // File rows re-home on rescan (orphans auto-purge), but
        // folder-description rows don't — re-point them at the new project.
        // Fetch the FULL `_globals` folder set fresh: the view's `folders`
        // query is filtered by the sidebar's project/search state, so
        // iterating it here could silently skip descendants.
        const allGlobals = await invoke<ClFolderView[]>("cl_folder_search", {
          project: "_globals",
          query: null,
        });
        const prefix = `${target.path}/`;
        const failedDescriptions: string[] = [];
        for (const f of allGlobals) {
          if (f.folder_path !== target.path && !f.folder_path.startsWith(prefix))
            continue;
          const newPath =
            f.folder_path === target.path
              ? ""
              : f.folder_path.slice(prefix.length);
          try {
            await invoke("cl_set_folder_description", {
              project: name,
              folderPath: newPath,
              description: f.description,
              tags: f.tags,
            });
            await invoke("cl_delete_folder_description", {
              project: "_globals",
              folderPath: f.folder_path,
            });
          } catch {
            failedDescriptions.push(f.folder_path || name);
          }
        }
        await invoke("cl_rescan", { project: name });
        if (failedDescriptions.length > 0) {
          // Registration itself succeeded — surface the partial description
          // migration instead of closing as if it were clean. The rows can be
          // re-added in the folder view.
          await invoke("cl_rescan", { project: target.project });
          onProjectChanged();
          setActionError(
            `Registered, but ${failedDescriptions.length} folder description(s) did not migrate: ${failedDescriptions.join(", ")}`,
          );
          return;
        }
      } else if (mode === "newFile") {
        const fp = target.path ? `${target.path}/${value}` : value;
        await invoke("cl_create_file", { project: target.project, filePath: fp });
      } else if (mode === "newFolder") {
        const fp = target.path ? `${target.path}/${value}` : value;
        await invoke("cl_mkdir", {
          project: target.project,
          folderPath: fp,
        });
      } else if (mode === "rename") {
        const slash = target.path.lastIndexOf("/");
        const parent = slash >= 0 ? target.path.slice(0, slash) : "";
        const to = parent ? `${parent}/${value}` : value;
        await invoke("cl_rename", {
          project: target.project,
          fromPath: target.path,
          toPath: to,
        });
      } else {
        await invoke("cl_delete_path", {
          project: target.project,
          path: target.path,
        });
        if (target.kind === "folder") {
          // Best-effort: drop the deleted folder's own description row.
          try {
            await invoke("cl_delete_folder_description", {
              project: target.project,
              folderPath: target.path,
            });
          } catch {
            // non-fatal
          }
        }
      }
      await invoke("cl_rescan", { project: target.project });
      onProjectChanged();
      setAction(null);
    } catch (e) {
      setActionError(errorMessage(e));
    } finally {
      setActionBusy(false);
    }
  };

  // Multi-tab state. Opening a file that's already in `tabs` just focuses
  // its tab; otherwise a new tab is pushed and activated.
  const [tabs, setTabs] = useState<OpenTab[]>([]);
  const [activeTabIndex, setActiveTabIndex] = useState(0);
  const activeTab: OpenTab | null = tabs[activeTabIndex] ?? null;

  const openTab = useCallback(
    (tab: OpenTab) => {
      const key = tabKey(tab);
      const idx = tabs.findIndex((t) => tabKey(t) === key);
      if (idx >= 0) {
        setActiveTabIndex(idx);
      } else {
        setTabs((prev) => {
          const next = [...prev, tab];
          // Activate the freshly-pushed tab. Index is the prev length.
          setActiveTabIndex(prev.length);
          return next;
        });
      }
    },
    [tabs],
  );
  const openFile = useCallback(
    (project: string, filePath: string) =>
      openTab({ kind: "file", project, filePath }),
    [openTab],
  );
  // Once for each visit: a tab he closes stays closed.
  const openedFor = useRef<string | null>(null);
  useEffect(() => {
    if (!addressed || openedFor.current === addressed.visit) return;
    openedFor.current = addressed.visit;
    openFile(addressed.project, addressed.filePath);
  }, [addressed, openFile]);
  const openFolder = useCallback(
    (project: string, folderPath: string) =>
      openTab({ kind: "folder", project, folderPath }),
    [openTab],
  );

  const closeTab = useCallback((index: number) => {
    setTabs((prev) => {
      const next = prev.filter((_, i) => i !== index);
      setActiveTabIndex((current) => {
        if (next.length === 0) return 0;
        if (current === index) return Math.max(0, index - 1);
        if (current > index) return current - 1;
        return current;
      });
      return next;
    });
  }, []);

  // A project was deleted (no replacement) or renamed (replacement = new name).
  // Drop its open tabs, refresh the tree, and reopen the renamed root so the
  // user isn't left staring at a stale view.
  const onProjectGone = useCallback(
    (name: string, replacement?: string) => {
      setTabs((prev) => {
        const next = tabsAfterProjectGone(prev, name, replacement);
        setActiveTabIndex((cur) => Math.min(cur, Math.max(0, next.length - 1)));
        return next;
      });
      onProjectChanged();
      // No reopen on rename any more: the tabs FOLLOW the project, so the one
      // the user was looking at is still in front of them. Reopening the root
      // here would also have raced its own dedupe — `openTab` compares against
      // the `tabs` from this closure, which is the pre-retarget array.
      if (replacement) setQuery("");
    },
    [onProjectChanged, openFolder],
  );

  // All-projects rescan (the per-project form lives in the Context Manager):
  // each project's rescan is independent, so run them in parallel. Per-project
  // failures are contained so one bad project doesn't abort the rest — but
  // they're collected and surfaced, not swallowed into a clean aggregate.
  const handleRescan = async () => {
    if (rescanning || allRescanBlocked) return;
    setRescanning(true);
    setRescanReport(null);
    setRescanFailures([]);
    try {
      // The one it is kept to, also when nothing of it is indexed yet.
      const projectIds = only === undefined
        ? [...new Set([
          ...(wholeIndex ?? []).map((entry) => entry.project_id),
          ...projects.filter((project) => project.registered).map((project) => project.name),
        ])]
        : [only];
      const failures: string[] = [];
      const reports = await Promise.all(
        projectIds.map((p) =>
          invoke<ClRescanReportView>("cl_rescan", { project: p }).catch(
            (e) => {
              // eslint-disable-next-line no-console
              console.warn(`cl_rescan(${p}) failed`, e);
              failures.push(p);
              return null;
            },
          ),
        ),
      );
      setRescanFailures(failures);
      const agg: ClRescanReportView = { added: [], touched: [], orphaned: [] };
      for (const r of reports) {
        if (!r) continue;
        agg.added.push(...r.added);
        agg.touched.push(...r.touched);
        agg.orphaned.push(...r.orphaned);
      }
      setRescanReport(agg);
      refetch();
      refetchFolders();
    } finally {
      setRescanning(false);
    }
  };

  const toggle = useCallback((project: string, folderPath: string) => {
    const key = collapseKey(project, folderPath);
    setCollapsed((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }, []);

  // Stable context-menu handler for the (memoized) tree nodes. The empty-menu
  // check is a pure target predicate — it mirrors menuItems() returning [] for
  // the read-only internal globals subtree — so this needs no menuItems dep.
  const handleContextMenu = useCallback(
    (target: CtxTarget, x: number, y: number) => {
      if (target.project === "_globals" && isInternalGlobalsPath(target.path)) {
        return;
      }
      setMenu({ target, x, y });
    },
    [],
  );

  // VS-Code-style "collapse all": fold every project-root + folder node by
  // adding its collapse key. The three category sections (@cat:*) are left
  // untouched so the top-level Projects/Global/System headers stay visible —
  // only their contents collapse. Additive (keeps any existing collapsed keys).
  const handleCollapseAll = () => {
    const keys: string[] = [];
    const walk = (project: string, node: TreeNode) => {
      keys.push(collapseKey(project, node.path));
      node.folders.forEach((child) => walk(project, child));
    };
    const ids = new Set([
      ...Object.keys(byProject),
      ...Object.keys(byProjectFolders),
    ]);
    for (const id of ids) {
      walk(id, buildTree(byProject[id] ?? [], byProjectFolders[id] ?? []));
    }
    setCollapsed((prev) => new Set([...prev, ...keys]));
  };

  return (
    <div ref={containerRef} className="flex h-full bg-background">
      <WorkspaceSidebar
        width={sidebarWidth}
        query={query}
        setQuery={setQuery}
        only={only !== undefined}
        projects={only === undefined ? projects : projects.filter((p) => p.name === only)}
        byProject={byProject}
        byProjectFolders={byProjectFolders}
        isLoading={isLoading}
        rescanning={rescanning}
        rescanBlocked={allRescanBlocked || (only === undefined && projects.length + wholeIndex!.length === 0)}
        rescanUnread={
          !allRescanBlocked ? null : projectRegistryError ? "project list" : wholeIndexError ? "file index" : null
        }
        onRetryUnread={() => {
          if (projectRegistryError) void refetchProjects();
          if (wholeIndexError) void refetchWhole();
        }}
        rescanReport={rescanReport}
        rescanFailures={rescanFailures}
        onRescan={handleRescan}
        onCollapseAll={handleCollapseAll}
        collapsed={collapsed}
        onToggle={toggle}
        activeTab={activeTab}
        onOpenFile={openFile}
        onOpenFolder={openFolder}
        onRequestRegister={() => setRegisterOpen(true)}
        onContextMenu={handleContextMenu}
      />
      <div
        onMouseDown={onSidebarHandleDown}
        aria-label="Resize library tree"
        className="w-1.5 shrink-0 cursor-col-resize bg-transparent transition-colors hover:bg-primary/40"
      />
      <EditorArea
        tabs={tabs}
        activeTabIndex={activeTabIndex}
        onSelectTab={setActiveTabIndex}
        onCloseTab={closeTab}
        entries={entries}
        folders={folders}
        projects={projects}
        onRefetchIndex={refetch}
        onRefetchFolders={refetchFolders}
        onProjectChanged={onProjectChanged}
        onProjectGone={onProjectGone}
      />
      <RegisterProjectModal
        open={registerOpen}
        onClose={() => setRegisterOpen(false)}
        onRegistered={(name) => {
          // Make the result unmissable: clear any search (a fresh project was
          // previously invisible under an active filter — the "Register does
          // nothing" report) and open its root folder view.
          onProjectChanged();
          setQuery("");
          openFolder(name, "");
        }}
      />
      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          items={menuItems(menu.target)}
          onClose={() => setMenu(null)}
        />
      )}
      {action && (
        <ActionModal
          {...actionModalConfig(action)}
          busy={actionBusy}
          error={actionError}
          onConfirm={runAction}
          onClose={() => {
            setAction(null);
            setActionError(null);
          }}
        />
      )}
    </div>
  );
}

// ============================================================================
// ContextLibrary — subtab shell: "Library Tree" (file explorer + editor) |
// "Context Manager" (per-project retrieval measurement + maintenance).
// Mirrors the Settings page's lazy-mount-then-keep pattern; the pill row IS
// the page header, so neither panel repeats its label as a heading.
// ============================================================================

type ClSubTab = "tree" | "manager";

const SUBTAB_STORAGE_KEY = "bot-hq.cl.subtab";

/**
 * The file an address names (`?project=…&file=…`, from a hit of Relay's Find in
 * record): `null` for the page as it is without one. It is looked up in the
 * list the tree is drawn from, so it can only select what a click there opens.
 */
function useAddressedFile(only?: string) {
  const [params] = useSearchParams();
  const { key: visit } = useLocation();
  const project = only ?? params.get("project");
  const filePath = params.get("file");
  const named = project !== null && filePath !== null;
  const index = useTauriQuery<ClIndexEntryView[]>(
    "cl_index_search",
    { project: null, query: null },
    { enabled: named },
  );
  const there =
    named &&
    index.data?.some((e) => e.project_id === project && e.file_path === filePath);
  const file = useMemo(
    () => (there ? { project: project!, filePath: filePath!, visit } : null),
    [there, project, filePath, visit],
  );
  const missing =
    !named || there || index.isPending
      ? null
      : index.isError
        ? `The file ${filePath} of ${project} could not be looked up: ${errorMessage(index.error)}`
        : `There is no file ${filePath} of ${project} in the Library. It may have been moved, renamed or deleted.`;
  return { visit: named ? visit : null, file, missing };
}

/** `only`: one project's tree and editor by themselves, for a page that is
 *  about that project (Relay). The address's `file` is then one of its files. */
export function ContextLibrary({ only }: { only?: string }) {
  const addressed = useAddressedFile(only);
  const [tab, setTab] = useState<ClSubTab>(() => {
    if (addressed.visit || only !== undefined) return "tree";
    const saved = localStorage.getItem(SUBTAB_STORAGE_KEY);
    return saved === "manager" ? "manager" : "tree";
  });
  const [visited, setVisited] = useState<Set<ClSubTab>>(
    () => new Set<ClSubTab>([tab]),
  );
  const select = (t: ClSubTab) => {
    setTab(t);
    setVisited((v) => (v.has(t) ? v : new Set(v).add(t)));
    try {
      localStorage.setItem(SUBTAB_STORAGE_KEY, t);
    } catch {
      // Storage quota or disabled — silent no-op.
    }
  };
  // The file is in the tree. What he last chose here stays what is remembered.
  useEffect(() => {
    if (!addressed.visit) return;
    setTab("tree");
    setVisited((v) => (v.has("tree") ? v : new Set(v).add("tree")));
  }, [addressed.visit]);

  return (
    <div className="flex h-full flex-col bg-background">
      {only === undefined && <div
        role="tablist"
        aria-label="Context Library tabs"
        className="flex shrink-0 items-center gap-1 border-b border-outline-variant px-4"
      >
        <SubTabButton
          active={tab === "tree"}
          controls="cl-tab-tree"
          onClick={() => select("tree")}
        >
          Library Tree
        </SubTabButton>
        <SubTabButton
          active={tab === "manager"}
          controls="cl-tab-manager"
          onClick={() => select("manager")}
        >
          Context Manager
        </SubTabButton>
      </div>}
      {addressed.missing && (
        <p
          role="status"
          className="shrink-0 break-words border-b border-outline-variant px-4 py-2 font-body-md text-body-md text-on-surface-variant"
        >
          {addressed.missing}
        </p>
      )}
      <div className="min-h-0 flex-1">
        <div
          id="cl-tab-tree"
          role="tabpanel"
          className={cn("h-full", tab !== "tree" && "hidden")}
        >
          {visited.has("tree") && <LibraryTree addressed={addressed.file} only={only} />}
        </div>
        <div
          id="cl-tab-manager"
          role="tabpanel"
          className={cn("h-full", tab !== "manager" && "hidden")}
        >
          {visited.has("manager") && <ContextManager />}
        </div>
      </div>
    </div>
  );
}
