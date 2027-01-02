import { Fragment, useEffect, useRef, useState, type MutableRefObject } from "react";
import { FileViewerDialog } from "../components/FileViewerDialog";
import { CardRow, focusOf } from "./CardRow";
import type { Card, Outcome } from "./cards";
import { useRowStays } from "./inView";
import { CardAfter, QueueCard, useCardDeparture } from "./QueueCard";
import { useStagedCards } from "./useStaged";

/** The card open in the Cards pane, and how one is opened. */
export interface OpenCard {
  id: string | null;
  /** Every open card: the open one stays, also when its session moved to
   *  another station. */
  all: Card[];
  titleOf: (sessionId: string) => string;
  onOpen: (choiceId: string | null) => void;
  /** The card the user picked and whose focus is still owed. */
  picked: MutableRefObject<string | null>;
  /** Where the panes begin: a card moves with it. */
  above: string;
}

/**
 * The open cards of what stands here, the queue's urgent ones first. A row
 * opens its whole card under it, one at a time, and hands it the focus: its
 * keys act on the card the user just picked, and on no card that comes back or
 * opens while the user is typing elsewhere. After an answer nothing opens by
 * itself.
 */
export function OpenCards({ cards, open }: { cards: Card[]; open: OpenCard }) {
  const pane = useRef<HTMLDivElement>(null);
  const after = useRef<HTMLDivElement>(null);
  const [settled, setSettled] = useState<Record<string, Outcome>>({});
  const [viewFile, setViewFile] = useState<{ sessionId: string; path: string } | null>(null);
  const opened = open.all.find((c) => c.choice_id === open.id);
  const rows = opened && !cards.includes(opened) ? [opened, ...cards] : cards;
  const { marked } = useStagedCards(rows);
  const { picked } = open;
  useEffect(() => {
    if (!open.id || picked.current !== open.id) return;
    picked.current = null;
    focusOf(pane.current?.querySelector<HTMLElement>(".rl-qcard"), { preventScroll: true });
  }, [open.id, picked]);
  const outcome = !opened && open.id ? settled[open.id] : undefined;
  const departure = useCardDeparture(open.id, opened, outcome);
  useEffect(() => {
    if (outcome) focusOf(after.current);
  }, [outcome]);
  // The card's buttons do not move under the pointer. A pane with nothing to
  // scroll cannot make up for it, so the card also waits for the mouse
  // (`beside`).
  useRowStays(pane, open.id);
  return (
    <div className="rl-rscroll" ref={pane}>
      {open.id && !opened && <CardAfter ref={after} outcome={outcome} departure={departure} />}
      {rows.length === 0 && !open.id && <p className="rl-empty">No open cards.</p>}
      {rows.map((c, i) => (
        <Fragment key={c.choice_id}>
          <CardRow
            card={c}
            staged={marked.has(c)}
            of={open.titleOf(c.session_id)}
            age
            expanded={c === opened}
            onClick={() => open.onOpen(c === opened ? null : c.choice_id)}
          />
          {c === opened && (
            <QueueCard
              card={c}
              sessionTitle={open.titleOf(c.session_id)}
              onAnswered={(id, how) => setSettled((s) => ({ ...s, [id]: how }))}
              onViewFile={(path) => setViewFile({ sessionId: c.session_id, path })}
              beside={[open.above, ...rows.slice(0, i + 1).map((r) => r.choice_id + marked.has(r) + open.titleOf(r.session_id))].join(" ")}
            />
          )}
        </Fragment>
      ))}
      <div className="rl-skin rl-over">
        <FileViewerDialog target={viewFile} onClose={() => setViewFile(null)} />
      </div>
    </div>
  );
}
