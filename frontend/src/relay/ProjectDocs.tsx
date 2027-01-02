import { useInfiniteQuery } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { Link, useLocation, useSearchParams } from "react-router-dom";
import { DocumentPane } from "../components/DocumentPane";
import { TakenOff, useSettlements } from "../components/TakenOff";
import type { Phase } from "../components/PhasePill";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { ProjectDocumentRow, ProjectDocumentsCursor, ProjectDocumentsPage, SessionInfo } from "../lib/bindings";
import { docPlaceIn } from "../lib/docPlace";
import { PHASE_NAMES } from "../lib/phase";
import { Fold } from "./Fold";
import { DocRows } from "./ForYouDocs";
import { Icon } from "./Pixels";
import { projectDocPath, projectPath } from "./shellSetting";
import { docsOf, type Station, type Undriven } from "./stations";
import { useKeptScroll } from "./useKeptScroll";
import { When } from "./When";
import { isWhole, useOwner, useWorkspace } from "./workspace";

const PAGE = 100;

/** Every document of a project, last written first, a page at a time. */
const useInventory = (project: string | null) =>
  useInfiniteQuery({
    queryKey: ["list_project_documents", { project }],
    initialPageParam: null as ProjectDocumentsCursor | null,
    queryFn: ({ pageParam }) => invoke<ProjectDocumentsPage>("list_project_documents", { project, before: pageParam, limit: PAGE }),
    getNextPageParam: (last) => last.next ?? undefined,
    enabled: project !== null,
    // The pages read stay, however long one of the documents is read.
    gcTime: Infinity,
  });

/** What the list is kept to, as its address says it. */
const keptTo = (only: boolean): Record<string, string> => (only ? { show: "foryou" } : {});

/** The rows of each session, in the order of its newest. */
export function bySession(rows: ProjectDocumentRow[]): ProjectDocumentRow[][] {
  const of = new Map<string, ProjectDocumentRow[]>();
  for (const r of rows) of.set(r.session_id, [...(of.get(r.session_id) ?? []), r]);
  return [...of.values()];
}

/** What a document is for the user: nothing for one that never was. */
const forUser = (r: ProjectDocumentRow) => (!r.for_you ? null : r.settled ? "For you, taken off" : r.done ? "For you, done" : "For you");

function Rows({ project, only, rows }: { project: string | null; only: boolean; rows: ProjectDocumentRow[] }) {
  return (
    <ul className="rl-docrows">
      {rows.map((r) => (
        <li key={r.id}>
          <Link className="rl-arow" data-rl-item to={projectDocPath(project, r.session_id, r.slug, keptTo(only))}>
            <span className="rl-atitle">{r.slug}</span>
            <span className="rl-anote">
              {[r.phase, forUser(r)].filter(Boolean).map((words) => `${words} · `)}
              <When at={r.updated_at} />
            </span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

/**
 * A project's documents: first what waits for the user, with its Done, then
 * every document on record by the session that wrote it, closed and archived
 * sessions and older versions too. Only names are read here; a document is read
 * when it is opened.
 */
export function ProjectDocs({ project, place, above }: { project: string | null; place: Station | Undriven; above: string }) {
  const w = useWorkspace();
  const { key } = useLocation();
  const [params, setParams] = useSearchParams();
  const only = params.get("show") === "foryou";
  const list = projectPath(project, "documents", keptTo(only));
  // What stands over the two lists is the same in both.
  const over = projectPath(project, "documents");
  const asked = Number(params.get("doc")) || null;
  const scroll = useKeptScroll(list, asked);
  // An address asks once: what it named is open then, and leaves the address,
  // so that every way back finds the list as it stood.
  const arrival = useRef("list");
  if (asked) arrival.current = key;
  useEffect(() => {
    if (asked) setParams(keptTo(only), { replace: true });
  });
  const [taken, setTaken] = useState("");
  const mine = docsOf(place, w.docs.items ?? []);
  const settled = docsOf(place, useSettlements(true));
  const titleOf = (id: string) => w.desk.sessions.find((s) => s.id === id)?.title;
  const all = useInventory(project);
  const total = all.data?.pages[0]?.total ?? 0;
  const read = all.data?.pages.flatMap((p) => p.items) ?? [];
  const rows = only ? read.filter((r) => r.for_you) : read;
  return (
    <>
      <div className="rl-span rl-queuetabs" role="group" aria-label="Which documents">
        <button type="button" aria-pressed={!only} onClick={() => setParams({}, { replace: true })}>
          All{project !== null && all.data && ` · ${total}`}
        </button>
        <button type="button" aria-pressed={only} onClick={() => setParams(keptTo(true), { replace: true })}>
          For you
        </button>
      </div>
      <div className="rl-rscroll" {...scroll}>
        <div className="rl-stationdocs">
          {/* The same in both lists, each with a place of its own under it. */}
          <div data-rl-part="in both">
            <div data-rl-part="taken off">
              <TakenOff rows={settled} above={above} list={keptTo(only)} keep={`${over} taken off`} titleOf={titleOf} onLayout={setTaken} />
            </div>
            <h3 className="rl-sect">Waiting for you{w.docs.items && ` · ${mine.length}`}</h3>
            {w.docs.isError && (
              <p role="alert" className="rl-alert">
                The documents for you could not all be read.
              </p>
            )}
            {mine.length === 0 && (
              <p className="rl-empty">{isWhole(w) ? "No open FOR YOU documents." : w.reading ? "Reading the documents…" : "Not fully read."}</p>
            )}
            <DocRows key={arrival.current} place={list} list={keptTo(only)} keep={`${over} read in place`} items={mine} done={false} undo opened={asked} above={[above, taken, w.docs.isError].join(" ")} />
          </div>
          {project === null ? (
            <p className="rl-note">A document that is not for you stands on its session&apos;s page: no list holds those of sessions without a project.</p>
          ) : (
            <div data-rl-list>
              <h3 className="rl-sect">
                {!only ? "Every document" : all.data && !all.hasNextPage ? `Every document for you · ${rows.length}` : "Documents for you"}
              </h3>
              {all.isPending && <p className="rl-empty">Reading the list…</p>}
              {all.isError && (
                <p role="alert" className="rl-alert">
                  The list could not be read{read.length > 0 && " to its end"}: {errorMessage(all.error)}{" "}
                  <button type="button" className="rl-soft" onClick={() => void (read.length > 0 ? all.fetchNextPage() : all.refetch())}>
                    Try again
                  </button>
                </p>
              )}
              {all.data && rows.length === 0 && !all.hasNextPage && <p className="rl-empty">None.</p>}
              {bySession(rows).map((of) => {
                const old = of.filter((r) => r.archived_version);
                const live = of.filter((r) => !r.archived_version);
                const [{ session_id, session_title, session_closed, session_archived }] = of;
                return (
                  <section key={session_id} className="rl-docgroup" aria-label={`Documents of ${session_title}`}>
                    <h4>
                      {session_title || "Untitled session"}
                      {session_closed && <span className="rl-achip">Closed</span>}
                      {session_archived && <span className="rl-achip">Archived</span>}
                    </h4>
                    <Rows {...{ project, only }} rows={live} />
                    {old.length > 0 && (
                      <Fold
                        key={list}
                        name="History"
                        holds={`${old.length} older version${old.length === 1 ? "" : "s"}`}
                        label={`Older versions in ${session_title}`}
                        keep={`${list} history ${session_id}`}
                      >
                        <Rows {...{ project, only }} rows={old} />
                      </Fold>
                    )}
                  </section>
                );
              })}
              {all.hasNextPage && (
                <p className="rl-note">
                  {/* How many of all are for the user is known once all are read. */}
                  {only
                    ? `${rows.length || "None"} for you among the newest ${read.length} of ${total} documents.`
                    : `The newest ${read.length} of ${total} are listed.`}{" "}
                  <button type="button" className="rl-soft" disabled={all.isFetchingNextPage} onClick={() => void all.fetchNextPage()}>
                    {all.isFetchingNextPage ? "Reading…" : only ? "Look further back" : "Older documents"}
                  </button>
                </p>
              )}
            </div>
          )}
        </div>
      </div>
    </>
  );
}

/** One document over the page's whole width, read and edited as on its
 *  session's page, by its session and its name there. */
export function ProjectDoc({ project, session, slug }: { project: string | null; session: string; slug: string }) {
  const { key, state, search } = useLocation();
  const only = new URLSearchParams(search).get("show") === "foryou";
  const { owner, failed, retry } = useOwner(session);
  const label = useWorkspace().registry.projects.find((p) => p.name === owner)?.label ?? "no project";
  const of = useTauriQuery<SessionInfo | null>("get_session", { sessionId: session });
  const { data: phase } = useTauriQuery<string | null>("get_session_phase", { sessionId: session });
  return (
    <section className="rl-full" aria-label={`Document ${slug}`}>
      <p className="rl-note">
        <Link className="rl-backlink" to={projectPath(project, "documents", keptTo(only))}>
          <Icon name="back" /> Back to the documents
        </Link>{" "}
        of {of.data?.title || session}
        {of.data?.closed_at && " · closed"}
      </p>
      {/* An address can name any session: nothing of another project's is read or edited here. */}
      {owner === project ? (
        <div className="rl-fullbody rl-hosted rl-skin">
          <DocumentPane
            key={session}
            sessionId={session}
            sessionPhase={PHASE_NAMES.find((p) => p === phase?.toLowerCase()) as Phase | undefined}
            openDoc={slug}
            openDocAt={key}
            openDocPlace={docPlaceIn(state)}
            documents="menu"
            openNewest
          />
        </div>
      ) : owner !== undefined ? (
        <p className="rl-empty" role="status">
          This document belongs to {label}. <Link to={projectDocPath(owner, session, slug)}>Open it there</Link>
        </p>
      ) : failed ? (
        <p role="alert" className="rl-alert">
          Which project this document belongs to could not be read.{" "}
          <button type="button" className="rl-soft" onClick={retry}>
            Try again
          </button>
        </p>
      ) : (
        <p className="rl-empty">Reading whose document this is…</p>
      )}
    </section>
  );
}
