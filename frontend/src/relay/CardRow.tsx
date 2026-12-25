import { cardRow, type Card } from "./cards";
import { once } from "./once";

/** One open card as a row of four lines at most; a double click opens it and no
 *  more. `of`: whose it is, where that is not plain. */
export function CardRow({ card, of, expanded, onClick }: { card: Card; of?: string; expanded?: boolean; onClick: () => void }) {
  const { what, line } = cardRow(card);
  return (
    <button
      type="button"
      className="rl-rcard rl-opens"
      aria-expanded={expanded}
      onClick={once(onClick)}
    >
      <small>
        {what}
        {of && ` · ${of}`}
      </small>
      {/* Its card stands whole under an open row, and where a closed one leads. */}
      <strong className={expanded ? "rl-clamp2" : "rl-clamp4"}>{line}</strong>
    </button>
  );
}

/** Hands `el` the focus, unless the user is typing somewhere. */
export function focusOf(el: HTMLElement | null | undefined, how?: FocusOptions) {
  if (!document.activeElement?.matches("input, textarea, select, [contenteditable]")) el?.focus(how);
}
