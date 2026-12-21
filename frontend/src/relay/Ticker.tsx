import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useEffect, useRef } from "react";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionInfo } from "../lib/bindings";
import { TICKER_EVENTS, useTicker } from "./tickerFeed";

/** Subscribes the ticker's store to the backend events it follows, for as
 *  long as Relay is mounted. */
export function useTickerFeed() {
  const push = useTicker((s) => s.push);
  useEffect(() => {
    let cancelled = false;
    const offs: UnlistenFn[] = [];
    for (const kind of Object.keys(TICKER_EVENTS)) {
      listen(kind, (e) => {
        if (!cancelled) push(kind, e.payload);
      })
        .then((off) => (cancelled ? off() : offs.push(off)))
        .catch((err) => console.error(`ticker: failed to subscribe to "${kind}"`, err));
    }
    return () => {
      cancelled = true;
      offs.forEach((off) => off());
    };
  }, [push]);
}

const hm = (ms: number) => {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};

/** The line under the Desk: the latest event since Relay opened. */
export function Ticker() {
  const events = useTicker((s) => s.events);
  const total = useTicker((s) => s.total);
  const { data: sessions } = useTauriQuery<SessionInfo[]>("list_sessions");
  const last = events[events.length - 1];
  // Titles seen while Relay is open, kept: `list_sessions` lists only open
  // sessions, so a closed session's title would otherwise fall back to its id
  // the moment the list refreshes after `session:closed`.
  const titles = useRef(new Map<string, string>());
  for (const s of sessions ?? []) titles.current.set(s.id, s.title);
  const title = last?.sessionId ? (titles.current.get(last.sessionId) ?? last.sessionId) : null;
  return (
    <div className="rl-ticker" aria-label="Latest event">
      {last ? (
        <>
          <span className="rl-k">
            {hm(last.at)} · {last.kind}
          </span>
          {/* Keyed by the event, so each new line slides in once. */}
          <span key={last.id} className="rl-s rl-new">
            {title ? `${title} · ` : ""}
            {last.label}
          </span>
        </>
      ) : (
        <span className="rl-s">No events since Relay opened</span>
      )}
      <span className="rl-r">
        {total} event{total === 1 ? "" : "s"} since Relay opened
      </span>
    </div>
  );
}
