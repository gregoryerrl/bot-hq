import { invoke } from "@tauri-apps/api/core";
import { useTauriEvent } from "./useTauriEvent";
import { runHideGuards } from "../lib/hideGuards";

/**
 * The page's side of hiding the window to the menu bar (`src/menu_bar.rs`).
 *
 * When a close of the window is to be a hiding, the app hides nothing: it
 * says `menu-bar:hiding` with a number, and waits a few seconds for the
 * answer. This runs the page's hide guards (`lib/hideGuards.ts`) and answers
 * with that number once all of them are done. When a guard fails there is no
 * answer, so the window stays: a window that may still be listening is not
 * hidden.
 *
 * Mounted once, for the whole page.
 */
export function useHideToMenuBar() {
  useTauriEvent<{ request: number }>("menu-bar:hiding", ({ request }) => {
    runHideGuards()
      .then(() => invoke<boolean>("menu_bar_hide_ready", { request }))
      .catch((failed) => {
        console.error("bot-hq's window is not hidden to the menu bar: something could not be put away first, or the app could not be told", failed);
      });
  });
}
