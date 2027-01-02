import { useLayoutEffect, useRef, useState } from "react";

/** A place in a list: how far down it is, and the last part (`data-rl-part`)
 *  that ended over it, with where that ended then. */
interface Place {
  top: number;
  part?: { name: string; end: number };
}
/** Where each list was scrolled to, by its address, for as long as the window lives. */
const kept = new Map<string, Place>();
/** What of each list was open, or was read further, by its name, as long. */
const stood = new Map<string, unknown>();
/** The place that each pane still owes the list it shows. */
interface Pane {
  owed: Place | null;
}
const panes = new WeakMap<Element, Pane>();

/** The parts of what `el` shows, each with where it ends in it. */
const partsOf = (el: Element) =>
  [...el.querySelectorAll<HTMLElement>("[data-rl-part]")].flatMap((part) => {
    const box = part.getBoundingClientRect();
    return box.height === 0 ? [] : [{ name: part.dataset.rlPart!, end: box.bottom - el.getBoundingClientRect().top + el.scrollTop }];
  });
const placeOf = (el: Element): Place => ({
  top: el.scrollTop,
  part: partsOf(el).filter((p) => p.end <= el.scrollTop).sort((a, b) => b.end - a.end)[0],
});
/** Puts `el` at the place it is owed. What ended over that place can end
 *  elsewhere by now, changed while another list or page was shown: the place is
 *  as far under it as it was. */
function pay(el: Element, pane: Pane) {
  if (!pane.owed) return;
  const { top, part } = pane.owed;
  const now = part && partsOf(el).find((p) => p.name === part.name);
  const to = now ? top + now.end - part.end : top;
  el.scrollTop = to;
  if (Math.abs(el.scrollTop - to) <= 1) pane.owed = null;
}
/** For a test's start. */
export function forgetLists() {
  kept.clear();
  stood.clear();
}

/** A state of a list that is as it was left when the user comes back to it.
 *  `name`: whose list it is and what of it; without one it is the page's own.
 *  `asked`: what an address asks for, which wins over what was kept. */
export function useKept<T>(name: string | undefined, first: T, asked: T | null = null): [T, (next: T) => void] {
  const [value, setValue] = useState(() => {
    if (name !== undefined && asked !== null) stood.set(name, asked);
    return asked ?? (name !== undefined && stood.has(name) ? (stood.get(name) as T) : first);
  });
  return [
    value,
    (next) => {
      if (name !== undefined) stood.set(name, next);
      setValue(next);
    },
  ];
}

/**
 * Opens a list again where it was left. It can still be filling: the place is
 * owed until the list is long enough, or the user scrolls or opens something by
 * hand. `asked`: what of it an address asks for. That is brought to the top
 * where it stands, and where the list was left counts no more.
 */
export function useKeptScroll(name: string, asked: number | null = null) {
  const ref = useRef<HTMLDivElement>(null);
  const pane = useRef<Pane>({ owed: null }).current;
  useLayoutEffect(() => {
    pane.owed = kept.get(name) ?? { top: 0 };
  }, [pane, name]);
  useLayoutEffect(() => {
    if (asked === null) return;
    kept.delete(name);
    pane.owed = null;
  }, [pane, name, asked]);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    panes.set(el, pane);
    pay(el, pane);
  });
  const letGo = () => {
    pane.owed = null;
  };
  return {
    ref,
    onScroll: () => {
      if (ref.current && pane.owed === null) kept.set(name, placeOf(ref.current));
    },
    onWheel: letGo,
    onPointerDown: letGo,
    onKeyDown: letGo,
    onClick: letGo,
  };
}

/** What ended at `end` in the list that `el` shows has grown by `by`. Where that
 *  is above the place of the list, also one that is still owed, the place moves
 *  along, and the same lines are seen. */
export function grewAbove(el: Element, end: number, by: number) {
  const pane = panes.get(el);
  if (pane?.owed) return pay(el, pane);
  if (end <= el.scrollTop) el.scrollTop += by;
}
