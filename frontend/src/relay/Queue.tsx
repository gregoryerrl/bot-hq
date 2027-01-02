import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { Link, useLocation, useSearchParams } from "react-router-dom";
import { useTauriQuery } from "../hooks/useInvoke";
import type { SessionInfo, SessionTrayView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { answerReason } from "../lib/cardNotes";
import { useStagedCards } from "./useStaged";
import { CardWhat, OnlyYouMark, StagedMark } from "./CardRow";
import {
  KIND_LABEL,
  askedWithoutRead,
  cardKind,
  cardLine,
  decidedBy,
  deciderWords,
  isCanonicalMenu,
  ledger,
  ledgerWords,
  queueOrder,
  runFacts,
  type Card,
  type Outcome,
} from "./cards";
import { InlineCode } from "./InlineCode";
import { once } from "./once";
import { CardAfter, QueueCard, useCardDeparture } from "./QueueCard";
import { OpenCards } from "./OpenCards";
import { projectPath, relaySessionPath } from "./shellSetting";
import type { Station, Undriven } from "./stations";
import { isWhole, useWorkspace } from "./workspace";
import { CodeText } from "../components/CodeText";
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
      <p className="rl-note">Only the cards of the open sessions; Find in record (the / key) looks through the closed ones too.</p>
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
      {rows.map((r) => (
        <Receipt key={r.choice_id} row={r} titleOf={titleOf} />
      ))}
      {older > 0 && (
        <button type="button" className="rl-soft" onClick={() => setDrawn(rows.length + LEDGER_STEP)}>
          Older · {older} more
        </button>
      )}
    </div>
  );
}

/** One settled card: what was asked, on two lines until it is opened, then
 *  whole with its command; and what became of it. */
function Receipt({ row: r, titleOf }: { row: SessionTrayView; titleOf: (id: string) => string }) {
  const [open, setOpen] = useState(false);
  const { labels, names } = useParticipantLabels(r.status === "withdrawn" || r.reviewed_by ? r.session_id : "");
  const { read, ended, failed } = runFacts(r, names);
  const line = cardLine(r);
  // A gate's own Approve and Reject say nothing that its answer does not; a
  // plain request's are what its asker offered.
  const others = isCanonicalMenu(r.options) && cardKind(r) !== "request" ? [] : r.options.filter((option) => option !== r.picked_option);
  return (
    <article className="rl-receipt" aria-label={line}>
      <button type="button" className="rl-asked rl-opens" aria-expanded={open} onClick={once(() => setOpen(!open))}>
        <strong className={open ? undefined : "rl-clamp2"}>{open ? <InlineCode text={askedWithoutRead(r)} /> : line}</strong>
      </button>
      {r.command_text &&
        (open ? (
          <pre className="rl-cmd">
            <CodeText text={r.command_text ?? ""} />
          </pre>
        ) : (
          !line.startsWith("Run: ") && <code title={r.command_text}>{r.command_text}</code>
        ))}
      <small>
        {/* A row withdrawn or replaced can carry no time of its own. */}
        {KIND_LABEL[cardKind(r)]}
        {r.user_only_reason && (
          <>
            , marked <OnlyYouMark />
          </>
        )}{" "}
        · {r.answered_at ? "" : "asked "}
        <When at={r.answered_at ?? r.asked_at} /> ·{" "}
        <Link to={relaySessionPath(r.session_id)} title={titleOf(r.session_id)}>
          {titleOf(r.session_id)}
        </Link>
      </small>
      <span>
        <InlineCode text={ledgerWords(r, titleOf, (slug) => authorLabel(slug, labels))} />
      </span>
      {r.answer_why && r.decided_by && <p className="rl-rr">{answerReason(r, deciderWords(r.decided_by, titleOf))}</p>}
      {open && others.length > 0 && (
        <div className="rl-offered">
          <small>{others.length < r.options.length ? "Not picked" : "What it offered"}</small>
          <ul>
            {others.map((option) => (
              <li key={option}>
                <InlineCode text={option} />
              </li>
            ))}
          </ul>
        </div>
      )}
      {read && <p className="rl-rr">{read}</p>}
      {ended && <p className={cn("rl-rr", failed ? "rl-no" : "rl-ok")}>{ended}</p>}
    </article>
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
  const { marked, count } = useStagedCards(cards);
  const subtotal = reads.state === "ready" && count ? ` (${count} staged)` : "";
  const { data: sessions } = useTauriQuery<SessionInfo[]>("list_sessions");
  const open = (sessions ?? []).filter((s) => !s.closed_at && !s.archived);
  // A decider's session can have closed since; its id is all that is left of
  // one the list no longer holds.
  const titleOf = (id: string) => sessions?.find((s) => s.id === id)?.title || id;
  const [params, setParams] = useSearchParams();
  const [tab, setTab] = useState<"open" | "answered">("open");
  const [settled, setSettled] = useState<Record<string, Outcome>>({});
  const after = useRef<HTMLDivElement>(null);
  const page = useRef<HTMLDivElement>(null);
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
    // This page's own: the Driver radio beside it can have a card open too.
    page.current?.querySelector<HTMLElement>(".rl-qcard")?.focus();
  }, [selected]);

  // Opened with no card named (the top bar's link): pin the first card the
  // user sees, so a refetch that puts a card ahead of it cannot swap it out
  // under a typed reason or a stale confirmation.
  const first = cards[0]?.choice_id;
  useEffect(() => {
    if (!wanted && first && reads.state === "ready") setParams({ card: first }, { replace: true });
  }, [wanted, first, reads.state, setParams]);

  const onAnswered = (id: string, outcome: Outcome) => {
    setSettled((s) => ({ ...s, [id]: outcome }));
    // The answered card stays the selection (pinned above), so the next card
    // is never selected for the user. An answer that settles after the user
    // picked another card leaves that newer selection alone.
    // (A ref, not `setParams`' function form: that reads the params of the
    // render the answer started in, which still name the answered card.)
    if (!wantedNow.current) setParams({ card: id }, { replace: true });
  };
  const departure = useCardDeparture(selectedId, selected, selectedId ? settled[selectedId] : undefined);
  const justAnswered = selectedId !== null && !selected && selectedId in settled;
  useEffect(() => {
    if (justAnswered) after.current?.focus();
  }, [justAnswered]);

  return (
    <div className="rl-queue" ref={page}>
      <div className="rl-inbar">
        <h1>Queue</h1>
        <button type="button" aria-pressed={tab === "open"} onClick={() => setTab("open")}>
          Open · {reads.state === "ready" ? cards.length : "…"}{subtotal}
        </button>
        <button type="button" aria-pressed={tab === "answered"} onClick={() => setTab("answered")}>
          Answered
        </button>
        {tab === "open" && <span>A and X act on a focused gate; 1–9 pick a focused question's option; each once its button is in view.</span>}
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
                  <CardWhat card={c} /> · <When at={c.asked_at} age />
                </small>
                {marked.has(c) && <StagedMark />}
                <strong title={cardLine(c)}>{cardLine(c)}</strong>
                <small>{titleOf(c.session_id)}</small>
              </button>
            ))}
          </nav>
          {/* Keyed: another card is shown from its top, not where the last one was scrolled to. */}
          <div key={selectedId} className="rl-scroll rl-qscroll">
            {selected ? (
              <QueueCard
                key={selected.choice_id}
                card={selected}
                beside={subtotal}
                sessionTitle={titleOf(selected.session_id)}
                onAnswered={onAnswered}
                onViewFile={(path) => setViewFile({ sessionId: selected.session_id, path })}
              />
            ) : selectedId ? (
              <CardAfter ref={after} outcome={settled[selectedId]} waiting={cards.length} departure={departure} />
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

/** The card an address names and that stands elsewhere, or cannot be placed. */
function OtherCard({ card, project }: { card: Card; project: string | null }) {
  const w = useWorkspace();
  const owner = w.owner(card.session_id);
  if (owner === undefined)
    return <p className="rl-empty">{w.reading ? "Reading whose card this is…" : "Which project this card belongs to could not be read."}</p>;
  // Its place has not been drawn anew since it came.
  if (owner === project) return <p className="rl-empty">Reading the card…</p>;
  const label = w.registry.projects.find((p) => p.name === owner)?.label;
  return (
    <p className="rl-empty" role="status">
      This card belongs to {label ?? "no project"}.{" "}
      <Link to={projectPath(owner, "queue", { card: card.choice_id })}>Open it there</Link>
    </p>
  );
}

/**
 * A project's Queue: its open cards, the urgent ones first, each answered where
 * it is read, and what became of the answered ones. Only its own cards come in
 * here, whatever an address names. `above`: where the pane begins.
 */
export function ProjectQueue({ project, place, above }: { project: string | null; place: Station | Undriven; above: string }) {
  const w = useWorkspace();
  const { key, state } = useLocation();
  const [params, setParams] = useSearchParams();
  const wanted = params.get("card");
  const answered = params.get("tab") === "answered";
  // The place can be as it last stood; the cards that are open are known.
  // Whose they are is asked anew too: a session can have moved to another
  // project since, and its card is answered there.
  const cards = w.desk.cards.filter((c) => w.owner(c.session_id) === project && place.yours.cards.some((y) => y.choice_id === c.choice_id));
  const { count } = useStagedCards(cards);
  const picked = useRef<string | null>(null);
  // A card that an address names takes the focus once, and only when it stood
  // here at that moment: one that is found later must not take a key that is
  // typed elsewhere.
  const visited = useRef<string | null>(null);
  if (visited.current !== key) {
    visited.current = key;
    const late = (state as { late?: boolean } | null)?.late;
    if (wanted && !late && cards.some((c) => c.choice_id === wanted)) picked.current = wanted;
  }
  const titleOf = (id: string) => w.desk.sessions.find((s) => s.id === id)?.title || id;
  const other = wanted === null || cards.some((c) => c.choice_id === wanted) ? undefined : w.desk.cards.find((c) => c.choice_id === wanted);
  const sessions = w.desk.sessions.filter((s) => w.owner(s.id) === project);
  return (
    <>
      <div className="rl-span rl-queuetabs" role="group" aria-label="Cards">
        <button type="button" aria-pressed={!answered} onClick={() => setParams({}, { replace: true })}>
          Open · {cards.length}
          {!!count && ` (${count} staged)`}
        </button>
        <button type="button" aria-pressed={answered} onClick={() => setParams({ tab: "answered" }, { replace: true })}>
          Answered
        </button>
      </div>
      {answered ? (
        <div className="rl-rscroll">
          <Ledger sessions={sessions} titleOf={titleOf} />
        </div>
      ) : other ? (
        <OtherCard card={other} project={project} />
      ) : cards.length === 0 && !wanted && !isWhole(w) ? (
        <p className="rl-empty">{w.reading ? "Reading the cards…" : "Not fully read: there can be cards that are not shown."}</p>
      ) : (
        <OpenCards
          cards={cards}
          open={{
            id: wanted,
            all: cards,
            titleOf,
            onOpen: (id) => {
              picked.current = id;
              setParams(id ? { card: id } : {}, { replace: true });
            },
            picked,
            above,
          }}
        />
      )}
    </>
  );
}
