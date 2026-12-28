import { invoke } from "@tauri-apps/api/core";
import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type MouseEvent, type ReactNode } from "react";
import { useNavigate } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import { useEscapeKey } from "../hooks/useEscapeKey";
import { useFocusTrap } from "../hooks/useFocusTrap";
import type { ClIndexEntryView, FindHit, FindSource, ProjectView, SessionDocumentSummary, SessionTrayView } from "../lib/bindings";
import { byHand } from "./byHand";
import { cardId, countWords, KINDS, LIBRARY_ROOT, momentPath, recordPath, sessionTitle, stateWords, WHOSE, type Filters } from "./findModel";
import { FindReader, Marked, SourceLine } from "./FindReader";
import "./find.css";
import { HOSTED_BASE, libraryFilePath, relayCardPath, relayDocPath } from "./shellSetting";
import { useFind } from "./useFind";

const SEARCHED =
  "Every word must stand in a hit; “words in quotation marks” stand together. Searched: what you, the Drivers and the " +
  "other agents said, bot-hq's notices, the sessions' documents, cards with what was decided (a settled card is kept " +
  "for 90 days), and the Context Library. Not searched: the agents' tool calls and what they returned.";

/**
 * Find in record: one search over every session's messages, documents and
 * cards, open or closed, and over the Context Library. A dialog over the page he is on; its question, its
 * list and its place stay while the shell runs.
 *
 * It reads and does nothing else. And only a hand uses it: what a script does
 * (`byHand`) is refused, a question, a hit and the next page alike, so an agent
 * that can drive the window cannot search the record through it. Closing it is
 * free to all, and a script that opens it finds it empty (`RelayApp`).
 */
export function Find({ open, onClose }: { open: boolean; onClose: () => void }) {
  const find = useFind(open);
  return open ? <FindDialog find={find} onClose={onClose} /> : null;
}

/**
 * Where the source of a hit opens, and the state that goes with it. The name a
 * hit shows for a document or a file is masked and is no address: the real one
 * is looked up by the number. One that is gone opens nothing.
 */
async function placeOf({ row, session, project, at, place }: FindSource): Promise<[path: string, state?: unknown]> {
  if (place.kind === "library") {
    const files = await invoke<ClIndexEntryView[]>("cl_index_search", { project: project ?? LIBRARY_ROOT, query: null });
    const file = files.find((f) => f.id === place.file);
    if (!file) throw new Error("This file is no longer in the Context Library. Search again.");
    return [libraryFilePath(file.project_id, file.file_path)];
  }
  if (!session) return [`${HOSTED_BASE}/cl`];
  if (place.kind === "message") return [recordPath(session.id, row)];
  if (place.kind === "document") {
    const { document, heading, part, parts } = place;
    const documents = await invoke<SessionDocumentSummary[]>("session_doc_list", { sessionId: session.id });
    const slug = documents.find((d) => d.id === document)?.slug;
    if (slug === undefined) throw new Error("This document is no longer in its session. Search again.");
    return [relayDocPath(session.id, slug), { docPlace: { heading, part, parts } }];
  }
  const tray = await invoke<SessionTrayView[]>("list_session_tray", { sessionId: session.id });
  const card = tray.find((c) => c.id === cardId(row));
  return [card?.status === "pending" ? relayCardPath(card.choice_id) : momentPath(session.id, at)];
}

function FindDialog({ find, onClose }: { find: ReturnType<typeof useFind>; onClose: () => void }) {
  const { typed, filters, asking, found, picked, setPicked } = find;
  const navigate = useNavigate();
  const box = useFocusTrap<HTMLDivElement>();
  useEscapeKey(onClose);
  const field = useRef<HTMLInputElement>(null);
  const [refused, setRefused] = useState(false);
  // Said of the hit it was about, and of no other.
  const [openError, setOpenError] = useState<{ of: FindHit; words: string } | null>(null);
  const projects = useTauriQuery<ProjectView[]>("list_projects", {});

  /** Takes a change only from a hand; React puts back what stood there. */
  const taking = (event: Event, change: () => void) => {
    const hand = byHand(event);
    setRefused(!hand);
    if (hand) change();
  };
  /** On what holds the dialog's controls: a script's click stops before them. */
  const handOnly = {
    onClickCapture: (e: MouseEvent) => {
      if (byHand(e.nativeEvent)) return;
      e.preventDefault();
      e.stopPropagation();
      setRefused(true);
    },
  };
  const filter = (event: Event, change: Partial<Filters>) => taking(event, () => find.setFilters((f) => ({ ...f, ...change })));

  // Text that a script set without an event is taken out before a key adds to
  // it: his next letter would carry it into the question.
  const asked = useRef(typed);
  asked.current = typed;
  useEffect(() => {
    const el = field.current;
    if (!el) return;
    el.select();
    const before = () => {
      if (el.value !== asked.current) el.value = asked.current;
    };
    el.addEventListener("beforeinput", before);
    return () => el.removeEventListener("beforeinput", before);
  }, []);

  const hits = found?.hits ?? [];
  const hit = hits[picked];
  const list = useRef<HTMLUListElement>(null);
  useLayoutEffect(() => {
    list.current?.querySelector('[aria-current="true"]')?.scrollIntoView?.({ block: "nearest" });
  }, [picked, found?.question]);

  // The hit whose source is being looked up. Once he picked another one, asked
  // anew or closed the dialog, what is found takes him nowhere.
  const opening = useRef<FindHit | null>(null);
  useEffect(
    () => () => {
      opening.current = null;
    },
    [hit, asking],
  );

  const move = (by: 1 | -1) => {
    const next = picked + by;
    if (next >= 0 && next < hits.length) setPicked(next);
    else if (by === 1) void find.readMore();
  };
  const openSource = async () => {
    // The list still shows the question before while a newer one is asked.
    if (!hit || asking !== "answered") return;
    setOpenError(null);
    opening.current = hit;
    try {
      const [path, state] = await placeOf(hit.source);
      if (opening.current !== hit) return;
      onClose();
      navigate(path, { state });
    } catch (e) {
      setOpenError({ of: hit, words: errorMessage(e) });
    }
  };
  const onKeyDown = (e: KeyboardEvent) => {
    const from = e.target as HTMLElement;
    if (from !== field.current && !list.current?.contains(from)) return;
    // A word being composed takes its own keys.
    if (e.nativeEvent.isComposing) return;
    const does = ["ArrowDown", "ArrowUp", "Enter"].includes(e.key);
    if (does && !byHand(e.nativeEvent)) setRefused(true);
    else if (e.key === "ArrowDown" || e.key === "ArrowUp") move(e.key === "ArrowDown" ? 1 : -1);
    else if (e.key === "Enter") void openSource();
    else return;
    e.preventDefault();
  };

  const narrowed = Object.values(filters).some(Boolean);
  const lacks = stateWords(find.state);
  const select = (label: string, value: string, change: (event: Event, value: string) => void, options: [string, string][]) => (
    <select aria-label={label} value={value} onChange={(e) => change(e.nativeEvent, e.target.value)}>
      {options.map(([v, words]) => (
        <option key={v} value={v}>
          {words}
        </option>
      ))}
    </select>
  );
  const day = (label: string, name: "from" | "until") => (
    <label>
      {label}{" "}
      {/* The window's engine draws today's date in an empty field, as if only
          today were searched. The field shows its own while the user is in it. */}
      <span className={filters[name] ? undefined : "rl-anyday"}>
        {!filters[name] && <i aria-hidden="true">any day</i>}
        <input
          type="date"
          aria-label={label}
          value={filters[name]}
          onChange={(e) => filter(e.nativeEvent, { [name]: e.target.value })}
        />
      </span>
    </label>
  );

  let body: ReactNode;
  if (typeof asking === "object")
    body = (
      <div role="alert" className="rl-alert rl-findempty">
        <p>The search failed: {asking.failed}</p>
        <button type="button" className="rl-soft" onClick={find.again}>
          Try again
        </button>
      </div>
    );
  else if (asking === "not_yet") body = <p className="rl-findempty">The index is not open yet. The question is asked again by itself.</p>;
  else if (!found) body = <p className="rl-findempty">{asking === "asking" ? "Searching…" : SEARCHED}</p>;
  else if (!hit) body = <p className="rl-findempty">Nothing found.{narrowed && " The filters above are on."}</p>;
  else
    body = (
      <div className="rl-findgrid">
        <div className="rl-findlist">
          <ul ref={list} aria-label="Hits">
            {hits.map((h, i) => (
              <li key={h.source.row}>
                <button type="button" aria-current={i === picked} tabIndex={i === picked ? 0 : -1} onClick={() => setPicked(i)}>
                  <SourceLine source={h.source} />
                  <span className="rl-findtitle">
                    {h.source.place.kind === "document" && `${h.source.place.slug} · `}
                    {h.source.place.kind === "library" ? h.source.place.path : sessionTitle(h.source)}
                    {h.source.session?.open === false && <span className="rl-achip">Closed</span>}
                  </span>
                  <span className="rl-findsnippet">
                    <Marked of={h.snippet} />
                  </span>
                </button>
              </li>
            ))}
          </ul>
          {find.more && (
            <button type="button" className="rl-soft" disabled={find.reading} onClick={() => void find.readMore()}>
              {find.reading ? "Reading more…" : "More hits"}
            </button>
          )}
        </div>
        <section className="rl-findreader" aria-label="The hit" tabIndex={0}>
          <FindReader
            key={`${hit.source.row} ${found.question.typed}`}
            typed={found.question.typed}
            source={hit.source}
            onOnlySession={
              filters.session || !hit.source.session
                ? undefined
                : (event) => filter(event, { session: { id: hit.source.session!.id, title: sessionTitle(hit.source) } })
            }
          />
        </section>
      </div>
    );

  return (
    <div className="rl-skin rl-over">
      <div className="rl-findveil" aria-hidden onClick={onClose} />
      <div ref={box} className="rl-find" role="dialog" aria-modal="true" aria-label="Find in record" tabIndex={-1} onKeyDown={onKeyDown}>
        <header>
          <input
            ref={field}
            type="text"
            role="searchbox"
            aria-label="Find in record"
            placeholder="Find a number, a file, a name or a phrase…"
            autoComplete="off"
            autoCorrect="off"
            spellCheck={false}
            autoFocus
            value={typed}
            onChange={(e) => taking(e.nativeEvent, () => find.setTyped(e.target.value))}
          />
          <button type="button" className="rl-soft" onClick={onClose}>
            Close <kbd>Esc</kbd>
          </button>
        </header>
        <div className="rl-findfilters" {...handOnly}>
          {select("Project", filters.project, (e, project) => filter(e, { project }), [
            ["", "All projects"],
            ...(projects.data ?? []).filter((p) => p.name !== LIBRARY_ROOT).map((p): [string, string] => [p.name, p.display_name || p.name]),
          ])}
          {select("What", filters.kind, (e, kind) => filter(e, { kind: kind as Filters["kind"] }), [["", "Everything"], ...Object.entries(KINDS)])}
          {select("Who", filters.who, (e, who) => filter(e, { who: who as Filters["who"] }), [["", "Anyone"], ...Object.entries(WHOSE)])}
          {select("Sessions", filters.open, (e, is) => filter(e, { open: is as Filters["open"] }), [
            ["", "Open and closed"],
            ["open", "Open sessions"],
            ["closed", "Closed sessions"],
          ])}
          {day("From", "from")}
          {day("to", "until")}
          {select("Order", find.order, (e, order) => taking(e, () => find.setOrder(order === "newest" ? "newest" : "best")), [
            ["best", "Best match first"],
            ["newest", "Newest first"],
          ])}
          {filters.session && (
            <button type="button" className="rl-soft" onClick={(e) => filter(e.nativeEvent, { session: null })}>
              Only “{filters.session.title}” ✕
            </button>
          )}
          {(typed !== "" || narrowed) && (
            <button type="button" className="rl-soft" onClick={(e) => taking(e.nativeEvent, find.clear)}>
              Clear
            </button>
          )}
          <span role="status" className="rl-findcount">
            {asking === "asking"
              ? "Searching…"
              : asking === "answered" &&
                found &&
                countWords({ total: found.total, rows: found.rows.length, hits: hits.length, more: find.more })}
          </span>
        </div>
        {refused && (
          <p role="alert" className="rl-alert rl-findline">
            That was not done by hand, so nothing came of it. Find in record takes only what you type and pick yourself.
          </p>
        )}
        {find.stateFailed && (
          <p role="alert" className="rl-alert rl-findline">
            How far the index is could not be read: {find.stateFailed}
          </p>
        )}
        {lacks && <p className="rl-findline">{lacks}</p>}
        {!lacks && asking === "answered" && found?.partial && find.state?.kind === "complete" && (
          <p className="rl-findline" {...handOnly}>
            This list was made before the index was complete.{" "}
            <button type="button" className="rl-soft" onClick={find.again}>
              Search again
            </button>
          </p>
        )}
        <div className="rl-findbox" {...handOnly}>
          {body}
        </div>
        <footer {...handOnly}>
          <span>
            <kbd>↑</kbd> <kbd>↓</kbd> Next hit · <kbd>Enter</kbd> Open its source
          </span>
          {openError && openError.of === hit && (
            <span role="alert" className="rl-alert">
              The source could not be opened: {openError.words}
            </span>
          )}
          <button type="button" className="rl-solid" disabled={!hit || asking !== "answered"} onClick={() => void openSource()}>
            Open source →
          </button>
        </footer>
      </div>
    </div>
  );
}
