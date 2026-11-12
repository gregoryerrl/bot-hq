// What has to be put away before bot-hq's window is hidden to the menu bar
// (the opt-in preference of `src/menu_bar.rs`): above all a meeting, with its
// microphone.
//
// The app hides nothing by itself. It asks the page, under a number, and
// hides the window only when the page has answered with that number
// (`hooks/useHideToMenuBar.ts`). The page answers once every guard that is
// registered here has run. A guard that fails means no answer, and a window
// that stays where it is: one that may still be listening is not hidden.

/** Something to put away before the window goes. Done when it returns, or when what it returns has settled. */
type Guard = () => void | Promise<void>;

const guards = new Set<Guard>();

/** Have `guard` run before the window is hidden, for as long as it is registered. Returns its taking away. */
export function registerHideGuard(guard: Guard): () => void {
  guards.add(guard);
  return () => {
    guards.delete(guard);
  };
}

/**
 * Run every guard that is registered now, and be done when all of them are.
 * Rejects when one of them throws or rejects; the others have been asked all
 * the same.
 */
export async function runHideGuards(): Promise<void> {
  await Promise.all([...guards].map(async (guard) => guard()));
}

/** For tests: no guard is registered. */
export function resetHideGuards(): void {
  guards.clear();
}
