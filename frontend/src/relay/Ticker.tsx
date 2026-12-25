import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useEffect, useRef } from "react";
import { useTauriQuery } from "../hooks/useInvoke";
import type { AgentMessage, Board, SessionInfo, SessionTrayView } from "../lib/bindings";
import { clockTime } from "../lib/time";
import { changedTasks, MESSAGES, messageFeed, TICKER_EVENTS, useTicker } from "./tickerFeed";
import { useNativeBoards } from "./useRelayData";

/** Subscribes the ticker's store to the backend events it follows, for as
 *  long as Relay is mounted. */
export function useTickerFeed() {
  const push = useTicker((s) => s.push);
  useEffect(() => {
    let cancelled = false;
    const offs: UnlistenFn[] = [];
    const messages = messageFeed(push);
    for (const kind of Object.keys(TICKER_EVENTS)) {
      listen(kind, (e) => {
        if (cancelled) return;
        if (kind === MESSAGES) messages.take(e.payload as AgentMessage[]);
        else push(kind, e.payload);
      })
        .then((off) => (cancelled ? off() : offs.push(off)))
        .catch((err) => console.error(`ticker: failed to subscribe to "${kind}"`, err));
    }
    return () => {
      cancelled = true;
      messages.stop();
      offs.forEach((off) => off());
    };
  }, [push]);
}

/** The line under the Desk: the latest event since Relay opened. */
export function Ticker() {
  const events = useTicker((s) => s.events);
  // The planner's event names no task: the boards read after it show which.
  const { boards } = useNativeBoards();
  const nameTasks = useTicker((s) => s.nameTasks);
  const before = useRef<Board[]>([]);
  useEffect(() => {
    const changed = changedTasks(before.current, boards);
    before.current = boards;
    if (changed.length > 0) nameTasks(changed);
  }, [boards, nameTasks]);
  const { data: sessions } = useTauriQuery<SessionInfo[]>("list_sessions");
  const last = events[events.length - 1];
  // Titles seen while Relay is open, kept: `list_sessions` lists only open
  // sessions, so a closed session's title would otherwise fall back to its id
  // the moment the list refreshes after `session:closed`.
  const titles = useRef(new Map<string, string>());
  for (const s of sessions ?? []) titles.current.set(s.id, s.title);
  // The same for whose card it was: one that left is in no list any more.
  const { data: tray } = useTauriQuery<SessionTrayView[]>("list_pending_tray", {});
  const askers = useRef(new Map<string, string>());
  for (const c of tray ?? []) askers.current.set(c.choice_id, c.session_id);
  const sessionId = last?.sessionId ?? (last?.card ? askers.current.get(last.card) : undefined);
  const title = sessionId ? (titles.current.get(sessionId) ?? sessionId) : (last?.task ?? last?.project);
  return (
    <div className="rl-ticker" aria-label="Latest event">
      {last ? (
        <>
          <span className="rl-k">{clockTime(last.at)}</span>
          {/* Keyed by the event, so each new line slides in once. */}
          <span key={last.id} className="rl-s rl-new">
            {/* What happened stands first: a long title is what the line cuts. */}
            {last.label}
            {title ? ` · ${title}` : ""}
          </span>
        </>
      ) : (
        <span className="rl-s">Nothing has happened since Relay opened</span>
      )}
    </div>
  );
}
