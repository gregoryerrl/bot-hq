/**
 * What Relay's frame gives to the pages in it: whether the window has room for
 * a conversation with something beside it, the last global page as the way back
 * from a project, and the "+ Session" dialog.
 */
import { createContext, useSyncExternalStore } from "react";
import { DESK, type Origin } from "./BackLink";

function watchWindow(change: () => void) {
  window.addEventListener("resize", change);
  return () => window.removeEventListener("resize", change);
}

// A conversation of 580 px, a pane of 472, and their margins.
const fits = () => window.innerWidth >= 1100 && window.innerHeight >= 600;

/** Is there room for two columns? Else one surface is shown at a time. */
export const useWide = () => useSyncExternalStore(watchWindow, fits);

/** The last page that is no project's, session's or task's (`RelayApp`). */
export const HomeContext = createContext<Origin>(DESK);

/** Opens the New session dialog for a project. */
export const NewSessionContext = createContext<(project: string | null) => void>(() => {});
