import { useQueries } from "@tanstack/react-query";
import { invoke } from "@tauri-apps/api/core";
import { useRef, useState } from "react";
import { Link, useLocation, useSearchParams } from "react-router-dom";
import type { SessionInfo, SessionTrayView } from "../lib/bindings";
import { cn } from "../lib/cn";
import { authorLabel, useParticipantLabels } from "../lib/participants";
import { answerReason } from "../lib/cardNotes";
import { useStagedCards } from "./useStaged";
import { OnlyYouMark } from "./CardRow";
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
  runFacts,
  type Card,
} from "./cards";
import { InlineCode } from "./InlineCode";
import { once } from "./once";
import { OpenCards } from "./OpenCards";
import { projectPath, relaySessionPath } from "./shellSetting";
import type { Station, Undriven } from "./stations";
import { isWhole, useWorkspace } from "./workspace";
import { CodeText } from "../components/CodeText";
import { readState } from "./useRelayData";
import { When } from "./When";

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
      <button type="button" className="rl-asked rl-opens" data-rl-item aria-expanded={open} onClick={once(() => setOpen(!open))}>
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
  const cards = w.desk.cards.filter((c) => place.yours.cards.some((y) => y.choice_id === c.choice_id));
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
