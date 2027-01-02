import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { refreshDocuments, useSessionDocument, useSessionDocuments } from "../hooks/useSessionDocuments";
import { invoke } from "@tauri-apps/api/core";
import { useTauriQuery, errorMessage } from "../hooks/useInvoke";
import { PhasePillRow, type Phase } from "./PhasePill";
import { docSlugsIn, docTabTarget } from "../lib/docLinks";
import { downOf, headingOf, type DocPlace } from "../lib/docPlace";
import { CardNotes } from "./CardNotes";
import { answerReason } from "../lib/cardNotes";
import { TakenOff, useSettlements } from "./TakenOff";
import { CardConfirm, OnlyYou } from "./OnlyYou";
import { useOnlyYou } from "../relay/onlyYou";
import { isTrayItem } from "./HaltBanner";
import { useTrayStaging, stagedFor } from "../stores/trayStaging";
import { ChoicePrompt, type ChoicePromptChoice } from "./ChoicePrompt";
import { Markdown } from "./Markdown";
import { ErrorBanner } from "./ErrorBanner";
import { ConfirmDialog } from "./ConfirmDialog";
import { FileViewerDialog, fileArgsInCommand } from "./FileViewerDialog";
import { CheckIcon, PlusIcon, TrashIcon, WarnIcon } from "./icons";
import { Button } from "./ui/Button";
import { cn } from "../lib/cn";
import { appendedPart } from "../lib/appendedPart";
import { formatRelative, formatShort, formatTimestamp, parseUtcMs } from "../lib/time";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { Skeleton } from "./ui/Skeleton";
import type {
  SessionDocumentSummary,
  SessionDocumentView,
  SessionTrayView,
} from "../lib/bindings";

// Relative age for stale-gate context, with an "earlier" fallback for a
// null/unparseable timestamp. Delegates to the shared, zone-safe formatRelative
// (parseUtcMs) — a bare Date.parse misreads a zone-less timestamp as local time
// (the "stale 8h" hallucination).
function relAgo(iso: string | null): string {
  return (iso ? formatRelative(iso) : "") || "earlier";
}

interface DocumentPaneProps {
  sessionId: string;
  /**
   * The session's current IPAV phase. The pane's visible tab FOLLOWS this so
   * docs don't appear to "disappear" (#3): the tab used to hardcode-default to
   * "investigate" and never sync, so once work moved to Plan/Apply/Verify the
   * Investigate tab showed empty ("No investigate documents yet") even though
   * docs existed under the active phase. The user can still click other tabs
   * to peek; the view re-follows on the next phase change.
   */
  sessionPhase?: Phase | null;
  /**
   * A counter the parent bumps to say "show the Tray now" (round 10): the
   * HaltBanner's "N questions in the tray →" pointer lives in SessionView,
   * while the tray/phase tab is this pane's local state — the pointer was a
   * button wired to nothing. Any change opens the tray; the user can click
   * back to a phase as before.
   */
  openTraySignal?: number;
  /** A live or archived document requested by name. */
  openDoc?: string | null;
  /** Which request `openDoc` is: another value shows the document again, also
   *  when it names the same one and the user has gone to another tab. */
  openDocAt?: string;
  /** Where to land in a document opened from Find in record. */
  openDocPlace?: DocPlace | null;
  /** How the custom documents are offered: a tab each (the classic pane), or
   *  one menu beside phases named in full (Relay's session page, where a dozen
   *  documents took seven rows of tabs). */
  documents?: "tabs" | "menu";
  /** Open once, after the first read, on the newest document, whatever its
   *  phase (Relay's session page, which draws the open cards itself), and on
   *  the part of it appended last; every document that was appended to leads
   *  there with a button. A document or the Tray asked for by the parent, or a
   *  tab the user picked meanwhile, keeps first place, and nothing that arrives
   *  later moves the user. */
  openNewest?: boolean;
  /** When the session last said something. With `openNewest`: one that went on
   *  long after its newest document says so over it. */
  lastSaidAt?: string | null;
}

/** How long a session goes on past its newest document before that is said. */
const GONE_ON_MS = 60 * 60_000;

export const DocumentPane = memo(function DocumentPane({
  sessionId,
  sessionPhase,
  openTraySignal,
  openDoc = null,
  openDocAt,
  openDocPlace = null,
  documents = "tabs",
  openNewest = false,
  lastSaidAt = null,
}: DocumentPaneProps) {
  const menu = documents === "menu";
  const settled = useSettlements().filter((d) => d.session_id === sessionId);
  // `openNewest`: something on this pane was asked for by name, by the parent
  // or by the user, or chosen below. From then on the phase no longer moves it.
  const chosen = useRef(false);
  const [activePhase, setActivePhase] = useState<Phase>(
    sessionPhase ?? "investigate",
  );
  // The Tray tab sits before I/P/A/V and is phase-independent: it's the
  // session's inbox of parked QUESTIONS, answered inline (rc3 D35: approvals
  // take the input box, a halt shows above it — neither is a tray row). A
  // phase transition updates the underlying phase but does NOT yank the user
  // off the Tray.
  const [showTray, setShowTray] = useState(false);
  // A CUSTOM document's slug when one of its tabs is selected (round 11 — the
  // user's ideas.md): an untagged doc is not scratch, it is a document the
  // IPAV set does not cover (a task checklist, an issue write-up), and it gets
  // its own tab beside I/P/A/V, named by its slug. Null = a phase (or the
  // Tray) is showing.
  const [customSlug, setCustomSlug] = useState<string | null>(openDoc);
  useEffect(() => {
    if (openDoc) {
      chosen.current = true;
      setCustomSlug(openDoc);
      setShowTray(false);
    }
  }, [openDoc, openDocAt]);
  // The parent's "open the tray" signal (the HaltBanner pointer).
  useEffect(() => {
    if (openTraySignal) {
      chosen.current = true;
      setShowTray(true);
      setCustomSlug(null);
    }
  }, [openTraySignal]);

  // Follow the session's phase whenever it changes (the fix for #3). Firing
  // only on sessionPhase change means a manual tab click still sticks until
  // the next phase transition, so the user can freely peek at other phases.
  useEffect(() => {
    if (sessionPhase && !(openNewest && chosen.current)) setActivePhase(sessionPhase);
  }, [sessionPhase, openNewest]);

  // Tabs need only live names and metadata. Each visible article reads its own text.
  const {
    data: allDocs = [],
    error: docsError,
    isLoading: docsLoading,
    isFetching: docsFetching,
    isSuccess: docsRead,
  } = useSessionDocuments(sessionId);
  const liveCustomDocs = useMemo(
    () =>
      allDocs
        .filter((d) => d.phase == null)
        .sort((a, b) => a.created_at.localeCompare(b.created_at)),
    [allDocs],
  );
  // Freeze the version on Edit, before a refresh or the first keystroke.
  // Keep the keyed editor mounted when a refresh removes its tab. The
  // textarea still owns the draft. Leaving this tab ends the edit as usual.
  const [dirtyDoc, setDirtyDoc] = useState<SessionDocumentView | null>(null);
  const editingHere = dirtyDoc?.session_id === sessionId && dirtyDoc.slug === customSlug && !showTray;
  useEffect(() => {
    if (!editingHere && dirtyDoc) setDirtyDoc(null);
  }, [editingHere, dirtyDoc]);
  const putAway = editingHere && !liveCustomDocs.some((d) => d.slug === customSlug);
  const archive = customSlug && isArchivedVersion(customSlug) ? customSlug : null;
  const customDocs = useMemo(
    () => putAway && dirtyDoc ? [...liveCustomDocs, dirtyDoc] : liveCustomDocs,
    [liveCustomDocs, putAway, dirtyDoc],
  );
  const customDoc = useMemo(
    () =>
      customSlug ? (customDocs.find((d) => d.slug === customSlug) ?? null) : null,
    [customDocs, customSlug],
  );
  // Stable ref across unrelated re-renders (the Tray toggle) so the
  // memoized <Markdown> children below aren't needlessly reconciled (O7).
  const request = JSON.stringify([sessionId, openDoc, openDocAt]);
  // `openNewest`: the document asked for stands first in its phase, where the
  // others would push a reviewer's notes out of sight, until the user picks a
  // tab. Judged while drawing: Find's place is sought in the same drawing.
  const [named, setNamed] = useState<{ during: string; slug: string | null } | null>(null);
  const firstDoc = !openNewest ? null : named?.during === request ? named.slug : openDoc;
  const activeDocs = useMemo(() => {
    const docs = allDocs.filter((d) => d.phase === activePhase);
    return firstDoc === null ? docs : docs.sort((a, b) => Number(b.slug === firstDoc) - Number(a.slug === firstDoc));
  }, [allDocs, activePhase, firstDoc]);

  // The user's own hand on CUSTOM documents (round 12 — the user's ideas.md:
  // custom session documents are editable, deletable and creatable by the
  // user; the I/P/A/V documents stay the participants'). `session_doc_save`
  // / `session_doc_delete` refuse phase docs and reserved names; the error
  // text is shown inline. The backend emits `session:doc_changed` on every
  // write, and the query is invalidated here too so the pane moves at once.
  const queryClient = useQueryClient();
  const refreshDocs = () => refreshDocuments(queryClient, sessionId);
  const [creating, setCreating] = useState(false);
  const [newSlug, setNewSlug] = useState("");
  const [docError, setDocError] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<SessionDocumentView | null>(null);
  useEffect(() => setDeleteTarget(null), [sessionId]);
  const [notice, setNotice] = useState<{ sessionId: string; slug: string; text: string; archive: string } | null>(null);
  const save = async (slug: string, body: string, base: SessionDocumentView | null) => {
    const opened = base && [base.id, base.updated_at, base.body];
    const kept = await invoke<[string, string | null, string] | null>("session_doc_save", { sessionId, slug, body, opened });
    setNotice(kept?.length ? { sessionId, slug, archive: kept[0],
      text: `Written again${kept[1] ? " by " + kept[1] : ""} at ${formatShort(kept[2])}. That version is kept as ${kept[0]}.`,
    } : null);
  };
  const createDoc = async () => {
    const slug = newSlug.trim();
    if (!slug) return;
    setDocError(null);
    try {
      await save(slug, "", null);
      setCreating(false);
      setNewSlug("");
      setShowTray(false);
      setCustomSlug(slug);
      void refreshDocs();
    } catch (e) {
      setDocError(errorMessage(e));
    }
  };
  const saveDoc = async (slug: string, body: string) => {
    setDocError(null);
    try {
      await save(slug, body, dirtyDoc);
      void refreshDocs();
      return true;
    } catch (e) {
      setDocError(errorMessage(e));
      return false;
    }
  };
  const deleteDoc = async (doc: SessionDocumentView) => {
    const { slug } = doc;
    setDeleteTarget(null);
    setDocError(null);
    try {
      await invoke("session_doc_delete", { sessionId: doc.session_id, slug, opened: [doc.id, doc.updated_at, doc.body] });
      setCustomSlug((selected) => selected === slug ? null : selected);
    } catch (e) {
      setDocError(errorMessage(e));
    } finally {
      void refreshDocuments(queryClient, doc.session_id);
    }
  };

  // Pending count for the Tray pill badge — shows even on the I/P/A/V tabs so
  // accumulated input is visible without opening the Tray. Shares the
  // list_session_tray cache with TrayList (same query key); GlobalEventSync
  // invalidates it event-driven, so the badge updates live.
  const { data: trayEntries = [] } = useTauriQuery<SessionTrayView[]>(
    "list_session_tray",
    { sessionId },
  );
  // rc3 D35: the tray holds QUESTIONS. A halt is a declared state (the
  // banner); an approval is the gate. Counting either here is how a badge said
  // "one item on tray" over a tray with nothing in it.
  const pendingTrayCount = useMemo(
    () =>
      trayEntries.filter((e) => e.status === "pending" && isTrayItem(e)).length,
    [trayEntries],
  );

  // `openNewest`: the one choice, when the read has answered. One that failed
  // says nothing of what there is.
  const [placed, setPlaced] = useState(false);
  const [landed, setLanded] = useState<number | null>(null);
  // Once one is asked for by name, no other lands: taken back before anything
  // is drawn, or the newest would scroll to itself beside the one asked for.
  if (landed !== null && firstDoc !== null) setLanded(null);
  useEffect(() => {
    if (!openNewest || placed || docsFetching || !docsRead) return;
    setPlaced(true);
    if (chosen.current) return;
    const newest = newestDoc(allDocs);
    if (!newest) return;
    chosen.current = true;
    setLanded(newest.id);
    if (newest.phase) setActivePhase(newest.phase as Phase);
    else setCustomSlug(newest.slug);
  }, [openNewest, placed, docsFetching, docsRead, allDocs]);
  const scroller = useRef<HTMLDivElement>(null);
  const soughtAt = useRef<string | null>(null);
  const target = openDoc && customSlug === openDoc ? docTabTarget(openDoc, allDocs) : null;
  const linkedPhase = target && "phase" in target ? target.phase as Phase : null;
  useLayoutEffect(() => {
    if (linkedPhase) {
      setCustomSlug(null);
      setActivePhase(linkedPhase);
    }
  }, [linkedPhase, request]);

  // Find can land before the body or the article above it. Once a sibling
  // shows an error its layout is ready, too.
  const placeHit = () => {
    if (!openDoc || !openDocPlace || soughtAt.current === request || !scroller.current) return;
    for (const slot of scroller.current.querySelectorAll<HTMLElement>("[data-doc-slot]")) {
      if (slot.hasAttribute("data-waiting")) return;
      if (slot.dataset.docSlot !== openDoc) continue;
      const article = slot.querySelector("article");
      if (!article) return;
      toPlace(article, openDocPlace);
      soughtAt.current = request;
      return;
    }
  };
  useLayoutEffect(placeHit);
  // A second hit in this phase already has its articles and scroll position.
  const choosing = (linkedPhase && linkedPhase !== activePhase)
    || (openNewest && !placed && !chosen.current && !docsError && !openDoc);

  /** What an article gets under `openNewest`. */
  const newestOf = (doc: { id: number }) => (openNewest ? { land: doc.id === landed } : undefined);
  // The document it opened on, while that is in view and the newest still, and
  // the session has gone on since it was written.
  const newest = landed === null ? null : newestDoc(allDocs);
  const left =
    newest?.id === landed && !showTray && lastSaidAt
      ? (customDoc ? [customDoc] : activeDocs).find(
          (d) => d.id === landed && parseUtcMs(lastSaidAt) - parseUtcMs(d.updated_at) > GONE_ON_MS,
        )
      : undefined;

  return (
    <div className="flex h-full min-w-0 flex-col bg-surface-container-lowest/50">
      {/* The whole tab row WRAPS onto a second line — the Tray, the phase
          pills and the custom documents alike — and nothing in it scrolls
          sideways. The custom segment was once the app's one sanctioned
          sideways scroller (the user's ideas.md, 2026-08-19: "like horizontal
          scroll on browser tabs"); the user's pick on tray 41aa6ff8 (DESIGN.md
          amendment 4, 2026-10-19) made it wrap instead, so the
          no-horizontal-scroll rule has no exceptions. Every tab here is the
          app's one underline tab (`SubTabButton`'s style). */}
      <div
        role="tablist"
        aria-label="Session documents"
        onClickCapture={() => {
          chosen.current = true;
        }}
        onChangeCapture={() => {
          chosen.current = true;
        }}
        className="flex flex-wrap items-center gap-1 border-b border-outline-variant px-3 py-2"
      >
        <TrayPill
          selected={showTray}
          onSelect={() => {
            setShowTray(true);
            setCustomSlug(null);
          }}
          count={pendingTrayCount}
          named={menu}
        />
        <span className="mx-1 h-4 w-px bg-outline-variant" aria-hidden />
        <PhasePillRow
          selected={showTray || customDoc || archive ? null : activePhase}
          onSelect={(p) => {
            setNamed({ during: request, slug: null });
            setShowTray(false);
            setCustomSlug(null);
            setActivePhase(p);
          }}
          named={menu}
        />
        {!menu && <span className="mx-1 h-4 w-px bg-outline-variant" aria-hidden />}
        {/* The custom documents are tabs OF THE ROW (`contents`: the strip
            draws no box of its own), so they wrap across the whole pane like
            the Tray and phase tabs before them; the "+" stays last. A box of
            its own, flex-1 beside the phase tabs, wrapped them into a narrow
            column instead (seen in the rig with nine documents). */}
        <div className="contents" data-testid="custom-doc-strip">
          {menu ? (
            <CustomDocMenu
              docs={customDocs}
              selected={showTray ? null : (customDoc?.slug ?? null)}
              onSelect={(slug) => {
                setShowTray(false);
                setCustomSlug(slug);
              }}
            />
          ) : (
            customDocs.map((d) => (
              <CustomDocPill
                key={d.id}
                slug={d.slug}
                actionItem={d.kind === "user_action"}
                selected={!showTray && customDoc?.slug === d.slug}
                onSelect={() => {
                  setShowTray(false);
                  setCustomSlug(d.slug);
                }}
              />
            ))
          )}
          <button
            type="button"
            onClick={() => {
              setCreating((c) => !c);
              setDocError(null);
            }}
            title="New custom document"
            aria-label="New custom document"
            className="inline-flex shrink-0 items-center rounded border border-dashed border-outline-variant p-1 text-on-surface-variant transition-colors hover:text-on-surface"
          >
            <PlusIcon />
          </button>
        </div>
      </div>
      <TakenOff
        key={sessionId}
        rows={settled}
        above={customDocs.map((d) => d.id).join(" ")}
        openDoc={(slug) => {
          setShowTray(false);
          setCustomSlug(slug);
        }}
      />
      {creating && (
        <form
          className="flex items-center gap-2 border-b border-outline-variant px-3 py-2"
          onSubmit={(e) => {
            e.preventDefault();
            void createDoc();
          }}
        >
          <input
            autoFocus
            value={newSlug}
            onChange={(e) => setNewSlug(e.target.value)}
            placeholder="document name"
            aria-label="New document name"
            className="min-w-0 flex-1 rounded border border-outline-variant bg-surface-container px-2 py-1 font-code-sm text-code-sm text-on-surface"
          />
          <Button type="submit" size="sm" disabled={!newSlug.trim()}>
            Create
          </Button>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            onClick={() => {
              setCreating(false);
              setNewSlug("");
              setDocError(null);
            }}
          >
            Cancel
          </Button>
        </form>
      )}
      {!showTray && notice?.sessionId === sessionId && notice.slug === customDoc?.slug && (
        <p role="status" className="break-words px-4 py-2 text-on-surface">
          {notice.text}{" "}
          {!editingHere && (
            <button type="button" className="underline" onClick={() => setCustomSlug(notice.archive)}>
              Read archived version
            </button>
          )}
        </p>
      )}
      {!showTray && customSlug && customSlug === openDoc && !archive && !customDoc && !target && docsRead && !docsFetching && (
        <p role="status" className="break-words px-4 py-2">Document “{customSlug}” was not found.</p>
      )}
      {docError && (
        <div className="px-3 pt-2">
          <ErrorBanner
            label="Document"
            message={docError}
            onDismiss={() => setDocError(null)}
          />
        </div>
      )}
      {left && (
        <p className="border-b border-outline-variant px-4 py-2 font-code-sm text-code-sm text-on-surface-variant">
          {/* Not "the newest": a handoff that was passed over can be newer. */}
          This document was written {formatRelative(left.updated_at)}; the session has gone on since.
        </p>
      )}
      {/* min-w-0: without it a flex item's `min-width:auto` refuses to shrink
          below its content, so a long gated command pushes the pane wider than
          its parent and overflow-x-hidden clips it out of reach.
          key: another tab starts at its own top, not as far down as the one
          left was read, and so does another document asked for in one phase. */}
      <div
        key={showTray ? "tray" : archive ?? (customDoc ? `doc:${customDoc.slug}` : `${activePhase} ${firstDoc ?? ""}`)}
        ref={scroller}
        data-doc-scroller
        className="min-h-0 min-w-0 flex-1 overflow-y-auto overflow-x-hidden px-4 py-3"
      >
        {showTray ? (
          <TrayList
            sessionId={sessionId}
            // Feedback #79: a question that names a session doc in backticks
            // links to that doc's tab — a phase doc's or a custom one's.
            docSlugs={allDocs.map((d) => d.slug)}
            onOpenDoc={(slug) => {
              // A phase-tagged doc (the phase doc or the reviewer's notes)
              // lives in its phase's tab; only an untagged one is a custom tab
              // (EYES 13f5caad: `plan-eyes` sent to the custom tab was blank).
              const target = docTabTarget(slug, allDocs);
              if (!target) return;
              setNamed({ during: request, slug });
              setShowTray(false);
              if ("phase" in target) {
                setCustomSlug(null);
                setActivePhase(target.phase as Phase);
              } else {
                setCustomSlug(target.custom);
              }
            }}
          />
        ) : archive ? (
          <ReadArticle key={request + archive} sessionId={sessionId} slug={archive} onLayout={placeHit} />
        ) : choosing ? null : customDoc ? (
          <ReadArticle
            key={JSON.stringify([sessionId, customDoc.slug])}
            sessionId={sessionId}
            slug={customDoc.slug}
            summary={"bytes" in customDoc ? customDoc : undefined}
            base={editingHere ? dirtyDoc : null}
            onLayout={placeHit}
            newest={newestOf(customDoc)}
            putAway={putAway}
            onDirty={(dirty) => setDirtyDoc((previous) => {
              if (dirty) return dirty;
              return previous?.session_id === sessionId && previous.slug === customDoc.slug
                ? null : previous;
            })}
            onSave={(body) => saveDoc(customDoc.slug, body)}
            onDelete={setDeleteTarget}
          />
        ) : (
          <>
            {activeDocs.length === 0 ? (
              docsError ? (
                <p className="font-code-sm text-code-sm text-on-error-container">
                  Couldn't load {activePhase} documents: {docsError.message}
                </p>
              ) : docsLoading ? (
                <Skeleton
                  className="space-y-2"
                  rowClassName="h-4 rounded bg-surface-container"
                />
              ) : (
                <p className="font-code-sm text-code-sm text-muted">
                  No {activePhase} documents yet.
                </p>
              )
            ) : (
              activeDocs.map((doc) => (
                <ReadArticle key={doc.slug} sessionId={sessionId} slug={doc.slug} summary={doc}
                  onLayout={placeHit} newest={newestOf(doc)} />
              ))
            )}
          </>
        )}
      </div>
      <ConfirmDialog
        open={deleteTarget?.session_id === sessionId}
        title="Delete this document?"
        message={
          <>
            <span className="font-semibold">{deleteTarget?.slug}</span> is a custom
            document of this session. Deleting it cannot be undone.
          </>
        }
        confirmLabel="Delete"
        confirmVariant="danger"
        onConfirm={() => {
          if (deleteTarget?.session_id === sessionId) void deleteDoc(deleteTarget);
        }}
        onCancel={() => setDeleteTarget(null)}
      />
    </div>
  );
});

/** A phase-doc REPLACE archives the previous body as `<slug>@<n>` (see
 *  `storage/session_docs.rs::replace_document_if_current`) — untagged, and history
 *  rather than a document of its own. */
export function isArchivedVersion(slug: string): boolean {
  return /@\d+$/.test(slug);
}

/** The document written last. A participant's handoff is its note to itself, and
 *  often the newest: it is passed over. */
function newestDoc(docs: SessionDocumentSummary[]): SessionDocumentSummary | null {
  return docs
    .filter((d) => !d.slug.startsWith("handoff-"))
    .reduce<SessionDocumentSummary | null>((a, d) => (a && a.updated_at >= d.updated_at ? a : d), null);
}

/** Scrolls the pane so that `el` stands at its top. */
function toTop(el: HTMLElement | null) {
  const pane = el?.closest("[data-doc-scroller]");
  if (el && pane) pane.scrollTop += el.getBoundingClientRect().top - pane.getBoundingClientRect().top;
}

/** Scrolls the pane to a place in the document drawn in `article`. */
function toPlace(article: HTMLElement | undefined, place: DocPlace) {
  if (!article) return;
  const { top, height } = article.getBoundingClientRect();
  const headings = [...article.querySelectorAll<HTMLElement>("h1, h2, h3, h4, h5, h6")].filter((h) => !h.closest("header"));
  const found = headingOf(
    place,
    headings.map((h) => ({ text: h.textContent ?? "", down: (h.getBoundingClientRect().top - top) / Math.max(1, height) })),
  );
  toTop(found === null ? article : headings[found]!);
  const pane = article.closest("[data-doc-scroller]");
  if (found === null && pane) pane.scrollTop += downOf(place) * height;
}

function ReadArticle({
  sessionId, slug, summary, base, onLayout, ...props
}: Omit<React.ComponentProps<typeof DocArticle>, "doc"> & {
  sessionId: string;
  slug: string;
  summary?: SessionDocumentSummary;
  base?: SessionDocumentView | null;
  onLayout: () => void;
}) {
  const read = useSessionDocument(sessionId, props.putAway ? null : slug, summary);
  const doc = read.doc ?? base;
  useLayoutEffect(onLayout);
  return (
    <div data-doc-slot={slug} data-waiting={read.pending ? "" : undefined}>
      {read.error && (
        <p role="alert" className="break-words">
          {read.error} <button type="button" className="underline" onClick={read.retry}>Try again</button>
        </p>
      )}
      {doc ? (
        <DocArticle doc={doc} {...props} onDelete={read.current && doc.phase == null ? props.onDelete : undefined} />
      ) : read.pending ? <p>Reading document…</p> : null}
    </div>
  );
}

/** One document — a phase doc under its phase, or a custom doc under its own
 *  tab — with its last-write time. */
function DocArticle({
  doc,
  newest,
  putAway,
  onDirty,
  onSave,
  onDelete,
}: {
  doc: SessionDocumentView;
  putAway?: boolean;
  onDirty?: (dirty: SessionDocumentView | null) => void;
  /** Under `openNewest` alone: the part appended last is drawn apart, with a
   *  button that leads to it. `land`: the pane opened on this document, and
   *  shows that part, or else the document, from its top. */
  newest?: { land: boolean };
  /** Present for a CUSTOM document only (round 12): the user may edit it. */
  onSave?: (body: string) => Promise<boolean>;
  /** Available only while the displayed custom text matches the list. */
  onDelete?: (doc: SessionDocumentView) => void;
}) {
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const [saving, setSaving] = useState(false);
  const editable = !!onSave;
  const apart = newest ? appendedPart(doc.body) : null;
  const article = useRef<HTMLElement>(null);
  const part = () => article.current?.querySelector<HTMLElement>("[data-part]") ?? null;
  const land = !!newest?.land;
  // As it comes to view: what is appended while it is read moves nobody.
  useLayoutEffect(() => {
    if (land) toTop(part() ?? article.current);
  }, [land]);
  return (
    <article className="mb-6" ref={article}>
      <header className="mb-2 flex items-center justify-between gap-2">
        <h4 className="min-w-0 truncate font-label-caps text-label-caps text-on-surface">
          {doc.slug}
        </h4>
        <div className="flex shrink-0 items-center gap-2">
          {apart && !editing && (
            <Button
              variant="secondary"
              size="sm"
              onClick={() => toTop(part())}
              title={`Go to the part appended last, ${formatTimestamp(apart.at)}`}
            >
              Newest part
            </Button>
          )}
          {editable && !editing && (
            <Button
              variant="secondary"
              size="sm"
              onClick={() => {
                setDraft(doc.body);
                onDirty?.(doc);
                setEditing(true);
              }}
              title="Edit this document"
            >
              Edit
            </Button>
          )}
          {editable && !editing && (
            <Button
              variant="secondary"
              size="icon"
              disabled={!onDelete}
              onClick={() => onDelete?.(doc)}
              title={onDelete ? "Delete this document" : "Delete is disabled until the displayed text matches the latest document list."}
              aria-label={`Delete ${doc.slug}`}
              className="hover:text-on-error-container"
            >
              <TrashIcon className="h-3 w-3" />
            </Button>
          )}
          <span
            className="font-code-sm text-code-sm text-on-surface-variant"
            title={formatTimestamp(doc.updated_at)}
          >
            {formatShort(doc.updated_at)}
          </span>
        </div>
      </header>
      {editing && onSave ? (
        <div className="flex flex-col gap-2">
          {putAway && (
            <p role="status" className="font-body-md text-body-md text-on-surface">
              This document was put away while you were editing. Save restores it under the same name. The earlier text stays in the archive.
            </p>
          )}
          <textarea
            value={draft}
            readOnly={saving}
            onChange={(e) => setDraft(e.target.value)}
            aria-label={`Edit ${doc.slug}`}
            rows={Math.min(24, Math.max(6, draft.split("\n").length + 1))}
            className="w-full resize-y rounded border border-outline-variant bg-surface-container px-2 py-1 font-code-sm text-code-sm text-on-surface"
          />
          <div className="flex items-center gap-2">
            <Button
              type="button"
              size="sm"
              disabled={saving}
              onClick={() => {
                setSaving(true);
                void onSave(draft).then((ok) => {
                  setSaving(false);
                  if (ok) {
                    setDraft("");
                    onDirty?.(null);
                    setEditing(false);
                  }
                });
              }}
            >
              {saving ? "Saving…" : "Save"}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={saving}
              onClick={() => {
                setDraft("");
                onDirty?.(null);
                setEditing(false);
              }}
            >
              Cancel
            </Button>
          </div>
        </div>
      ) : (
        <Markdown partFrom={apart?.from}>{doc.body}</Markdown>
      )}
    </article>
  );
}

/** A custom document's tab (round 11) — the same underline tab as the Tray
 *  and phase pills (`SubTabButton`'s style: a 2px bottom border in the accent
 *  when selected, no fill), labelled by the doc's slug as written (slugs are
 *  names, not keywords, so no uppercase), truncated when long with the full
 *  slug in the title. `min-w-0` lets a tab wider than its wrapping row shrink
 *  and truncate there: nothing in the row scrolls sideways any more. */
function CustomDocPill({
  slug,
  selected,
  onSelect,
  actionItem = false,
}: {
  slug: string;
  selected: boolean;
  onSelect: () => void;
  /** One of the user's action items (feedback #89): the tab says so. */
  actionItem?: boolean;
}) {
  const title = actionItem
    ? `${slug} — an action item for you: a draft to post or a step only you can take`
    : `${slug} — a custom document this session wrote`;
  return (
    <button
      type="button"
      role="tab"
      aria-selected={selected}
      onClick={onSelect}
      className={cn(
        "inline-flex min-w-0 max-w-[12rem] items-center gap-1 border-b-2 px-2 py-1 font-label-caps text-label-caps transition-colors",
        selected
          ? "border-primary text-primary"
          : "border-transparent text-on-surface-variant hover:text-on-surface",
      )}
      title={title}
    >
      {actionItem && (
        <span
          data-testid="action-item-badge"
          className="shrink-0 rounded bg-tertiary/20 px-1 font-label-caps text-label-caps text-tertiary"
        >
          FOR YOU
        </span>
      )}
      <span className="truncate">{slug}</span>
    </button>
  );
}

/** The custom documents as one menu: the ones meant for the user first, under
 *  their own heading and counted on the closed menu, since no badge shows
 *  there. Draws nothing for a session with none. */
function CustomDocMenu({
  docs,
  selected,
  onSelect,
}: {
  docs: Pick<SessionDocumentSummary, "id" | "slug" | "kind">[];
  selected: string | null;
  onSelect: (slug: string) => void;
}) {
  if (docs.length === 0) return null;
  const yours = docs.filter((d) => d.kind === "user_action");
  const others = docs.filter((d) => d.kind !== "user_action");
  const options = (list: typeof docs) =>
    list.map((d) => (
      <option key={d.id} value={d.slug}>
        {d.slug}
      </option>
    ));
  return (
    <select
      aria-label="Other documents"
      value={selected ?? ""}
      onChange={(e) => onSelect(e.target.value)}
      className={cn(
        "min-w-[11rem] max-w-[16rem] flex-1 rounded border bg-surface-container px-2 py-1 font-label-caps text-label-caps",
        selected ? "border-primary text-primary" : "border-outline-variant text-on-surface-variant",
      )}
    >
      <option value="" disabled>
        {`Other documents (${docs.length})${yours.length > 0 ? ` · ${yours.length} for you` : ""}`}
      </option>
      {yours.length > 0 && <optgroup label="For you">{options(yours)}</optgroup>}
      {yours.length > 0 ? (
        others.length > 0 && <optgroup label="Of this session">{options(others)}</optgroup>
      ) : (
        options(others)
      )}
    </select>
  );
}

// ---- Tray tab ----------------------------------------------------------

function TrayPill({
  selected,
  onSelect,
  count,
  named,
}: {
  selected: boolean;
  onSelect: () => void;
  count: number;
  /** Written as the phases named beside it are, not in capitals. */
  named: boolean;
}) {
  const hasPending = count > 0;
  return (
    <button
      type="button"
      role="tab"
      aria-selected={selected}
      onClick={onSelect}
      className={cn(
        "inline-flex items-center gap-1 border-b-2 px-2 py-1 font-label-caps text-label-caps transition-colors",
        !named && "uppercase",
        // The underline marks the SELECTED tab only (`SubTabButton`'s rule):
        // a pending tray says so with its colour, its pulse and its count.
        selected
          ? "border-primary text-primary"
          : hasPending
            ? "border-transparent text-primary animate-pulse"
            : "border-transparent text-on-surface-variant hover:text-on-surface",
      )}
      title="Session tray — questions awaiting your answer (an approval takes the input box; a halt shows above it)"
    >
      Tray
      {hasPending && (
        <span className="inline-flex min-w-[1.1rem] items-center justify-center rounded-full bg-primary px-1 font-label-caps text-label-caps text-on-primary">
          {count}
        </span>
      )}
    </button>
  );
}

// Actionable pending inbox: pending tray items for this session, answered
// inline. Resolved history is intentionally NOT shown (it's noise — the tray
// is an inbox, not an audit log). Reads the durable table so items that
// accumulated while the user was AFK (and survived a restart) still appear.
function TrayList({
  sessionId,
  docSlugs = [],
  onOpenDoc,
}: {
  sessionId: string;
  /** Every live session-doc slug, for the question → doc links (feedback #79). */
  docSlugs?: readonly string[];
  onOpenDoc?: (slug: string) => void;
}) {
  const queryClient = useQueryClient();
  // rc3 D10: a tray card is asked BY a participant, and `entry.agent` is that
  // participant's stored slug — an internal key, and on legacy rows literally
  // "brian" / "rain". The roster turns it into `ROLE · Model`; the tray was
  // named in the sweep list and was still printing the raw field.
  const { labels } = useParticipantLabels(sessionId);
  // Refreshed event-driven by GlobalEventSync (invalidates queries on the
  // session:* events) — newly-parked pending appear and answered items drop
  // without a poll or a manual tab-switch.
  const {
    data: entries = [],
    error: trayError,
    isLoading: trayLoading,
  } = useTauriQuery<SessionTrayView[]>("list_session_tray", { sessionId });
  const [resolveError, setResolveError] = useState<string | null>(null);
  // Discard = bin a card WITHOUT answering it (nothing is sent to the agent).
  // Confirmed first: a mis-click on a real approval gate is destructive — a
  // discarded push gate denies the push.
  const [discardTarget, setDiscardTarget] = useState<SessionTrayView | null>(
    null,
  );
  // Full-screen preview: either a file the gated command references, or the
  // command itself when it's too long to read inside the card.
  const [viewFile, setViewFile] = useState<{
    sessionId: string;
    path: string;
  } | null>(null);
  const [viewInline, setViewInline] = useState<{
    title: string;
    text: string;
  } | null>(null);

  const onDiscardConfirmed = (choiceId: string) => {
    setDiscardTarget(null);
    setResolveError(null);
    invoke<boolean>("discard_choice", { choiceId })
      .catch((e) => setResolveError(errorMessage(e)))
      .finally(() => {
        void queryClient.invalidateQueries({
          queryKey: ["list_session_tray", { sessionId }],
        });
      });
  };

  // The per-card resolve path is GONE (rc3 D35). Questions stage and travel
  // with the composer's Send; approvals are answered in the gate, which owns
  // the stale-confirm flow too. Discard is the one direct action left here.

  // **rc3 D35: the tray holds QUESTIONS and nothing else.** A halt is a
  // declared state — the banner above the input box; an approval is the gate,
  // which replaces the input box and halts the session. Rendering either here
  // gave one fact two surfaces, and the user's report was a badge counting a
  // halt as "one item on tray" over a tray with nothing in it.
  const pending = entries.filter((e) => e.status === "pending" && isTrayItem(e));
  const explained = entries.filter((e) => e.status === "answered" && e.answer_why && e.decided_by);
  const receipts = explained.length > 0 && (
    <details className="mt-3 font-body-md text-body-md [overflow-wrap:anywhere]">
      <summary className="cursor-pointer">Driver answers · {explained.length}</summary>
      {explained.map((row) => (
        <article key={row.choice_id} className="my-2 border-l-2 border-outline-variant pl-2">
          <strong>{row.prompt}</strong>
          <p>{row.picked_option}</p>
          <p>{answerReason(row, row.decided_by!)}</p>
        </article>
      ))}
    </details>
  );
  // rc3 D34/D35: a click STAGES the pick — always. There is no send on a
  // question; the composer's Send delivers every staged answer with the typed
  // message as ONE response. The user: "I thought I was clear on this that
  // answers will be sent in one batch. REMOVE THE SEND BUTTON ON QUESTIONS."
  const staged = useTrayStaging((s) => stagedFor(s.staged, sessionId));
  const stage = useTrayStaging((s) => s.stage);
  const unstage = useTrayStaging((s) => s.unstage);
  if (pending.length === 0) {
    if (trayError) {
      return (
        <p className="font-code-sm text-code-sm text-on-error-container">
          Couldn't load the tray: {trayError.message}
        </p>
      );
    }
    if (trayLoading) {
      return <Skeleton className="space-y-2" rowClassName="h-4 rounded bg-surface-container" />;
    }
    return (
      <>
        <p className="font-code-sm text-code-sm text-muted">
          No pending input — you're all caught up.
        </p>
        {receipts}
      </>
    );
  }
  return (
    <>
      {resolveError && (
        <ErrorBanner
          label="Couldn't submit your answer:"
          message={resolveError}
          onDismiss={() => setResolveError(null)}
          className="mb-3"
        />
      )}
      {discardTarget && (
        <CardConfirm
          key={discardTarget.choice_id}
          card={discardTarget}
          title="Discard this card?"
          message={
            <>
              <p className="mb-2">
                It's removed from your tray and <strong>nothing is sent to the
                agent</strong> — no answer, no rejection. It won't be asked again
                unless the agent re-raises it.
              </p>
              {discardTarget.command_text && (
                <p className="rounded border border-error/40 bg-error-container/20 px-2 py-1">
                  This is an approval gate. Discarding it counts as{" "}
                  <strong>not approved</strong>, so the command will not run.
                </p>
              )}
            </>
          }
          confirmLabel="Discard"
          confirmVariant="danger"
          onConfirm={() => onDiscardConfirmed(discardTarget.choice_id)}
          onCancel={() => setDiscardTarget(null)}
        />
      )}
      <FileViewerDialog
        target={viewFile}
        inlineTitle={viewInline?.title}
        inlineText={viewInline?.text}
        onClose={() => {
          setViewFile(null);
          setViewInline(null);
        }}
      />
      <ul className="space-y-3">
        {pending.map((e) => (
        <li key={e.id}>
          <TrayChoice
            entry={e}
            askedByLabel={authorLabel(e.agent, labels)}
            stagedOption={staged[e.choice_id]}
            onStage={(choiceId, picked) => stage(sessionId, choiceId, picked, !!e.user_only_reason)}
            onUnstage={() => unstage(sessionId, e.choice_id)}
            onDiscard={() => setDiscardTarget(e)}
            onViewFile={(path) => setViewFile({ sessionId, path })}
            onExpand={(title, text) => setViewInline({ title, text })}
            docLinks={docSlugsIn(e.prompt, docSlugs)}
            onOpenDoc={onOpenDoc}
          />
        </li>
        ))}
      </ul>
      {receipts}
    </>
  );
}

// One pending tray item, answered via the shared ChoicePrompt (preset options
// + mandatory "Other"). Shows the kind + who asked and, for an action_gate
// approval, the gated command above the prompt for context.
/** What a tray card's kind means to the reader (the stored values are the
 *  MCP tools' names). */
const TRAY_KIND_LABELS: Record<string, string> = {
  choice: "Question",
  request: "Approval request",
  approval: "Approval",
  close: "Close",
};

function TrayChoice({
  entry,
  askedByLabel,
  stagedOption,
  onStage,
  onUnstage,
  onDiscard,
  onViewFile,
  onExpand,
  docLinks = [],
  onOpenDoc,
}: {
  entry: SessionTrayView;
  /** Session docs the question names in backticks — one link each (feedback #79). */
  docLinks?: readonly string[];
  onOpenDoc?: (slug: string) => void;
  /** Who asked, as `ROLE · Model` — resolved by the list, which holds the
   *  roster. Never `entry.agent` itself (rc3 D10). */
  askedByLabel: string;
  /** rc3 D34: the pick staged for the next Send, if any. Staged ≠ answered —
   *  the row is still pending and the agent has seen nothing yet. */
  stagedOption?: string | undefined;
  /** Stage a pick (option click or Other text). There is no per-card send
   *  (rc3 D35) — the composer's Send delivers everything as one response. */
  onStage: (choiceId: string, picked: string) => void;
  onUnstage?: () => void;
  onDiscard: () => void;
  onViewFile: (path: string) => void;
  onExpand: (title: string, text: string) => void;
}) {
  const choice: ChoicePromptChoice = {
    choice_id: entry.choice_id,
    question: entry.prompt,
    options: entry.options,
  };
  const { own, refused } = useOnlyYou(entry);
  return (
    <div>
      <div className="mb-1 flex items-center gap-2">
        <span className="rounded bg-surface-container-high px-1.5 py-0.5 font-label-caps text-label-caps text-on-surface-variant">
          {TRAY_KIND_LABELS[entry.kind] ?? entry.kind}
        </span>
        <span className="font-code-sm text-code-sm text-on-surface-variant">
          {askedByLabel}
        </span>
        <Button
          variant="ghost"
          size="icon"
          onClick={own(onDiscard)}
          aria-label="Discard this card without answering"
          title="Discard — removes it from your tray; nothing is sent to the agent"
          className="ml-auto hover:text-error"
        >
          <TrashIcon />
        </Button>
      </div>
      {entry.command_text && (
        <div className="mb-1">
          {/* `break-words` (overflow-wrap: break-word) only breaks a token that
              can't fit a line ALONE; a long unbroken run of a command still
              overflowed and got clipped by the pane's overflow-x-hidden.
              `anywhere` breaks at any point, and max-h keeps a giant issue body
              from swallowing the card — Expand shows it in full. */}
          <pre className="max-h-48 overflow-y-auto overflow-x-hidden whitespace-pre-wrap [overflow-wrap:anywhere] rounded bg-surface-container-high px-2 py-1 font-code-sm text-code-sm text-on-surface-variant">
            {entry.command_text}
          </pre>
          {/* A gate that names a file shows only the PATH — the body being
              approved is invisible without this. */}
          <div className="mt-1 flex flex-wrap gap-1.5">
            {(() => {
              const files = fileArgsInCommand(entry.command_text ?? "");
              const shown = files.slice(0, 3);
              const dropped = files.length - shown.length;
              return (
                <>
                  {shown.map((f) => (
                    <Button
                      key={f}
                      size="sm"
                      variant="ghost"
                      onClick={() => onViewFile(f)}
                    >
                      View {f.split("/").pop()}
                    </Button>
                  ))}
                  {dropped > 0 && (
                    <span className="self-center font-code-sm text-code-sm text-on-surface-variant">
                      +{dropped} more file{dropped > 1 ? "s" : ""}
                    </span>
                  )}
                </>
              );
            })()}
            <Button
              size="sm"
              variant="ghost"
              onClick={() => onExpand("Gated command", entry.command_text ?? "")}
            >
              Expand
            </Button>
          </div>
        </div>
      )}
      {entry.stale && (
        <div className="mb-1 rounded border border-error/40 bg-error-container/20 px-2 py-1 font-body-md text-body-md text-on-error-container">
          <WarnIcon className="mr-1 inline-block size-3.5 align-middle" />
          Stale — requested {relAgo(entry.asked_at)}; the requesting agent has
          moved on. Review the command before approving (repo state may have
          changed).
        </div>
      )}
      {docLinks.length > 0 && onOpenDoc && (
        <div className="mb-1 flex flex-wrap items-center gap-1.5 font-code-sm text-code-sm text-on-surface-variant">
          <span>Named here:</span>
          {docLinks.map((slug) => (
            <Button
              key={slug}
              variant="secondary"
              size="sm"
              data-testid="tray-doc-link"
              onClick={() => onOpenDoc(slug)}
              title={`Open the session document ${slug}`}
            >
              {slug}
            </Button>
          ))}
        </div>
      )}
      <ChoicePrompt
        choice={choice}
        stagedOption={stagedOption}
        onPick={onStage}
        onOther={(choiceId, text) => {
          // Typing in Other IS the staging — no button (rc3 D35). Emptying the
          // box withdraws the custom answer.
          if (text.trim()) onStage(choiceId, text.trim());
          else onUnstage?.();
        }}
        own={own}
      />
      <OnlyYou reason={entry.user_only_reason} refused={refused} />
      <CardNotes notes={entry.notes} />
      {stagedOption !== undefined && (
        <div className="mt-1 flex items-center gap-2 font-code-sm text-code-sm text-on-surface-variant">
          <span className="rounded bg-primary/15 px-1.5 py-0.5 text-primary">
            <CheckIcon className="mr-1 inline-block size-3 align-middle" />
            staged: {stagedOption}
          </span>
          <span>sends with your message</span>
          {onUnstage && (
            <Button variant="link" tone="inherit" onClick={onUnstage}>
              undo
            </Button>
          )}
        </div>
      )}
    </div>
  );
}
