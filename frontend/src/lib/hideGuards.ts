// What has to be put away before bot-hq's window is hidden to the menu bar
// (the opt-in preference of `src/menu_bar.rs`): above all a meeting, with its
// microphone.
//
// The app hides nothing by itself. It asks the page, under a number, and
// hides the window only when the page has answered with that number
// (`hooks/useHideToMenuBar.ts`). The page answers (`answerHiding`) once every
// guard that is registered here has run and all work that keeps the window
// (`holdWindowFor`) has ended. From the asking to the app's word on the
// answer, no such work is started. A guard that fails means no answer, and a
// window that stays where it is: one that may still be listening is not
// hidden.

/** Something to put away before the window goes. Done when it returns, or when what it returns has settled. */
type Guard = () => void | Promise<void>;

const guards = new Set<Guard>();
/** Work that keeps the window: it outlives whatever started it, and is waited for to its end. */
const kept = new Set<Promise<void>>();
/** How many askings of the app are being answered right now. */
let answering = 0;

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
  // And whatever was being done when its owner went: all of it, however much more turns up.
  // (Each is taken out here once it is over, whether or not it took itself out: this loop
  // must end.)
  while (kept.size > 0) {
    const now = [...kept];
    await Promise.all(now);
    for (const over of now) kept.delete(over);
  }
}

/**
 * Start work that needs the window, and keep the window for it, to its end,
 * whatever becomes of what started it: a microphone that is being asked for,
 * with its cleanup. A dialog that is closed or left cannot take the browser's
 * asking back, so the asking is the page's to wait for, not the dialog's.
 * Gives the work back.
 *
 * `null`, and nothing started, while the window is being hidden
 * (`windowStays`). The rule is kept here, at the work itself, so that it
 * holds for a start that was let in before the app's asking and comes to its
 * microphone only now, whatever became of its owner meanwhile.
 */
export function holdWindowFor<T>(start: () => Promise<T>): Promise<T> | null {
  if (!windowStays()) return null;
  const work = start();
  const settled: Promise<void> = work.then(
    () => {},
    () => {},
  );
  kept.add(settled);
  void settled.then(() => kept.delete(settled));
  return work;
}

/**
 * Whether something that needs the window may be started now. Not from the
 * app's asking to hide the window until its answer has come back: what is put
 * away for that asking stays put away, or the window would go with a meeting
 * that was started behind the guards' backs.
 */
export function windowStays(): boolean {
  return answering === 0;
}

/**
 * Answer one asking of the app: run the guards, wait for all kept work, and
 * then `answer`. Nothing new is let in from the first of that to the app's
 * word on the answer. Rejects, without answering, when a guard fails.
 */
export async function answerHiding(answer: () => Promise<unknown>): Promise<void> {
  answering += 1;
  try {
    await runHideGuards();
    await answer();
  } finally {
    answering -= 1;
  }
}

/** For tests: no guard is registered, nothing is kept, nothing is being answered. */
export function resetHideGuards(): void {
  guards.clear();
  kept.clear();
  answering = 0;
}
