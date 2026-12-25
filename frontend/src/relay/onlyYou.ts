import { useState, type SyntheticEvent } from "react";
import { byHand } from "./byHand";

/**
 * A card that only the user in person may answer (`user_only_reason`, #151).
 * The backend refuses a Driver's answer to it. The window tools press buttons
 * as the user does, so on such a card whatever answers it, stages an answer or
 * takes it away acts on a real press alone. Any other card stays as it is.
 *
 * Both interfaces use this one hook, so that they cannot differ in it.
 */
export function useOnlyYou(card: { choice_id: string; user_only_reason?: string | null } | undefined) {
  // The card it was refused on: the next one in the same place starts anew.
  const [refusedOn, setRefusedOn] = useState<string | null>(null);
  /** True when the event is no press of the user's own on a card that takes no other. */
  const refuse = (e: SyntheticEvent): boolean => {
    const no = !!card?.user_only_reason && !byHand(e.nativeEvent);
    setRefusedOn(no ? card.choice_id : null);
    return no;
  };
  /** The handler, for the user's own press. */
  const own =
    <E extends SyntheticEvent>(does: (e: E) => void) =>
    (e: E) => {
      if (!refuse(e)) does(e);
    };
  return { own, refuse, refused: !!card && refusedOn === card.choice_id };
}

/** What the card says of the mark, after "Only you: " and the reason. */
export const ONLY_YOU_WHERE = "Answer at the Mac.";

export const ONLY_YOU_REFUSED =
  "Not taken: only your own press answers this card. If somebody else may answer it, the agent that asked can withdraw it and ask again without the mark.";
