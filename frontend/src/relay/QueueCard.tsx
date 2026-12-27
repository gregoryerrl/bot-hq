import { useQueryClient } from "@tanstack/react-query";
import { forwardRef, useLayoutEffect, useRef, useState, type KeyboardEvent } from "react";
import { Link } from "react-router-dom";
import { errorMessage, useTauriQuery } from "../hooks/useInvoke";
import { CodeText } from "../components/CodeText";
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
import { InlineCode } from "./InlineCode";
import { inView } from "./inView";
import { CheckingStage, StagedNote } from "./MessageBox";
import { once } from "./once";
import { ONLY_YOU_REFUSED, ONLY_YOU_WHERE, useOnlyYou } from "./onlyYou";
import { relaySessionPath } from "./shellSetting";
import { settleCardDraft, useCardDraft } from "../stores/relayDrafts";
import { useAim } from "./useAim";
import { useStaged, useWorking } from "./useStaged";
import { When } from "./When";

/** A second press sooner than this after the answers came into view is of the
 *  same hurry as the first, by someone who has not read them. */
const SEEN_MS = 500;

/**
 * One open card, answered on the spot. Keyed by its `choice_id` by the
 * caller, so nothing typed or confirmed here can carry to another card.
 *
 * The truths it keeps (the brief, §2): a key acts only while this card holds
 * the focus and the button it presses is in view (`inView`), and never while
 * typing; one click sends exactly one answer (the
 * buttons lock while it is in flight), and the second click of a double click
 * none (`once`); no click of the mouse is taken until it has moved since the
 * card came or something on it or beside it changed (`useAim`); an aged
 * gate shows its exact command and asks again before the second call; Approve stays locked while the
 * reviewer has not read the request. Words typed in the card's own field
 * answer it only through the button beside them. A card marked for the user
 * alone takes nothing a script pressed (`useOnlyYou`).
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
  const { labels, names } = useParticipantLabels(card.session_id);
  const who = authorLabel(card.agent, labels) || "A participant";
  const kind = cardKind(card);
  const gate = kind === "urgent" || kind === "gate" || kind === "close";
  const close = kind === "close";
  const canonical = isCanonicalMenu(card.options);
  const locked = gate && approveLocked(card);
  const review = gate ? reviewWords(card, names) : null;

  const draft = useCardDraft(card);
  const { busy, text } = draft;
  const [error, setError] = useState<string | null>(null);
  const [discarding, setDiscarding] = useState(false);
  const [stale, setStale] = useState<{ picked: string; command: string; askedAt: string | null } | null>(null);
  const answers = useRef<HTMLDivElement>(null);
  // The answer a key asked for while its button was out of view.
  const [again, setAgain] = useState<number | null>(null);
  const { own: byOwner, refuse, refused } = useOnlyYou(card);
  const broughtAt = useRef(-Infinity);
  // The classic composer's lock: while a turn runs nothing the user sends
  // lands mid-turn, it is staged for the turn's end. An answer to a question is
  // a send; a gate's answer is not (the gate holds the turn).
  const working = useWorking(card.session_id) && !gate;
  const { staged, known, failed, retry, stage, takeBack } = useStaged(card.session_id);
  const mine = staged?.picks.find((p) => p.choice_id === card.choice_id);
  // This answer joins what is staged; what waits for its delivery after the
  // turn is not overtaken by a send.
  const held = !gate && (!known || (working ? !!mine : !!staged));
  // Each of these adds or takes a line, or puts other buttons in the place of
  // these, so what lies under a still mouse can be another answer by then.
  const aim = useAim(
    [
      beside,
      working,
      !!staged,
      !gate && known,
      !gate && failed,
      !!stale,
      discarding,
      !!error,
      !!text,
      again,
      refused,
      card.user_only_reason,
      card.prompt,
      review,
      ...(card.notes ?? []).map((n) => `${n.at}${n.outdated}`),
    ].join(" "),
  );

  const settle = async (
    send: () => Promise<boolean>,
    label: string,
    refused = "Not sent",
    outcome: Outcome = "sent",
  ) => {
    if (!draft.begin(label)) return;
    setError(null);
    try {
      if (await send()) {
        settleCardDraft(card.choice_id);
        await Promise.all([
          queryClient.invalidateQueries({ queryKey: ["list_pending_tray"] }),
          queryClient.invalidateQueries({ queryKey: ["list_session_tray"] }),
        ]);
        onAnswered(card.choice_id, outcome);
      }
    } catch (e) {
      setError(`${refused}: ${errorMessage(e)}`);
    } finally {
      draft.end();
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
            if (option === text.trim()) draft.clear();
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
        if (!card.options.includes(was)) draft.restore(was);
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

  /** What a key does, by the place of the button it presses among the answers:
   *  its press, where he can see that button. Where he cannot, the first press
   *  brings the answers into view and the card asks for the key again. */
  const byKey = (place: number, press: () => void) => {
    const button = answers.current?.children[place];
    if (button && !inView(button)) {
      answers.current?.scrollIntoView({ block: "nearest" });
      button.scrollIntoView({ block: "nearest" });
      broughtAt.current = performance.now();
      setAgain(place);
      return;
    }
    if (performance.now() - broughtAt.current < SEEN_MS) return;
    setAgain(null);
    press();
  };

  const onKey = (e: KeyboardEvent<HTMLElement>) => {
    // Only the card itself: a key pressed on one of its controls (Reject,
    // the reason field, the session link) is that control's, never a decision.
    // A key held down is one press.
    if (e.target !== e.currentTarget || e.repeat || e.metaKey || e.ctrlKey || e.altKey || busy || stale || discarding) return;
    const k = e.key.toLowerCase();
    if (gate && canonical) {
      if (k === "a" && !locked) {
        e.preventDefault();
        if (!refuse(e)) byKey(0, () => void resolve("Approve"));
      } else if (k === "x") {
        e.preventDefault();
        if (!refuse(e)) byKey(1, () => void resolve(rejectPick(text)));
      }
    } else if (!gate && !held && /^[1-9]$/.test(k)) {
      const place = Number(k) - 1;
      const option = card.options[place];
      if (option !== undefined) {
        e.preventDefault();
        if (!refuse(e)) byKey(place, () => void pick(option));
      }
    }
  };
  const cap = (place: number, key: string | number) => <kbd>{again === place ? `press ${key} again` : key}</kbd>;

  return (
    <section
      className={cn("rl-qcard", kind === "urgent" && "rl-stops", aim.unaimed && "rl-unaimed")}
      onClickCapture={aim.onClickCapture}
      tabIndex={0}
      aria-label={`${KIND_LABEL[kind]} from ${who}`}
      onKeyDown={onKey}
    >
      {aim.hint}
      <div className="rl-qhd">
        <span className={cn("rl-kindb", `rl-kind-${kind}`)}>{KIND_LABEL[kind]}</span>
        <span className="rl-qwho">
          {who}{linkSession && ` · ${sessionTitle}`}
        </span>
        <When at={card.asked_at} age className="rl-age" />
      </div>
      {card.urgent_reason && <p className="rl-urgent">{card.urgent_reason}</p>}
      {card.user_only_reason && (
        <p className="rl-only">
          <b>Only you:</b> {card.user_only_reason} <span>{ONLY_YOU_WHERE}</span>
        </p>
      )}
      <p className="rl-q">
        <InlineCode text={gate ? gateQuestion(card) : card.prompt} />
      </p>
      {card.command_text && (
        <pre className="rl-cmd" aria-label="The exact command">
          <CodeText text={card.command_text} />
        </pre>
      )}
      <ViewFiles command={card.command_text} onViewFile={onViewFile} />
      {(card.run_not_before || card.run_not_after) && (
        <p className="rl-rr">
          Starts only
          {card.run_not_before && (
            <>
              {" "}
              from <When at={card.run_not_before} />
            </>
          )}
          {card.run_not_after && (
            <>
              {" "}
              until <When at={card.run_not_after} />; once started, it may finish after that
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
            <button type="button" className="rl-solid" disabled={busy || (!gate && !known) || !!mine} onClick={byOwner(once(() => void discard()))}>
              {busy ? "Discarding…" : "Discard it"}
            </button>
            <button type="button" className="rl-soft" disabled={busy} onClick={() => setDiscarding(false)}>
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
          <pre className="rl-cmd">
            <CodeText text={stale.command} />
          </pre>
          <ViewFiles command={stale.command} onViewFile={onViewFile} />
          <div className="rl-acts">
            <button type="button" className="rl-solid" disabled={busy} onClick={byOwner(once(() => void resolve(stale.picked, true)))}>
              {stale.picked === "Approve" ? "Approve it as it stands" : "Send it as it stands"}
            </button>
            <button type="button" className="rl-soft" disabled={busy} onClick={() => setStale(null)}>
              Not now
            </button>
          </div>
        </div>
      ) : gate && canonical ? (
        <>
          <div className="rl-acts" ref={answers}>
            <button
              type="button"
              className="rl-solid"
              disabled={busy || locked}
              title={locked ? "Waiting for the reviewer's read" : undefined}
              onClick={byOwner(once(() => void resolve("Approve")))}
            >
              {draft.label === "Approve" ? (close ? "Closing…" : "Approving…") : close ? "Close the session" : "Approve"}
              {cap(0, "A")}
            </button>
            <button type="button" className="rl-soft" disabled={busy} onClick={byOwner(once(() => void resolve(rejectPick(text))))}>
              {draft.label?.startsWith("Reject") ? (close ? "Keeping open…" : "Rejecting…") : close ? "Keep open" : "Reject"}
              {cap(1, "X")}
            </button>
          </div>
          <input
            className="rl-input"
            value={text}
            onChange={(e) => draft.edit(e.target.value)}
            disabled={busy}
            aria-label={close ? "Next instruction" : "Rejection reason"}
            placeholder={close ? "next instruction, sent with Keep open (optional)" : "why? sent with Reject (optional)"}
          />
        </>
      ) : (
        <>
          {!gate &&
            (!known ? (
              <p className="rl-claim" role="status">
                {failed ? (
                  <>
                    Could not check staged answers.{" "}
                    <button type="button" className="rl-soft" onClick={() => void retry()}>Check again</button>
                  </>
                ) : <CheckingStage />}
              </p>
            ) : mine ? (
              <StagedNote
                staged={{ text: "", picks: [mine] }}
                working={working}
                busy={busy}
                own
                onTakeBack={once(() => void undoStage())}
              />
            ) : working ? (
              <p className="rl-claim" role="status">
                {staged
                  ? "The session is working. If you answer now, your answer goes out with what you staged for it already, when its turn ends."
                  : "The session is working. If you answer now, your answer waits until its turn ends, so it cuts nothing."}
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
            <div className="rl-opts" ref={answers}>
              {card.options.map((option, i) => (
                <button
                  key={option}
                  type="button"
                  className="rl-opt"
                  disabled={busy || held}
                  onClick={byOwner(once(() => void (gate ? resolve(option) : pick(option))))}
                >
                  {i < 9 && cap(i, i + 1)}
                  <span>{draft.label === option ? (working ? "Staging…" : "Sending…") : <InlineCode text={option} />}</span>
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
                value={text}
                onChange={(e) => draft.edit(e.target.value)}
                readOnly={busy}
                aria-label="Your own answer"
                placeholder={card.options.length > 0 ? "or answer in your own words" : "answer in your own words"}
              />
              <button
                type="button"
                className="rl-soft"
                disabled={busy || held || !text.trim()}
                onClick={byOwner(once(() => void pick(text.trim())))}
              >
                {working ? "Stage answer" : "Send answer"}
              </button>
            </div>
          )}
        </>
      )}
      {again !== null && (
        <span className="rl-sr" role="status">
          It was out of view: press {gate ? "AX"[again] : again + 1} again to answer.
        </span>
      )}
      {refused && (
        <p className="rl-alert" role="alert">
          {ONLY_YOU_REFUSED}
        </p>
      )}
      {error && (
        <p className="rl-alert" role="alert">
          {error}
        </p>
      )}
      {text && <small className="rl-note">Drafts are lost on restart.</small>}
      <div className="rl-ctx">
        {linkSession && <Link to={relaySessionPath(card.session_id)}>Open the session</Link>}
        {!discarding && (
          <button
            type="button"
            disabled={busy || (!gate && !known) || !!mine}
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

/** A pending list only says the card left. Look up the receipt for that
 * exact choice in its own session, never the next row in either list. */
export function useCardDeparture(id: string | null, open: Card | null | undefined, outcome?: Outcome) {
  const last = useRef<{ choice: string; session: string } | null>(null);
  useLayoutEffect(() => {
    if (open) last.current = { choice: open.choice_id, session: open.session_id };
  }, [open]);
  const sessionId = !open && !outcome && id && last.current?.choice === id ? last.current.session : null;
  const read = useTauriQuery<Card[]>("list_session_tray", { sessionId }, { enabled: !!sessionId, staleTime: 0 });
  if (!sessionId || !read.isSuccess) return;
  const receipt = read.data.find((r) => r.choice_id === id && r.session_id === sessionId);
  switch (receipt?.status) {
    case "withdrawn": return "Withdrawn.";
    case "superseded": return "Replaced by a newer card.";
    case "answered": return "Answered.";
    case "auto_resolved": return "Resolved automatically.";
  }
}

/** What stands where an open card stood once it is gone: how the user settled
 *  it, or that it left by another hand (`outcome` undefined); and, beside a list
 *  of them, how many others wait there (`waiting`). None is picked for the user. */
export const CardAfter = forwardRef<HTMLDivElement, {
  outcome: Outcome | undefined;
  waiting?: number;
  departure?: string;
}>(({ outcome, waiting = 0, departure }, ref) => (
  <div className="rl-after" ref={ref} tabIndex={-1}>
    <strong>{outcome === "sent" ? "Sent." : outcome ? "Discarded." : departure ?? "This card is not open any more."}</strong>
    <span>
      {outcome === undefined
        ? "See Answered in the Queue for open sessions. For closed sessions, use Find in record."
        : `${outcome === "sent" ? "" : "Nothing was sent to the agent. "}Nothing else acts until you pick the next card.`}
    </span>
    {waiting > 0 && <span>{waiting === 1 ? "1 card waits" : `${waiting} cards wait`} in the list of open cards.</span>}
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
