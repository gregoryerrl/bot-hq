/**
 * Relay's keyboard map, as a pure function of a key event. A/X and 1–9 are
 * not here: they belong to the Queue card that holds the focus
 * (`QueueCard.tsx`), so no page-wide key can decide a card.
 */
export type KeyAction = "desk" | "queue" | "agents" | "day" | "records" | "find" | "next" | "prev" | "help" | "escape";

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
export const inDialog = (t: EventTarget | null) => t instanceof Element && t.closest('[aria-modal="true"]') !== null;

/**
 * What a key does in Relay. `hosted` is true on a classic page hosted inside
 * Relay: that page keeps its own keys, as an open dialog does.
 */
export function keyAction(e: KeyLike, hosted: boolean): KeyAction | null {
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
    case "/":
      return "find";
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
  ["Q", "This project's Queue; elsewhere the Desk, by open cards"],
  ["G", "This project's sessions and agents; elsewhere the Desk, by sessions"],
  ["D", "Day"],
  ["R", "Records"],
  ["/", "Find in record, over every project"],
  ["J / K", "Next / previous row of the list you are in, else of the page's first"],
  ["Enter", "Open the focused item"],
  ["A / X", "Approve / reject the focused gate"],
  ["1–9", "Pick an option of the focused question"],
  ["?", "This map; while it is open only ? and Esc act"],
  ["Esc", "Close this map"],
];

/**
 * The rows J and K step through: those in view of one list (`data-rl-list`),
 * the one that holds `focus`, else the page's first. A page with a single list
 * marks none; one with more marks each.
 */
export function activeRows(focus: Element | null): HTMLElement[] {
  const rows = [...document.querySelectorAll<HTMLElement>(".relay [data-rl-item]")].filter((el) => !el.closest("[hidden]"));
  const listOf = (el: Element | null | undefined) => el?.closest("[data-rl-list]") ?? null;
  const inList = (list: Element | null) => rows.filter((el) => listOf(el) === list);
  const own = inList(listOf(focus));
  return own.length > 0 ? own : inList(listOf(rows[0]));
}

/** The next or previous of `items` from the focused one (wrapping); the
 *  first (or last) when none of them has the focus. */
export function step<T>(items: T[], current: T | null, dir: 1 | -1): T | undefined {
  if (items.length === 0) return undefined;
  const at = current === null ? -1 : items.indexOf(current);
  if (at < 0) return dir === 1 ? items[0] : items[items.length - 1];
  return items[(at + dir + items.length) % items.length];
}
