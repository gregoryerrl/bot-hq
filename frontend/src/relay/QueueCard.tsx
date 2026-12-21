import { useQueryClient } from "@tanstack/react-query";
import { useRef, useState, type KeyboardEvent } from "react";
import { Link } from "react-router-dom";
import { errorMessage } from "../hooks/useInvoke";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { formatRelative } from "../lib/time";
import { cn } from "../lib/cn";
import {
  KIND_LABEL,
  answerQuestion,
  approveLocked,
  cardKind,
  gateQuestion,
  isCanonicalMenu,
  rejectPick,
  resolveGate,
  reviewWords,
  type Card,
} from "./cards";
import { HOSTED_BASE } from "./shellSetting";

const typing = (t: EventTarget) => t instanceof HTMLElement && /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName);

/**
 * One open card, answered on the spot. Keyed by its `choice_id` by the
 * caller, so nothing typed or confirmed here can carry to another card.
 *
 * The truths it keeps (the brief, §2): a key acts only while this card holds
 * the focus and never while typing; one click sends exactly one answer (the
 * buttons lock while it is in flight); an aged gate shows its exact command
 * and asks again before the second call; Approve stays locked while the
 * reviewer has not read the request.
 */
export function QueueCard({
  card,
  sessionTitle,
  onAnswered,
}: {
  card: Card;
  sessionTitle: string;
  /** Told once the backend took the answer. */
  onAnswered: (choiceId: string) => void;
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
  const [stale, setStale] = useState<{ picked: string; command: string; askedAt: string | null } | null>(null);
  const [reason, setReason] = useState("");
  const [note, setNote] = useState("");

  const settle = async (send: () => Promise<boolean>, label: string) => {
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
        onAnswered(card.choice_id);
      }
    } catch (e) {
      setError(errorMessage(e));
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
    settle(async () => {
      await answerQuestion(card.session_id, card.choice_id, option, note.trim());
      return true;
    }, option);

  const onKey = (e: KeyboardEvent<HTMLElement>) => {
    if (typing(e.target) || e.metaKey || e.ctrlKey || e.altKey || busy || stale) return;
    const k = e.key.toLowerCase();
    if (gate && canonical) {
      if (k === "a" && !locked) {
        e.preventDefault();
        void resolve("Approve");
      } else if (k === "x") {
        e.preventDefault();
        void resolve(rejectPick(reason));
      }
    } else if (!gate && /^[1-9]$/.test(k)) {
      const option = card.options[Number(k) - 1];
      if (option !== undefined) {
        e.preventDefault();
        void pick(option);
      }
    }
  };

  return (
    <section
      className={cn("rl-qcard", kind === "urgent" && "rl-stops")}
      tabIndex={0}
      aria-label={`${KIND_LABEL[kind]} from ${who}`}
      onKeyDown={onKey}
    >
      <div className="rl-qhd">
        <span className={cn("rl-kindb", `rl-kind-${kind}`)}>{KIND_LABEL[kind]}</span>
        <span className="rl-qwho">
          {who} · {sessionTitle}
        </span>
        <span className="rl-age" title={card.asked_at}>
          {formatRelative(card.asked_at)}
        </span>
      </div>
      {card.urgent_reason && <p className="rl-urgent">{card.urgent_reason}</p>}
      <p className="rl-q">{gate ? gateQuestion(card) : card.prompt}</p>
      {card.command_text && (
        <pre className="rl-cmd" aria-label="The exact command">
          {card.command_text}
        </pre>
      )}
      {(card.run_not_before || card.run_not_after) && (
        <p className="rl-rr">
          Runs only {card.run_not_before ? `from ${card.run_not_before} ` : ""}
          {card.run_not_after ? `until ${card.run_not_after}` : ""} (UTC)
        </p>
      )}
      {review && <p className={cn("rl-rr", locked ? "rl-no" : "rl-ok")}>{review}</p>}

      {stale ? (
        <div className="rl-stale" role="alert">
          <p>
            This request is from {stale.askedAt ? formatRelative(stale.askedAt) : "earlier"}; the repository may have
            moved since. It will run exactly:
          </p>
          <pre className="rl-cmd">{stale.command}</pre>
          <div className="rl-acts">
            <button type="button" className="rl-solid" disabled={!!busy} onClick={() => void resolve(stale.picked, true)}>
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
              onClick={() => void resolve("Approve")}
            >
              {busy === "Approve" ? (close ? "Closing…" : "Approving…") : close ? "Close the session" : "Approve"}
              <kbd>A</kbd>
            </button>
            <button type="button" className="rl-soft" disabled={!!busy} onClick={() => void resolve(rejectPick(reason))}>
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
      ) : card.options.length > 0 ? (
        <>
          {!gate && (
            <p className="rl-claim">
              Picking an option sends it at once. A session that is not running is started to read it, and a paused
              session can be released by it.
            </p>
          )}
          <div className="rl-opts">
            {card.options.map((option, i) => (
              <button
                key={option}
                type="button"
                className="rl-opt"
                disabled={!!busy}
                onClick={() => void (gate ? resolve(option) : pick(option))}
              >
                {i < 9 && <kbd>{i + 1}</kbd>}
                {busy === option ? "Sending…" : option}
              </button>
            ))}
          </div>
          {!gate && (
            <input
              className="rl-input"
              value={note}
              onChange={(e) => setNote(e.target.value)}
              disabled={!!busy}
              aria-label="Note sent with the answer"
              placeholder="a note sent with the answer (optional)"
            />
          )}
        </>
      ) : (
        <p className="rl-claim">This card has no options to pick; answer it in the session.</p>
      )}
      {error && (
        <p className="rl-alert" role="alert">
          Not sent: {error}
        </p>
      )}
      <p className="rl-ctx">
        <Link to={`${HOSTED_BASE}/sessions/${encodeURIComponent(card.session_id)}`}>Open the session</Link>
      </p>
    </section>
  );
}
