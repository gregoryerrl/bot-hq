import type { ComponentProps } from "react";
import { ONLY_YOU_REFUSED, ONLY_YOU_WHERE, useOnlyYou } from "../relay/onlyYou";
import { ConfirmDialog } from "./ConfirmDialog";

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

/** The question before a card is discarded or its run cancelled, drawn while it
 *  is asked. Its Confirm is the step that acts: on a card for the user alone it
 *  takes only their own press, as the button that asked does. */
export function CardConfirm({
  card,
  message,
  onConfirm,
  ...dialog
}: Omit<ComponentProps<typeof ConfirmDialog>, "open"> & { card: Parameters<typeof useOnlyYou>[0] }) {
  const { own, refused } = useOnlyYou(card);
  return (
    <ConfirmDialog
      open
      {...dialog}
      onConfirm={own(onConfirm)}
      message={
        <>
          {message}
          {refused && (
            <p role="alert" className="mt-2 font-code-sm text-code-sm text-error">
              {ONLY_YOU_REFUSED}
            </p>
          )}
        </>
      }
    />
  );
}
