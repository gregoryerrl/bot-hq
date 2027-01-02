import { useCallback, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Link } from "react-router-dom";
import { useSessionDocument, useSessionDocuments } from "../hooks/useSessionDocuments";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { AgentMessage, LastWordsView, OpenSessionHalt } from "../lib/bindings";
import { haltAuthor, heldBy } from "../lib/heldBy";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { haltWords, openCards } from "../lib/standing";
import { AGENT_STATE_LABEL, agentRow, runtimeWords, type AgentRow } from "./agentState";
import { rowToTop } from "./inView";
import type { Member } from "./model";
import { once } from "./once";
import { DocBody } from "./RadioControl";
import { NEWEST_CHARS, RelayMarkdown } from "./RelayMarkdown";
import { relaySessionPath } from "./shellSetting";
import { ownRows, saysSomething, withHalt } from "./stations";
import { useBatchRefresh, useRuntimes, type Desk } from "./useRelayData";
import { When } from "./When";

export type SessionMember = Extract<Member, { kind: "session" }>;

const capitalized = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

/** How many of a session's documents are listed before the rest is asked for. */
export const DOCS_LISTED = 6;

/** A halt as it was declared, whole. One that stands because the session's ring
 *  stopped by itself has no words of anyone's; `stateSaid`: the line above says
 *  "at rest" already. */
function HaltWhole({ halt, stateSaid, label }: { halt: OpenSessionHalt; stateSaid: boolean; label: (slug: string) => string }) {
  return (
    <section aria-label="Its halt">
      <small>
        {halt.at_rest
          ? stateSaid
            ? "Since "
            : "At rest since "
          : heldBy(halt.declared_by)
            ? "Held by its Driver since "
            : `Halted by ${haltAuthor(halt.declared_by, label) || "a participant"} at `}
        <When at={halt.declared_at} />
        {halt.driver?.cannot_be_woken && ` · its Driver cannot be woken: ${halt.driver.cannot_be_woken}`}
      </small>
      {!halt.at_rest && <Words text={halt.reason} />}
    </section>
  );
}

/** Words someone wrote, drawn up to a bound that no message reaches in
 *  practice; the rest is said to stand in the session. */
function Words({ text }: { text: string }) {
  return (
    <>
      <RelayMarkdown text={text.slice(0, NEWEST_CHARS)} className="rl-words" />
      {text.length > NEWEST_CHARS && <small>This is its first part; the rest is in the session.</small>}
    </>
  );
}

/**
 * A session read in place in its project: what it does (Agents' rule), its halt,
 * the last words in it and its Driver's last words to it, whole, and its
 * documents. A message box (`box`) stands under the halt only while that is the
 * user's: otherwise their words would go past its Driver.
 */
export function WorkerDetail({
  who,
  desk,
  now,
  openDoc,
  onDoc,
  box,
}: {
  who: SessionMember;
  desk: Desk;
  now: number;
  /** The slug of its document that is open: its place's to keep, because the
   *  row is drawn anew under another heading when its move changes. */
  openDoc: string | null;
  onDoc: (slug: string | null) => void;
  /** Where the user answers its halt, when that is their move. */
  box?: ReactNode;
}) {
  const { labels, names } = useParticipantLabels(who.id);
  const runtimes = useRuntimes();
  const read = useTauriQuery<LastWordsView>("read_session_last_words", { sessionId: who.id });
  const root = useRef<HTMLDivElement>(null);
  // Under a last row there was nothing to scroll to before its words stood here.
  const waited = useRef(read.isPending);
  useLayoutEffect(() => {
    if (!waited.current || read.isPending) return;
    waited.current = false;
    rowToTop(root.current?.closest(".rl-rscroll")?.querySelector('.rl-rcard[aria-expanded="true"]'));
  }, [read.isPending]);
  // A Driver's message to it is a notice of the host's.
  const spoke = useCallback(
    (batch: AgentMessage[]) => batch.some((m) => m.session_id === who.id && (saysSomething(m) || m.kind === "system_notice")),
    [who.id],
  );
  useBatchRefresh(read.refetch, spoke);

  const session = desk.sessions.find((s) => s.id === who.id);
  const halt = desk.halts.find((h) => h.session_id === who.id);
  const runtime = runtimes.data?.find((r) => r.session_id === who.id);
  const row =
    session && runtimes.data
      ? agentRow(session, { sessions: [], runtime: runtimes.data, needs: desk.needs, drivers: new Set(), now })
      : null;
  const halted = haltWords(desk.needs[who.id], false, now);
  /** Agents' state of it, with what stands beside the halt's words below: whose
   *  move it is, when it wakes, who paused it. */
  const doing = ({ state, note }: AgentRow) => {
    if (state === "busy") return [AGENT_STATE_LABEL.busy, halted].filter(Boolean).join(" · ");
    if (state === "paused") return capitalized([who.move === "parked" ? who.reason : "paused", halted].filter(Boolean).join(" · "));
    // Beside an open card the note counts it and only names the halt.
    if (!halted || openCards(desk.needs[who.id]) > 0) return [AGENT_STATE_LABEL[state], note].filter(Boolean).join(" · ");
    // Their halt's own words say what the state's name would.
    if (state === "yours" || state === "held" || state === "waking" || state === "idle") return capitalized([halted, runtimeWords(runtime)].filter(Boolean).join(" · "));
    return `${AGENT_STATE_LABEL[state]} · ${halted}`;
  };
  // The halt that stands is drawn whole above: not a second time as last words.
  const own = read.data?.own ?? [];
  const rows = ownRows(own, own.map((m) => m.author));
  const { standing } = withHalt(rows, halt ?? null);
  const said = rows.filter((r) => r !== standing).pop();
  const driver = read.data?.driver;
  const label = (slug: string) => authorLabel(slug, labels);
  return (
    <div className="rl-reply rl-worker" ref={root}>
      <small>{row ? doing(row) : runtimes.isError ? "What it does could not be read" : "Reading what it does…"}</small>
      {halt && <HaltWhole halt={halt} stateSaid={!!row} label={label} />}
      {box}
      {read.isPending && <p className="rl-empty">Reading its last words…</p>}
      {read.isError && (
        <p className="rl-alert" role="alert">
          Could not read its last words: {errorMessage(read.error)}
        </p>
      )}
      {read.data && !said && !halt && <p>Nothing said in it yet.</p>}
      {said && (
        <section aria-label="Its last words">
          <small>
            {/* The model can have changed since: this read does not say. */}
            {authorLabel(said.slug!, names)}
            {said.halt && " halted"} · <When at={said.at} age />
          </small>
          <Words text={said.text} />
        </section>
      )}
      {driver && (
        <section aria-label="Its Driver's last words to it">
          <small>
            Its Driver to it · <When at={driver.at} age />
          </small>
          <Words text={driver.text} />
        </section>
      )}
      <Documents sessionId={who.id} openSlug={openDoc} onOpen={onDoc} />
      <small>
        <Link to={relaySessionPath(who.id)}>Open the session</Link>
      </small>
    </div>
  );
}

/** A session's documents, the newest first, each read in place, one at a time:
 *  a replaced body's archived version is none of them (`DocumentPane`'s rule). */
function Documents({
  sessionId,
  openSlug,
  onOpen,
}: {
  sessionId: string;
  openSlug: string | null;
  onOpen: (slug: string | null) => void;
}) {
  const read = useSessionDocuments(sessionId);
  const [all, setAll] = useState(false);
  const docs = [...(read.data ?? [])].sort((a, b) => b.updated_at.localeCompare(a.updated_at));
  const selected = docs.find((d) => d.slug === openSlug);
  const body = useSessionDocument(sessionId, selected?.slug ?? null, selected);
  // The one that is open stays listed when others are written after it.
  const listed = all ? docs : docs.filter((d, i) => i < DOCS_LISTED || d.slug === openSlug);
  if (read.isPending) return null;
  return (
    <section aria-label="Its documents">
      {read.isError && (
        <p className="rl-alert" role="alert">
          Could not read its documents.
        </p>
      )}
      {read.isSuccess && <small>{docs.length === 0 ? "No documents" : `Documents · ${docs.length}`}</small>}
      <ul>
        {listed.map((d) => (
          <li key={d.slug}>
            <button
              type="button"
              className="rl-opens"
              aria-expanded={d.slug === openSlug}
              onClick={once(() => onOpen(d.slug === openSlug ? null : d.slug))}
            >
              {d.slug}{" "}
              <small>
                <When at={d.updated_at} age />
              </small>
            </button>
            {d.slug === openSlug && <DocBody read={body} />}
          </li>
        ))}
      </ul>
      {listed.length < docs.length && (
        <button type="button" className="rl-soft" onClick={once(() => setAll(true))}>
          All {docs.length} documents
        </button>
      )}
    </section>
  );
}
