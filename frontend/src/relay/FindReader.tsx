import { useCallback, useLayoutEffect, useRef, useState } from "react";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { FindField, FindSource, FindText, FoundText } from "../lib/bindings";
import { cardWords, kindWord, pieces, whoWords } from "./findModel";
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
      <b>{kindWord(source.place)}</b> · {source.project ?? "no project"}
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

function Section({ field, body, plain }: { field: FindField | null; body: FindText; plain: boolean }) {
  if (field === null && !plain) return <RelayMarkdown text={body.text} marks={body.marks} />;
  const text = <Marked of={body} />;
  return (
    <>
      {field && <h4>{FIELDS[field]}</h4>}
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
 * One hit whole: a message, a card by its fields, or the part of a document
 * that matched, with the way to all of it. A read: it holds no control that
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
  /** Narrows the search to its session; absent where it already is. */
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
  // The part he was reading, to find his place in the whole document.
  const part = useRef("");
  useLayoutEffect(() => {
    if (!box.current || !read.data) return;
    matches.current = matchesIn(box.current);
    setCount(matches.current.length);
    let first = 0;
    if (all && text) {
      const from = text.text.indexOf(part.current);
      const mark = text.marks.findIndex((m) => m.from >= from);
      first = Math.max(0, matches.current.findIndex((els) => Number(els[0]?.dataset["mark"]) >= mark));
    } else {
      part.current = text?.text ?? "";
    }
    show(first);
  }, [read.data, all, text, show]);

  const long = (text?.text.length ?? 0) > DRAWN_MAX;
  const marked = read.data?.sections.some((s) => s.body.marks.length > 0);
  const session = source.session_title || "Untitled session";
  return (
    <>
      <header className="rl-findsource">
        <SourceLine source={source} />
        <h3>
          {place.kind === "document" ? place.slug : session}
          {!source.session_open && <span className="rl-achip">Closed session</span>}
        </h3>
        {place.kind === "document" && (
          <p className="rl-note">
            In the session “{session}”.
            {all && " The whole document."}
            {!all && place.parts > 1 && ` Part ${place.part + 1} of ${place.parts}${place.heading ? `, under “${place.heading}”` : ""}.`}
          </p>
        )}
        {place.kind === "card" && <p className="rl-note">{cardWords(place)}</p>}
        <div className="rl-findtools">
          {place.kind === "document" && place.parts > 1 && (
            <button type="button" className="rl-soft" onClick={() => setAll((a) => !a)}>
              {all ? "Show only the part that matched" : "Show the whole document"}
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
              <Section field={s.field} body={s.body} plain={long || source.who === "host"} />
            </div>
          ))}
        </div>
      )}
    </>
  );
}
