import { cardRow, onlyYouWords, type Card } from "./cards";
import { When } from "./When";
import { once } from "./once";

/** The mark of a card only the user in person may answer (`user_only_reason`),
 *  on every row that leads to one: a word, so that it does not rest on a
 *  colour. The row answers nothing; the card says why and where. `words`: where
 *  a line counts cards, how many of them (`onlyYouWords`). */
export const OnlyYouMark = ({ words = "only you" }: { words?: string }) => <b className="rl-onlymark">{words}</b>;

/** Before what a session waits on: how many of its cards are the user's alone. */
export function OnlyYouOf({ rows, sessionId }: { rows: readonly Card[]; sessionId: string }) {
  const words = onlyYouWords(rows, sessionId);
  return (
    words && (
      <>
        <OnlyYouMark words={words} />
        {" · "}
      </>
    )
  );
}

/** What a card is, as every row of it says it, its mark included. */
export function CardWhat({ card }: { card: Card }) {
  return (
    <>
      {cardRow(card).what}
      {card.user_only_reason && (
        <>
          {" · "}
          <OnlyYouMark />
        </>
      )}
    </>
  );
}

export function StagedMark() {
  return <small className="rl-stagedmark">Staged · delivered when the turn ends</small>;
}

/** One open card as a row of four lines at most; a double click opens it and no
 *  more. `of`: whose it is, where that is not plain. */
export function CardRow({ card, of, age, expanded, staged, onClick }: {
  card: Card;
  of?: string;
  age?: boolean;
  expanded?: boolean;
  staged?: boolean;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      className="rl-rcard rl-opens"
      data-rl-item
      aria-expanded={expanded}
      onClick={once(onClick)}
    >
      {age ? (
        // The age changing must never move a card’s answers under the mouse.
        <small className="rl-cardmeta">
          <span><CardWhat card={card} /></span>
          <When at={card.asked_at} age />
          {of && <span className="rl-cardowner" title={of}>{of}</span>}
        </small>
      ) : (
        <small>
          <CardWhat card={card} />
          {of && ` · ${of}`}
        </small>
      )}
      {staged && <StagedMark />}
      {/* Its card stands whole under an open row, and where a closed one leads. */}
      <strong className={expanded ? "rl-clamp2" : "rl-clamp4"}>{cardRow(card).line}</strong>
    </button>
  );
}

/** Hands `el` the focus, unless the user is typing somewhere. */
export function focusOf(el: HTMLElement | null | undefined, how?: FocusOptions) {
  if (!document.activeElement?.matches("input, textarea, select, [contenteditable]")) el?.focus(how);
}
