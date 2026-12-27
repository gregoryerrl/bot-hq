import { invoke } from "@tauri-apps/api/core";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { ChatMessage, MessageHeader } from "../components/ChatMessage";
import { ToolBurst } from "../components/ToolBurst";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import type { RecordLines, RecordSpot, SessionInfo, SessionTrayView } from "../lib/bindings";
import { chatRows, type ChatRowWithBursts } from "../lib/chatRows";
import { authorLabel, namedNotice, useParticipantLabels } from "../lib/participants";
import { parseUtcMs } from "../lib/time";
import { BackLink } from "./BackLink";
import "./find.css";
import { relaySessionPath } from "./shellSetting";
import { When } from "./When";

const read = (sessionId: string, spot: RecordSpot) => invoke<RecordLines>("read_record_around", { sessionId, spot });

/**
 * A session's chat at the place of a hit (`?at=`, a message) or of a card's
 * decision (`?when=`, a moment): a view of the record. It answers, sends,
 * pauses and closes nothing, and says so; the way to the live page is one link.
 */
export function RecordPage({ sessionId, spot }: { sessionId: string; spot: RecordSpot }) {
  const session = useTauriQuery<SessionInfo | null>("get_session", { sessionId });
  const tray = useTauriQuery<SessionTrayView[]>("list_session_tray", { sessionId });
  const waiting = (tray.data ?? []).filter((c) => c.status === "pending").length;
  const around = useTauriQuery<RecordLines>("read_record_around", { sessionId, spot }, { staleTime: Infinity });
  const title = session.data?.title || "Untitled session";
  const closed = !!session.data && session.data.closed_at !== null;
  return (
    <div className="rl-sess">
      <header className="rl-sesshead">
        <div className="rl-sesstitle">
          <BackLink />
          <h2>{title}</h2>
          {closed && <span className="rl-achip">Closed</span>}
          <span className="rl-sesstools">
            <Link className="rl-sessclassic" to={relaySessionPath(sessionId)}>
              {closed ? "Open the session's page" : "Open the session at its newest line"}
            </Link>
          </span>
        </div>
        <p className="rl-note">
          A view of the record
          {spot.kind === "moment" ? (
            <>
              {" "}
              around <When at={new Date(spot.at).toISOString()} />, the time of the card
            </>
          ) : (
            " around one message"
          )}
          . Nothing here answers, sends, pauses or closes anything.
          {waiting > 0 && ` ${waiting === 1 ? "A card waits" : `${waiting} cards wait`} on the session's page.`} <kbd>/</kbd> goes back to the
          search.
        </p>
      </header>
      {around.isPending ? (
        <p className="rl-empty rl-recordnote">Reading the record…</p>
      ) : around.isError ? (
        <p role="alert" className="rl-alert rl-recordnote">
          The record could not be read: {errorMessage(around.error)}
        </p>
      ) : around.data.lines.length === 0 ? (
        <p className="rl-empty rl-recordnote">No message of this session is in the record.</p>
      ) : (
        <Lines sessionId={sessionId} spot={spot} first={around.data} />
      )}
    </div>
  );
}

/** Whose row it is, for the byline that stands once over a run of one author's
 *  rows; none for a line of bot-hq's own. */
const authorOf = (row: ChatRowWithBursts | undefined): string | null => {
  if (row?.kind === "burst") return row.author;
  if (row?.kind !== "message" || /^(phase_change|system_)/.test(row.message.kind)) return null;
  return row.message.author;
};

function Lines({ sessionId, spot, first }: { sessionId: string; spot: RecordSpot; first: RecordLines }) {
  // Rows newer than these can tell of a change of model: no name carries one.
  const { names, hues } = useParticipantLabels(sessionId);
  const [shown, setShown] = useState(first);
  const { lines, older, newer } = shown;
  const [reading, setReading] = useState(false);
  const [failed, setFailed] = useState<string | null>(null);
  const [open, setOpen] = useState<ReadonlySet<number>>(new Set());
  const rows = useMemo(() => chatRows(lines), [lines]);

  // The row he came for: the message or, where it is gone, the one after it;
  // the first one from the moment on.
  const target = useMemo(() => {
    const from = (l: RecordLines["lines"][number]) =>
      spot.kind === "message" ? l.id >= spot.id : spot.kind === "moment" && parseUtcMs(l.created_at) >= spot.at;
    return (first.lines.find(from) ?? first.lines[first.lines.length - 1])?.id;
  }, [spot, first]);
  const gone = spot.kind === "message" && target !== spot.id;
  // A run of passes or of tool calls is one row, named by its first line.
  const at = target === undefined ? undefined : rows.filter((row) => row.key <= target).pop()?.key;

  const pane = useRef<HTMLDivElement>(null);
  // The height under the rows that were there: rows that come above leave them
  // where they stood.
  const below = useRef<number | null>(null);
  useLayoutEffect(() => {
    pane.current?.querySelector("[data-target]")?.scrollIntoView?.({ block: "center" });
  }, []);
  useLayoutEffect(() => {
    if (pane.current && below.current !== null) pane.current.scrollTop = pane.current.scrollHeight - below.current;
    below.current = null;
  }, [lines]);

  const more = async (side: "before" | "after") => {
    const id = side === "before" ? lines[0]!.id : lines[lines.length - 1]!.id;
    setReading(true);
    setFailed(null);
    try {
      const next = await read(sessionId, { kind: side, id });
      if (side === "before" && pane.current) below.current = pane.current.scrollHeight - pane.current.scrollTop;
      setShown((now) =>
        side === "before"
          ? { ...now, lines: [...next.lines, ...now.lines], older: next.older }
          : { ...now, lines: [...now.lines, ...next.lines], newer: next.newer },
      );
    } catch (e) {
      setFailed(errorMessage(e));
    } finally {
      setReading(false);
    }
  };
  const toggle = (key: number) =>
    setOpen((now) => {
      const next = new Set(now);
      if (!next.delete(key)) next.add(key);
      return next;
    });

  return (
    <div ref={pane} className="rl-recordlog rl-skin" role="region" aria-label="The record" tabIndex={0}>
      {failed && (
        <p role="alert" className="rl-alert">
          More could not be read: {failed}
        </p>
      )}
      {older ? (
        <button type="button" className="rl-soft" disabled={reading} onClick={() => void more("before")}>
          Older lines
        </button>
      ) : (
        <p className="rl-note">Nothing older is in the record.</p>
      )}
      {rows.map((row, i) => {
        const author = authorOf(row);
        const grouped = author !== null && author === authorOf(rows[i - 1]);
        const here = row.key === at;
        return (
          <div key={row.key} data-target={here ? spot.kind : undefined}>
            {here && (
              <p className="rl-recordhere">
                {spot.kind !== "message"
                  ? "The time of the card"
                  : gone
                    ? "The message you opened is not in the record any more. This is where it stood."
                    : "The message you opened"}
              </p>
            )}
            {row.kind === "passes" ? (
              <p className="rl-note">passed — {row.authors.map((a) => authorLabel(a, names)).join(" · ")}</p>
            ) : row.kind === "burst" ? (
              <>
                {!grouped && <MessageHeader label={authorLabel(row.author, names)} createdAt={row.firstAt} hues={hues} />}
                <ToolBurst burst={row} expanded={open.has(row.key)} onToggle={() => toggle(row.key)} />
              </>
            ) : (
              <ChatMessage
                message={row.message}
                groupedWithPrev={grouped}
                shown={namedNotice(row.message.content, names)}
                dressed
                authorLabel={authorLabel(row.message.author, names)}
                authorHues={hues}
              />
            )}
          </div>
        );
      })}
      {newer ? (
        <button type="button" className="rl-soft" disabled={reading} onClick={() => void more("after")}>
          Newer lines
        </button>
      ) : (
        <p className="rl-note">Nothing newer stood here when this was read.</p>
      )}
    </div>
  );
}
