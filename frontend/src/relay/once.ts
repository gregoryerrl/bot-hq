import type { MouseEvent } from "react";

/** A click that acts, and not the second one of a double click: by then
 *  something else can stand under the pointer than what was aimed at. */
export const once = (act: () => void) => (e: MouseEvent) => {
  if (e.detail < 2) act();
};
