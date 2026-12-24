import type { CardNote } from "../lib/bindings";
import { noteWords } from "../lib/cardNotes";

/** What Drivers would pick on an open card, one paragraph each. Text alone:
 *  the card's own controls are the only way to answer it. */
export function CardNotes({ notes }: { notes: CardNote[] | undefined }) {
  return notes?.map((n) => {
    const { who, says } = noteWords(n);
    return (
      <p
        key={`${n.session_id}/${n.slug}`}
        data-testid="card-note"
        className="mt-1.5 whitespace-pre-wrap font-body-md text-body-md text-on-surface-variant [overflow-wrap:anywhere]"
      >
        <span className="text-secondary">{who}</span> {says}
      </p>
    );
  });
}
