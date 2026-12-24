import { useCallback, useLayoutEffect, useRef } from "react";
import { Link } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import type { AgentMessage, UserWordsView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { MessageBox } from "./MessageBox";
import { RelayMarkdown } from "./RelayMarkdown";
import { relaySessionPath } from "./shellSetting";
import { chatRows, type Station } from "./stations";
import { readState, useBatchRefresh } from "./useRelayData";
import { When } from "./When";

/** How much of a Driver's record the chat reads: the newest user words and
 *  the newest channel rows (the Driver's prose is picked from those). */
export const CHAT_WORDS = 100;
export const CHAT_MESSAGES = 200;

/** How near its end the chat counts as at its end (the classic ChatPane's). */
const AT_END_PX = 80;

/**
 * The tuned Driver's chat: the user's own recorded words and the Driver's
 * prose, over the box that sends or stages one message ({@link MessageBox}).
 * What sending does to a Driver that is halted, paused or at rest is said
 * beside the field, before the click.
 */
export function RadioChat({ station }: { station: Station }) {
  const sessionId = station.sessionId;
  const { labels } = useParticipantLabels(sessionId);
  const words = useTauriQuery<UserWordsView[]>("get_session_user_words", { sessionId, limit: CHAT_WORDS });
  const messages = useTauriQuery<AgentMessage[]>("get_session_messages", {
    sessionId,
    sinceId: null,
    beforeId: null,
    limit: CHAT_MESSAGES,
  });
  const { refetch: rereadWords } = words;
  const { refetch: rereadMessages } = messages;
  const refetch = useCallback(() => Promise.all([rereadWords(), rereadMessages()]), [rereadWords, rereadMessages]);
  const mine = useCallback((batch: AgentMessage[]) => batch.some((m) => m.session_id === sessionId), [sessionId]);
  useBatchRefresh(refetch, mine);

  const reads = readState([
    ["the user's words", words],
    ["the session's messages", messages],
  ]);
  const chat = reads.state === "ready" ? chatRows(words.data ?? [], CHAT_WORDS, messages.data ?? [], CHAT_MESSAGES, station.slugs) : null;
  // The chat opens at its newest line and follows new ones, as the classic
  // chat does, until the user scrolls up to read; back at the end, it follows
  // again. The box under it shrinks the pane as it grows, so it re-places it too.
  const pane = useRef<HTMLDivElement>(null);
  const atEnd = useRef(true);
  const newest = chat?.rows[chat.rows.length - 1]?.id;
  const follow = useCallback(() => {
    const el = pane.current;
    if (el && atEnd.current) el.scrollTop = el.scrollHeight;
  }, []);
  useLayoutEffect(follow, [newest, follow]);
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
        {chat && chat.rows.length === 0 && <p className="rl-empty">Nothing said between you and this Driver yet.</p>}
        {chat?.rows.map((r) => (
          <div key={r.id} className={cn("rl-msg", r.slug === null ? "rl-mine" : "rl-theirs")}>
            <small>
              <b>{r.slug === null ? "You" : authorLabel(r.slug, labels)}</b> · <When at={r.at} age />
            </small>
            <RelayMarkdown text={r.text} className="rl-bubble" />
          </div>
        ))}
      </div>
      <MessageBox
        sessionId={sessionId}
        whose="This Driver"
        label="Message this Driver"
        sendLabel="Send to Driver"
        placeholder={station.project ? `Message ${station.project}'s Driver…` : "Message this Driver…"}
        effect={effect}
        onGrow={follow}
      />
    </>
  );
}
