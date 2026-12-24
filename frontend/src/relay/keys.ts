/**
 * Relay's keyboard map, as a pure function of a key event. A/X and 1–9 are
 * not here: they belong to the Queue card that holds the focus
 * (`QueueCard.tsx`), so no page-wide key can decide a card.
 */
export type KeyAction = "desk" | "queue" | "agents" | "day" | "records" | "next" | "prev" | "help" | "escape" | "classic";

export interface KeyLike {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  target: EventTarget | null;
}

/** Is the key going into a field (or an editable element)? */
export function typingIn(t: EventTarget | null): boolean {
  if (!(t instanceof HTMLElement)) return false;
  return /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || t.isContentEditable;
}

/** Is it pressed in an open modal dialog? The page behind must not move then. */
const inDialog = (t: EventTarget | null) => t instanceof Element && t.closest('[aria-modal="true"]') !== null;

/**
 * What a key does in Relay. `hosted` is true on a classic page hosted inside
 * Relay: that page keeps its own keys, as an open dialog does, and only the
 * way back to the classic UI works there.
 */
export function keyAction(e: KeyLike, hosted: boolean): KeyAction | null {
  // The way back works everywhere, even in a field: it is the escape hatch.
  if (e.ctrlKey && e.shiftKey && !e.altKey && !e.metaKey && e.key.toLowerCase() === "k") return "classic";
  if (hosted || inDialog(e.target) || typingIn(e.target) || e.ctrlKey || e.metaKey || e.altKey) return null;
  switch (e.key) {
    case "h":
    case "H":
      return "desk";
    case "q":
    case "Q":
      return "queue";
    case "g":
    case "G":
      return "agents";
    case "d":
    case "D":
      return "day";
    case "r":
    case "R":
      return "records";
    case "j":
    case "J":
      return "next";
    case "k":
    case "K":
      return "prev";
    case "?":
      return "help";
    case "Escape":
      return "escape";
    default:
      return null;
  }
}

/** The map as the help shows it. */
export const KEY_MAP: [string, string][] = [
  ["H", "Desk"],
  ["Q", "Queue"],
  ["G", "Agents"],
  ["D", "Day"],
  ["R", "Records"],
  ["J / K", "Next / previous item on the page"],
  ["Enter", "Open the focused item"],
  ["A / X", "Approve / reject the focused gate"],
  ["1–9", "Pick an option of the focused question"],
  ["?", "This map"],
  ["Esc", "Close this map"],
  ["Ctrl+Shift+K", "Back to the classic UI"],
];

/** The next or previous of `items` from the focused one (wrapping); the
 *  first (or last) when none of them has the focus. */
export function step<T>(items: T[], current: T | null, dir: 1 | -1): T | undefined {
  if (items.length === 0) return undefined;
  const at = current === null ? -1 : items.indexOf(current);
  if (at < 0) return dir === 1 ? items[0] : items[items.length - 1];
  return items[(at + dir + items.length) % items.length];
}
