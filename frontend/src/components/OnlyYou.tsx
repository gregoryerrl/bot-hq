import { ONLY_YOU_REFUSED, ONLY_YOU_WHERE } from "../relay/onlyYou";

/** On a card only the user in person may answer: why and where, and that a
 *  press which was not the user's own did nothing (`useOnlyYou`). */
export function OnlyYou({ reason, refused }: { reason: string | null | undefined; refused: boolean }) {
  if (!reason) return null;
  return (
    <>
      <p
        data-testid="card-only-you"
        className="mt-1.5 font-body-md text-body-md text-on-surface [overflow-wrap:anywhere]"
      >
        <span className="font-semibold text-tertiary">Only you:</span> {reason}{" "}
        <span className="text-on-surface-variant">{ONLY_YOU_WHERE}</span>
      </p>
      {refused && (
        <p role="alert" className="mt-1.5 font-code-sm text-code-sm text-error">
          {ONLY_YOU_REFUSED}
        </p>
      )}
    </>
  );
}
