import { useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type SyntheticEvent } from "react";
import { Link } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import { usePromptcodes } from "../hooks/usePromptcodes";
import type { AgentMessage, UserWordsView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { expandComposerTokens } from "../lib/tokenExpand";
import { isLocked, useActivityStore } from "../stores/activity";
import { RelayMarkdown } from "./RelayMarkdown";
import { relaySessionPath } from "./shellSetting";
import { chatRows, type Station } from "./stations";
import { readState, useBatchRefresh } from "./useRelayData";
import { When } from "./When";

/** How much of a Driver's record the chat reads: the newest user words and
 *  the newest channel rows (the Driver's prose is picked from those). */
export const CHAT_WORDS = 100;
export const CHAT_MESSAGES = 200;

/** How tall the message field grows before it scrolls. */
const FIELD_MAX_PX = 180;

/** How near its end the chat counts as at its end (the classic ChatPane's). */
const AT_END_PX = 80;

/**
 * The field's help shows while the field has the focus. It stands in the flow,
 * so taking it away moves the chat; a press takes the focus before the click
 * is made, and a chat that moves in between loses the click. So a focus lost
 * to a press keeps the help until the press is over and its click delivered.
 */
function useHelpWhileFocused() {
  const [helping, setHelping] = useState(false);
  const focused = useRef(false);
  const pressed = useRef(false);
  useEffect(() => {
    let after: number | undefined;
    const down = () => {
      pressed.current = true;
    };
    const up = () => {
      pressed.current = false;
      // The click follows the pointer's release in the same task.
      window.clearTimeout(after);
      after = window.setTimeout(() => setHelping(focused.current), 0);
    };
    window.addEventListener("pointerdown", down, true);
    window.addEventListener("pointerup", up, true);
    window.addEventListener("pointercancel", up, true);
    return () => {
      window.clearTimeout(after);
      window.removeEventListener("pointerdown", down, true);
      window.removeEventListener("pointerup", up, true);
      window.removeEventListener("pointercancel", up, true);
    };
  }, []);
  return {
    helping,
    onFocus: () => {
      focused.current = true;
      setHelping(true);
    },
    onBlur: () => {
      focused.current = false;
      if (!pressed.current) setHelping(false);
    },
  };
}

/**
 * The tuned Driver's chat: the user's own recorded words and the Driver's
 * prose, and a composer that sends one message with `broadcast_message` —
 * the classic session's Send. A message never answers a card (only a card's
 * own controls do); what sending does to a session that is halted, paused or
 * not running is said beside the field, before the click.
 */
export function RadioChat({ station }: { station: Station }) {
  const sessionId = station.sessionId;
  const queryClient = useQueryClient();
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

  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);
  const [error, setError] = useState<string | null>(null);
  // The classic composer's lock (`isLocked`): while a turn runs, a typed Send
  // would cut it — the classic box stages instead, delivering at the turn's
  // end, and Pause stays the only interrupt. Relay has no Stage in slice 1, so
  // it sends nothing while locked and points to the session that has one.
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  const busyFlags = useActivityStore((s) => s.busyBySession[sessionId]);
  const working = isLocked(activity, busyFlags);

  const promptcodes = usePromptcodes();
  // The field grows with its text, upwards, up to a height it then scrolls in.
  const field = useRef<HTMLTextAreaElement>(null);
  useLayoutEffect(() => {
    const el = field.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight + 2, FIELD_MAX_PX)}px`;
  }, [text]);
  const { helping, onFocus, onBlur } = useHelpWhileFocused();

  const send = async (e: SyntheticEvent) => {
    e.preventDefault();
    const body = text.trim();
    if (!body || working || inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      await invoke("broadcast_message", {
        sessionId,
        // `/` promptcodes as in the session's composer; `#` documents stay
        // there (that read brings every document of the session whole).
        text: expandComposerTokens(body, [], promptcodes),
      });
      setText("");
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["get_session_user_words", { sessionId }] }),
        queryClient.invalidateQueries({ queryKey: ["get_session_messages", { sessionId }] }),
      ]);
    } catch (err) {
      setError(errorMessage(err));
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  };

  const reads = readState([
    ["the user's words", words],
    ["the session's messages", messages],
  ]);
  const chat = reads.state === "ready" ? chatRows(words.data ?? [], CHAT_WORDS, messages.data ?? [], CHAT_MESSAGES, station.slugs) : null;
  // The chat opens at its newest line and follows new ones, as the classic
  // chat does, until the user scrolls up to read; back at the end, it follows
  // again. The composer's own notes shrink the pane, so they re-place it too.
  const pane = useRef<HTMLDivElement>(null);
  const atEnd = useRef(true);
  const newest = chat?.rows[chat.rows.length - 1]?.id;
  useLayoutEffect(() => {
    const el = pane.current;
    if (el && atEnd.current) el.scrollTop = el.scrollHeight;
  }, [newest, working, error, helping, text]);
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
      <form className="rl-outbox" onSubmit={(e) => void send(e)}>
        {/* Above the field, and with no link in it: it comes and goes with the
            focus, which must never move what is being clicked
            (`useHelpWhileFocused`). */}
        {helping && (
          <small id="rl-radio-help">
            Enter sends, Shift+Enter starts a new line; a /promptcode is sent as its prompt. Only a card's own controls
            answer a card; a message never does. Sending starts the session if it is not running.
          </small>
        )}
        <div className="rl-compose">
          <textarea
            ref={field}
            className="rl-input"
            rows={1}
            value={text}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) void send(e);
            }}
            onFocus={onFocus}
            onBlur={onBlur}
            aria-describedby={helping ? "rl-radio-help" : undefined}
            placeholder={station.project ? `Message ${station.project}'s Driver…` : "Message this Driver…"}
            aria-label="Message this Driver"
            // Not `disabled`: that would drop the focus with every message sent.
            readOnly={busy}
          />
          <button type="submit" className="rl-solid" disabled={busy || working || !text.trim()}>
            {busy ? "Sending…" : "Send to Driver"}
          </button>
        </div>
        {error && (
          <p className="rl-alert" role="alert">
            Not sent: {error}
          </p>
        )}
        {working && (
          <p className="rl-claim" role="status">
            This Driver is working: a message now would cut its turn. <Link to={sessionPath}>Stage it in the session</Link>{" "}
            to deliver it when the turn ends, or send it here once the turn stops.
          </p>
        )}
        <small>
          {effect ? `${effect} ` : ""}
          <Link to={sessionPath}>Open the whole session</Link>
        </small>
      </form>
    </>
  );
}
