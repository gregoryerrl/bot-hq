import { useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { Fragment, useCallback, useLayoutEffect, useRef, useState, type MutableRefObject } from "react";
import { Link } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import { useResized } from "../hooks/useResized";
import type { AgentMessage, DriverLinesView, UserWordsView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { haltAuthor } from "../lib/heldBy";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { MessageBox } from "./MessageBox";
import { RelayMarkdown } from "./RelayMarkdown";
import { relaySessionPath } from "./shellSetting";
import { chatRows, saysSomething, withHalt, withReleased, type ChatRow, type Station } from "./stations";
import { haltsSeen } from "./useStations";
import { readState, useBatchRefresh } from "./useRelayData";
import { When } from "./When";

/** Kept by the tuned station while its evidence occupies the narrow pane.
 * A null anchor follows the newest message. Keep no DOM or message text. */
export interface ChatPosition {
  most: boolean;
  anchor: { id: string; fraction: number } | null;
}

// Synthetic halt ids are reused when a halt is released or ages out.
const rowKey = (row: ChatRow) => row.halt ? `halt:${row.at}` : `message:${row.id}`;

/** How much of a Driver's record the chat reads: the newest user words and the
 *  newest lines of the Driver itself, however many tool rows stand between. */
export const CHAT_WORDS = 100;
export const CHAT_LINES = 200;
/** The most either read gives, for the user who asks for the earlier ones. */
export const CHAT_MOST = 1000;

/** How near its end the chat counts as at its end (the classic ChatPane's). */
const AT_END_PX = 80;

/**
 * The tuned Driver's chat: the user's own recorded words and the Driver's
 * prose, the reasons of its halts among them as its closing words, over the
 * box that sends or stages one message ({@link MessageBox}).
 * What sending does to a Driver that is halted, paused or at rest is said
 * beside the field, before the click.
 */
export function RadioChat({ station, onPreview, expanded, position }: {
  position: MutableRefObject<ChatPosition>;
  station: Station;
  onPreview: (id: string | null) => void;
  expanded: boolean;
}) {
  const sessionId = station.sessionId;
  // Its two reads hold no word of a change of model, so no line can be said to
  // come from the one that runs now.
  const { names } = useParticipantLabels(sessionId);
  const client = useQueryClient();
  // The earlier lines too, once the user asked for them.
  const [most, setMost] = useState(position.current.most);
  const wordsLimit = most ? CHAT_MOST : CHAT_WORDS;
  const words = useTauriQuery<UserWordsView[]>("get_session_user_words", { sessionId, limit: wordsLimit });
  const lines = useTauriQuery<DriverLinesView>("get_driver_lines", { sessionId, limit: most ? CHAT_MOST : CHAT_LINES });
  const { refetch: rereadWords } = words;
  const { refetch: rereadLines } = lines;
  const refetch = useCallback(() => Promise.all([rereadWords(), rereadLines()]), [rereadWords, rereadLines]);
  const mine = useCallback(
    (batch: AgentMessage[]) => batch.some((m) => m.session_id === sessionId && saysSomething(m)),
    [sessionId],
  );
  useBatchRefresh(refetch, mine);

  const reads = readState([
    ["the user's words", words],
    ["the Driver's lines", lines],
  ]);
  const chat = words.data && lines.data && reads.state === "ready" ? chatRows(words.data, wordsLimit, lines.data, station.slugs) : null;
  // The halt that stands is one of the rows; a ring that stopped by itself said
  // nothing. One that is released keeps its words, from the Driver's own call,
  // or, where another declared it, as this window saw it stand.
  const halt = station.halt && !station.halt.at_rest ? station.halt : null;
  const released = (haltsSeen.get(sessionId) ?? []).filter(
    (h) => !h.at_rest && !station.slugs.includes(h.declared_by) && h.declared_at !== station.halt?.declared_at,
  );
  const { rows, standing } = chat ? withHalt(withReleased(chat.rows, released, chat.cut), halt) : { rows: [], standing: null };
  // Do not hide the station's preview while its chat is unreadable,
  // loading, or still missing the newest Driver message.
  const repeats = rows.some((r) => r.slug !== null && r.id === station.previewId);
  useLayoutEffect(() => {
    if (!repeats) return;
    onPreview(sessionId);
    return () => onPreview(null);
  }, [onPreview, repeats, sessionId]);
  const by = (slug: string) => haltAuthor(slug, (s) => authorLabel(s, names)) || "This Driver's session";
  // The chat opens at its newest line and follows new ones, as the classic
  // chat does, until the user scrolls up to read; back at the end, it follows
  // again. What takes of the pane's height (the box under it as it grows, a
  // station above it) re-places it too.
  const pane = useRef<HTMLDivElement>(null);
  const atEnd = useRef(position.current.anchor === null);
  // The same, drawn: a way back to the newest line while it is out of view.
  const [away, setAway] = useState(!atEnd.current);
  const follows = (yes: boolean) => {
    if (yes) position.current.anchor = null;
    atEnd.current = yes;
    setAway(!yes);
  };
  // The two history reads can replace interior rows without changing
  // either end of the conversation or its length.
  const rowKeys = rows.map(rowKey).join("|");
  const follow = () => {
    const el = pane.current;
    if (el && atEnd.current) el.scrollTop = el.scrollHeight;
  };
  useResized(pane, follow);
  // Keep a reader on the same part of the same message when its lines
  // reflow. A reader following the end stays at the end instead.
  const remember = () => {
    const el = pane.current;
    if (!el || atEnd.current) return;
    const top = el.getBoundingClientRect().top;
    const row = [...el.querySelectorAll<HTMLElement>(".rl-msg")].find((r) => r.getBoundingClientRect().bottom > top);
    if (!row) return;
    const box = row.getBoundingClientRect();
    if (box.height && row.dataset.chatRow) position.current.anchor = { id: row.dataset.chatRow, fraction: (top - box.top) / box.height };
  };
  useLayoutEffect(() => {
    const el = pane.current;
    const saved = position.current.anchor;
    if (atEnd.current) follow();
    else if (el && saved && chat) {
      const row = [...el.querySelectorAll<HTMLElement>(".rl-msg")].find((r) => r.dataset.chatRow === saved.id);
      if (!row) return;
      const box = row.getBoundingClientRect();
      el.scrollTop += box.top - el.getBoundingClientRect().top + box.height * saved.fraction;
    }
  }, [expanded, rowKeys, !!chat, position]);
  const onScroll = () => {
    const el = pane.current;
    if (el) follows(el.scrollHeight - el.scrollTop - el.clientHeight < AT_END_PX);
    remember();
  };
  const toLatest = () => {
    follows(true);
    follow();
  };
  // Both longer reads are there before either is drawn, and the line the user
  // reads stays where it stands while the earlier ones come in above it.
  const [asking, setAsking] = useState<"reading" | "failed" | null>(null);
  const kept = useRef<{ row: Element; top: number } | null>(null);
  const showEarlier = async () => {
    setAsking("reading");
    const args = { sessionId, limit: CHAT_MOST };
    try {
      await Promise.all(
        ["get_session_user_words", "get_driver_lines"].map((command) =>
          client.fetchQuery({ queryKey: [command, args], queryFn: () => invoke(command, args), retry: false }),
        ),
      );
    } catch {
      setAsking("failed");
      return;
    }
    const top = pane.current?.getBoundingClientRect().top ?? 0;
    const row = [...(pane.current?.querySelectorAll(".rl-msg") ?? [])].find((r) => r.getBoundingClientRect().bottom > top);
    kept.current = row ? { row, top: row.getBoundingClientRect().top } : null;
    follows(false);
    setAsking(null);
    position.current.most = true;
    setMost(true);
  };
  useLayoutEffect(() => {
    if (pane.current && kept.current) pane.current.scrollTop += kept.current.row.getBoundingClientRect().top - kept.current.top;
    kept.current = null;
  }, [most]);
  const sessionPath = relaySessionPath(sessionId);
  /** The way to lines that are not here: read in place, as far as it goes. */
  const earlier = (what: string) =>
    most ? (
      <p className="rl-earlier">
        {what} are in <Link to={sessionPath}>the whole session</Link>.
      </p>
    ) : (
      <p className="rl-earlier" role={asking === "failed" ? "alert" : undefined}>
        {asking === "failed" && "They could not be read. "}
        <button type="button" disabled={asking === "reading"} onClick={() => void showEarlier()}>
          {asking === "reading" ? "Reading them…" : `Show ${what.charAt(0).toLowerCase()}${what.slice(1)}`}
        </button>
      </p>
    );
  const effect =
    station.resumesItself ? "Message to resume sooner." : station.state === "paused"
      ? "This Driver is paused: a message releases the Pause."
      : station.state === "halted" || station.state === "waking"
        ? "This Driver is halted: a message ends the halt."
        : station.state === "resting"
          ? "This Driver is at rest: a message starts it again."
          : null;

  return (
    <>
      <div className="rl-rscroll rl-airchat" aria-label="Chat with this Driver" ref={pane} onScroll={onScroll}>
        {chat?.cut && earlier("Earlier lines")}
        {reads.state === "loading" && <p className="rl-empty">Reading the chat…</p>}
        {reads.state === "failed" && (
          <p className="rl-alert" role="alert">
            No answer from {reads.what.join(", ")}: the chat is not shown. <Link to={sessionPath}>Open the session</Link>
          </p>
        )}
        {chat && !chat.cut && rows.length === 0 && <p className="rl-empty">Nothing said between you and this Driver yet.</p>}
        {rows.map((r) => (
          <Fragment key={rowKey(r)}>
            {r === chat?.gap && earlier("The Driver's lines before this")}
            <div data-chat-row={rowKey(r)} className={cn("rl-msg", r.slug === null ? "rl-mine" : "rl-theirs")}>
              <small>
                <b>{r.slug === null ? "You" : r.halt ? by(r.slug) : authorLabel(r.slug, names)}</b>
                {r.halt && ` ${r === standing ? station.haltWords : "halted"}`} · <When at={r.at} age />
                {!!r.halt?.earlier && ` · and ${r.halt.earlier} earlier halt${r.halt.earlier === 1 ? "" : "s"}`}
              </small>
              <RelayMarkdown text={r.text} className="rl-bubble" />
            </div>
          </Fragment>
        ))}
      </div>
      {away && rows.length > 0 && (
        <div className="rl-latest">
          <button type="button" className="rl-soft" onClick={toLatest}>
            ↓ Jump to latest
          </button>
        </div>
      )}
      <MessageBox
        sessionId={sessionId}
        whose="This Driver"
        label="Message this Driver"
        sendLabel="Send to Driver"
        placeholder={station.project ? `Message ${station.project}'s Driver…` : "Message this Driver…"}
        effect={effect}
      />
    </>
  );
}
