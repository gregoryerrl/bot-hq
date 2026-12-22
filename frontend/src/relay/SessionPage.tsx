import { useCallback, useMemo, useState } from "react";
import { Link, useNavigate, useParams } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { useSessionComposer } from "../hooks/useSessionComposer";
import { ChatPane } from "../components/ChatPane";
import { ChatInput } from "../components/ChatInput";
import { DocumentPane } from "../components/DocumentPane";
import { HaltBanner, isTrayItem, type SessionHalt, type TrayRow } from "../components/HaltBanner";
import { FileViewerDialog } from "../components/FileViewerDialog";
import { WorkHoldBanner } from "../components/WorkHoldBanner";
import { type Phase } from "../components/PhasePill";
import { PHASE_NAMES } from "../lib/phase";
import type { SessionInfo } from "../lib/bindings";
import { authorLabel, participantLabel, useParticipantLabels } from "../lib/participants";
import { pausedByLine } from "../lib/pause";
import { useStoredPause } from "../hooks/useStoredPause";
import { useActivityStore } from "../stores/activity";
import { useChatStore } from "../stores/chat";
import { queueOrder, type Card } from "./cards";
import { QueueCard } from "./QueueCard";
import { SessionControls } from "./SessionControls";
import { HOSTED_BASE, RELAY_BASE } from "./shellSetting";
import { useSessionProjects } from "./useRelayData";

/** The classic session page, hosted unchanged inside Relay. */
export const classicSessionPath = (id: string) => `${HOSTED_BASE}/sessions/${encodeURIComponent(id)}`;

const asPhase = (raw: string | null | undefined): Phase | null => {
  const lower = raw?.toLowerCase();
  return lower && PHASE_NAMES.includes(lower as Phase) ? (lower as Phase) : null;
};

/**
 * One session in Relay's look: who is in it and what they are doing, its
 * chat, the classic composer (one wiring with the classic page,
 * `useSessionComposer`), its open cards, its documents, and Pause / Resume /
 * Close. The chat, the composer and the documents are the classic
 * components themselves, not re-drawings; what this page does not carry —
 * roster and policy editing, the voice meeting, findings' actions, scheduled
 * runs, context history — is on the classic page it links to.
 *
 * Opening it starts nothing: unlike the classic page, it does not respawn a
 * dormant session (a Send does, as `broadcast_message` always has).
 */
export function SessionPage() {
  const { sessionId = "" } = useParams<{ sessionId: string }>();
  const navigate = useNavigate();
  const session = useTauriQuery<SessionInfo | null>("get_session", { sessionId }, { enabled: !!sessionId });
  const { participants, labels, hues, slugs } = useParticipantLabels(sessionId);
  const tray = useTauriQuery<TrayRow[]>("list_session_tray", { sessionId });
  const trayRows = useMemo(() => tray.data ?? [], [tray.data]);
  // Until the tray has been read — and whenever its read fails — nobody knows
  // whether an approval holds the session, so the composer is not offered:
  // an unread approval must not look like "none" (rc3 D33).
  const trayKnown = tray.data !== undefined && !tray.isError;
  const { data: halt = null } = useTauriQuery<SessionHalt | null>("get_session_halt", { sessionId });
  const { data: phaseRaw = null } = useTauriQuery<string | null>("get_session_phase", { sessionId });
  const phase = asPhase(phaseRaw);
  const { projectOf } = useSessionProjects(sessionId ? [sessionId] : []);
  const project = projectOf[sessionId];
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  const busy = useActivityStore((s) => s.busyBySession[sessionId]);
  const storedPause = useStoredPause(sessionId, activity);
  const { pendingApprovals, inputProps } = useSessionComposer(sessionId, trayRows);
  const [viewFile, setViewFile] = useState<{ sessionId: string; path: string } | null>(null);
  const onViewFile = useCallback((path: string) => setViewFile({ sessionId, path }), [sessionId]);
  const [openTraySignal, setOpenTraySignal] = useState(0);
  const openTray = useCallback(() => setOpenTraySignal((n) => n + 1), []);

  // The other open cards — questions, requests — answered on the spot; the
  // approvals take the composer's slot below (rc3 D33).
  const otherCards = useMemo(
    () => queueOrder((trayRows as unknown as Card[]).filter((r) => r.status === "pending" && isTrayItem(r))),
    [trayRows],
  );
  const slugOf = (key: string) => (Object.hasOwn(slugs, key) ? slugs[key]! : key);
  const busySlugs = new Set(
    Object.entries(busy ?? {})
      .filter(([, b]) => b)
      .map(([key]) => slugOf(key)),
  );

  const clearChat = useChatStore((s) => s.clear);
  useTauriEvent<{ session_id: string }>(
    "session:closed",
    (payload) => {
      if (payload.session_id !== sessionId) return;
      clearChat(sessionId);
      navigate(RELAY_BASE);
    },
    [sessionId, navigate, clearChat],
  );

  if (!session.data) {
    return (
      <div className="rl-sess rl-sessmsg">
        {session.isLoading ? (
          <p className="rl-empty">Reading the session…</p>
        ) : session.error ? (
          <p role="alert" className="rl-alert">
            The session could not be read: {session.error.message}
          </p>
        ) : (
          <p className="rl-empty">No session {sessionId}.</p>
        )}
      </div>
    );
  }
  const closed = session.data.closed_at !== null;
  const approval = pendingApprovals[0] as unknown as Card | undefined;

  return (
    <div className="rl-sess">
      <header className="rl-sesshead">
        <div className="rl-sesstitle">
          <h2>{session.data.title || "Untitled session"}</h2>
          {project !== undefined && <span className="rl-achip">{project ?? "No project"}</span>}
          <span className="rl-achip">{phase ? `Phase: ${phase}` : "No phase recorded"}</span>
          {closed && <span className="rl-achip">Closed</span>}
          <Link className="rl-sessclassic" to={classicSessionPath(sessionId)}>
            Open the classic page
          </Link>
        </div>
        <ul className="rl-roster" aria-label="Who is in this session">
          {participants.map((p) => (
            <li key={p.slug} data-state={!p.enabled ? "off" : busySlugs.has(p.slug) ? "busy" : "idle"}>
              <span>{participantLabel(p)}</span>
              <small>
                {!p.enabled
                  ? "disabled"
                  : busySlugs.has(p.slug)
                    ? "working"
                    : p.participation_mode === "on_mention"
                      ? "on mention"
                      : "not working"}
              </small>
            </li>
          ))}
        </ul>
        {closed ? (
          <p className="rl-sessline">Closed; its record stays readable here.</p>
        ) : (
          <SessionControls sessionId={sessionId} noun="session" />
        )}
      </header>
      <div className="rl-sessbody rl-hosted bg-background text-on-surface">
        <section className="rl-sesschat" aria-label="Chat">
          <div className="rl-sesslog">
            <ChatPane sessionId={sessionId} onViewFile={onViewFile} />
          </div>
          {!closed && (
            <div className="rl-sessfoot">
              <HaltBanner
                halt={halt}
                rows={trayRows}
                label={(agent) => authorLabel(agent, labels)}
                hues={hues}
                onOpenTray={openTray}
              />
              {otherCards.length > 0 && (
                <div className="rl-sesscards" aria-label="Open cards">
                  {otherCards.map((c) => (
                    <QueueCard
                      key={c.choice_id}
                      card={c}
                      sessionTitle={session.data!.title || "Untitled session"}
                      onAnswered={() => {}}
                      linkSession={false}
                      onViewFile={onViewFile}
                    />
                  ))}
                </div>
              )}
              <WorkHoldBanner
                sessionId={sessionId}
                busyLabels={Object.entries(busy ?? {})
                  .filter(([, isBusy]) => isBusy)
                  .map(([key]) => authorLabel(key, labels))}
              />
              {!trayKnown ? (
                tray.isError ? (
                  <div role="alert" className="rl-alert rl-sesstray">
                    <p>
                      The session&apos;s cards could not be read ({tray.error?.message}), so whether an approval holds it
                      is unknown: the composer waits for that read.
                    </p>
                    <button type="button" className="rl-soft" onClick={() => void tray.refetch()}>
                      Read again
                    </button>{" "}
                    <Link to={classicSessionPath(sessionId)}>Open the classic page</Link>
                  </div>
                ) : (
                  <p className="rl-sessline">Reading the session&apos;s cards…</p>
                )
              ) : approval ? (
                <div aria-label="Approval">
                  {pendingApprovals.length > 1 && (
                    <p className="rl-sessline">
                      {pendingApprovals.length} approvals wait; the oldest is first.
                    </p>
                  )}
                  <QueueCard
                    key={approval.choice_id}
                    card={approval}
                    sessionTitle={session.data.title || "Untitled session"}
                    onAnswered={() => {}}
                    linkSession={false}
                    onViewFile={onViewFile}
                  />
                </div>
              ) : (
                <ChatInput
                  key={sessionId}
                  {...inputProps}
                  placeholder="Broadcast to every participant…"
                  activity={activity}
                  busy={busy}
                  busyLabel={(key) => authorLabel(key, labels)}
                  busySlug={slugOf}
                  authorHues={hues}
                  mentionables={participants
                    .filter((p) => p.enabled)
                    .map((p) => ({ slug: p.slug, label: participantLabel(p) }))}
                  pausedBy={pausedByLine(storedPause)}
                />
              )}
            </div>
          )}
        </section>
        <section className="rl-sessdocs" aria-label="Documents">
          <DocumentPane sessionId={sessionId} sessionPhase={phase} openTraySignal={openTraySignal} />
        </section>
      </div>
      <FileViewerDialog target={viewFile} onClose={() => setViewFile(null)} />
    </div>
  );
}
