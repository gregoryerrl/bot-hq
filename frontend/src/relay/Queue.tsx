import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionInfo, SessionTrayView } from "../lib/bindings";
import { KIND_LABEL, cardKind, cardLine, decidedBy, ledger, ledgerWords, queueOrder } from "./cards";
import { QueueCard } from "./QueueCard";
import { relaySessionPath } from "./shellSetting";
import { FileViewerDialog } from "../components/FileViewerDialog";
import { readState, useNeeds } from "./useRelayData";
import { When } from "./When";

/** The open cards, in queue order, and whether the reads behind them answered. */
export function useQueue() {
  const needs = useNeeds();
  return { cards: queueOrder(needs.pending), reads: readState(needs.reads) };
}

/** Settled rows of every open session (`list_session_tray`, one read each). */
function useLedger(sessions: SessionInfo[]) {
  const results = useQueries({
    queries: sessions.map((s) => ({
      queryKey: ["list_session_tray", { sessionId: s.id }],
      queryFn: () => invoke<SessionTrayView[]>("list_session_tray", { sessionId: s.id }),
    })),
  });
  const reads = readState(results.map((r, i) => [`the cards of ${sessions[i]?.title ?? "a session"}`, r]));
  return { all: ledger(results.flatMap((r) => r.data ?? [])), reads };
}

/** How many answered cards are drawn at a time: the newest of those chosen,
 *  then further back. The read itself is whole. */
export const LEDGER_STEP = 50;
/** The ledger's filters, and what one with no card says. */
const WHOSE = [
  ["all", "All", "No answered cards in the open sessions."],
  ["you", "Answered by you", "No card of the open sessions was answered by you."],
  ["driver", "Answered by a Driver", "No card of the open sessions was answered by a Driver."],
  ["rest", "The rest", "Every settled card of the open sessions has a name on record."],
] as const;

function Ledger({ sessions, titleOf }: { sessions: SessionInfo[]; titleOf: (id: string) => string }) {
  const { all, reads } = useLedger(sessions);
  const [whose, setWhose] = useState<(typeof WHOSE)[number][0]>("all");
  const [drawn, setDrawn] = useState(LEDGER_STEP);
  if (reads.state === "loading") return <p className="rl-empty">Reading the answered cards…</p>;
  const of = (who: typeof whose) => (who === "all" ? all : all.filter((r) => (decidedBy(r) ?? "rest") === who));
  const chosen = of(whose);
  const rows = chosen.slice(0, drawn);
  const older = Math.min(LEDGER_STEP, chosen.length - rows.length);
  return (
    <div className="rl-ledger">
      {all.length > 0 && (
        <div className="rl-span" role="group" aria-label="Whose answers">
          {WHOSE.map(([who, words]) => (
            <button
              key={who}
              type="button"
              aria-pressed={whose === who}
              onClick={() => {
                setWhose(who);
                setDrawn(LEDGER_STEP);
              }}
            >
              {words} · {of(who).length}
            </button>
          ))}
        </div>
      )}
      {reads.state === "failed" && (
        <p className="rl-alert" role="alert">
          No answer from {reads.what.join(", ")}; their cards are not listed.
        </p>
      )}
      {rows.length === 0 && <p className="rl-empty">{WHOSE.find(([who]) => who === whose)![2]}</p>}
      {whose === "rest" && rows.length > 0 && (
        <p className="rl-note">Withdrawn, replaced by a newer card, settled by a rule, or answered with no name on record.</p>
      )}
      {older > 0 && (
        <p className="rl-note">
          The newest {rows.length} of {chosen.length}.
        </p>
      )}
      {rows.map((r) => {
        const { what, who } = ledgerWords(r, titleOf);
        const line = cardLine(r);
        // A row withdrawn or replaced can carry no time of its own.
        const at = r.answered_at ?? r.asked_at;
        return (
          <article key={r.choice_id} className="rl-receipt" aria-label={line}>
            <strong className="rl-clamp2" title={r.command_text ?? line}>
              {line}
            </strong>
            {r.command_text && !line.startsWith("Run: ") && <code title={r.command_text}>{r.command_text}</code>}
            <small>
              {KIND_LABEL[cardKind(r)]} · <Link to={relaySessionPath(r.session_id)}>{titleOf(r.session_id)}</Link> ·{" "}
              {r.answered_at ? "" : "asked "}
              <When at={at} />
            </small>
            <span>
              {what} — {who}
            </span>
          </article>
        );
      })}
      {older > 0 && (
        <button type="button" className="rl-soft" onClick={() => setDrawn(rows.length + LEDGER_STEP)}>
          Older · {older} more
        </button>
      )}
    </div>
  );
}

/**
 * The Queue: every open card, one at a time, answered on the spot; and the
 * Answered ledger with who decided each. A card stays selected by its id —
 * a refetch never moves the selection to another card, and after an answer
 * nothing else is focused or acts until the user picks the next card.
 */
export function Queue() {
  const { cards, reads } = useQueue();
  const { data: sessions } = useTauriQuery<SessionInfo[]>("list_sessions");
  const open = (sessions ?? []).filter((s) => !s.closed_at && !s.archived);
  // A decider's session can have closed since; its id is all that is left of
  // one the list no longer holds.
  const titleOf = (id: string) => sessions?.find((s) => s.id === id)?.title || id;
  const [params, setParams] = useSearchParams();
  const [tab, setTab] = useState<"open" | "answered">("open");
  const [answered, setAnswered] = useState<string[]>([]);
  const after = useRef<HTMLDivElement>(null);
  // The file a gate's command names, read before Approve (as the classic gate).
  const [viewFile, setViewFile] = useState<{ sessionId: string; path: string } | null>(null);

  const wanted = params.get("card");
  const wantedNow = useRef(wanted);
  wantedNow.current = wanted;
  const selectedId = wanted ?? cards[0]?.choice_id ?? null;
  const selected = cards.find((c) => c.choice_id === selectedId) ?? null;
  // Picking a card from the list (a click, or Enter on it) hands it the
  // focus, so its keys act on the card the user just chose — and only then.
  const focusPicked = useRef(false);
  const select = (id: string) => {
    focusPicked.current = true;
    setParams({ card: id }, { replace: true });
  };
  useEffect(() => {
    if (!focusPicked.current || !selected) return;
    focusPicked.current = false;
    document.querySelector<HTMLElement>(".rl-qcard")?.focus();
  }, [selected]);

  // Opened with no card named (the top bar's link): pin the first card the
  // user sees, so a refetch that puts a card ahead of it cannot swap it out
  // under a typed reason or a stale confirmation.
  const first = cards[0]?.choice_id;
  useEffect(() => {
    if (!wanted && first && reads.state === "ready") setParams({ card: first }, { replace: true });
  }, [wanted, first, reads.state, setParams]);

  const onAnswered = (id: string) => {
    setAnswered((a) => [...a, id]);
    // The answered card stays the selection (pinned above), so the next card
    // is never selected for the user. An answer that settles after the user
    // picked another card leaves that newer selection alone.
    // (A ref, not `setParams`' function form: that reads the params of the
    // render the answer started in, which still name the answered card.)
    if (!wantedNow.current) setParams({ card: id }, { replace: true });
  };
  const justAnswered = selectedId !== null && !selected && answered.includes(selectedId);
  useEffect(() => {
    if (justAnswered) after.current?.focus();
  }, [justAnswered]);

  return (
    <div className="rl-queue">
      <div className="rl-inbar">
        <h1>Queue</h1>
        <button type="button" aria-pressed={tab === "open"} onClick={() => setTab("open")}>
          Open · {reads.state === "ready" ? cards.length : "…"}
        </button>
        <button type="button" aria-pressed={tab === "answered"} onClick={() => setTab("answered")}>
          Answered
        </button>
        {tab === "open" && <span>A and X act on a focused gate; 1–9 pick a focused question's option.</span>}
      </div>
      {tab === "answered" ? (
        <div className="rl-scroll rl-qscroll">
          <Ledger sessions={open} titleOf={titleOf} />
        </div>
      ) : reads.state !== "ready" ? (
        <p className="rl-empty" role={reads.state === "failed" ? "alert" : undefined}>
          {reads.state === "loading"
            ? "Reading the queue…"
            : `No answer from ${reads.what.join(", ")}: the queue is not shown. The classic interface (Settings, Interface) reads the same records.`}
        </p>
      ) : (
        <div className="rl-inbox">
          {/* An empty list keeps its place: the page beside it says there is no card. */}
          <nav className="rl-inlist" aria-label="Open cards">
            {cards.map((c) => (
              <button
                key={c.choice_id}
                type="button"
                data-rl-item
                aria-pressed={c.choice_id === selectedId}
                onClick={() => select(c.choice_id)}
              >
                <small>
                  {KIND_LABEL[cardKind(c)]} · <When at={c.asked_at} age />
                </small>
                <strong title={cardLine(c)}>{cardLine(c)}</strong>
                <small>{titleOf(c.session_id)}</small>
              </button>
            ))}
          </nav>
          <div className="rl-scroll rl-qscroll">
            {selected ? (
              <QueueCard
                key={selected.choice_id}
                card={selected}
                sessionTitle={titleOf(selected.session_id)}
                onAnswered={onAnswered}
                onViewFile={(path) => setViewFile({ sessionId: selected.session_id, path })}
              />
            ) : justAnswered ? (
              <div className="rl-after" ref={after} tabIndex={-1}>
                <strong>Sent.</strong>
                <span>Nothing else acts until you pick the next card.</span>
              </div>
            ) : selectedId ? (
              <div className="rl-after">
                <strong>This card left the queue.</strong>
                <span>It was answered elsewhere, withdrawn or replaced; the Answered tab says which.</span>
              </div>
            ) : (
              <div className="rl-after">
                <strong>No card to answer.</strong>
              </div>
            )}
          </div>
        </div>
      )}
      <div className="rl-skin rl-over">
        <FileViewerDialog target={viewFile} onClose={() => setViewFile(null)} />
      </div>
    </div>
  );
}

