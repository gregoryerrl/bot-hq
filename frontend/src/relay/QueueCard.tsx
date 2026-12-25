import { useQueryClient } from "@tanstack/react-query";
import { forwardRef, useEffect, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import { fileArgsInCommand } from "../components/FileViewerDialog";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { noteWords } from "../lib/cardNotes";
import { formatRelative } from "../lib/time";
import { cn } from "../lib/cn";
import {
  KIND_LABEL,
  answerQuestion,
  approveLocked,
  cardKind,
  discardCard,
  gateQuestion,
  isCanonicalMenu,
  rejectPick,
  resolveGate,
  reviewWords,
  type Card,
  type Outcome,
} from "./cards";
import { StagedNote } from "./MessageBox";
import { once } from "./once";
import { relaySessionPath } from "./shellSetting";
import { useStaged, useWorking } from "./useStaged";
import { When } from "./When";

/** How far the mouse goes before a card that has just come takes its clicks. */
const AIMED_PX = 10;

/**
 * True from the moment a card comes until the mouse has moved or its wheel has
 * turned. A click that opens a card leaves the mouse over it, often on an
 * answer nobody aimed at. (A browser also reports a move when only the page
 * under the mouse changed, so the distance counts, not the event.)
 *
 * `standing` names what stands on the card and around it: when it changes, the
 * card's answers can have moved under a mouse that has not, and the wait
 * starts again.
 */
function useUnaimed(standing: string): boolean {
  const [unaimed, setUnaimed] = useState(true);
  const [stood, setStood] = useState(standing);
  if (stood !== standing) {
    setStood(standing);
    setUnaimed(true);
  }
  useEffect(() => {
    if (!unaimed) return;
    let from: { x: number; y: number } | null = null;
    const moved = (e: globalThis.MouseEvent) => {
      from ??= { x: e.clientX, y: e.clientY };
      if (Math.hypot(e.clientX - from.x, e.clientY - from.y) > AIMED_PX) setUnaimed(false);
    };
    // The run-out of a scroll from before the card came is not a new turn.
    let last = performance.now();
    const turned = () => {
      const now = performance.now();
      if (now - last > 200) setUnaimed(false);
      last = now;
    };
    window.addEventListener("mousemove", moved);
    window.addEventListener("wheel", turned, { passive: true });
    return () => {
      window.removeEventListener("mousemove", moved);
      window.removeEventListener("wheel", turned);
    };
  }, [unaimed, standing]);
  return unaimed;
}

/**
 * One open card, answered on the spot. Keyed by its `choice_id` by the
 * caller, so nothing typed or confirmed here can carry to another card.
 *
 * The truths it keeps (the brief, §2): a key acts only while this card holds
 * the focus and never while typing; one click sends exactly one answer (the
 * buttons lock while it is in flight), and the second click of a double click
 * none (`once`); no click of the mouse is taken until it has moved since the
 * card came or something on it or beside it changed (`useUnaimed`); an aged
 * gate shows its exact command and asks again before the second call; Approve stays locked while the
 * reviewer has not read the request. Words typed in the card's own field
 * answer it only through the button beside them.
 */
export function QueueCard({
  card,
  sessionTitle,
  onAnswered,
  linkSession = true,
  onViewFile,
  beside = "",
}: {
  card: Card;
  sessionTitle: string;
  /** Told once the backend took the answer, or the card was discarded. */
  onAnswered: (choiceId: string, outcome: Outcome) => void;
  /** False on the session's own page, where the link would lead back to it. */
  linkSession?: boolean;
  /** Opens a file the command names (`--body-file …`) so its body is read
   *  before Approve — the classic gate's viewer (`ApprovalGate`). */
  onViewFile?: (path: string) => void;
  /** What stands around the card and can move it when it changes. */
  beside?: string;
}) {
  const queryClient = useQueryClient();
  const { labels } = useParticipantLabels(card.session_id);
  const who = authorLabel(card.agent, labels) || "A participant";
  const kind = cardKind(card);
  const gate = kind === "urgent" || kind === "gate" || kind === "close";
  const close = kind === "close";
  const canonical = isCanonicalMenu(card.options);
  const locked = gate && approveLocked(card);
  const review = gate ? reviewWords(card) : null;

  const [busy, setBusy] = useState<string | null>(null);
  const inFlight = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const [own, setOwn] = useState("");
  const [discarding, setDiscarding] = useState(false);
  const [stale, setStale] = useState<{ picked: string; command: string; askedAt: string | null } | null>(null);
  const [reason, setReason] = useState("");
  // The classic composer's lock: while a turn runs nothing the user sends
  // lands mid-turn, it is staged for the turn's end. An answer to a question is
  // a send; a gate's answer is not (the gate holds the turn).
  const working = useWorking(card.session_id) && !gate;
  const { staged, known, stage, takeBack } = useStaged(card.session_id);
  const mine = staged?.picks.find((p) => p.choice_id === card.choice_id);
  // This answer joins what is staged; what waits for its delivery after the
  // turn is not overtaken by a send.
  const held = !gate && (working ? !known || !!mine : !!staged);
  // Each of these adds or takes a line, or puts other buttons in the place of
  // these, so what lies under a still mouse can be another answer by then.
  const unaimed = useUnaimed(
    [
      beside,
      working,
      !!staged,
      !!stale,
      discarding,
      !!error,
      review,
      ...(card.notes ?? []).map((n) => `${n.at}${n.outdated}`),
    ].join(" "),
  );
  // Where a click was not taken for it, so the card does not look dead.
  const [missed, setMissed] = useState<{ x: number; y: number } | null>(null);
  useEffect(() => {
    if (!unaimed) setMissed(null);
  }, [unaimed]);

  const settle = async (
    send: () => Promise<boolean>,
    label: string,
    refused = "Not sent",
    outcome: Outcome = "sent",
  ) => {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(label);
    setError(null);
    try {
      if (await send()) {
        await Promise.all([
          queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }),
          queryClient.invalidateQueries({ queryKey: ["list_session_tray"] }),
        ]);
        onAnswered(card.choice_id, outcome);
      }
    } catch (e) {
      setError(`${refused}: ${errorMessage(e)}`);
    } finally {
      inFlight.current = false;
      setBusy(null);
    }
  };

  const resolve = (picked: string, confirmStale = false) =>
    settle(async () => {
      const res = await resolveGate(card.choice_id, picked, confirmStale);
      if (res.kind === "needs_stale_confirm") {
        setStale({ picked, command: res.command || card.command_text || "", askedAt: res.asked_at ?? card.asked_at });
        return false;
      }
      return true;
    }, picked);

  const pick = (option: string) =>
    working
      ? settle(
          async () => {
            await stage("", [{ choice_id: card.choice_id, picked: option }]);
            setOwn("");
            // The card stays open until the turn's end delivers the answer.
            return false;
          },
          option,
          "Not staged",
        )
      : settle(async () => {
          await answerQuestion(card.session_id, card.choice_id, option);
          return true;
        }, option);

  const undoStage = () =>
    settle(
      async () => {
        const was = await takeBack(card.choice_id);
        if (!card.options.includes(was)) setOwn(was);
        return false;
      },
      "take back",
      "Not taken back",
    );

  const discard = () =>
    settle(
      async () => {
        await discardCard(card.choice_id);
        return true;
      },
      "discard",
      "Not discarded",
      "discarded",
    );

  const onKey = (e: KeyboardEvent<HTMLElement>) => {
    // Only the card itself: a key pressed on one of its controls (Reject,
    // the reason field, the session link) is that control's, never a decision.
    if (e.target !== e.currentTarget || e.metaKey || e.ctrlKey || e.altKey || busy || stale || discarding) return;
    const k = e.key.toLowerCase();
    if (gate && canonical) {
      if (k === "a" && !locked) {
        e.preventDefault();
        void resolve("Approve");
      } else if (k === "x") {
        e.preventDefault();
        void resolve(rejectPick(reason));
      }
    } else if (!gate && !held && /^[1-9]$/.test(k)) {
      const option = card.options[Number(k) - 1];
      if (option !== undefined) {
        e.preventDefault();
        void pick(option);
      }
    }
  };

  return (
    <section
      className={cn("rl-qcard", kind === "urgent" && "rl-stops", unaimed && "rl-unaimed")}
      // A click the keyboard makes has no `detail`: it is on what holds the focus.
      onClickCapture={(e) => {
        if (!unaimed || e.detail === 0) return;
        e.preventDefault();
        e.stopPropagation();
        // The second click of the double click that opened the card is no try.
        if (e.detail === 1) setMissed({ x: e.clientX, y: e.clientY });
      }}
      tabIndex={0}
      aria-label={`${KIND_LABEL[kind]} from ${who}`}
      onKeyDown={onKey}
    >
      {/* At the pointer, which has not moved: in view, and it moves nothing. */}
      {unaimed && missed && (
        <span role="status" className="rl-missed" style={{ left: missed.x, top: missed.y }}>
          Move the mouse first
        </span>
      )}
      <div className="rl-qhd">
        <span className={cn("rl-kindb", `rl-kind-${kind}`)}>{KIND_LABEL[kind]}</span>
        <span className="rl-qwho">
          {who} · {sessionTitle}
        </span>
        <When at={card.asked_at} age className="rl-age" />
      </div>
      {card.urgent_reason && <p className="rl-urgent">{card.urgent_reason}</p>}
      <p className="rl-q">{gate ? gateQuestion(card) : card.prompt}</p>
      {card.command_text && (
        <pre className="rl-cmd" aria-label="The exact command">
          {card.command_text}
        </pre>
      )}
      <ViewFiles command={card.command_text} onViewFile={onViewFile} />
      {(card.run_not_before || card.run_not_after) && (
        <p className="rl-rr">
          Runs only
          {card.run_not_before && (
            <>
              {" "}
              from <When at={card.run_not_before} />
            </>
          )}
          {card.run_not_after && (
            <>
              {" "}
              until <When at={card.run_not_after} />
            </>
          )}
        </p>
      )}
      {review && <p className={cn("rl-rr", locked ? "rl-no" : "rl-ok")}>{review}</p>}
      {card.notes?.map((n) => {
        const { who, says } = noteWords(n);
        return (
          <p key={`${n.session_id}/${n.slug}`} className="rl-dnote">
            <b>{who}</b> {says}
          </p>
        );
      })}

      {discarding ? (
        <div className="rl-stale" role="alert">
          <p>
            Discard this card? It is removed from your cards and nothing is sent to the agent: no answer, no rejection. It is not
            asked again unless the agent raises it again.
            {close
              ? " The session stays open."
              : gate && " It counts as not approved, so what it asks for does not run."}
          </p>
          <div className="rl-acts">
            <button type="button" className="rl-solid" disabled={!!busy} onClick={once(() => void discard())}>
              {busy ? "Discarding…" : "Discard it"}
            </button>
            <button type="button" className="rl-soft" disabled={!!busy} onClick={() => setDiscarding(false)}>
              Keep it
            </button>
          </div>
        </div>
      ) : stale ? (
        <div className="rl-stale" role="alert">
          <p>
            This request is from {stale.askedAt ? formatRelative(stale.askedAt) : "earlier"}; the repository may have
            moved since. It will run exactly:
          </p>
          <pre className="rl-cmd">{stale.command}</pre>
          <ViewFiles command={stale.command} onViewFile={onViewFile} />
          <div className="rl-acts">
            <button type="button" className="rl-solid" disabled={!!busy} onClick={once(() => void resolve(stale.picked, true))}>
              {stale.picked === "Approve" ? "Approve it as it stands" : "Send it as it stands"}
            </button>
            <button type="button" className="rl-soft" disabled={!!busy} onClick={() => setStale(null)}>
              Not now
            </button>
          </div>
        </div>
      ) : gate && canonical ? (
        <>
          <div className="rl-acts">
            <button
              type="button"
              className="rl-solid"
              disabled={!!busy || locked}
              title={locked ? "Waiting for the reviewer's read" : undefined}
              onClick={once(() => void resolve("Approve"))}
            >
              {busy === "Approve" ? (close ? "Closing…" : "Approving…") : close ? "Close the session" : "Approve"}
              <kbd>A</kbd>
            </button>
            <button type="button" className="rl-soft" disabled={!!busy} onClick={once(() => void resolve(rejectPick(reason)))}>
              {busy?.startsWith("Reject") ? (close ? "Keeping open…" : "Rejecting…") : close ? "Keep open" : "Reject"}
              <kbd>X</kbd>
            </button>
          </div>
          <input
            className="rl-input"
            value={reason}
            onChange={(e) => setReason(e.target.value)}
            disabled={!!busy}
            aria-label={close ? "Next instruction" : "Rejection reason"}
            placeholder={close ? "next instruction, sent with Keep open (optional)" : "why? sent with Reject (optional)"}
          />
        </>
      ) : (
        <>
          {!gate &&
            (mine ? (
              <StagedNote
                staged={{ text: "", picks: [mine] }}
                working={working}
                busy={!!busy}
                own
                onTakeBack={once(() => void undoStage())}
              />
            ) : working ? (
              <p className="rl-claim" role="status">
                The session is working: your answer is staged and delivered when its turn ends
                {staged ? ", with what is staged for it already" : ""}, so it cuts nothing.
              </p>
            ) : staged ? (
              <p className="rl-claim" role="status">
                What you staged for this session is not delivered yet; this card takes its answer after that.
              </p>
            ) : (
              <p className="rl-claim">
                {card.options.length > 0 && "Picking an option sends it at once. "}A session that is not running is
                started to read your answer, and a paused session can be released by it.
              </p>
            ))}
          {card.options.length > 0 && (
            <div className="rl-opts">
              {card.options.map((option, i) => (
                <button
                  key={option}
                  type="button"
                  className="rl-opt"
                  disabled={!!busy || held}
                  onClick={once(() => void (gate ? resolve(option) : pick(option)))}
                >
                  {i < 9 && <kbd>{i + 1}</kbd>}
                  {busy === option ? (working ? "Staging…" : "Sending…") : option}
                </button>
              ))}
            </div>
          )}
          {!gate && (
            // No Enter: words are sent by the button alone, so a line typed
            // here can grow and be read again first.
            <div className="rl-compose">
              <textarea
                className="rl-input"
                rows={2}
                value={own}
                onChange={(e) => setOwn(e.target.value)}
                readOnly={!!busy}
                aria-label="Your own answer"
                placeholder={card.options.length > 0 ? "or answer in your own words" : "answer in your own words"}
              />
              <button
                type="button"
                className="rl-soft"
                disabled={!!busy || held || !own.trim()}
                onClick={once(() => void pick(own.trim()))}
              >
                {working ? "Stage answer" : "Send answer"}
              </button>
            </div>
          )}
        </>
      )}
      {error && (
        <p className="rl-alert" role="alert">
          {error}
        </p>
      )}
      <div className="rl-ctx">
        {linkSession && <Link to={relaySessionPath(card.session_id)}>Open the session</Link>}
        {!discarding && (
          <button
            type="button"
            disabled={!!busy || !!mine}
            title={mine ?"Take the staged answer back first" : undefined}
            onClick={() => setDiscarding(true)}
          >
            Discard
          </button>
        )}
      </div>
    </section>
  );
}

/** What stands where an open card stood once it is gone: how the user settled
 *  it, or that it left by another hand (`outcome` undefined). */
export const CardAfter = forwardRef<HTMLDivElement, { outcome: Outcome | undefined }>(({ outcome }, ref) => (
  <div className="rl-after" ref={ref} tabIndex={-1}>
    <strong>{outcome === "sent" ? "Sent." : outcome ? "Discarded." : "This card is not open any more."}</strong>
    <span>
      {outcome === undefined
        ? "It was answered, withdrawn or replaced; the Queue's Answered tab says which."
        : `${outcome === "sent" ? "" : "Nothing was sent to the agent. "}Nothing else acts until you pick the next card.`}
    </span>
  </div>
));
CardAfter.displayName = "CardAfter";

/** At most this many "View" buttons; the rest are counted, never dropped silently. */
const VIEW_FILES_CAP = 3;

/**
 * "View <file>" for each file a gated command names, as the classic gate
 * offers: a gate that shows only a path is a body approved unseen. Nothing
 * when the command names no file or no viewer is wired.
 */
function ViewFiles({ command, onViewFile }: { command: string | null | undefined; onViewFile?: (path: string) => void }) {
  if (!command || !onViewFile) return null;
  const files = fileArgsInCommand(command);
  if (files.length === 0) return null;
  const shown = files.slice(0, VIEW_FILES_CAP);
  const dropped = files.length - shown.length;
  return (
    <div className="rl-acts rl-files">
      {shown.map((file) => (
        <button key={file} type="button" className="rl-soft" onClick={() => onViewFile(file)}>
          View {file.split("/").pop()}
        </button>
      ))}
      {dropped > 0 && (
        <small>
          +{dropped} more file{dropped > 1 ? "s" : ""} in the command
        </small>
      )}
    </div>
  );
}
