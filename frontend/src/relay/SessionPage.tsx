import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Link, useLocation, useNavigate, useParams, useSearchParams } from "react-router-dom";
import { useQueryClient } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import { useTauriEvent } from "../hooks/useTauriEvent";
import { useSessionComposer } from "../hooks/useSessionComposer";
import { useSessionHalt } from "../hooks/useSessionHalts";
import { ChatPane } from "../components/ChatPane";
import { ChatInput } from "../components/ChatInput";
import { ClosedSessionBar } from "../components/ClosedSessionBar";
import { ContextMeter } from "../components/ContextMeter";
import { DocumentPane } from "../components/DocumentPane";
import { HaltBanner, isTrayItem, type TrayRow } from "../components/HaltBanner";
import { HealthDot } from "../components/HealthDot";
import { FileViewerDialog } from "../components/FileViewerDialog";
import { MeetingDialog } from "../components/MeetingDialog";
import { ScheduledRuns } from "../components/ScheduledRuns";
import { WorkHoldBanner, type MeetingHoldView } from "../components/WorkHoldBanner";
import { type Phase } from "../components/PhasePill";
import { SessionPolicyPanel } from "../app/SessionPolicyPanel";
import { PHASE_NAMES } from "../lib/phase";
import type { SessionInfo } from "../lib/bindings";
import { cn } from "../lib/cn";
import type { DocPlace } from "../lib/docPlace";
import { driverMoves } from "../lib/heldBy";
import { authorLabel, participantLabel, participantRuntime, useParticipantLabels } from "../lib/participants";
import { pausedByLine } from "../lib/pause";
import { runningTool } from "../lib/runningTool";
import { formatShort } from "../lib/time";
import { useStoredPause } from "../hooks/useStoredPause";
import { busyBySlot, NOT_RUNNING } from "../stores/runtime";
import { useActivityStore } from "../stores/activity";
import { useChatStore } from "../stores/chat";
import { useContextStore } from "../stores/context";
import { useHealthStore } from "../stores/health";
import { HEALTH_WORDS } from "./agentState";
import { BackLink } from "./BackLink";
import { CardRow, focusOf } from "./CardRow";
import { queueOrder, type Card, type Outcome } from "./cards";
import { recordSpot } from "./findModel";
import { CardAfter, QueueCard } from "./QueueCard";
import { RecordPage } from "./RecordPage";
import { ControlAsk, ControlButtons, useSessionControls } from "./SessionControls";
import { SessionFindings } from "./SessionFindings";
import { HOSTED_BASE, RELAY_BASE } from "./shellSetting";
import { useAim } from "./useAim";
import { useSessionProjects } from "./useRelayData";
import { When } from "./When";

/** The classic session page, hosted unchanged inside Relay. */
export const classicSessionPath = (id: string) => `${HOSTED_BASE}/sessions/${encodeURIComponent(id)}`;

/** The part of the document that was opened from Find in record, carried by the
 *  navigation. */
const docPlaceIn = (state: unknown): DocPlace | null => (state as { docPlace?: DocPlace } | null)?.docPlace ?? null;

const asPhase = (raw: string | null | undefined): Phase | null => {
  const lower = raw?.toLowerCase();
  return lower && PHASE_NAMES.includes(lower as Phase) ? (lower as Phase) : null;
};

/**
 * The session's open questions and requests: one whole card, held by its id
 * until the user picks another, and a row for each other one under it. So no
 * card moves up into the place of one that was just answered.
 */
function OpenCards({
  cards,
  title,
  onViewFile,
  beside,
  onPick,
}: {
  cards: Card[];
  title: string;
  onViewFile: (path: string) => void;
  beside: string;
  /** Told which card the user opened: the approval under it can move. */
  onPick: (choiceId: string) => void;
}) {
  const [openId, setOpenId] = useState(cards[0]!.choice_id);
  const [settled, setSettled] = useState<Record<string, Outcome>>({});
  const box = useRef<HTMLDivElement>(null);
  const after = useRef<HTMLDivElement>(null);
  const picked = useRef(false);
  const open = cards.find((c) => c.choice_id === openId);
  const outcome = open ? undefined : settled[openId];
  useEffect(() => {
    if (picked.current) focusOf(box.current?.querySelector<HTMLElement>(".rl-qcard"), { preventScroll: true });
    picked.current = false;
  }, [openId]);
  useEffect(() => {
    if (outcome) focusOf(after.current);
  }, [outcome]);
  // Another card is shown from its top, not where the last one was scrolled to.
  useLayoutEffect(() => {
    const pane = box.current?.closest(".rl-sesswaits");
    if (pane) pane.scrollTop = 0;
  }, [openId]);
  return (
    <div ref={box} className="rl-sesscards" aria-label="Open cards">
      {open ? (
        <QueueCard
          key={open.choice_id}
          card={open}
          sessionTitle={title}
          onAnswered={(id, how) => setSettled((s) => ({ ...s, [id]: how }))}
          linkSession={false}
          onViewFile={onViewFile}
          beside={beside}
        />
      ) : (
        <CardAfter ref={after} outcome={outcome} />
      )}
      {cards
        .filter((c) => c !== open)
        .map((c) => (
          <CardRow
            key={c.choice_id}
            card={c}
            expanded={false}
            onClick={() => {
              picked.current = true;
              setOpenId(c.choice_id);
              onPick(c.choice_id);
            }}
          />
        ))}
    </div>
  );
}

/**
 * One session in Relay's look: who is in it and what they are doing (each
 * participant's health and context meter), its phase (the user's own advance,
 * `advance_session_phase`), its title (renamed with `rename_session`), its
 * findings, the voice meeting and the session's settings (the classic
 * dialogs), Pause / Resume / Close, its chat, its scheduled runs, the classic
 * composer (one wiring with the classic page, `useSessionComposer`), its open
 * cards, its documents, and for a closed session the classic Reopen. The chat,
 * the composer, the documents and the dialogs are the classic components
 * themselves, not re-drawings. A participant's context history and the split
 * resize stay on the classic page it links to.
 *
 * Opening it starts nothing: unlike the classic page, it does not respawn a
 * dormant session (a Send does, as `broadcast_message` always has).
 *
 * An address that names a place in the record (`?at=`, `?when=`: Find in
 * record) draws that view instead (`RecordPage`), and none of the above.
 */
export function SessionPage() {
  const { sessionId = "" } = useParams<{ sessionId: string }>();
  const [search] = useSearchParams();
  const spot = recordSpot(search);
  if (spot) return <RecordPage key={`${sessionId} ${search}`} sessionId={sessionId} spot={spot} />;
  // One page instance per session: a confirmation, a rename in progress or an
  // open dialog belongs to the session it was opened on, and must not survive
  // a move to another session — a Close confirmed there would close this one.
  return <SessionPageOf key={sessionId} sessionId={sessionId} />;
}

/** Subscribe only to the outstanding-call flag. An unanswered call does not
 * show that a process is still running, or that its participant has a turn. */
function PendingTool({ sessionId, slug }: { sessionId: string; slug: string }) {
  const waiting = useChatStore((s) => !!runningTool(s.messages[sessionId], slug));
  return waiting ? " · Awaiting tool result" : null;
}

function SessionPageOf({ sessionId }: { sessionId: string }) {
  const navigate = useNavigate();
  const [search] = useSearchParams();
  const location = useLocation();
  const queryClient = useQueryClient();
  const session = useTauriQuery<SessionInfo | null>("get_session", { sessionId }, { enabled: !!sessionId });
  // Only the list carries the time of a session's last message.
  const listed = useTauriQuery<SessionInfo[]>("list_sessions");
  const lastSaidAt = listed.data?.find((s) => s.id === sessionId)?.last_message_at ?? null;
  const { participants, labels, hues, slugs } = useParticipantLabels(sessionId);
  const tray = useTauriQuery<TrayRow[]>("list_session_tray", { sessionId });
  const trayRows = useMemo(() => tray.data ?? [], [tray.data]);
  // Until the tray has been read — and whenever its read fails — nobody knows
  // whether an approval holds the session, so the composer is not offered:
  // an unread approval must not look like "none" (rc3 D33).
  const trayKnown = tray.data !== undefined && !tray.isError;
  const { data: halt = null } = useSessionHalt(sessionId);
  const { data: phaseRaw = null } = useTauriQuery<string | null>("get_session_phase", { sessionId });
  const phase = asPhase(phaseRaw);
  const { projectOf } = useSessionProjects(sessionId ? [sessionId] : []);
  const project = projectOf[sessionId];
  const activity = useActivityStore((s) => s.bySession[sessionId]);
  const busy = useActivityStore((s) => s.busyBySession[sessionId]);
  const health = useHealthStore((s) => s.bySession[sessionId]);
  const healthSince = useHealthStore((s) => s.sinceBySession[sessionId]);
  const agentContext = useContextStore((s) => s.bySession[sessionId]);
  const storedPause = useStoredPause(sessionId, activity);
  const { pendingApprovals, inputProps } = useSessionComposer(sessionId, trayRows);
  const [viewFile, setViewFile] = useState<{ sessionId: string; path: string } | null>(null);
  const onViewFile = useCallback((path: string) => setViewFile({ sessionId, path }), [sessionId]);
  const [openTraySignal, setOpenTraySignal] = useState(0);
  const openTray = useCallback(() => setOpenTraySignal((n) => n + 1), []);
  const controls = useSessionControls(sessionId);
  const { standing, runtime } = controls;
  // The roster itself says "not running". Keep the cards and halt beside it.
  const stateLine = runtime === null && participants.some(p => p.enabled) ? controls.waits : controls.line;
  const [meetingOpen, setMeetingOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  // The title being renamed (null: not renaming) and what the last header
  // change answered, when it failed.
  const [renaming, setRenaming] = useState<string | null>(null);
  const [headError, setHeadError] = useState<string | null>(null);
  // The phase picked in the menu, waiting for the user's yes: a pick alone
  // moves nothing, since a phase change ends a halt and tells every participant.
  const [phaseAsked, setPhaseAsked] = useState<Phase | null>(null);
  // A vote can move the phase there while the question stands: it is answered
  // then, and a later phase must not bring it back.
  if (phaseAsked !== null && phaseAsked === phase) setPhaseAsked(null);

  // The other open cards — questions, requests — answered on the spot; the
  // approvals take the composer's slot below (rc3 D33).
  const otherCards = useMemo(
    () => queueOrder((trayRows as unknown as Card[]).filter((r) => r.status === "pending" && isTrayItem(r))),
    [trayRows],
  );
  // What stands under the chat grows upward, so whatever comes or goes there
  // moves the open cards: rows of the tray, the halt, a work hold's banner, the
  // composer's Pause bar, or another card opened. Each makes them wait for the
  // mouse again.
  const [pickedCard, setPickedCard] = useState("");
  const { data: hold } = useTauriQuery<MeetingHoldView>("meeting_hold_get", { sessionId });
  const beside = [
    pickedCard,
    halt?.declared_at,
    hold?.hold?.active,
    activity === "paused",
    ...trayRows.filter((r) => r.status === "pending" || r.scheduled).map((r) => r.choice_id),
  ].join(" ");
  // Pause acts at one click and "Close…" asks: both wait for the mouse as they
  // do at the station, and again when something in the head moves them. The
  // question of "Close…" comes after a read, so it waits from when it comes.
  const aim = useAim(
    [session.data?.title, project, renaming !== null, phaseAsked, headError, stateLine, JSON.stringify(controls.confirm)].join(" "),
    { afterClick: true },
  );
  const slugOf = (key: string) => (Object.hasOwn(slugs, key) ? slugs[key]! : key);
  const busySlugs = new Set(
    Object.entries(busy ?? (runtime && !session.data?.closed_at ? busyBySlot(runtime) : {}))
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

  /** The classic page's rename: an empty or unchanged title writes nothing. */
  const commitRename = async () => {
    const next = (renaming ?? "").trim();
    setRenaming(null);
    if (!next || next === session.data?.title) return;
    setHeadError(null);
    try {
      await invoke("rename_session", { sessionId, title: next });
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["get_session"] }),
        queryClient.invalidateQueries({ queryKey: ["list_sessions"] }),
      ]);
    } catch (e) {
      setHeadError(`Title not changed: ${errorMessage(e)}`);
    }
  };
  /** The user's own advance of the phase — the same command the classic
   *  page's select calls; a refusal (an open gate, findings) is said. */
  const advance = async (target: Phase) => {
    setPhaseAsked(null);
    setHeadError(null);
    try {
      await invoke("advance_session_phase", { sessionId, target });
      await queryClient.invalidateQueries({ queryKey: ["get_session_phase", { sessionId }] });
    } catch (e) {
      setHeadError(`Phase not advanced: ${errorMessage(e)}`);
    }
  };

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
  const title = session.data.title || "Untitled session";

  return (
    <div className="rl-sess">
      <header className="rl-sesshead">
        <div className="rl-sesstitle">
          <BackLink />
          {renaming === null ? (
            <h2 title={title}>{title}</h2>
          ) : (
            <input
              className="rl-rename"
              aria-label="Session title"
              autoFocus
              value={renaming}
              onChange={(e) => setRenaming(e.target.value)}
              onBlur={() => void commitRename()}
              onKeyDown={(e) => {
                if (e.key === "Enter") void commitRename();
                else if (e.key === "Escape") setRenaming(null);
              }}
            />
          )}
          {project !== undefined && <span className="rl-achip">{project ?? "No project"}</span>}
          {closed && <span className="rl-achip">Closed</span>}
          <span className="rl-sesstools">
            {!closed && (
              <span className={cn("rl-sesscontrols", aim.unaimed && "rl-unaimed")} onClickCapture={aim.onClickCapture}>
                {aim.hint}
                <ControlButtons controls={controls} />
              </span>
            )}
            {!closed && renaming === null && (
              <button type="button" className="rl-soft" onClick={() => setRenaming(session.data!.title)}>
                Rename
              </button>
            )}
            {!closed && (
              <button type="button" className="rl-soft" onClick={() => setMeetingOpen(true)}>
                Meeting
              </button>
            )}
            <button type="button" className="rl-soft" aria-label="Session settings" onClick={() => setSettingsOpen(true)}>
              Settings
            </button>
            <Link
              className="rl-sessclassic"
              aria-label="Open the classic page"
              title="Open the classic page: context history and the split are there"
              to={classicSessionPath(sessionId)}
            >
              Classic page
            </Link>
          </span>
        </div>
        {!closed && phaseAsked !== null && (
          <div role="alertdialog" aria-label="Change the phase" className="rl-confirm rl-ask">
            <p>
              Move this session {phase ? `from ${phase} ` : ""}to {phaseAsked}? Its participants are told, and a halted
              session goes on from there.
            </p>
            <button type="button" className="rl-solid" onClick={() => void advance(phaseAsked)}>
              Move it to {phaseAsked}
            </button>
            <button type="button" className="rl-soft" autoFocus onClick={() => setPhaseAsked(null)}>
              {phase ? `Stay in ${phase}` : "Leave it"}
            </button>
          </div>
        )}
        {headError && (
          <p role="alert" className="rl-alert">
            {headError}
          </p>
        )}
        {!closed && (controls.confirm || controls.error) && (
          <div className={cn(aim.unaimed && "rl-unaimed")} onClickCapture={aim.onClickCapture}>
            <ControlAsk controls={controls} noun="session" title={title} />
          </div>
        )}
        <div className="rl-sessnow">
          {closed ? (
            <span className="rl-achip">{phase ? `Phase: ${phase}` : "No phase recorded"}</span>
          ) : (
            <label className="rl-phase">
              <span>Phase</span>
              <select
                aria-label="Session phase"
                value={phase ?? ""}
                onChange={(e) => setPhaseAsked(e.target.value as Phase)}
              >
                {phase === null && (
                  <option value="" disabled>
                    none recorded
                  </option>
                )}
                {PHASE_NAMES.map((name) => (
                  <option key={name} value={name}>
                    {name}
                  </option>
                ))}
              </select>
            </label>
          )}
          <ul className="rl-roster" aria-label="Who is in this session">
            {participants.map((p) => {
              const label = participantLabel(p);
              const dormant = !closed && p.enabled && runtime === null;
              const state = dormant ? "dormant" : participantRuntime(health, participants, p) ?? "running";
              const since = participantRuntime(healthSince, participants, p);
              return (
                <li key={p.slug} data-state={!p.enabled ? "off" : dormant ? "dormant" : busySlugs.has(p.slug) ? "busy" : "idle"}>
                  <HealthDot health={state} name={label} />
                  <span>{label}</span>
                  <small data-health={state}>
                    {!p.enabled
                      ? "disabled"
                      : state === "dormant"
                        ? NOT_RUNNING
                        : state !== "running"
                          ? HEALTH_WORDS[state]
                          : busySlugs.has(p.slug)
                            ? "working"
                            : p.participation_mode === "on_mention"
                              ? "on mention"
                              : activity === undefined && (closed || runtime === undefined)
                                ? "Turn unknown"
                                : "No active turn"}
                    {p.enabled && state === "running" && <PendingTool sessionId={sessionId} slug={p.slug} />}
                    {p.enabled && !dormant && state !== "running" && since !== undefined && (
                      <>
                        {" since "}
                        <When at={new Date(since).toISOString()} />
                      </>
                    )}
                  </small>
                  <ContextMeter context={participantRuntime(agentContext, participants, p)} name={label} />
                </li>
              );
            })}
          </ul>
          {!closed && stateLine && <p className="rl-sessstate">{stateLine}</p>}
          <SessionFindings sessionId={sessionId} nameOf={(agent) => authorLabel(agent, labels)} />
        </div>
      </header>
      <div className="rl-sessbody rl-hosted rl-skin">
        <section className="rl-sesschat" aria-label="Chat">
          <div className="rl-sesslog">
            <ChatPane sessionId={sessionId} onViewFile={onViewFile} foldNotices pendingToolLabel="Awaiting tool result" />
          </div>
          {closed ? (
            <ClosedSessionBar sessionId={sessionId} closedAt={session.data.closed_at!} />
          ) : (
            <div className="rl-sessfoot">
              <ScheduledRuns
                rows={trayRows}
                label={(agent) => authorLabel(agent, labels)}
                hues={hues}
                onCancel={async (choiceId) => {
                  await invoke("cancel_scheduled_gate", { choiceId });
                  await queryClient.invalidateQueries({ queryKey: ["list_session_tray", { sessionId }] });
                }}
              />
              {/* What the user answers stands first, the halt under it. */}
              <div className="rl-sesswaits">
                {otherCards.length > 0 && (
                  <OpenCards cards={otherCards} title={title} onViewFile={onViewFile} beside={beside} onPick={setPickedCard} />
                )}
                <HaltBanner
                  halt={halt}
                  // This read can answer before the list the standing rests on.
                  standing={standing === "none" && driverMoves(halt?.driver) ? "driver" : standing}
                  // With no halt it would only count the cards that stand above it.
                  rows={halt ? trayRows : []}
                  label={(agent) => authorLabel(agent, labels)}
                  hues={hues}
                  onOpenTray={openTray}
                />
              </div>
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
                <div aria-label="Approval" className="rl-sesswaits">
                  {pendingApprovals.length > 1 && (
                    <p className="rl-sessline">
                      {pendingApprovals.length} approvals wait; the oldest is first.
                    </p>
                  )}
                  <QueueCard
                    key={approval.choice_id}
                    card={approval}
                    sessionTitle={title}
                    onAnswered={() => {}}
                    linkSession={false}
                    onViewFile={onViewFile}
                    beside={beside}
                  />
                </div>
              ) : (
                <ChatInput
                  key={sessionId}
                  {...inputProps}
                  // Pause stands once, among the page's tools above.
                  onCancel={undefined}
                  // The Driver radio's composer stands beside this one.
                  placeholder="Message every participant of this session…"
                  sendLabel="Send to session"
                  activity={activity}
                  busy={busy}
                  busyLabel={(key) => authorLabel(key, labels)}
                  busySlug={slugOf}
                  authorHues={hues}
                  mentionables={participants
                    .filter((p) => p.enabled)
                    .map((p) => ({ slug: p.slug, label: participantLabel(p) }))}
                  pausedBy={pausedByLine(storedPause, formatShort)}
                />
              )}
            </div>
          )}
        </section>
        <section className="rl-sessdocs" aria-label="Documents">
          <DocumentPane
            sessionId={sessionId}
            sessionPhase={phase}
            openTraySignal={openTraySignal}
            openDoc={search.get("doc")}
            openDocAt={location.key}
            openDocPlace={docPlaceIn(location.state)}
            documents="menu"
            openNewest
            lastSaidAt={lastSaidAt}
          />
        </section>
      </div>
      <div className="rl-skin rl-over">
        <FileViewerDialog target={viewFile} onClose={() => setViewFile(null)} />
        {/* One instance per session, as on the classic page: no form state
            outlives the session it belongs to. */}
        <MeetingDialog key={sessionId} sessionId={sessionId} open={meetingOpen} onClose={() => setMeetingOpen(false)} />
        <SessionPolicyPanel sessionId={sessionId} open={settingsOpen} onClose={() => setSettingsOpen(false)} />
      </div>
    </div>
  );
}
