import { cardRow, type Card } from "./cards";
import { once } from "./once";

/** One open card on one line; a double click opens it and no more. */
export function CardRow({ card, expanded, onClick }: { card: Card; expanded?: boolean; onClick: () => void }) {
  const { what, line } = cardRow(card);
  return (
    <button
      type="button"
      className="rl-rcard rl-opens"
      aria-expanded={expanded}
      onClick={once(onClick)}
    >
      <small>{what}</small>
      {/* Its card stands whole under an open row. */}
      <strong className={expanded ? "rl-clamp2" : undefined}>{line}</strong>
    </button>
  );
}

/** Hands `el` the focus, unless the user is typing somewhere. */
export function focusOf(el: HTMLElement | null | undefined, how?: FocusOptions) {
  if (!document.activeElement?.matches("input, textarea, select, [contenteditable]")) el?.focus(how);
}
