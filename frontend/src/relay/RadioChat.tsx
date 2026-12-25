import { Fragment, useCallback, useLayoutEffect, useRef } from "react";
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
import { chatRows, saysSomething, withHalt, type Station } from "./stations";
import { readState, useBatchRefresh } from "./useRelayData";
import { When } from "./When";

/** How much of a Driver's record the chat reads: the newest user words and the
 *  newest lines of the Driver itself, however many tool rows stand between. */
export const CHAT_WORDS = 100;
export const CHAT_LINES = 200;

/** How near its end the chat counts as at its end (the classic ChatPane's). */
const AT_END_PX = 80;

/**
 * The tuned Driver's chat: the user's own recorded words and the Driver's
 * prose, the reasons of its halts among them as its closing words, over the
 * box that sends or stages one message ({@link MessageBox}).
 * What sending does to a Driver that is halted, paused or at rest is said
 * beside the field, before the click.
 */
export function RadioChat({ station }: { station: Station }) {
  const sessionId = station.sessionId;
  const { labels } = useParticipantLabels(sessionId);
  const words = useTauriQuery<UserWordsView[]>("get_session_user_words", { sessionId, limit: CHAT_WORDS });
  const lines = useTauriQuery<DriverLinesView>("get_driver_lines", { sessionId, limit: CHAT_LINES });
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
  const chat = words.data && lines.data && reads.state === "ready" ? chatRows(words.data, CHAT_WORDS, lines.data, station.slugs) : null;
  // The halt that stands is one of the rows; a ring that stopped by itself said
  // nothing. One that is released keeps its words, from the Driver's own call.
  const halt = station.halt && !station.halt.at_rest ? station.halt : null;
  const { rows, standing } = chat ? withHalt(chat.rows, halt) : { rows: [], standing: null };
  const by = (slug: string) => haltAuthor(slug, (s) => authorLabel(s, labels)) || "This Driver's session";
  // The chat opens at its newest line and follows new ones, as the classic
  // chat does, until the user scrolls up to read; back at the end, it follows
  // again. What takes of the pane's height (the box under it as it grows, a
  // station above it) re-places it too.
  const pane = useRef<HTMLDivElement>(null);
  const atEnd = useRef(true);
  const newest = `${rows[rows.length - 1]?.id} ${halt?.declared_at}`;
  const follow = () => {
    const el = pane.current;
    if (el && atEnd.current) el.scrollTop = el.scrollHeight;
  };
  useLayoutEffect(follow, [newest]);
  useResized(pane, follow);
  const onScroll = () => {
    const el = pane.current;
    if (el) atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < AT_END_PX;
  };
  const sessionPath = relaySessionPath(sessionId);
  const effect =
    station.state === "paused"
      ? "This Driver is paused: a message releases the Pause."
      : station.state === "halted" || station.state === "waking"
        ? "This Driver is halted: a message ends the halt."
        : station.state === "resting"
          ? "This Driver is at rest: a message starts it again."
          : null;

  return (
    <>
      <div className="rl-rscroll rl-airchat" aria-label="Chat with this Driver" ref={pane} onScroll={onScroll}>
        {chat?.cut && (
          <p className="rl-earlier">
            Earlier lines are in <Link to={sessionPath}>the whole session</Link>.
          </p>
        )}
        {reads.state === "loading" && <p className="rl-empty">Reading the chat…</p>}
        {reads.state === "failed" && (
          <p className="rl-alert" role="alert">
            No answer from {reads.what.join(", ")}: the chat is not shown. <Link to={sessionPath}>Open the session</Link>
          </p>
        )}
        {chat && !chat.cut && rows.length === 0 && <p className="rl-empty">Nothing said between you and this Driver yet.</p>}
        {rows.map((r) => (
          <Fragment key={r.id}>
            {r === chat?.gap && (
              <p className="rl-earlier">
                The Driver's lines before this are in <Link to={sessionPath}>the whole session</Link>.
              </p>
            )}
            <div className={cn("rl-msg", r.slug === null ? "rl-mine" : "rl-theirs")}>
              <small>
                <b>{r.slug === null ? "You" : r.halt ? by(r.slug) : authorLabel(r.slug, labels)}</b>
                {r.halt && ` ${r === standing ? station.haltWords : "halted"}`} · <When at={r.at} age />
                {!!r.halt?.earlier && ` · and ${r.halt.earlier} earlier halt${r.halt.earlier === 1 ? "" : "s"}`}
              </small>
              <RelayMarkdown text={r.text} className="rl-bubble" />
            </div>
          </Fragment>
        ))}
      </div>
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
