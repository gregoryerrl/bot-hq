import { useRef, type ReactNode } from "react";
import { Link, Navigate, useLocation } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { SessionDocumentView } from "../lib/bindings";
import { projectOfDriver } from "./projectContract";
import { askedOf, searchFor, type Asked } from "./resolve";
import { projectDocPath, projectPath, relayDocPath, relaySessionPath, RELAY_BASE } from "./shellSetting";
import { useWorkspace } from "./workspace";

/**
 * Finds the one destination of an address that names a thing by its id, before
 * any page is drawn for it: a project's Driver is its project's, so no second
 * conversation with it is ever drawn. Any other address is `children`'s.
 */
export function Resolving({ children }: { children: ReactNode }) {
  const { pathname, search } = useLocation();
  const asked = askedOf(pathname, search);
  const { registry } = useWorkspace();
  if (!asked) return children;
  if (asked.kind === "document") return <OfDocument key={asked.id} id={asked.id} />;
  if (asked.kind === "card") return <OfCard key={asked.id} id={asked.id} />;
  // Until the registry has answered, a session could be a Driver.
  if (!registry.read.data) return <Unknown what="whose session this is" failed={registry.read.isError} retry={() => void registry.read.refetch()} />;
  const project = projectOfDriver(registry.projects, asked.id);
  if (project !== undefined) return <To path={ofDriver(asked, project)} />;
  return asked.kind === "radio" ? <To path={relaySessionPath(asked.id)} /> : children;
}

const ofDriver = (asked: Extract<Asked, { kind: "session" | "radio" }>, project: string) =>
  asked.kind === "radio" ? projectPath(project, asked.section) : asked.doc ? projectDocPath(project, asked.id, asked.doc) : projectPath(project);

/** Takes the place of the address that asked, so that Back does not ask again.
 *  What else the address and its visit carried goes along. */
function To({ path, late = false }: { path: string; late?: boolean }) {
  const { search, hash, state } = useLocation();
  const [to, add = ""] = path.split("?");
  return (
    <Navigate
      replace
      to={{ pathname: to, search: searchFor(search, Object.fromEntries(new URLSearchParams(add))), hash }}
      state={late ? { ...(state as object | null), late } : state}
    />
  );
}

/** It is not found yet, or its read failed: said, with a way back. */
function Unknown({ what, failed, retry }: { what: string; failed: boolean; retry: () => void }) {
  return (
    <div className="rl-project rl-nowhere">
      {failed ? (
        <p role="alert" className="rl-alert">
          Could not read {what}.{" "}
          <button type="button" className="rl-soft" onClick={retry}>
            Try again
          </button>
        </p>
      ) : (
        <p className="rl-empty">Reading {what}…</p>
      )}
      <Link className="rl-backlink" to={RELAY_BASE}>
        To the Desk
      </Link>
    </div>
  );
}

function Gone({ children }: { children: ReactNode }) {
  return (
    <div className="rl-project rl-nowhere">
      <p role="alert" className="rl-alert">
        {children}
      </p>
      <Link className="rl-backlink" to={RELAY_BASE}>
        To the Desk
      </Link>
    </div>
  );
}

function OfCard({ id }: { id: string }) {
  const w = useWorkspace();
  const waited = useRef(false);
  const card = w.desk.cards.find((c) => c.choice_id === id);
  const owner = card && w.owner(card.session_id);
  if (card && owner !== undefined) return <To path={projectPath(owner, "queue", { card: id })} late={waited.current} />;
  waited.current = true;
  const tray = w.desk.waitReads.find(([name]) => name === "the tray")?.[1];
  if (card || !tray || tray.isPending || tray.isError) {
    const failed = !!tray?.isError || (!!card && w.missing.length > 0);
    return <Unknown what="where this card stands" failed={failed} retry={w.retry} />;
  }
  return <Gone>The card asked for is not open any more. The Answered list of its project says what became of it.</Gone>;
}

function OfDocument({ id }: { id: number }) {
  const w = useWorkspace();
  // One that waits for the user is known already; any other is asked for.
  const open = w.docs.items?.find((d) => d.id === id);
  const read = useTauriQuery<SessionDocumentView | null>("read_project_document", { id }, { enabled: !open });
  const doc = open ?? read.data;
  if (!open && read.isError) return <Unknown what={`this document (${errorMessage(read.error)})`} failed retry={() => void read.refetch()} />;
  if (doc === undefined) return <Unknown what="this document" failed={false} retry={() => {}} />;
  if (doc === null) return <Gone>The document asked for is not on record any more.</Gone>;
  const owner = w.owner(doc.session_id);
  // A closed session stands in no list here: its own page has it whole.
  if (owner === undefined && !w.reading) return <To path={relayDocPath(doc.session_id, doc.slug)} />;
  if (owner === undefined) return <Unknown what="which project this document belongs to" failed={false} retry={() => {}} />;
  return <To path={open ? projectPath(owner, "documents", { doc: String(id) }) : projectDocPath(owner, doc.session_id, doc.slug)} />;
}
