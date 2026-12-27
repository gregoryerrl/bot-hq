import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { FindField, FindSource, FindText, FoundText } from "../lib/bindings";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { withdrawalWords } from "./cards";
import { cardWords, kindWord, pieces, projectWord, sessionTitle, whoWords } from "./findModel";
import { RelayMarkdown } from "./RelayMarkdown";
import { When } from "./When";

/** A longer text is drawn as it is written: laying a megabyte of Markdown out
 *  at once would hold the window. */
export const DRAWN_MAX = 200_000;

/** A text with its matches marked, as it is written. */
export function Marked({ of }: { of: FindText }) {
  return (
    <>
      {pieces(of).map((p, i) =>
        p.mark === undefined ? (
          p.text
        ) : (
          <mark key={i} data-mark={p.mark}>
            {p.text}
          </mark>
        ),
      )}
    </>
  );
}

/** Where a hit stands: what it is, its project, who said it, when. */
export function SourceLine({ source }: { source: FindSource }) {
  const who = whoWords(source);
  return (
    <small>
      <b>{kindWord(source.place)}</b> · {projectWord(source.project)}
      {who && ` · ${who}`} · <When at={new Date(source.at).toISOString()} />
    </small>
  );
}

const FIELDS: Record<FindField, string> = {
  question: "Question",
  option: "Option",
  command: "Command",
  pick: "Picked",
  urgent: "Why it was urgent",
  refusal: "Why it did not run",
};

/** `withdrawnIn`: the session of a card that was withdrawn. */
function Section({ field, body, plain, withdrawnIn }: { field: FindField | null; body: FindText; plain: boolean; withdrawnIn: string | null }) {
  const withdrawal = withdrawnIn !== null && field === "pick";
  const { labels } = useParticipantLabels(withdrawal ? withdrawnIn : "");
  if (field === null && !plain) return <RelayMarkdown text={body.text} marks={body.marks} />;
  // Where the match stands in it, it is shown as it is stored.
  const told = withdrawal && body.marks.length === 0 ? withdrawalWords(body.text, (slug) => authorLabel(slug, labels)) : null;
  const text = told ?? <Marked of={body} />;
  return (
    <>
      {field && <h4>{withdrawal ? "Withdrawal" : FIELDS[field]}</h4>}
      {field === "command" ? <code className="rl-findtext">{text}</code> : <div className="rl-findtext">{text}</div>}
    </>
  );
}

/** The matches as they are drawn: the pieces of one range together. */
function matchesIn(box: HTMLElement): HTMLElement[][] {
  const out = new Map<string, HTMLElement[]>();
  for (const el of box.querySelectorAll<HTMLElement>("mark[data-mark]")) {
    const key = `${el.closest<HTMLElement>("[data-section]")?.dataset["section"]}:${el.dataset["mark"]}`;
    const pieces = out.get(key);
    if (pieces) pieces.push(el);
    else out.set(key, [el]);
  }
  return [...out.values()];
}

/**
 * One hit whole: a message, a card by its fields, or the part of a document or
 * of a file of the Library that matched, with the way to all of it. A read: it holds no control that
 * answers, sends or changes anything.
 */
export function FindReader({
  typed,
  source,
  onOnlySession,
}: {
  /** The question it is a hit of, which says what is marked. */
  typed: string;
  source: FindSource;
  /** Narrows the search to its session; absent where it already is, and for a
   *  hit in none. */
  onOnlySession?: (event: Event) => void;
}) {
  const [all, setAll] = useState(false);
  const read = useTauriQuery<FoundText | null>("read_found", { typed, row: source.row, all });
  const box = useRef<HTMLDivElement>(null);
  const matches = useRef<HTMLElement[][]>([]);
  const [at, setAt] = useState(0);
  const [count, setCount] = useState(0);
  const now = useRef(0);
  const show = useCallback((n: number) => {
    const every = matches.current;
    every[now.current]?.forEach((el) => el.removeAttribute("data-current"));
    now.current = every.length ? (n + every.length) % every.length : 0;
    every[now.current]?.forEach((el) => el.setAttribute("data-current", ""));
    every[now.current]?.[0]?.scrollIntoView?.({ block: "nearest" });
    setAt(now.current);
  }, []);

  const { place } = source;
  const text = read.data?.sections[0]?.body;
  // The part he was reading, to find his match in the whole of it.
  const part = useRef<FindText | null>(null);
  useLayoutEffect(() => {
    if (!box.current || !read.data) return;
    const markAt = (n: number) => Number(matches.current[n]?.[0]?.dataset["mark"]);
    let first = 0;
    const was = all ? part.current : null;
    // Read before the matches of the whole take their place.
    const inPart = was?.marks[markAt(now.current)]?.from ?? 0;
    matches.current = matchesIn(box.current);
    setCount(matches.current.length);
    if (was && text) {
      const from = text.text.indexOf(was.text);
      const mark = text.marks.findIndex((m) => m.from >= from + (from < 0 ? 0 : inPart));
      first = Math.max(0, matches.current.findIndex((_, n) => markAt(n) >= mark));
      part.current = null;
    } else if (all) {
      // The whole of it, read again: he stays where he is.
      first = now.current;
    } else {
      part.current = text ?? null;
    }
    show(first);
  }, [read.data, all, text, show]);

  const long = (text?.text.length ?? 0) > DRAWN_MAX;
  // A file of settings is no Markdown.
  const asWritten = long || source.who === "host" || (place.kind === "library" && !/\.md$/i.test(place.path));
  const marked = read.data?.sections.some((s) => s.body.marks.length > 0);
  const session = sessionTitle(source);
  const inParts = place.kind === "document" || place.kind === "library" ? place : null;
  const whole = place.kind === "library" ? "file" : "document";
  return (
    <>
      <header className="rl-findsource">
        <SourceLine source={source} />
        <h3>
          {place.kind === "document" ? place.slug : place.kind === "library" ? place.path : session}
          {source.session?.open === false && <span className="rl-achip">Closed session</span>}
        </h3>
        {inParts && (
          <p className="rl-note">
            {source.session ? `In the session “${session}”.` : `In the Context Library, for ${projectWord(source.project)}.`}
            {all && (source.session ? " The whole document." : " The whole file as its index has it, without empty lines and empty sections.")}
            {!all && inParts.parts > 1 && ` Part ${inParts.part + 1} of ${inParts.parts}${inParts.heading ? `, under “${inParts.heading}”` : ""}.`}
          </p>
        )}
        {place.kind === "card" && <p className="rl-note">{cardWords(place)}</p>}
        <div className="rl-findtools">
          {inParts && inParts.parts > 1 && (
            <button type="button" className="rl-soft" onClick={() => setAll((a) => !a)}>
              {all ? "Show only the part that matched" : `Show the whole ${whole}`}
            </button>
          )}
          {onOnlySession && (
            <button type="button" className="rl-soft" onClick={(e) => onOnlySession(e.nativeEvent)}>
              Search only this session
            </button>
          )}
          {count > 0 && read.data && (
            <span className="rl-findsteps">
              <span>
                Match {at + 1} of {count}
              </span>
              <button type="button" className="rl-soft" aria-label="Previous match" onClick={() => show(at - 1)}>
                ↑
              </button>
              <button type="button" className="rl-soft" aria-label="Next match" onClick={() => show(at + 1)}>
                ↓
              </button>
            </span>
          )}
        </div>
      </header>
      {read.isPending ? (
        <p className="rl-empty">Reading it…</p>
      ) : read.isError ? (
        <p role="alert" className="rl-alert">
          It could not be read: {errorMessage(read.error)}
        </p>
      ) : !read.data ? (
        <p className="rl-empty">It has changed since it was indexed. Search again to find it as it is now.</p>
      ) : (
        <div ref={box} className="rl-findbody">
          {long && <p className="rl-note">Too long to lay out: shown as it is written.</p>}
          {marked && count === 0 && (
            <p className="rl-note">What matched is not drawn here: it stands in the address of a link, for example.</p>
          )}
          {read.data.sections.map((s, i) => (
            <div key={i} data-section={i}>
              <Section field={s.field} body={s.body} plain={asWritten} withdrawnIn={place.kind === "card" && place.status === "withdrawn" ? (source.session?.id ?? "") : null} />
            </div>
          ))}
        </div>
      )}
    </>
  );
}
