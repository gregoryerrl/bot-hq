import { NavLink, useNavigate } from "react-router-dom";
import { cardsWords, docsWords } from "../lib/standing";
import { Icon, Sprite } from "./Pixels";
import { useQueue } from "./Queue";
import { HOSTED_BASE, RELAY_BASE } from "./shellSetting";
import { useOpenDocs } from "./useRelayData";

/**
 * Relay's top bar: the name, Relay's pages, the classic pages it hosts
 * (sessions, planner, library, plugins), "+ Session" (the classic New session
 * dialog, over the page it is pressed on), the motion switch, the
 * keyboard map, the settings (Relay's Settings page: its rail over the classic
 * panels) and the way
 * back to the classic UI (rollback layer 2(a)).
 */
export function TopBar({
  calm,
  onCalm,
  onHelp,
  onBack,
  backError,
  settingsPath,
  settingsOpen,
  onNewSession,
}: {
  onNewSession: () => void;
  settingsOpen: boolean;
  /** Relay's Settings page, at the tab last open there. */
  settingsPath: string;
  calm: boolean;
  onCalm: () => void;
  onHelp: () => void;
  onBack: () => void;
  backError: string | null;
}) {
  const navigate = useNavigate();
  const { cards, reads } = useQueue();
  const docs = useOpenDocs();
  return (
    <header className="rl-top">
      <button type="button" className="rl-nav rl-logo" onClick={() => navigate(RELAY_BASE)}>
        <Sprite shell={0} />
        bot-hq
      </button>
      <nav aria-label="Relay pages">
        <NavLink to={RELAY_BASE} end className="rl-nav">
          <Icon name="desk" />
          Desk
        </NavLink>
        <NavLink to={`${RELAY_BASE}/queue`} className="rl-nav">
          <Icon name="queue" />
          Queue
          {reads.state === "ready" ? (
            cards.length > 0 && (
              <b aria-label={cardsWords(cards.length)} title={cardsWords(cards.length)}>
                {cards.length}
              </b>
            )
          ) : (
            <b aria-label={reads.state === "failed" ? "the queue could not be read" : "reading the queue"}>?</b>
          )}
        </NavLink>
        <NavLink to={`${RELAY_BASE}/agents`} className="rl-nav">
          <Icon name="agents" />
          Agents
        </NavLink>
        <NavLink to={`${RELAY_BASE}/day`} className="rl-nav">
          <Icon name="day" />
          Day
          {docs.failed ? (
            <b aria-label="the documents for you could not be read">?</b>
          ) : (
            !!docs.count && (
              <b aria-label={docsWords(docs.count)} title={docsWords(docs.count)}>
                {docs.count}
              </b>
            )
          )}
        </NavLink>
        <NavLink to={`${RELAY_BASE}/records`} className="rl-nav">
          <Icon name="records" />
          Records
        </NavLink>
      </nav>
      {/* The classic pages Relay does not redraw yet, hosted unchanged. */}
      <nav aria-label="Classic pages" className="rl-hostednav">
        {(
          [
            ["", "Sessions", "list"],
            ["/projects", "Planner", "plan"],
            ["/cl", "Library", "book"],
            ["/plugins", "Plugins", "plug"],
          ] as const
        ).map(([path, label, icon]) => (
          <NavLink key={label} to={`${HOSTED_BASE}${path}`} end={path === ""} className="rl-nav" title={label}>
            <Icon name={icon} />
            <span>{label}</span>
          </NavLink>
        ))}
      </nav>
      <button type="button" className="rl-soft rl-newsession" onClick={onNewSession}>
        + Session
      </button>
      <span className="rl-topsp" />
      {backError && (
        <span role="alert" className="rl-alert">
          Could not switch: {backError}
        </span>
      )}
      <button
        type="button"
        className="rl-tool"
        aria-pressed={calm}
        aria-label="Calm motion"
        title={calm ? "Motion is calm" : "Calm the motion"}
        onClick={onCalm}
      >
        <Icon name="calm" />
      </button>
      <button type="button" className="rl-tool" aria-label="Keyboard map" title="Keyboard map (?)" onClick={onHelp}>
        <Icon name="keys" />
      </button>
      <button
        type="button"
        className="rl-tool"
        aria-label="Settings"
        title="Settings"
        aria-current={settingsOpen ? "page" : undefined}
        onClick={() => navigate(settingsPath)}
      >
        <Icon name="tune" />
      </button>
      <button
        type="button"
        className="rl-soft"
        aria-label="Back to the classic UI"
        title="Back to the classic UI (Ctrl+Shift+K)"
        onClick={onBack}
      >
        <Icon name="back" />
        Classic UI
      </button>
    </header>
  );
}
