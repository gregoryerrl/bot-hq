import { useLayoutEffect, useRef, useState } from "react";

/** Where each list was scrolled to, by its address, for as long as the window lives. */
const kept = new Map<string, number>();
/** What of each list was open, or was read further, by its name, as long. */
const stood = new Map<string, unknown>();
/** Which list each pane shows, and the place it still owes it. */
interface Pane {
  name: string;
  owed: number | null;
}
const panes = new WeakMap<Element, Pane>();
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
  const pane = useRef<Pane>({ name, owed: null }).current;
  useLayoutEffect(() => {
    pane.name = name;
    pane.owed = kept.get(name) ?? 0;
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
    if (pane.owed === null) return;
    el.scrollTop = pane.owed;
    if (Math.abs(el.scrollTop - pane.owed) <= 1) pane.owed = null;
  });
  const letGo = () => {
    pane.owed = null;
  };
  return {
    ref,
    onScroll: () => {
      if (ref.current && pane.owed === null) kept.set(name, ref.current.scrollTop);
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
  const place = pane?.owed ?? el.scrollTop;
  if (end > place) return;
  if (pane) {
    kept.set(pane.name, place + by);
    if (pane.owed !== null) pane.owed = place + by;
  }
  el.scrollTop = place + by;
}
